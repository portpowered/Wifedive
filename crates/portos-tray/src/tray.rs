//! The tray itself (Windows and macOS): the icon, its menu and its window
//! (the setup page, [`portos_tray::page`]), on one tao event loop.
//! Everything that runs `portos` runs on a worker thread and reports back
//! as an event, so the menu never waits.
//!
//! The window shows Port OS starting on the first start, when the droid is
//! asked for before Port OS is up, and when the start fails (with why, and
//! a retry); then the setup steps or the agents.

use std::borrow::Cow;
use std::io::Write as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portos_config::Home;
use serde_json::{Value, json};
use tao::dpi::LogicalSize;
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tao::window::{Window, WindowBuilder};
use tokio_util::sync::CancellationToken;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use wry::http::{Request, Response};
use wry::{WebContext, WebView, WebViewBuilder};

use portos_tray::agents::Agents;
use portos_tray::cloud;
use portos_tray::first_run;
use portos_tray::page::{self, Command};
use portos_tray::portos::{self, Cli, Report, Stage};
use portos_tray::settings;

use crate::autostart::{self, Autostart};
use crate::instance;

/// The icon: gold on Windows; a template (black, tinted by the menu bar)
/// on macOS.
#[cfg(windows)]
const ICON: &[u8] = include_bytes!("../../../assets/brand/tray-32.png");
#[cfg(target_os = "macos")]
const ICON: &[u8] = include_bytes!("../../../assets/brand/tray-template-32.png");

/// The page's origin: wry serves a custom protocol as `http://<name>.localhost`
/// on Windows (`WebView2`) and as `<name>://localhost` on macOS.
#[cfg(windows)]
const ORIGIN: &str = "http://portos.localhost/";
#[cfg(target_os = "macos")]
const ORIGIN: &str = "portos://localhost/";

#[derive(Debug)]
enum User {
    Tray(TrayIconEvent),
    Menu(MenuEvent),
    /// From a second launch.
    Launch(instance::Request),
    /// The start began a step.
    Stage(Stage),
    /// The start finished (daemon and droid).
    Ready(Report),
    /// An agent was chosen (or not): the page's new state.
    Chosen(Value),
    /// Showing the droid failed.
    ShowFailed(String),
    /// A message from the setup page.
    PageCommand(String),
    /// New state for the setup page.
    PageState(Value),
    /// Quitting: the droid's window was asked to close (or could not be).
    DroidClosed,
    /// A message from the Droid settings window.
    SettingsCommand(String),
    /// New state for the Droid settings window.
    SettingsState(Value),
}

/// How long Quit waits for the droid's window to close before the tray
/// exits anyway: a hung daemon must not keep the tray (or the installer's
/// `--quit`) waiting.
const QUIT_WAIT: Duration = Duration::from_secs(2);

/// Sends events to the loop from any thread.
#[derive(Clone)]
struct Proxy(Arc<Mutex<EventLoopProxy<User>>>);

impl Proxy {
    fn send(&self, event: User) {
        if let Ok(p) = self.0.lock() {
            let _ = p.send_event(event);
        }
    }
}

/// Appends a line to `<home>/logs/tray.log`: the tray has no console.
pub fn log(home: &Home, message: &str) {
    let path = home.logs_dir().join("tray.log");
    let _ = std::fs::create_dir_all(home.logs_dir());
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{message}");
    }
}

fn icon() -> Result<Icon, String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(ICON));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("the tray icon is too large")?];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let pixels = &buf[..info.buffer_size()];
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => pixels.to_vec(),
        png::ColorType::Rgb => pixels.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect(),
        png::ColorType::GrayscaleAlpha => pixels.as_chunks::<2>().0.iter().flat_map(|&[g, a]| [g, g, g, a]).collect(),
        png::ColorType::Grayscale => pixels.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return Err("the tray icon is an indexed PNG".into()),
    };
    Icon::from_rgba(rgba, info.width, info.height).map_err(|e| e.to_string())
}

