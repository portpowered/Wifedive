//! Plugin package signatures (architecture plan §7, §12).
//!
//! `plugin.sig` holds an Ed25519 signature over a canonical statement that
//! lists every file of the release with its SHA-256. Changing, adding or
//! removing any file — including an unexpected executable — invalidates it.
//!
//! ```text
//! portos-plugin-signature-v1
//! <sha256 hex> <relative/path>     one line per file, sorted by path, `/` separators
//! ```
//!
//! Trust is a list of public keys (`ed25519:<base64>`). Release keys are not
//! compiled in until key custody is decided (architecture plan, open
//! decision 6); installations trust keys listed in `[plugins] trusted_keys`.

use std::fmt::Write as _;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signature, Signer as _, SigningKey, Verifier as _, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::load::hex;

pub const SIGNATURE_FILE: &str = "plugin.sig";
pub const FORMAT: &str = "portos-plugin-signature-v1";
const KEY_PREFIX: &str = "ed25519:";
const SECRET_PREFIX: &str = "ed25519-secret:";
/// Bounds the work a hostile package can cause while it is being verified.
const MAX_FILES: usize = 10_000;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SignatureFile {
    format: String,
    key: String,
    signature: String,
}

/// The outcome of checking a release directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureStatus {
    /// No `plugin.sig`.
    Unsigned,
    /// A valid signature by a trusted key.
    Trusted { key: String },
    /// Well-formed, but by a key this installation does not trust.
    UntrustedKey { key: String },
}

impl SignatureStatus {
    /// `unsigned`, `trusted` or `untrusted`, with the signing key if any.
    #[must_use]
    pub fn label(&self) -> (&'static str, Option<&str>) {
        match self {
            SignatureStatus::Unsigned => ("unsigned", None),
            SignatureStatus::Trusted { key } => ("trusted", Some(key)),
            SignatureStatus::UntrustedKey { key } => ("untrusted", Some(key)),
        }
    }
}

/// Parses `ed25519:<base64>`.
pub fn parse_public_key(text: &str) -> Result<VerifyingKey, String> {
    let b64 = text.trim().strip_prefix(KEY_PREFIX).ok_or_else(|| format!("public key must start with {KEY_PREFIX:?}"))?;
    let bytes: [u8; 32] =
        B64.decode(b64).ok().and_then(|b| b.try_into().ok()).ok_or_else(|| "public key is not 32 bytes of base64".to_owned())?;
    VerifyingKey::from_bytes(&bytes).map_err(|e| format!("invalid public key: {e}"))
}

#[must_use]
pub fn format_public_key(key: &VerifyingKey) -> String {
    format!("{KEY_PREFIX}{}", B64.encode(key.as_bytes()))
}

/// A new signing key from the OS random source.
pub fn generate_key() -> Result<SigningKey, String> {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| format!("no OS randomness: {e}"))?;
    Ok(SigningKey::from_bytes(&seed))
}

/// The private key file format: `ed25519-secret:<base64 seed>`.
#[must_use]
pub fn format_secret_key(key: &SigningKey) -> String {
    format!("{SECRET_PREFIX}{}\n", B64.encode(key.to_bytes()))
}

pub fn parse_secret_key(text: &str) -> Result<SigningKey, String> {
    let b64 = text.trim().strip_prefix(SECRET_PREFIX).ok_or_else(|| format!("private key file must start with {SECRET_PREFIX:?}"))?;
    let seed: [u8; 32] =
        B64.decode(b64).ok().and_then(|b| b.try_into().ok()).ok_or_else(|| "private key is not 32 bytes of base64".to_owned())?;
    Ok(SigningKey::from_bytes(&seed))
}

/// The canonical statement for a release directory. Read back from
/// [`crate::statement_cache`] when the process caches and no file changed.
pub fn statement(dir: &Path) -> Result<String, String> {
    let mut files = Vec::new();
    collect(dir, "", &mut files)?;
    files.sort();
    let fingerprint = crate::statement_cache::fingerprint(dir, &files);
    if let Some(cached) = fingerprint.as_deref().and_then(|f| crate::statement_cache::get(dir, f)) {
        return Ok(cached);
    }
    let mut out = format!("{FORMAT}\n");
    for rel in files {
        // Streamed: the agent plugin ships Codex, a file of hundreds of MB.
        let mut hasher = Sha256::new();
        std::fs::File::open(dir.join(&rel)).and_then(|mut f| std::io::copy(&mut f, &mut hasher)).map_err(|e| format!("{rel}: {e}"))?;
        let _ = writeln!(out, "{} {rel}", hex(&hasher.finalize()));
    }
    if let Some(fingerprint) = &fingerprint {
        crate::statement_cache::put(dir, fingerprint, &out);
    }
    Ok(out)
}

fn collect(dir: &Path, prefix: &str, out: &mut Vec<String>) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name().into_string().map_err(|n| format!("file name {} is not UTF-8", n.display()))?;
        let rel = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
        let kind = entry.file_type().map_err(|e| format!("{rel}: {e}"))?;
        if kind.is_symlink() {
            return Err(format!("{rel} is a symbolic link; signed packages contain only files and directories"));
        } else if kind.is_dir() {
            collect(&entry.path(), &rel, out)?;
        } else if rel != SIGNATURE_FILE {
            out.push(rel);
        }
        if out.len() > MAX_FILES {
            return Err(format!("more than {MAX_FILES} files"));
        }
    }
    Ok(())
}

