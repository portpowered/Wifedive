//! `portos update` on an archive install (test plan I19 and R09): a signed
//! release, from a directory or downloaded from the release channel,
//! replaces the binary and keeps the previous one; a bad signature, expired
//! metadata, a downgrade or a tampered archive changes nothing. `update
//! check` reports without changing anything. Runs a copy of the built
//! binary, so the swap is real; the channel is a file server on 127.0.0.1.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;

use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use portos_testkit::{TestHome, workspace_bin};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const EXE: &str = std::env::consts::EXE_SUFFIX;
const TRAY: &str = if cfg!(windows) { "portos-tray.exe" } else { "portos-tray" };

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn platform() -> String {
    let os = std::env::consts::OS;
    let arch = match std::env::consts::ARCH {
        "x86_64" if os == "linux" => "amd64",
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("{os}-{arch}")
}

struct Release {
    _dir: tempfile::TempDir,
    path: PathBuf,
    key: SigningKey,
    /// What the release's `portos` is: a different binary, so a swap shows.
    payload: Vec<u8>,
}

impl Release {
    fn new(version: &str) -> Self {
        Self::archive(version, cfg!(any(windows, target_os = "macos")))
    }

    fn archive(version: &str, include_tray: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let root = format!("portos-{version}-{}", platform());
        let tree = path.join("tree").join(&root);
        std::fs::create_dir_all(&tree).unwrap();
        let payload = std::fs::read(workspace_bin("portos-mock-light-worker")).unwrap();
        std::fs::write(tree.join(format!("portos{EXE}")), &payload).unwrap();
        std::fs::create_dir_all(tree.join("plugins/computer-use")).unwrap();
        std::fs::write(tree.join("plugins/computer-use/plugin.toml"), format!("new {version}")).unwrap();
        std::fs::write(tree.join(format!("wifedive{EXE}")), "new wifedive").unwrap();
        std::fs::write(tree.join("WIFEDIVE.md"), "new guide").unwrap();
        if include_tray {
            std::fs::write(tree.join(TRAY), "new tray").unwrap();
        }
        if cfg!(target_os = "macos") {
            std::fs::write(tree.join("portos-mac-backend"), "new helper").unwrap();
        }
        if cfg!(windows) {
            std::fs::write(tree.join("portosw.exe"), b"new portosw").unwrap();
        }
        let (name, tar, args): (String, PathBuf, Vec<&str>) = if cfg!(windows) {
            let sys = std::env::var_os("SystemRoot").unwrap();
            (format!("{root}.zip"), Path::new(&sys).join("System32").join("tar.exe"), vec!["-a", "-cf"])
        } else {
            (format!("{root}.tar.gz"), PathBuf::from("tar"), vec!["-czf"])
        };
        let status = Command::new(tar).args(args).arg(path.join(&name)).arg("-C").arg(path.join("tree")).arg(&root).status().unwrap();
        assert!(status.success());
        std::fs::remove_dir_all(path.join("tree")).unwrap();
        let key = SigningKey::from_bytes(&[7; 32]);
        let release = Self { _dir: dir, path, key, payload };
        let sha = hex(&Sha256::digest(std::fs::read(release.path.join(&name)).unwrap()));
        release.sign(&json!({
            "product": "portos",
            "version": version,
            "expires": 4_102_444_800_u64, // 2100
            "archives": {platform(): {"name": name, "sha256": sha}},
        }));
        release
    }

    fn sign(&self, metadata: &Value) {
        let bytes = serde_json::to_vec_pretty(metadata).unwrap();
        std::fs::write(self.path.join("release.json"), &bytes).unwrap();
        std::fs::write(self.path.join("release.json.sig"), b64(&self.key.sign(&bytes).to_bytes())).unwrap();
    }

    fn metadata(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.path.join("release.json")).unwrap()).unwrap()
    }

    fn public_key(&self) -> String {
        b64(self.key.verifying_key().as_bytes())
    }
}

