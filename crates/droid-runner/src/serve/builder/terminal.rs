//! Where the builder's commands run: each in a sandbox of its own, which has a small system of programs (the root), the
//! folder of the app at `/work`, and nothing else: no network, no key, no file of the droid. Nothing that it leaves in
//! the folder is trusted.

use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::process::Command;

/// Google's program in a container of Cloud Run that may start sandboxes.
const CLOUD_RUN: &str = "/usr/local/gcp/bin/sandbox";
const BUBBLEWRAP: &str = "/usr/bin/bwrap";
/// The limits inside: files of at most 16 MB (in blocks of 512 bytes), memory (in KB), and processes.
const LIMITS: &str = "ulimit -f 32768; ulimit -v 1000000; ulimit -u 200";
/// As much as is kept of what a command says: its start and its end.
const START: usize = 4 << 10;
const END: usize = 12 << 10;
/// The largest file that is read back.
const LARGEST: u64 = 1 << 20;

/// What keeps a command in.
#[derive(Clone, Debug)]
pub enum Walls {
    /// Sandboxes of Cloud Run.
    CloudRun(PathBuf),
    /// On a developer's machine.
    Bubblewrap(PathBuf),
}

impl Walls {
    /// What there is on this machine. Without one nothing is built.
    #[must_use]
    pub fn here() -> Option<Walls> {
        let there = |path: &str| Some(PathBuf::from(path)).filter(|path| path.is_file());
        there(CLOUD_RUN).map(Walls::CloudRun).or_else(|| there(BUBBLEWRAP).map(Walls::Bubblewrap))
    }
}

/// Runs commands with `folder` as `/work`.
#[derive(Clone, Debug)]
pub struct Terminal {
    pub walls: Walls,
    /// The system of programs in the sandbox.
    pub root: PathBuf,
    pub folder: PathBuf,
    /// How long a command may take.
    pub limit: Duration,
}

/// Removes a sandbox of Cloud Run, with all that still runs in it, however its command ended.
struct Named<'a> {
    program: &'a Path,
    name: String,
}

impl Drop for Named<'_> {
    fn drop(&mut self) {
        let delete = std::process::Command::new(self.program)
            .args(["delete", "--force", &self.name])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Err(e) = delete {
            tracing::error!(error = %e, "a sandbox could not be removed");
        }
    }
}

impl Terminal {
    /// Runs `command` in a shell, and answers with what it said and how it ended, in words for a model.
    pub async fn run(&self, command: &str) -> String {
        static NUMBER: AtomicU64 = AtomicU64::new(1);
        let script = format!("export PATH=/bin HOME=/tmp; {LIMITS}; exec 2>&1\n{command}");
        let shell = ["/bin/sh", "-c", &script];
        let mut named = None;
        let mut process = match &self.walls {
            Walls::CloudRun(program) => {
                let name = format!("build-{}-{}", std::process::id(), NUMBER.fetch_add(1, Ordering::Relaxed));
                let mut process = Command::new(program);
                process.args(["do", "--sandbox-name", &name, "--rootfs"]).arg(&self.root).arg("--mount");
                process.arg(format!("type=bind,source={},destination=/work", self.folder.display()));
                process.args(["--workdir", "/work", "--stdin=false", "--"]).args(shell);
                named = Some(Named { program, name });
                process
            }
            Walls::Bubblewrap(program) => {
                let mut process = Command::new(program);
                process.args(["--unshare-all", "--die-with-parent", "--new-session", "--clearenv", "--ro-bind"]).arg(&self.root).arg("/");
                process.arg("--bind").arg(&self.folder).arg("/work");
                process.args(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp", "--chdir", "/work"]).args(shell);
                process
            }
        };
        process.env_clear().stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        let mut child = match process.spawn() {
            Ok(child) => child,
            Err(e) => return format!("(the terminal does not start: {e})"),
        };
        let (mut said, mut wrong) = (Said::default(), Said::default());
        let ended = tokio::time::timeout(self.limit, async {
            tokio::join!(said.hear(child.stdout.take()), wrong.hear(child.stderr.take()));
            child.wait().await
        })
        .await;
        // Before what it left is looked at.
        drop(child);
        drop(named);
        let ending = match ended {
            Ok(Ok(status)) if status.success() => String::new(),
            // What the sandbox itself says, unless the command has said why.
            Ok(Ok(status)) if said.is_empty() => format!("{}({status})", wrong.text()),
            Ok(Ok(status)) => format!("({status})"),
            Ok(Err(e)) => format!("({e})"),
            Err(_) => format!("(stopped after {} seconds)", self.limit.as_secs()),
        };
        match (said.text(), ending) {
            (text, ending) if text.is_empty() && ending.is_empty() => "(it said nothing)".into(),
            (text, ending) => text + &ending,
        }
    }
}

/// The start and the end of what a program says.
#[derive(Default)]
struct Said {
    start: Vec<u8>,
    end: Vec<u8>,
    left_out: usize,
}

impl Said {
    async fn hear(&mut self, from: Option<impl AsyncRead + Unpin>) {
        let Some(mut from) = from else { return };
        let mut bytes = [0; 4096];
        while let Ok(count @ 1..) = from.read(&mut bytes).await {
            let (first, rest) = bytes[..count].split_at(count.min(START - self.start.len()));
            self.start.extend(first);
            self.end.extend(rest);
            let over = self.end.len().saturating_sub(END);
            self.end.drain(..over);
            self.left_out += over;
        }
    }

