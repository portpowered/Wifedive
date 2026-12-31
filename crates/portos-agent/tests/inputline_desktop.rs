//! The input line on the real desktop (`--wifedive`), with real input
//! (`SendInput`): the droid's window takes the keyboard only while the user
//! types in the line, and gives it back to the app they were in.
//!
//! Notepad stands for that app. The window loads the real page from the real
//! page server with a wifedive frame. Then:
//!
//! 1. a click in the field and typing: the droid's window has the keyboard;
//! 2. Enter: the text reaches the worker, and Notepad has the keyboard again;
//! 3. Alt+Tab away while typing, then a click on the droid: the keyboard
//!    does not stay on the droid;
//! 4. Escape while typing: Notepad has the keyboard again, nothing sent.
//!
//! Each step prints the foreground window's title and the window with the
//! keyboard focus in it (`GetGUIThreadInfo`, through PowerShell: the window
//! is in no screen capture). Typing stops at once should the droid's window
//! stop being in front, so no key reaches Notepad.
//!
//! `#[ignore]`, and it returns at once unless `PORTOS_SKYDIVE_DESKTOP=1`: it
//! opens windows on the real desktop and moves the mouse. Run it with
//! `PORTOS_SKYDIVE_DESKTOP=1 cargo test -p portos-agent --test inputline_desktop -- --ignored --nocapture`.

#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashSet;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use portos_agent::avatar::{AvatarRequest, AvatarServer, Frame, Line};
use portos_testkit::TestHome;
use portos_windows_desktop::{self as desktop, Button, ScreenRect, WindowHandle};
use tokio::sync::mpsc;

/// How long a window may take to open, or the keyboard to move.
const WAIT: Duration = Duration::from_secs(20);
/// How long the keyboard is watched after a click that must not keep it.
const OBSERVE: Duration = Duration::from_millis(1500);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const VK_ALT: u16 = 0x12;
const VK_TAB: u16 = 0x09;

/// A child process, killed and reaped when dropped.
struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Waits until `f` gives a value, or fails naming `what`.
fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The foreground window's title, and the class and title of the window
/// with the keyboard focus in its thread (`GetGUIThreadInfo`).
fn focus_report() -> String {
    const SCRIPT: &str = r#"
Add-Type @'
using System; using System.Runtime.InteropServices; using System.Text;
public static class F {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int l, t, r, b; }
  [StructLayout(LayoutKind.Sequential)] public struct GUI { public int cb, flags; public IntPtr active, focus, capture, menu, move, caret; public RECT rc; }
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool GetGUIThreadInfo(uint t, ref GUI g);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, IntPtr p);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  static string Text(IntPtr h) { var s = new StringBuilder(256); GetWindowText(h, s, 256); return s.ToString(); }
  static string Class(IntPtr h) { var s = new StringBuilder(256); GetClassName(h, s, 256); return s.ToString(); }
  public static string Report() {
    var fg = GetForegroundWindow();
    var g = new GUI(); g.cb = Marshal.SizeOf(g);
    GetGUIThreadInfo(GetWindowThreadProcessId(fg, IntPtr.Zero), ref g);
    return "foreground 0x" + fg.ToString("x") + " '" + Text(fg) + "', focus 0x" + g.focus.ToString("x") + " " + Class(g.focus);
  }
}
'@
[F]::Report()
"#;
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// The droid's window, its frame, and the window's scale (its default
/// size is 360 by 480 logical pixels).
struct Droid {
    handle: WindowHandle,
    rect: ScreenRect,
    scale: f64,
}

impl Droid {
    /// A point at logical (`x`, `y`) from the window's top left; negative
    /// values count from the right or bottom edge.
    fn at(&self, x: f64, y: f64) -> (i32, i32) {
        let w = f64::from(self.rect.width) / self.scale;
        let h = f64::from(self.rect.height) / self.scale;
        let (x, y) = (if x < 0.0 { w + x } else { x }, if y < 0.0 { h + y } else { y });
        #[allow(clippy::cast_possible_truncation)]
        let p = (self.rect.left + (x * self.scale).round() as i32, self.rect.top + (y * self.scale).round() as i32);
        p
    }

