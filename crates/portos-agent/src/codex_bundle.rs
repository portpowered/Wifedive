//! The Codex Port OS ships: a pinned release (`codex.release`) beside the
//! agent plugin's worker, which the droid runs before any Codex on `PATH`.

use std::path::{Path, PathBuf};

use serde::Serialize;

/// The pin the packaging scripts fetch and verify (`codex.release` at the
/// repository root).
const PIN: &str = include_str!("../../../codex.release");

/// The Codex version this Port OS ships (`0.175.0`), from the pin's `tag`.
#[must_use]
pub fn pinned_version() -> Option<&'static str> {
    pin_version(PIN)
}

fn pin_version(pin: &str) -> Option<&str> {
    pin.lines().find_map(|line| line.strip_prefix("tag = \"rust-v")?.strip_suffix('"')).filter(|v| !v.is_empty())
}

/// Where the Codex in use came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// The instance's `codex_path`.
    Configured,
    /// The one shipped beside the agent worker.
    Bundled,
    /// The first on `PATH`: a development build, or a release whose
    /// bundled Codex is missing.
    Path,
}

/// Finds the Codex executable: the configured path, then the one shipped
/// beside the worker (in `beside`), then `PATH`. A Codex the user installed
/// elsewhere is used only when Port OS has none of its own.
#[must_use]
pub fn locate(configured: Option<&Path>, beside: Option<&Path>) -> Option<(PathBuf, Source)> {
    if let Some(p) = configured {
        return Some((p.to_owned(), Source::Configured));
    }
    let names: &[&str] = if cfg!(windows) { &["codex.exe", "codex.cmd"] } else { &["codex"] };
    let in_dir = |dir: &Path| names.iter().map(|n| dir.join(n)).find(|p| p.is_file());
    if let Some(p) = beside.and_then(in_dir) {
        return Some((p, Source::Bundled));
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|dir| in_dir(&dir)).map(|p| (p, Source::Path))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_pin_names_a_version() {
        let v = pinned_version().unwrap();
        assert!(v.split('.').count() == 3 && v.split('.').all(|p| p.parse::<u32>().is_ok()), "{v}");
        assert_eq!(pin_version("repo = \"x\"\ntag = \"rust-v1.2.3\"\n"), Some("1.2.3"));
        assert_eq!(pin_version("tag = \"rust-v\"\n"), None);
    }

    #[test]
    fn configured_then_bundled() {
        let dir = tempfile::tempdir().unwrap();
        let mine = dir.path().join("mine");
        assert_eq!(locate(Some(&mine), Some(dir.path())), Some((mine, Source::Configured)));
        let bundled = dir.path().join(if cfg!(windows) { "codex.exe" } else { "codex" });
        std::fs::write(&bundled, "codex").unwrap();
        assert_eq!(locate(None, Some(dir.path())), Some((bundled, Source::Bundled)));
    }
}
