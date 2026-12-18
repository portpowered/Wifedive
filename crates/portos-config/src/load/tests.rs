use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::{Action, ObservedInstance, plan};

const MANIFEST: &str = r#"
manifest_version = 1
[plugin]
id = "mock-light"
version = "0.1.0"
name = "Mock light"
[protocol]
minimum = 1
maximum = 1
transport = "stdio-jsonrpc"
[runtime]
kind = "native"
executable = "bin/worker"
[instance]
config_schema = "config.schema.json"
"#;

const SCHEMA: &str = r#"{"type":"object","additionalProperties":false,"properties":{"lights":{"type":"array"}}}"#;

struct Fixture {
    _dir: tempfile::TempDir,
    home: Home,
}

fn fixture(allow_unsigned: bool) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(dir.path());
    home.init().unwrap();
    let cfg = std::fs::read_to_string(home.config_file()).unwrap();
    let cfg = cfg.replace("allow_unsigned = true", &format!("allow_unsigned = {allow_unsigned}"));
    std::fs::write(home.config_file(), cfg).unwrap();
    let pdir = home.plugin_dir("mock-light", "0.1.0");
    std::fs::create_dir_all(pdir.join("bin")).unwrap();
    std::fs::write(pdir.join("plugin.toml"), MANIFEST).unwrap();
    std::fs::write(pdir.join("config.schema.json"), SCHEMA).unwrap();
    std::fs::write(pdir.join(format!("bin/worker{}", std::env::consts::EXE_SUFFIX)), b"bin").unwrap();
    Fixture { _dir: dir, home }
}

fn instance(id: &str, extra: &str) -> String {
    format!("schema_version = 1\n[instance]\nid = \"{id}\"\nplugin = \"mock-light\"\nversion = \"0.1.0\"\n{extra}")
}

fn write_instance(f: &Fixture, file: &str, body: &str) {
    std::fs::write(f.home.instances_dir().join(file), body).unwrap();
}

#[test]
fn loads_valid_snapshot() {
    let f = fixture(true);
    write_instance(&f, "a.toml", &instance("lights-a", "[config]\nlights = []\n"));
    write_instance(&f, ".a.toml.tmp-1.toml", "garbage");
    write_instance(&f, "notes.txt", "ignored");
    let s = load_snapshot(&f.home).unwrap();
    assert_eq!(s.instances.len(), 1);
    let inst = &s.instances["lights-a"];
    assert!(inst.revision.starts_with("sha256:"));
    assert!(inst.plugin.executable.ends_with(format!("worker{}", std::env::consts::EXE_SUFFIX)));
}

#[test]
fn revision_changes_with_config_only() {
    let f = fixture(true);
    write_instance(&f, "a.toml", &instance("a", "[config]\nlights = []\n"));
    let r1 = load_snapshot(&f.home).unwrap().instances["a"].revision.clone();
    let r1_again = load_snapshot(&f.home).unwrap().instances["a"].revision.clone();
    assert_eq!(r1, r1_again);
    write_instance(&f, "a.toml", &instance("a", "[config]\nlights = [1]\n"));
    let r2 = load_snapshot(&f.home).unwrap().instances["a"].revision.clone();
    assert_ne!(r1, r2);
    // Sharing is policy, not the worker's input.
    write_instance(&f, "a.toml", &instance("a", "[config]\nlights = [1]\n[cloud]\npublish = true\n"));
    let shared = load_snapshot(&f.home).unwrap().instances["a"].clone();
    assert!(shared.spec.cloud.publish);
    assert_eq!(shared.revision, r2);
}

