// The build stamp: which commit a binary was built from, whether the tree had uncommitted changes,
// and when. A build script calls `build_stamp()`, which sets, for the crate's code:
//
// - `PORTOS_BUILD_SHA`: the short commit (`3b84efb`), or `unknown` without git or a `.git`
//   (a source tarball);
// - `PORTOS_BUILD_DIRTY`: `1` when tracked files had uncommitted changes, else `0`;
// - `PORTOS_BUILD_UNIX`: the build time, seconds since the Unix epoch;
// - `PORTOS_BUILD_UTC`: the same time as `2026-12-19 08:24 UTC`;
// - `PORTOS_BUILD_STAMP`: `3b84efb+dirty, built 2026-12-19 08:24 UTC`.
//
// It never fails the build. The script runs again when HEAD moves (the HEAD file and the ref it
// names, in a worktree's own git directory and the common one, or `packed-refs`) and when the
// crate's own files change; a release build runs it every time, so an installer's binaries always
// say what they were built from. A debug build's `+dirty` and time can be stale after edits in
// other crates only (watching the whole tree would rebuild these crates on every edit). Untracked
// files do not count as dirty. Read at run time with `build/build_info.rs`. Shared by
// `portos-tray`, `portos` and `portos-skydive` with `include!`.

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

/// Tells cargo to run the script again when HEAD moves.
fn stamp_rerun(dir: &std::path::Path) {
    let path = |args: &[&str]| stamp_git(dir, args).filter(|p| !p.is_empty()).map(|p| dir.join(p));
    let (Some(git_dir), Some(common)) = (path(&["rev-parse", "--git-dir"]), path(&["rev-parse", "--git-common-dir"])) else {
        return;
    };
    println!("cargo:rerun-if-changed={}", git_dir.join("HEAD").display());
    println!("cargo:rerun-if-changed={}", common.join("packed-refs").display());
    if let Some(head_ref) = stamp_git(dir, &["symbolic-ref", "-q", "HEAD"]).filter(|r| !r.is_empty()) {
        println!("cargo:rerun-if-changed={}", common.join(head_ref).display());
    }
}

/// Sets the `PORTOS_BUILD_*` variables for the crate (see the top of this file).
fn build_stamp() {
    let dir = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    stamp_rerun(&dir);
    println!("cargo:rerun-if-changed={}", dir.join("src").display());
    println!("cargo:rerun-if-changed={}", dir.join("Cargo.toml").display());
    if std::env::var("PROFILE").is_ok_and(|p| p == "release") {
        // A path that never exists: cargo runs the script on every release build.
        println!("cargo:rerun-if-changed={}", dir.join("build").join("always-stamp-a-release-build").display());
    }
    let sha = stamp_git(&dir, &["rev-parse", "--short=7", "HEAD"]).filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit()));
    let dirty = sha.is_some() && stamp_git(&dir, &["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
    let sha = sha.unwrap_or_else(|| "unknown".to_owned());
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let utc = stamp_utc(secs);
    println!("cargo:rustc-env=PORTOS_BUILD_SHA={sha}");
    println!("cargo:rustc-env=PORTOS_BUILD_DIRTY={}", u8::from(dirty));
    println!("cargo:rustc-env=PORTOS_BUILD_UNIX={secs}");
    println!("cargo:rustc-env=PORTOS_BUILD_UTC={utc}");
    println!("cargo:rustc-env=PORTOS_BUILD_STAMP={sha}{}, built {utc}", if dirty { "+dirty" } else { "" });
}
