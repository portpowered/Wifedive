use std::fs::{File, OpenOptions, TryLockError};
use std::path::PathBuf;

use portos_config::Home;

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("another Port OS runtime owns {0}")]
    Busy(String),
    #[error("cannot lock {path}: {source}")]
    Io { path: String, source: std::io::Error },
}

/// Exclusive ownership of a home: one runtime per home (architecture plan
/// §11a). Released when dropped or when the process exits.
#[derive(Debug)]
pub struct HomeLock {
    _file: File,
}

impl HomeLock {
    pub fn try_acquire(home: &Home) -> Result<Self, LockError> {
        let path = home.lock_file();
        let io = |source| LockError::Io { path: path.display().to_string(), source };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        let file = OpenOptions::new().create(true).truncate(false).write(true).open(&path).map_err(io)?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(TryLockError::WouldBlock) => Err(LockError::Busy(home.root().display().to_string())),
            Err(TryLockError::Error(e)) => Err(io(e)),
        }
    }

    /// A daemon that finds its home held by a runtime that does not answer
    /// (a temporary one: `portos mcp` with no daemon) asks for the home
    /// until the returned request is dropped. The holder sees
    /// [`HomeLock::handover_wanted`] and gives the home up.
    pub fn request_handover(home: &Home) -> std::io::Result<HandoverRequest> {
        let path = handover_file(home);
        let file = OpenOptions::new().create(true).truncate(false).write(true).open(&path)?;
        file.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => std::io::Error::other("another daemon is already asking for the home"),
            TryLockError::Error(e) => e,
        })?;
        Ok(HandoverRequest { file: Some(file), path })
    }

    /// Whether a daemon is asking for the home now. The request is a lock the
    /// asking daemon holds, so one that gave up or died asks no more.
    #[must_use]
    pub fn handover_wanted(home: &Home) -> bool {
        let Ok(file) = OpenOptions::new().write(true).open(handover_file(home)) else {
            return false;
        };
        matches!(file.try_lock(), Err(TryLockError::WouldBlock))
    }
}

/// A daemon's request for its home ([`HomeLock::request_handover`]),
/// withdrawn when dropped.
#[derive(Debug)]
pub struct HandoverRequest {
    file: Option<File>,
    path: PathBuf,
}

impl Drop for HandoverRequest {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = std::fs::remove_file(&self.path);
    }
}

fn handover_file(home: &Home) -> PathBuf {
    home.lock_file().with_extension("wanted")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_for_the_home_is_seen_until_withdrawn() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path());
        let _held = HomeLock::try_acquire(&home).unwrap();
        assert!(!HomeLock::handover_wanted(&home));
        let request = HomeLock::request_handover(&home).unwrap();
        assert!(HomeLock::handover_wanted(&home));
        drop(request);
        assert!(!HomeLock::handover_wanted(&home));
    }

    #[test]
    fn second_lock_is_busy_until_release() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path());
        let first = HomeLock::try_acquire(&home).unwrap();
        assert!(matches!(HomeLock::try_acquire(&home), Err(LockError::Busy(_))));
        drop(first);
        // On Unix the lock belongs to the open file description, and a child
        // that another test forks at that moment shares it until it execs
        // (the descriptor is close-on-exec), so the release can lag briefly.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            match HomeLock::try_acquire(&home) {
                Ok(_) => break,
                Err(LockError::Busy(_)) if std::time::Instant::now() < deadline => std::thread::yield_now(),
                Err(e) => panic!("the lock was not released: {e}"),
            }
        }
    }
}
