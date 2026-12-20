//! Documentation drift checks (docs plan: docs are tested in CI).
//!
//! - Every `portos` subcommand and exit code is documented in the CLI guide.
//! - Relative links in the repository's Markdown files resolve.
//! - TOML and JSON examples in the user docs are valid (DOC04).
//! - The guides' tagged walkthroughs run from an empty home (DOC03).
//! - The test plan coverage table in TESTING.md names tests that exist.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use portos_testkit::{TestHome, workspace_bin};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

fn cli_guide() -> String {
    std::fs::read_to_string(repo().join("docs/guides/cli.md")).unwrap()
}

/// Subcommand names from a clap help screen's `Commands:` section.
fn subcommands(args: &[&str]) -> Vec<String> {
    let out = Command::new(env!("CARGO_BIN_EXE_portos")).args(args).arg("--help").output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    text.lines()
        .skip_while(|l| !l.starts_with("Commands:"))
        .skip(1)
        .take_while(|l| l.starts_with("  "))
        .filter_map(|l| l.split_whitespace().next())
        .filter(|c| *c != "help")
        .map(str::to_owned)
        .collect()
}

#[test]
fn every_subcommand_is_in_the_cli_guide() {
    let guide = cli_guide();
    let mut missing = vec![];
    let top = subcommands(&[]);
    assert!(top.len() >= 10, "could not parse `portos --help`: {top:?}");
    for cmd in &top {
        let nested = subcommands(&[cmd]);
        if nested.is_empty() {
            if !guide.contains(&format!("portos {cmd}")) {
                missing.push(cmd.clone());
            }
        } else {
            for sub in nested {
                // `portos cloud status | link | unlink` documents several at once.
                let documented = guide.contains(&format!("portos {cmd} {sub}"))
                    || guide.lines().any(|l| l.contains(&format!("portos {cmd} ")) && l.contains(&sub));
                if !documented {
                    missing.push(format!("{cmd} {sub}"));
                }
            }
        }
    }
    assert!(missing.is_empty(), "docs/guides/cli.md does not document: {missing:?}");
}

#[test]
fn every_exit_code_is_in_the_cli_guide() {
    let guide = cli_guide();
    let src =
        ["exit.rs", "exit/rpc.rs"].map(|file| std::fs::read_to_string(repo().join("crates/portos/src").join(file)).unwrap()).join("\n");
    let codes: Vec<&str> = src
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub const "))
        .filter_map(|l| l.split("u8 = ").nth(1))
        .map(|v| v.trim_end_matches(';'))
        .collect();
    assert!(codes.len() >= 8, "could not parse exit.rs: {codes:?}");
    for code in codes {
        assert!(guide.contains(&format!("\n| {code} |")), "exit code {code} is missing from the guide's exit-code table");
    }
}

fn markdown_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy();
        if path.is_dir() {
            if !name.starts_with('.') && name != "target" {
                markdown_files(&path, out);
            }
        } else if name.ends_with(".md") {
            out.push(path);
        }
    }
}

/// Link targets of inline Markdown links `[text](target)` outside code.
fn links(text: &str) -> Vec<String> {
    let mut found = vec![];
    let mut fenced = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let mut rest = line;
        while let Some(i) = rest.find("](") {
            rest = &rest[i + 2..];
            if let Some(end) = rest.find(')') {
                found.push(rest[..end].to_owned());
                rest = &rest[end..];
            }
        }
    }
    found
}

#[test]
fn relative_markdown_links_resolve() {
    let root = repo();
    let mut files = vec![];
    for top in ["README.md", "CONTRIBUTING.md", "AGENTS.md", "CHANGELOG.md"] {
        files.push(root.join(top));
    }
    markdown_files(&root.join("docs"), &mut files);
    markdown_files(&root.join("sdk"), &mut files);
    let mut broken = vec![];
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap();
        for link in links(&text) {
            let link = link.split_whitespace().next().unwrap_or("");
            let (target, fragment) = link.split_once('#').unwrap_or((link, ""));
            if target.contains("://") || target.starts_with("mailto:") {
                continue;
            }
            let path = if target.is_empty() { file.clone() } else { file.parent().unwrap().join(target) };
            let at = file.strip_prefix(&root).unwrap().display();
            if !path.exists() {
                broken.push(format!("{at}: {link}"));
            } else if !fragment.is_empty()
                && path.extension().is_some_and(|e| e == "md")
                && !anchors(&std::fs::read_to_string(&path).unwrap()).contains(&fragment.to_owned())
            {
                broken.push(format!("{at}: {link} (no such heading)"));
            }
        }
    }
    assert!(broken.is_empty(), "broken relative links:\n{}", broken.join("\n"));
}

