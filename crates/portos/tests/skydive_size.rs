//! Skydive size limits (docs/skydive-windows-plan.md, section 6.2). No Skydive component grows past
//! what one reader can hold in their head:
//!
//! | What | Limit |
//! |---|---|
//! | File | at most 500 code lines |
//! | System module (`portos-skydive-core/src/systems/*.rs`) | at most 300 code lines |
//! | Function | at most 60 lines (clippy `too_many_lines`, set in each crate's `clippy.toml`) |
//! | Escapes | each `allow(clippy::too_many_lines)` carries a `// size: <reason>` comment on the same or the previous line; at most 3 per crate |
//!
//! A code line is a non-blank, non-comment line before the first `#[cfg(test)]`. A file named
//! `tests.rs` (the target of a `#[cfg(test)] mod tests;`) is test code and is not counted. Every
//! `crates/portos-skydive*` crate is found automatically, so a new Skydive crate is covered from the day it
//! exists; the packages Skydive's Windows edges and sound devices moved to ([`MOVED_TO`]) are covered
//! with them.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

const FILE_LIMIT: usize = 500;
const SYSTEM_LIMIT: usize = 300;
const ESCAPE_LIMIT: usize = 3;
const FUNCTION_LIMIT: &str = "too-many-lines-threshold = 60";

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Skydive packages outside the `portos-skydive*` names: the Windows desktop package and the sound
/// devices (platform plan P1 step 5).
const MOVED_TO: &[&str] = &["skydive-windows", "skydive-sound"];

/// Every `crates/portos-skydive*` crate directory, and [`MOVED_TO`].
fn skydive_crates() -> Vec<PathBuf> {
    let mut crates: Vec<PathBuf> = std::fs::read_dir(repo().join("crates"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.is_dir()
                && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("portos-skydive") || MOVED_TO.iter().any(|m| n == *m))
        })
        .collect();
    crates.sort();
    crates
}

/// The part of a source file that ships: everything before the first `#[cfg(test)]`.
fn shipped(text: &str) -> &str {
    text.split("#[cfg(test)]").next().unwrap_or("")
}

/// A file that is all test code: the body of a `#[cfg(test)] mod tests;`.
fn is_test_file(rel: &str) -> bool {
    rel.rsplit('/').next() == Some("tests.rs")
}

/// Non-blank, non-comment lines of the shipped part of a source file.
fn code_lines(text: &str) -> usize {
    shipped(text)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("//") && !l.starts_with("/*") && !l.starts_with('*'))
        .count()
}

/// Lines of the shipped part that allow `too_many_lines`, with whether a `// size:` reason sits on the
/// same or the previous line.
fn escapes(text: &str) -> Vec<(usize, bool)> {
    let lines: Vec<&str> = shipped(text).lines().collect();
    let mut found = Vec::new();
    for (n, line) in lines.iter().enumerate() {
        if line.contains("allow(") && line.contains("too_many_lines") {
            let same = line.contains("// size:");
            let before = n.checked_sub(1).and_then(|p| lines.get(p)).is_some_and(|p| p.trim_start().starts_with("// size:"));
            found.push((n + 1, same || before));
        }
    }
    found
}

#[test]
fn counter_skips_comments_blanks_and_tests() {
    let text = "//! doc\n\nfn a() {}\n    // note\n/* block */\n/// doc\nfn b() {\n    1\n}\n#[cfg(test)]\nmod tests {\n    fn t() {}\n}\n";
    // `fn a() {}`, `fn b() {`, `1`, `}`
    assert_eq!(code_lines(text), 4);
    assert_eq!(code_lines(""), 0);
    assert_eq!(code_lines("fn a() {}"), 1);
}

#[test]
fn test_files_are_recognised_by_name() {
    assert!(is_test_file("src/wire/tests.rs"));
    assert!(is_test_file("tests.rs"));
    assert!(!is_test_file("src/wire/types.rs"));
    assert!(!is_test_file("src/wire/my_tests.rs"));
}

#[test]
fn escape_finder_wants_a_size_reason() {
    let text = "// size: one exhaustive match\n#[allow(clippy::too_many_lines)]\nfn a() {}\n#[allow(clippy::too_many_lines)] // size: why\nfn b() {}\n#[allow(clippy::too_many_lines)]\nfn c() {}\n#[cfg(test)]\n#[allow(clippy::too_many_lines)]\nmod tests {}\n";
    assert_eq!(escapes(text), vec![(2, true), (4, true), (6, false)]);
}

#[test]
fn skydive_size_limits() {
    let crates = skydive_crates();
    assert!(crates.len() >= 4, "found only {} Skydive crates", crates.len());
    let mut breaches = Vec::new();
    for krate in &crates {
        let name = krate.file_name().unwrap().to_string_lossy().into_owned();

        let clippy = std::fs::read_to_string(krate.join("clippy.toml")).unwrap_or_default();
        if !clippy.lines().any(|l| l.trim() == FUNCTION_LIMIT) {
            breaches.push(format!("{name}: clippy.toml lacks `{FUNCTION_LIMIT}`"));
        }

        let mut files = Vec::new();
        rust_files(&krate.join("src"), &mut files);
        assert!(!files.is_empty(), "{name}: no sources");
        let mut escape_count = 0;
        for file in &files {
            let text = std::fs::read_to_string(file).unwrap();
            let rel = file.strip_prefix(krate).unwrap().to_string_lossy().replace('\\', "/");
            if is_test_file(&rel) {
                continue;
            }
            let count = code_lines(&text);
            if count > FILE_LIMIT {
                breaches.push(format!("{name}/{rel}: {count} code lines (file limit {FILE_LIMIT})"));
            }
            let is_system = name == "portos-skydive-core" && rel.starts_with("src/systems/") && rel.matches('/').count() == 2;
            if is_system && count > SYSTEM_LIMIT {
                breaches.push(format!("{name}/{rel}: {count} code lines (system module limit {SYSTEM_LIMIT})"));
            }
            for (line, explained) in escapes(&text) {
                escape_count += 1;
                if !explained {
                    breaches.push(format!("{name}/{rel}:{line}: too_many_lines allow without a `// size:` reason"));
                }
            }
        }
        if escape_count > ESCAPE_LIMIT {
            breaches.push(format!("{name}: {escape_count} too_many_lines escapes (limit {ESCAPE_LIMIT})"));
        }
    }
    assert!(breaches.is_empty(), "{} Skydive size breaches:\n{}", breaches.len(), breaches.join("\n"));
}
