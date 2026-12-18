//! The Skydive coverage matrix (wire Task 27): `docs/skydive-test-matrix.md` has a row for every
//! row of the Wifedive CX §3 to §6 (`docs/wifedive-cx.md`), every key of the `wifedive` plugin's
//! `[config]` (`docs/reference/config.md`) and every error in `docs/reference/errors.md` a Skydive
//! call can give, and nothing else. A CX row or config key also carries a hash of its whole text,
//! so any change to it fails here until its row is looked at again. Each row names how it is covered:
//!
//! - `automated`: at least one test by `path::name` that runs with `cargo test` (not ignored);
//! - `owner-run`: a live test, `#[ignore]`d and run by the owner by hand;
//! - `hand`: a step of `docs/skydive-hand-tests.md` (`H<n>`), with the reason no test can do it.
//!
//! A named test must be a `#[test]` (or `#[tokio::test]`) function in a file cargo compiles. Every
//! hand step must be named by a row. All the problems are reported at once, like the core's
//! `ROW_TESTS` (`portos-skydive-core/tests/spec_tables.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Errors the setup window gives that no errors.md paragraph names as Wifedive's: its screen step.
const EXTRA_ERRORS: [&str; 1] = ["DISPLAY_NOT_CONFIRMED"];

const KINDS: [&str; 3] = ["automated", "owner-run", "hand"];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &str) -> String {
    std::fs::read_to_string(repo().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// Markdown down to its words: no emphasis, code marks or link targets, single spaces.
fn clean(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let Some(close) = rest[open..].find("](").map(|i| open + i) else { break };
        let Some(end) = rest[close..].find(')').map(|i| close + i) else { break };
        out.push_str(&rest[..open]);
        out.push_str(&rest[open + 1..close]);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    let plain: String = out.chars().filter(|c| !matches!(c, '*' | '`')).collect();
    plain.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A row's name: `text` up to the first of `seps`, without trailing punctuation. The name only
/// finds the row; the hash of the whole text is what notices a change.
fn cut(text: &str, seps: &[&str]) -> String {
    let end = seps.iter().filter_map(|s| text.find(s)).min().unwrap_or(text.len());
    text[..end].trim_end_matches(['.', ';', ':', ',']).trim().to_owned()
}

/// FNV-1a over the cleaned text, as 8 hex digits: short enough for a table cell.
fn hash(text: &str) -> String {
    let h = clean(text).bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    format!("{:08x}", h >> 32)
}

/// The cells of a table line.
fn cells(line: &str) -> Vec<&str> {
    line.trim().trim_start_matches('|').trim_end_matches('|').split('|').map(str::trim).collect()
}

/// The CX sections 3 to 6 (`## 3. …`, `### 3.1 …`): their name (`§3.1`) and lines.
fn cx_sections(cx: &str) -> Vec<(String, Vec<&str>)> {
    let mut sections: Vec<(String, Vec<&str>)> = Vec::new();
    let mut open = false;
    for line in cx.lines() {
        if let Some(title) = line.strip_prefix("### ").or_else(|| line.strip_prefix("## ")) {
            let number = title.split([' ', '.']).next().unwrap_or("");
            let sub = title.strip_prefix(number).and_then(|t| t.strip_prefix('.')).and_then(|t| t.split(' ').next());
            open = matches!(number, "3" | "4" | "5" | "6");
            if open {
                let name = match sub.filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())) {
                    Some(sub) => format!("§{number}.{sub}"),
                    None => format!("§{number}"),
                };
                sections.push((name, Vec::new()));
            }
        } else if open {
            sections.last_mut().unwrap().1.push(line);
        }
    }
    sections
}

/// A list item's text, when `line` starts one (`- ` or `1. `).
fn list_item(line: &str) -> Option<&str> {
    line.strip_prefix("- ").or_else(|| {
        let digits = line.find(". ").filter(|&i| i > 0 && line[..i].chars().all(|c| c.is_ascii_digit()));
        digits.map(|i| &line[i + 2..])
    })
}

/// A section's rows, (name, whole text): its table's rows (named by the first cell); else its list
/// items with their continuation lines; else its bold phrases (each with its whole paragraph).
fn section_rows(lines: &[&str]) -> Vec<(String, String)> {
    let (mut table, mut list, mut bold) = (Vec::new(), Vec::<(String, String)>::new(), Vec::new());
    let mut in_table = false;
    let mut in_item = false;
    let paragraphs: Vec<String> = lines.split(|l| l.trim().is_empty()).map(|p| p.join(" ")).collect();
    for line in lines {
        if line.starts_with('|') {
            let first = cells(line)[0];
            if in_table && !first.starts_with('-') {
                table.push((cut(&clean(first), &[", ", ": "]), (*line).to_owned()));
            }
            in_table = true;
            continue;
        }
        in_table = false;
        if let Some(item) = list_item(line) {
            list.push((cut(&clean(item), &[": ", "; ", ", ", ". "]), item.to_owned()));
            in_item = true;
        } else if in_item && line.starts_with(' ') && !line.trim().is_empty() {
            let text = &mut list.last_mut().unwrap().1;
            text.push(' ');
            text.push_str(line.trim());
        } else {
            in_item = false;
        }
        for phrase in line.split("**").skip(1).step_by(2) {
            let paragraph = paragraphs.iter().find(|p| p.contains(line.trim())).cloned().unwrap_or_default();
            bold.push((clean(phrase), paragraph));
        }
    }
    [table, list, bold].into_iter().find(|rows| !rows.is_empty()).unwrap_or_default()
}

/// What the matrix should have rows for: (section, row) → the hash of the row's text (`None` for
/// an error, whose paragraph may change without its coverage changing).
type Wanted = BTreeMap<(String, String), Option<String>>;

/// Every CX row.
fn cx_rows() -> Wanted {
    let cx = read("docs/wifedive-cx.md");
    let rows = cx_sections(&cx)
        .into_iter()
        .flat_map(|(name, lines)| section_rows(&lines).into_iter().map(move |(row, text)| ((name.clone(), row), Some(hash(&text)))));
    rows.collect()
}

/// The keys of the `wifedive` plugin's `[config]` table in config.md.
fn config_keys() -> Wanted {
    let config = read("docs/reference/config.md");
    let section = config.split("### `wifedive` plugin settings").nth(1).expect("config.md has the wifedive section");
    let section = section.split("\n### ").next().unwrap();
    let rows = section.lines().filter(|l| l.starts_with("| `"));
    rows.map(|l| (("config".to_owned(), clean(cells(l)[0])), Some(hash(l)))).collect()
}

/// The errors a Skydive call can give: the codes under errors.md's Skydive heading, the codes
/// whose paragraph names Wifedive or Skydive, the codes the CX §3 to §6 name, and [`EXTRA_ERRORS`].
fn skydive_errors() -> BTreeSet<String> {
    let errors = read("docs/reference/errors.md");
    let mut found = BTreeSet::new();
    let mut section = "";
    // Splitting at each line that starts with `#` takes one `#` off each heading: an error's
    // `#### `CODE`` becomes the block "### `CODE`…" (its heading and paragraph), a group's
    // `### Skydive` becomes "## Skydive", and a chapter's `## …` becomes "# …".
    for block in errors.split("\n#") {
        let heading = block.lines().next().unwrap_or("");
        if let Some(name) = heading.strip_prefix("## ").or_else(|| heading.strip_prefix("# ")) {
            section = name;
            continue;
        }
        let Some(code) = heading.strip_prefix("### `").and_then(|h| h.strip_suffix('`')) else { continue };
        let body = block.to_lowercase();
        if section == "Skydive" || body.contains("wifedive") || body.contains("skydive") {
            found.insert(code.to_owned());
        }
    }
    let headings: BTreeSet<String> =
        errors.lines().filter_map(|l| l.strip_prefix("#### `").and_then(|h| h.strip_suffix('`'))).map(str::to_owned).collect();
    let cx = read("docs/wifedive-cx.md");
    let named = cx_sections(&cx)
        .into_iter()
        .flat_map(|(_, lines)| lines.join("\n").split('`').skip(1).step_by(2).map(str::to_owned).collect::<Vec<_>>());
    found.extend(named.filter(|n| headings.contains(n)));
    found.extend(EXTRA_ERRORS.iter().map(|e| (*e).to_owned()));
    found
}

fn wanted() -> Wanted {
    let mut wanted = cx_rows();
    wanted.extend(config_keys());
    wanted.extend(skydive_errors().into_iter().map(|e| (("errors".to_owned(), e), None)));
    wanted
}

/// One row of the matrix.
struct Row {
    section: String,
    name: String,
    text: String,
    kind: String,
    refs: Vec<String>,
    why: String,
}

/// The matrix's rows, in order.
fn matrix() -> Vec<Row> {
    let matrix = read("docs/skydive-test-matrix.md");
    let rows = matrix.lines().filter(|l| l.starts_with("| ")).map(cells);
    let rows = rows.filter(|c| c.len() == 6 && (c[0].starts_with('§') || c[0] == "config" || c[0] == "errors"));
    rows.map(|c| Row {
        section: c[0].to_owned(),
        name: clean(c[1]),
        text: clean(c[2]),
        kind: c[3].to_owned(),
        refs: c[4].split(';').map(clean).filter(|r| !r.is_empty()).collect(),
        why: c[5].to_owned(),
    })
    .collect()
}

/// A test by `path::name`: whether it exists, and whether `cargo test` runs it.
#[derive(Debug, PartialEq)]
enum Test {
    Missing(String),
    Runs,
    Ignored,
}

fn test(reference: &str) -> Test {
    let Some((path, name)) = reference.split_once("::") else { return Test::Missing(format!("{reference}: not path::name")) };
    let Ok(source) = std::fs::read_to_string(repo().join(path)) else { return Test::Missing(format!("{path}: no such file")) };
    if !compiled(Path::new(path)) {
        return Test::Missing(format!("{path}: not a file cargo compiles (no target, no mod line)"));
    }
    let lines: Vec<&str> = source.lines().collect();
    let at = lines.iter().position(|l| {
        let l = l.trim_start().trim_start_matches("pub ").trim_start_matches("async ");
        l.starts_with(&format!("fn {name}("))
    });
    let Some(at) = at else { return Test::Missing(format!("{reference}: no fn {name} in {path}")) };
    // The attributes directly above the function, nothing between them and it.
    let attributes: Vec<&str> = lines[..at].iter().rev().map(|l| l.trim()).take_while(|l| l.starts_with("#[")).collect();
    if !attributes.iter().any(|a| *a == "#[test]" || a.starts_with("#[tokio::test")) {
        return Test::Missing(format!("{reference}: fn {name} has no #[test] or #[tokio::test] directly above it"));
    }
    if attributes.iter().any(|a| ignores(a)) { Test::Ignored } else { Test::Runs }
}

/// Whether an attribute makes `cargo test` skip the test in this build: `#[ignore]`, or a
/// `cfg_attr(…, ignore…)` whose condition holds. Only `not(debug_assertions)` is worked out (the
/// debug-only fake sign-in); any other condition counts as ignored.
fn ignores(attribute: &str) -> bool {
    if attribute.starts_with("#[ignore") {
        return true;
    }
    let Some(inner) = attribute.strip_prefix("#[cfg_attr(") else { return false };
    if !inner.contains("ignore") {
        return false;
    }
    if inner.starts_with("not(debug_assertions),") { !cfg!(debug_assertions) } else { true }
}

/// Whether cargo compiles `path` (relative to the repository): a crate root or test target, or a
/// module whose parent file declares it (`mod name;`), all the way up.
fn compiled(path: &Path) -> bool {
    let parts: Vec<String> = path.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let names: Vec<&str> = parts.iter().map(String::as_str).collect();
    if matches!(names.as_slice(), [_, _, "src", "lib.rs" | "main.rs"] | [_, _, "tests", _] | [_, _, "src", "bin", _]) {
        return true;
    }
    let (Some(file), Some(parent)) = (parts.last(), path.parent()) else { return false };
    let stem = file.trim_end_matches(".rs");
    let (module, holder_dir) = if stem == "mod" { (parts[parts.len() - 2].as_str(), parent.parent().unwrap()) } else { (stem, parent) };
    let declares = |candidate: &Path| {
        std::fs::read_to_string(repo().join(candidate)).is_ok_and(|s| s.lines().any(|l| l.contains(&format!("mod {module};"))))
    };
    let holder_name = holder_dir.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let mut candidates = vec![holder_dir.join("mod.rs"), holder_dir.with_file_name(format!("{holder_name}.rs"))];
    if holder_name == "src" {
        candidates.extend([holder_dir.join("lib.rs"), holder_dir.join("main.rs")]);
    }
    if holder_name == "tests" {
        let entries = std::fs::read_dir(repo().join(holder_dir)).into_iter().flatten().flatten();
        candidates.extend(entries.map(|e| holder_dir.join(e.file_name())).filter(|p| p.extension().is_some_and(|x| x == "rs")));
    }
    candidates.iter().filter(|c| c.as_path() != path).any(|c| declares(c) && compiled(c))
}

/// The hand steps: `## H<n>. …` headings in docs/skydive-hand-tests.md.
fn hand_steps() -> BTreeSet<String> {
    let hand = read("docs/skydive-hand-tests.md");
    let steps = hand.lines().filter_map(|l| l.strip_prefix("## H")).map(|l| l.split(['.', ' ']).next().unwrap_or("").to_owned());
    steps.map(|n| format!("H{n}")).collect()
}

/// What is wrong with one row's coverage.
fn row_problems(row: &Row, steps: &BTreeSet<String>) -> Vec<String> {
    let at = format!("{} \"{}\"", row.section, row.name);
    let mut problems = Vec::new();
    if !KINDS.contains(&row.kind.as_str()) {
        problems.push(format!("{at}: coverage {:?} is not one of {KINDS:?}", row.kind));
    }
    let (mut runs, mut ignored, mut hand) = (0, 0, 0);
    for r in &row.refs {
        if r.starts_with('H') && r[1..].chars().all(|c| c.is_ascii_digit()) {
            hand += 1;
            if !steps.contains(r) {
                problems.push(format!("{at}: {r} is not a step of docs/skydive-hand-tests.md"));
            }
        } else {
            match test(r) {
                Test::Runs => runs += 1,
                Test::Ignored => ignored += 1,
                Test::Missing(why) => problems.push(format!("{at}: {why}")),
            }
        }
    }
    let ok = match row.kind.as_str() {
        "automated" => runs > 0,
        "owner-run" => ignored > 0 && !row.why.is_empty(),
        "hand" => hand > 0 && !row.why.is_empty(),
        _ => true,
    };
    if !ok {
        problems.push(format!("{at}: {} needs {}", row.kind, needs(&row.kind)));
    }
    problems
}

fn needs(kind: &str) -> &'static str {
    match kind {
        "automated" => "a test that cargo test runs",
        "owner-run" => "an #[ignore]d live test and why it is not automated",
        _ => "a hand step (H<n>) and why it is not automated",
    }
}