/// Opens a sign-in link in the user's browser (as `portos cloud link` does).
fn open_url(url: &str) {
    if !page::is_plain_https(url) {
        return;
    }
    let mut c = if cfg!(windows) {
        let mut c = std::process::Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler").arg(url);
        c
    } else {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    };
    if let Ok(mut child) = c.spawn() {
        std::thread::spawn(move || child.wait());
    }
}

/// The page's files.
fn serve(agents: &Agents, request: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let file = page::serve(request.uri().path(), agents);
    Response::builder()
        .status(file.status)
        .header("Content-Type", file.kind)
        .body(file.body)
        .unwrap_or_else(|_| Response::new(Cow::Borrowed(&b""[..])))
}

/// What the window shows (the page's `view`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    /// The first start and Setup...: starting, then the setup steps.
    Setup,
    /// Choose agent...: starting, then the agents.
    Agents,
    /// Port OS starting, or why it did not.
    Boot,
}

impl View {
    fn name(self) -> &'static str {
        match self {
            Self::Setup => "setup",
            Self::Agents => "agents",
            Self::Boot => "boot",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Setup => "Set up Port OS",
            Self::Agents => "Choose your agent",
            Self::Boot => "Port OS",
        }
    }
}

struct Setup {
    window: Window,
    webview: WebView,
    /// Kept as long as the webview (dropped after it): its data folder,
    /// [`first_run::webview_data_dir`], in the home.
    _context: WebContext,
    view: View,
}

/// A window as `spec` says, with the title bar's usual buttons: minimize,
/// maximize (on macOS, full screen) and close.
fn window_builder(title: &str, spec: page::Window) -> WindowBuilder {
    WindowBuilder::new()
        .with_title(title)
        .with_inner_size(LogicalSize::new(spec.size.0, spec.size.1))
        .with_min_inner_size(LogicalSize::new(spec.min_size.0, spec.min_size.1))
        .with_resizable(spec.resizable)
        .with_minimizable(true)
        .with_maximizable(spec.maximizable)
        .with_closable(true)
        .with_window_icon(window_icon())
}

/// The Port OS icon for a window's title bar and taskbar button: the one
/// the build script puts in `portos-tray.exe` (group 1). Without it the
/// window shows the system's blank one.
#[cfg(windows)]
fn window_icon() -> Option<tao::window::Icon> {
    use tao::platform::windows::IconExtWindows;
    tao::window::Icon::from_resource(1, None).ok()
}

#[cfg(not(windows))]
fn window_icon() -> Option<tao::window::Icon> {
    None
}

fn open_setup(target: &EventLoopWindowTarget<User>, proxy: &Proxy, agents: &Arc<Agents>, home: &Home, view: View) -> Result<Setup, String> {
    let window = window_builder(view.title(), page::SETUP_WINDOW).build(target).map_err(|e| e.to_string())?;
    let proxy = proxy.clone();
    let agents = agents.clone();
    // Not the webview's default data folder, beside `portos-tray.exe` in the
    // install folder.
    let mut context = WebContext::new(Some(first_run::webview_data_dir(home)));
    let webview = WebViewBuilder::new_with_web_context(&mut context)
        .with_custom_protocol("portos".into(), move |_, request| serve(&agents, &request))
        .with_url(format!("{ORIGIN}setup.html?view={}", view.name()))
        // A character says its first line when it comes into view (the
        // page shows a play button where it may not).
        .with_autoplay(true)
        .with_ipc_handler(move |request| proxy.send(User::PageCommand(request.body().clone())))
        // Only the page itself: links open in the browser.
        .with_navigation_handler(|to| to.starts_with(ORIGIN))
        .build(&window)
        .map_err(|e| e.to_string())?;
    Ok(Setup { window, webview, _context: context, view })
}

/// The Droid settings window ([`settings`]), beside the setup window.
struct SettingsWindow {
    window: Window,
    webview: WebView,
    _context: WebContext,
    /// When it was asked for: its timings in `tray.log` count from here.
    asked: Instant,
}

