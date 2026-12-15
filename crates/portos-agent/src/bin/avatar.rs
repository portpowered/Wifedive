//! `portos-avatar <url> [--data <dir>] [--camera] [--exit-with-stdin]`: the
//! droid's window. A small, frameless, transparent, always-on-top native
//! webview (`WebView2` on Windows, `WKWebView` on macOS) that shows the
//! avatar page the agent worker serves on loopback. The page holds the voice
//! call, so the webview grants the microphone and autoplay without asking:
//! it only ever loads that page. It grants the camera too, but only with
//! `--camera` (the agent's `camera` setting); without it the camera is
//! denied.
//! The window has no title bar: a strip along its top (`assets/window.js`)
//! moves it, and its buttons minimize and close it. Closing it (or the
//! worker going away) ends this process; the droid keeps running. With
//! `--exit-with-stdin` (the worker always passes it) the window also ends
//! when its stdin closes: the worker holds the other end of that pipe, and
//! the system closes it however the worker ends, killed outright included,
//! so the window and its webview never outlive the droid.
//! Grips in its bottom corners scale it and one on its bottom edge frames
//! the character (`assets/resize.js`, sizes in `portos_agent::window_size`);
//! the size is kept in `window.json` in the data folder.
//! It opens in the middle of the screen the first time ever, in the
//! bottom-right corner after that, and where you left it once you have
//! moved it (`portos_agent::window_place`; the spot is kept beside the size).
//! The page reports its memory every 30 seconds; the window logs it, trims
//! or reloads the page when it grows too large, and reloads it when the
//! reports stop (its renderer crashed). See `portos_agent::memory`.

use std::process::ExitCode;

#[cfg(any(windows, target_os = "macos"))]
fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(url) = args.next() else {
        eprintln!("usage: portos-avatar <url> [--data <dir>] [--camera] [--call-wav <file>] [--exit-with-stdin]");
        return ExitCode::from(2);
    };
    let mut data = None;
    let mut camera = false;
    let mut call_wav = None;
    let mut exit_with_stdin = false;
    while let Some(a) = args.next() {
        if a == "--data" {
            data = args.next().map(std::path::PathBuf::from);
        } else if a == "--camera" {
            camera = true;
        } else if a == "--call-wav" {
            call_wav = args.next();
        } else if a == "--exit-with-stdin" {
            exit_with_stdin = true;
        }
    }
    // Never the webview's default, a folder beside this executable: that is
    // inside the installed plugin release. The worker always passes `--data`
    // (`<instance data>/webview`); started by hand, the user's temp folder.
    let data = data.unwrap_or_else(|| std::env::temp_dir().join("portos-avatar-webview"));
    match window::run(&url, data, camera, call_wav.as_deref(), exit_with_stdin) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("portos-avatar: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn main() -> ExitCode {
    eprintln!("portos-avatar: the avatar window is supported on Windows and macOS only");
    ExitCode::from(2)
}