/// The anchors GitHub generates for a Markdown file's headings: lower case,
/// punctuation dropped, spaces as hyphens, `-1`, `-2` ... for repeats.
fn anchors(text: &str) -> Vec<String> {
    let mut found: Vec<String> = vec![];
    let mut fenced = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        let Some(title) = line.strip_prefix('#').map(|t| t.trim_start_matches('#')).filter(|t| t.starts_with(' ')) else { continue };
        if fenced {
            continue;
        }
        let slug: String = title
            .trim()
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
            .map(|c| if c == ' ' { '-' } else { c })
            .collect();
        let repeats =
            found.iter().filter(|a| **a == slug || a.strip_prefix(&format!("{slug}-")).is_some_and(|n| n.parse::<u32>().is_ok())).count();
        found.push(if repeats == 0 { slug } else { format!("{slug}-{repeats}") });
    }
    found
}

/// DOC06: every error type and reason that reaches users has an entry,
/// at a stable anchor, in `docs/reference/errors.md`. The desktop helper's
/// internal reasons (`remote.rs`) never leave the worker and are not listed.
#[test]
fn every_error_type_and_reason_is_in_the_error_reference() {
    let root = repo();
    let mut names = vec![];
    let jsonrpc = std::fs::read_to_string(root.join("crates/portos-jsonrpc/src/message.rs")).unwrap();
    for line in jsonrpc.lines().filter(|l| l.trim_start().starts_with("c::") && l.contains("=> \"")) {
        names.push(line.split('"').nth(1).unwrap().to_owned());
    }
    assert!(names.len() >= 10, "could not parse the error types: {names:?}");
    // `fail(error_codes::X, "REASON", ...)` in the computer-use engine (all
    // of it, the display grant included), the device client, the media
    // store and `portos update`.
    let mut engine = std::fs::read_to_string(root.join("crates/portos/src/update.rs")).unwrap();
    let mut dirs =
        vec![root.join("crates/portos-computer-use/src"), root.join("crates/portos-cloud/src"), root.join("crates/portos-media/src")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                engine.push_str(&std::fs::read_to_string(path).unwrap());
            }
        }
    }
    for call in engine.split("fail(").skip(1) {
        let (before, rest) = call.split_once('"').unwrap_or(("", ""));
        let reason = rest.split('"').next().unwrap_or("");
        if before.contains("error_codes::") && !reason.is_empty() && reason.chars().all(|c| c.is_ascii_uppercase() || c == '_') {
            names.push(reason.to_owned());
        }
    }
    // `.with_data("reason", json!("REASON"))` in the CLI and the runtime.
    for dir in ["crates/portos/src", "crates/portos-runtime/src"] {
        for entry in std::fs::read_dir(root.join(dir)).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "rs") {
                let source = std::fs::read_to_string(path).unwrap();
                for rest in source.split("with_data(\"reason\", json!(\"").skip(1) {
                    names.push(rest.split('"').next().unwrap().to_owned());
                }
            }
        }
    }
    // The `skydive` command line: `const REASON_X: &str = "REASON";` in its exit map.
    let skydive_cli = std::fs::read_to_string(root.join("crates/skydive-cli/src/exit.rs")).unwrap();
    let before = names.len();
    for line in skydive_cli.lines().filter(|l| l.trim_start().starts_with("pub const REASON_")) {
        names.push(line.split('"').nth(1).unwrap().to_owned());
    }
    assert!(names.len() >= before + 5, "could not parse the skydive command line's reasons");
    // The Skydive transport: `reason: "REASON"` and `ALL_REASONS`.
    for entry in std::fs::read_dir(root.join("crates")).unwrap() {
        let src = entry.unwrap().path().join("src");
        if !src.parent().unwrap().file_name().unwrap().to_string_lossy().starts_with("portos-skydive") || !src.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(src).unwrap() {
            let path = file.unwrap().path();
            if path.extension().is_some_and(|e| e == "rs") {
                let source = std::fs::read_to_string(path).unwrap();
                for rest in source.split("reason: \"").skip(1) {
                    names.push(rest.split('"').next().unwrap().to_owned());
                }
            }
        }
    }
    let error_rs = std::fs::read_to_string(root.join("crates/portos-skydive-transport/src/error.rs")).unwrap();
    let all = error_rs
        .split("ALL_REASONS")
        .nth(1)
        .and_then(|r| r.split_once("= &["))
        .and_then(|(_, r)| r.split_once("];"))
        .expect("ALL_REASONS")
        .0;
    names.extend(all.split('"').skip(1).step_by(2).map(str::to_owned));
    // `reason="REASON"` in the Python plugins.
    let mut plugins = vec![];
    for entry in std::fs::read_dir(root.join("plugins")).unwrap() {
        for file in std::fs::read_dir(entry.unwrap().path()).unwrap() {
            let path = file.unwrap().path();
            if path.extension().is_some_and(|e| e == "py") {
                plugins.push(std::fs::read_to_string(path).unwrap());
            }
        }
    }
    for source in &plugins {
        for rest in source.split("reason=\"").skip(1) {
            names.push(rest.split('"').next().unwrap().to_owned());
        }
    }
    assert!(names.len() >= 20, "could not parse the error reasons: {names:?}");
    let reference = std::fs::read_to_string(root.join("docs/reference/errors.md")).unwrap();
    let anchors = anchors(&reference);
    let mut missing: Vec<String> = names.into_iter().filter(|n| !anchors.contains(&n.to_lowercase())).collect();
    missing.sort();
    missing.dedup();
    assert!(missing.is_empty(), "docs/reference/errors.md has no `### `NAME`` entry for: {missing:?}");
}

