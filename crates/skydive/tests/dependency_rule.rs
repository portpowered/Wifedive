//! The dependency rule (library design 4.1, part 2 section 6.1), read from `cargo metadata`: the
//! engine (the facade `skydive` and the `portos-skydive-*` crates under it) depends on no Port OS
//! crate and on no add-on or consumer, but the listed edges that the engine carve removes. Desktop
//! control lives in the OS add-ons (`skydive-windows`), which the CLI pulls in per OS.
//!
//! Inside `portos-skydive`, the engine's modules (the ones step 4 of the platform plan moves out)
//! name none of the plugin's or the desktop's modules, but the listed ties (step 3 cuts them).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

/// The engine box.
const ENGINE: [&str; 8] = [
    "skydive",
    "portos-desktop-contract",
    "portos-skydive-core",
    "portos-skydive-transport",
    "portos-skydive-media",
    "portos-skydive-input",
    "portos-skydive-audio",
    "portos-skydive-overlay",
];

/// Edges that break the rule today and are still to go: the allowlist reaches empty with the engine
/// carve (library design section 12, steps 1, 3 and 4), a separate track. Each entry must still
/// exist: remove it when its edge goes. The direct `skydive → portos-windows-desktop` edge went
/// with `skydive-windows` (part 2, E1).
const ALLOWED: [(&str, &str); 4] = [
    // Step 1 removes it: the transport's typed errors become `skydive::Error` (same reasons).
    ("portos-skydive-transport", "portos-jsonrpc"),
    // Step 1 removes it: the facade's errors stop wrapping `RpcError`.
    ("skydive", "portos-jsonrpc"),
    // Step 3 removes it: `SendInput`, the hooks and the display list (Windows only, checked below).
    ("portos-skydive-input", "portos-windows-desktop"),
    // Steps 1 and 3 remove it: the session loop moves out of the plugin crate, its Windows parts to `skydive-windows`.
    ("skydive", "portos-skydive"),
];

/// One edge of the workspace graph: from, to, and the `cfg(...)` it is limited to.
#[derive(Debug)]
struct Edge {
    from: String,
    to: String,
    target: Option<String>,
}

/// The workspace's packages and their normal and build dependencies on other workspace packages.
fn graph() -> (BTreeSet<String>, Vec<Edge>) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--no-deps", "--offline"])
        .current_dir(&root)
        .output()
        .expect("cargo metadata runs");
    assert!(out.status.success(), "cargo metadata: {}", String::from_utf8_lossy(&out.stderr));
    let meta: Value = serde_json::from_slice(&out.stdout).unwrap();
    let packages = meta["packages"].as_array().unwrap();
    let members: BTreeSet<String> = packages.iter().map(|p| p["name"].as_str().unwrap().to_owned()).collect();
    let mut edges = Vec::new();
    for p in packages {
        for d in p["dependencies"].as_array().unwrap() {
            let to = d["name"].as_str().unwrap();
            if d["kind"].as_str() == Some("dev") || !members.contains(to) {
                continue;
            }
            edges.push(Edge {
                from: p["name"].as_str().unwrap().to_owned(),
                to: to.to_owned(),
                target: d["target"].as_str().map(str::to_owned),
            });
        }
    }
    (members, edges)
}

#[test]
fn the_engine_depends_on_no_port_os_crate_but_the_listed_ones() {
    let (members, edges) = graph();
    for e in ENGINE {
        assert!(members.contains(e), "{e} is not a workspace member any more: update ENGINE");
    }
    let bad: BTreeSet<(String, String)> = edges
        .iter()
        .filter(|e| ENGINE.contains(&e.from.as_str()) && !ENGINE.contains(&e.to.as_str()))
        .map(|e| (e.from.clone(), e.to.clone()))
        .filter(|(f, t)| !ALLOWED.contains(&(f.as_str(), t.as_str())))
        .collect();
    assert!(bad.is_empty(), "the engine depends on crates outside it: {bad:?}");
    let stale: Vec<_> = ALLOWED.iter().filter(|(f, t)| !edges.iter().any(|e| e.from == *f && e.to == *t)).collect();
    assert!(stale.is_empty(), "these allowed edges are gone; remove them from ALLOWED: {stale:?}");
}

#[test]
fn the_facade_has_no_direct_windows_desktop_edge_and_the_add_on_has_it_on_windows_only() {
    let (_, edges) = graph();
    let to = |from: &str, to: &str| edges.iter().filter(|e| e.from == from && e.to == to).collect::<Vec<_>>();
    // The direct edge only: on Windows the facade still reaches the Win32 crate through the allowed
    // engine edges above, until the engine carve.
    assert!(to("skydive", "portos-windows-desktop").is_empty(), "the facade must not depend on portos-windows-desktop directly");
    let desktop = to("skydive-windows", "portos-windows-desktop");
    assert!(!desktop.is_empty(), "skydive-windows drives the desktop through portos-windows-desktop");
    assert!(desktop.iter().all(|e| e.target.as_deref() == Some("cfg(windows)")), "{desktop:?}");
    // The CLI pulls the add-on in on Windows only, so it builds on every OS.
    let addon = to("skydive-cli", "skydive-windows");
    assert!(!addon.is_empty() && addon.iter().all(|e| e.target.as_deref() == Some("cfg(windows)")), "{addon:?}");
}