    fn click(&self, x: f64, y: f64) {
        let (x, y) = self.at(x, y);
        desktop::click(Some((x, y)), Button::Left, 1).unwrap();
    }

    /// A click in the input line's field, then the keyboard on the droid.
    fn click_field(&self) {
        self.click(76.0, -40.0);
        until("the keyboard on the droid after a click in the field", || (desktop::foreground() == Some(self.handle)).then_some(()));
    }

    fn type_text(&self, text: &str) {
        desktop::type_text(text, self.handle, Duration::from_millis(20), Instant::now() + WAIT).unwrap();
    }

    fn key(&self, name: &str) {
        let key = desktop::keys::virtual_key(name).unwrap();
        desktop::chords(&[vec![key]], self.handle, Duration::from_millis(20), Instant::now() + WAIT).unwrap();
    }
}

/// What the page sent the worker: say texts and microphone clicks. Says
/// are answered sent; a click on the character (a wake) is refused.
fn worker(runtime: &tokio::runtime::Runtime, mut rx: mpsc::Receiver<AvatarRequest>) -> std_mpsc::Receiver<String> {
    let (tx, seen) = std_mpsc::channel();
    runtime.spawn(async move {
        while let Some(request) = rx.recv().await {
            match request {
                AvatarRequest::Say { text, reply } => {
                    let _ = reply.send(true);
                    let _ = tx.send(format!("say {text}"));
                }
                AvatarRequest::Mic { on } => drop(tx.send(format!("mic {on}"))),
                AvatarRequest::Wake { reply, .. } => drop(reply.send(Err("not in this check".into()))),
                _ => {}
            }
        }
    });
    seen
}

/// Notepad's process (the packaged one `notepad.exe` hands over to),
/// ended when dropped.
struct Notepad(u32);

impl Drop for Notepad {
    fn drop(&mut self) {
        let _ = Command::new("taskkill").args(["/F", "/PID", &self.0.to_string()]).creation_flags(CREATE_NO_WINDOW).output();
    }
}

fn open_notepad() -> (Process, Notepad, WindowHandle) {
    let before: HashSet<isize> = desktop::top_level_windows().unwrap().iter().map(|w| w.handle.0).collect();
    let process = Process(Command::new("notepad.exe").spawn().unwrap());
    let window = until("Notepad's window", || {
        desktop::top_level_windows().ok()?.into_iter().find(|w| {
            !before.contains(&w.handle.0)
                && !w.minimized
                && w.exe.as_ref().and_then(|e| e.file_name()).is_some_and(|n| n.eq_ignore_ascii_case("notepad.exe"))
        })
    });
    (process, Notepad(window.pid), window.handle)
}

