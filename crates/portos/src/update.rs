//! `portos update --from <dir>` (release plan §3, test plan I19 and R09):
//! updates an archive install from a release directory.
//!
//! The directory holds `release.json`, its detached Ed25519 signature
//! `release.json.sig` (base64), and the archives it names. Nothing is
//! trusted before the signature verifies against a key built into this
//! binary. Then the metadata must not have expired, must name a newer
//! version (no silent downgrade or replay of an old release), and the
//! archive for this platform must match its signed SHA-256. Only then is
//! the archive unpacked next to the running binary and swapped in; the
//! previous binary stays beside it as `<name>.old`, the rollback path.
//!
//! Release builds carry their trusted keys from `PORTOS_RELEASE_PUBLIC_KEYS`
//! at compile time. A development build has none and trusts only a key in
//! the `PORTOS_UPDATE_TEST_PUBLIC_KEY` environment variable: the isolated
//! test trust of the `dev` channel, which never reaches customers.
//!
//! ```json
//! {"product": "portos", "version": "0.2.0", "expires": 1767225600,
//!  "archives": {"windows-x64": {"name": "portos-0.2.0-windows-x64.zip", "sha256": "…"}}}
//! ```

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use ed25519_dalek::{Signature, Verifier as _, VerifyingKey};
use portos_jsonrpc::{RpcError, error_codes};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Keys built into release binaries (base64, comma-separated).
const RELEASE_KEYS: Option<&str> = option_env!("PORTOS_RELEASE_PUBLIC_KEYS");
/// The development build's test trust (see the module docs).
pub const TEST_KEY_VAR: &str = "PORTOS_UPDATE_TEST_PUBLIC_KEY";
pub const METADATA: &str = "release.json";
pub const SIGNATURE: &str = "release.json.sig";

fn fail(code: i64, reason: &str, message: impl Into<String>) -> RpcError {
    RpcError::new(code, message).with_data("reason", json!(reason))
}

fn denied(reason: &str, message: impl Into<String>) -> RpcError {
    fail(error_codes::DENIED, reason, message)
}

/// The trusted keys, and whether they are the development test trust.
pub fn trusted_keys() -> Result<(Vec<VerifyingKey>, bool), RpcError> {
    let built_in = RELEASE_KEYS.filter(|k| !k.trim().is_empty());
    let (list, test) = match (built_in, std::env::var(TEST_KEY_VAR).ok().filter(|k| !k.trim().is_empty())) {
        (Some(keys), _) => (keys.to_owned(), false),
        (None, Some(keys)) => (keys, true),
        (None, None) => {
            return Err(fail(
                error_codes::UNSUPPORTED,
                "UPDATE_NO_TRUSTED_KEY",
                format!(
                    "this development build has no release key and cannot verify updates; install a release build (for testing, set {TEST_KEY_VAR})"
                ),
            ));
        }
    };
    let keys = list.split(',').map(|k| parse_key(k.trim())).collect::<Result<Vec<_>, _>>()?;
    Ok((keys, test))
}

fn parse_key(b64: &str) -> Result<VerifyingKey, RpcError> {
    let bad = || fail(error_codes::UNSUPPORTED, "UPDATE_NO_TRUSTED_KEY", "a trusted update key is not a base64 Ed25519 public key");
    let bytes: [u8; 32] = base64::engine::general_purpose::STANDARD.decode(b64).ok().and_then(|b| b.try_into().ok()).ok_or_else(bad)?;
    VerifyingKey::from_bytes(&bytes).map_err(|_| bad())
}