    fn is_empty(&self) -> bool {
        self.start.is_empty()
    }

    fn text(&self) -> String {
        let between = if self.left_out > 0 { format!("\n[{} bytes left out]\n", self.left_out) } else { String::new() };
        let mut text = String::from_utf8_lossy(&self.start).into_owned() + &between + &String::from_utf8_lossy(&self.end);
        text.retain(|c| !c.is_control() || matches!(c, '\n' | '\t'));
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text
    }
}

/// Reads what a command left in `folder` as `name`. In place of a file it can have left a link to one of the droid's,
/// or a pipe that never ends: only a plain file with a plain name is read.
///
/// # Errors
/// There is no such file, in words for a model.
pub fn left(folder: &Path, name: &str) -> Result<Vec<u8>, String> {
    let plain = !name.is_empty() && !name.starts_with('.') && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    if !plain {
        return Err(format!("{name:?} is not the plain name of a file in this folder"));
    }
    let file = open(&folder.join(name)).map_err(|e| format!("{name} cannot be read: {e}"))?;
    let about = file.metadata().map_err(|e| format!("{name} cannot be read: {e}"))?;
    if !about.is_file() || about.len() > LARGEST {
        return Err(format!("{name} is not a file of at most {} MB", LARGEST >> 20));
    }
    let mut bytes = Vec::new();
    file.take(LARGEST).read_to_end(&mut bytes).map_err(|e| format!("{name} cannot be read: {e}"))?;
    Ok(bytes)
}

#[cfg(target_os = "linux")]
fn open(path: &Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;

    use rustix::fs::OFlags;
    let flags = (OFlags::NOFOLLOW | OFlags::NONBLOCK).bits().cast_signed();
    std::fs::OpenOptions::new().read(true).custom_flags(flags).open(path)
}

/// There are no walls elsewhere, so nobody has left anything.
#[cfg(not(target_os = "linux"))]
fn open(_: &Path) -> io::Result<std::fs::File> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_file_is_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let (secret, work) = (dir.path().join("secret"), dir.path().join("work"));
        std::fs::write(&secret, "a key").unwrap();
        std::fs::create_dir(&work).unwrap();
        std::fs::write(work.join("app.js"), "app").unwrap();
        std::os::unix::fs::symlink(&secret, work.join("link.png")).unwrap();
        rustix::fs::mknodat(rustix::fs::CWD, work.join("pipe.png"), rustix::fs::FileType::Fifo, 0o600.into(), 0).unwrap();
        std::fs::File::create(work.join("large.png")).unwrap().set_len(LARGEST + 1).unwrap();
        assert_eq!(left(&work, "app.js").unwrap(), b"app");
        for name in ["link.png", "pipe.png", "large.png", "none.png", "../secret", "/etc/passwd", "", ".", ".."] {
            assert!(left(&work, name).is_err(), "{name} was read");
        }
    }

    #[tokio::test]
    async fn of_much_talk_the_start_and_the_end_stay() {
        let mut said = Said::default();
        let much = format!("begin {} end", "x".repeat(1 << 20));
        said.hear(Some(much.as_bytes())).await;
        let text = said.text();
        assert!(text.len() < START + END + 50 && text.starts_with("begin") && text.ends_with("end\n"), "{}", text.len());
        assert!(text.contains(&format!("[{} bytes left out]", much.len() - START - END)));
    }
}