/// Writes a stand-in binary the test will run, keeping it executable on
/// Unix (a swap may have left a file without the execute bit there).
fn write_exe(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut s, b| {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// A copy of the built `portos`, as an archive install.
struct Install {
    _dir: tempfile::TempDir,
    exe: PathBuf,
    original: Vec<u8>,
    home: TestHome,
}

impl Install {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join(format!("portos{EXE}"));
        std::fs::copy(workspace_bin("portos"), &exe).unwrap();
        let original = std::fs::read(&exe).unwrap();
        // What came with the archive beside the binary.
        std::fs::create_dir_all(dir.path().join("plugins/computer-use")).unwrap();
        std::fs::write(dir.path().join("plugins/computer-use/plugin.toml"), "old").unwrap();
        std::fs::write(dir.path().join(format!("wifedive{EXE}")), "old wifedive").unwrap();
        std::fs::write(dir.path().join("WIFEDIVE.md"), "old guide").unwrap();
        if cfg!(any(windows, target_os = "macos")) {
            std::fs::write(dir.path().join(TRAY), "old tray").unwrap();
        }
        if cfg!(target_os = "macos") {
            std::fs::write(dir.path().join("portos-mac-backend"), "old helper").unwrap();
        }
        if cfg!(windows) {
            std::fs::write(dir.path().join("portosw.exe"), b"old portosw").unwrap();
        }
        Self { _dir: dir, exe, original, home: TestHome::new() }
    }

    fn update(&self, release: &Release, key: Option<&str>, extra: &[&str]) -> Output {
        let from = release.path.to_str().unwrap();
        self.portos(key, &[&["update", "--from", from], extra].concat())
    }

    fn portos(&self, key: Option<&str>, args: &[&str]) -> Output {
        let mut c = Command::new(&self.exe);
        c.arg("--home").arg(self.home.path()).arg("--json").args(args);
        match key {
            Some(k) => c.env("PORTOS_UPDATE_TEST_PUBLIC_KEY", k),
            None => c.env_remove("PORTOS_UPDATE_TEST_PUBLIC_KEY"),
        };
        c.output().unwrap()
    }

    fn unchanged(&self) {
        assert_eq!(std::fs::read(&self.exe).unwrap(), self.original, "the installed binary is untouched");
        assert!(!self.exe.with_file_name(format!("portos{EXE}.old")).exists());
        assert!(!self.exe.with_file_name(".portos-download").exists(), "no download left behind");
        assert_eq!(self.read("plugins/computer-use/plugin.toml"), "old", "the bundled plugins are untouched");
        assert!(!self.exe.with_file_name("plugins.old").exists());
        if cfg!(any(windows, target_os = "macos")) {
            assert_eq!(self.read(TRAY), "old tray");
            assert!(!self.exe.with_file_name(format!("{TRAY}.old")).exists());
        }
        if cfg!(windows) {
            assert_eq!(self.read("portosw.exe"), "old portosw");
            assert!(!self.exe.with_file_name("portosw.exe.old").exists());
        }
    }

    /// A file beside the binary, as text.
    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.exe.with_file_name(name)).unwrap()
    }
}