#[cfg(any(windows, target_os = "macos"))]
mod window {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use portos_agent::memory::{Action, Guard, Limits, Report};
    use portos_agent::window_place::{self, Rect, Start};
    use portos_agent::window_size::{self, Bounds, Request, Size};
    use tao::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
    use tao::event::{Event, StartCause, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
    use tao::monitor::MonitorHandle;
    use tao::window::{Window, WindowBuilder};
    use wry::{PermissionKind, PermissionResponse, WebContext, WebViewBuilder};

    /// The window's frame, added to the page: a strip at the top that moves
    /// the window, with minimize and close buttons (the window has no title
    /// bar). Tested in `tests/window_frame.rs`.
    const FRAME: &str = include_str!("../../assets/window.js");
    /// The window's grips and size shortcuts, added to the page as the frame
    /// is. Tested in `tests/window_resize.rs`.
    const RESIZE: &str = include_str!("../../assets/resize.js");

    enum User {
        Drag,
        Minimize,
        /// The frame's close button: the window ends; the droid keeps
        /// running and the tray's Open droid opens it again.
        Close,
        /// A reply another agent asked for: come forward even if minimized.
        Show,
        /// A grip, Ctrl+scroll or the keyboard resizing the window.
        Size(Request),
        /// The page's memory report (every 30 seconds).
        Memory(Report),
        /// Time to check on the page's memory.
        Tick,
    }

    /// How often the window checks on the page's memory.
    const TICK: Duration = Duration::from_secs(30);
    /// A moved window's spot is saved once it has stayed put this long (a
    /// drag moves it many times).
    const SETTLE: Duration = Duration::from_millis(500);

    /// What a message from the page asks for.
    fn message(body: &str) -> Option<User> {
        Some(match body {
            "drag" => User::Drag,
            "minimize" => User::Minimize,
            "close" => User::Close,
            "show" => User::Show,
            other => match Report::parse(other) {
                Some(r) => User::Memory(r),
                None => User::Size(Request::parse(other)?),
            },
        })
    }

    /// A monitor's size in logical pixels.
    fn logical(monitor: Option<MonitorHandle>) -> Option<Size> {
        let m = monitor?;
        let s = m.size().to_logical::<f64>(m.scale_factor());
        Some(Size { width: s.width, height: s.height })
    }

    /// A monitor's whole area in physical pixels.
    fn area(m: &MonitorHandle) -> Rect {
        let (at, size) = (m.position(), m.size());
        let len = |v: u32| i32::try_from(v).unwrap_or(i32::MAX);
        Rect { left: at.x, top: at.y, width: len(size.width), height: len(size.height) }
    }

    /// The work area of the monitor that shows `point`: without the
    /// taskbar on Windows; the whole monitor elsewhere.
    fn work_area(monitor: &MonitorHandle, point: (i32, i32)) -> Rect {
        #[cfg(windows)]
        if let Some(w) = portos_windows_desktop::work_area_at(point.0, point.1) {
            let len = |v: u32| i32::try_from(v).unwrap_or(i32::MAX);
            return Rect { left: w.left, top: w.top, width: len(w.width), height: len(w.height) };
        }
        let _ = point;
        area(monitor)
    }

    /// Where the window opens, `start` its logical size (see
    /// `window_place`): your spot when a monitor still shows it, else the
    /// middle of the main monitor the first time ever, else its corner.
    /// `None` with no monitor known: the system places it.
    fn opening_spot(
        monitors: &[MonitorHandle],
        primary: Option<MonitorHandle>,
        start: Size,
        data: &std::path::Path,
    ) -> Option<PhysicalPosition<i32>> {
        let physical = |m: &MonitorHandle| {
            let s: PhysicalSize<u32> = LogicalSize::new(start.width, start.height).to_physical(m.scale_factor());
            (i32::try_from(s.width).unwrap_or(i32::MAX), i32::try_from(s.height).unwrap_or(i32::MAX))
        };
        if let Some(at) = window_size::load_position(data) {
            for m in monitors {
                let size = physical(m);
                let middle = window_place::middle(at, size);
                if area(m).contains(middle) {
                    let (x, y) = window_place::within(at, size, work_area(m, middle));
                    return Some(PhysicalPosition::new(x, y));
                }
            }
        }
        let m = primary.or_else(|| monitors.first().cloned())?;
        let whole = area(&m);
        let work = work_area(&m, (whole.left + whole.width / 2, whole.top + whole.height / 2));
        let how = if window_size::opened_before(data) { Start::Corner } else { Start::Centre };
        let (x, y) = window_place::place(physical(&m), work, how, m.scale_factor());
        Some(PhysicalPosition::new(x, y))
    }

    /// Opens the window: the size it had last time, within the monitor it
    /// opens on, where `opening_spot` says.
    fn open_window(event_loop: &tao::event_loop::EventLoop<User>, data: &std::path::Path) -> Result<Window, String> {
        let start = window_size::restore(window_size::load(data), &Bounds::new(logical(event_loop.primary_monitor())));
        let monitors: Vec<MonitorHandle> = event_loop.available_monitors().collect();
        let spot = opening_spot(&monitors, event_loop.primary_monitor(), start, data);
        // Not resizable by the OS: its edges would fight the transparent,
        // borderless window. The page's grips resize it (`resize.js`).
        let builder = WindowBuilder::new()
            .with_title("Droid")
            .with_inner_size(LogicalSize::new(start.width, start.height))
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top(true)
            .with_resizable(false)
            .with_window_icon(super::window_icon());
        let window = match spot {
            // Hidden until it is in place: the spot is for the page (the
            // window's inside), and the system's frame around it, invisible
            // borders included, is only known once the window is made.
            Some(at) => {
                let window = builder.with_visible(false).with_position(at).build(event_loop).map_err(|e| e.to_string())?;
                if let (Ok(outer), Ok(inner)) = (window.outer_position(), window.inner_position()) {
                    window.set_outer_position(PhysicalPosition::new(at.x - (inner.x - outer.x), at.y - (inner.y - outer.y)));
                }
                window.set_visible(true);
                window
            }
            None => builder.build(event_loop).map_err(|e| e.to_string())?,
        };
        // From now on it has opened before: the next open is in the corner.
        if !window_size::opened_before(data) {
            let _ = window_size::save(data, start);
        }
        Ok(window)
    }

    /// The window's spot as you move it.
    #[derive(Default)]
    struct Spot {
        /// Whether you have moved it (its strip): only then is its spot
        /// kept, so the corner (or the middle, the first time) is not.
        by_you: bool,
        /// A moved spot waiting to be saved, and when.
        unsaved: Option<(PhysicalPosition<i32>, Instant)>,
    }

    impl Spot {
        /// The window moved to `at`: the event loop's wait while the spot
        /// settles, if it is yours.
        fn moved(&mut self, at: PhysicalPosition<i32>) -> Option<ControlFlow> {
            if !self.by_you {
                return None;
            }
            let due = Instant::now() + SETTLE;
            self.unsaved = Some((at, due));
            Some(ControlFlow::WaitUntil(due))
        }

        /// Saves a settled spot (any, when `now`); the event loop's wait.
        fn flush(&mut self, dir: &std::path::Path, now: bool) -> ControlFlow {
            match self.unsaved {
                Some((at, due)) if now || Instant::now() >= due => {
                    let _ = window_size::save_position(dir, (at.x, at.y));
                    self.unsaved = None;
                    ControlFlow::Wait
                }
                Some((_, due)) => ControlFlow::WaitUntil(due),
                None => ControlFlow::Wait,
            }
        }
    }

    /// The window's size in logical pixels.
    fn inner(window: &Window) -> Size {
        let s = window.inner_size().to_logical::<f64>(window.scale_factor());
        Size { width: s.width, height: s.height }
    }

    /// `WebView2`'s switches. A test call's voice (`call_wav`): Chromium's
    /// fake microphone plays the file once (`%noloop`), then silence.
    #[cfg(windows)]
    fn browser_args(call_wav: Option<&str>) -> String {
        match call_wav {
            Some(wav) => format!(
                "--autoplay-policy=no-user-gesture-required --use-fake-device-for-media-stream \
                 --use-file-for-fake-audio-capture=\"{wav}%noloop\""
            ),
            None => "--autoplay-policy=no-user-gesture-required".to_owned(),
        }
    }

    #[cfg_attr(not(windows), allow(unused_variables))] // `call_wav` sets WebView2's switches
    pub fn run(url: &str, data: PathBuf, camera: bool, call_wav: Option<&str>, exit_with_stdin: bool) -> Result<(), String> {
        let origin = page_origin(url).ok_or("the URL must be a loopback http URL")?;
        let event_loop = EventLoopBuilder::<User>::with_user_event().build();
        let proxy = event_loop.create_proxy();
        if exit_with_stdin {
            let lifeline = event_loop.create_proxy();
            std::thread::spawn(move || exit_when_stdin_closes(&lifeline));
        }
        let clock = event_loop.create_proxy();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(TICK);
                if clock.send_event(User::Tick).is_err() {
                    break;
                }
            }
        });
        let window = open_window(&event_loop, &data)?;
        let state_dir = data.clone();
        let mut context = WebContext::new(Some(data));
        let builder = WebViewBuilder::new_with_web_context(&mut context)
            .with_url(url)
            .with_transparent(true)
            .with_autoplay(true)
            .with_initialization_script(FRAME)
            .with_initialization_script(RESIZE)
            .with_ipc_handler(move |req| {
                if let Some(event) = message(req.body()) {
                    let _ = proxy.send_event(event);
                }
            })
            // Only the droid's own page: no navigating away.
            .with_navigation_handler(move |to| to.starts_with(&origin))
            .with_permission_handler(move |kind| match kind {
                PermissionKind::Microphone | PermissionKind::Autoplay => PermissionResponse::Allow,
                PermissionKind::Camera if camera => PermissionResponse::Allow,
                _ => PermissionResponse::Deny,
            });
        #[cfg(windows)]
        let builder = {
            use wry::WebViewBuilderExtWindows;
            builder.with_additional_browser_args(browser_args(call_wav))
        };
        let webview = builder.build(&window).map_err(|e| e.to_string())?;
        // The character's shapes (from the page), and the window's size in
        // logical pixels, kept as it changes so a move to a monitor with
        // another scale keeps it.
        let mut ratios = None;
        let mut size = inner(&window);
        let mut guard = Guard::new(Limits::default());
        let mut spot = Spot::default();
        event_loop.run(move |event, _, flow| {
            *flow = spot.flush(&state_dir, matches!(event, Event::LoopDestroyed));
            match event {
                Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {}
                // The page's spot, not the frame's: the one it opens at.
                Event::WindowEvent { event: WindowEvent::Moved(at), .. } => {
                    if let Some(f) = spot.moved(window.inner_position().unwrap_or(at)) {
                        *flow = f;
                    }
                }
                Event::UserEvent(User::Memory(report)) => act(&webview, guard.report(Instant::now(), report, renderer_bytes())),
                Event::UserEvent(User::Tick) => {
                    let showing = window.is_visible() && !window.is_minimized();
                    act(&webview, guard.tick(Instant::now(), renderer_bytes(), showing));
                }
                Event::UserEvent(User::Drag) => {
                    spot.by_you = true;
                    let _ = window.drag_window();
                }
                Event::UserEvent(User::Size(request)) => {
                    if let Request::Ratios(r) = request {
                        ratios = r;
                    }
                    let bounds = Bounds::new(logical(window.current_monitor())).with_ratios(ratios);
                    let now = inner(&window);
                    if let Some((new, anchor)) = window_size::apply(request, now, &bounds)
                        && new != now
                    {
                        resize(&window, new, anchor);
                        size = new;
                    }
                    if request.saves() {
                        let _ = window_size::save(&state_dir, size);
                    }
                }
                Event::WindowEvent { event: WindowEvent::Resized(physical), .. } => {
                    let s = physical.to_logical::<f64>(window.scale_factor());
                    if s.width > 0.0 && s.height > 0.0 {
                        size = Size { width: s.width, height: s.height };
                    }
                }
                // Dragged to a monitor with another scale: the same logical size.
                Event::WindowEvent { event: WindowEvent::ScaleFactorChanged { scale_factor, new_inner_size }, .. } => {
                    *new_inner_size = LogicalSize::new(size.width, size.height).to_physical(scale_factor);
                }
                Event::UserEvent(User::Show) => {
                    window.set_visible(true);
                    window.set_minimized(false);
                    window.set_focus();
                }
                Event::UserEvent(User::Minimize) => window.set_minimized(true),
                Event::UserEvent(User::Close) | Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => *flow = ControlFlow::Exit,
                _ => {}
            }
        })
    }

    /// Does what the memory guard decided. A page that cannot be reloaded
    /// (its webview itself is gone) ends the window with an error; the
    /// tray's Open droid opens it again.
    fn act(webview: &wry::WebView, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::Log(line) => eprintln!("portos-avatar: {line}"),
                Action::Trim => {
                    let _ = webview.evaluate_script("window.dispatchEvent(new Event('portos-trim'))");
                }
                Action::Reload => {
                    if let Err(e) = webview.reload() {
                        eprintln!("portos-avatar: could not reload the page: {e}");
                        std::process::exit(1);
                    }
                }
            }
        }
    }

    /// The private bytes of the webview's largest process (the page's
    /// renderer, which is what runs out of memory).
    #[cfg(windows)]
    fn renderer_bytes() -> Option<u64> {
        portos_windows_desktop::descendants(std::process::id()).into_iter().filter_map(portos_windows_desktop::private_bytes).max()
    }

    /// `WKWebView`'s processes are not this process's children; the page's
    /// own report is all there is.
    #[cfg(not(windows))]
    fn renderer_bytes() -> Option<u64> {
        None
    }

    /// Waits for stdin to close (the worker went away), then closes the
    /// window as its close button does. Should the event loop not end
    /// within a few seconds, the process ends anyway.
    fn exit_when_stdin_closes(proxy: &EventLoopProxy<User>) {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        let _ = proxy.send_event(User::Close);
        std::thread::sleep(std::time::Duration::from_secs(5));
        std::process::exit(0);
    }

    /// Resizes the window to `new`, `anchor` staying put: in the monitor's
    /// pixels, so the edge that stays does not move by a rounding.
    fn resize(window: &Window, new: Size, anchor: window_size::Anchor) {
        let k = window.scale_factor();
        let old = window.inner_size();
        let size: PhysicalSize<u32> = LogicalSize::new(new.width, new.height).to_physical(k);
        if let Ok(at) = window.outer_position() {
            let px = |w: u32, h: u32| Size { width: f64::from(w), height: f64::from(h) };
            let (x, y) =
                window_size::moved((f64::from(at.x), f64::from(at.y)), px(old.width, old.height), px(size.width, size.height), anchor);
            #[allow(clippy::cast_possible_truncation)] // whole pixels on a monitor
            let to = PhysicalPosition::new(x as i32, y as i32);
            if to != at {
                window.set_outer_position(to);
            }
        }
        window.set_inner_size(size);
    }

    /// `http://127.0.0.1:<port>` from the page URL; only loopback pages.
    fn page_origin(url: &str) -> Option<String> {
        let rest = url.strip_prefix("http://")?;
        let host = rest.split('/').next()?;
        let name = host.rsplit_once(':').map_or(host, |(h, _)| h);
        matches!(name, "127.0.0.1" | "localhost").then(|| format!("http://{host}/"))
    }
}

/// The Port OS icon, for Alt-Tab and the taskbar: the one the build script
/// puts in `portos-avatar.exe` (group 1), not the system's blank one.
#[cfg(windows)]
fn window_icon() -> Option<tao::window::Icon> {
    use tao::platform::windows::IconExtWindows;
    tao::window::Icon::from_resource(1, None).ok()
}

#[cfg(target_os = "macos")]
fn window_icon() -> Option<tao::window::Icon> {
    None
}
