//! What the live desktop runs share (Windows): the captured log and the leak scan, deadline waits,
//! the keys down, a window brought to the front and checked to be on the primary display, and the
//! Notepad a run opens, saves to its own file and ends (only that one).

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use portos_skydive::key_state;
use portos_skydive_core::input::views::Phase;
use portos_skydive_session::session::{SessionHandle, SessionReport};
use portos_skydive_transport::{AuthFile, CredentialSource};
use portos_windows_desktop::{ScreenRect, TopWindow, WindowHandle};
use tracing_subscriber::util::SubscriberInitExt;

/// A poll interval inside a deadline loop.
pub const POLL: Duration = Duration::from_millis(5);
/// How far (px) a window's frame may stand past the work area: a maximised frame's border.
const SLACK: i64 = 8;
/// A window's time to show, and a stopped process's to go.
pub const SETUP: Duration = Duration::from_secs(30);
/// Between two keys the test presses into Notepad (the pace the desktop crate's tests use).
const SAVE_PACE: Duration = Duration::from_millis(20);
/// Polls in a row that must read the same saved text before it counts as written.
const SAVE_STABLE: u32 = 20;

#[derive(Clone, Default)]
pub struct Capture(pub Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The process's log, captured for the leak scan (installed once per test binary).
pub fn logs() -> &'static Capture {
    static LOGS: OnceLock<Capture> = OnceLock::new();
    LOGS.get_or_init(|| {
        let logs = Capture::default();
        let writer = logs.clone();
        let spec = portos_skydive_transport::log::spec_from(None, Some("info".into()));
        let _ = portos_skydive_transport::log::subscriber(&spec, move || writer.clone()).try_init();
        logs
    })
}

pub fn wait_until(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(POLL);
    }
}

/// The virtual keys down now.
pub fn keys_down() -> BTreeSet<u8> {
    (1..=0xFE_u8).filter(|vk| key_state::down(*vk)).collect()
}

/// Whether the session is open; fails if it ended first.
pub fn session_open(session: &SessionHandle) -> bool {
    let s = session.status();
    assert!(!s.ended, "the session ended before it opened ({})", super::calibration_output::close_label(s.reason));
    s.phase == Phase::Open
}

/// Fails if a secret is in `text` or the captured log (I13): the token, the account id, the
/// session id the server gave (which must be known, so the scan looked for it), any `rtc_` value
/// and `Bearer`. Prints nothing of what it looks for.
pub fn scan(report: &SessionReport, text: &str) {
    let everything = format!("{text}\n{}", String::from_utf8_lossy(&logs().0.lock().unwrap_or_else(PoisonError::into_inner)));
    let creds = AuthFile::discover().unwrap().current().unwrap();
    for (name, secret) in [("token", creds.access_token.expose()), ("account id", creds.account_id.expose())] {
        assert!(!everything.contains(secret), "the {name} leaked");
    }
    let id = report.session_id.as_ref().map(|s| s.expose().to_owned());
    assert!(id.is_some(), "the server gave a session id, so the scan looked for it");
    assert!(!id.is_some_and(|id| everything.contains(&id)), "the session id leaked");
    assert!(!everything.contains("rtc_"), "a session id leaked");
    assert!(!everything.contains("Bearer"), "a header leaked");
}

/// Brings `window` to the front; if Windows refuses, asks the tester to click it.
pub fn focus(window: WindowHandle, what: &str) {
    let _ = portos_windows_desktop::focus(window);
    if portos_windows_desktop::foreground() != Some(window) {
        println!("[desk] click the {what} window to bring it to the front");
    }
    wait_until(&format!("the {what} window in front"), SETUP, || portos_windows_desktop::foreground() == Some(window));
}

/// Fails unless `window` lies within the primary display (its work area, so a maximised window
/// fits), the only display the call's grant lets the model see and use.
pub fn assert_on_primary(window: WindowHandle, what: &str) {
    let found = portos_windows_desktop::top_level_windows().unwrap_or_default().into_iter().find(|w| w.handle == window);
    let w = found.unwrap_or_else(|| panic!("the {what} window is still open"));
    // The primary display is the one at the virtual desktop's origin.
    let p = portos_windows_desktop::work_area_at(0, 0).expect("a primary display");
    let right = |r: ScreenRect| i64::from(r.left) + i64::from(r.width);
    let bottom = |r: ScreenRect| i64::from(r.top) + i64::from(r.height);
    let inside = !w.minimized
        && i64::from(w.rect.left) >= i64::from(p.left) - SLACK
        && i64::from(w.rect.top) >= i64::from(p.top) - SLACK
        && right(w.rect) <= right(p) + SLACK
        && bottom(w.rect) <= bottom(p) + SLACK;
    assert!(inside, "move the {what} window to the primary display");
}

fn exe_is(w: &TopWindow, name: &str) -> bool {
    w.exe.as_deref().and_then(Path::file_name).is_some_and(|f| f.to_string_lossy().eq_ignore_ascii_case(name))
}

/// The Notepad windows open now.
pub fn notepad_windows() -> Vec<TopWindow> {
    portos_windows_desktop::top_level_windows().unwrap_or_default().into_iter().filter(|w| exe_is(w, "notepad.exe")).collect()
}

