use std::io;
use std::path::{Path, PathBuf};

use super::{AppRef, win};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
pub(super) struct ApplicationInventory {
    pub(super) find_program: fn(&str) -> Option<PathBuf>,
    pub(super) program_name: fn(&Path) -> Option<String>,
    pub(super) default_browser: fn() -> Option<PathBuf>,
    start_apps: fn() -> io::Result<Vec<StartApp>>,
}

enum StartApp {
    Native(win::StartApp),
    #[cfg(test)]
    Fixture {
        name: &'static str,
        shell_id: &'static str,
        exe: Option<&'static str>,
    },
}

impl StartApp {
    fn name(&self) -> &str {
        match self {
            Self::Native(app) => &app.name,
            #[cfg(test)]
            Self::Fixture { name, .. } => name,
        }
    }

    fn program(&self) -> Option<StartEntry> {
        let (exe, shell_id) = match self {
            Self::Native(app) => (app.exe()?, app.id.as_str()),
            #[cfg(test)]
            Self::Fixture { shell_id, exe, .. } => (PathBuf::from(exe.as_ref()?), *shell_id),
        };
        let app_id = app_id(&exe).filter(|id| launchable(id))?;
        Some(StartEntry { app_id, name: self.name().to_owned(), shell_id: shell_id.to_owned() })
    }
}

impl Default for ApplicationInventory {
    fn default() -> Self {
        Self {
            find_program: win::find_program,
            program_name: win::program_name,
            default_browser: win::default_browser,
            start_apps: || Ok(win::start_apps()?.into_iter().map(StartApp::Native).collect()),
        }
    }
}

impl ApplicationInventory {
    /// Chooses the best Start menu name, or searches by executable.
    pub(super) fn find_start_app(self, name: &str) -> io::Result<Option<StartEntry>> {
        let apps = (self.start_apps)()?;
        let mut named: Vec<_> = apps.iter().filter_map(|app| name_rank(name, app.name()).map(|rank| (rank, app))).collect();
        named.sort_by_key(|(rank, _)| *rank);
        if let Some(found) = named.into_iter().find_map(|(_, app)| app.program()) {
            return Ok(Some(found));
        }
        let Some(program) = program_for(name) else { return Ok(None) };
        Ok(apps.iter().filter_map(StartApp::program).find(|entry| entry.app_id == program))
    }

    pub(super) fn installed_app(self, name: &str) -> io::Result<Option<(AppRef, Option<String>)>> {
        if let Some(program) = program_for(name)
            && let Some(path) = (self.find_program)(launcher_for(app_for(&program)))
        {
            let name = (self.program_name)(&path).unwrap_or_else(|| app_name(&path));
            return Ok(Some((AppRef { app_id: app_for(&program).to_owned(), name }, None)));
        }
        Ok(self.find_start_app(name)?.map(|entry| (AppRef { app_id: entry.app_id, name: entry.name }, Some(entry.shell_id))))
    }
}

/// The stable application ID for an executable: its file name, lowercase.
pub(super) fn app_id(exe: &Path) -> Option<String> {
    Some(exe.file_name()?.to_string_lossy().to_lowercase())
}

pub(super) fn app_name(exe: &Path) -> String {
    exe.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned())
}

/// Only bare executable names are launched: no paths, no arguments.
pub(super) fn launchable(app_id: &str) -> bool {
    app_id.len() <= 64
        && app_id.strip_suffix(".exe").is_some_and(|stem| {
            !stem.is_empty() && stem.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        })
}

/// Names people use for programs whose file name differs.
const ALIASES: [(&str, &str); 14] = [
    ("google chrome", "chrome"),
    ("microsoft edge", "msedge"),
    ("edge", "msedge"),
    ("mozilla firefox", "firefox"),
    ("file explorer", "explorer"),
    ("windows explorer", "explorer"),
    ("calculator", "calc"),
    ("paint", "mspaint"),
    ("microsoft word", "winword"),
    ("word", "winword"),
    ("microsoft excel", "excel"),
    ("microsoft powerpoint", "powerpnt"),
    ("powerpoint", "powerpnt"),
    ("visual studio code", "code"),
];

/// Programs that only start another: Windows 11's `calc.exe` starts the
/// Calculator app, whose windows belong to `calculatorapp.exe`. The app is
/// known (and allowed) by the program its windows report, and started
/// through the launcher, which is the one on the PATH.
const LAUNCHERS: [(&str, &str); 1] = [("calculatorapp.exe", "calc.exe")];

/// The program that starts `app_id`: its launcher, or itself.
pub(super) fn launcher_for(app_id: &str) -> &str {
    LAUNCHERS.iter().find(|(app, _)| *app == app_id).map_or(app_id, |(_, launcher)| launcher)
}

/// The program whose windows `program` opens: the app a launcher starts,
/// or itself.
fn app_for(program: &str) -> &str {
    LAUNCHERS.iter().find(|(_, launcher)| *launcher == program).map_or(program, |(app, _)| app)
}

/// The program file a person means by `name`: `chrome`, `Chrome.exe` and
/// `Google Chrome` all mean `chrome.exe`. `None` when it cannot be a bare
/// program name.
fn program_for(name: &str) -> Option<String> {
    let lower = name.trim().to_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower).trim();
    let stem = ALIASES.iter().find(|(alias, _)| *alias == stem).map_or(stem, |(_, program)| program);
    let program = format!("{stem}.exe");
    launchable(&program).then_some(program)
}

/// How closely a name the Start menu shows matches the name a person
/// said: 0 the same, 1 the same once a leading `Microsoft ` or `Windows `
/// is left off either (`Teams` for `Microsoft Teams`). Case and spacing do
/// not count.
fn name_rank(said: &str, shown: &str) -> Option<u8> {
    let plain = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let short = |s: &str| {
        let s = s.strip_prefix("microsoft ").or_else(|| s.strip_prefix("windows ")).unwrap_or(s);
        s.to_owned()
    };
    let (said, shown) = (plain(said), plain(shown));
    if said.is_empty() {
        None
    } else if said == shown {
        Some(0)
    } else if short(&said) == short(&shown) {
        Some(1)
    } else {
        None
    }
}

/// A Start menu entry that is a program: its application ID (the program
/// file its windows have, such as `systemsettings.exe`), the name the
/// Start menu shows, and the ID the shell opens it by.
pub(super) struct StartEntry {
    app_id: String,
    name: String,
    pub(super) shell_id: String,
}