/// What is wrong with the matrix as a whole: rows missing, extra, twice, or changed under it;
/// hand steps no row names.
fn table_problems(rows: &[Row], wanted: &Wanted, steps: &BTreeSet<String>) -> Vec<String> {
    let mut problems = Vec::new();
    let mut seen = BTreeSet::new();
    for row in rows {
        let key = (row.section.clone(), row.name.clone());
        match wanted.get(&key) {
            None => problems.push(format!("{} \"{}\": not a CX row, config key or Skydive error", key.0, key.1)),
            Some(Some(h)) if *h != row.text => {
                problems
                    .push(format!("{} \"{}\": its text changed (hash {h}, the matrix has {:?}): check its row", key.0, key.1, row.text));
            }
            Some(None) if row.text != "—" => problems.push(format!("{} \"{}\": an error's Text is —", key.0, key.1)),
            _ => {}
        }
        if !seen.insert(key.clone()) {
            problems.push(format!("{} \"{}\": two rows", key.0, key.1));
        }
    }
    for ((s, r), h) in wanted.iter().filter(|(k, _)| !seen.contains(*k)) {
        problems.push(format!("{s} \"{r}\": no row in docs/skydive-test-matrix.md (Text {})", h.as_deref().unwrap_or("—")));
    }
    let named: BTreeSet<&String> = rows.iter().flat_map(|r| r.refs.iter()).collect();
    problems.extend(steps.iter().filter(|s| !named.contains(s)).map(|s| format!("{s}: no matrix row names this hand step")));
    problems
}

