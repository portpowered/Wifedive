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
use wry::{PermissionKind, PermissionResponse, WebContext, WebView, WebViewBuilder};

use portos_tray::agents::Agents;
use portos_tray::cloud;
use portos_tray::first_run;
use portos_tray::page::{self, Command};
use portos_tray::portos::{self, Cli, Problem, Report, Stage};
use portos_tray::settings;
use portos_tray::setup_commands::SetupCommands;

use crate::autostart::{self, Autostart};
use crate::instance;

mod grok;
mod settings_window;
mod start;
mod tasks_window;
mod timings_window;
mod usage_window;
mod windows;

pub use start::run;
use windows::{SettingsWindow, Setup, View, icon, open_setup, open_url};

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
    RemoteQuit(instance::RemoteQuit),
    /// The start began a step.
    Stage(Stage),
    /// The start finished (daemon and droid).
    Ready(Report),
    /// An agent was chosen (or not): the page's new state.
    Chosen(u64, Value),
    /// Showing the droid failed.
    ShowFailed(String),
    /// A message from the setup page.
    PageCommand(u64, settings::grok::Private),
    /// New state for the setup page, for setup window number `.0`.
    PageState(u64, Value),
    /// Quitting: the droid's window was asked to close (or could not be).
    DroidClosed,
    /// A message from the Droid settings window.
    SettingsCommand(tao::window::WindowId, settings::grok::Private),
    Grok(grok::Update),
    /// New state for the Droid settings window.
    SettingsState(Value),
    UsageCommand(tao::window::WindowId, String),
    UsageState(tao::window::WindowId, u64, Value),
    TasksCommand(tao::window::WindowId, String),
    TasksState(tao::window::WindowId, u64, Value),
    TimingsCommand(tao::window::WindowId, String),
    TimingsState(tao::window::WindowId, u64, Value),
}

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