/// Whether `w` is a Calculator window: its app's executable, or the Store app's frame titled
/// Calculator (an English desktop).
pub fn is_calculator(w: &TopWindow) -> bool {
    let exe = w.exe.as_deref().and_then(Path::file_name).map_or_else(String::new, |f| f.to_string_lossy().to_ascii_lowercase());
    // The Store Calculator's top-level window is a frame of `ApplicationFrameHost.exe`.
    exe.contains("calculator") || (exe == "applicationframehost.exe" && w.title == "Calculator")
}

/// Whether a Calculator window is open.
pub fn calculator_open() -> bool {
    portos_windows_desktop::top_level_windows().unwrap_or_default().iter().any(is_calculator)
}

/// The ids of every running `notepad.exe`, from `tasklist` (windowless ones included).
fn notepad_pids() -> BTreeSet<u32> {
    let out = Command::new("tasklist").args(["/FI", "IMAGENAME eq notepad.exe", "/FO", "CSV", "/NH"]).stderr(Stdio::null()).output();
    let text = out.map_or_else(|_| String::new(), |o| String::from_utf8_lossy(&o.stdout).into_owned());
    // `"Notepad.exe","1234",...`: the second field.
    text.lines().filter_map(|l| l.split(',').nth(1)).filter_map(|f| f.trim_matches('"').parse().ok()).collect()
}

/// The Notepad a run opens, on an empty file of its own; ended when dropped (a panic included)
/// if its process is one this run started, else left open with a reminder.
pub struct Notepad {
    pub window: WindowHandle,
    pub pid: u32,
    /// The file it has open, in the run's temporary directory.
    pub file: PathBuf,
    owned: bool,
    child: Child,
}

impl Notepad {
    /// Opens `dir`/`barge-in.txt` (made empty) in Notepad, in front, on the primary display. No
    /// Notepad window may be open before (a new one could open as a tab of it).
    pub fn open(dir: &Path) -> Self {
        Self::open_file(dir, "barge-in.txt")
    }

    /// Opens `dir`/`name` (made empty) in Notepad, as [`Notepad::open`] does.
    pub fn open_file(dir: &Path, name: &str) -> Self {
        assert!(notepad_windows().is_empty(), "close every Notepad window first: the test opens its own and ends only that one");
        let before = notepad_pids();
        let file = dir.join(name);
        std::fs::write(&file, "").unwrap();
        let child = Command::new("notepad.exe").arg(&file).stdin(Stdio::null()).spawn().unwrap();
        let mut found = None;
        wait_until("a Notepad window", SETUP, || {
            found = notepad_windows().into_iter().next();
            found.is_some()
        });
        let w = found.unwrap();
        // The window's process is new (Windows 11 starts the packaged Notepad from the stub this
        // test ran): this run started it, so it may end it.
        let notepad = Self { window: w.handle, pid: w.pid, file, owned: !before.contains(&w.pid), child };
        focus(notepad.window, "Notepad");
        assert_on_primary(notepad.window, "Notepad");
        notepad
    }

    /// Saves Notepad's text to its own file (Ctrl+S into its window, nowhere else) and reads it
    /// back: `None` when the save did not go in or the file stayed empty. `expect`: something was
    /// typed, so the file must fill; otherwise it is read once, without waiting.
    pub fn save(&self, expect: bool) -> Option<String> {
        focus(self.window, "Notepad");
        let keys = portos_desktop_contract::keys::chord("ctrl+s").ok()?;
        portos_windows_desktop::chords(&[keys], self.window, SAVE_PACE, Instant::now() + SETUP).ok()?;
        let read = || std::fs::read_to_string(&self.file).ok().filter(|t| !t.is_empty());
        if !expect {
            return read();
        }
        // Done once the file has held the same non-empty text for a while (Notepad may write it
        // in parts).
        let (deadline, mut last, mut same) = (Instant::now() + SETUP, None::<String>, 0);
        while Instant::now() < deadline {
            let now = read();
            same = if now.is_some() && now == last { same + 1 } else { 0 };
            if same >= SAVE_STABLE {
                return now;
            }
            last = now;
            std::thread::sleep(POLL);
        }
        None
    }
}

impl Drop for Notepad {
    fn drop(&mut self) {
        if self.owned {
            let ended =
                Command::new("taskkill").args(["/PID", &self.pid.to_string(), "/F"]).stdout(Stdio::null()).stderr(Stdio::null()).status();
            let deadline = Instant::now() + SETUP;
            while ended.is_ok() && notepad_windows().iter().any(|w| w.pid == self.pid) && Instant::now() < deadline {
                std::thread::sleep(POLL);
            }
            println!("[desk] ended the run's Notepad; if Notepad later reopens its tab, close it without saving");
        } else {
            println!("[desk] the run's Notepad opened in a process the test did not start: close it by hand");
        }
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

/// A browser window titled with `title`, opening `url` in the default browser if none is: the
/// frontmost such window, in front, on the primary display.
pub fn browser_window(url: &str, title: &str) -> WindowHandle {
    let find = || portos_windows_desktop::top_level_windows().unwrap_or_default().into_iter().find(|w| w.title.contains(title));
    if find().is_none() {
        println!("[desk] opening {url} in the default browser");
        portos_windows_desktop::open_url(None, url).unwrap();
    }
    let mut found = None;
    wait_until(&format!("a window titled {title}"), SETUP, || {
        found = find().map(|w| w.handle);
        found.is_some()
    });
    let window = found.unwrap();
    focus(window, title);
    assert_on_primary(window, title);
    window
}
