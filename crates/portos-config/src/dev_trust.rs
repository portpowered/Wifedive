//! The source-build setup's single, local config edit. Errors omit TOML text.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use toml_edit::ImDocument;

use crate::model::{PortosConfig, SCHEMA_VERSION};
use crate::{Home, Trust, atomic_write, load_snapshot};

#[derive(Debug, thiserror::Error)]
pub enum DevTrustError {
    #[error("portos.toml does not contain a valid plugin trust configuration")]
    InvalidConfig,
    #[error("the home failed configuration validation; the original portos.toml was restored")]
    InvalidHome,
    #[error("could not edit the development home's plugin trust: {0}")]
    Io(#[from] io::Error),
    #[error("could not restore portos.toml: {source}; the original is at {}", backup.display())]
    Restore { backup: PathBuf, source: io::Error },
}

/// Enables unsigned plugins in the source-build development home. A no-op
/// leaves the file untouched, including when the model default already allows them.
pub fn enable_dev_plugin_trust(home: &Home) -> Result<(), DevTrustError> {
    edit_dev_plugin_trust(home, || {}, |home| load_snapshot(home).is_ok())
}

fn edit_dev_plugin_trust(home: &Home, on_wait: impl FnOnce(), validate_home: impl FnOnce(&Home) -> bool) -> Result<(), DevTrustError> {
    let file = home.config_file();
    let _lock = lock_config(&file, on_wait)?;
    let original = fs::read_to_string(&file)?;
    let config = parse_config(&original)?;
    if config.plugins.allow_unsigned {
        return Ok(());
    }
    let candidate = allow_unsigned(&original)?;
    let config = parse_config(&candidate)?;
    Trust::from_config(&config).map_err(|_| DevTrustError::InvalidConfig)?;

    let backup = file.with_extension(format!("toml.wifedive-dev-{}.bak", std::process::id()));
    write_backup(&backup, original.as_bytes())?;
    if let Err(error) = atomic_write(&file, candidate.as_bytes()) {
        fs::remove_file(&backup)?;
        return Err(error.into());
    }
    if !validate_home(home) {
        fs::rename(&backup, &file).map_err(|source| DevTrustError::Restore { backup, source })?;
        return Err(DevTrustError::InvalidHome);
    }
    fs::remove_file(backup)?;
    Ok(())
}

pub(crate) fn lock_config(config: &Path, on_wait: impl FnOnce()) -> io::Result<File> {
    // The daemon owns the runtime lock for its lifetime. Use a separate lock
    // in the config directory and retain the file so every editor locks the same file.
    let lock = OpenOptions::new().create(true).truncate(false).write(true).open(config.with_extension("toml.dev-trust.lock"))?;
    match lock.try_lock() {
        Ok(()) => (),
        Err(TryLockError::WouldBlock) => {
            on_wait();
            lock.lock()?;
        }
        Err(TryLockError::Error(error)) => return Err(error),
    }
    Ok(lock)
}

fn parse_config(text: &str) -> Result<PortosConfig, DevTrustError> {
    let config = toml::from_str::<PortosConfig>(text).map_err(|_| DevTrustError::InvalidConfig)?;
    if config.schema_version != SCHEMA_VERSION {
        return Err(DevTrustError::InvalidConfig);
    }
    Ok(config)
}

fn allow_unsigned(original: &str) -> Result<String, DevTrustError> {
    let doc = ImDocument::parse(original).map_err(|_| DevTrustError::InvalidConfig)?;
    let mut candidate = original.to_owned();
    let line_ending = match original.find('\n') {
        Some(end) if original[..end].ends_with('\r') => "\r\n",
        _ => "\n",
    };
    let Some(plugins) = doc.get("plugins") else {
        if !original.ends_with('\n') {
            candidate.push_str(line_ending);
        }
        candidate.push_str("[plugins]");
        candidate.push_str(line_ending);
        candidate.push_str("allow_unsigned = true");
        candidate.push_str(line_ending);
        return Ok(candidate);
    };
    if let Some(item) = plugins.get("allow_unsigned") {
        // Replace only the parsed value's source span, preserving spelling,
        // whitespace, comments and line endings even for escaped keys.
        let span = item.span().ok_or(DevTrustError::InvalidConfig)?;
        candidate.replace_range(span, "true");
    } else if let Some(inline) = plugins.as_inline_table() {
        let span = inline.span().ok_or(DevTrustError::InvalidConfig)?;
        let entry = if inline.is_empty() { "allow_unsigned = true" } else { "allow_unsigned = true, " };
        candidate.insert_str(span.start + 1, entry);
    } else {
        let table = plugins.as_table().ok_or(DevTrustError::InvalidConfig)?;
        let (table, entry) =
            if table.is_dotted() { (doc.as_table(), "plugins.allow_unsigned = true") } else { (table, "allow_unsigned = true") };
        let end = table.span().ok_or(DevTrustError::InvalidConfig)?.end;
        // Include the rest of the line so a comment stays with its entry.
        if let Some(offset) = original[end..].find('\n') {
            let end = end + offset;
            let ending = if original[..end].ends_with('\r') { "\r\n" } else { "\n" };
            candidate.insert_str(end + 1, &format!("{entry}{ending}"));
        } else {
            candidate.push_str(line_ending);
            candidate.push_str(entry);
        }
    }
    Ok(candidate)
}

fn write_backup(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = fs::File::create_new(path)?;
    let result = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::sync_channel;
    use std::thread;
    use std::time::Duration;

    use super::*;

    #[test]
    fn an_omitted_setting_uses_the_default_and_keeps_crlf_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path());
        home.init().unwrap();
        let before = b"# keep spacing   \r\nschema_version = 1\r\n[ \"plu\\u0067ins\" ] # trust\r\ntrusted_keys = []  # keys\r\n";
        let after = b"\r\n# daemon settings\r\n[daemon]\r\nname = 'Port OS' # no final newline";
        let file = home.config_file();
        let original = [before.as_slice(), after.as_slice()].concat();
        fs::write(&file, &original).unwrap();