/// Signs every file in `dir`, writing `plugin.sig`.
pub fn sign(dir: &Path, key: &SigningKey) -> Result<String, String> {
    let signature = key.sign(statement(dir)?.as_bytes());
    let file = SignatureFile {
        format: FORMAT.to_owned(),
        key: format_public_key(&key.verifying_key()),
        signature: B64.encode(signature.to_bytes()),
    };
    let text = toml::to_string(&file).map_err(|e| e.to_string())?;
    std::fs::write(dir.join(SIGNATURE_FILE), text).map_err(|e| format!("{SIGNATURE_FILE}: {e}"))?;
    Ok(file.key)
}

/// Checks `dir` against the trusted keys. A present but invalid signature
/// is an error whatever the trust settings: the package was altered.
pub fn verify(dir: &Path, trusted: &[VerifyingKey]) -> Result<SignatureStatus, String> {
    let text = match std::fs::read_to_string(dir.join(SIGNATURE_FILE)) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(SignatureStatus::Unsigned),
        Err(e) => return Err(format!("{SIGNATURE_FILE}: {e}")),
    };
    let file: SignatureFile = toml::from_str(&text).map_err(|e| format!("{SIGNATURE_FILE}: {}", e.message()))?;
    if file.format != FORMAT {
        return Err(format!("{SIGNATURE_FILE}: unsupported format {:?}", file.format));
    }
    let key = parse_public_key(&file.key).map_err(|e| format!("{SIGNATURE_FILE}: {e}"))?;
    let signature: [u8; 64] = B64
        .decode(&file.signature)
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| format!("{SIGNATURE_FILE}: signature is not 64 bytes of base64"))?;
    key.verify(statement(dir)?.as_bytes(), &Signature::from_bytes(&signature))
        .map_err(|_| "signature does not match the package contents; a file was changed, added or removed after signing".to_owned())?;
    let name = format_public_key(&key);
    Ok(if trusted.contains(&key) { SignatureStatus::Trusted { key: name } } else { SignatureStatus::UntrustedKey { key: name } })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("bin")).unwrap();
        std::fs::write(d.path().join("plugin.toml"), "manifest_version = 1\n").unwrap();
        std::fs::write(d.path().join("bin/worker"), b"\x7fELF binary").unwrap();
        d
    }

    #[test]
    fn keys_round_trip() {
        let k = generate_key().unwrap();
        assert_eq!(parse_secret_key(&format_secret_key(&k)).unwrap().to_bytes(), k.to_bytes());
        assert_eq!(parse_public_key(&format_public_key(&k.verifying_key())).unwrap(), k.verifying_key());
        assert!(parse_public_key("ed25519:AAAA").is_err());
        assert!(parse_public_key("rsa:AAAA").is_err());
    }

    #[test]
    fn statement_is_sorted_and_excludes_the_signature() {
        let d = package();
        std::fs::write(d.path().join(SIGNATURE_FILE), "x").unwrap();
        let s = statement(d.path()).unwrap();
        let paths: Vec<&str> = s.lines().skip(1).map(|l| l.split_once(' ').unwrap().1).collect();
        assert_eq!(paths, ["bin/worker", "plugin.toml"]);
        assert!(s.starts_with(FORMAT));
    }

    #[test]
    fn trusted_untrusted_and_unsigned() {
        let d = package();
        assert_eq!(verify(d.path(), &[]).unwrap(), SignatureStatus::Unsigned);
        let k = generate_key().unwrap();
        let name = sign(d.path(), &k).unwrap();
        assert_eq!(verify(d.path(), &[k.verifying_key()]).unwrap(), SignatureStatus::Trusted { key: name.clone() });
        let other = generate_key().unwrap().verifying_key();
        assert_eq!(verify(d.path(), &[other]).unwrap(), SignatureStatus::UntrustedKey { key: name });
    }

    #[test]
    fn any_change_to_the_package_breaks_the_signature() {
        let k = generate_key().unwrap();
        let trusted = [k.verifying_key()];
        for tamper in [
            |p: &Path| std::fs::write(p.join("bin/worker"), b"evil").unwrap(),
            |p: &Path| std::fs::write(p.join("bin/extra.exe"), b"evil").unwrap(),
            |p: &Path| std::fs::remove_file(p.join("plugin.toml")).unwrap(),
            |p: &Path| std::fs::rename(p.join("bin/worker"), p.join("bin/worker2")).unwrap(),
        ] {
            let d = package();
            sign(d.path(), &k).unwrap();
            tamper(d.path());
            let err = verify(d.path(), &trusted).unwrap_err();
            assert!(err.contains("does not match"), "{err}");
        }
    }

    #[test]
    fn a_swapped_key_line_is_rejected() {
        let d = package();
        let k = generate_key().unwrap();
        sign(d.path(), &k).unwrap();
        let attacker = generate_key().unwrap();
        let text = std::fs::read_to_string(d.path().join(SIGNATURE_FILE)).unwrap();
        let text = text.replace(&format_public_key(&k.verifying_key()), &format_public_key(&attacker.verifying_key()));
        std::fs::write(d.path().join(SIGNATURE_FILE), text).unwrap();
        assert!(verify(d.path(), &[attacker.verifying_key()]).is_err());
    }
}
