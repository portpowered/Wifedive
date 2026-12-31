//! Native help for macOS TCC. Never prompts or changes a grant.
use super::Privacy;
use portos_config::{Home, bundled_plugin, computer_instance, load_snapshot, signing};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

const PLUGIN: &str = "computer-use";
const HELPER: &str = "bin/portos-mac-backend";
const WORKER: &str = "bin/portos-computer-use-worker";

fn verified_helper(root: &Path, installed: &Path, release: &Path, worker: &Path) -> Option<PathBuf> {
    // The worker runs the helper next to its real executable. Never direct
    // the user to grant permission to the archive, a link, or a modified copy.
    let resolved = root.canonicalize().ok()?.join(installed.strip_prefix(root).ok()?);
    let path = resolved.join(HELPER);
    if !path.is_file()
        || path.canonicalize().ok()? != path
        || worker.canonicalize().ok()? != resolved.join(WORKER)
        || signing::statement(installed).ok()? != signing::statement(release).ok()?
    {
        return None;
    }
    Some(path)
}

fn helper(root: &Path, id: &str) -> Option<PathBuf> {
    let home = Home::open(root).ok()?;
    let state = load_snapshot(&home).ok()?;
    let instance = computer_instance(&state).ok()??;
    let spec = &instance.spec.instance;
    if spec.id != id || !spec.enabled || instance.config.get("backend").is_some_and(|b| b != "native") {
        return None;
    }
    verified_helper(root, &home.plugin_dir(PLUGIN, &spec.version), &bundled_plugin(PLUGIN)?, &instance.launch.program)
}

pub(super) fn open(root: &Path, destination: Privacy, id: &str) -> bool {
    let mut open = Command::new("/usr/bin/open");
    match destination {
        Privacy::RevealHelper => {
            let Some(path) = helper(root, id) else { return false };
            open.arg("-R").arg(path);
        }
        Privacy::Accessibility | Privacy::ScreenRecording => {
            let pane = if destination == Privacy::Accessibility { "Privacy_Accessibility" } else { "Privacy_ScreenCapture" };
            open.args(["-b", "com.apple.systempreferences"]).arg(format!("x-apple.systempreferences:com.apple.preference.security?{pane}"));
        }
    }
    open.status().is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    #[allow(clippy::unwrap_used)]
    fn only_reveal_the_active_unchanged_private_copy() {
        let tmp = portos_testkit::TestHome::new();
        let root = tmp.path();
        let installed = root.join("installed");
        let release = root.join("release");
        for dir in [&release, &installed] {
            fs::create_dir_all(dir.join("bin")).unwrap();
            fs::write(dir.join(HELPER), b"helper").unwrap();
            fs::write(dir.join(WORKER), b"worker").unwrap();
        }
        let worker = installed.join(WORKER);
        let check = || verified_helper(root, &installed, &release, &worker);
        assert_eq!(check(), Some(installed.join(HELPER).canonicalize().unwrap()));
        assert!(verified_helper(root, &installed, &release, &release.join(WORKER)).is_none());
        fs::write(installed.join(HELPER), b"edited").unwrap();
        assert!(check().is_none());
        fs::remove_file(installed.join(HELPER)).unwrap();
        symlink(release.join(HELPER), installed.join(HELPER)).unwrap();
        assert!(check().is_none());
        fs::remove_dir_all(&installed).unwrap();
        symlink(&release, &installed).unwrap();
        assert!(check().is_none());
    }
}