fn open_settings(target: &EventLoopWindowTarget<User>, proxy: &Proxy, agents: &Arc<Agents>, home: &Home) -> Result<SettingsWindow, String> {
    let window = window_builder("Droid settings", settings::WINDOW).build(target).map_err(|e| e.to_string())?;
    let proxy = proxy.clone();
    let agents = agents.clone();
    let mut context = WebContext::new(Some(first_run::webview_data_dir(home)));
    let webview = WebViewBuilder::new_with_web_context(&mut context)
        .with_custom_protocol("portos".into(), move |_, request| serve(&agents, &request))
        .with_url(format!("{ORIGIN}settings.html"))
        .with_ipc_handler(move |request| proxy.send(User::SettingsCommand(request.body().clone())))
        .with_navigation_handler(|to| to.starts_with(ORIGIN))
        .build(&window)
        .map_err(|e| e.to_string())?;
    Ok(SettingsWindow { window, webview, _context: context, asked: Instant::now() })
}

struct Tray {
    home: Home,
    cli: Cli,
    proxy: Proxy,
    stop: CancellationToken,
    autostart: Option<Autostart>,
    menu: Menu,
    open: MenuItem,
    choose_item: MenuItem,
    setup_item: MenuItem,
    settings_item: MenuItem,
    start_at_sign_in: CheckMenuItem,
    quit: MenuItem,
    icon: Option<TrayIcon>,
    setup: Option<Setup>,
    settings: Option<SettingsWindow>,
    agents: Arc<Agents>,
    /// The page's `boot` state: the start's step, or how it ended.
    boot: Value,
    /// The start has finished (well or not).
    ready: bool,
    /// Show the droid once the start finishes.
    show_when_ready: bool,
    /// The setup window has seen this computer linked to Port OS Cloud.
    signed_in: bool,
    /// Quitting: exit at this moment at the latest.
    quitting: Option<Instant>,
    /// When the tray started.
    started: Instant,
}

impl Tray {
    fn tooltip(&self, text: &str) {
        if let Some(icon) = &self.icon {
            let _ = icon.set_tooltip(Some(text));
        }
    }

    /// Starts the daemon and the droid if needed, on a worker thread; the
    /// window follows its steps.
    fn start(&mut self) {
        self.ready = false;
        self.set_boot(page::starting(Stage::Daemon));
        let (cli, proxy) = (self.cli.clone(), self.proxy.clone());
        std::thread::spawn(move || {
            let p = proxy.clone();
            let report = portos::ensure_with(&cli, Duration::from_millis(250), &mut |stage| p.send(User::Stage(stage)));
            proxy.send(User::Ready(report));
        });
    }

    fn set_boot(&mut self, state: Value) {
        self.page_state(&state);
        self.boot = state;
    }

    /// The start finished and the droid can be shown.
    fn up(&self) -> bool {
        self.ready && self.boot["boot"]["stage"] == "ready"
    }

    fn show_droid(&mut self, target: &EventLoopWindowTarget<User>) {
        if !self.up() {
            // Port OS is starting (or did not): the window says so, and the
            // droid comes once it is up.
            self.show_when_ready = true;
            if self.setup.is_none() {
                self.open_setup(target, View::Boot);
            }
            return;
        }
        let (cli, proxy) = (self.cli.clone(), self.proxy.clone());
        std::thread::spawn(move || {
            if portos::droid_message(&cli, "show-avatar").is_ok() {
                return;
            }
            // The daemon or the droid went away: start them again, once.
            let report = portos::ensure(&cli, Duration::from_millis(250));
            let result = match report.problem {
                Some(p) => Err(p),
                None => portos::droid_message(&cli, "show-avatar"),
            };
            if let Err(p) = result {
                proxy.send(User::ShowFailed(p.message));
            }
        });
    }

    fn open_setup(&mut self, target: &EventLoopWindowTarget<User>, view: View) {
        if let Some(setup) = &self.setup {
            if setup.view == view || view == View::Boot {
                setup.window.set_minimized(false);
                setup.window.set_focus();
                return;
            }
            // Another view: the window opens again with this one.
            self.setup = None;
        }
        match open_setup(target, &self.proxy, &self.agents, &self.home, view) {
            Ok(setup) => self.setup = Some(setup),
            Err(e) => log(&self.home, &format!("cannot open the setup window: {e}")),
        }
    }