/// This platform's archive name part, as `scripts/package.py` writes it.
#[must_use]
pub fn platform() -> String {
    let os = std::env::consts::OS;
    let arch = match std::env::consts::ARCH {
        "x86_64" if os == "linux" => "amd64",
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("{os}-{arch}")
}

/// A semantic version: `MAJOR.MINOR.PATCH[-PRE]`, build metadata ignored.
#[derive(Debug, PartialEq, Eq)]
struct Version {
    core: [u64; 3],
    pre: Vec<String>,
}

impl Version {
    fn parse(s: &str) -> Option<Self> {
        let s = s.split('+').next()?;
        let (core, pre) = s.split_once('-').map_or((s, None), |(c, p)| (c, Some(p)));
        let mut parts = core.split('.').map(|p| if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) { None } else { p.parse().ok() });
        let core = [parts.next()??, parts.next()??, parts.next()??];
        if parts.next().is_some() {
            return None;
        }
        let pre = pre.map_or_else(Vec::new, |p| p.split('.').map(str::to_owned).collect::<Vec<_>>());
        if pre.iter().any(String::is_empty) {
            return None;
        }
        Some(Self { core, pre })
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.core.cmp(&other.core).then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => Ordering::Equal,
            // A pre-release comes before its release.
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => {
                for (a, b) in self.pre.iter().zip(&other.pre) {
                    let o = match (a.parse::<u64>(), b.parse::<u64>()) {
                        (Ok(x), Ok(y)) => x.cmp(&y),
                        (Ok(_), Err(_)) => Ordering::Less,
                        (Err(_), Ok(_)) => Ordering::Greater,
                        (Err(_), Err(_)) => a.cmp(b),
                    };
                    if o != Ordering::Equal {
                        return o;
                    }
                }
                self.pre.len().cmp(&other.pre.len())
            }
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Signed metadata that verified, before its archive is checked.
#[derive(Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    /// This platform's archive file name and its signed SHA-256.
    pub name: String,
    pub sha256: String,
    /// The archive's top-level directory.
    pub root: String,
    /// How the release compares with the running version.
    pub order: Ordering,
}

impl Release {
    /// Refuses a release older than the running one: downgrades take the
    /// documented rollback path, never an update.
    pub fn refuse_downgrade(&self, running: &str) -> Result<(), RpcError> {
        if self.order == Ordering::Less {
            return Err(denied(
                "UPDATE_DOWNGRADE",
                format!("{} is older than the running {running}; downgrades use the documented rollback path", self.version),
            ));
        }
        Ok(())
    }

    /// Checks the archive's bytes against the signed hash.
    pub fn check_archive(&self, bytes: &[u8]) -> Result<(), RpcError> {
        let actual = Sha256::digest(bytes).iter().fold(String::with_capacity(64), |mut s, b| {
            use std::fmt::Write as _;
            let _ = write!(s, "{b:02x}");
            s
        });
        if !actual.eq_ignore_ascii_case(&self.sha256) {
            return Err(denied("UPDATE_CHECKSUM_MISMATCH", format!("{} does not match its signed SHA-256", self.name)));
        }
        Ok(())
    }

    #[must_use]
    pub fn verified(self, archive: PathBuf) -> Verified {
        Verified { current: self.order == Ordering::Equal, version: self.version, archive, root: self.root }
    }
}

/// A release that verified.
#[derive(Debug, PartialEq, Eq)]
pub struct Verified {
    pub version: String,
    /// The archive for this platform, checked against its signed hash.
    pub archive: PathBuf,
    /// The archive's top-level directory.
    pub root: String,
    /// The release is the version already running.
    pub current: bool,
}

/// Checks a release directory: signature, product, expiry, version and the
/// archive's hash. Pure apart from reading `dir`.
pub fn verify(dir: &Path, keys: &[VerifyingKey], running: &str, platform: &str, now_secs: u64) -> Result<Verified, RpcError> {
    let read = |name: &str| {
        fs::read(dir.join(name))
            .map_err(|e| fail(error_codes::NOT_FOUND, "UPDATE_NOT_A_RELEASE", format!("{}: {e}", dir.join(name).display())))
    };
    let release = verify_metadata(&read(METADATA)?, &read(SIGNATURE)?, keys, running, platform, now_secs)?;
    release.refuse_downgrade(running)?;
    let archive = dir.join(&release.name);
    let bytes = fs::read(&archive).map_err(|e| fail(error_codes::NOT_FOUND, "UPDATE_NO_ARCHIVE", format!("{}: {e}", archive.display())))?;
    release.check_archive(&bytes)?;
    Ok(release.verified(archive))
}

/// Checks signed metadata: signature, product, expiry, a parseable version
/// and this platform's archive entry. Does not refuse older versions, so
/// `update check` can report them; callers that install do.
pub fn verify_metadata(
    metadata: &[u8],
    signature: &[u8],
    keys: &[VerifyingKey],
    running: &str,
    platform: &str,
    now_secs: u64,
) -> Result<Release, RpcError> {
    let signature = base64::engine::general_purpose::STANDARD
        .decode(String::from_utf8_lossy(signature).trim())
        .ok()
        .and_then(|b| Signature::from_slice(&b).ok())
        .ok_or_else(|| denied("UPDATE_SIGNATURE_INVALID", format!("{SIGNATURE} is not a base64 Ed25519 signature")))?;
    if !keys.iter().any(|k| k.verify(metadata, &signature).is_ok()) {
        return Err(denied("UPDATE_SIGNATURE_INVALID", format!("{METADATA} is not signed by a trusted release key")));
    }
    // Signed from here on; a malformed field is still refused, never guessed.
    let malformed = |what: &str| denied("UPDATE_SIGNATURE_INVALID", format!("signed {METADATA} has no valid {what}"));
    let m: Value = serde_json::from_slice(metadata).map_err(|_| malformed("JSON"))?;
    if m["product"] != "portos" {
        return Err(malformed("product (expected \"portos\")"));
    }
    let version = m["version"].as_str().ok_or_else(|| malformed("version"))?;
    let expires = m["expires"].as_u64().ok_or_else(|| malformed("expires"))?;
    if expires <= now_secs {
        return Err(denied("UPDATE_EXPIRED", format!("the release metadata for {version} expired; get a current release")));
    }
    let new = Version::parse(version).ok_or_else(|| malformed("version"))?;
    let old = Version::parse(running).ok_or_else(|| RpcError::internal(format!("cannot parse the running version {running:?}")))?;
    let entry = &m["archives"][platform];
    let name = entry["name"]
        .as_str()
        .ok_or_else(|| fail(error_codes::NOT_FOUND, "UPDATE_NO_ARCHIVE", format!("release {version} has no archive for {platform}")))?;
    let expected = entry["sha256"].as_str().ok_or_else(|| malformed("sha256"))?;
    let root = name.strip_suffix(".zip").or_else(|| name.strip_suffix(".tar.gz")).ok_or_else(|| malformed("archive name"))?;
    // A plain file name: safe to join to a directory or a channel URL.
    if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b)) || root.is_empty() || root.starts_with('.') {
        return Err(malformed("archive name"));
    }
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(malformed("sha256"));
    }
    Ok(Release {
        version: version.to_owned(),
        name: name.to_owned(),
        sha256: expected.to_owned(),
        root: root.to_owned(),
        order: new.cmp(&old),
    })
}

