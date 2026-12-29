//! Structural rules for the core crate, checked by scanning its sources.
#![allow(clippy::disallowed_methods, clippy::indexing_slicing, clippy::arithmetic_side_effects, clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            rs_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

fn files_under(rel: &str) -> Vec<PathBuf> {
    let mut v = Vec::new();
    rs_files(&root().join(rel), &mut v);
    assert!(!v.is_empty(), "no sources under {rel}");
    v
}

#[test]
fn dependencies_are_exactly_serde_serde_json_flate2_the_protocol_and_dev_toml_and_self_sim() {
    let text = fs::read_to_string(root().join("Cargo.toml")).unwrap();
    let doc: toml::Table = text.parse().unwrap();
    let mut deps: Vec<&str> = doc["dependencies"].as_table().unwrap().keys().map(String::as_str).collect();
    deps.sort_unstable();
    assert_eq!(deps, ["flate2", "serde", "serde_json", "skydive-protocol"]);
    // Dev: toml, and the crate itself with `sim` (so plain test and clippy runs cover the sim).
    let dev = doc["dev-dependencies"].as_table().unwrap();
    let mut names: Vec<&str> = dev.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(names, ["portos-skydive-core", "toml"]);
    let me = dev["portos-skydive-core"].as_table().unwrap();
    assert_eq!(me["path"].as_str(), Some("."));
    assert_eq!(me["features"].as_array().unwrap().iter().filter_map(|f| f.as_str()).collect::<Vec<_>>(), ["sim"]);
}

// ---------------------------------------------------------------------------------------------
// System imports: a small path scanner
// ---------------------------------------------------------------------------------------------

/// What a system module may name inside the crate (global constraints): never another system, never
/// the schedule, and of `wire` only `wire::types`.
const SYSTEM_MAY_USE: [&str; 9] = ["ids", "time", "bounded", "check", "fresh", "telemetry", "effects", "input", "metrics"];

const fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// `src` with comments, string literals and char literals blanked to spaces (newlines kept).
fn strip(src: &str) -> String {
    let c: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let blank = |out: &mut String, from: &[char]| from.iter().for_each(|&ch| out.push(if ch == '\n' { '\n' } else { ' ' }));
    while i < c.len() {
        let rest = &c[i..];
        let (skip, keep) = if rest.starts_with(&['/', '/']) {
            (rest.iter().position(|&ch| ch == '\n').unwrap_or(rest.len()), false)
        } else if rest.starts_with(&['/', '*']) {
            (rest.windows(2).position(|w| w == ['*', '/']).map_or(rest.len(), |p| p + 2), false)
        } else if rest[0] == '"'
            || (rest[0] == 'r' && (i == 0 || !is_ident(c[i - 1])) && rest.get(1).is_some_and(|&ch| ch == '"' || ch == '#'))
        {
            // A string or raw string: find its end.
            let hashes = if rest[0] == 'r' { rest[1..].iter().take_while(|&&ch| ch == '#').count() } else { 0 };
            let open = if rest[0] == 'r' { 1 + hashes } else { 0 };
            if rest.get(open) == Some(&'"') {
                let mut j = open + 1;
                loop {
                    match rest.get(j) {
                        None => break,
                        Some('\\') if rest[0] != 'r' => j += 2,
                        Some('"') if rest[j + 1..].iter().take(hashes).filter(|&&ch| ch == '#').count() == hashes => {
                            j += 1 + hashes;
                            break;
                        }
                        Some(_) => j += 1,
                    }
                }
                (j.min(rest.len()), false)
            } else {
                (1, true)
            }
        } else if rest[0] == '\'' && rest.get(1) == Some(&'\\') {
            (rest[2..].iter().position(|&ch| ch == '\'').map_or(rest.len(), |p| p + 3), false)
        } else if rest[0] == '\'' && rest.get(2) == Some(&'\'') {
            (3, false)
        } else {
            (1, true)
        };
        if keep {
            out.extend(&rest[..skip]);
        } else {
            blank(&mut out, &rest[..skip]);
        }
        i += skip;
    }
    out
}