    /// Closes the window. Closing the setup or the agents counts as having
    /// seen the setup page, but the setup only once signed in to Port OS:
    /// the next start asks again.
    fn close_setup(&mut self) {
        if let Some(setup) = self.setup.take()
            && (setup.view == View::Agents || setup.view == View::Setup && self.signed_in)
            && let Err(e) = first_run::mark_done(&self.home)
        {
            log(&self.home, &format!("cannot write the setup marker: {e}"));
        }
    }

    /// The page's whole state, once Port OS is up.
    fn refresh_page(&self) {
        if self.setup.is_none() || !self.up() {
            return;
        }
        let (cli, home, agents, proxy) = (self.cli.clone(), self.home.clone(), self.agents.clone(), self.proxy.clone());
        std::thread::spawn(move || proxy.send(User::PageState(page::state(&cli, &home, &agents))));
    }

    fn page_command(&mut self, body: &str, target: &EventLoopWindowTarget<User>) {
        let Some(command) = Command::parse(body) else { return };
        match command {
            Command::Refresh => {
                self.page_state(&self.boot);
                self.refresh_page();
            }
            Command::Retry if self.ready => self.start(),
            Command::Retry => {}
            Command::Camera(on) => {
                let (cli, home, proxy) = (self.cli.clone(), self.home.clone(), self.proxy.clone());
                std::thread::spawn(move || {
                    let error = first_run::set_camera(&cli, &home, on).err().map(|p| p.message);
                    proxy.send(User::PageState(json!({"camera": first_run::camera(&home), "cameraError": error})));
                });
            }
            Command::Choose(id) => {
                let (cli, home, agents, proxy) = (self.cli.clone(), self.home.clone(), self.agents.clone(), self.proxy.clone());
                std::thread::spawn(move || proxy.send(User::Chosen(page::choose(&cli, &home, &agents, &id, Duration::from_millis(250)))));
            }
            Command::OpenDroid => self.show_droid(target),
            Command::OpenUrl(url) => open_url(&url),
            Command::Cloud => {
                let (cli, proxy) = (self.cli.clone(), self.proxy.clone());
                std::thread::spawn(move || proxy.send(User::PageState(cloud::status(&cli).state)));
            }
            // The sign-in page is the daemon's answer, never the page's.
            Command::CloudLink => {
                let (cli, proxy) = (self.cli.clone(), self.proxy.clone());
                std::thread::spawn(move || {
                    let step = cloud::link(&cli);
                    if let Some(url) = &step.sign_in_page {
                        open_url(url);
                    }
                    proxy.send(User::PageState(step.state));
                });
            }
            Command::Done => self.close_setup(),
        }
    }

    fn open_settings(&mut self, target: &EventLoopWindowTarget<User>) {
        if let Some(open) = &self.settings {
            open.window.set_minimized(false);
            open.window.set_focus();
            return;
        }
        let asked = Instant::now();
        match open_settings(target, &self.proxy, &self.agents, &self.home) {
            Ok(mut window) => {
                window.asked = asked;
                self.timing("the window is up", asked);
                self.settings = Some(window);
            }
            Err(e) => log(&self.home, &format!("cannot open the settings window: {e}")),
        }
    }

    /// The settings window's state, read again (on a worker thread).
    fn load_settings(&self) {
        let Some(open) = &self.settings else { return };
        self.timing("its page asks for the settings", open.asked);
        let (cli, home, agents, proxy) = (self.cli.clone(), self.home.clone(), self.agents.clone(), self.proxy.clone());
        std::thread::spawn(move || {
            let read = Instant::now();
            let state = settings::load(&cli, &home, &agents);
            log(&home, &format!("settings: reading them took {} ms", read.elapsed().as_millis()));
            proxy.send(User::SettingsState(state));
        });
    }

