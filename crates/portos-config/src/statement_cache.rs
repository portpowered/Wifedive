//! Remembers each plugin release's signature statement between starts.
//!
//! Building a statement hashes every file of a release, about 500 MB for the
//! agent plugin (it ships Codex), and several processes did it on every
//! start. The cache keeps the statement beside a fingerprint of the release:
//! each file's path, size and modification time. When the fingerprint still
//! matches, the statement is read back instead of hashed again; any added,
//! removed, resized or rewritten file hashes the release afresh.
//!
//! This trusts a file's size and modification time, which someone able to
//! write the plugin directory can preserve. The owner chose start-up speed
//! over that check for now.
//!
//! Only a process that calls [`enable`] caches; unit tests that build
//! statements without it hash every time and share no paths.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};

use crate::load::hex;

static ROOT: OnceLock<PathBuf> = OnceLock::new();

/// Separates the fingerprint from the statement in a cache file; no path holds it.
const SEPARATOR: char = '\0';

/// Turns the cache on for this process, under `cache_dir` (the home's cache
/// directory). The first call wins.
pub fn enable(cache_dir: &Path) {
    let _ = ROOT.set(cache_dir.join("plugin-statements"));
}

/// Each file's size, modification time and path, one per line, in `files`
/// order. `None` when a file cannot be read: the caller then hashes.
pub(crate) fn fingerprint(dir: &Path, files: &[String]) -> Option<String> {
    let mut out = String::new();
    for rel in files {
        let meta = std::fs::metadata(dir.join(rel)).ok()?;
        let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos();
        let _ = writeln!(out, "{} {modified} {rel}", meta.len());
    }
    Some(out)
}

/// The cached statement for `dir`, if this process caches and the release
/// still has `fingerprint`.
pub(crate) fn get(dir: &Path, fingerprint: &str) -> Option<String> {
    read(ROOT.get()?, dir, fingerprint)
}

/// Stores `statement` for `dir` under `fingerprint`. Best effort: a release
/// that cannot be cached is hashed again next time.
pub(crate) fn put(dir: &Path, fingerprint: &str, statement: &str) {
    if let Some(root) = ROOT.get() {
        write(root, dir, fingerprint, statement);
    }
}

fn entry(root: &Path, dir: &Path) -> PathBuf {
    let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let key = hex(&Sha256::digest(dir.to_string_lossy().as_bytes()));
    root.join(&key[..32])
}

fn read(root: &Path, dir: &Path, fingerprint: &str) -> Option<String> {
    let text = std::fs::read_to_string(entry(root, dir)).ok()?;
    let (stored, statement) = text.split_once(SEPARATOR)?;
    (stored == fingerprint).then(|| statement.to_owned())
}

fn write(root: &Path, dir: &Path, fingerprint: &str, statement: &str) {
    let path = entry(root, dir);
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let written = std::fs::create_dir_all(root)
        .and_then(|()| std::fs::write(&temp, format!("{fingerprint}{SEPARATOR}{statement}")))
        .and_then(|()| std::fs::rename(&temp, &path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        v.sort();
        v
    }

    #[test]
    fn a_stored_statement_comes_back_while_the_files_are_unchanged() {
        let (cache, pkg) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(pkg.path().join("a"), b"one").unwrap();
        let fp = fingerprint(pkg.path(), &files(pkg.path())).unwrap();
        assert_eq!(read(cache.path(), pkg.path(), &fp), None);
        write(cache.path(), pkg.path(), &fp, "statement\n");
        assert_eq!(read(cache.path(), pkg.path(), &fp).as_deref(), Some("statement\n"));
    }

    #[test]
    fn a_resized_added_or_removed_file_misses_the_cache() {
        let (cache, pkg) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(pkg.path().join("a"), b"one").unwrap();
        let fp = fingerprint(pkg.path(), &files(pkg.path())).unwrap();
        write(cache.path(), pkg.path(), &fp, "statement\n");

        std::fs::write(pkg.path().join("a"), b"longer").unwrap();
        let resized = fingerprint(pkg.path(), &files(pkg.path())).unwrap();
        std::fs::write(pkg.path().join("b"), b"two").unwrap();
        let added = fingerprint(pkg.path(), &files(pkg.path())).unwrap();
        std::fs::remove_file(pkg.path().join("a")).unwrap();
        let removed = fingerprint(pkg.path(), &files(pkg.path())).unwrap();
        for changed in [resized, added, removed] {
            assert_ne!(changed, fp);
            assert_eq!(read(cache.path(), pkg.path(), &changed), None);
        }
    }

    #[test]
    fn another_release_has_its_own_entry() {
        let (cache, one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write(cache.path(), one.path(), "", "first\n");
        assert_eq!(read(cache.path(), two.path(), ""), None);
        assert_eq!(read(cache.path(), one.path(), "").as_deref(), Some("first\n"));
    }
}
