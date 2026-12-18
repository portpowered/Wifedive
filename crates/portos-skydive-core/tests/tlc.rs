//! Model-checks the reference TLA+ models in `docs/spec/tla` with TLC (core Task 8). The walks in
//! `tla_walks.rs` check the Rust core against the same invariants; this test checks the models
//! themselves, so a change to a `.tla` or `.cfg` file can be verified the same way.
//!
//! Ignored by default: it needs Java and the TLA+ tools, which CI does not install. To run it:
//!
//! ```text
//! # tla2tools.jar from https://github.com/tlaplus/tlaplus/releases
//! TLA2TOOLS_JAR=/path/to/tla2tools.jar cargo test -p portos-skydive-core --test tlc -- --ignored --nocapture
//! ```
//!
//! `java` must be on `PATH`. Without `TLA2TOOLS_JAR` or `java` the test prints why and passes. TLC
//! runs in a fresh temporary directory per model (its `states/` folder goes there), never in the
//! repository; the directory is removed afterwards.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;

const MODELS: [&str; 4] = ["SkydiveSession", "SkydiveMemory", "SkydiveInspect", "SkydiveClient"];

fn spec_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec/tla")
}

fn java_runs() -> bool {
    Command::new("java").arg("-version").output().is_ok_and(|o| o.status.success())
}

/// Runs TLC on one model; its output on failure.
fn check(jar: &Path, model: &str) -> Result<String, String> {
    let dir = std::env::temp_dir().join(format!("skydive-tlc-{}-{model}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let spec = spec_dir();
    let out = Command::new("java")
        .arg("-XX:+UseParallelGC")
        .arg("-cp")
        .arg(jar)
        .arg("tlc2.TLC")
        .arg("-workers")
        .arg("auto")
        .arg("-metadir")
        .arg(dir.join("states"))
        .arg("-config")
        .arg(spec.join(format!("{model}.cfg")))
        .arg(spec.join(format!("{model}.tla")))
        .current_dir(&dir)
        .output();
    let _ = std::fs::remove_dir_all(&dir);
    let out = out.map_err(|e| format!("java: {e}"))?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if out.status.success() && text.contains("No error has been found") { Ok(text) } else { Err(text) }
}

#[test]
#[ignore = "needs java and TLA2TOOLS_JAR; see the module docs"]
fn the_reference_tla_models_pass_tlc() {
    let Some(jar) = std::env::var_os("TLA2TOOLS_JAR").map(PathBuf::from) else {
        eprintln!("skipped: TLA2TOOLS_JAR is not set");
        return;
    };
    if !java_runs() {
        eprintln!("skipped: java is not on PATH");
        return;
    }
    let failed: Vec<String> = MODELS
        .iter()
        .filter_map(|m| match check(&jar, m) {
            Ok(_) => {
                eprintln!("{m}: no error found");
                None
            }
            Err(out) => Some(format!("{m}:\n{out}")),
        })
        .collect();
    assert!(failed.is_empty(), "TLC found errors:\n{}", failed.join("\n"));
}
