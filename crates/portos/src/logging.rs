//! The same filtered tracing events go to stderr, the runtime subscribers and the run's log file.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use portos_config::Home;
use tracing_subscriber::EnvFilter;

use crate::exit::{Failure, log_unwritable};
use crate::{Cli, Command};

const MAX_BYTES: u64 = 10 * 1024 * 1024;
const KEEP_FILES: usize = 3;

pub fn init(cli: &Cli) -> Option<Arc<DiskLog>> {
    let home = Home::resolve(cli.home.clone());
    let name = match cli.command {
        Command::Daemon { .. } => Some("daemon.log"),
        Command::AppServer { .. } => Some("app-server.log"),
        _ => None,
    };
    let path = name.zip(home.as_ref().ok()).map(|(name, home)| home.logs_dir().join(name));
    let redirected = path.as_deref().is_some_and(stderr_aliases);
    let disk = path.and_then(|path| DiskLog::open(path).inspect_err(|_| warn_unwritable()).ok().map(Arc::new));
    let long_running = name.is_some() || matches!(cli.command, Command::Mcp);
    let filter = EnvFilter::try_from_env("PORTOS_LOG").unwrap_or_else(|_| {
        let configured = home.ok().filter(|_| long_running).and_then(|h| configured_log_level(&h));
        configured
            .and_then(|level| EnvFilter::try_new(level).ok())
            .unwrap_or_else(|| EnvFilter::new(if long_running { "info" } else { "warn" }))
    });
    let tee = LogTee { disk: disk.clone(), stderr: disk.is_none() || !redirected };
    let _ = tracing_subscriber::fmt().with_env_filter(filter).with_writer(tee).with_target(false).with_ansi(false).try_init();
    disk
}

fn warn_unwritable() {
    let _ = writeln!(io::stderr().lock(), "{}", serde_json::json!({ "warning": log_unwritable() }));
}

#[cfg(unix)]
fn stderr_aliases(path: &Path) -> bool {
    // Opening /dev/fd/2 duplicates the inherited writable descriptor, even when it
    // could not be opened for reading. Compare the descriptor before trimming the file.
    OpenOptions::new().append(true).open("/dev/fd/2").is_ok_and(|stderr| same_file(&stderr, path))
}

#[cfg(unix)]
fn same_file(handle: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    handle
        .metadata()
        .ok()
        .zip(fs::metadata(path).ok())
        .is_some_and(|(a, b)| a.is_file() && b.is_file() && a.dev() == b.dev() && a.ino() == b.ino())
}

#[cfg(not(unix))]
fn stderr_aliases(_: &Path) -> bool {
    false
}

fn configured_log_level(home: &Home) -> Option<String> {
    let text = fs::read_to_string(home.config_file()).ok()?;
    let config: portos_config::model::PortosConfig = toml::from_str(&text).ok()?;
    Some(config.daemon.log_level)
}

pub struct DiskLog {
    path: PathBuf,
    // Also serializes two runtime processes writing before one takes the home lock.
    lock_path: PathBuf,
    failed: Mutex<bool>,
}

impl DiskLog {
    fn open(path: PathBuf) -> io::Result<Self> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let log = Self { lock_path: path.with_extension("log.lock"), path, failed: Mutex::new(false) };
        let _lock = log.lock()?;
        for n in 0..KEEP_FILES {
            trim_existing_log(&log_file(&log.path, n), MAX_BYTES)?;
        }
        open_append(&log.path)?;
        Ok(log)
    }

    fn lock(&self) -> io::Result<File> {
        let lock = OpenOptions::new().create(true).truncate(false).write(true).open(&self.lock_path)?;
        lock.lock()?;
        Ok(lock)
    }

    fn append_with(&self, line: &[u8], max_bytes: u64) -> io::Result<()> {
        let _lock = self.lock()?;
        append_line(&mut DiskFiles(&self.path), line, max_bytes)
    }

    fn append(&self, line: &[u8]) {
        let mut failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
        if self.append_with(line, MAX_BYTES).is_err() {
            if !*failed {
                warn_unwritable();
            }
            *failed = true;
        } else {
            *failed = false;
        }
    }

    pub fn record_failure(&self, failure: &Failure) {
        // A failure's message can quote configuration. Keep only the exit code on disk here.
        self.append(format!("Port OS stopped with exit code {}\n", failure.code).as_bytes());
    }
}