    /// One step of opening the settings window, in `tray.log`: how long
    /// after it was asked for, and how long after the tray started (a slow
    /// window right after a start is the tray, the daemon or the droid
    /// still starting).
    fn timing(&self, step: &str, asked: Instant) {
        let (since, started) = (asked.elapsed().as_millis(), self.started.elapsed().as_millis());
        log(&self.home, &format!("settings: {step} after {since} ms ({started} ms after the tray started)"));
    }

    fn settings_command(&mut self, body: &str, target: &EventLoopWindowTarget<User>) {
        let Some(command) = settings::Command::parse(body) else { return };
        match command {
            settings::Command::Load => self.load_settings(),
            settings::Command::Save(changes) => {
                let (cli, home, agents, proxy) = (self.cli.clone(), self.home.clone(), self.agents.clone(), self.proxy.clone());
                std::thread::spawn(move || proxy.send(User::SettingsState(settings::save(&cli, &home, &agents, &changes))));
            }
            settings::Command::ChooseAgent => self.open_setup(target, View::Agents),
            settings::Command::OpenUrl(url) => open_url(url),
            settings::Command::Close => self.settings = None,
        }
    }

    fn settings_state(&self, state: &Value) {
        if let Some(open) = &self.settings {
            let _ = open.webview.evaluate_script(&format!("window.portosSettings && window.portosSettings({state})"));
            self.timing("it shows the settings", open.asked);
        }
    }

    fn page_state(&self, state: &Value) {
        if let Some(setup) = &self.setup {
            let _ = setup.webview.evaluate_script(&format!("window.portosSetup && window.portosSetup({state})"));
        }
    }

    fn toggle_start_at_sign_in(&mut self) {
        let on = self.start_at_sign_in.is_checked();
        let Some(autostart) = &self.autostart else { return };
        if let Err(e) = autostart.set(on) {
            log(&self.home, &format!("cannot change start at sign-in: {e}"));
            self.start_at_sign_in.set_checked(autostart.enabled());
        }
    }

    /// Quits. From the menu, the droid's window closes too (the daemon
    /// keeps running for other agents), asked on a worker thread and waited
    /// for at most [`QUIT_WAIT`]. A `--quit` (the installer's, which stops
    /// the daemon next) exits at once.
    fn quit(&mut self, flow: &mut ControlFlow, close_droid: bool) {
        self.setup = None;
        self.settings = None;
        self.icon = None;
        self.stop.cancel();
        if !close_droid || !self.ready {
            *flow = ControlFlow::Exit;
            return;
        }
        if self.quitting.is_none() {
            let (cli, proxy) = (self.cli.clone(), self.proxy.clone());
            std::thread::spawn(move || {
                let _ = portos::droid_message(&cli, "close-avatar");
                proxy.send(User::DroidClosed);
            });
            self.quitting = Some(Instant::now() + QUIT_WAIT);
        }
    }

