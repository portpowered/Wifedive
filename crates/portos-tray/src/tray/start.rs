//! The tray's start: one per home (a later launch hands its request to the
//! running tray), its menu, and the event loop.

use std::thread::{self, JoinHandle};

use portos_tray::portos::{self, BoundedCli, Output, Portos, SetupStop};

use super::{
    Agents, Arc, Autostart, CancellationToken, CheckMenuItem, Cli, ControlFlow, Duration, EventLoopBuilder, Home, Instant, Menu, MenuEvent,
    MenuItem, Mutex, PredefinedMenuItem, Proxy, SetupCommands, Stage, Tray, TrayIconEvent, User, View, autostart, first_run, instance,
    page,
};

// A CLI may have provisioned a standalone droid without opening setup.
// Let an explicit settings request through. Keep setup unfinished so a
// normal tray launch still guides an unsigned owner through sign-in.
fn launch_setup(home: &Home, request: instance::Request) -> bool {
    matches!(request, instance::Request::Setup | instance::Request::Choose)
        || (first_run::needs_setup(home)
            && !(request == instance::Request::Show && first_run::grok_ready(home))
            && !(request == instance::Request::Settings && first_run::droid_config(home).as_ref().is_some_and(first_run::grok_selected)))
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
    let Some(owner) = listen(&rt, &home, &proxy, &stop, request)? else { return Ok(()) };

    let p = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |e| p.send(User::Tray(e))));
    let p = proxy.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |e| p.send(User::Menu(e)))));

    let open_setup_now = launch_setup(&home, request);
    let mut tray = make_tray(home, cli, proxy, stop, rt.handle().clone())?;
    if request == instance::Request::Show && !open_setup_now && first_run::grok_ready(&tray.home) {
        tray.show_when_ready = Some("show-avatar");
    }
    let mut open_usage = request == instance::Request::Usage && !open_setup_now;
    let mut open_tasks = request == instance::Request::Tasks && !open_setup_now;
    let mut first = open_setup_now;
    // Droid settings asked for, at the screen section or not (a first run's setup comes first).
    let mut open_settings_now = match request {
        instance::Request::Settings | instance::Request::Screen if !open_setup_now => Some(request == instance::Request::Screen),
        _ => None,
    };
    event_loop.run(move |event, target, flow| {
        // The runtime serves the endpoint; the owner keeps the tray's lock.
        let _keep = (&rt, &owner);
        if first {
            first = false;
            // A first run's setup comes first; otherwise what was asked.
            let view = if request == instance::Request::Choose && !first_run::needs_setup(&tray.home) { View::Agents } else { View::Setup };
            tray.open_setup(target, view);
        }
        if std::mem::take(&mut open_usage) {
            tray.open_usage(target);
        }
        if std::mem::take(&mut open_tasks) {
            tray.open_tasks(target);
        }
        if let Some(screen) = open_settings_now.take() {
            tray.open_settings(target, screen);
        }
        tray.handle(event, target, flow);
        if !matches!(flow, ControlFlow::ExitWithCode(_)) {
            *flow = tray.quitting.map_or(ControlFlow::Wait, ControlFlow::WaitUntil);
        }
    })
}

