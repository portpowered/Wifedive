//! The applications the Start menu lists: the shell's Applications folder
//! (`shell:AppsFolder`), which `Get-StartApps` reads too. It has store
//! apps (Settings, Clock, Teams), per-user installs (Discord) and the
//! shortcuts under the Start menu's Programs folders, each with the ID the
//! shell opens it by: an application user model ID (AUMID) such as
//! `Microsoft.WindowsAlarms_8wekyb3d8bbwe!App`, or a shortcut's parsing
//! name.
//!
//! The executable behind an entry is its shortcut's target, or for a store
//! app the `Executable` its package manifest gives its application. That is
//! the executable its windows belong to.

use std::fs;
use std::io;
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::UI::Shell::PropertiesSystem::PSGetPropertyKeyFromName;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, IShellItem2, KF_FLAG_DEFAULT, SHGetKnownFolderItem,
    SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};
use windows::core::{HSTRING, Interface, PWSTR};

/// One entry of the Start menu's application list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartApp {
    /// The name the Start menu shows (`Settings`, `Microsoft Teams`).
    pub name: String,
    /// The ID the shell opens it by, under `shell:AppsFolder`.
    pub id: String,
    /// A shortcut's target, when the entry is a shortcut.
    target: Option<PathBuf>,
    /// A store app's package folder, which holds its manifest.
    package: Option<PathBuf>,
}

impl StartApp {
    /// The executable this entry starts, whose windows are the app's:
    /// a shortcut's target, or the program a store app's manifest names.
    /// `None` when it is not a program (a document, a web link) or the
    /// manifest cannot be read. Reads the manifest from disk.
    #[must_use]
    pub fn exe(&self) -> Option<PathBuf> {
        if let Some(target) = &self.target {
            return target.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")).then(|| target.clone());
        }
        let package = self.package.as_ref()?;
        let (_, app) = self.id.split_once('!')?;
        let manifest = fs::read_to_string(package.join("AppxManifest.xml")).ok()?;
        let exe = manifest_executable(&manifest, app)?;
        Some(package.join(exe))
    }
}

/// The `Executable` a package manifest gives the application `app` (the
/// part of its AUMID after `!`), such as `SystemSettings.exe` or
/// `Notepad\Notepad.exe`, relative to the package folder.
#[must_use]
pub fn manifest_executable(manifest: &str, app: &str) -> Option<String> {
    let mut rest = manifest;
    while let Some(at) = rest.find("<Application") {
        rest = &rest[at + "<Application".len()..];
        // `<Applications>` and `<ApplicationContentUriRules>` are not it.
        if !rest.starts_with(|c: char| c.is_ascii_whitespace()) {
            continue;
        }
        let tag = &rest[..rest.find('>')?];
        if attribute(tag, "Id").is_some_and(|id| id.eq_ignore_ascii_case(app)) {
            return attribute(tag, "Executable").filter(|e| !e.is_empty()).map(str::to_owned);
        }
    }
    None
}

/// The value of `name="..."` in a tag's attributes, matched as a whole
/// attribute name (not `uap:Id` or `ProgId`).
fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = tag;
    while let Some(at) = rest.find(name) {
        let before = rest[..at].chars().next_back();
        let after = &rest[at + name.len()..];
        rest = after;
        if !before.is_some_and(|c| c.is_ascii_whitespace()) {
            continue;
        }
        let Some(value) = after.trim_start().strip_prefix('=') else { continue };
        let value = value.trim_start();
        let quote = value.chars().next().filter(|q| *q == '"' || *q == '\'')?;
        let value = &value[1..];
        return Some(&value[..value.find(quote)?]);
    }
    None
}

/// COM for this thread while it lives.
struct Com(bool);

impl Com {
    fn init() -> Self {
        // SAFETY: no pointers; a thread already in another apartment gets
        // RPC_E_CHANGED_MODE, which is fine for these calls and is not
        // balanced with an uninit.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        Self(hr.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx on this thread;
            // every COM object made under it has been released by now.
            unsafe { CoUninitialize() };
        }
    }
}

/// A shell string, freed once read.
fn take(p: PWSTR) -> Option<String> {
    if p.is_null() {
        return None;
    }
    // SAFETY: the shell returned a NUL-terminated string it allocated.
    let text = unsafe { p.to_string() }.ok();
    // SAFETY: the string came from CoTaskMemAlloc and is not used again.
    unsafe { CoTaskMemFree(Some(p.0.cast_const().cast())) };
    text.filter(|t| !t.trim().is_empty())
}

fn property_key(name: &str) -> Option<PROPERTYKEY> {
    let mut key = PROPERTYKEY::default();
    // SAFETY: the name is a NUL-terminated HSTRING that outlives the call;
    // `key` is a valid place.
    unsafe { PSGetPropertyKeyFromName(&HSTRING::from(name), &raw mut key) }.ok()?;
    Some(key)
}

fn string_property(item: &IShellItem2, key: Option<&PROPERTYKEY>) -> Option<String> {
    let key = key?;
    // SAFETY: `key` is a valid PROPERTYKEY for the call's duration.
    let value = unsafe { item.GetString(key) }.ok()?;
    take(value)
}