fn help(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_portos")).args(args).arg("--help").output().unwrap();
    assert!(out.status.success());
    // Same text on every OS: no `.exe`, no trailing spaces.
    let text = String::from_utf8(out.stdout).unwrap().replace("portos.exe", "portos");
    text.lines().map(str::trim_end).collect::<Vec<_>>().join("\n").trim_end().to_owned()
}

fn render_cli_reference() -> String {
    fn section(path: &[&str], out: &mut String) {
        let title = if path.is_empty() { "portos".to_owned() } else { format!("portos {}", path.join(" ")) };
        let _ = write!(out, "\n## `{title}`\n\n```text\n{}\n```\n", help(path));
        for sub in subcommands(path) {
            let mut next = path.to_vec();
            next.push(&sub);
            section(&next, out);
        }
    }
    let mut out = String::from(
        "# CLI reference\n\n<!-- Generated from `portos --help` by crates/portos/tests/docs.rs. Do not edit.\n     Regenerate: PORTOS_UPDATE_DOCS=1 cargo test -p portos --test docs -->\n\nTask-oriented help is in [the CLI guide](../guides/cli.md).\n",
    );
    section(&[], &mut out);
    out
}

#[test]
fn cli_reference_matches_the_binary() {
    let path = repo().join("docs/reference/cli.md");
    let expected = render_cli_reference();
    if std::env::var_os("PORTOS_UPDATE_DOCS").is_some() {
        std::fs::write(&path, &expected).unwrap();
        return;
    }
    let actual = std::fs::read_to_string(&path).unwrap_or_default().replace("\r\n", "\n");
    assert!(
        actual == expected,
        "docs/reference/cli.md is out of date; run `PORTOS_UPDATE_DOCS=1 cargo test -p portos --test docs` and commit the result"
    );
}

/// A fenced code block in a Markdown file.
struct Block {
    /// `path:line` of the opening fence, for failure messages.
    at: String,
    /// The info string after the backticks, such as `toml` or `sh test`.
    info: String,
    body: String,
}

/// User-facing Markdown: the README files, guides, references and
/// development docs. The plans (`docs/*.md`) are excluded: their examples
/// are design proposals, not shipped behaviour.
fn user_docs() -> Vec<PathBuf> {
    let root = repo();
    let mut files = vec![root.join("README.md"), root.join("sdk/python/README.md")];
    for dir in ["docs/guides", "docs/how-it-works", "docs/reference", "docs/development"] {
        markdown_files(&root.join(dir), &mut files);
    }
    files
}

fn fenced_blocks(files: &[PathBuf]) -> Vec<Block> {
    let root = repo();
    let mut blocks = vec![];
    for file in files {
        let text = std::fs::read_to_string(file).unwrap().replace("\r\n", "\n");
        let mut open: Option<Block> = None;
        for (i, line) in text.lines().enumerate() {
            let Some(info) = line.trim_start().strip_prefix("```") else {
                if let Some(b) = open.as_mut() {
                    b.body.push_str(line);
                    b.body.push('\n');
                }
                continue;
            };
            if let Some(b) = open.take() {
                blocks.push(b);
            } else {
                let at = format!("{}:{}", file.strip_prefix(&root).unwrap().display().to_string().replace('\\', "/"), i + 1);
                open = Some(Block { at, info: info.trim().to_owned(), body: String::new() });
            }
        }
        assert!(open.is_none(), "{}: unclosed code fence", file.display());
    }
    blocks
}

/// Merges `over` into `base`, table by table, as a later TOML file would.
fn merge(base: &mut toml::Table, over: toml::Table) {
    for (key, value) in over {
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(b)), toml::Value::Table(o)) => merge(b, o),
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
}