#[test]
fn reports_every_problem() {
    let f = fixture(true);
    write_instance(&f, "1.toml", &instance("dup", ""));
    write_instance(&f, "2.toml", &instance("dup", ""));
    write_instance(&f, "3.toml", &instance("Bad Name", ""));
    write_instance(&f, "4.toml", &instance("x", "[config]\nnope = 1\n"));
    write_instance(&f, "5.toml", "schema_version = 2\n[instance]\nid = \"y\"\nplugin = \"mock-light\"\nversion = \"0.1.0\"\n");
    write_instance(&f, "6.toml", &instance("z", "[lifecycle]\nmode = \"sometimes\"\n"));
    write_instance(&f, "7.toml", "schema_version = 1\n[instance]\nid = \"q\"\nplugin = \"missing\"\nversion = \"1.0.0\"\n");
    write_instance(&f, "8.toml", "schema_version = 1\n[instance]\nid = \"v\"\nplugin = \"mock-light\"\nversion = \"..\"\n");
    write_instance(&f, "9.toml", &instance("w", "[lifecycle]\nidle_timeout_seconds = 60\n"));
    write_instance(&f, "10.toml", &instance("u", "[lifecycle]\nmode = \"on-demand\"\nidle_timeout_seconds = 0\n"));
    let issues = load_snapshot(&f.home).unwrap_err();
    let text = issues.to_string();
    assert_eq!(issues.0.len(), 9, "{text}");
    for needle in [
        "duplicate instance id \"dup\"",
        "invalid instance id",
        "nope: unknown key",
        "unsupported schema_version 2",
        "unknown variant `sometimes`",
        "not installed",
        "invalid plugin version",
        "idle_timeout_seconds applies only to mode = \"on-demand\"",
        "idle_timeout_seconds must be from 1 to 86400",
    ] {
        assert!(text.contains(needle), "missing {needle:?} in:\n{text}");
    }
}

#[test]
fn unsigned_plugins_are_refused_when_the_home_turns_them_off() {
    let f = fixture(false);
    write_instance(&f, "a.toml", &instance("a", ""));
    let text = load_snapshot(&f.home).unwrap_err().to_string();
    assert!(text.contains("unsigned"), "{text}");
}

fn trust_key(f: &Fixture, key: &str) {
    let cfg = std::fs::read_to_string(f.home.config_file()).unwrap();
    std::fs::write(f.home.config_file(), cfg.replace("trusted_keys = []", &format!("trusted_keys = [{key:?}]"))).unwrap();
}

#[test]
fn signed_plugins_load_only_with_a_trusted_key() {
    let f = fixture(false);
    write_instance(&f, "a.toml", &instance("a", ""));
    let pdir = f.home.plugin_dir("mock-light", "0.1.0");
    let key = signing::generate_key().unwrap();
    let public = signing::sign(&pdir, &key).unwrap();

    // Signed, but by a key nobody listed.
    let text = load_snapshot(&f.home).unwrap_err().to_string();
    assert!(text.contains(&format!("is signed by {public}")), "{text}");

    trust_key(&f, &public);
    let s = load_snapshot(&f.home).unwrap();
    assert_eq!(s.instances["a"].plugin.signature, SignatureStatus::Trusted { key: public });

    // Tampering is fatal, even where unsigned plugins are allowed.
    std::fs::write(pdir.join("config.schema.json"), "{}").unwrap();
    let cfg = std::fs::read_to_string(f.home.config_file()).unwrap();
    std::fs::write(f.home.config_file(), cfg.replace("allow_unsigned = false", "allow_unsigned = true")).unwrap();
    let text = load_snapshot(&f.home).unwrap_err().to_string();
    assert!(text.contains("does not match the package contents"), "{text}");
}

#[test]
fn an_invalid_trusted_key_is_a_config_issue() {
    let f = fixture(true);
    trust_key(&f, "ed25519:not-a-key");
    let text = load_snapshot(&f.home).unwrap_err().to_string();
    assert!(text.contains("trusted_keys[0]"), "{text}");
}