fn open_append(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

fn log_file(path: &Path, n: usize) -> PathBuf {
    if n == 0 { path.to_path_buf() } else { path.with_extension(format!("{n}.log")) }
}

/// Older launchers could leave an unbounded log. Keep the complete lines in its tail.
fn trim_existing_log(path: &Path, max_bytes: u64) -> io::Result<()> {
    let len = match fs::metadata(path) {
        Ok(meta) => meta.len(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if len <= max_bytes {
        return Ok(());
    }
    let mut source = BufReader::new(File::open(path)?);
    source.seek(SeekFrom::Start(len - max_bytes - 1))?;
    source.skip_until(b'\n')?;
    let temp = path.with_extension("log.tmp");
    io::copy(&mut source, &mut File::create(&temp)?)?;
    drop(source);
    fs::rename(temp, path)
}

trait LogFiles {
    fn active_len(&self) -> io::Result<u64>;
    fn rename(&mut self, from: usize, to: usize) -> io::Result<()>;
    fn write(&mut self, line: &[u8]) -> io::Result<()>;
}

struct DiskFiles<'a>(&'a Path);

impl LogFiles for DiskFiles<'_> {
    fn active_len(&self) -> io::Result<u64> {
        match fs::metadata(self.0) {
            Ok(meta) => Ok(meta.len()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
            Err(e) => Err(e),
        }
    }

    fn rename(&mut self, from: usize, to: usize) -> io::Result<()> {
        fs::rename(log_file(self.0, from), log_file(self.0, to))
    }

    fn write(&mut self, line: &[u8]) -> io::Result<()> {
        open_append(self.0)?.write_all(line)
    }
}

fn append_line(files: &mut impl LogFiles, line: &[u8], max_bytes: u64) -> io::Result<()> {
    const OVERSIZED: &[u8] = b"(log event exceeded the size limit)\n";
    let line = if line.len() as u64 > max_bytes {
        OVERSIZED.get(..usize::try_from(max_bytes).unwrap_or(usize::MAX)).unwrap_or(OVERSIZED)
    } else {
        line
    };
    let len = files.active_len()?;
    if len > 0 && len.saturating_add(line.len() as u64) > max_bytes {
        for n in (1..KEEP_FILES).rev() {
            match files.rename(n - 1, n) {
                Ok(()) => {}
                Err(e) if n > 1 && e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }
    files.write(line)
}

struct LogTee {
    disk: Option<Arc<DiskLog>>,
    stderr: bool,
}

struct LogLine<'a> {
    bytes: Vec<u8>,
    disk: Option<&'a DiskLog>,
    stderr: bool,
}

impl Write for LogLine<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for LogLine<'_> {
    fn drop(&mut self) {
        if self.bytes.is_empty() {
            return;
        }
        if let Some(disk) = self.disk {
            disk.append(&self.bytes);
        }
        if self.stderr {
            let _ = io::stderr().lock().write_all(&self.bytes);
        }
        portos_runtime::logs::publish(&String::from_utf8_lossy(&self.bytes));
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogTee {
    type Writer = LogLine<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        LogLine { bytes: Vec::new(), disk: self.disk.as_deref(), stderr: self.stderr }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct MemoryFiles {
        slots: [Option<Vec<u8>>; KEEP_FILES],
        deny_write: bool,
    }

    impl LogFiles for MemoryFiles {
        fn active_len(&self) -> io::Result<u64> {
            Ok(self.slots[0].as_ref().map_or(0, |bytes| bytes.len() as u64))
        }

        fn rename(&mut self, from: usize, to: usize) -> io::Result<()> {
            self.slots[to] = Some(self.slots[from].take().ok_or(io::ErrorKind::NotFound)?);
            Ok(())
        }

        fn write(&mut self, line: &[u8]) -> io::Result<()> {
            if self.deny_write {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.slots[0].get_or_insert_with(Vec::new).extend_from_slice(line);
            Ok(())
        }
    }

    #[test]
    fn memory_storage_rotates_and_propagates_failed_writes() -> io::Result<()> {
        let mut files = MemoryFiles::default();
        for line in [b"one\n", b"two\n", b"tri\n", b"for\n"] {
            append_line(&mut files, line, 4)?;
        }
        assert_eq!(files.slots, [Some(b"for\n".to_vec()), Some(b"tri\n".to_vec()), Some(b"two\n".to_vec())]);
        files.deny_write = true;
        assert!(matches!(append_line(&mut files, b"five\n", 10), Err(e) if e.kind() == io::ErrorKind::PermissionDenied));
        assert_eq!(files.slots[0].as_deref(), Some(b"for\n".as_slice()));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn legacy_redirect_matches_the_active_file_even_through_an_alias() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("daemon.log");
        let redirect = dir.path().join("redirect.log");
        let handle = open_append(&path)?;
        fs::hard_link(&path, redirect)?;
        assert!(same_file(&handle, &path));
        fs::rename(&path, path.with_extension("1.log"))?;
        open_append(&path)?;
        assert!(!same_file(&handle, &path));
        Ok(())
    }

    #[test]
    fn rotation_keeps_the_current_file_and_two_backups() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("daemon.log");
        let log = DiskLog::open(path.clone())?;
        for line in [b"one\n", b"two\n", b"tri\n", b"for\n"] {
            log.append_with(line, 4)?;
        }
        assert_eq!(fs::read_to_string(&path)?, "for\n");
        assert_eq!(fs::read_to_string(path.with_extension("1.log"))?, "tri\n");
        assert_eq!(fs::read_to_string(path.with_extension("2.log"))?, "two\n");
        assert!(!path.with_extension("3.log").exists());
        Ok(())
    }

    #[test]
    fn an_old_unbounded_log_keeps_only_complete_lines_in_its_tail() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("daemon.log");
        fs::write(&path, "one\ntwo\nthree\n")?;
        trim_existing_log(&path, 8)?;
        assert_eq!(fs::read_to_string(&path)?, "three\n");
        Ok(())
    }
}
