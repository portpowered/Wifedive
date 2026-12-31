//! Live on the desktop: the droid's window with `--wifedive` (`voice =
//! "wifedive"`) is in screen capture like any window (so screen recorders
//! show it), it does not take the keyboard as
//! it opens, and once activated it gives the keyboard back by itself.
//!
//! The window shows a loopback page painted solid magenta. First without
//! `--wifedive`, as a control: the screen capture shows magenta where the
//! window is (so the check below can see the window at all). Then with it:
//! once the page has painted ten frames, the capture still shows it, and
//! the window is not the foreground window; activated, it hands the
//! foreground back to the window that had it, and a real click on it while
//! another window has the keyboard leaves the keyboard there. This reads
//! the screen through GDI (`capture_screen`), which
//! needs no GPU readback.
//!
//! `#[ignore]`, and it returns at once unless `PORTOS_SKYDIVE_DESKTOP=1`: it
//! opens windows on the real desktop. Run it with
//! `PORTOS_SKYDIVE_DESKTOP=1 cargo test -p portos-agent --test avatar_capture -- --ignored`.

#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use portos_testkit::TestHome;
use portos_windows_desktop::{ScreenRect, WindowHandle};

/// Paints the page magenta and reports each of its first ten frames.
const PAGE: &str = "<!doctype html><html><body style=\"margin:0;background:#ff00ff;height:100vh\"><script>\
let n=0;const f=()=>{n+=1;fetch('/painted').finally(()=>{if(n<10)requestAnimationFrame(f);});};\
requestAnimationFrame(f);</script></body></html>";

/// How long the window may take to open and paint.
const OPEN: Duration = Duration::from_secs(30);
/// How long a click that activates nothing is watched.
const OBSERVE: Duration = Duration::from_secs(1);

/// The loopback server the window loads the page from.
struct Page {
    addr: SocketAddr,
    painted: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Page {
    fn serve() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (painted, stop) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        let (p, s) = (Arc::clone(&painted), Arc::clone(&stop));
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if s.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(stream) = stream {
                    answer(stream, &p);
                }
            }
        });
        Self { addr, painted, stop, thread: Some(thread) }
    }

    fn url(&self) -> String {
        format!("http://{}/", self.addr)
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn answer(stream: TcpStream, painted: &AtomicU64) {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    let _ = reader.read_line(&mut first);
    let mut line = String::new();
    while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
        line.clear();
    }
    let mut stream = reader.into_inner();
    let reply = if first.contains(" /painted") {
        painted.fetch_add(1, Ordering::SeqCst);
        "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n".to_owned()
    } else {
        format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}", PAGE.len())
    };
    let _ = stream.write_all(reply.as_bytes());
}

/// The window process; killed and reaped when dropped.
struct Avatar(Child);

impl Avatar {
    fn open(page: &Page, data: &std::path::Path, wifedive: bool) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_portos-avatar"));
        command.arg(page.url()).arg("--data").arg(data).arg("--exit-with-stdin").stdin(Stdio::piped());
        if wifedive {
            command.arg("--wifedive");
        }
        Self(command.spawn().unwrap())
    }

    /// The window's handle and frame, once it is shown.
    fn window(&self) -> Option<(WindowHandle, ScreenRect)> {
        let handle = *portos_agent::wifedive::windows_of(self.0.id()).first()?;
        let info = portos_windows_desktop::window_info(WindowHandle(handle))?;
        (!info.minimized).then_some((info.handle, info.rect))
    }
}

impl Drop for Avatar {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The share of `rect` that the screen shows magenta now.
fn magenta(rect: ScreenRect) -> f64 {
    let (area, pixels) = portos_windows_desktop::capture_screen().unwrap();
    let (mut hits, mut seen) = (0u64, 0u64);
    for y in rect.top..rect.top + i32::try_from(rect.height).unwrap() {
        for x in rect.left..rect.left + i32::try_from(rect.width).unwrap() {
            let (Ok(px), Ok(py)) = (usize::try_from(x - area.left), usize::try_from(y - area.top)) else { continue };
            if px >= pixels.width as usize || py >= pixels.height as usize {
                continue;
            }
            let i = (py * pixels.width as usize + px) * 3;
            let (r, g, b) = (pixels.rgb[i], pixels.rgb[i + 1], pixels.rgb[i + 2]);
            seen += 1;
            if r >= 200 && g <= 60 && b >= 200 {
                hits += 1;
            }
        }
    }
    #[allow(clippy::cast_precision_loss)]
    let share = if seen == 0 { 0.0 } else { hits as f64 / seen as f64 };
    share
}

/// Waits until `f` gives a value, or fails naming `what`.
fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + OPEN;
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::yield_now();
    }
}