#[test]
fn off_windows_the_engine_builds_without_the_win32_crate() {
    let (_, edges) = graph();
    // Everything the facade reaches through edges that are not limited to Windows.
    let mut reached = BTreeSet::from(["skydive"]);
    let mut todo = vec!["skydive"];
    while let Some(from) = todo.pop() {
        for e in edges.iter().filter(|e| e.from == from && e.target.as_deref() != Some("cfg(windows)")) {
            if reached.insert(&e.to) {
                todo.push(&e.to);
            }
        }
    }
    assert!(reached.contains("portos-desktop-contract"), "the engine's keys come from the contract: {reached:?}");
    assert!(!reached.contains("portos-windows-desktop"), "{reached:?}");
}

/// The engine's modules inside `portos-skydive`, which step 4 of the platform plan
/// (`docs/skydive-platform-plan.md`, "P1 in seven small changes") moves to their own package: files
/// and directories under `crates/portos-skydive/src`.
const ENGINE_MODULES: [&str; 14] = [
    "session.rs",
    "session",
    "edge",
    "run_loop.rs",
    "run_loop",
    "rings.rs",
    "rings",
    "clock.rs",
    "clock",
    "latency",
    "recording.rs",
    "recording",
    "trace.rs",
    "trace",
];

/// What the engine's modules must not name: the plugin's and the desktop's modules of
/// `portos-skydive`, which stay behind when the engine moves, and Windows code.
const DESKTOP_NAMES: [&str; 8] = [
    "crate::os",
    "crate::deps",
    "crate::analytics",
    "crate::priority",
    "crate::ledger_file",
    "crate::build_info",
    "portos_windows_desktop",
    "portos_skydive_input::Monitor",
];

/// The engine's ties to them still to cut (step 3), as (file under `crates/portos-skydive/src`,
/// name). Each entry must still exist: remove it when its tie goes.
const ENGINE_TIES: [(&str, &str); 17] = [
    // The overlay's start, defined by the desktop's deps.
    ("session.rs", "crate::deps"),
    ("edge/overlay/fake.rs", "crate::deps"),
    // The low-level input hooks (`WindowsHooks`).
    ("edge/hooks.rs", "portos_skydive_input::Monitor"),
    // The session watch (`OsDesktop`) and the display grant's window probe (`OsProbe`).
    ("edge/desktop.rs", "crate::os"),
    ("edge/grant.rs", "crate::os"),
    // The screen change readings and prediction outcomes, defined by the Windows capture lane.
    ("edge/media.rs", "super::capture::change"),
    // Tool families, defined by the usage statistics; the tasks view's statistics and settings.
    ("edge/transport.rs", "crate::analytics"),
    ("edge/transport/sink.rs", "crate::analytics"),
    ("edge/transport/tools.rs", "crate::analytics"),
    ("edge/store/view.rs", "crate::analytics"),
    ("edge/store/view.rs", "crate::deps"),
    // The loop's high-resolution timer, thread priority and the store's atomic replace.
    ("edge/clock.rs", "crate::os"),
    ("run_loop.rs", "crate::priority"),
    ("edge/capture.rs", "crate::priority"),
    ("edge/store/disk.rs", "crate::os"),
    // The file retry helper, in the held-input file's module.
    ("edge/store/disk.rs", "crate::ledger_file"),
    // The build stamp each recording notes.
    ("trace/files.rs", "crate::build_info"),
];

/// The Windows edges still inside the engine's modules, which step 5 gathers in the Windows desktop
/// package: the overlay window and the avatar window watch of the capture lane.
const WINDOWS_FILES: [&str; 2] = ["edge/overlay/windows.rs", "edge/capture/avatar.rs"];

/// Every `.rs` file under `path`.
fn rust_files(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_dir() {
        for entry in std::fs::read_dir(path).unwrap() {
            rust_files(&entry.unwrap().path(), out);
        }
    } else if path.extension().is_some_and(|e| e == "rs") {
        out.push(path.to_owned());
    }
}

#[test]
fn the_engine_modules_name_no_desktop_module_but_the_listed_ties() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-skydive/src");
    let mut files = Vec::new();
    for module in ENGINE_MODULES {
        let path = src.join(module);
        assert!(path.exists(), "{module} is not in portos-skydive any more: update ENGINE_MODULES");
        rust_files(&path, &mut files);
    }
    let mut found = BTreeSet::new();
    for file in &files {
        let name = file.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
        if WINDOWS_FILES.contains(&name.as_str()) {
            continue;
        }
        let text = std::fs::read_to_string(file).unwrap();
        // Code only: a doc comment may still say where a thing came from.
        let code: Vec<&str> = text.lines().filter(|l| !l.trim_start().starts_with("//")).collect();
        for needle in DESKTOP_NAMES.iter().chain(ENGINE_TIES.iter().map(|(_, n)| n)) {
            if code.iter().any(|l| l.contains(needle)) {
                found.insert((name.clone(), (*needle).to_owned()));
            }
        }
    }
    let bad: Vec<_> = found.iter().filter(|(f, n)| !ENGINE_TIES.contains(&(f.as_str(), n.as_str()))).collect();
    assert!(bad.is_empty(), "the engine names desktop modules: {bad:?}");
    let stale: Vec<_> = ENGINE_TIES.iter().filter(|(f, n)| !found.contains(&((*f).to_owned(), (*n).to_owned()))).collect();
    assert!(stale.is_empty(), "these ties are cut; remove them from ENGINE_TIES: {stale:?}");
    for file in WINDOWS_FILES {
        assert!(src.join(file).is_file(), "{file} moved: update WINDOWS_FILES");
    }
}