        enable_dev_plugin_trust(&home).unwrap();

        assert_eq!(fs::read(file).unwrap(), original);
    }

    #[test]
    fn inserts_into_other_toml_layouts_without_reserializing() {
        for (layout, entry) in [
            ("schema_version = 1\r\n# keep this\n|", "[plugins]\r\nallow_unsigned = true\r\n"),
            ("schema_version = 1\nplugins = {| }", "allow_unsigned = true"),
            ("schema_version = 1\nplugins = {| trusted_keys = [] }", "allow_unsigned = true, "),
            ("schema_version = 1\r\nplugins . trusted_keys = [] # keep this\n|[daemon]\r\n", "plugins.allow_unsigned = true\n"),
            ("schema_version = 1\r\n[plugins] # keep this|", "\r\nallow_unsigned = true"),
        ] {
            let (before, after) = layout.split_once('|').unwrap();
            let candidate = allow_unsigned(&format!("{before}{after}")).unwrap();
            assert_eq!(candidate, format!("{before}{entry}{after}"));
            assert!(parse_config(&candidate).unwrap().plugins.allow_unsigned);
        }
    }

    #[test]
    fn a_second_edit_waits_for_the_first_to_roll_back() {
        let dir = tempfile::tempdir().unwrap();
        let home = &Home::new(dir.path());
        home.init().unwrap();
        let file = home.config_file();
        let original = b"schema_version = 1\r\n[plugins]\r\nallow_unsigned = false\r\n";
        fs::write(&file, original).unwrap();
        fs::write(home.instances_dir().join("broken.toml"), b"[broken").unwrap();
        let deadline = Duration::from_secs(10);
        let (installed, installed_rx) = sync_channel(1);
        let (resume, resume_rx) = sync_channel(1);
        let (waiting, waiting_rx) = sync_channel(1);

        thread::scope(|scope| {
            let first = scope.spawn(move || {
                edit_dev_plugin_trust(
                    home,
                    || {},
                    |home| {
                        installed.send(()).unwrap();
                        let _ = resume_rx.recv_timeout(deadline);
                        load_snapshot(home).is_ok()
                    },
                )
            });
            installed_rx.recv_timeout(deadline).unwrap();
            assert!(crate::load_config(home).unwrap().plugins.allow_unsigned);
            let second = scope.spawn(move || edit_dev_plugin_trust(home, || waiting.send(()).unwrap(), |home| load_snapshot(home).is_ok()));
            // The second invocation must see contention with `true` on disk.
            // Without the lock it takes the early success path instead.
            waiting_rx.recv_timeout(deadline).unwrap();
            assert!(!second.is_finished());
            resume.send(()).unwrap();
            assert!(matches!(first.join().unwrap(), Err(DevTrustError::InvalidHome)));
            assert!(matches!(second.join().unwrap(), Err(DevTrustError::InvalidHome)));
        });
        assert_eq!(fs::read(file).unwrap(), original);
    }
}