/// Wall-clock seconds, only to compare with the signed `expires` stamp.
#[must_use]
pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Where a binary keeps its predecessor.
#[must_use]
pub fn previous_path(exe: &Path) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    exe.with_file_name(name)
}

fn tar_program() -> PathBuf {
    // The system's bsdtar reads .zip on Windows; Git's GNU tar does not.
    if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        Path::new(&root).join("System32").join("tar.exe")
    } else {
        PathBuf::from("tar")
    }
}

fn failed(what: &str, e: impl std::fmt::Display) -> RpcError {
    RpcError::internal(format!("update: {what}: {e}"))
}

/// What an archive install has beside the binary that an update replaces
/// with it. Keep the standalone CLI and the tray it launches in sync.
fn companions() -> &'static [&'static str] {
    if cfg!(windows) {
        &["plugins", "portosw.exe", "wifedive.exe", "WIFEDIVE.md", "portos-tray.exe"]
    } else if cfg!(target_os = "macos") {
        &["plugins", "wifedive", "WIFEDIVE.md", "portos-mac-backend", "portos-tray"]
    } else {
        &["plugins", "wifedive", "WIFEDIVE.md"]
    }
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// How long a rename waits for another program to let go of the file.
const RENAME_WAIT: Duration = Duration::from_secs(2);

/// `fs::rename`, waiting up to [`RENAME_WAIT`] for a file another program
/// holds open for a moment. On Windows an antivirus scans a new or just
/// started executable with a handle that does not allow a rename, and the
/// rename fails with a sharing violation (or access denied) until it is done.
fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    rename_within(from, to, RENAME_WAIT)
}

fn rename_within(from: &Path, to: &Path, wait: Duration) -> std::io::Result<()> {
    let deadline = std::time::Instant::now() + wait;
    loop {
        match fs::rename(from, to) {
            Err(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32)) && std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            done => return done,
        }
    }
}