fn documents_range(section: &str, expected: &str) -> bool {
    section_rows(&section.lines().collect::<Vec<_>>()).iter().any(|(_, entry)| clean(entry) == expected)
}

#[test]
fn retention_ranges_require_a_complete_normalized_entry() {
    let expected = "task_retention_days 1 to 365";
    assert!(documents_range("- `task_retention_days`  1 to 365", expected));
    assert!(!documents_range("- `task_retention_days` 1 to 3650", expected));
}

#[test]
fn retention_error_docs_match_the_settings_schema() {
    let schema: serde_json::Value = serde_json::from_str(&read("crates/portos-skydive/plugin/config.schema.json")).unwrap();
    let errors = read("docs/reference/errors.md");
    let section = |reason: &str| {
        let heading = format!("#### `{reason}`");
        let (_, rest) = errors.split_once(&heading).unwrap();
        rest.split("\n#").next().unwrap()
    };
    let types = clean(section("SETTING_TYPE"));
    let ranges = section("SETTING_RANGE");
    for key in ["task_retention_days", "done_tasks_max"] {
        let setting = &schema["properties"][key];
        assert!(types.contains(key), "SETTING_TYPE omits {key}");
        let expected = format!("{key} {} to {}", setting["minimum"], setting["maximum"]);
        assert!(documents_range(ranges, &expected), "SETTING_RANGE must document {expected}");
    }
}