fn read_toml(path: &Path) -> toml::Table {
    toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Installs the plugin a documented instance uses, from this repository.
fn install_plugin(th: &TestHome, plugin: &str) -> Result<(), String> {
    match plugin {
        "computer-use" => {
            let src = repo().join("crates/portos-computer-use/plugin");
            let dir = th.home.plugin_dir("computer-use", "0.1.0");
            std::fs::create_dir_all(dir.join("bin")).unwrap();
            for f in ["plugin.toml", "config.schema.json"] {
                std::fs::copy(src.join(f), dir.join(f)).unwrap();
            }
            let exe = format!("portos-computer-use-worker{}", std::env::consts::EXE_SUFFIX);
            std::fs::copy(workspace_bin("portos-computer-use-worker"), dir.join("bin").join(exe)).unwrap();
        }
        "rtc-receiver" => {
            let src = repo().join("crates/portos-rtc-receiver/plugin");
            let dir = th.home.plugin_dir("rtc-receiver", "0.1.0");
            std::fs::create_dir_all(dir.join("bin")).unwrap();
            for f in ["plugin.toml", "config.schema.json"] {
                std::fs::copy(src.join(f), dir.join(f)).unwrap();
            }
            let exe = format!("portos-rtc-receiver-worker{}", std::env::consts::EXE_SUFFIX);
            std::fs::copy(workspace_bin("portos-rtc-receiver-worker"), dir.join("bin").join(exe)).unwrap();
        }
        "wifedive" => {
            let src = repo().join("crates/portos-skydive/plugin");
            let dir = th.home.plugin_dir("wifedive", "0.1.0");
            std::fs::create_dir_all(dir.join("bin")).unwrap();
            for f in ["plugin.toml", "config.schema.json"] {
                std::fs::copy(src.join(f), dir.join(f)).unwrap();
            }
            let exe = format!("portos-skydive-worker{}", std::env::consts::EXE_SUFFIX);
            std::fs::copy(workspace_bin("portos-skydive-worker"), dir.join("bin").join(exe)).unwrap();
        }
        "philips-hue" => {
            th.install_philips_hue();
        }
        id @ ("google-cast" | "sonos" | "roku" | "airplay" | "ipp-printer") => {
            th.install_python_plugin(&format!("plugins/{id}"), id, "0.1.0");
        }
        other => return Err(format!("uses plugin `{other}`, which this test does not know how to install; add it to install_plugin")),
    }
    Ok(())
}

fn validate(th: &TestHome) -> Result<(), String> {
    let out = Command::new(env!("CARGO_BIN_EXE_portos")).arg("--home").arg(th.path()).args(["config", "validate"]).output().unwrap();
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("`portos config validate` failed:\n{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }
}

/// What a TOML example in the docs is, judged by its tables.
enum TomlExample {
    /// `config/instances.d/<id>.toml`.
    Instance,
    /// A plugin's `plugin.toml`, or part of one.
    Manifest,
    /// Part of `config/portos.toml`.
    PortosToml,
    /// The home's `layout.toml`.
    Layout,
    /// Another program's configuration, such as Codex's `[mcp_servers]`, or `skydive-roborock`'s
    /// `robot.toml` (checked by that crate's `docs` test).
    Foreign,
}

fn classify(table: &toml::Table) -> TomlExample {
    if table.contains_key("instance") {
        TomlExample::Instance
    } else if ["runtime", "permissions", "plugin"].iter().any(|k| table.contains_key(*k)) {
        TomlExample::Manifest
    } else if table.contains_key("mcp_servers") || table.contains_key("robot") {
        TomlExample::Foreign
    } else if ["config_dir", "cache_dir"].iter().any(|k| table.contains_key(*k)) {
        TomlExample::Layout
    } else {
        TomlExample::PortosToml
    }
}

/// Checks one TOML example in a fresh home with `portos config validate`,
/// which applies the config model and the plugin's JSON Schema.
fn check_toml_example(block: &Block, public_key: &str) -> Result<(), String> {
    // A documented placeholder becomes a real value of the same kind.
    let body = block.body.replace("ed25519:...", public_key);
    let table: toml::Table = toml::from_str(&body).map_err(|e| format!("not valid TOML: {e}"))?;
    let th = TestHome::new();
    match classify(&table) {
        TomlExample::Foreign => return Ok(()),
        TomlExample::Layout => {
            // The same keys, pointing into the test's own directory: the
            // documented `/etc/portos` is not writable (or not absolute on
            // Windows). `init` then creates the moved configuration.
            let dirs = th.path().with_file_name("layout");
            let mut layout = toml::Table::new();
            for key in table.keys() {
                layout.insert(key.clone(), toml::Value::String(dirs.join(key).display().to_string()));
            }
            std::fs::write(th.path().join("layout.toml"), toml::to_string(&layout).unwrap()).unwrap();
            let out = Command::new(env!("CARGO_BIN_EXE_portos")).arg("--home").arg(th.path()).arg("init").output().unwrap();
            if !out.status.success() {
                return Err(format!(
                    "`portos init` failed:
{}",
                    String::from_utf8_lossy(&out.stderr)
                ));
            }
        }
        TomlExample::PortosToml => {
            let mut config = read_toml(&th.home.config_file());
            merge(&mut config, table);
            std::fs::write(th.home.config_file(), toml::to_string(&config).unwrap()).unwrap();
        }
        TomlExample::Instance => {
            let plugin = table.get("instance").and_then(|i| i.get("plugin")).and_then(toml::Value::as_str).unwrap_or_default();
            let id = table.get("instance").and_then(|i| i.get("id")).and_then(toml::Value::as_str).unwrap_or("example");
            install_plugin(&th, plugin)?;
            std::fs::write(th.home.instances_dir().join(format!("{id}.toml")), &body).unwrap();
        }
        TomlExample::Manifest => {
            // A fragment completes the Python mock light's manifest, which an
            // instance then uses, so the whole manifest is checked.
            th.install_python_mock_light();
            let path = th.home.plugin_dir("mock-light-python", "0.1.0").join("plugin.toml");
            let mut manifest = read_toml(&path);
            merge(&mut manifest, table);
            std::fs::write(&path, toml::to_string(&manifest).unwrap()).unwrap();
            std::fs::write(
                th.home.instances_dir().join("example.toml"),
                "schema_version = 1\n[instance]\nid = \"example\"\nplugin = \"mock-light-python\"\nversion = \"0.1.0\"\n",
            )
            .unwrap();
        }
    }
    validate(&th)
}

/// DOC04: every TOML example in the user docs is accepted by the shipped
/// config model, manifest model and plugin schemas.
#[test]
fn toml_examples_in_the_docs_are_valid() {
    let keys = tempfile::tempdir().unwrap();
    let out =
        Command::new(env!("CARGO_BIN_EXE_portos")).args(["plugin", "keygen", "--out"]).arg(keys.path().join("docs.key")).output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    let public_key = stdout.lines().find(|l| l.starts_with("ed25519:")).expect("keygen printed no public key").to_owned();

    // Walkthrough files (`toml file=<path>`) are checked by running their
    // walkthrough instead (DOC03), because they depend on the steps before.
    let blocks: Vec<Block> = fenced_blocks(&user_docs())
        .into_iter()
        .filter(|b| b.info.split_whitespace().next() == Some("toml") && !b.info.contains("file="))
        .collect();
    assert!(blocks.len() >= 5, "found only {} TOML examples; is the fence parser broken?", blocks.len());
    let failures: Vec<String> =
        blocks.iter().filter_map(|b| check_toml_example(b, &public_key).err().map(|e| format!("{}: {e}", b.at))).collect();
    assert!(failures.is_empty(), "invalid TOML examples in the docs:\n{}", failures.join("\n\n"));
}

/// DOC04: JSON examples in the user docs are valid JSON.
#[test]
fn json_examples_in_the_docs_parse() {
    let failures: Vec<String> = fenced_blocks(&user_docs())
        .into_iter()
        .filter(|b| b.info.split_whitespace().next() == Some("json"))
        .filter_map(|b| serde_json::from_str::<serde_json::Value>(&b.body).err().map(|e| format!("{}: {e}", b.at)))
        .collect();
    assert!(failures.is_empty(), "invalid JSON examples in the docs:\n{}", failures.join("\n"));
}

/// Splits a documented command line into words, the way a POSIX shell
/// would for the simple commands test blocks may use: words, single and
/// double quotes, and a trailing `#` comment. Pipes, redirection,
/// variables and command chaining are refused, so a tagged block never
/// depends on a particular shell.
fn shell_words(line: &str) -> Result<(Vec<String>, Option<String>), String> {
    let mut words = vec![];
    let mut word: Option<String> = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' => {
                let w = word.get_or_insert_with(String::new);
                loop {
                    match chars.next() {
                        Some(q) if q == c => break,
                        Some('$' | '`') if c == '"' => return Err(format!("variables are not supported in test blocks: {line}")),
                        Some(other) => w.push(other),
                        None => return Err(format!("unclosed quote: {line}")),
                    }
                }
            }
            '#' if word.is_none() => return Ok((words, Some(chars.collect::<String>().trim().to_owned()))),
            c if c.is_whitespace() => words.extend(word.take()),
            '|' | '>' | '<' | ';' | '&' | '$' | '`' | '*' | '\\' => {
                return Err(format!("`{c}` is not supported in test blocks; keep them to plain commands: {line}"));
            }
            c => word.get_or_insert_with(String::new).push(c),
        }
    }
    words.extend(word);
    Ok((words, None))
}

