//! Assemble the avatar, actor, window, and wake loop.

#[cfg(test)]
use super::TestHooks;
use super::{
    Actor, Arc, AvatarMode, AvatarRequest, AvatarServer, CallLink, CallView, Deadlines, Droid, Duration, Event, Frame, Line, Machine,
    Mutex, Paths, RpcError, Said, Settings, SharedWindow, Status, Voice, Window, call, error_codes, mpsc, typed, wake, wake_loop, watch,
};

impl Droid {
    /// Starts the avatar server, the window (when asked for), Codex and the
    /// wake loop. Only the avatar server must start: anything else that
    /// fails leaves the droid degraded, with the reason in its status.
    pub async fn start(settings: Settings, paths: Paths, detector: Option<Box<dyn wake::Detector>>) -> Result<Droid, RpcError> {
        Self::start_with(settings, paths, detector, Deadlines::default()).await
    }

    /// [`Droid::start`] with these deadlines for Codex.
    pub(crate) async fn start_with(
        settings: Settings,
        paths: Paths,
        detector: Option<Box<dyn wake::Detector>>,
        deadlines: Deadlines,
    ) -> Result<Droid, RpcError> {
        let stream = super::stream::factory(&settings, &paths, None, None);
        let external = super::external::factory(&settings, &paths, None, None);
        Self::launch(settings, paths, detector, deadlines, stream, external).await
    }

    pub(super) async fn launch(
        settings: Settings,
        paths: Paths,
        detector: Option<Box<dyn wake::Detector>>,
        deadlines: Deadlines,
        stream: Option<super::stream::Factory>,
        external: Option<super::external::Factory>,
    ) -> Result<Droid, RpcError> {
        let (requests_tx, requests) = mpsc::channel(32);
        let mut problems = Vec::new();
        let avatar = start_avatar(&settings, &paths, requests_tx, &mut problems).await?;
        let usage = avatar.usage();
        let url = avatar.url();
        let surfaces = avatar.surfaces();
        let window = open_window(&settings, &paths, url.clone());
        let (link, link_events) = call::link(&settings, &paths);
        // A signed-in Wifedive droid never waits for the account reader.
        let needs_setup = settings.needs_codex() && (link.is_none() || !paths.sign_in_home().join("auth.json").is_file());
        let (paused_tx, paused) = watch::channel(false);
        let (wake_tx, wakes) = mpsc::channel(4);
        #[cfg(test)]
        let hooks = TestHooks { heard: wake_tx.clone(), link_asked: link.as_ref().map(|l| Arc::clone(&l.asked)) };
        let wake_loop = wake_loop(&settings, detector, paused, wake_tx, &mut problems);

        let (status_tx, status) = watch::channel(Status::default());
        let (cmds_tx, cmds) = mpsc::channel(16);
        let launch = ActorLaunch {
            status: status_tx,
            paused: paused_tx,
            window: Arc::clone(&window),
            link,
            starting_click: deadlines.starting_click,
        };
        let mut actor = Actor::new(settings, avatar, problems, wake_loop, launch);
        actor.stream = stream;
        actor.external = external;
        if actor.external.is_some() && matches!(actor.settings.voice, Voice::Grok | Voice::Off) {
            actor.line.scope = Some(0);
        }
        if needs_setup {
            actor.starting = Some((1, None));
            actor.handle(Event::SetupNeeded("Starting Codex".into()));
        }
        let task = tokio::spawn(actor.run(paths, deadlines, cmds, requests, wakes, link_events));
        Ok(Droid {
            usage,
            cmds: cmds_tx,
            surfaces,
            status,
            url: Some(url),
            task,
            window,
            #[cfg(test)]
            hooks,
        })
    }
}

async fn start_avatar(
    settings: &Settings,
    paths: &Paths,
    requests_tx: mpsc::Sender<AvatarRequest>,
    problems: &mut Vec<String>,
) -> Result<AvatarServer, RpcError> {
    let emotes = settings.vrm.as_ref().and_then(|v| v.parent()).map(|d| d.join("emotes"));
    let character = match &paths.character {
        Ok(pack) => pack.clone(),
        Err(problem) => {
            eprintln!("agent: {problem}");
            problems.push(problem.clone());
            None
        }
    };
    AvatarServer::start(settings.avatar_port, settings.vrm.clone(), emotes, character, requests_tx)
        .await
        .map_err(|e| typed(error_codes::UNAVAILABLE, "AVATAR_SERVER_FAILED", format!("cannot start the avatar server: {e}")))
}

fn open_window(settings: &Settings, paths: &Paths, url: String) -> SharedWindow {
    let mut window = Window {
        program: paths.avatar_window.clone(),
        url,
        data: paths.avatar_data.clone(),
        wanted: settings.avatar == AvatarMode::Window,
        camera: settings.sees(),
        wifedive: settings.voice == Voice::Wifedive,
        call_wav: settings.call_wav.clone(),
        child: None,
    };
    // A window that does not open leaves the droid running: the tray's
    // `show-avatar` tries again.
    if let Err(e) = window.open() {
        eprintln!("agent: {}", e.message);
    }
    Arc::new(Mutex::new(window))
}

struct ActorLaunch {
    status: watch::Sender<Status>,
    paused: watch::Sender<bool>,
    window: SharedWindow,
    link: Option<CallLink>,
    starting_click: Duration,
}

impl Actor {
    fn new(
        settings: Settings,
        avatar: AvatarServer,
        problems: Vec<String>,
        wake_loop: Option<wake::WakeLoop>,
        launch: ActorLaunch,
    ) -> Self {
        let ActorLaunch { status, paused, window, link, starting_click } = launch;
        Self {
            machine: Machine::new(settings.session_idle).hang_up_when_quiet(settings.hang_up_when_quiet),
            frame: Frame::default(),
            settings,
            avatar,
            brain: None,
            stream: None,
            external: None,
            conversation: None,
            external_job: None,
            stream_task: None,
            usage_task: None,
            login_check: super::sign_in::LoginCheck::Automatic,
            login: None,
            failure: None,
            direct_warning: None,
            failed_at: None,
            call_up: false,
            call_connected: false,
            calls_pending: 0,
            realtime_evidence: None,
            data: None,
            said: 0,
            words: Said::default(),
            next_say: None,
            shown: 0,
            next_show: None,
            answer_in_call: None,
            opening: None,
            call_text: None,
            call_texts: 0,
            woken: 0,
            next_wake: None,
            problems,
            status,
            paused,
            wake_loop,
            tray: None,
            starting: None,
            held: Vec::new(),
            starting_click,
            starter: None,
            start_codex: None,
            window,
            link,
            call: CallView::default(),
            line: Line::default(),
        }
    }
}
