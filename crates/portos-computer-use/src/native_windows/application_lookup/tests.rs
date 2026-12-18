use super::*;
use crate::backend::{BackendErrorKind, ComputerBackend};
use crate::native_windows::WindowsBackend;

const SETTINGS_SHELL_ID: &str = "fixture!Settings";

fn inventory() -> ApplicationInventory {
    let find_program = |exe: &str| match exe {
        "notepad.exe" | "calc.exe" => Some(PathBuf::from(exe)),
        _ => None,
    };
    ApplicationInventory {
        find_program,
        program_name: |path| match path.to_str() {
            Some("msedge.exe") => Some("Microsoft Edge".to_owned()),
            _ => None,
        },
        default_browser: || Some(PathBuf::from("msedge.exe")),
        start_apps: || {
            Ok(vec![
                StartApp::Fixture { name: "Settings", shell_id: "fixture!Link", exe: None },
                StartApp::Fixture { name: "Settings", shell_id: SETTINGS_SHELL_ID, exe: Some("SystemSettings.exe") },
            ])
        },
    }
}

#[tokio::test]
async fn resolves_installed_programs_by_name() {
    let mut backend = WindowsBackend { inventory: inventory(), ..Default::default() };
    for (name, id) in [("Notepad", "notepad.exe"), ("Calculator", "calculatorapp.exe"), ("calculatorapp.exe", "calculatorapp.exe")] {
        backend.inventory.start_apps = || panic!("installed programs take precedence");
        assert_eq!(backend.resolve_application(name).await.unwrap().app_id, id);
    }
    backend.inventory.start_apps = inventory().start_apps;
    assert_eq!(backend.resolve_application("portos-no-such-program").await.unwrap_err().kind, BackendErrorKind::NotFound);

    let browser = backend.default_browser().await.unwrap();
    assert_eq!((browser.app_id.as_str(), browser.name.as_str()), ("msedge.exe", "Microsoft Edge"));
    assert!(launchable(&browser.app_id));
    backend.inventory.default_browser = || None;
    assert_eq!(backend.default_browser().await.unwrap_err().kind, BackendErrorKind::NotFound);
}

#[tokio::test]
async fn resolves_start_menu_apps_by_name() {
    let mut backend = WindowsBackend { inventory: inventory(), ..Default::default() };
    for name in ["Settings", "windows settings", "SystemSettings.exe"] {
        let app = backend.resolve_application(name).await.unwrap();
        assert_eq!((app.app_id.as_str(), app.name.as_str()), ("systemsettings.exe", "Settings"), "{name}");
        let cached = backend.with_state(|s| s.start_menu.get(&app.app_id).cloned());
        assert_eq!(cached.as_deref(), Some(SETTINGS_SHELL_ID));
    }

    // Once the program is on the search path, its previous shell entry must be cleared.
    backend.inventory.find_program = |exe| (exe == "systemsettings.exe").then(|| PathBuf::from(exe));
    let app = backend.resolve_application("SystemSettings.exe").await.unwrap();
    assert_eq!(app.app_id, "systemsettings.exe");
    assert!(!backend.with_state(|s| s.start_menu.contains_key(&app.app_id)));
}

#[test]
fn only_bare_program_names_are_launched() {
    for ok in ["notepad.exe", "mspaint.exe", "my-app_2.0.exe"] {
        assert!(launchable(ok), "{ok}");
    }
    for bad in ["", ".exe", "notepad", "Notepad.exe", r"c:\windows\notepad.exe", "../x.exe", "a b.exe", "cmd.exe /c x", "x.exe.lnk"] {
        assert!(!launchable(bad), "{bad}");
    }
}

#[test]
fn names_people_use_become_program_files() {
    for (name, program) in [
        ("chrome", "chrome.exe"),
        ("Chrome.EXE", "chrome.exe"),
        (" Google Chrome ", "chrome.exe"),
        ("Microsoft Edge", "msedge.exe"),
        ("notepad", "notepad.exe"),
        ("calculator", "calc.exe"),
    ] {
        assert_eq!(program_for(name).as_deref(), Some(program), "{name}");
    }
    // Calculator's windows are calculatorapp.exe's; calc.exe starts it.
    assert_eq!((app_for("calc.exe"), launcher_for("calculatorapp.exe")), ("calculatorapp.exe", "calc.exe"));
    assert_eq!((app_for("notepad.exe"), launcher_for("notepad.exe")), ("notepad.exe", "notepad.exe"));
    for bad in ["", ".exe", "google chrome canary", r"c:\x\chrome", "a&b", "cmd /c x"] {
        assert_eq!(program_for(bad), None, "{bad}");
    }
}

#[test]
fn start_menu_names_match_the_way_people_say_them() {
    assert_eq!(name_rank("Settings", "Settings"), Some(0));
    assert_eq!(name_rank(" clock ", "Clock"), Some(0));
    assert_eq!(name_rank("microsoft  teams", "Microsoft Teams"), Some(0));
    assert_eq!(name_rank("Teams", "Microsoft Teams"), Some(1));
    assert_eq!(name_rank("Windows Settings", "Settings"), Some(1));
    assert_eq!(name_rank("Teams", "Microsoft Teams (personal)"), None);
    assert_eq!(name_rank("Team", "Microsoft Teams"), None);
    assert_eq!(name_rank("", "Microsoft"), None);
    assert_eq!(name_rank("microsoft", "Microsoft Teams"), None);
}

#[test]
fn app_ids_are_lowercase_file_names() {
    assert_eq!(app_id(Path::new(r"C:\Windows\System32\Notepad.EXE")).as_deref(), Some("notepad.exe"));
    assert_eq!(app_name(Path::new(r"C:\Windows\System32\Notepad.EXE")), "Notepad");
}