/// Runs one guide's tagged blocks in order, as a reader would, starting
/// from an empty home and a working directory that looks like a checkout
/// of this repository:
///
/// - `sh test`: each line runs and must exit 0. `portos` is the real binary
///   with `PORTOS_HOME` set to the home. `mkdir <dir>` and `cp -r <src>
///   <dest>` (`<src>/.` copies the contents) work on the working directory.
///   A trailing `# -> text` comment asserts that stdout contains `text`
///   (runs of spaces compare equal).
/// - `<lang> file=<path>`: the block is the file's content. A path starting
///   with `./` is in the working directory, any other is in the home. A TOML
///   block for a file that already exists is merged into it, the way a
///   guide says "add this to `portos.toml`".
///
/// The working directory holds `sdk/python/portos_sdk` and
/// `plugins/philips-hue` and `plugins/google-cast` from this repository, and `./computer-use`, a
/// release of the bundled plugin with its fake backend.
fn run_walkthrough(blocks: &[&Block]) -> Result<usize, String> {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let work = dir.path().join("work");
    install_plugin_release(&work.join("computer-use"));
    for path in ["sdk/python/portos_sdk", "plugins/philips-hue", "plugins/google-cast"] {
        copy_tree(&repo().join(path), &work.join(path));
    }
    let squash = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut commands = 0;
    for block in blocks {
        let mut info = block.info.split_whitespace();
        let lang = info.next().unwrap_or("");
        let tag = info.next().unwrap_or("");
        if lang == "sh" && tag == "test" {
            for line in block.body.lines() {
                let (words, comment) = shell_words(line).map_err(|e| format!("{}: {e}", block.at))?;
                let Some((program, args)) = words.split_first() else { continue };
                let stdout = match (program.as_str(), args) {
                    ("portos", _) => {
                        let out = Command::new(env!("CARGO_BIN_EXE_portos"))
                            .args(args)
                            .current_dir(&work)
                            .env("PORTOS_HOME", &home)
                            .env("PORTOS_LOG", "warn")
                            .output()
                            .unwrap();
                        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
                        if !out.status.success() {
                            let stderr = String::from_utf8_lossy(&out.stderr);
                            return Err(format!("{}: `{line}` exited with {}:\n{stdout}{stderr}", block.at, out.status));
                        }
                        stdout
                    }
                    ("mkdir", [path]) => {
                        std::fs::create_dir(work.join(path)).map_err(|e| format!("{}: `{line}`: {e}", block.at))?;
                        String::new()
                    }
                    ("cp", [flag, from, to]) if flag == "-r" => {
                        let (from, into) = match from.strip_suffix("/.") {
                            Some(contents) => (work.join(contents), work.join(to)),
                            None if work.join(to).is_dir() => (work.join(from), work.join(to).join(Path::new(from).file_name().unwrap())),
                            None => (work.join(from), work.join(to)),
                        };
                        if !from.is_dir() {
                            return Err(format!("{}: `{line}`: no directory {}", block.at, from.display()));
                        }
                        copy_tree(&from, &into);
                        String::new()
                    }
                    _ => {
                        return Err(format!(
                            "{}: test blocks can run only `portos`, `mkdir <dir>` and `cp -r <src> <dest>`: {line}",
                            block.at
                        ));
                    }
                };
                if let Some(expected) = comment.as_deref().and_then(|c| c.strip_prefix("->"))
                    && !squash(&stdout).contains(&squash(expected))
                {
                    return Err(format!("{}: `{line}` should print `{}`, but printed:\n{stdout}", block.at, expected.trim()));
                }
                commands += 1;
            }
        } else if let Some(file) = tag.strip_prefix("file=") {
            let path = match file.strip_prefix("./") {
                Some(relative) => work.join(relative),
                None => home.join(file),
            };
            let content = if lang == "toml" && path.exists() {
                let table: toml::Table = toml::from_str(&block.body).map_err(|e| format!("{}: not valid TOML: {e}", block.at))?;
                let mut content = read_toml(&path);
                merge(&mut content, table);
                toml::to_string(&content).unwrap()
            } else {
                block.body.clone()
            };
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, content).unwrap();
        }
    }
    Ok(commands)
}

