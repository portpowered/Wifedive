//! The Skydive guides against the code: every `robot.toml` example is one `--config` accepts, and
//! every `data.reason` the CLI can emit is in the guide's reason table (and only those).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use skydive_roborock::config::RobotConfig;

const GUIDES: [&str; 2] = ["docs/guides/skydive-library.md", "docs/guides/skydive-cloud-vm.md"];

/// The ```` ```toml ```` blocks that set `robot`, with the line each starts on.
fn robot_tomls(text: &str) -> Vec<(usize, String)> {
    let mut blocks = Vec::new();
    let mut open: Option<(usize, String)> = None;
    for (n, line) in text.lines().enumerate() {
        match &mut open {
            None if line.trim_start().starts_with("```toml") => open = Some((n + 1, String::new())),
            Some(_) if line.trim_start().starts_with("```") => {
                let (at, body) = open.take().unwrap();
                if body.lines().any(|l| l.trim_start().starts_with("robot =")) {
                    blocks.push((at, body));
                }
            }
            Some((_, body)) => {
                body.push_str(line);
                body.push('\n');
            }
            None => {}
        }
    }
    blocks
}

#[test]
fn robot_toml_examples_in_the_guides_are_valid() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut checked = 0;
    let mut bad = Vec::new();
    for guide in GUIDES {
        let text = std::fs::read_to_string(root.join(guide)).unwrap();
        for (at, body) in robot_tomls(&text) {
            checked += 1;
            if let Err(e) = RobotConfig::parse(&body) {
                bad.push(format!("{guide}:{at}: {e}"));
            }
        }
    }
    assert!(checked >= 2, "found only {checked} robot.toml examples");
    assert!(bad.is_empty(), "invalid robot.toml examples:\n{}", bad.join("\n"));
}

/// Calls that build a typed failure; the upper-case string literals inside one are reasons.
const FAILURE_CALLS: [&str; 7] =
    ["Failure::new(", "Failure::other(", "invalid_config(", "chatgpt_not_signed_in(", "Self::new(", "Self::other(", "reason(\""];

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

/// The text of the call starting at `start` (just past its `(`), up to its matching `)`.
fn call_args(text: &str, start: usize) -> &str {
    let mut depth = 1;
    for (i, c) in text[start..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return &text[start..start + i];
                }
            }
            _ => {}
        }
    }
    &text[start..]
}

/// `"UPPER_CASE"` literals in `args`.
fn reasons_in(args: &str, out: &mut BTreeSet<String>) {
    for (i, part) in args.split('"').enumerate() {
        let reason = part.len() >= 4
            && part.starts_with(|c: char| c.is_ascii_uppercase())
            && part.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
        if i % 2 == 1 && reason {
            out.insert(part.to_owned());
        }
    }
}

/// Every reason the shipped code (not its unit tests) can put in a failure.
fn emitted_reasons() -> BTreeSet<String> {
    let mut files = Vec::new();
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    rust_files(&here.join("src"), &mut files);
    // The run's shared plumbing, whose failures this binary reports too.
    for shared in ["exit.rs", "log.rs", "relay.rs"] {
        files.push(here.join("../droid-runner/src").join(shared));
    }
    let mut reasons = BTreeSet::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        let shipped = text.split("#[cfg(test)]").next().unwrap();
        for call in FAILURE_CALLS {
            for (at, _) in shipped.match_indices(call) {
                reasons_in(call_args(shipped, at + call.len()), &mut reasons);
            }
        }
    }
    reasons
}

/// The reasons in the guide's "Error reasons" table.
fn documented_reasons() -> BTreeSet<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let text = std::fs::read_to_string(root.join(GUIDES[0])).unwrap();
    let section = text.split("#### Error reasons").nth(1).expect("no \"#### Error reasons\" section");
    section
        .lines()
        .skip(1)
        .take_while(|l| !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix("| `")?.split('`').next().map(str::to_owned))
        .collect()
}

#[test]
fn every_error_reason_is_documented() {
    let emitted = emitted_reasons();
    assert!(emitted.len() >= 20, "found only {} reasons; is the scan broken? {emitted:?}", emitted.len());
    for expected in ["USAGE", "TOKEN_EXPIRED", "LINK_REVOKED", "PIN_FILE_INVALID", "TURN_NO_ANSWER", "CALL_FAILED"] {
        assert!(emitted.contains(expected), "the scan missed {expected}: {emitted:?}");
    }
    let documented = documented_reasons();
    let missing: Vec<_> = emitted.difference(&documented).collect();
    let stale: Vec<_> = documented.difference(&emitted).collect();
    assert!(missing.is_empty(), "reasons the code emits but {} does not list: {missing:?}", GUIDES[0]);
    assert!(stale.is_empty(), "reasons {} lists but the code never emits: {stale:?}", GUIDES[0]);
}