    fn handle(&mut self, event: Event<'_, User>, target: &EventLoopWindowTarget<User>, flow: &mut ControlFlow) {
        if self.quitting.is_some() && !matches!(event, Event::UserEvent(User::DroidClosed) | Event::NewEvents(_)) {
            return;
        }
        match event {
            Event::NewEvents(StartCause::Init) => {
                // macOS needs the icon made once the loop runs.
                let built = icon().and_then(|i| {
                    let builder = TrayIconBuilder::new()
                        .with_menu(Box::new(self.menu.clone()))
                        .with_menu_on_left_click(false)
                        .with_tooltip("Port OS: starting")
                        .with_icon(i);
                    #[cfg(target_os = "macos")]
                    let builder = builder.with_icon_as_template(true);
                    builder.build().map_err(|e| e.to_string())
                });
                match built {
                    Ok(icon) => self.icon = Some(icon),
                    Err(e) => {
                        log(&self.home, &format!("cannot show the tray icon: {e}"));
                        *flow = ControlFlow::Exit;
                        return;
                    }
                }
                self.start();
            }
            Event::UserEvent(User::Tray(TrayIconEvent::Click {
                button: MouseButton::Left, button_state: MouseButtonState::Up, ..
            })) => self.show_droid(target),
            Event::UserEvent(User::Menu(e)) if e.id == *self.open.id() => self.show_droid(target),
            Event::UserEvent(User::Menu(e)) if e.id == *self.choose_item.id() => self.open_setup(target, View::Agents),
            Event::UserEvent(User::Menu(e)) if e.id == *self.setup_item.id() => self.open_setup(target, View::Setup),
            Event::UserEvent(User::Menu(e)) if e.id == *self.settings_item.id() => self.open_settings(target),
            Event::UserEvent(User::Menu(e)) if e.id == *self.start_at_sign_in.id() => self.toggle_start_at_sign_in(),
            Event::UserEvent(User::Menu(e)) if e.id == *self.quit.id() => self.quit(flow, true),
            Event::UserEvent(User::Launch(instance::Request::Show)) => self.show_droid(target),
            Event::UserEvent(User::Launch(instance::Request::Setup)) => self.open_setup(target, View::Setup),
            Event::UserEvent(User::Launch(instance::Request::Choose)) => self.open_setup(target, View::Agents),
            Event::UserEvent(User::Launch(instance::Request::Settings)) => self.open_settings(target),
            Event::UserEvent(User::Launch(instance::Request::SignIn)) => {
                if let Some(autostart) = &self.autostart {
                    self.start_at_sign_in.set_checked(autostart.enabled());
                }
            }
            Event::UserEvent(User::Launch(instance::Request::Ping)) => {}
            Event::UserEvent(User::Launch(instance::Request::Quit)) => self.quit(flow, false),
            Event::UserEvent(User::DroidClosed) => *flow = ControlFlow::Exit,
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) if self.quitting.is_some() => *flow = ControlFlow::Exit,
            Event::UserEvent(User::Stage(stage)) => self.set_boot(page::starting(stage)),
            Event::UserEvent(User::Ready(report)) => {
                self.ready = true;
                log(&self.home, &format!("start: finished {} ms after the tray started", self.started.elapsed().as_millis()));
                self.set_boot(page::started(&report));
                if self.up() {
                    self.tooltip("Port OS");
                    if std::mem::take(&mut self.show_when_ready) {
                        self.show_droid(target);
                    }
                    if self.setup.as_ref().is_some_and(|s| s.view == View::Boot) {
                        self.close_setup();
                    }
                    self.refresh_page();
                } else {
                    let message = self.boot["boot"]["message"].as_str().unwrap_or_default().to_owned();
                    log(&self.home, &format!("start: {message} ({})", self.boot["boot"]["reason"].as_str().unwrap_or_default()));
                    self.tooltip(&format!("Port OS: {message}"));
                    // Said plainly, with a retry.
                    self.open_setup(target, View::Boot);
                }
            }
            Event::UserEvent(User::Chosen(state)) => {
                self.page_state(&state);
                // The settings window names the agent the droid is now.
                self.load_settings();
                // The droid came forward: the setup goes on in front of it.
                if let Some(setup) = self.setup.as_ref().filter(|s| s.view == View::Setup) {
                    setup.window.set_focus();
                }
            }
            Event::UserEvent(User::ShowFailed(message)) => {
                log(&self.home, &format!("open droid: {message}"));
                self.tooltip(&format!("Port OS: {message}"));
            }
            Event::UserEvent(User::PageCommand(body)) => self.page_command(&body, target),
            Event::UserEvent(User::PageState(state)) => {
                self.signed_in |= state["cloud"]["state"] == "linked";
                self.page_state(&state);
            }
            Event::UserEvent(User::SettingsCommand(body)) => self.settings_command(&body, target),
            Event::UserEvent(User::SettingsState(state)) => self.settings_state(&state),
            Event::WindowEvent { event: WindowEvent::CloseRequested, window_id, .. }
                if self.settings.as_ref().is_some_and(|s| s.window.id() == window_id) =>
            {
                self.settings = None;
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, window_id, .. }
                if self.setup.as_ref().is_some_and(|s| s.window.id() == window_id) =>
            {
                self.close_setup();
            }
            _ => {}
        }
    }
}