fn remove_any(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Exchanges `a` and `b` (either may be missing) through `aside`. Doing it
/// again undoes it.
fn exchange(a: &Path, b: &Path, aside: &Path) -> std::io::Result<()> {
    let (has_a, has_b) = (exists(a), exists(b));
    remove_any(aside)?;
    if has_a {
        rename(a, aside)?;
    }
    if has_b && let Err(e) = rename(b, a) {
        if has_a {
            let _ = rename(aside, a);
        }
        return Err(e);
    }
    if has_a {
        rename(aside, b)?;
    }
    Ok(())
}

/// What an update put in place.
#[derive(Debug)]
pub struct Installed {
    /// The previous binary, kept for rollback.
    pub previous: PathBuf,
    /// The companions the archive replaced too, each kept as `<name>.old`.
    pub replaced: Vec<String>,
}

/// Unpacks the verified archive beside `exe` and swaps the binary in, with
/// the archive's companions,
/// keeping each previous one as `<name>.old`. On any failure everything
/// stays as it was.
pub fn install(verified: &Verified, exe: &Path) -> Result<Installed, RpcError> {
    let dir = exe.parent().ok_or_else(|| failed("the executable has no directory", exe.display()))?;
    // Beside the binary, so the final rename stays on one file system.
    let staging = dir.join(".portos-update");
    if staging.exists() {
        fs::remove_dir_all(&staging).map_err(|e| failed("cannot clear the previous staging directory", e))?;
    }
    fs::create_dir_all(&staging).map_err(|e| failed("cannot create the staging directory", e))?;
    let result = unpack_and_swap(verified, exe, &staging);
    let _ = fs::remove_dir_all(&staging);
    result
}

fn unpack_and_swap(verified: &Verified, exe: &Path, staging: &Path) -> Result<Installed, RpcError> {
    let tar = tar_program();
    let o = std::process::Command::new(&tar)
        .arg("-xf")
        .arg(&verified.archive)
        .arg("-C")
        .arg(staging)
        .output()
        .map_err(|e| failed(&format!("cannot run {}", tar.display()), e))?;
    if !o.status.success() {
        return Err(failed("cannot unpack the archive", String::from_utf8_lossy(&o.stderr).trim()));
    }
    let new = staging.join(&verified.root).join(format!("portos{}", std::env::consts::EXE_SUFFIX));
    let meta = fs::symlink_metadata(&new).map_err(|e| failed("the archive has no portos binary", e))?;
    if !meta.is_file() {
        return Err(failed("the archive's portos is not a regular file", new.display()));
    }
    let dir = exe.parent().ok_or_else(|| failed("the executable has no directory", exe.display()))?;
    let previous = previous_path(exe);
    remove_any(&previous).map_err(|e| failed(&format!("cannot remove {}", previous.display()), e))?;

    // Companions first; each is put back if a later step fails. A running
    // portosw.exe can be renamed, like the binary.
    let mut replaced: Vec<&str> = vec![];
    let undo = |replaced: &[&str]| {
        for name in replaced.iter().rev() {
            let target = dir.join(name);
            let old = previous_path(&target);
            let _ = remove_any(&target);
            if exists(&old) {
                let _ = rename(&old, &target);
            }
        }
    };
    for name in companions() {
        let source = staging.join(&verified.root).join(name);
        let target = dir.join(name);
        let old = previous_path(&target);
        // Rollback uses .old to identify the last update's companions. A
        // release without a tray must not restore one from two versions ago.
        if let Err(e) = remove_any(&old) {
            undo(&replaced);
            return Err(failed(&format!("cannot remove {}", old.display()), e));
        }
        if !exists(&source) {
            continue;
        }
        let step = if exists(&target) { rename(&target, &old) } else { Ok(()) };
        let step = step.and_then(|()| {
            rename(&source, &target).inspect_err(|_| {
                let _ = rename(&old, &target);
            })
        });
        if let Err(e) = step {
            undo(&replaced);
            return Err(failed(&format!("cannot replace {}", target.display()), e));
        }
        replaced.push(name);
    }

    let swapped = if cfg!(windows) {
        // A running .exe can be renamed but not replaced.
        rename(exe, &previous).map_err(|e| failed("cannot move the running binary aside", e)).and_then(|()| {
            rename(&new, exe).map_err(|e| {
                let _ = rename(&previous, exe);
                failed("cannot put the new binary in place", e)
            })
        })
    } else {
        // Keep a copy, then replace atomically: there is always a binary.
        fs::copy(exe, &previous)
            .map_err(|e| failed("cannot keep the previous binary", e))
            .and_then(|_| rename(&new, exe).map_err(|e| failed("cannot put the new binary in place", e)))
    };
    if let Err(e) = swapped {
        undo(&replaced);
        return Err(e);
    }
    Ok(Installed { previous, replaced: replaced.into_iter().map(str::to_owned).collect() })
}

/// What installed this binary, when an installer or package manager did:
/// it leaves a marker naming itself, `portos.managed` beside the
/// executable (the MSI) or `../lib/portos/managed` (the macOS and Debian
/// packages, Homebrew). winget unpacks a portable package unchanged, so it
/// cannot leave a marker; its packages are recognised by the folder winget
/// unpacks them into, `...\WinGet\Packages\<package>`. The executable's
/// resolved path is tried too, since a package manager may link it from
/// elsewhere (winget's `Links` folder, Homebrew's `bin`).
#[must_use]
pub fn managed_by(exe: &Path) -> Option<String> {
    let resolved = fs::canonicalize(exe).ok();
    let paths = [Some(exe), resolved.as_deref()];
    if paths.into_iter().flatten().any(in_winget_packages) {
        return Some("winget".to_owned());
    }
    paths.into_iter().flatten().filter_map(Path::parent).find_map(|dir| {
        [dir.join("portos.managed"), dir.join("../lib/portos/managed")].iter().find_map(|marker| {
            let text = fs::read_to_string(marker).ok()?;
            let name = text.trim();
            let plain = !name.is_empty() && name.len() <= 32 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
            plain.then(|| name.to_owned())
        })
    })
}

/// Whether `path` is inside a `WinGet/Packages` folder, where winget keeps
/// the portable packages it installs (per user under `%LOCALAPPDATA%\Microsoft`,
/// per machine under `%ProgramFiles%`).
fn in_winget_packages(path: &Path) -> bool {
    let names: Vec<String> = path.components().map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase()).collect();
    names.windows(2).any(|pair| pair[0] == "winget" && pair[1] == "packages")
}