/// One `use` tree, whitespace-normalized, expanded into full paths (`a::{b, c::d}` → `a::b`, `a::c::d`).
fn expand(tree: &str) -> Vec<String> {
    let tree = tree.trim();
    let Some(open) = tree.find('{') else {
        let path = tree.split(" as ").next().unwrap_or(tree).trim();
        return if path.is_empty() { Vec::new() } else { vec![path.to_string()] };
    };
    let prefix = &tree[..open];
    let inner = &tree[open + 1..tree.rfind('}').unwrap_or(tree.len())];
    let (mut parts, mut depth, mut start) = (Vec::new(), 0i32, 0);
    for (k, ch) in inner.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&inner[start..k]);
                start = k + 1;
            }
            _ => {}
        }
    }
    parts.push(&inner[start..]);
    parts
        .into_iter()
        .flat_map(expand)
        .map(|p| if p == "self" { prefix.trim_end_matches("::").to_string() } else { format!("{prefix}{p}") })
        .collect()
}

/// `mod name {` at `i` (on the `mod`): the name and the index just after the `{`; `None` for
/// `mod name;`.
fn mod_header(c: &[char], i: usize) -> Option<(String, usize)> {
    let skip_ws = |mut j: usize| {
        while c.get(j).is_some_and(|ch| ch.is_whitespace()) {
            j += 1;
        }
        j
    };
    let j = skip_ws(i + 3);
    let name: String = c[j..].iter().take_while(|&&ch| is_ident(ch)).collect();
    let j = skip_ws(j + name.chars().count());
    (c.get(j) == Some(&'{')).then_some((name, j + 1))
}

/// A `use` statement's tree with whitespace normalized, ready for [`expand`].
fn normalize_use(stmt: &str) -> String {
    let stmt = stmt.split_whitespace().collect::<Vec<_>>().join(" ").replace(" ::", "::").replace(":: ", "::");
    stmt.replace("{ ", "{").replace(" }", "}").replace(" ,", ",").replace(", ", ",")
}