/// Copies a release tree (files and folders only).
fn copy_release(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            copy_release(&e.path(), &to.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

/// The home's `mock-light` release, also laid out as an installation
/// bundles it (`<bundle>/mock-light`), and the trust `portos.toml` gives
/// with that bundle beside the executable.
fn bundled_fixture(dir: &Path) -> (Fixture, Trust) {
    let f = fixture(false);
    copy_release(&f.home.plugin_dir("mock-light", "0.1.0"), &dir.join("mock-light"));
    let trust = Trust { bundled: vec![dir.to_path_buf()], ..Trust::from_config(&load_config(&f.home).unwrap()).unwrap() };
    (f, trust)
}

fn load_with(f: &Fixture, trust: &Trust) -> Result<DesiredInstance, String> {
    let file = f.home.instances_dir().join("a.toml");
    let mut issues = ConfigIssues::default();
    instance_from_text(&f.home, &file, &instance("a", ""), trust, false, &mut issues).ok_or_else(|| issues.to_string())
}

#[test]
fn the_bundled_copy_of_a_plugin_loads_without_allow_unsigned() {
    let bundle = tempfile::tempdir().unwrap();
    let (f, trust) = bundled_fixture(bundle.path());
    assert!(!trust.allow_unsigned);
    let inst = load_with(&f, &trust).unwrap();
    assert!(inst.plugin.bundled);
    assert_eq!(trust.state(&inst.plugin), TrustState::Bundled);
    assert_eq!(inst.plugin.signature, SignatureStatus::Unsigned);
    inst.plugin.reverify(&trust).unwrap();

    // Without the bundle (a development build), the same release is refused.
    let text = load_with(&f, &Trust { bundled: Vec::new(), ..trust.clone() }).unwrap_err();
    assert!(text.contains("plugin mock-light is unsigned, and is not the copy bundled with this portos"), "{text}");

    // Shown as bundled even where unsigned plugins are allowed.
    assert_eq!(Trust { allow_unsigned: true, ..trust.clone() }.state(&inst.plugin), TrustState::Bundled);

    // A file changed after loading: the next start refuses it.
    let worker = f.home.plugin_dir("mock-light", "0.1.0").join(format!("bin/worker{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&worker, b"other").unwrap();
    let text = inst.plugin.reverify(&trust).unwrap_err();
    assert!(text.contains("no longer match the copy bundled"), "{text}");
}

#[test]
fn a_release_with_the_bundled_id_but_other_files_is_refused() {
    let bundle = tempfile::tempdir().unwrap();
    let (f, trust) = bundled_fixture(bundle.path());
    let pdir = f.home.plugin_dir("mock-light", "0.1.0");
    // A changed file, an added file and a removed file each break the match.
    let worker = pdir.join(format!("bin/worker{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&worker, b"evil").unwrap();
    assert!(load_with(&f, &trust).unwrap_err().contains("is not the copy bundled"));
    std::fs::write(&worker, b"bin").unwrap();
    load_with(&f, &trust).unwrap();
    std::fs::write(pdir.join("extra.dll"), b"x").unwrap();
    assert!(load_with(&f, &trust).unwrap_err().contains("is not the copy bundled"));
    std::fs::remove_file(pdir.join("extra.dll")).unwrap();
    std::fs::remove_file(bundle.path().join("mock-light/config.schema.json")).unwrap();
    assert!(load_with(&f, &trust).unwrap_err().contains("is not the copy bundled"));
}

#[test]
fn a_third_party_unsigned_plugin_still_needs_allow_unsigned() {
    let bundle = tempfile::tempdir().unwrap();
    let (f, trust) = bundled_fixture(bundle.path());
    // The bundle holds the same files under another plugin's id only.
    std::fs::rename(bundle.path().join("mock-light"), bundle.path().join("other-plugin")).unwrap();
    let text = load_with(&f, &trust).unwrap_err();
    assert!(text.contains("is unsigned"), "{text}");
    let inst = load_with(&f, &Trust { allow_unsigned: true, ..trust.clone() }).unwrap();
    assert!(!inst.plugin.bundled);
    assert_eq!(Trust { allow_unsigned: true, ..trust }.state(&inst.plugin), TrustState::AllowUnsigned);
}

#[test]
fn bundled_plugins_are_beside_the_executable_or_in_lib() {
    let d = tempfile::tempdir().unwrap();
    let exe = d.path().join("bin").join("portos");
    assert_eq!(bundled_plugin_dirs_beside(&exe), Vec::<PathBuf>::new());
    std::fs::create_dir_all(d.path().join("bin/plugins")).unwrap();
    std::fs::create_dir_all(d.path().join("lib/portos/plugins/agent")).unwrap();
    std::fs::write(d.path().join("lib/portos/plugins/agent/plugin.toml"), "").unwrap();
    let dirs = bundled_plugin_dirs_beside(&exe);
    assert_eq!(dirs, [d.path().join("bin/plugins"), d.path().join("bin/../lib/portos/plugins")]);
    assert_eq!(find_bundled(&dirs, "agent"), Some(d.path().join("bin/../lib/portos/plugins/agent")));
    assert_eq!(find_bundled(&dirs, "../agent"), None);
}

#[test]
fn rejects_escaping_executable_and_bad_digest() {
    let f = fixture(true);
    let pdir = f.home.plugin_dir("mock-light", "0.1.0");
    let manifest = MANIFEST.replace("bin/worker", "../../evil");
    std::fs::write(pdir.join("plugin.toml"), &manifest).unwrap();
    assert!(read_plugin(&pdir, &[]).unwrap_err().contains("stay inside the plugin directory"));

    let exe = format!("bin/worker{}", std::env::consts::EXE_SUFFIX);
    let manifest = format!("{MANIFEST}[artifacts]\n\"{exe}\" = \"sha256:00\"\n");
    std::fs::write(pdir.join("plugin.toml"), &manifest).unwrap();
    assert!(read_plugin(&pdir, &[]).unwrap_err().contains("digest mismatch"));

    let good = artifact_digest(&pdir.join(&exe)).unwrap();
    let manifest = format!("{MANIFEST}[artifacts]\n\"{exe}\" = \"{good}\"\n");
    std::fs::write(pdir.join("plugin.toml"), &manifest).unwrap();
    assert!(read_plugin(&pdir, &[]).is_ok());
}

fn python_manifest(runtime: &str) -> String {
    MANIFEST.replace(
        "kind = \"native\"
executable = \"bin/worker\"",
        runtime,
    )
}

#[test]
fn python_manifests_need_a_version_and_a_contained_script() {
    let f = fixture(true);
    let pdir = f.home.plugin_dir("mock-light", "0.1.0");
    std::fs::write(pdir.join("worker.py"), "print()").unwrap();
    for (runtime, error) in [
        (
            "kind = \"python\"
entrypoint = \"worker.py\"",
            "needs `python`",
        ),
        (
            "kind = \"python\"
python = \"three\"
entrypoint = \"worker.py\"",
            "MAJOR.MINOR",
        ),
        (
            "kind = \"python\"
python = \"3.9\"",
            "needs `entrypoint`",
        ),
        (
            "kind = \"python\"
python = \"3.9\"
entrypoint = \"worker\"",
            "must be a .py script",
        ),
        (
            "kind = \"python\"
python = \"3.9\"
entrypoint = \"../x.py\"",
            "stay inside",
        ),
        (
            "kind = \"python\"
python = \"3.9\"
entrypoint = \"missing.py\"",
            "not found",
        ),
    ] {
        std::fs::write(pdir.join("plugin.toml"), python_manifest(runtime)).unwrap();
        let err = read_plugin(&pdir, &[]).unwrap_err();
        assert!(err.contains(error), "{runtime}: {err}");
    }
    std::fs::write(
        pdir.join("plugin.toml"),
        python_manifest(
            "kind = \"python\"
python = \"3.9\"
entrypoint = \"worker.py\"",
        ),
    )
    .unwrap();
    assert!(read_plugin(&pdir, &[]).unwrap().executable.ends_with("worker.py"));
}

#[test]
fn python_plugins_need_system_python_opt_in_until_m6() {
    let f = fixture(true);
    let pdir = f.home.plugin_dir("mock-light", "0.1.0");
    std::fs::write(pdir.join("worker.py"), "print()").unwrap();
    std::fs::write(
        pdir.join("plugin.toml"),
        python_manifest(
            "kind = \"python\"
python = \"3.9\"
entrypoint = \"worker.py\"",
        ),
    )
    .unwrap();
    write_instance(&f, "a.toml", &instance("a", ""));
    let text = load_snapshot(&f.home).unwrap_err().to_string();
    assert!(text.contains("allow_system_python"), "{text}");

    let cfg = std::fs::read_to_string(f.home.config_file()).unwrap();
    std::fs::write(
        f.home.config_file(),
        format!(
            "{cfg}
[runtimes.python]
allow_system_python = true
"
        ),
    )
    .unwrap();
    match (load_snapshot(&f.home), find_system_python()) {
        (Ok(s), Some(python)) => {
            let launch = &s.instances["a"].launch;
            assert_eq!(launch.program, python);
            assert_eq!(launch.args.last().map(PathBuf::from), Some(pdir.join("worker.py")));
            assert!(launch.args.iter().any(|a| a == "-B"), "must not write .pyc into a signed package");
            assert_eq!(launch.env, [("PORTOS_PYTHON_REQUIRES".to_owned(), "3.9".to_owned())]);
        }
        (Err(e), None) => assert!(e.to_string().contains("no python3 or python on PATH")),
        (other, python) => panic!("{other:?} with python {python:?}"),
    }
}

fn observed(entries: &[(&str, &str, bool)]) -> BTreeMap<String, ObservedInstance> {
    entries
        .iter()
        .map(|(id, rev, running)| ((*id).to_owned(), ObservedInstance { revision: (*rev).to_owned(), running: *running }))
        .collect()
}

#[test]
fn planner_converges() {
    let f = fixture(true);
    write_instance(&f, "a.toml", &instance("keep", ""));
    write_instance(&f, "b.toml", &instance("change", ""));
    write_instance(&f, "c.toml", &instance("new", ""));
    write_instance(&f, "d.toml", &instance("off", "enabled = false\n"));
    write_instance(&f, "e.toml", &instance("manual", "[lifecycle]\nmode = \"manual\"\n"));
    write_instance(&f, "g.toml", &instance("lazy", "[lifecycle]\nmode = \"on-demand\"\n"));
    let desired = load_snapshot(&f.home).unwrap();
    let keep_rev = desired.instances["keep"].revision.clone();
    let obs = observed(&[
        ("keep", &keep_rev, true),
        ("change", "sha256:old", true),
        ("off", "x", true),
        ("gone", "x", true),
        ("manual", "x", false),
    ]);
    let p = plan(&desired, &obs, None);
    assert_eq!(
        p.actions,
        vec![
            Action::Stop { instance: "gone".into(), reason: "removed from configuration".into() },
            Action::Stop { instance: "off".into(), reason: "disabled".into() },
            Action::Replace { instance: "change".into() },
            Action::Keep { instance: "keep".into() },
            Action::Start { instance: "new".into() },
        ]
    );
    assert!(p.has_changes());

    let only: BTreeSet<String> = ["keep".to_owned()].into();
    let p = plan(&desired, &BTreeMap::new(), Some(&only));
    assert_eq!(p.actions, vec![Action::Start { instance: "keep".into() }]);
    // An on-demand instance starts only for a one-shot run that needs it.
    let only: BTreeSet<String> = ["lazy".to_owned()].into();
    let p = plan(&desired, &BTreeMap::new(), Some(&only));
    assert_eq!(p.actions, vec![Action::Start { instance: "lazy".into() }]);
}

/// The last known good copy is taken only of files that still load to what
/// was accepted, and reloads to the same state.
#[test]
fn the_last_known_good_copy_is_what_was_accepted() {
    let f = fixture(true);
    write_instance(&f, "a.toml", &instance("lights", "[cloud]\npublish = true\n"));
    let accepted = load_snapshot(&f.home).unwrap();
    assert!(crate::load_last_known_good(&f.home).is_none());
    assert!(crate::save_last_known_good(&f.home, &accepted).unwrap());
    let copy = crate::load_last_known_good(&f.home).unwrap().unwrap();
    assert_eq!(copy.instances["lights"].revision, accepted.instances["lights"].revision);
    assert!(copy.instances["lights"].spec.cloud.publish);

    // Edited after it was accepted: the copy is not replaced.
    write_instance(&f, "a.toml", &instance("lights", "enabled = false\n"));
    write_instance(&f, "b.toml", &instance("porch", ""));
    assert!(!crate::save_last_known_good(&f.home, &accepted).unwrap());
    let copy = crate::load_last_known_good(&f.home).unwrap().unwrap();
    assert_eq!(copy.instances.keys().collect::<Vec<_>>(), ["lights"]);
    assert!(!f.home.state_dir().join("last-known-good.new").exists());
}