/// Every entry of the Start menu's application list, in the shell's order.
/// It starts nothing.
pub fn start_apps() -> io::Result<Vec<StartApp>> {
    let _com = Com::init();
    let target_key = property_key("System.Link.TargetParsingPath");
    let package_key = property_key("System.AppUserModel.PackageInstallPath");
    // SAFETY: the folder ID is a valid GUID; no token (this user).
    let folder: IShellItem = unsafe { SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None) }.map_err(io::Error::other)?;
    // SAFETY: no bind context; BHID_EnumItems is a valid handler ID.
    let items: IEnumShellItems = unsafe { folder.BindToHandler(None, &BHID_EnumItems) }.map_err(io::Error::other)?;
    let mut apps = Vec::new();
    loop {
        let mut batch: [Option<IShellItem>; 1] = [None];
        let mut fetched = 0u32;
        // SAFETY: `batch` has room for the one item asked for; `fetched` is
        // a valid place.
        if unsafe { items.Next(&mut batch, Some(&raw mut fetched)) }.is_err() || fetched == 0 {
            break;
        }
        let Some(item) = batch[0].take() else { break };
        // SAFETY: the item is live; the shell allocates the string.
        let Some(name) = unsafe { item.GetDisplayName(SIGDN_NORMALDISPLAY) }.ok().and_then(take) else { continue };
        // SAFETY: as above.
        let Some(id) = unsafe { item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING) }.ok().and_then(take) else { continue };
        let (target, package) = match item.cast::<IShellItem2>() {
            Ok(item) => (
                string_property(&item, target_key.as_ref()).map(PathBuf::from),
                string_property(&item, package_key.as_ref()).map(PathBuf::from),
            ),
            Err(_) => (None, None),
        };
        apps.push(StartApp { name, id, target, package });
    }
    Ok(apps)
}

/// Opens a Start menu entry by its ID, as clicking it in the Start menu
/// would. The caller has taken `id` from [`start_apps`].
pub fn launch_start_app(id: &str) -> io::Result<()> {
    crate::launch(&format!(r"shell:AppsFolder\{id}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_app(name: &str, id: &str, package: &Path) -> StartApp {
        StartApp { name: name.into(), id: id.into(), target: None, package: Some(package.to_path_buf()) }
    }

    const MANIFEST: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
  <Applications>
    <Application Id="MSTeams.Update" Executable="ms-teamsupdate.exe" EntryPoint="Windows.FullTrustApplication">
      <uap:ApplicationContentUriRules />
    </Application>
    <Application
        uap:Id="wrong" Id = 'MSTeams' Executable="ms-teams.exe" EntryPoint="Windows.FullTrustApplication">
    </Application>
    <Application Id="App" Executable="Notepad\Notepad.exe" EntryPoint="Windows.FullTrustApplication">
  </Applications>
</Package>"#;

    #[test]
    fn manifests_name_each_applications_program() {
        assert_eq!(manifest_executable(MANIFEST, "MSTeams").as_deref(), Some("ms-teams.exe"));
        assert_eq!(manifest_executable(MANIFEST, "msteams.update").as_deref(), Some("ms-teamsupdate.exe"));
        assert_eq!(manifest_executable(MANIFEST, "App").as_deref(), Some(r"Notepad\Notepad.exe"));
        assert_eq!(manifest_executable(MANIFEST, "wrong"), None);
        assert_eq!(manifest_executable(MANIFEST, "Other"), None);
        assert_eq!(manifest_executable("<Applications></Applications>", "App"), None);
    }

    #[test]
    fn an_entrys_program_is_its_target_or_its_manifests() {
        let dir = std::env::temp_dir().join(format!("portos-start-apps-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("AppxManifest.xml"), MANIFEST).unwrap();
        let teams = store_app("Microsoft Teams", "MSTeams_8wekyb3d8bbwe!MSTeams", &dir).exe();
        let notepad = store_app("Notepad", "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App", &dir).exe();
        let unknown = store_app("X", "x_1!Other", &dir).exe();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(teams, Some(dir.join("ms-teams.exe")));
        assert_eq!(notepad, Some(dir.join(r"Notepad\Notepad.exe")));
        assert_eq!(unknown, None);
        let link = |target: &str| StartApp { name: "x".into(), id: "x".into(), target: Some(target.into()), package: None }.exe();
        assert_eq!(
            link(r"C:\Users\u\AppData\Local\Discord\Discord.exe"),
            Some(PathBuf::from(r"C:\Users\u\AppData\Local\Discord\Discord.exe"))
        );
        assert_eq!(link(r"C:\docs\readme.txt"), None);
    }

    /// Against this machine: the list can be read and has entries with
    /// names and IDs. Starts nothing.
    #[test]
    fn reads_this_machines_start_menu() {
        let apps = start_apps().unwrap();
        assert!(apps.iter().all(|a| !a.name.is_empty() && !a.id.is_empty()));
    }
}