fn make_tray(home: Home, cli: Cli, proxy: Proxy, stop: CancellationToken, runtime: tokio::runtime::Handle) -> Result<Tray, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let autostart = autostart::for_this_system(&exe, cli.home_arg.as_deref());
    let open = MenuItem::new("Open droid", true, None);
    let choose_item = MenuItem::new("Choose agent...", true, None);
    let usage_item = MenuItem::new("Usage…", true, None);
    let timings_item = MenuItem::new("Call timings…", true, None);
    let settings_item = MenuItem::new("Droid settings...", true, None);
    let start_at_sign_in =
        CheckMenuItem::new("Start at sign-in", autostart.is_some(), autostart.as_ref().is_some_and(Autostart::enabled), None);
    let quit = MenuItem::new("Quit", true, None);
    // Setup is what Choose agent does, and the screen a call may see is in Droid settings.
    let menu = Menu::new();
    menu.append_items(&[
        &open,
        &choose_item,
        &settings_item,
        &usage_item,
        &timings_item,
        &PredefinedMenuItem::separator(),
        &start_at_sign_in,
        &PredefinedMenuItem::separator(),
        &quit,
    ])
    .map_err(|e| e.to_string())?;
    let agents = Arc::new(Agents::beside(&cli.exe));
    let timings_cache = Arc::new(portos_tray::timings::Cache::new(portos_tray::timings::cache_dir(&home)));

    let p = proxy.clone();
    let setup_stop = SetupStop::default();
    let bounded = BoundedCli::new(cli.clone(), setup_stop.clone()).map_err(|e| e.to_string())?;
    let setup_commands = SetupCommands::start(bounded, home.clone(), setup_stop, move |from, state| p.send(User::PageState(from, state)))
        .map_err(|e| e.to_string())?;
    Ok(Tray {
        first_voice: (!first_run::needs_provider(&home)).then_some(portos::FirstVoice::ChatGpt),
        home,
        cli,
        proxy,
        stop,
        autostart,
        menu,
        open,
        choose_item,
        settings_item,
        usage_item,
        timings_item,
        usage: None,
        tasks: None,
        timings: None,
        timings_cache,
        runtime,
        start_at_sign_in,
        quit,
        icon: None,
        setup: None,
        settings: None,
        grok_jobs: super::grok::Jobs::default(),
        agents,
        boot: page::starting(Stage::Daemon),
        ready: false,
        show_when_ready: None,
        setup_commands,
        quitting: None,
        started: Instant::now(),
    })
}

/// The tray startup handler, including install and update pings after reporting readiness.
pub(super) fn spawn_startup(
    cli: impl Portos + Send + 'static,
    home: Home,
    voice: portos::FirstVoice,
    provision: impl FnOnce() -> std::io::Result<Output> + Send + 'static,
    send: impl Fn(User) + Send + 'static,
    mut wait_for_wifedive: impl FnMut() -> bool + Send + 'static,
) -> JoinHandle<()> {
    thread::spawn(move || {
        portos_tray::usage::start(
            &cli,
            &home,
            env!("CARGO_PKG_VERSION"),
            &mut |stage| send(User::Stage(stage)),
            |stage| portos::ensure_for_voice(&cli, Duration::from_millis(250), stage, provision, voice),
            |report| send(User::Ready(report)),
            &mut wait_for_wifedive,
        );
    })
}

/// Late instances can become ready for half an hour after the tray starts.
pub(super) fn ping_wait(stop: CancellationToken) -> impl FnMut() -> bool {
    let until = Instant::now() + Duration::from_mins(30);
    move || {
        let next = (Instant::now() + Duration::from_secs(2)).min(until);
        while !stop.is_cancelled() && Instant::now() < next {
            thread::park_timeout(next.saturating_duration_since(Instant::now()));
        }
        !stop.is_cancelled() && Instant::now() < until
    }
}

#[cfg(test)]
mod tests;

/// Listens for later launches, holding the tray's lock. `None` when another tray holds it (started
/// at the same moment, so it may not have listened yet) and has taken `request`.
fn listen(
    rt: &tokio::runtime::Runtime,
    home: &Home,
    proxy: &Proxy,
    stop: &CancellationToken,
    request: instance::Request,
) -> Result<Option<instance::Owner>, String> {
    let _in_runtime = rt.enter();
    let p = proxy.clone();
    let on_request = move |launch| match launch {
        instance::Launch::Action(request) => p.send(User::Launch(request)),
        instance::Launch::Quit(reply) => p.send(User::RemoteQuit(reply)),
    };
    match instance::listen(home, on_request, stop.clone()) {
        Ok(owner) => Ok(Some(owner)),
        Err(e)
            if e.kind() == std::io::ErrorKind::AddrInUse
                && rt.block_on(instance::hand_over(home, request, Duration::from_secs(10))).unwrap_or(false) =>
        {
            Ok(None)
        }
        Err(e) => Err(format!("cannot listen for later launches: {e}")),
    }
}