/// How to update an install that `manager` owns.
#[must_use]
pub fn managed_update_hint(manager: &str) -> &'static str {
    match manager {
        "deb" => "your package manager (`sudo apt upgrade portos`)",
        "homebrew" => "`brew upgrade portos`",
        "msi" => "a newer Port OS installer (MSI)",
        "pkg" => "a newer Port OS installer package",
        "winget" => "`winget upgrade` with the package's identifier",
        _ => "the tool that installed it",
    }
}

/// Refuses to replace a binary that an installer or package manager owns:
/// its files are updated through that channel (test plan §9), or the
/// manager's record and the file on disk would disagree.
pub fn refuse_managed(exe: &Path) -> Result<(), RpcError> {
    match managed_by(exe) {
        None => Ok(()),
        Some(manager) => Err(denied(
            "UPDATE_MANAGED_INSTALL",
            format!("{} was installed by {manager}; update or roll it back with {}", exe.display(), managed_update_hint(&manager)),
        )),
    }
}

/// No previous binary to roll back to.
#[must_use]
pub fn rollback_unavailable(previous: &Path) -> RpcError {
    fail(
        error_codes::NOT_FOUND,
        "UPDATE_NO_PREVIOUS",
        format!("there is no previous binary at {}; only `portos update` keeps one", previous.display()),
    )
}

/// Puts the previous binary (`<name>.old`, kept by the last update) back in
/// place and keeps the current one as `<name>.old`, so a second rollback
/// undoes the first. The previous binary is the one this install ran
/// before, so it is not verified again. Companions the update replaced
/// are exchanged the same way.
pub fn rollback(exe: &Path) -> Result<Installed, RpcError> {
    let previous = previous_path(exe);
    if !fs::symlink_metadata(&previous).is_ok_and(|m| m.is_file()) {
        return Err(rollback_unavailable(&previous));
    }
    let dir = exe.parent().ok_or_else(|| failed("the executable has no directory", exe.display()))?;
    let aside = dir.join(".portos-rollback");
    remove_any(&aside).map_err(|e| failed(&format!("cannot remove {}", aside.display()), e))?;

    let mut restored: Vec<&str> = vec![];
    let swap = |name: &str| {
        let target = dir.join(name);
        exchange(&target, &previous_path(&target), &dir.join(format!(".portos-rollback-{name}")))
    };
    let undo = |restored: &[&str]| {
        for name in restored.iter().rev() {
            let _ = swap(name);
        }
    };
    for name in companions() {
        if !exists(&previous_path(&dir.join(name))) {
            continue;
        }
        if let Err(e) = swap(name) {
            undo(&restored);
            return Err(failed(&format!("cannot put the previous {name} back"), e));
        }
        restored.push(name);
    }

    let swapped = if cfg!(windows) {
        // A running .exe can be renamed but not replaced.
        rename(exe, &aside).map_err(|e| failed("cannot move the running binary aside", e)).and_then(|()| {
            rename(&previous, exe).map_err(|e| {
                let _ = rename(&aside, exe);
                failed("cannot put the previous binary in place", e)
            })
        })
    } else {
        // Copy, then replace atomically: there is always a binary.
        fs::copy(exe, &aside).map_err(|e| failed("cannot keep the current binary", e)).and_then(|_| {
            rename(&previous, exe).map_err(|e| {
                let _ = fs::remove_file(&aside);
                failed("cannot put the previous binary in place", e)
            })
        })
    };
    if let Err(e) = swapped {
        undo(&restored);
        return Err(e);
    }
    rename(&aside, &previous)
        .map_err(|e| failed(&format!("rolled back, but cannot keep the newer binary as {}", previous.display()), e))?;
    Ok(Installed { previous, replaced: restored.into_iter().map(str::to_owned).collect() })
}