#[test]
#[ignore = "opens windows on the desktop: PORTOS_SKYDIVE_DESKTOP=1"]
fn the_wifedive_window_is_in_the_capture_and_never_takes_the_keyboard() {
    if std::env::var("PORTOS_SKYDIVE_DESKTOP").as_deref() != Ok("1") {
        eprintln!("skipped: set PORTOS_SKYDIVE_DESKTOP=1");
        return;
    }
    portos_windows_desktop::make_dpi_aware();
    let home = TestHome::new();
    let page = Page::serve();

    // The control: an ordinary droid window is in the capture.
    let started = Instant::now();
    let control = Avatar::open(&page, &home.path().join("control"), false);
    let (_, rect) = until("the control window", || control.window());
    let share = until("the control window's magenta in the capture", || Some(magenta(rect)).filter(|s| *s >= 0.5));
    eprintln!("control: {:.0}% magenta after {} ms", share * 100.0, started.elapsed().as_millis());
    drop(control);

    // wifedive: painted, shown, and in the capture; not in front.
    let started = Instant::now();
    let before = page.painted.load(Ordering::SeqCst);
    let front = portos_windows_desktop::foreground();
    let wifedive = Avatar::open(&page, &home.path().join("wifedive"), true);
    let (handle, rect) = until("the wifedive window", || wifedive.window());
    until("ten painted frames", || (page.painted.load(Ordering::SeqCst) >= before + 10).then_some(()));
    let share = magenta(rect);
    eprintln!("wifedive: {:.2}% magenta after {} ms", share * 100.0, started.elapsed().as_millis());
    assert!(share >= 0.5, "the droid's window is missing from the capture ({:.0}% of it shows)", share * 100.0);
    let now = portos_windows_desktop::foreground();
    assert_ne!(now, Some(handle), "the window took the keyboard as it opened (before: {front:?})");

    // Activated anyway (as a click on it would): the keyboard goes back to
    // the window that was in front, without the page asking.
    let Some(front) = front.filter(|f| *f != handle) else {
        eprintln!("no other window was in front: the keyboard's way back is not checked");
        return;
    };
    let started = Instant::now();
    let took = portos_windows_desktop::focus(handle).unwrap();
    until("the keyboard back in the window that had it", || (portos_windows_desktop::foreground() == Some(front)).then_some(()));
    eprintln!("keyboard: activated ({took}), back after {} ms", started.elapsed().as_millis());

    clicked_while_another_window_has_the_keyboard(&page, &home, handle, rect);
}

/// A real click (`SendInput`) at the middle of the droid's window while an
/// ordinary droid window, away in the corner, has the keyboard: afterwards
/// that one has it again. Whether the click activated the droid's window
/// at all (the foreground hook saw it) is reported, not required: a click
/// that does not activate it takes nothing.
fn clicked_while_another_window_has_the_keyboard(page: &Page, home: &TestHome, droid: WindowHandle, rect: ScreenRect) {
    let corner = home.path().join("holder");
    std::fs::create_dir_all(&corner).unwrap();
    let screen = portos_windows_desktop::virtual_screen();
    portos_agent::window_size::save_position(&corner, (screen.left, screen.top)).unwrap();
    let holder_process = Avatar::open(page, &corner, false);
    let (holder, _) = until("the window that holds the keyboard", || holder_process.window());
    let (x, y) = (rect.left + i32::try_from(rect.width / 2).unwrap(), rect.top + i32::try_from(rect.height / 2).unwrap());
    if portos_windows_desktop::root_at(x, y) != Some(droid) {
        eprintln!("click: the droid's window is covered at its middle; not checked");
        return;
    }
    assert!(portos_windows_desktop::focus(holder).unwrap(), "Windows did not let the holder have the keyboard");

    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let watch = portos_windows_desktop::watch_foreground(move |w| log.lock().unwrap().push(w)).unwrap();
    let started = Instant::now();
    portos_windows_desktop::click(Some((x, y)), portos_windows_desktop::Button::Left, 1).unwrap();
    // Settled: the holder has the keyboard again after an activation, or
    // has had it for OBSERVE without one.
    let activated = until("the keyboard back in the holder", || {
        let activated = seen.lock().unwrap().contains(&droid);
        let back = portos_windows_desktop::foreground() == Some(holder);
        (back && (activated || started.elapsed() >= OBSERVE)).then_some(activated)
    });
    drop(watch);
    eprintln!(
        "click: {} the droid's window; the holder has the keyboard {} ms after the click",
        if activated { "activated" } else { "did not activate" },
        started.elapsed().as_millis()
    );
}
