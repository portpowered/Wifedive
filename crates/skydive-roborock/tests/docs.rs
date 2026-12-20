//! Every `robot.toml` example in the Skydive guides is one `--config` accepts.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;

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