/// Copies a directory tree, skipping `__pycache__`.
fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            if entry.file_name() != "__pycache__" {
                copy_tree(&entry.path(), &target);
            }
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// The computer-use plugin as a release directory (`plugin.toml`,
/// `config.schema.json`, `bin/`), as `portos plugin install --from` takes it.
fn install_plugin_release(dir: &Path) {
    let src = repo().join("crates/portos-computer-use/plugin");
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    for f in ["plugin.toml", "config.schema.json"] {
        std::fs::copy(src.join(f), dir.join(f)).unwrap();
    }
    let exe = format!("portos-computer-use-worker{}", std::env::consts::EXE_SUFFIX);
    std::fs::copy(workspace_bin("portos-computer-use-worker"), dir.join("bin").join(exe)).unwrap();
}

/// DOC03: the guides' tagged walkthroughs run, from an empty home, with the
/// documented commands and output.
#[test]
fn guide_walkthroughs_run() {
    let mut failures = vec![];
    let mut total = 0;
    for file in user_docs() {
        let blocks = fenced_blocks(std::slice::from_ref(&file));
        let tagged: Vec<&Block> = blocks
            .iter()
            .filter(|b| {
                let mut info = b.info.split_whitespace().skip(1);
                info.any(|w| w == "test" || w.starts_with("file="))
            })
            .collect();
        if tagged.is_empty() {
            continue;
        }
        match run_walkthrough(&tagged) {
            Ok(n) => total += n,
            Err(e) => failures.push(e),
        }
    }
    assert!(failures.is_empty(), "guide walkthroughs failed:\n{}", failures.join("\n\n"));
    // The CLI guide's quickstart alone runs this many; fewer means a tag was lost.
    assert!(total >= 7, "only {total} documented commands ran; are the `sh test` tags still there?");
}

