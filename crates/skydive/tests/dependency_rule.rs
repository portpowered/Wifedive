//! The dependency rule (library design 4.1, part 2 section 6.1), read from `cargo metadata`: the
//! engine (the facade `skydive`, the session engine `portos-skydive-session` and the
//! `portos-skydive-*` crates under them) depends on no Port OS crate and on no add-on or consumer,
//! but the listed edges that the engine carve removes. Desktop control lives in the OS add-ons
//! (`skydive-windows`, `skydive-linux`, on `portos-windows-desktop` and `portos-linux-desktop`),
//! which the CLI pulls in per OS, and the Wifedive worker (`portos-skydive`)
//! is a consumer of the session engine, never a dependency of the facade.
//!
//! The session engine's source names none of the worker's or the desktop's modules, and it has no
//! Windows desktop edge: its Windows adapters live in the Windows desktop package,
//! `skydive-windows`, behind the engine's own traits, and the sound devices in their own package,
//! `skydive-sound` (platform plan, P1 step 5).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

/// The engine box. `skydive-sound` (the system's microphone and speaker) is in it: the facade's
/// `microphone` opens one on Windows, and it depends on nothing but the audio crate.
const ENGINE: [&str; 11] = [
    "skydive",
    "portos-skydive-session",
    "portos-desktop-contract",
    "portos-skydive-core",
    "portos-skydive-transport",
    "portos-skydive-media",
    "portos-skydive-input",
    "portos-skydive-audio",
    "skydive-sound",
    "portos-skydive-overlay",
    "skydive-protocol",
];

/// Edges that break the rule today and are still to go: the allowlist reaches empty with the engine
/// carve (library design section 12, steps 1, 3 and 4), a separate track. Each entry must still
/// exist: remove it when its edge goes. The direct `skydive → portos-windows-desktop` edge went
/// with `skydive-windows` (part 2, E1), `skydive → portos-skydive` with the session engine's own
/// package (platform plan, P1 step 4), and `portos-skydive-session → portos-windows-desktop` and
/// `portos-skydive-input → portos-windows-desktop` with the Windows desktop package (P1 step 5).
const ALLOWED: [(&str, &str); 4] = [
    // Step 1 removes it: the transport's typed errors become `skydive::Error` (same reasons).
    ("portos-skydive-transport", "portos-jsonrpc"),
    // Step 1 removes it: the facade's errors stop wrapping `RpcError`.
    ("skydive", "portos-jsonrpc"),
    // Step 1 removes it: the session's `Refusal`s become `skydive::Error` (same reasons).
    ("portos-skydive-session", "portos-jsonrpc"),
    // Step 1 removes it: the display grant, window info and spotlight go behind a `Permission` the
    // desktop supplies (platform plan step 5 gathers them in the Windows desktop package).
    ("portos-skydive-session", "portos-computer-use"),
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
    // The direct edge only: on Windows the facade still reaches the Win32 crate through the
    // session engine's allowed `portos-computer-use` edge above, until the engine carve.
    assert!(to("skydive", "portos-windows-desktop").is_empty(), "the facade must not depend on portos-windows-desktop directly");
    let desktop = to("skydive-windows", "portos-windows-desktop");
    assert!(!desktop.is_empty(), "skydive-windows drives the desktop through portos-windows-desktop");
    assert!(desktop.iter().all(|e| e.target.as_deref() == Some("cfg(windows)")), "{desktop:?}");
    // The session engine and the input crate have no Windows desktop edge, direct or through the
    // add-on: `SendInput`, the hooks and the display list are the add-on's.
    for from in ["portos-skydive-session", "portos-skydive-input"] {
        for desktop in ["portos-windows-desktop", "skydive-windows"] {
            assert!(to(from, desktop).is_empty(), "{from} must not depend on {desktop}");
        }
    }
    // The sound devices: the session engine and the audio crate have no edge to them, and the
    // facade (its `microphone`) and the Windows desktop package (the session's `SystemAudio`) use
    // them on Windows only.
    for from in ["portos-skydive-session", "portos-skydive-audio"] {
        assert!(to(from, "skydive-sound").is_empty(), "{from} must not depend on skydive-sound");
    }
    for from in ["skydive", "skydive-windows"] {
        let sound = to(from, "skydive-sound");
        assert!(!sound.is_empty() && sound.iter().all(|e| e.target.as_deref() == Some("cfg(windows)")), "{from}: {sound:?}");
    }
    // The Wifedive worker wires the engine's Windows edges from the Windows desktop package, on
    // Windows only.
    let worker = to("portos-skydive", "skydive-windows");
    assert!(!worker.is_empty() && worker.iter().all(|e| e.target.as_deref() == Some("cfg(windows)")), "{worker:?}");
    // The CLI pulls the add-on in on Windows only, so it builds on every OS.
    let addon = to("skydive-cli", "skydive-windows");
    assert!(!addon.is_empty() && addon.iter().all(|e| e.target.as_deref() == Some("cfg(windows)")), "{addon:?}");
}