#[test]
fn every_cx_row_setting_and_skydive_error_has_its_coverage() {
    let rows = matrix();
    let steps = hand_steps();
    let mut problems = table_problems(&rows, &wanted(), &steps);
    problems.extend(rows.iter().flat_map(|row| row_problems(row, &steps)));
    assert!(problems.is_empty(), "the coverage matrix is not right:\n  {}", problems.join("\n  "));
}

/// The overlay's ink row keeps the offscreen tests beside the owner-run desktop check.
#[test]
fn the_ink_row_keeps_its_offscreen_tests() {
    let rows = matrix();
    let row = rows.iter().find(|r| r.section == "§4.3" && r.name == "Ink on a see-through layer above the apps").expect("the §4.3 ink row");
    assert!(
        row.refs.iter().any(|r| r.ends_with("::ink_window_is_click_through_never_activates_and_is_captured") && test(r) == Test::Ignored)
    );
    let offscreen: Vec<&String> = row.refs.iter().filter(|r| r.starts_with("crates/portos-skydive-overlay/tests/")).collect();
    assert!(!offscreen.is_empty(), "the ink row names no overlay test: {:?}", row.refs);
    for r in offscreen {
        assert_eq!(test(r), Test::Runs, "{r}");
    }
}

#[test]
fn the_matrix_finds_the_rows_it_checks() {
    let rows = cx_rows();
    for (section, row) in [("§3.1", "5. Your screen"), ("§4.1", "Global hotkey"), ("§5.3", "C8"), ("§6", "Kept on this computer")] {
        assert!(rows.contains_key(&(section.to_owned(), row.to_owned())), "{section} {row}: {rows:?}");
    }
    assert!(config_keys().contains_key(&("config".to_owned(), "secure_desktop_wait_ms".to_owned())));
    let errors = skydive_errors();
    for code in ["SKYDIVE_NO_ACCESS", "DISPLAY_GRANT_REQUIRED", "MICROPHONE_UNAVAILABLE", "ELEVATED_TARGET", "DISPLAY_NOT_CONFIRMED"] {
        assert!(errors.contains(code), "{code}: {errors:?}");
    }
    assert_eq!(test("crates/portos/tests/skydive_matrix.rs::the_matrix_finds_the_rows_it_checks"), Test::Runs);
    assert!(compiled(Path::new("crates/portos-agent/src/plugin/tests/call.rs")), "a module of a module of the lib");
    assert!(compiled(Path::new("crates/portos-tray/tests/common/wifedive.rs")), "a module of a test target's module");
    assert!(!compiled(Path::new("crates/portos-skydive/src/no_such_module.rs")));
    assert_eq!(ignores("#[cfg_attr(not(debug_assertions), ignore = \"x\")]"), !cfg!(debug_assertions));
    assert!(ignores("#[cfg_attr(target_os = \"linux\", ignore)]"));
    let counts: BTreeMap<String, usize> = matrix().iter().fold(BTreeMap::new(), |mut m, r| {
        *m.entry(r.kind.clone()).or_default() += 1;
        m
    });
    println!("matrix rows by coverage: {counts:?}");
}