fn open_droid(server: &AvatarServer, home: &TestHome) -> (Process, Droid) {
    let process = Process(
        Command::new(env!("CARGO_BIN_EXE_portos-avatar"))
            .arg(server.url())
            .args(["--data".as_ref(), home.path().as_os_str(), "--exit-with-stdin".as_ref(), "--wifedive".as_ref()])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let id = process.0.id();
    let (handle, rect) = until("the droid's window", || {
        let handle = *portos_agent::wifedive::windows_of(id).first()?;
        let info = desktop::window_info(WindowHandle(handle))?;
        (!info.minimized).then_some((info.handle, info.rect))
    });
    let scale = f64::from(rect.width) / 360.0;
    let ratio = f64::from(rect.height) / f64::from(rect.width);
    assert!((ratio - 480.0 / 360.0).abs() < 0.02, "the window is not at its default size: {rect:?}");
    (process, Droid { handle, rect, scale })
}

fn step(name: &str, before: &str) {
    eprintln!("{name}\n  before: {before}\n  after:  {}", focus_report());
}

/// Step 3: Alt+Tab away while typing, then a click on the droid. The
/// keyboard does not stay on the droid (it may be activated by the click,
/// and gives the keyboard back; the field does not take it again).
fn alt_tab_then_click(droid: &Droid, notepad: WindowHandle) {
    let notepad_in_front = || (desktop::foreground() == Some(notepad)).then_some(());
    droid.click_field();
    droid.type_text("draft");
    let before = focus_report();
    desktop::send(&[
        desktop::key_down(VK_ALT, false),
        desktop::key_down(VK_TAB, false),
        desktop::key_up(VK_TAB, false),
        desktop::key_up(VK_ALT, false),
    ])
    .unwrap();
    until("Notepad in front after Alt+Tab", notepad_in_front);
    step("3a. Alt+Tab away while typing", &before);
    let before = focus_report();
    let fronts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = std::sync::Arc::clone(&fronts);
    let watch = desktop::watch_foreground(move |w| log.lock().unwrap().push(w)).unwrap();
    droid.click(180.0, 200.0);
    let clicked = Instant::now();
    while clicked.elapsed() < OBSERVE {
        std::thread::sleep(Duration::from_millis(50));
    }
    until("the keyboard back in Notepad after the click", notepad_in_front);
    drop(watch);
    let activated = fronts.lock().unwrap().contains(&droid.handle);
    step(
        &format!("3b. click the droid ({})", if activated { "it was activated, and gave the keyboard back" } else { "not activated" }),
        &before,
    );
    assert_eq!(desktop::foreground(), Some(notepad), "the keyboard stayed on the droid");
}

#[test]
#[ignore = "opens windows on the desktop and moves the mouse: PORTOS_SKYDIVE_DESKTOP=1"]
fn the_input_line_takes_the_keyboard_only_while_typing() {
    if std::env::var("PORTOS_SKYDIVE_DESKTOP").as_deref() != Ok("1") {
        eprintln!("skipped: set PORTOS_SKYDIVE_DESKTOP=1");
        return;
    }
    desktop::make_dpi_aware();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (tx, rx) = mpsc::channel(16);
    let server = runtime.block_on(AvatarServer::start(0, None, None, None, tx)).unwrap();
    server.publish(Frame { state: "idle".into(), sounds: true, line: Some(Line::default()), ..Frame::default() });
    let seen = worker(&runtime, rx);
    let home = TestHome::new();

    // Notepad is the app the user is in as the droid opens (the droid's
    // window notes the window in front then, and each real activation
    // after; not one another process forces with `AttachThreadInput`).
    let (_notepad_process, _notepad, notepad) = open_notepad();
    let notepad_in_front = || (desktop::foreground() == Some(notepad)).then_some(());
    assert!(desktop::focus(notepad).unwrap(), "Windows did not give Notepad the keyboard");
    let (_droid_process, droid) = open_droid(&server, &home);
    // The page is up once its microphone answers a click.
    until("the page's input line", || {
        droid.click(-96.0, -40.0);
        seen.recv_timeout(Duration::from_millis(500)).ok().filter(|s| s == "mic true")
    });
    until("Notepad in front after the microphone's click", notepad_in_front);

    // 1. A click in the field, and typing.
    let before = focus_report();
    droid.click_field();
    droid.type_text("hello droid");
    step("1. click the field and type", &before);

    // 2. Enter: sent, and the keyboard back in Notepad.
    let before = focus_report();
    droid.key("Enter");
    assert_eq!(seen.recv_timeout(WAIT).unwrap(), "say hello droid");
    until("the keyboard back in Notepad after Enter", notepad_in_front);
    step("2. Enter", &before);

    alt_tab_then_click(&droid, notepad);

    // 4. Escape while typing: back to Notepad, nothing sent.
    droid.click_field();
    droid.type_text("never sent");
    let before = focus_report();
    droid.key("Escape");
    until("the keyboard back in Notepad after Escape", notepad_in_front);
    step("4. Escape", &before);
    assert!(seen.try_recv().is_err(), "Escape sent nothing");
    drop(server);
    runtime.shutdown_timeout(Duration::from_secs(5));
}