/// The release channel: a base URL serving `release.json`,
/// `release.json.sig` and the archives, as `scripts/release.py` lays them
/// out. Fetching is read-only; nothing is trusted until the signature
/// verifies, so the channel needs no secrets and sends none.
pub struct Channel {
    client: reqwest::Client,
    base: reqwest::Url,
}

const METADATA_LIMIT: u64 = 1 << 20;
const SIGNATURE_LIMIT: u64 = 4 << 10;
const ARCHIVE_LIMIT: u64 = 1 << 30;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const METADATA_TIMEOUT: Duration = Duration::from_secs(30);
const ARCHIVE_TIMEOUT: Duration = Duration::from_mins(15);

fn allowed(url: &reqwest::Url) -> bool {
    let host = url.host_str().unwrap_or("");
    let loopback = host == "localhost"
        || host.trim_start_matches('[').trim_end_matches(']').parse::<std::net::IpAddr>().is_ok_and(|a| a.is_loopback());
    url.scheme() == "https" || (url.scheme() == "http" && loopback)
}

fn unreachable(url: &reqwest::Url, e: impl std::fmt::Display) -> RpcError {
    fail(error_codes::UNAVAILABLE, "UPDATE_SOURCE_UNREACHABLE", format!("cannot download {url}: {e}"))
}

impl Channel {
    /// Checks the URL: `https://`, or plain `http://` on a loopback address
    /// (a local mirror or test). Redirects must follow the same rule.
    pub fn new(url: &str) -> Result<Self, RpcError> {
        let usage = |m: String| fail(error_codes::INVALID_PARAMS, "UPDATE_SOURCE_INVALID", m);
        let mut base = reqwest::Url::parse(url).map_err(|e| usage(format!("the update channel {url:?} is not a URL: {e}")))?;
        if !allowed(&base) || base.cannot_be_a_base() || base.query().is_some() || base.fragment().is_some() {
            return Err(usage(format!("the update channel must be an https:// URL (plain http only on a loopback address), not {url:?}")));
        }
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        let client = reqwest::Client::builder()
            .user_agent(concat!("portos/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 5 {
                    attempt.error("too many redirects")
                } else if allowed(attempt.url()) {
                    attempt.follow()
                } else {
                    attempt.error("redirected away from https")
                }
            }))
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(|e| RpcError::internal(format!("cannot set up HTTPS: {e}")))?;
        Ok(Self { client, base })
    }

    #[must_use]
    pub fn url(&self) -> &str {
        self.base.as_str()
    }

    /// `release.json` and its signature, unverified.
    pub async fn metadata(&self) -> Result<(Vec<u8>, Vec<u8>), RpcError> {
        let mut metadata = Vec::new();
        self.get(METADATA, METADATA_LIMIT, METADATA_TIMEOUT, &mut metadata).await?;
        let mut signature = Vec::new();
        self.get(SIGNATURE, SIGNATURE_LIMIT, METADATA_TIMEOUT, &mut signature).await?;
        Ok((metadata, signature))
    }

    /// Downloads the release's archive into `dir` and checks it against the
    /// signed hash; a file that does not match is removed.
    pub async fn archive(&self, release: &Release, dir: &Path) -> Result<PathBuf, RpcError> {
        fs::create_dir_all(dir).map_err(|e| failed("cannot create the download directory", e))?;
        let path = dir.join(&release.name);
        let mut file = fs::File::create(&path).map_err(|e| failed("cannot create the download", e))?;
        let fetched = self.get(&release.name, ARCHIVE_LIMIT, ARCHIVE_TIMEOUT, &mut file).await;
        drop(file);
        let checked = fetched.and_then(|()| {
            let bytes = fs::read(&path).map_err(|e| failed("cannot read the download", e))?;
            release.check_archive(&bytes)
        });
        if let Err(e) = checked {
            let _ = fs::remove_file(&path);
            return Err(e);
        }
        Ok(path)
    }

    async fn get(&self, name: &str, limit: u64, timeout: Duration, out: &mut impl std::io::Write) -> Result<(), RpcError> {
        let url = self.base.join(name).map_err(|e| RpcError::internal(format!("update channel URL: {e}")))?;
        let mut response = self.client.get(url.clone()).timeout(timeout).send().await.map_err(|e| unreachable(&url, describe(&e)))?;
        match response.status().as_u16() {
            200 => {}
            404 => return Err(fail(error_codes::NOT_FOUND, "UPDATE_NOT_A_RELEASE", format!("{url} was not found"))),
            status => return Err(unreachable(&url, format!("HTTP {status}"))),
        }
        if response.content_length().is_some_and(|n| n > limit) {
            return Err(denied("UPDATE_TOO_LARGE", format!("{url} is larger than {limit} bytes")));
        }
        let mut total = 0_u64;
        while let Some(chunk) = response.chunk().await.map_err(|e| unreachable(&url, describe(&e)))? {
            total += chunk.len() as u64;
            if total > limit {
                return Err(denied("UPDATE_TOO_LARGE", format!("{url} is larger than {limit} bytes")));
            }
            out.write_all(&chunk).map_err(|e| failed("cannot write the download", e))?;
        }
        Ok(())
    }
}