#[test]
fn the_facade_has_no_direct_linux_desktop_edge_and_the_add_on_has_it_on_linux_only() {
    let (_, edges) = graph();
    let to = |from: &str, to: &str| edges.iter().filter(|e| e.from == from && e.to == to).collect::<Vec<_>>();
    let linux = Some(r#"cfg(target_os = "linux")"#);
    // The direct edge only: on Linux the session engine reaches the X11 crate through the allowed
    // `portos-skydive-session → portos-computer-use` edge, until the engine carve.
    assert!(to("skydive", "portos-linux-desktop").is_empty(), "the facade must not depend on portos-linux-desktop directly");
    for from in ["skydive-linux", "portos-computer-use"] {
        let desktop = to(from, "portos-linux-desktop");
        assert!(!desktop.is_empty(), "{from} drives the X11 desktop through portos-linux-desktop");
        assert!(desktop.iter().all(|e| e.target.as_deref() == linux), "{desktop:?}");
    }
    // The CLI pulls the add-on in on Linux only.
    let addon = to("skydive-cli", "skydive-linux");
    assert!(!addon.is_empty() && addon.iter().all(|e| e.target.as_deref() == linux), "{addon:?}");
}

/// Everything `from` reaches through the edges `keep` keeps.
fn reached<'a>(edges: &'a [Edge], from: &'a str, keep: impl Fn(&Edge) -> bool) -> BTreeSet<&'a str> {
    let mut reached = BTreeSet::from([from]);
    let mut todo = vec![from];
    while let Some(from) = todo.pop() {
        for e in edges.iter().filter(|e| e.from == from && keep(e)) {
            if reached.insert(e.to.as_str()) {
                todo.push(&e.to);
            }
        }
    }
    reached
}

#[test]
fn the_facade_runs_calls_on_the_session_engine_without_the_wifedive_worker() {
    let (members, edges) = graph();
    assert!(members.contains("portos-skydive"), "the Wifedive worker is not a workspace member any more: update this test");
    // On every OS, Windows edges included.
    let reached = reached(&edges, "skydive", |_| true);
    assert!(reached.contains("portos-skydive-session"), "the facade runs its calls on the session engine: {reached:?}");
    assert!(!reached.contains("portos-skydive"), "the facade must not depend on the Wifedive worker: {reached:?}");
    // The worker is a consumer of the session engine.
    assert!(edges.iter().any(|e| e.from == "portos-skydive" && e.to == "portos-skydive-session"), "the worker drives the session engine");
}

#[test]
fn off_windows_the_engine_builds_without_the_win32_crate() {
    let (_, edges) = graph();
    // Everything the facade reaches through edges that are not limited to Windows.
    let reached = reached(&edges, "skydive", |e| e.target.as_deref() != Some("cfg(windows)"));
    assert!(reached.contains("portos-desktop-contract"), "the engine's keys come from the contract: {reached:?}");
    assert!(!reached.contains("portos-windows-desktop"), "{reached:?}");
    assert!(!reached.contains("skydive-sound"), "{reached:?}");
}

#[test]
fn off_linux_the_engine_builds_without_the_x11_crate() {
    let (_, edges) = graph();
    // Everything the facade reaches through edges that are not limited to Linux.
    let reached = reached(&edges, "skydive", |e| e.target.as_deref() != Some(r#"cfg(target_os = "linux")"#));
    assert!(!reached.contains("portos-linux-desktop"), "{reached:?}");
}

/// The session engine's source, every file of which is scanned.
const SESSION_SRC: &str = "../portos-skydive-session/src";

/// What the session engine must not name: the Wifedive worker's modules (should one of them move
/// in), the worker itself, and Windows desktop code.
const DESKTOP_NAMES: [&str; 9] = [
    "crate::os",
    "crate::deps",
    "crate::analytics",
    "crate::ledger_file",
    "crate::build_info",
    "portos_skydive::",
    "portos_windows_desktop",
    "skydive_windows",
    "skydive_sound",
];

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
fn the_session_engine_names_no_desktop_module() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join(SESSION_SRC);
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    assert!(files.len() > 50, "the session engine's source is not at {SESSION_SRC}: found {} files", files.len());
    let mut found = BTreeSet::new();
    for file in &files {
        let name = file.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
        let text = std::fs::read_to_string(file).unwrap();
        // Code only: a doc comment may still say where a thing came from.
        let code: Vec<&str> = text.lines().filter(|l| !l.trim_start().starts_with("//")).collect();
        for needle in DESKTOP_NAMES {
            if code.iter().any(|l| l.contains(needle)) {
                found.insert((name.clone(), (*needle).to_owned()));
            }
        }
    }
    assert!(found.is_empty(), "the engine names desktop modules: {found:?}");
}