/// Every crate-relative path a source file names (in `use` trees and inline), with the module it is
/// named from. `module` is the file's own module path, e.g. `["systems", "guard"]`.
fn paths_named(src: &str, module: &[&str]) -> Vec<(String, Vec<String>)> {
    let text = strip(src);
    let c: Vec<char> = text.chars().collect();
    let mut mods: Vec<(usize, String)> = Vec::new();
    let mut depth = 0usize;
    let mut found = Vec::new();
    let here = |mods: &[(usize, String)]| -> Vec<String> {
        module.iter().map(|s| (*s).to_string()).chain(mods.iter().map(|(_, n)| n.clone())).collect()
    };
    let word_at = |i: usize, w: &str| -> bool {
        let n = w.chars().count();
        (i == 0 || !(is_ident(c[i - 1]) || c[i - 1] == ':'))
            && c.len() >= i + n
            && c[i..i + n].iter().copied().eq(w.chars())
            && c.get(i + n).is_none_or(|&ch| !is_ident(ch))
    };
    let mut i = 0;
    while i < c.len() {
        if word_at(i, "mod") {
            if let Some((name, after)) = mod_header(&c, i) {
                depth += 1;
                mods.push((depth, name));
                i = after;
                continue;
            }
        } else if word_at(i, "use") {
            let end = c[i..].iter().position(|&ch| ch == ';').map_or(c.len(), |p| i + p);
            let stmt = normalize_use(&c[i + 3..end].iter().collect::<String>());
            for p in expand(&stmt) {
                found.push((p, here(&mods)));
            }
            i = end + 1;
            continue;
        } else if word_at(i, "crate") || word_at(i, "super") || word_at(i, "self") {
            let path: String = c[i..].iter().take_while(|&&ch| is_ident(ch) || ch == ':').collect();
            if path.contains("::") {
                i += path.chars().count();
                found.push((path.trim_end_matches(':').to_string(), here(&mods)));
                continue;
            }
        }
        match c[i] {
            '{' => depth += 1,
            '}' => {
                if mods.last().is_some_and(|(d, _)| *d == depth) {
                    mods.pop();
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
        i += 1;
    }
    found
}

/// The crate path `path` names from module `from`, or `None` for one outside the crate (`std`, a
/// dependency) or one that climbs out of the crate.
fn resolve(path: &str, from: &[String]) -> Option<Result<Vec<String>, String>> {
    let segs: Vec<&str> = path.split("::").collect();
    let (base, rest): (Vec<String>, &[&str]) = match segs[0] {
        "crate" => (Vec::new(), &segs[1..]),
        "self" => (from.to_vec(), &segs[1..]),
        "super" => {
            let ups = segs.iter().take_while(|s| **s == "super").count();
            if ups > from.len() {
                return Some(Err(format!("{path}: climbs out of the crate")));
            }
            (from[..from.len() - ups].to_vec(), &segs[ups..])
        }
        _ => return None,
    };
    Some(Ok(base.into_iter().chain(rest.iter().map(|s| (*s).to_string())).collect()))
}

/// Paths in `src` (the source of system module `module`) that break the import rule. A system's
/// own paths are its first two segments (`systems::memory`), so a child module of it (its unit
/// tests, `commands::answers`) may use the rest of the system.
fn forbidden_system_paths(src: &str, module: &[&str]) -> Vec<String> {
    let own: Vec<String> = module.iter().take(2).map(|s| (*s).to_string()).collect();
    let mut bad = Vec::new();
    for (path, from) in paths_named(src, module) {
        let abs = match resolve(&path, &from) {
            None => continue,
            Some(Err(e)) => {
                bad.push(e);
                continue;
            }
            Some(Ok(abs)) => abs,
        };
        let allowed = abs.starts_with(&own)
            || abs.first().is_some_and(|s| SYSTEM_MAY_USE.contains(&s.as_str()))
            || (abs.first().is_some_and(|s| s == "wire") && abs.get(1).is_some_and(|s| s == "types"));
        if !allowed {
            bad.push(format!("{path} (= crate::{})", abs.join("::")));
        }
    }
    bad
}

#[test]
fn the_path_scanner_catches_every_spelling() {
    let m = ["systems", "guard"];
    let bad = |src: &str| forbidden_system_paths(src, &m);
    // Allowed.
    for ok in [
        "use crate::ids::FrameSeq;",
        "use crate::{ids::Epoch, time::{MonoTime, Now}, wire::types::Out};",
        "use crate::input::{self, bus::{Interrupt, InterruptLane}};",
        "use crate::wire::types::{\n    InputNack,\n    NackScope,\n};",
        "fn f() -> crate::time::MonoTime { todo!() }",
        "mod tests { use super::*; use super::Guard; fn f() { let _ = crate::fresh::InputContext::new(); } }",
        "use core::mem; use std::fmt; use serde_json::Value;",
        "// use crate::schedule::Schedule;\nconst S: &str = \"crate::systems::commands\";",
        "fn f<'a>(x: &'a u8) -> char { let _ = '\"'; 'x' } use crate::check::Violation;",
    ] {
        assert_eq!(bad(ok), Vec::<String>::new(), "{ok}");
    }
    // Forbidden: another system, the schedule, other wire modules, however spelled.
    for (src, n) in [
        ("use crate::systems::commands::Commands;", 1),
        ("use crate::schedule::ORDER;", 1),
        ("use crate::{ids::Epoch, systems::commands};", 1),
        ("use crate::{\n    systems::{\n        commands::Commands,\n        inspect::Inspect,\n    },\n    schedule,\n};", 3),
        ("use crate::wire::encode;", 1),
        ("use crate::wire::{types::Out, decode_text};", 1),
        ("use super::commands::Commands;", 1),
        ("use super::super::schedule::Schedule;", 1),
        ("fn f() { crate::schedule::ORDER; crate::systems::inspect::Inspect::new(); }", 2),
        ("fn f() { let _ = super::review::Review::new(); }", 1),
        ("mod tests { fn f() { super::super::batches::Batches::new(); } }", 1),
        ("use super::super::super::x;", 1),
        ("pub(crate) use crate::systems::tools as t;", 1),
    ] {
        assert_eq!(bad(src).len(), n, "{src}: {:?}", bad(src));
    }
    // A child module file (`systems/guard/tests.rs`) may use its system, and no other.
    let child = |src: &str| forbidden_system_paths(src, &["systems", "guard", "tests"]);
    assert_eq!(child("use super::*; use super::Guard; use crate::systems::guard::x;"), Vec::<String>::new());
    assert_eq!(child("use super::super::commands::Commands; use crate::systems::review;").len(), 2);
}

#[test]
fn nested_system_mod_files_are_scanned() {
    // A nested `mod.rs` is its directory's module, so `super` is the memory system here.
    let nested = Path::new("memory/helpers/mod.rs");
    assert_eq!(system_module(nested), ["systems", "memory", "helpers"]);
    assert_eq!(system_module(Path::new("memory/mod.rs")), ["systems", "memory"]);
    assert_eq!(system_module(Path::new("memory/tests.rs")), ["systems", "memory", "tests"]);
    let in_nested = |src: &str| scan_system_file(nested, src);
    assert_eq!(in_nested("use super::Memory; use super::*; use crate::systems::memory::x;"), Vec::<String>::new());
    assert_eq!(in_nested("use super::super::commands::Commands;").len(), 1);
    assert_eq!(in_nested("use crate::systems::guard::Guard;").len(), 1);
    assert_eq!(scan_system_file(Path::new("mod.rs"), "use crate::systems::guard::Guard;"), Vec::<String>::new());
}

/// The module path of `rel`, a file under `src/systems`: `memory/tests.rs` is
/// `systems::memory::tests`, and a `mod.rs` is the module of its directory
/// (`memory/helpers/mod.rs` is `systems::memory::helpers`).
fn system_module(rel: &Path) -> Vec<String> {
    let rel = if rel.file_name().is_some_and(|n| n == "mod.rs") { rel.parent().unwrap().to_path_buf() } else { rel.with_extension("") };
    let mut module = vec!["systems".to_string()];
    module.extend(rel.components().map(|c| c.as_os_str().to_string_lossy().to_string()));
    module
}

fn scan_system_file(rel: &Path, src: &str) -> Vec<String> {
    // `systems/mod.rs` declares the systems and holds none; every other file is scanned.
    if rel == Path::new("mod.rs") {
        return Vec::new();
    }
    let module = system_module(rel);
    let module: Vec<&str> = module.iter().map(String::as_str).collect();
    forbidden_system_paths(src, &module)
}

#[test]
fn systems_use_only_the_shared_modules() {
    let systems = root().join("src").join("systems");
    for f in files_under("src/systems") {
        let rel = f.strip_prefix(&systems).unwrap();
        let text = fs::read_to_string(&f).unwrap();
        let bad = scan_system_file(rel, &text);
        assert!(bad.is_empty(), "{}: forbidden paths: {bad:?}", f.display());
    }
}

/// Phase C reaches into one system only: it tells Text Input the event id of each
/// `input.text.append` it encoded (spec 3.2). Nothing else in phase C calls a system.
#[test]
fn phase_c_calls_no_system_but_text_input_submitted() {
    const SYSTEMS: [&str; 12] =
        ["context", "guard", "batches", "commands", "inspect", "review", "memory", "history", "safety", "tools", "text_input", "lifecycle"];
    let text = strip(&fs::read_to_string(root().join("src/schedule/phase_c.rs")).unwrap());
    let mut calls = Vec::new();
    for system in SYSTEMS {
        let needle = format!("self.{system}.");
        let mut rest = text.as_str();
        while let Some(at) = rest.find(&needle) {
            let after = &rest[at + needle.len()..];
            let method: String = after.chars().take_while(|c| is_ident(*c)).collect();
            calls.push(format!("{system}.{method}"));
            rest = after;
        }
    }
    assert_eq!(calls, ["text_input.submitted"], "phase C may call only text_input.submitted");
}

#[test]
fn order_matches_the_spec_table() {
    use portos_skydive_core::schedule::ORDER;
    let spec = fs::read_to_string(root().join("../../docs/skydive-core-spec.md")).unwrap();
    let start = spec.find("| # | System | Plan id |").expect("the ORDER table in spec 2.2");
    let ids: Vec<String> = spec[start..]
        .lines()
        .skip(2)
        .take_while(|l| l.starts_with('|'))
        .map(|l| l.split('|').nth(3).unwrap().split_whitespace().next().unwrap().to_string())
        .collect();
    let order: Vec<&str> = ORDER.iter().map(|s| s.plan_id()).collect();
    assert_eq!(ids, order);
}

#[test]
fn serde_json_value_stays_in_wire() {
    let wire = root().join("src").join("wire");
    for f in files_under("src") {
        if f.starts_with(&wire) {
            continue;
        }
        let text = fs::read_to_string(&f).unwrap();
        assert!(!text.contains("serde_json::Value"), "{}: serde_json::Value outside wire", f.display());
        for line in text.lines() {
            let l = line.trim_start();
            let imports_value =
                l.starts_with("use serde_json") && l.split(|c: char| !c.is_alphanumeric() && c != '_').any(|w| w == "Value");
            assert!(!imports_value, "{}: Value imported outside wire: {l}", f.display());
        }
    }
}

#[test]
fn every_system_has_a_size_assertion() {
    let systems = root().join("src").join("systems");
    for f in files_under("src/systems") {
        // `systems/mod.rs` holds no system, and a system's unit-test module (`memory/tests.rs`)
        // holds no state.
        if f.strip_prefix(&systems).unwrap() == Path::new("mod.rs") || f.file_name().is_some_and(|n| n == "tests.rs") {
            continue;
        }
        let text = fs::read_to_string(&f).unwrap();
        assert!(text.contains("size_of::<"), "{}: missing size assertion", f.display());
    }
}

/// The real-session recordings are not in the repository (they live in the private goldens
/// folder, `tests/support/private_goldens.rs`); only the synthetic set is, each scenario marked so.
#[test]
fn the_repository_holds_only_the_synthetic_goldens() {
    assert!(!root().join("tests").join("goldens").exists(), "tests/goldens: recordings of real sessions belong in the private goldens");
    let dir = root().join("tests").join("goldens-synthetic");
    let manifests: Vec<_> = fs::read_dir(&dir).unwrap().flatten().map(|e| e.path().join("manifest.json")).filter(|p| p.is_file()).collect();
    assert_eq!(manifests.len(), 3);
    for m in manifests {
        let text = fs::read_to_string(&m).unwrap();
        assert!(text.contains("\"synthetic\"") && text.contains("SYNTHETIC."), "{}: not marked synthetic", m.display());
    }
}

/// Spec 9: every 8 guarantee is named in the golden comparator (`tests/support/order.rs`), with a
/// function of its own that `check` runs.
#[test]
fn every_wire_order_guarantee_is_named_in_the_golden_comparator() {
    let spec = fs::read_to_string(root().join("../../docs/skydive-core-spec.md")).unwrap();
    let start = spec.find("## 8. Wire-order guarantees").expect("spec 8");
    let end = spec[start..].find("## 9.").map_or(spec.len(), |e| start + e);
    let ids: Vec<&str> =
        spec[start..end].lines().filter_map(|l| l.strip_prefix("| O")).filter_map(|l| l.split('|').next()).map(str::trim).collect();
    assert_eq!(ids, ["1", "2", "3", "4", "5", "6", "7"]);
    let comparator = fs::read_to_string(root().join("tests").join("support").join("order.rs")).unwrap();
    for n in ids {
        assert!(comparator.contains(&format!("fn o{n}(")), "O{n} has no check in the golden comparator");
        assert!(comparator.contains(&format!("o{n}(&outs)")) || comparator.contains(&format!("o{n}(run")), "check() does not run O{n}");
    }
}

/// Wave 3 Q7: the overlay crate's pure modules (every source file but `os.rs`: the scene, ink,
/// rasteriser, text, selection and groups) name no Windows type and hold no `unsafe`; the window
/// and its `unsafe` live in its `os.rs` alone.
#[test]
fn overlay_pure_modules_name_no_windows_type() {
    const WINDOWS: [&str; 10] = ["windows_sys", "windows::", "Win32", "HWND", "HDC", "HBITMAP", "HFONT", "HGDIOBJ", "BITMAPINFO", "unsafe"];
    let src = root().join("../portos-skydive-overlay/src");
    let mut dirs = vec![src.clone()];
    let mut seen = 0;
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            if path.extension().is_none_or(|x| x != "rs") || path.file_name().is_some_and(|n| n == "os.rs") {
                continue;
            }
            let text = strip(&fs::read_to_string(&path).unwrap());
            let found: Vec<&str> = WINDOWS.iter().copied().filter(|w| text.contains(w)).collect();
            assert!(found.is_empty(), "overlay {} names {found:?}", path.strip_prefix(&src).unwrap().display());
            seen += 1;
        }
    }
    assert!(seen >= 6, "found only {seen} overlay source files");
}