/// Runs the tray for `home` until Quit. If a tray already runs for it,
/// hands it `request` and returns.
pub fn run(home: Home, cli: Cli, request: instance::Request) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().map_err(|e| e.to_string())?;
    if rt.block_on(instance::send(&home, request)).unwrap_or(false) {
        return Ok(());
    }

    #[allow(unused_mut)]
    let mut event_loop = EventLoopBuilder::<User>::with_user_event().build();
    #[cfg(target_os = "macos")]
    {
        // A menu-bar app: no Dock icon.
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        event_loop.set_activation_policy(ActivationPolicy::Accessory);
    }
    let proxy = Proxy(Arc::new(Mutex::new(event_loop.create_proxy())));
    let stop = CancellationToken::new();
    let owner = {
        let _in_runtime = rt.enter();
        let p = proxy.clone();
        match instance::listen(&home, move |r| p.send(User::Launch(r)), stop.clone()) {
            Ok(owner) => owner,
            Err(e) => {
                // Another tray holds the lock (started at the same moment, so
                // it may not listen yet): hand it the request.
                if e.kind() == std::io::ErrorKind::AddrInUse
                    && rt.block_on(instance::hand_over(&home, request, Duration::from_secs(10))).unwrap_or(false)
                {
                    return Ok(());
                }
                return Err(format!("cannot listen for later launches: {e}"));
            }
        }
    };
    let p = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |e| p.send(User::Tray(e))));
    let p = proxy.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |e| p.send(User::Menu(e)))));

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let autostart = autostart::for_this_system(&exe, cli.home_arg.as_deref());
    let open = MenuItem::new("Open droid", true, None);
    let choose_item = MenuItem::new("Choose agent...", true, None);
    let setup_item = MenuItem::new("Setup...", true, None);
    let settings_item = MenuItem::new("Droid settings...", true, None);
    let start_at_sign_in =
        CheckMenuItem::new("Start at sign-in", autostart.is_some(), autostart.as_ref().is_some_and(Autostart::enabled), None);
    let quit = MenuItem::new("Quit", true, None);
    let menu = Menu::new();
    menu.append_items(&[
        &open,
        &choose_item,
        &settings_item,
        &setup_item,
        &PredefinedMenuItem::separator(),
        &start_at_sign_in,
        &PredefinedMenuItem::separator(),
        &quit,
    ])
    .map_err(|e| e.to_string())?;
    let agents = Arc::new(Agents::beside(&cli.exe));

    let open_setup_now = matches!(request, instance::Request::Setup | instance::Request::Choose) || first_run::needs_setup(&home);
    let mut tray = Tray {
        home,
        cli,
        proxy,
        stop,
        autostart,
        menu,
        open,
        choose_item,
        setup_item,
        settings_item,
        start_at_sign_in,
        quit,
        icon: None,
        setup: None,
        settings: None,
        agents,
        boot: page::starting(Stage::Daemon),
        ready: false,
        show_when_ready: false,
        signed_in: false,
        quitting: None,
        started: Instant::now(),
    };
    let mut first = open_setup_now;
    let mut open_settings_now = request == instance::Request::Settings && !open_setup_now;
    event_loop.run(move |event, target, flow| {
        // The runtime serves the endpoint; the owner keeps the tray's lock.
        let _keep = (&rt, &owner);
        if first {
            first = false;
            // A first run's setup comes first; otherwise what was asked.
            let view = if request == instance::Request::Choose && !first_run::needs_setup(&tray.home) { View::Agents } else { View::Setup };
            tray.open_setup(target, view);
        }
        if open_settings_now {
            open_settings_now = false;
            tray.open_settings(target);
        }
        tray.handle(event, target, flow);
        if *flow != ControlFlow::Exit {
            *flow = tray.quitting.map_or(ControlFlow::Wait, ControlFlow::WaitUntil);
        }
    })
}
