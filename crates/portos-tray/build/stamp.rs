// The build stamp: which commit a binary was built from, whether the tree had uncommitted changes,
// and when. A build script calls `build_stamp()`, which sets, for the crate's code:
//
// - `PORTOS_BUILD_SHA`: the short commit (`3b84efb`), or `unknown` without git or a `.git`
//   (a source tarball);
// - `PORTOS_BUILD_DIRTY`: `1` when tracked files had uncommitted changes, else `0`;
// - `PORTOS_BUILD_UNIX`: the build time, seconds since the Unix epoch (`SOURCE_DATE_EPOCH` when
//   that is set, for a reproducible build);
// - `PORTOS_BUILD_UTC`: the same time as `2026-12-19 08:24 UTC`;
// - `PORTOS_BUILD_STAMP`: `3b84efb+dirty, built 2026-12-19 08:24 UTC`.
//
// It never fails the build. The script runs again when HEAD moves (the worktree's `HEAD` and
// `logs/HEAD` and the branch's loose ref: only those that exist, since cargo runs a
// script every time for a watched path that does not), when the crate's own files change and when
// `SOURCE_DATE_EPOCH` or `PORTOS_BUILD_ID` changes. With `PORTOS_BUILD_ID` set (the release
// workflow sets it) it runs on every build, so an installer's binaries always say what they were
// built from; without it a release build is incremental like a debug one. Otherwise `+dirty` and
// the time can be stale after edits in other crates only (watching the whole tree would rebuild
// these crates on every edit). Untracked files do not count as dirty. Read at run time with
// `build/build_info.rs`. Shared by `portos-tray`, `portos` and `portos-skydive` with `include!`.

/// `git <args>` in the crate's directory: its trimmed output, or `None` when git is missing or fails.
fn stamp_git(dir: &std::path::Path, args: &[&str]) -> Option<String> {
    let mut git = std::process::Command::new("git");
    // Never let `git status` rewrite the index (its stat refresh): nothing here changes the tree.
    git.env("GIT_OPTIONAL_LOCKS", "0").arg("-C").arg(dir).args(args).stderr(std::process::Stdio::null());
    let o = git.output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_owned())
}

/// `2026-12-19 08:24 UTC` for `secs` after the epoch (the civil calendar, from days since
/// 1970-01-01; no date crate).
fn stamp_utc(secs: u64) -> String {
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Days to a civil date (H. Hinnant's algorithm), shifted so a year starts in March.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02} UTC", rest / 3600, rest % 3600 / 60)
}

/// Tells cargo to run the script again when HEAD moves: the files git changes when it does, those
/// that exist only (a missing one would make cargo run the script on every build).
fn stamp_rerun(dir: &std::path::Path) {
    // Absolute (git 2.31 and later). Older git echoes the unknown `--path-format=absolute` back
    // rather than failing, so only an existing absolute directory counts; otherwise the relative
    // form, from `dir`.
    let path = |what: &str| {
        let absolute = stamp_git(dir, &["rev-parse", "--path-format=absolute", what])
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_dir());
        absolute.or_else(|| stamp_git(dir, &["rev-parse", what]).filter(|p| !p.is_empty()).map(|p| dir.join(p)).filter(|p| p.is_dir()))
    };
    let (Some(git_dir), Some(common)) = (path("--git-dir"), path("--git-common-dir")) else {
        return;
    };
    // `logs/HEAD` changes whenever HEAD moves, so `packed-refs` (rewritten by fetch and gc) need not be.
    let mut watched = vec![git_dir.join("HEAD"), git_dir.join("logs").join("HEAD")];
    if let Some(head_ref) = stamp_git(dir, &["symbolic-ref", "-q", "HEAD"]).filter(|r| !r.is_empty()) {
        watched.push(common.join(head_ref));
    }
    for file in watched.iter().filter(|p| p.is_file()) {
        println!("cargo:rerun-if-changed={}", file.display());
    }
}

/// The build time: `SOURCE_DATE_EPOCH` when set, else now.
fn stamp_time() -> u64 {
    use std::time::SystemTime;
    let given = std::env::var("SOURCE_DATE_EPOCH").ok().and_then(|s| s.trim().parse().ok());
    given.unwrap_or_else(|| SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs()))
}

/// Sets the `PORTOS_BUILD_*` variables for the crate (see the top of this file).
fn build_stamp() {
    let dir = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    stamp_rerun(&dir);
    println!("cargo:rerun-if-changed={}", dir.join("src").display());
    println!("cargo:rerun-if-changed={}", dir.join("Cargo.toml").display());
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    println!("cargo:rerun-if-env-changed=PORTOS_BUILD_ID");
    if std::env::var_os("PORTOS_BUILD_ID").is_some_and(|id| !id.is_empty()) {
        // A path that never exists: cargo runs the script on every build.
        println!("cargo:rerun-if-changed={}", dir.join("build").join("always-stamp-this-build").display());
    }
    let sha = stamp_git(&dir, &["rev-parse", "--short=7", "HEAD"]).filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit()));
    let dirty = sha.is_some() && stamp_git(&dir, &["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
    let sha = sha.unwrap_or_else(|| "unknown".to_owned());
    let secs = stamp_time();
    let utc = stamp_utc(secs);
    println!("cargo:rustc-env=PORTOS_BUILD_SHA={sha}");
    println!("cargo:rustc-env=PORTOS_BUILD_DIRTY={}", u8::from(dirty));
    println!("cargo:rustc-env=PORTOS_BUILD_UNIX={secs}");
    println!("cargo:rustc-env=PORTOS_BUILD_UTC={utc}");
    println!("cargo:rustc-env=PORTOS_BUILD_STAMP={sha}{}, built {utc}", if dirty { "+dirty" } else { "" });
}