/// The error and its causes on one line (reqwest's own message is terse).
fn describe(e: &reqwest::Error) -> String {
    let mut text = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(s) = source {
        text.push_str(": ");
        text.push_str(&s.to_string());
        source = s.source();
    }
    text
}

#[cfg(test)]
mod tests {

    /// A file another program holds open without delete sharing (as an
    /// antivirus scanning a new executable does) is renamed once it lets go,
    /// and one it never lets go of fails with the real error.
    #[cfg(windows)]
    #[test]
    fn a_rename_waits_for_a_file_held_open_for_a_moment() {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_SHARE_READ: u32 = 1;
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("portos.exe"), dir.path().join("portos.exe.old"));
        fs::write(&from, b"binary").unwrap();
        let hold = || fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&from).unwrap();

        let held = hold();
        let e = rename_within(&from, &to, Duration::ZERO).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(32), "{e}");
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _ = rx.recv();
            drop(held);
        });
        let renaming = std::thread::spawn({
            let (from, to) = (from.clone(), to.clone());
            move || rename_within(&from, &to, Duration::from_secs(10))
        });
        // The rename is waiting on the held file; then the holder lets go.
        let start = std::time::Instant::now();
        while !renaming.is_finished() && start.elapsed() < Duration::from_millis(300) {
            std::thread::yield_now();
        }
        assert!(!renaming.is_finished(), "the rename did not wait for the held file");
        tx.send(()).unwrap();
        holder.join().unwrap();
        renaming.join().unwrap().unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"binary");
        assert!(!from.exists());
    }
    use super::*;

    #[test]
    fn versions_order_like_semver() {
        let v = |s| Version::parse(s).unwrap();
        assert!(v("0.2.0") > v("0.1.9"));
        assert!(v("1.0.0") > v("1.0.0-rc.1"));
        assert!(v("1.0.0-rc.2") > v("1.0.0-rc.1"));
        assert!(v("1.0.0-rc.10") > v("1.0.0-rc.9"));
        assert!(v("1.0.0-beta") > v("1.0.0-1"), "alphanumeric after numeric");
        assert!(v("1.0.0-rc.1.1") > v("1.0.0-rc.1"));
        assert_eq!(v("1.2.3+build.5"), v("1.2.3"));
        for bad in ["1.2", "1.2.3.4", "v1.2.3", "1..3", "1.2.3-", "1.2.3-a..b", "x.y.z"] {
            assert!(Version::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn an_installer_marker_names_the_owner_of_the_binary() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("portos");
        fs::write(&exe, b"x").unwrap();
        assert_eq!(managed_by(&exe), None, "an archive install has no marker");
        assert!(refuse_managed(&exe).is_ok());

        // Unix prefixes: <prefix>/lib/portos/managed.
        fs::create_dir_all(dir.path().join("lib/portos")).unwrap();
        fs::write(dir.path().join("lib/portos/managed"), "pkg\n").unwrap();
        assert_eq!(managed_by(&exe).as_deref(), Some("pkg"));
        let e = refuse_managed(&exe).unwrap_err();
        assert_eq!(e.code, error_codes::DENIED);
        assert_eq!(e.data.as_ref().and_then(|d| d["reason"].as_str()), Some("UPDATE_MANAGED_INSTALL"));
        assert!(e.message.contains("installer package"), "{}", e.message);

        // The MSI: portos.managed beside the executable wins.
        fs::write(bin.join("portos.managed"), "msi").unwrap();
        assert_eq!(managed_by(&exe).as_deref(), Some("msi"));

        // Anything but a plain name is not a marker.
        fs::write(bin.join("portos.managed"), "").unwrap();
        fs::write(dir.path().join("lib/portos/managed"), "../../etc").unwrap();
        assert_eq!(managed_by(&exe), None);
        assert_eq!(managed_update_hint("homebrew"), "`brew upgrade portos`");
        assert_eq!(managed_update_hint("other"), "the tool that installed it");
    }

    #[test]
    fn a_winget_package_folder_names_winget_as_the_owner() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Microsoft").join("WinGet").join("Packages").join("Example.Portos_Microsoft.Winget.Source_x");
        let exe = root.join("portos-1.0.0-windows-x64").join("portos.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"x").unwrap();
        assert_eq!(managed_by(&exe).as_deref(), Some("winget"));
        let e = refuse_managed(&exe).unwrap_err();
        assert!(e.message.contains("winget upgrade"), "{}", e.message);
        // Case does not matter, as on Windows; a folder merely named winget is not enough.
        assert!(in_winget_packages(Path::new("C:/Program Files/WINGET/packages/X/portos.exe")));
        assert!(!in_winget_packages(Path::new("/home/u/winget/portos")));
        assert!(!in_winget_packages(Path::new("/opt/packages/winget/portos")));
    }

    #[test]
    fn the_platform_matches_the_archive_names() {
        let p = platform();
        assert!(["windows-x64", "windows-arm64", "macos-arm64", "macos-x64", "linux-amd64", "linux-arm64"].contains(&p.as_str()), "{p}");
    }

    #[test]
    fn a_channel_is_https_or_loopback_http() {
        for good in ["https://releases.example.com/portos/beta", "http://127.0.0.1:8080/c/", "http://[::1]/c", "http://localhost/c"] {
            let c = Channel::new(good).unwrap_or_else(|e| panic!("{good}: {e:?}"));
            assert!(c.url().ends_with('/'), "{good} becomes a directory: {}", c.url());
        }
        for bad in
            ["http://example.com/c", "ftp://127.0.0.1/c", "https://example.com/c?x=1", "https://example.com/c#f", "c/", "data:text/plain,x"]
        {
            let e = Channel::new(bad).err().unwrap_or_else(|| panic!("{bad} was accepted"));
            assert_eq!(e.code, error_codes::INVALID_PARAMS, "{bad}");
        }
    }

    #[test]
    fn signed_metadata_names_a_plain_archive_file() {
        use ed25519_dalek::{Signer as _, SigningKey};
        let key = SigningKey::from_bytes(&[7; 32]);
        let sign = |name: &str, sha: &str, version: &str| {
            let m = serde_json::to_vec(&json!({"product": "portos", "version": version, "expires": 4_102_444_800_u64,
                "archives": {"linux-amd64": {"name": name, "sha256": sha}}}))
            .unwrap();
            let sig = base64::engine::general_purpose::STANDARD.encode(key.sign(&m).to_bytes());
            verify_metadata(&m, sig.as_bytes(), &[key.verifying_key()], "1.0.0", "linux-amd64", 1)
        };
        let sha = "ab".repeat(32);
        let r = sign("portos-2.0.0-linux-amd64.tar.gz", &sha, "2.0.0").unwrap();
        assert_eq!((r.root.as_str(), r.order), ("portos-2.0.0-linux-amd64", Ordering::Greater));
        assert_eq!(sign("portos-0.9.0-linux-amd64.tar.gz", &sha, "0.9.0").unwrap().order, Ordering::Less, "a check may report it");
        assert!(sign("portos-0.9.0-linux-amd64.tar.gz", &sha, "0.9.0").unwrap().refuse_downgrade("1.0.0").is_err());
        for name in ["../portos.tar.gz", "a/b.tar.gz", "x.tar.gz?y", "%2e%2e.zip", ".hidden.zip", "portos.exe"] {
            assert!(sign(name, &sha, "2.0.0").is_err(), "{name}");
        }
        for bad_sha in ["", "xyz", &"0".repeat(63)] {
            assert!(sign("portos-2.0.0-linux-amd64.tar.gz", bad_sha, "2.0.0").is_err(), "{bad_sha}");
        }
    }

    #[test]
    fn the_previous_binary_sits_beside_it() {
        assert_eq!(previous_path(Path::new("/opt/portos/portos")), Path::new("/opt/portos/portos.old"));
        assert_eq!(previous_path(Path::new("C:/p/portos.exe")), Path::new("C:/p/portos.exe.old"));
    }
}