fn quit_flow(home: &Home, result: Result<(), Problem>) -> ControlFlow {
    match result {
        Ok(()) => ControlFlow::Exit,
        Err(problem) => {
            log(home, &format!("{}: tray quit could not confirm setup cleanup", problem.reason));
            ControlFlow::ExitWithCode(portos::EXIT_OUTCOME_UNKNOWN)
        }
    }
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
    settings_item: MenuItem,
    usage_item: MenuItem,
    timings_item: MenuItem,
    usage: Option<usage_window::UsageWindow>,
    tasks: Option<tasks_window::TasksWindow>,
    timings: Option<timings_window::TimingsWindow>,
    /// Each recording's timings, kept while the tray runs.
    timings_cache: Arc<portos_tray::timings::Cache>,
    runtime: tokio::runtime::Handle,
    start_at_sign_in: CheckMenuItem,
    quit: MenuItem,
    icon: Option<TrayIcon>,
    setup: Option<Setup>,
    settings: Option<SettingsWindow>,
    grok_jobs: grok::Jobs,
    agents: Arc<Agents>,
    /// Absent only while a new profile is choosing its first provider.
    first_voice: Option<portos::FirstVoice>,
    /// The page's `boot` state: the start's step, or how it ended.
    boot: Value,
    /// The start has finished (well or not).
    ready: bool,
    /// Show the droid once the start finishes.
    show_when_ready: Option<&'static str>,
    /// The setup window's Wifedive changes: one at a time, each answered to its own window.
    setup_commands: SetupCommands,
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

    /// **Screen...**: the Droid settings window at its screen section, and `wd_feature` `screen`
    /// for usage statistics.
    fn open_screen(&mut self, target: &EventLoopWindowTarget<User>) {
        let cli = self.cli.clone();
        std::thread::spawn(move || portos_tray::usage::record(&cli, &json!({"event": "wd_feature", "name": "screen"})));
        self.open_settings(target, true);
    }

    /// Creating a default droid can open `ChatGPT` sign-in immediately.
    /// Wait for the provider choice before starting the worker.
    fn start(&mut self) {
        self.ready = false;
        let Some(voice) = self.first_voice else {
            self.set_boot(json!({"boot": {"stage": "provider"}}));
            return;
        };
        self.set_boot(page::starting(Stage::Daemon));
        let (cli, proxy, home, stop) = (self.cli.clone(), self.proxy.clone(), self.home.clone(), self.stop.clone());
        start::spawn_startup(cli, home, voice, self.setup_commands.provisioner(), move |event| proxy.send(event), start::ping_wait(stop));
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
        self.open_droid(target, "show-avatar");
    }

    fn open_droid(&mut self, target: &EventLoopWindowTarget<User>, action: &'static str) {
        if !self.up() {
            // Port OS is starting (or did not): the window says so, and the
            // droid comes once it is up.
            if self.show_when_ready != Some("sign-in") {
                self.show_when_ready = Some(action);
            }
            if self.setup.is_none() {
                self.open_setup(target, View::Boot);
            }
            return;
        }
        let (cli, proxy) = (self.cli.clone(), self.proxy.clone());
        let provision = self.setup_commands.provisioner();
        self.runtime.spawn_blocking(move || {
            // Only showing a window is safe to retry after a lost reply.
            match portos::droid_message(&cli, action) {
                Ok(()) => return,
                Err(p) if action == "sign-in" => return proxy.send(User::ShowFailed(p.message)),
                Err(_) => {}
            }
            // The daemon or the droid went away: start them again, once.
            let report = portos::ensure_with_provisioning(&cli, Duration::from_millis(250), &mut |_| {}, provision);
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
        let generation = self.setup_commands.open();
        match open_setup(target, &self.proxy, &self.agents, &self.home, view, generation) {
            Ok(setup) => self.setup = Some(setup),
            Err(e) => {
                self.setup_commands.close();
                log(&self.home, &format!("cannot open the setup window: {e}"));
            }
        }
    }

    fn close_setup(&mut self, finished: bool) {
        self.setup_commands.close();
        if let Some(setup) = self.setup.take()
            && setup.view == View::Setup
            && setup.completion.should_mark_done(&self.home, finished)
            && let Err(e) = first_run::mark_done(&self.home)
        {
            log(&self.home, &format!("cannot write the setup marker: {e}"));
        }
    }

    /// The page's whole state, once Port OS is up.
    fn refresh_page(&self) {
        let Some(from) = self.setup_commands.current() else { return };
        if !self.up() {
            return;
        }
        self.setup_commands.snapshot(from, |state| self.setup_busy(&state));
        let (cli, home, agents, proxy) = (self.cli.clone(), self.home.clone(), self.agents.clone(), self.proxy.clone());
        std::thread::spawn(move || proxy.send(User::PageState(from, page::state(&cli, &home, &agents))));
    }

    fn page_command(&mut self, from: u64, body: &str, target: &EventLoopWindowTarget<User>) {
        let Some(command) = self.setup_commands.dispatch(from, body, |state| self.setup_busy(&state)) else { return };
        match command {
            Command::Refresh => {
                self.page_state(&self.boot);
                self.refresh_page();
            }
            Command::FirstVoice(voice) if self.first_voice.is_none() => {
                self.first_voice = Some(voice);
                self.start();
            }
            Command::Retry if self.ready => self.start(),
            Command::FirstVoice(_) | Command::Retry => {}
            Command::GrokAccount(action) => self.grok_action(Some(from), action),
            Command::ActivateGrok(key, selection) => self.grok_key(Some(from), key, selection),
            Command::Camera(on) => {
                let (cli, home, proxy) = (self.cli.clone(), self.home.clone(), self.proxy.clone());
                std::thread::spawn(move || {
                    let error = first_run::set_camera(&cli, &home, on).err().map(|p| p.message);
                    proxy.send(User::PageState(from, json!({"camera": first_run::camera(&home), "cameraError": error})));
                });
            }
            Command::Choose(id) => {
                let (cli, home, agents, proxy) = (self.cli.clone(), self.home.clone(), self.agents.clone(), self.proxy.clone());
                std::thread::spawn(move || {
                    proxy.send(User::Chosen(from, page::choose(&cli, &home, &agents, &id, Duration::from_millis(250))));
                });
            }
            Command::OpenDroid => self.show_droid(target),
            Command::OpenUrl(url) => open_url(&url),
            Command::Cloud => {
                let (cli, proxy) = (self.cli.clone(), self.proxy.clone());
                std::thread::spawn(move || proxy.send(User::PageState(from, cloud::status(&cli).state)));
            }
            // The sign-in page is the daemon's answer, never the page's.
            Command::CloudLink => {
                let (cli, proxy) = (self.cli.clone(), self.proxy.clone());
                std::thread::spawn(move || {
                    let step = cloud::link(&cli);
                    if let Some(url) = &step.sign_in_page {
                        open_url(url);
                    }
                    proxy.send(User::PageState(from, step.state));
                });
            }
            Command::Done => self.close_setup(true),
            Command::OpenMicrophoneSettings => portos_tray::wifedive::open_microphone_settings(),
            Command::OpenStatistics => open_url(portos_tray::wifedive::STATISTICS_PAGE),
            Command::SetupStep(event) => {
                let (cli, home) = (self.cli.clone(), self.home.clone());
                std::thread::spawn(move || portos_tray::usage::record_step(&cli, &home, &event));
            }
            Command::Wifedive(..) => {} // queued by dispatch
        }
    }

    /// Drops replies to a window that closed while its command was under way.
    fn new_page_state(&mut self, from: u64, state: &Value) {
        if self.setup_commands.is_current(from) {
            if let Some(setup) = &mut self.setup {
                setup.completion.update(state);
            }
            self.page_state(state);
        }
    }

    fn page_state(&self, state: &Value) {
        self.setup_script("window.portosSetup", state);
    }

    fn setup_busy(&self, state: &Value) {
        // Immediate queue refusals carry no Wifedive snapshot or page navigation.
        self.setup_script("window.PortosOobe?.update", state);
    }

    fn setup_script(&self, function: &str, state: &Value) {
        if let Some(setup) = &self.setup {
            let _ = setup.webview.evaluate_script(&format!("{function}?.({state})"));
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

    /// The droid's window only closes on menu Quit, within the same budget as setup cleanup.
    fn quit(&mut self, flow: &mut ControlFlow) {
        let deadline = self.setup_commands.begin_quit();
        self.setup = None;
        self.settings = None;
        self.usage = None;
        self.tasks = None;
        self.timings = None;
        self.icon = None;
        if !self.ready {
            self.finish_quit(flow);
            return;
        }
        if self.quitting.is_none() {
            let (cli, proxy) = (self.cli.clone(), self.proxy.clone());
            std::thread::spawn(move || {
                let _ = portos::droid_message(&cli, "close-avatar");
                proxy.send(User::DroidClosed);
            });
            self.quitting = Some(deadline);
        }
    }

    fn finish_quit(&mut self, flow: &mut ControlFlow) {
        let result = self.setup_commands.shutdown();
        self.stop.cancel();
        *flow = quit_flow(&self.home, result);
    }

    fn remote_quit(&mut self, flow: &mut ControlFlow, quit: instance::RemoteQuit) {
        let result = quit.handle(&mut self.setup_commands, &self.stop, || {
            self.setup = None;
            self.settings = None;
            self.usage = None;
            self.tasks = None;
            self.timings = None;
            self.icon = None;
        });
        *flow = quit_flow(&self.home, result);
    }

    fn init(&mut self, flow: &mut ControlFlow) {
        // macOS needs the icon made once the loop runs.
        let built = icon().and_then(|i| {
            let builder = TrayIconBuilder::new()
                .with_menu(Box::new(self.menu.clone()))
                .with_menu_on_left_click(false)
                .with_tooltip(format!("{}: starting", portos_config::PRODUCT_NAME));
            #[cfg(not(target_os = "macos"))]
            let builder = builder.with_icon(i);
            #[cfg(target_os = "macos")]
            let builder = builder.with_icon_templated(i);
            builder.build().map_err(|e| e.to_string())
        });
        match built {
            Ok(icon) => self.icon = Some(icon),
            Err(e) => {
                log(&self.home, &format!("cannot show the tray icon: {e}"));
                self.finish_quit(flow);
                return;
            }
        }
        self.start();
    }

    fn started(&mut self, report: &Report, target: &EventLoopWindowTarget<User>) {
        self.ready = true;
        log(&self.home, &format!("start: finished {} ms after the tray started", self.started.elapsed().as_millis()));
        self.set_boot(page::started(report));
        if self.up() {
            self.tooltip(portos_config::PRODUCT_NAME);
            if let Some(action) = self.show_when_ready.take() {
                self.open_droid(target, action);
            }
            if self.setup.as_ref().is_some_and(|s| s.view == View::Boot) {
                self.close_setup(false);
            }
            self.refresh_page();
        } else {
            let message = self.boot["boot"]["message"].as_str().unwrap_or_default().to_owned();
            log(&self.home, &format!("start: {message} ({})", self.boot["boot"]["reason"].as_str().unwrap_or_default()));
            self.tooltip(&format!("{}: {message}", portos_config::PRODUCT_NAME));
            // Said plainly, with a retry.
            self.open_setup(target, View::Boot);
        }
    }

    fn chosen(&mut self, from: u64, state: &Value) {
        self.new_page_state(from, state);
        // The settings window names the agent the droid is now.
        self.load_settings();
        // The droid came forward: bring the setup window that asked for it back in front.
        if self.setup_commands.is_current(from)
            && let Some(setup) = self.setup.as_ref().filter(|s| s.view == View::Setup)
        {
            setup.window.set_focus();
        }
    }

    fn handle(&mut self, event: Event<'_, User>, target: &EventLoopWindowTarget<User>, flow: &mut ControlFlow) {
        if self.quitting.is_some() && !matches!(event, Event::UserEvent(User::DroidClosed | User::RemoteQuit(_)) | Event::NewEvents(_)) {
            return;
        }
        if self.first_voice.is_none() && self.opens_window(&event) {
            if first_run::needs_provider(&self.home) {
                self.open_setup(target, View::Setup);
                return;
            }
            // The CLI may have set up a droid while the chooser was open.
            self.close_setup(false);
            self.first_voice = Some(portos::FirstVoice::ChatGpt);
            self.start();
        }
        match event {
            Event::NewEvents(StartCause::Init) => self.init(flow),
            Event::UserEvent(User::Tray(TrayIconEvent::Click {
                button: MouseButton::Left, button_state: MouseButtonState::Up, ..
            })) => self.show_droid(target),
            Event::UserEvent(User::Menu(e)) if e.id == *self.open.id() => self.show_droid(target),
            Event::UserEvent(User::Menu(e)) if e.id == *self.choose_item.id() => self.open_setup(target, View::Agents),
            Event::UserEvent(User::Menu(e)) if e.id == *self.settings_item.id() => self.open_settings(target, false),
            Event::UserEvent(User::Menu(e)) if e.id == *self.start_at_sign_in.id() => self.toggle_start_at_sign_in(),
            Event::UserEvent(User::Menu(e)) if e.id == *self.usage_item.id() => self.open_usage(target),
            Event::UserEvent(User::Menu(e)) if e.id == *self.timings_item.id() => self.open_timings(target),
            Event::UserEvent(User::TimingsCommand(id, body)) => self.timings_command(id, &body),
            Event::UserEvent(User::TimingsState(id, generation, state)) => self.timings_state(id, generation, &state),
            Event::UserEvent(User::Launch(instance::Request::Usage)) => self.open_usage(target),
            Event::UserEvent(User::Launch(instance::Request::Tasks)) => self.open_tasks(target),
            Event::UserEvent(User::TasksCommand(id, cmd)) => self.tasks_command(id, &cmd),
            Event::UserEvent(User::TasksState(id, generation, state)) => self.tasks_state(id, generation, &state),
            Event::UserEvent(User::UsageCommand(id, cmd)) => self.usage_command(id, &cmd, target),
            Event::UserEvent(User::UsageState(id, generation, state)) => self.usage_state(id, generation, &state),
            Event::UserEvent(User::Menu(e)) if e.id == *self.quit.id() => self.quit(flow),
            Event::UserEvent(User::Launch(instance::Request::Show)) => self.show_droid(target),
            Event::UserEvent(User::Launch(instance::Request::Setup)) => self.open_setup(target, View::Setup),
            Event::UserEvent(User::Launch(instance::Request::Choose)) => self.open_setup(target, View::Agents),
            Event::UserEvent(User::Launch(instance::Request::Settings)) => self.open_settings(target, false),
            Event::UserEvent(User::Launch(instance::Request::Screen)) => self.open_screen(target),
            Event::UserEvent(User::Launch(instance::Request::SignIn)) => {
                if let Some(autostart) = &self.autostart {
                    self.start_at_sign_in.set_checked(autostart.enabled());
                }
            }
            Event::UserEvent(User::Launch(instance::Request::Ping | instance::Request::Quit)) => {}
            Event::UserEvent(User::RemoteQuit(quit)) => self.remote_quit(flow, quit),
            Event::UserEvent(User::DroidClosed) => self.finish_quit(flow),
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) if self.quitting.is_some() => self.finish_quit(flow),
            Event::UserEvent(User::Stage(stage)) => self.set_boot(page::starting(stage)),
            Event::UserEvent(User::Ready(report)) => self.started(&report, target),
            Event::UserEvent(User::Chosen(from, state)) => self.chosen(from, &state),
            Event::UserEvent(User::ShowFailed(message)) => {
                log(&self.home, &format!("open droid: {message}"));
                self.tooltip(&format!("{}: {message}", portos_config::PRODUCT_NAME));
            }
            Event::UserEvent(User::PageCommand(from, body)) => self.page_command(from, &body, target),
            Event::UserEvent(User::PageState(from, state)) => self.new_page_state(from, &state),
            Event::UserEvent(User::Grok(update)) => self.grok_update(update),
            Event::UserEvent(User::SettingsCommand(id, body)) if self.settings.as_ref().is_some_and(|w| w.window.id() == id) => {
                self.settings_command(&body, target);
            }
            Event::UserEvent(User::SettingsState(state)) => self.settings_state(&state),
            Event::WindowEvent { event: WindowEvent::CloseRequested, window_id, .. } => self.close_window(window_id),
            _ => {}
        }
    }

    fn opens_window(&self, event: &Event<'_, User>) -> bool {
        match event {
            Event::UserEvent(User::Launch(request)) => {
                !matches!(request, instance::Request::SignIn | instance::Request::Ping | instance::Request::Quit)
            }
            Event::UserEvent(User::Menu(e)) => e.id != *self.quit.id() && e.id != *self.start_at_sign_in.id(),
            Event::UserEvent(User::Tray(TrayIconEvent::Click {
                button: MouseButton::Left, button_state: MouseButtonState::Up, ..
            })) => true,
            _ => false,
        }
    }

    fn close_window(&mut self, window_id: tao::window::WindowId) {
        if self.usage.as_ref().is_some_and(|s| s.window.id() == window_id) {
            self.usage = None;
        } else if self.tasks.as_ref().is_some_and(|s| s.window.id() == window_id) {
            self.tasks = None;
        } else if self.timings.as_ref().is_some_and(|s| s.window.id() == window_id) {
            self.timings = None;
        } else if self.settings.as_ref().is_some_and(|s| s.window.id() == window_id) {
            self.settings = None;
        } else if self.setup.as_ref().is_some_and(|s| s.window.id() == window_id) {
            self.close_setup(false);
        }
    }
}

#[cfg(test)]
mod quit_tests {
    use portos_testkit::{TestHome, skydive::FAKE_SECRETS};

    use super::*;

    #[test]
    fn quit_logs_only_the_reason_and_exits_with_an_unknown_outcome() {
        let th = TestHome::new();
        let problem = Problem::new("OUTCOME_UNKNOWN", "WIFEDIVE_SETUP_OUTCOME_UNKNOWN", FAKE_SECRETS.join(" "));
        assert_eq!(quit_flow(&th.home, Err(problem)), ControlFlow::ExitWithCode(6));
        let log = std::fs::read_to_string(th.home.logs_dir().join("tray.log")).unwrap();
        assert!(log.contains("WIFEDIVE_SETUP_OUTCOME_UNKNOWN"));
        assert!(FAKE_SECRETS.iter().all(|secret| !log.contains(secret)));
    }
}