#[test]
fn shell_words_splits_like_a_shell_and_refuses_the_rest() {
    let (words, comment) = shell_words(r#"portos devices control "Living room" brightness --body '{"brightness": 40}'  # -> ok"#).unwrap();
    assert_eq!(words, ["portos", "devices", "control", "Living room", "brightness", "--body", r#"{"brightness": 40}"#]);
    assert_eq!(comment.as_deref(), Some("-> ok"));
    assert_eq!(shell_words("portos a#b").unwrap().0, ["portos", "a#b"]);
    for bad in ["python pair.py | portos secrets set hue k", "portos x > out", "portos \"$HOME\"", "portos 'unclosed"] {
        assert!(shell_words(bad).is_err(), "{bad}");
    }
}

/// DOC08 (the part a PR can check): `CHANGELOG.md` keeps an `Unreleased`
/// section first, releases as `## [x.y.z] - YYYY-MM-DD`, and only Keep a
/// Changelog's section names plus the release plan's "Security and privacy"
/// and "Upgrade notes" (which `release.py manifest` requires after the first
/// release).
#[test]
fn the_changelog_is_well_formed() {
    let text = std::fs::read_to_string(repo().join("CHANGELOG.md")).unwrap();
    let releases: Vec<&str> = text.lines().filter_map(|l| l.strip_prefix("## ")).collect();
    assert_eq!(releases.first(), Some(&"[Unreleased]"), "the first section must be `## [Unreleased]`");
    for r in &releases[1..] {
        let (version, date) = r.split_once("] - ").unwrap_or_else(|| panic!("`## {r}` should be `## [x.y.z] - YYYY-MM-DD`"));
        let version = version.trim_start_matches('[');
        assert!(
            version.split('.').count() >= 3 && version.split('.').take(3).all(|n| n.chars().all(|c| c.is_ascii_digit())),
            "bad version in `## {r}`"
        );
        let date_ok =
            date.len() == 10 && date.chars().enumerate().all(|(i, c)| if i == 4 || i == 7 { c == '-' } else { c.is_ascii_digit() });
        assert!(date_ok, "bad date in `## {r}`");
    }
    let allowed = ["Added", "Changed", "Deprecated", "Removed", "Fixed", "Security", "Security and privacy", "Upgrade notes"];
    for section in text.lines().filter_map(|l| l.strip_prefix("### ")) {
        assert!(allowed.contains(&section), "unknown changelog section `### {section}`; use one of {allowed:?}");
    }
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

/// The coverage table in TESTING.md names real tests and real test-plan rows.
#[test]
fn the_test_plan_coverage_table_names_real_tests() {
    let root = repo();
    let testing = std::fs::read_to_string(root.join("docs/development/TESTING.md")).unwrap();
    let plan = std::fs::read_to_string(root.join("docs/test-plan.md")).unwrap();
    let mut sources = Vec::new();
    rust_files(&root.join("crates"), &mut sources);
    for dir in ["tests/python", "sdk/python/tests"] {
        for entry in std::fs::read_dir(root.join(dir)).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "py") {
                sources.push(path);
            }
        }
    }
    let code: String = sources.iter().map(|p| std::fs::read_to_string(p).unwrap()).collect();

    let table = testing.split("### Test plan coverage").nth(1).expect("TESTING.md has a test plan coverage section");
    let rows: Vec<&str> = table.lines().skip_while(|l| !l.starts_with('|')).take_while(|l| l.starts_with('|')).skip(2).collect();
    assert!(rows.len() >= 20, "could not parse the coverage table: {rows:?}");
    let mut problems = Vec::new();
    for row in rows {
        let cells: Vec<&str> = row.split('|').map(str::trim).collect();
        for id in cells[1].split(", ") {
            if !plan.contains(&format!("| {id} |")) {
                problems.push(format!("{id} is not a row of docs/test-plan.md"));
            }
        }
        let tests: Vec<&str> = cells[2].split('`').skip(1).step_by(2).collect();
        assert!(!tests.is_empty(), "row without tests: {row}");
        for test in tests {
            if !code.contains(&format!("fn {test}(")) && !code.contains(&format!("def {test}(")) {
                problems.push(format!("{}: no test named {test}", cells[1]));
            }
        }
    }
    assert!(problems.is_empty(), "docs/development/TESTING.md coverage table:\n{}", problems.join("\n"));
}

/// Backticked names in the first cell of each table row, such as
/// "| `endpoints/list` (alias `routes/list`) | ...".
fn first_cell_names(page: &str) -> std::collections::BTreeSet<String> {
    page.lines()
        .filter_map(|l| l.strip_prefix("| `"))
        .flat_map(|rest| {
            let cell = format!("`{}", rest.split(" |").next().unwrap_or(""));
            cell.split('`').skip(1).step_by(2).map(str::to_owned).collect::<Vec<_>>()
        })
        .collect()
}

/// DOC01, the local API: every method `LocalApi` answers (the string
/// arms of its `match`) is in `docs/reference/local-api.md`, and the
/// page names no other.
#[test]
fn every_local_api_method_is_in_the_local_api_reference() {
    let root = repo();
    let source = std::fs::read_to_string(root.join("crates/portos-runtime/src/api.rs")).unwrap();
    let mut methods = std::collections::BTreeSet::new();
    for line in source.lines().map(str::trim_start).filter(|l| l.starts_with('"') && l.contains("=>")) {
        let pattern = line.split("=>").next().unwrap();
        methods.extend(pattern.split('"').skip(1).step_by(2).map(str::to_owned));
    }
    assert!(methods.contains("message/dispatch") && methods.contains("cloud/link"), "could not parse the methods: {methods:?}");
    let page = std::fs::read_to_string(root.join("docs/reference/local-api.md")).unwrap();
    // Only the method tables; later sections (events) have tables of their own.
    let section = page
        .split(
            "
## ",
        )
        .find(|s| s.starts_with("Methods"))
        .expect("a Methods section");
    let documented = first_cell_names(section);
    let missing: Vec<_> = methods.difference(&documented).collect();
    let unknown: Vec<_> = documented.difference(&methods).collect();
    assert!(missing.is_empty(), "docs/reference/local-api.md does not list: {missing:?}");
    assert!(unknown.is_empty(), "docs/reference/local-api.md lists methods the local API does not answer: {unknown:?}");
}

/// DOC01, the plugin protocol: every method in `protocol::methods` has a
/// heading in `docs/reference/plugin-protocol.md` (and no other method
/// does), and every field of a protocol message is named on the page.
#[test]
fn the_plugin_protocol_reference_names_every_method_and_field() {
    let root = repo();
    let protocol = std::fs::read_to_string(root.join("crates/portos-domain/src/protocol.rs")).unwrap();
    let block = protocol.split("pub mod methods {").nth(1).unwrap().split('}').next().unwrap();
    let methods: std::collections::BTreeSet<String> =
        block.lines().filter(|l| l.contains("pub const")).map(|l| l.split('"').nth(1).unwrap().to_owned()).collect();
    assert!(methods.len() >= 15, "could not parse the methods: {methods:?}");
    let page = std::fs::read_to_string(root.join("docs/reference/plugin-protocol.md")).unwrap();
    let headings: std::collections::BTreeSet<String> = page
        .lines()
        .filter_map(|l| l.strip_prefix("### "))
        .flat_map(|h| h.split('`').skip(1).step_by(2).map(str::to_owned).collect::<Vec<_>>())
        .collect();
    assert_eq!(headings, methods, "the method headings of docs/reference/plugin-protocol.md differ from protocol::methods");

    // Fields of the protocol structs, and of the route a worker reports, in
    // their camelCase wire names.
    let route = std::fs::read_to_string(root.join("crates/portos-domain/src/route.rs")).unwrap();
    let worker_route = route.split("pub struct WorkerRoute {").nth(1).unwrap().split('}').next().unwrap().to_owned();
    let mut bodies: Vec<String> = protocol.split("pub struct ").skip(1).map(|s| s.split('}').next().unwrap().to_owned()).collect();
    bodies.push(worker_route);
    let mut fields = std::collections::BTreeSet::new();
    for body in &bodies {
        for line in body.lines().map(str::trim).filter(|l| l.starts_with("pub ") && l.contains(':')) {
            let snake = line["pub ".len()..].split(':').next().unwrap();
            let mut camel = String::new();
            let mut upper = false;
            for c in snake.chars() {
                if c == '_' {
                    upper = true;
                } else {
                    camel.push(if upper { c.to_ascii_uppercase() } else { c });
                    upper = false;
                }
            }
            fields.insert(camel);
        }
    }
    assert!(fields.contains("supportedProtocolVersions") && fields.contains("nativeId"), "could not parse the fields: {fields:?}");
    let missing: Vec<_> = fields.iter().filter(|f| !page.contains(&format!("`{f}`"))).collect();
    assert!(missing.is_empty(), "docs/reference/plugin-protocol.md does not name the fields: {missing:?}");
}