/// A release channel: serves a directory's files over HTTP on 127.0.0.1.
/// Stops and joins its thread when dropped.
struct Channel {
    url: String,
    requests: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Channel {
    fn serve(dir: &Path) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/channel/beta", listener.local_addr().unwrap());
        let (stop, requests) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
        let thread = {
            let (dir, stop, requests) = (dir.to_path_buf(), stop.clone(), requests.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    if let Ok(stream) = stream {
                        requests.fetch_add(1, Ordering::SeqCst);
                        let _ = respond(stream, &dir);
                    }
                }
            })
        };
        Self { url, requests, stop, thread: Some(thread) }
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.url.trim_start_matches("http://").split('/').next().unwrap());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn respond(mut stream: TcpStream, dir: &Path) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header == "\r\n" {
            break;
        }
    }
    let path = line.split_whitespace().nth(1).unwrap_or("");
    let file = path.strip_prefix("/channel/beta/").filter(|n| !n.contains(['/', '\\']));
    match file.and_then(|n| std::fs::read(dir.join(n)).ok()) {
        Some(body) => {
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())?;
            stream.write_all(&body)
        }
        None => write!(stream, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
    }
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn i19_a_signed_release_replaces_the_binary_and_keeps_the_previous_one() {
    let install = Install::new();
    let release = Release::new("99.0.0");
    let key = release.public_key();

    let dry = install.update(&release, Some(&key), &["--dry-run"]);
    assert!(dry.status.success(), "{}", stderr(&dry));
    let report: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(
        (report["to"].as_str(), report["dryRun"].as_bool(), report["testTrust"].as_bool()),
        (Some("99.0.0"), Some(true), Some(true))
    );
    install.unchanged();

    let o = install.update(&release, Some(&key), &[]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stderr(&o).contains("test key"), "a development build says it uses test trust");
    let report: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(report["updated"], true);
    assert_eq!(report["from"], env!("CARGO_PKG_VERSION"));
    assert_eq!(std::fs::read(&install.exe).unwrap(), release.payload, "the new binary is in place");
    let previous = PathBuf::from(report["previous"].as_str().unwrap());
    assert_eq!(std::fs::read(&previous).unwrap(), install.original, "the previous binary is kept for rollback");
    assert!(!install.exe.with_file_name(".portos-update").exists(), "no staging left behind");

    // The archive's companions came with it, each keeping the previous one.
    let companions: &[&str] = if cfg!(windows) {
        &["plugins", "portosw.exe", "wifedive.exe", "WIFEDIVE.md", TRAY]
    } else if cfg!(target_os = "macos") {
        &["plugins", "wifedive", "WIFEDIVE.md", "portos-mac-backend", TRAY]
    } else {
        &["plugins", "wifedive", "WIFEDIVE.md"]
    };
    assert_eq!(install.read(&format!("wifedive{EXE}")), "new wifedive");
    assert_eq!(report["replaced"], json!(companions));
    assert_eq!(install.read("plugins/computer-use/plugin.toml"), "new 99.0.0");
    assert_eq!(install.read("plugins.old/computer-use/plugin.toml"), "old");
    if cfg!(any(windows, target_os = "macos")) {
        assert_eq!(install.read(TRAY), "new tray");
        assert_eq!(install.read(&format!("{TRAY}.old")), "old tray");
    }
    if cfg!(windows) {
        assert_eq!((install.read("portosw.exe").as_str(), install.read("portosw.exe.old").as_str()), ("new portosw", "old portosw"));
    }

    // Rolling back puts all of them back, and keeps the newer ones as .old.
    write_exe(&install.exe, &install.original); // the stand-in cannot run
    std::fs::write(&previous, b"previous").unwrap();
    let o = install.portos(None, &["update", "--rollback"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let report: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(report["replaced"], json!(companions));
    assert_eq!(install.read("plugins/computer-use/plugin.toml"), "old");
    assert_eq!(install.read("plugins.old/computer-use/plugin.toml"), "new 99.0.0");
    assert_eq!(install.read(&format!("wifedive{EXE}")), "old wifedive");
    assert_eq!(install.read("WIFEDIVE.md"), "old guide");
    if cfg!(any(windows, target_os = "macos")) {
        assert_eq!(install.read(TRAY), "old tray");
        assert_eq!(install.read(&format!("{TRAY}.old")), "new tray");
    }
    if cfg!(windows) {
        assert_eq!(install.read("portosw.exe"), "old portosw");
    }
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn an_archive_without_a_tray_leaves_the_installed_tray_alone() {
    let install = Install::new();
    let release = Release::archive("99.0.0", false);
    // Simulate the backups from a previous update that did replace the tray.
    std::fs::write(install.exe.with_file_name(format!("portos{EXE}.old")), "previous portos").unwrap();
    std::fs::write(install.exe.with_file_name(format!("{TRAY}.old")), "previous tray").unwrap();
    let o = install.update(&release, Some(&release.public_key()), &[]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(install.read(&format!("wifedive{EXE}")), "new wifedive");
    assert_eq!(install.read(TRAY), "old tray");
    assert!(!install.exe.with_file_name(format!("{TRAY}.old")).exists());

    write_exe(&install.exe, &install.original); // the stand-in cannot run
    let o = install.portos(None, &["update", "--rollback"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(install.read(&format!("wifedive{EXE}")), "old wifedive");
    assert_eq!(install.read(TRAY), "old tray");
    assert!(!install.exe.with_file_name(format!("{TRAY}.old")).exists());
}

#[cfg(windows)]
#[test]
fn a_binary_that_cannot_be_swapped_leaves_the_companions_as_they_were() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let install = Install::new();
    let release = Release::new("99.0.0");
    // Held open without delete sharing, the binary cannot be renamed, but it
    // still runs; the companions are swapped first and must be put back.
    let _held = std::fs::OpenOptions::new().read(true).share_mode(1 /* FILE_SHARE_READ */).open(&install.exe).unwrap();
    let o = install.update(&release, Some(&release.public_key()), &[]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(stderr(&o).contains("cannot move the running binary aside"), "{}", stderr(&o));
    install.unchanged();
}

#[test]
fn r09_an_untrusted_expired_older_or_tampered_release_changes_nothing() {
    let install = Install::new();
    let release = Release::new("99.0.0");
    let key = release.public_key();
    let refused = |o: Output, reason: &str| {
        assert_eq!(o.status.code(), Some(8), "DENIED: {}", stderr(&o));
        assert!(stderr(&o).contains(reason), "{reason}: {}", stderr(&o));
        install.unchanged();
    };

    // No trusted key at all.
    let o = install.update(&release, None, &[]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(stderr(&o).contains("no release key"), "{}", stderr(&o));
    install.unchanged();

    // Another key.
    let other = b64(SigningKey::from_bytes(&[9; 32]).verifying_key().as_bytes());
    refused(install.update(&release, Some(&other), &[]), "not signed by a trusted release key");

    // Edited after signing.
    let good = std::fs::read(release.path.join("release.json")).unwrap();
    let edited = String::from_utf8(good.clone()).unwrap().replace("99.0.0", "99.0.1");
    std::fs::write(release.path.join("release.json"), edited).unwrap();
    refused(install.update(&release, Some(&key), &[]), "not signed by a trusted release key");
    std::fs::write(release.path.join("release.json"), &good).unwrap();

    // Expired, older, or an archive that does not match its signed hash.
    let mut m = release.metadata();
    m["expires"] = json!(1);
    release.sign(&m);
    refused(install.update(&release, Some(&key), &[]), "expired");

    let mut m = release.metadata();
    m["expires"] = json!(4_102_444_800_u64);
    m["version"] = json!("0.0.1");
    release.sign(&m);
    refused(install.update(&release, Some(&key), &[]), "older than the running");

    let mut m = release.metadata();
    m["version"] = json!("99.0.0");
    m["archives"][platform()]["sha256"] = json!("0".repeat(64));
    release.sign(&m);
    refused(install.update(&release, Some(&key), &[]), "does not match its signed SHA-256");

    // No archive for this platform.
    let mut m = release.metadata();
    m["archives"] = json!({"plan9-mips": m["archives"][platform()].clone()});
    release.sign(&m);
    let o = install.update(&release, Some(&key), &[]);
    assert_eq!(o.status.code(), Some(7), "NOT_FOUND: {}", stderr(&o));
    install.unchanged();
}

#[test]
fn the_running_version_is_already_up_to_date() {
    let install = Install::new();
    let release = Release::new(env!("CARGO_PKG_VERSION"));
    let o = install.update(&release, Some(&release.public_key()), &[]);
    assert!(o.status.success(), "{}", stderr(&o));
    let report: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(report["updated"], false);
    install.unchanged();
}

#[test]
fn update_check_reports_the_channel_release_and_changes_nothing() {
    let install = Install::new();
    let release = Release::new("99.0.0");
    let key = release.public_key();
    let channel = Channel::serve(&release.path);

    let o = install.portos(Some(&key), &["update", "check", "--url", &channel.url]);
    assert!(o.status.success(), "{}", stderr(&o));
    let report: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!((report["latest"].as_str(), report["updateAvailable"].as_bool()), (Some("99.0.0"), Some(true)), "{report}");
    assert_eq!(report["running"], env!("CARGO_PKG_VERSION"));
    assert_eq!(report["channel"], format!("{}/", channel.url));
    assert_eq!(channel.requests.load(Ordering::SeqCst), 2, "only release.json and its signature: the archive is not downloaded");
    install.unchanged();

    // An older release on the channel is reported, not refused, by a check.
    let mut m = release.metadata();
    m["version"] = json!("0.0.1");
    release.sign(&m);
    let o = install.portos(Some(&key), &["update", "check", "--url", &channel.url]);
    assert!(o.status.success(), "{}", stderr(&o));
    let report: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(report["updateAvailable"], false);

    // A channel signed by another key is refused by a check too.
    let other = b64(SigningKey::from_bytes(&[9; 32]).verifying_key().as_bytes());
    let o = install.portos(Some(&other), &["update", "check", "--url", &channel.url]);
    assert_eq!(o.status.code(), Some(8), "{}", stderr(&o));
}

#[test]
fn update_downloads_from_the_configured_channel_and_swaps_the_binary() {
    let install = Install::new();
    let release = Release::new("99.0.0");
    let key = release.public_key();
    let channel = Channel::serve(&release.path);

    // No channel anywhere: a usage error that names both ways to give one.
    let o = install.portos(Some(&key), &["update"]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(stderr(&o).contains("[update] url"), "{}", stderr(&o));

    let config = install.home.path().join("config").join("portos.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, format!("{text}\n[update]\nurl = \"{}\"\n", channel.url)).unwrap();

    let dry = install.portos(Some(&key), &["update", "--dry-run"]);
    assert!(dry.status.success(), "{}", stderr(&dry));
    install.unchanged();

    let o = install.portos(Some(&key), &["update"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let report: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!((report["updated"].as_bool(), report["to"].as_str()), (Some(true), Some("99.0.0")), "{report}");
    assert_eq!(report["source"], format!("{}/", channel.url));
    assert_eq!(std::fs::read(&install.exe).unwrap(), release.payload, "the downloaded binary is in place");
    assert!(!install.exe.with_file_name(".portos-download").exists(), "the download is removed");
    assert!(!install.exe.with_file_name(".portos-update").exists(), "no staging left behind");
}

#[test]
fn a_tampered_or_missing_download_or_an_insecure_channel_changes_nothing() {
    let install = Install::new();
    let release = Release::new("99.0.0");
    let key = release.public_key();
    let channel = Channel::serve(&release.path);

    // The archive on the channel does not match its signed hash.
    let archive = release.metadata()["archives"][platform()]["name"].as_str().unwrap().to_owned();
    let good = std::fs::read(release.path.join(&archive)).unwrap();
    std::fs::write(release.path.join(&archive), b"not the release").unwrap();
    let o = install.portos(Some(&key), &["update", "--url", &channel.url]);
    assert_eq!(o.status.code(), Some(8), "{}", stderr(&o));
    assert!(stderr(&o).contains("does not match its signed SHA-256"), "{}", stderr(&o));
    install.unchanged();

    // The archive is missing from the channel.
    std::fs::remove_file(release.path.join(&archive)).unwrap();
    let o = install.portos(Some(&key), &["update", "--url", &channel.url]);
    assert_eq!(o.status.code(), Some(7), "NOT_FOUND: {}", stderr(&o));
    install.unchanged();
    std::fs::write(release.path.join(&archive), good).unwrap();

    // Plain HTTP is refused off loopback, before any request.
    let o = install.portos(Some(&key), &["update", "check", "--url", "http://example.invalid/beta"]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(stderr(&o).contains("https://"), "{}", stderr(&o));

    // --from and --url are two different sources.
    let from = release.path.to_str().unwrap();
    let o = install.portos(Some(&key), &["update", "--from", from, "--url", &channel.url]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    install.unchanged();
}

#[test]
fn rollback_puts_the_previous_binary_back_and_keeps_this_one() {
    let install = Install::new();
    let previous = install.exe.with_file_name(format!("portos{EXE}.old"));

    // Nothing to roll back to yet.
    let o = install.portos(None, &["update", "--rollback"]);
    assert_eq!(o.status.code(), Some(7), "NOT_FOUND: {}", stderr(&o));
    assert!(stderr(&o).contains("only `portos update` keeps one"), "{}", stderr(&o));
    install.unchanged();

    // As an update leaves it: the earlier binary beside this one.
    let earlier = std::fs::read(workspace_bin("portos-mock-light-worker")).unwrap();
    write_exe(&previous, &earlier);

    let dry = install.portos(None, &["update", "--rollback", "--dry-run"]);
    assert!(dry.status.success(), "{}", stderr(&dry));
    assert_eq!(std::fs::read(&install.exe).unwrap(), install.original, "a dry run changes nothing");
    assert_eq!(std::fs::read(&previous).unwrap(), earlier);

    let o = install.portos(None, &["update", "--rollback"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let report: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!((report["rolledBack"].as_bool(), report["serviceRestarted"].as_bool()), (Some(true), Some(false)), "{report}");
    assert_eq!(std::fs::read(&install.exe).unwrap(), earlier, "the earlier binary is back");
    assert_eq!(std::fs::read(&previous).unwrap(), install.original, "the newer one is kept, so the rollback can be undone");
    assert!(!install.exe.with_file_name(".portos-rollback").exists(), "nothing left aside");

    // The installed binary is now the stand-in; put portos back to check usage.
    write_exe(&install.exe, &install.original);
    let o = install.portos(None, &["update", "--rollback", "--from", "x"]);
    assert_eq!(o.status.code(), Some(2), "--rollback takes no source: {}", stderr(&o));
}

#[test]
fn an_install_owned_by_an_installer_is_left_to_it() {
    let install = Install::new();
    let release = Release::new("99.0.0");
    let key = release.public_key();
    let channel = Channel::serve(&release.path);
    std::fs::write(install.exe.with_file_name("portos.managed"), "msi\n").unwrap();
    let previous = install.exe.with_file_name(format!("portos{EXE}.old"));

    for args in [
        vec!["update", "--from", release.path.to_str().unwrap()],
        vec!["update", "--url", &channel.url, "--dry-run"],
        vec!["update", "--rollback"],
    ] {
        let o = install.portos(Some(&key), &args);
        assert_eq!(o.status.code(), Some(8), "DENIED for {args:?}: {}", stderr(&o));
        assert!(stderr(&o).contains("was installed by msi; update or roll it back with a newer Port OS installer"), "{}", stderr(&o));
        install.unchanged();
        assert!(!previous.exists());
    }
    assert_eq!(channel.requests.load(Ordering::SeqCst), 0, "refused before the channel is asked");

    // A check still answers, and says who updates this install.
    let o = install.portos(Some(&key), &["update", "check", "--url", &channel.url]);
    assert!(o.status.success(), "{}", stderr(&o));
    let report: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!((report["managedBy"].as_str(), report["updateAvailable"].as_bool()), (Some("msi"), Some(true)), "{report}");
}
