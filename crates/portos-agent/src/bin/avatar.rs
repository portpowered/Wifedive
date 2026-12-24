//! `portos-avatar <url> [--data <dir>] [--camera] [--call-wav <file>] [--exit-with-stdin] [--wifedive]`: the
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
//! With `--wifedive` (`voice = "wifedive"`) the window is the face of a
//! call that sees the screen: it shows in screen capture like any window
//! (screen recorders such as OBS show it, and so does the model), never
//! activates (`WS_EX_NOACTIVATE`), and
//! after a click on Talk or End call it gives the keyboard back to the
//! window that had it (`portos_agent::focus_back`). The input line
//! (`assets/inputline.js`) is the exception: a press in its field makes the
//! window take the keyboard and keep it while the user types; Enter hands it
//! back, and any loss of activation, or Windows refusing it the keyboard,
//! ends the typing (`portos_agent::focus_back::Handback`).

use std::process::ExitCode;

#[cfg(any(windows, target_os = "macos"))]
fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(url) = args.next() else {
        eprintln!("usage: portos-avatar <url> [--data <dir>] [--camera] [--call-wav <file>] [--exit-with-stdin] [--wifedive]");
        return ExitCode::from(2);
    };
    let mut data = None;
    let mut flags = window::Flags::default();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--data" => data = args.next().map(std::path::PathBuf::from),
            "--camera" => flags.camera = true,
            "--call-wav" => flags.call_wav = args.next(),
            "--exit-with-stdin" => flags.exit_with_stdin = true,
            "--wifedive" => flags.wifedive = true,
            _ => {}
        }
    }
    // Never the webview's default, a folder beside this executable: that is
    // inside the installed plugin release. The worker always passes `--data`
    // (`<instance data>/webview`); started by hand, the user's temp folder.
    let data = data.unwrap_or_else(|| std::env::temp_dir().join("portos-avatar-webview"));
    match window::run(&url, data, flags) {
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
    mod events;

    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use portos_agent::focus_back::Steps;
    use portos_agent::memory::{Action, Report};
    use portos_agent::window_place::{self, Rect, Start};
    use portos_agent::window_size::{self, Bounds, Request, Size};
    use tao::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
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

    /// How the window was asked to behave.
    #[derive(Default)]
    pub struct Flags {
        /// The webview may open the camera.
        pub camera: bool,
        pub call_wav: Option<String>,
        /// The window ends when its stdin closes.
        pub exit_with_stdin: bool,
        /// Out of screen capture, and the keyboard always given back.
        pub wifedive: bool,
    }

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
        /// The input line (wifedive): a press in its field (`true`), or
        /// done typing (`false`: Enter, Escape, leaving the field).
        Typing(bool),
        /// Another window came to the front (`false`), or this one did
        /// (wifedive, from the foreground watch: tao does not report every
        /// activation).
        Front(bool),
        #[cfg(windows)]
        Hotkey(Option<portos_agent::hotkey::Target>),
        #[cfg(windows)]
        Press(portos_agent::hotkey::Target, portos_agent::avatar::ShortcutPress),
    }

    /// How often the window checks on the page's memory.
    const TICK: Duration = Duration::from_secs(30);
    /// A moved window's spot is saved once it has stayed put this long (a
    /// drag moves it many times).
    const SETTLE: Duration = Duration::from_millis(500);

    /// What a message from the page asks for.
    fn message(body: &str) -> Option<User> {
        Some(match body {
            #[cfg(windows)]
            s if s.starts_with("hotkey:") => User::Hotkey(serde_json::from_str(s.strip_prefix("hotkey:")?).ok()?),
            "drag" => User::Drag,
            "minimize" => User::Minimize,
            "close" => User::Close,
            "show" => User::Show,
            "line:type" => User::Typing(true),
            "line:done" => User::Typing(false),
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
    fn open_window(event_loop: &tao::event_loop::EventLoop<User>, data: &std::path::Path, wifedive: bool) -> Result<Window, String> {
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
            // wifedive: in screen capture like any window (the owner's call,
            // 2026-12-17: screen recordings must show it, and the model may
            // see it); never activated, not even as it opens.
            .with_content_protection(false)
            .with_focusable(!wifedive)
            .with_focused(!wifedive)
            .with_window_icon(super::window_icon());
        let window = match spot {
            // wifedive: shown as it is made, which does not activate it; a
            // later `set_visible` would. So no frame correction: it opens
            // off its spot by the invisible borders (a few pixels).
            Some(at) if wifedive => builder.with_position(at).build(event_loop).map_err(|e| e.to_string())?,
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

    pub fn run(url: &str, data: PathBuf, flags: Flags) -> Result<(), String> {
        let Flags { camera, exit_with_stdin, wifedive, .. } = flags;
        let origin = page_origin(url).ok_or("the URL must be a loopback http URL")?;
        let event_loop = EventLoopBuilder::<User>::with_user_event().build();
        let proxy = event_loop.create_proxy();
        if exit_with_stdin {
            let lifeline = event_loop.create_proxy();
            std::thread::spawn(move || exit_when_stdin_closes(&lifeline));
        }
        start_clock(event_loop.create_proxy());
        let window = open_window(&event_loop, &data, wifedive)?;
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
            builder.with_additional_browser_args(browser_args(flags.call_wav.as_deref()))
        };
        let webview = builder.build(&window).map_err(|e| e.to_string())?;
        events::run(event_loop, window, webview, state_dir, wifedive)
    }

    /// A grip, Ctrl+scroll or the keyboard asked for `request`: resizes the
    /// window within its monitor and the character's `ratios`, and keeps
    /// its `size`.
    fn sized(window: &Window, dir: &std::path::Path, request: Request, ratios: &mut Option<(f64, f64)>, size: &mut Size) {
        if let Request::Ratios(r) = request {
            *ratios = r;
        }
        let bounds = Bounds::new(logical(window.current_monitor())).with_ratios(*ratios);
        let now = inner(window);
        if let Some((new, anchor)) = window_size::apply(request, now, &bounds)
            && new != now
        {
            resize(window, new, anchor);
            *size = new;
        }
        if request.saves() {
            let _ = window_size::save(dir, *size);
        }
    }

    /// Carries out what the keyboard's state machine decided (wifedive):
    /// whether the window may take the keyboard, taking it for the input
    /// line (and telling the machine whether it did), ending the page's
    /// typing, giving the keyboard back, and when to come back (`retry`).
    fn keys(window: &Window, webview: &wry::WebView, keyboard: &mut keyboard::Keyboard, steps: Steps, retry: &mut Option<Instant>) {
        if let Some(on) = steps.focusable {
            window.set_focusable(on);
        }
        if steps.take {
            // The window only: wry hands the keyboard on to the webview,
            // and the page's field keeps it. Focusing the webview as well
            // makes it lose the keyboard for a moment, which blurs the field.
            window.set_focus();
            let took = keyboard.took();
            keys(window, webview, keyboard, took, retry);
        }
        if steps.blur_field {
            let _ = webview.evaluate_script(BLUR_FIELD);
        }
        if steps.give_back {
            keyboard.give_back();
        }
        if let Some(after) = steps.again {
            let at = Instant::now() + after;
            *retry = Some(retry.map_or(at, |r| r.min(at)));
        }
    }

    /// Ends the page's typing: the input line's field lets go of the
    /// keyboard (its `line:done` then changes nothing).
    const BLUR_FIELD: &str = "document.getElementById('line-text')?.blur();";

    /// `flow`, but waking by `at` at the latest.
    fn sooner(flow: ControlFlow, at: Instant) -> ControlFlow {
        match flow {
            ControlFlow::Wait => ControlFlow::WaitUntil(at),
            ControlFlow::WaitUntil(t) => ControlFlow::WaitUntil(t.min(at)),
            other => other,
        }
    }

    /// Sends [`User::Tick`] every [`TICK`] until the event loop is gone.
    fn start_clock(clock: EventLoopProxy<User>) {
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(TICK);
                if clock.send_event(User::Tick).is_err() {
                    break;
                }
            }
        });
    }

    /// Brings the window forward, even if minimized, with the keyboard if
    /// `focus`. With wifedive it does not keep the keyboard: should coming
    /// forward activate it, the keyboard goes back (`Focused`).
    fn show(window: &Window, focus: bool) {
        window.set_visible(true);
        window.set_minimized(false);
        if focus {
            window.set_focus();
        }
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

    /// The keyboard with wifedive: the window notes the last other app's
    /// window in front, and gives the keyboard back to it after the window
    /// is activated ([`FocusBack`], [`Handback`]).
    ///
    /// [`FocusBack`]: portos_agent::focus_back::FocusBack
    /// [`Handback`]: portos_agent::focus_back::Handback
    mod keyboard {
        #[cfg(windows)]
        use portos_agent::focus_back::{FocusBack, Front};
        use portos_agent::focus_back::{Handback, Steps};
        #[cfg(windows)]
        use portos_windows_desktop as desktop;

        pub struct Keyboard {
            #[cfg(windows)]
            back: std::sync::Arc<std::sync::Mutex<FocusBack>>,
            /// What to do on each event ([`Handback`]).
            pub hand: Handback,
            /// Stops watching the window in front when dropped.
            #[cfg(windows)]
            _watch: Option<desktop::ForegroundWatch>,
        }

        impl Keyboard {
            /// Starts noting each other app's window as it comes to the front,
            /// and telling `fronts` whether the window in front is ours.
            #[cfg(windows)]
            pub fn watch(fronts: impl Fn(bool) + Send + 'static) -> Self {
                let back = std::sync::Arc::new(std::sync::Mutex::new(FocusBack::default()));
                let seen = std::sync::Arc::clone(&back);
                // Whose window it is (a process snapshot) before the lock.
                let watch = desktop::watch_foreground(move |w| {
                    let w = front(Some(w));
                    lock(&seen).saw(w);
                    fronts(w == Front::Ours);
                })
                .inspect_err(|e| eprintln!("portos-avatar: cannot watch the window in front: {e}"))
                .ok();
                // The one in front as the window opens is the first to go back to.
                let first = front(desktop::foreground());
                lock(&back).saw(first);
                Self { back, hand: Handback::default(), _watch: watch }
            }

            /// Off Windows the window only stays out of captures, and the
            /// input line types as in any window.
            #[cfg(not(windows))]
            pub fn watch(_fronts: impl Fn(bool) + Send + 'static) -> Self {
                Self { hand: Handback::default() }
            }

            /// A later turn of the event loop.
            pub fn turn(&mut self) -> Steps {
                #[cfg(windows)]
                let down = desktop::mouse_button_down();
                #[cfg(not(windows))]
                let down = false;
                self.hand.turn(down)
            }

            /// After taking the keyboard for the input line: whether the
            /// window has it ([`Handback::took`]).
            pub fn took(&mut self) -> Steps {
                #[cfg(windows)]
                let ok = front(desktop::foreground()) == Front::Ours;
                #[cfg(not(windows))]
                let ok = true;
                if !ok {
                    eprintln!("portos-avatar: Windows did not give the window the keyboard for typing");
                }
                self.hand.took(ok)
            }

            /// Gives the keyboard to the last other app's window, if ours (or
            /// nothing) has it. A minimized one is left down.
            #[cfg(windows)]
            pub fn give_back(&self) {
                let now = front(desktop::foreground());
                let Some(to) = lock(&self.back).target(now) else { return };
                let to = desktop::WindowHandle(to);
                if desktop::is_minimized(to) {
                    return;
                }
                match desktop::give_focus(to) {
                    Ok(true) => {}
                    Ok(false) => eprintln!("portos-avatar: Windows did not give the keyboard back"),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => lock(&self.back).gone(to.0),
                    Err(e) => eprintln!("portos-avatar: could not give the keyboard back: {e}"),
                }
            }

            #[cfg(not(windows))]
            #[allow(clippy::unused_self)] // The Windows implementation restores focus from this instance.
            pub fn give_back(&self) {}
        }

        #[cfg(windows)]
        fn lock(back: &std::sync::Mutex<FocusBack>) -> std::sync::MutexGuard<'_, FocusBack> {
            back.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
        }

        /// Whose window `window` is: this app's (the droid's window, or its
        /// webview's, such as a popup) or another app's.
        #[cfg(windows)]
        fn front(window: Option<desktop::WindowHandle>) -> Front {
            let own = std::process::id();
            match window {
                None => Front::Nothing,
                Some(w) if desktop::window_pid(w).is_some_and(|pid| pid == own || desktop::descendants(own).contains(&pid)) => Front::Ours,
                Some(w) => Front::Other(w.0),
            }
        }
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
