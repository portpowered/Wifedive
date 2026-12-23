//! W11b: what the worker's calls are made of, from the instance's settings: the recorded identity,
//! the sign-in, the transport, and the lanes. A call to the real server on Windows sees the
//! primary display (the real capture lane, wire Task 18) and acts on it (`SendInput`, wire Task
//! 19), each step asked of the display grant, with the session watch and the held-input file; a
//! call to a test server, or elsewhere, sees a still test picture and acts on a fake desktop
//! (`FakeSink`), so the CLI and process tests never inject real input.
//!
//! Nothing here reads or logs a token: the sign-in stays inside its `CredentialSource`.

mod sign_in;

use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex, PoisonError};

use portos_jsonrpc::RpcError;
use portos_skydive_input::coords::{DisplayRect, Mapper, ScreenPx};
use portos_skydive_input::edge::InputEpoch;
use portos_skydive_input::executor::EpochMaps;
use portos_skydive_input::executor::{FixedMap, MapSource};
use portos_skydive_input::fake::FakeSink;
use portos_skydive_transport::profile::Size;
use portos_skydive_transport::str0m_transport::Str0mConfig;
use portos_skydive_transport::{Profile, SkydiveError};

use crate::SkydiveConfig;
use crate::config::DisplayChoice;
use crate::edge::audio::AudioStart;
#[cfg(windows)]
use crate::edge::audio::SystemAudio;
use crate::edge::capture::avatar::Pids as AvatarPids;
use crate::edge::desktop::{DesktopStart, NoDesktop};
use crate::edge::hooks::{HookStart, NoHooks};
use crate::edge::input::{InputStart, SinkLane};
pub use crate::edge::overlay::FakeOverlay;
use crate::edge::overlay::OverlayThread;
use crate::edge::{MediaLane, MediaStart, StoreStart};
use crate::ledger_file::HeldFile;
use crate::session::{Refusal, SessionDeps};
use crate::worker::MakeDeps;
use sign_in::credentials;

/// An offscreen surface for synthetic calls or the native window already bound to the grant.
pub trait OverlayStart: Send {
    fn start(self: Box<Self>, screen: Size) -> std::io::Result<OverlayThread>;
}

impl OverlayStart for OverlayThread {
    fn start(self: Box<Self>, _: Size) -> std::io::Result<OverlayThread> {
        Ok(*self)
    }
}

/// The history number a new conversation gets.
const FIRST_HISTORY: u64 = 1;

/// The instance has not been started: there are no settings to call with.
pub(crate) const NOT_CONFIGURED: Refusal = Refusal {
    code: portos_jsonrpc::error_codes::UNAVAILABLE,
    reason: "SKYDIVE_NOT_CONFIGURED",
    message: "the wifedive instance has not started yet; try again in a moment",
};

/// The instance's data directory cannot be written (the write-and-delete check at the start of a
/// real-desktop call), so the held-input file could not be kept and the call is refused.
const DATA_DIR_UNWRITABLE: Refusal = Refusal {
    code: portos_jsonrpc::error_codes::UNAVAILABLE,
    reason: "DATA_DIR_UNWRITABLE",
    message: "the call was not started: the instance's data directory cannot be written, so held keys could not be released after a crash",
};

/// The screen cannot be captured: no display capture or H.264 encoder on this computer, or a
/// display the settings name that this version cannot pick.
const SCREEN_CAPTURE_UNAVAILABLE: Refusal = Refusal {
    code: portos_jsonrpc::error_codes::UNAVAILABLE,
    reason: "SCREEN_CAPTURE_UNAVAILABLE",
    message: "the screen cannot be captured on this computer; see the daemon's log for why",
};

/// `display` is `"off"` or not set: no display is granted, so no call is made (the engine's
/// `NoGrant`, worded for this instance; Wifedive CX B6).
const DISPLAY_OFF: Refusal = Refusal {
    code: portos_jsonrpc::error_codes::DENIED,
    reason: "DISPLAY_GRANT_REQUIRED",
    message: "no screen is granted to the wifedive instance: choose one in Droid settings (Screen and microphone) to make calls",
};

/// The settings the next call is made with: set when the instance starts.
pub type ConfigCell = Arc<Mutex<Option<SkydiveConfig>>>;

/// Makes each call's deps from the settings in `config` at the time the call starts.
pub fn make_deps(config: ConfigCell) -> MakeDeps {
    Box::new(move || {
        let snapshot = config.lock().unwrap_or_else(PoisonError::into_inner).clone();
        // The avatar's process as the droid last said, read again while the call runs.
        let cell = Arc::clone(&config);
        let pids: AvatarPids = Arc::new(move || {
            cell.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map_or_else(Vec::new, |c| c.own_processes.clone())
        });
        snapshot.map_or_else(|| Err(NOT_CONFIGURED.to_rpc_error()), |c| deps_for(&c, captures_screen(&c), pids))
    })
}

/// One call's deps.
///
/// # Errors
/// `SETUP` if the recorded identity does not load; the sign-in's own errors (`NO_CREDENTIALS`)
/// come at the POST.
/// `UNAVAILABLE`/`SCREEN_CAPTURE_UNAVAILABLE` if the screen cannot be captured.
pub fn session_deps(config: &SkydiveConfig) -> Result<SessionDeps, RpcError> {
    deps_with(config, captures_screen(config))
}

/// Whether the instance calls a test server (`endpoint`, loopback only) rather than the real one.
/// Such a call is the CLI tests' (they make real calls through the worker): it sees the still
/// picture and has no input hooks and no audio, so the tests never capture the screen of the computer they run
/// on, and nobody moving the mouse meanwhile interrupts their commands.
#[must_use]
pub const fn on_test_server(config: &SkydiveConfig) -> bool {
    config.endpoint.is_some()
}

/// Whether a call sees the real screen: a call to the real server on Windows.
fn captures_screen(config: &SkydiveConfig) -> bool {
    cfg!(windows) && !on_test_server(config)
}

/// The instance's settings checked as it starts, so a call that could never capture is refused
/// there rather than at every call: `display = "monitor:<name>"` on a real-server instance.
///
/// # Errors
/// `UNAVAILABLE`/`SCREEN_CAPTURE_UNAVAILABLE`.
pub fn check_display(config: &SkydiveConfig) -> Result<(), RpcError> {
    match config.display {
        DisplayChoice::Monitor(_) if captures_screen(config) => Err(named_display()),
        _ => Ok(()),
    }
}

/// A display chosen by name: none has a name yet (the capture side knows displays by handle), and
/// capturing another one than asked would show the wrong screen.
fn named_display() -> RpcError {
    tracing::warn!("skydive: a display chosen by name cannot be captured in this version; use the primary display");
    SCREEN_CAPTURE_UNAVAILABLE.to_rpc_error()
}

/// A call's deps, its video the real screen and its input the real desktop when `capture` says so.
fn deps_with(config: &SkydiveConfig, capture: bool) -> Result<SessionDeps, RpcError> {
    let own = config.own_processes.clone();
    deps_for(config, capture, Arc::new(move || own.clone()))
}

/// [`deps_with`], the droid's avatar process read from `avatar` while the call runs (its window's
/// tiles are left out of change detection).
fn deps_for(config: &SkydiveConfig, capture: bool, avatar: AvatarPids) -> Result<SessionDeps, RpcError> {
    if config.display == DisplayChoice::Off {
        return Err(DISPLAY_OFF.to_rpc_error());
    }
    let mut profile = Profile::macos_recorded().map_err(|e| e.to_rpc_error())?;
    let mut transport = Str0mConfig::from_profile(&profile);
    if let Some(endpoint) = &config.endpoint {
        // A test server on this computer (`SkydiveConfig` refuses any other): its candidates are
        // loopback, so this side offers loopback too.
        endpoint.clone_into(&mut profile.endpoint);
        transport.host = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    let credentials = credentials(config).map_err(|e| e.to_rpc_error())?;
    let (media, (input, desktop), overlay) = if capture {
        let maps = Arc::new(EpochMaps::new());
        let hint = Arc::new(portos_skydive_media::pace::InputHint::default());
        let media = real_media(config, maps.clone(), Arc::clone(&hint), avatar)?;
        let (input, overlay) = real_input(config, maps, hint)?;
        (media, input, Box::new(overlay) as Box<dyn OverlayStart>)
    } else {
        let (media, maps) = synthetic_media(profile.screen)?;
        (media, fake_input(config, maps), Box::<FakeOverlay>::default() as Box<dyn OverlayStart>)
    };
    let (init, store) = match config.data_dir.as_deref() {
        Some(dir) => crate::edge::store::history::for_call(dir, &profile, FIRST_HISTORY)?,
        None => (profile.first_run_init(FIRST_HISTORY), StoreStart::memory()),
    };
    Ok(SessionDeps {
        store,
        init,
        media,
        transport,
        profile,
        credentials,
        quiet: config.quiet_periods(),
        slow_action_threshold_ms: config.slow_action_threshold_ms,
        input,
        hooks: hooks(config),
        desktop,
        overlay: Some(overlay),
        audio: audio(config),
        output: crate::trace::Options {
            data_dir: config.data_dir.clone(),
            record: config.record,
            trace: config.trace,
            client: crate::build_info::json(),
        },
    })
}

type Input = (Box<dyn InputStart>, Box<dyn DesktopStart>);

/// The fake desktop: what the executor does is recorded and dropped; nothing watches the session.
fn fake_input(config: &SkydiveConfig, maps: Arc<dyn MapSource>) -> Input {
    let (sink, _log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    (Box::new(SinkLane { sink, maps, epoch: InputEpoch::new(), config: config.executor() }), Box::new(NoDesktop))
}

/// A call on the real desktop first writes and removes a file in the data directory: one that
/// cannot be written would leave a held key unreleased after a crash, so the call is refused.
///
/// # Errors
/// `UNAVAILABLE` / `DATA_DIR_UNWRITABLE`.
pub(crate) fn check_data_dir(config: &SkydiveConfig) -> Result<(), RpcError> {
    match config.data_dir.as_deref().map(crate::ledger_file::check_dir) {
        Some(Err(e)) => {
            tracing::warn!("skydive: the instance's data directory cannot be written ({:?}); the call is refused", e.kind());
            Err(DATA_DIR_UNWRITABLE.to_rpc_error())
        }
        _ => Ok(()),
    }
}

/// The held-input file of the instance, once it has started with a data directory.
pub(crate) fn held_file(config: &SkydiveConfig) -> Option<HeldFile> {
    config.data_dir.as_deref().map(HeldFile::in_dir)
}

/// The real desktop (wire Task 19): `SendInput` through the held-input file, each step asked of
/// the display grant (bound now to the chosen monitor, our own windows off limits), and the session
/// watch on the same grant.
///
/// # Errors
/// `DENIED` / `DISPLAY_GRANT_REQUIRED` when the granted monitor is not connected.
#[cfg(windows)]
fn real_input(
    config: &SkydiveConfig,
    maps: Arc<EpochMaps>,
    hint: Arc<portos_skydive_media::pace::InputHint>,
) -> Result<(Input, OverlayThread), RpcError> {
    use portos_skydive_input::SendInputSink;

    use crate::edge::hint::HintSink;

    use crate::edge::desktop::{CallFlags, OsDesktop};
    use crate::edge::grant::{GrantedMaps, OsProbe};
    use crate::ledger_file::LedgerSink;

    check_data_dir(config)?;
    let grant = call_grant(config, &crate::os::displays())?;
    let bounds = grant.display().ok_or_else(|| DISPLAY_OFF.to_rpc_error())?.bounds;
    let grant = Arc::new(Mutex::new(grant));
    let overlay = OverlayThread::start(bounds, maps.clone(), grant.clone()).map_err(|_| OVERLAY_UNAVAILABLE.to_rpc_error())?;
    grant.lock().unwrap_or_else(PoisonError::into_inner).add_own_window(overlay.hwnd);
    let flags = Arc::new(CallFlags::default());
    let maps = Arc::new(GrantedMaps::new(maps, Arc::clone(&grant), Box::new(OsProbe), Arc::clone(&flags)));
    let (epoch, cfg) = (InputEpoch::new(), config.executor());
    let input: Box<dyn InputStart> = match held_file(config) {
        Some(file) => {
            Box::new(SinkLane { sink: HintSink::new(vetoed(LedgerSink::new(SendInputSink::new(), file)), hint), maps, epoch, config: cfg })
        }
        None => Box::new(SinkLane { sink: HintSink::new(vetoed(SendInputSink::new()), hint), maps, epoch, config: cfg }),
    };
    Ok(((input, Box::new(OsDesktop { flags, grant, secure_wait: config.secure_wait() })), overlay))
}

pub(crate) const OVERLAY_UNAVAILABLE: Refusal = Refusal {
    code: portos_jsonrpc::error_codes::UNAVAILABLE,
    reason: "OVERLAY_UNAVAILABLE",
    message: "the call was not started: the ink overlay could not be created",
};

/// Built for tests (`test-util`), the real sink sits behind the test hook's veto (wire Task 23,
/// `edge::veto`), outside the held-input file, so a refused key reaches neither; off unless a test
/// installs it.
#[cfg(all(windows, feature = "test-util"))]
fn vetoed<S: portos_skydive_input::sink::InputSink>(sink: S) -> crate::edge::veto::VetoSink<S> {
    crate::edge::veto::VetoSink::new(sink)
}

/// A product build sends straight to the real sink.
#[cfg(all(windows, not(feature = "test-util")))]
const fn vetoed<S>(sink: S) -> S {
    sink
}

/// A call's display grant, bound to `displays`: the chosen monitor; the droid's windows and
/// processes off limits (from `start-call` or `say`), and always this worker's and the daemon's.
///
/// # Errors
/// `DENIED` / `DISPLAY_GRANT_REQUIRED` when the granted monitor is not in `displays`.
pub(crate) fn call_grant(
    config: &SkydiveConfig,
    displays: &[portos_computer_use::grant::DisplayInfo],
) -> Result<portos_computer_use::DisplayGrant, RpcError> {
    use portos_computer_use::grant::WindowId;
    let own = config.own_windows.iter().map(|w| WindowId(*w)).collect();
    let mut processes = config.own_processes.clone();
    processes.extend(worker_processes());
    let mut grant = portos_computer_use::DisplayGrant::new(config.display.clone()).with_own_windows(own).with_own_processes(processes);
    grant.bind(displays).map_err(|r| r.to_rpc_error())?;
    Ok(grant)
}

/// This worker and the daemon that started it.
fn worker_processes() -> Vec<u32> {
    let me = std::process::id();
    #[cfg(windows)]
    let parent = crate::os::parent_process();
    #[cfg(not(windows))]
    let parent: Option<u32> = None;
    std::iter::once(me).chain(parent).collect()
}

/// The real desktop is Windows only: `captures_screen` never asks for it here.
#[cfg(not(windows))]
fn real_input(
    _config: &SkydiveConfig,
    _maps: Arc<EpochMaps>,
    _hint: Arc<portos_skydive_media::pace::InputHint>,
) -> Result<(Input, OverlayThread), RpcError> {
    Err(SCREEN_CAPTURE_UNAVAILABLE.to_rpc_error())
}

/// Releases what a killed worker of this instance left held (`<data>/skydive-held.json`, the
/// release table's last row), as the instance starts and before its first call; returns how many
/// ups were sent. Only an instance whose calls act on the real desktop sends them.
#[must_use]
pub fn release_left_held(config: &SkydiveConfig) -> usize {
    match held_file(config) {
        Some(file) if captures_screen(config) => release_on_desktop(&file),
        _ => 0,
    }
}

#[cfg(windows)]
fn release_on_desktop(file: &HeldFile) -> usize {
    crate::ledger_file::release_stale(file, &mut portos_skydive_input::SendInputSink::new())
}

#[cfg(not(windows))]
fn release_on_desktop(_file: &HeldFile) -> usize {
    0
}

type Media = (Box<dyn MediaStart>, Arc<dyn MapSource>);

/// The still picture, the size of the recorded screen, and a fixed map onto a fake desktop of
/// that size.
fn synthetic_media(screen: portos_skydive_transport::profile::Size) -> Result<Media, RpcError> {
    let display = DisplayRect::new(0, 0, screen.width, screen.height, portos_skydive_media::BASE_DPI);
    let mapper = Mapper::new(display).ok_or_else(|| SkydiveError::Setup("the recorded screen is empty".into()).to_rpc_error())?;
    Ok((Box::new(MediaLane::synthetic(screen)), Arc::new(FixedMap(mapper))))
}

/// The real capture lane on the chosen display, its pipeline built now (so the call learns its
/// picture sizes), and the maps it fills with each display epoch's transforms.
#[cfg(windows)]
fn real_media(
    config: &SkydiveConfig,
    maps: Arc<EpochMaps>,
    hint: Arc<portos_skydive_media::pace::InputHint>,
    avatar: AvatarPids,
) -> Result<Box<dyn MediaStart>, RpcError> {
    use portos_skydive_media::MonitorChoice;

    use crate::edge::capture::VideoRates;
    use crate::edge::capture::avatar::{AvatarWatch, POLL, look};
    let DisplayChoice::Primary = config.display else { return Err(named_display()) };
    let started = std::time::Instant::now();
    let rates = VideoRates {
        context: config.context_bitrate(),
        inspect: config.inspect_bitrate(),
        pacing: config.pacing(),
        quality_vs_speed: config.encoder_quality_vs_speed,
        gpu_priority: config.video_gpu_priority,
        capture: config.video_capture,
    };
    // Without the watch nothing is masked: the call goes on as before.
    let watch = AvatarWatch::start(avatar, look, POLL)
        .inspect_err(|e| {
            tracing::warn!("skydive media: the avatar window cannot be followed ({:?}); its redraws count as changes", e.kind());
        })
        .ok();
    let lane = MediaLane::real(MonitorChoice::Primary, rates, maps, hint, watch).map_err(|e| capture_unavailable(&e))?;
    // Before the call's clock starts: the connect timings do not include it.
    tracing::info!("skydive media: screen capture ready in {} ms", started.elapsed().as_millis());
    Ok(Box::new(lane))
}

/// The real lane is Windows only: `captures_screen` never asks for it here.
#[cfg(not(windows))]
fn real_media(
    config: &SkydiveConfig,
    _maps: Arc<EpochMaps>,
    _hint: Arc<portos_skydive_media::pace::InputHint>,
    _avatar: AvatarPids,
) -> Result<Box<dyn MediaStart>, RpcError> {
    match config.display {
        DisplayChoice::Monitor(_) => Err(named_display()),
        DisplayChoice::Primary | DisplayChoice::Off => Err(SCREEN_CAPTURE_UNAVAILABLE.to_rpc_error()),
    }
}

/// The refusal for a pipeline that would not start; the daemon's log says why (the system's
/// message: no id, token or path in it).
fn capture_unavailable(e: &portos_skydive_media::MediaError) -> RpcError {
    tracing::warn!("skydive: the screen cannot be captured: {e}");
    SCREEN_CAPTURE_UNAVAILABLE.to_rpc_error()
}

/// What reports the user's own input. A call to a test server (`endpoint`, loopback only) has
/// none: the CLI tests make real calls through the worker, and global hooks would let anyone
/// moving the mouse during them interrupt their commands. A call to the real server has the
/// low-level hooks on Windows, and none elsewhere.
fn hooks(config: &SkydiveConfig) -> Box<dyn HookStart> {
    if on_test_server(config) {
        return Box::new(NoHooks);
    }
    #[cfg(windows)]
    return Box::new(crate::edge::hooks::WindowsHooks {
        hotkey: config.hotkey.as_deref().and_then(|text| portos_skydive_input::chord::shortcut(text).ok()),
        pointer_deadzone_px: config.pointer_deadzone_px,
        ..Default::default()
    });
    #[cfg(not(windows))]
    Box::new(NoHooks)
}

/// The microphone and speaker (wire Task 24b): the system's for the real server; none for a test
/// server on this computer, so a test call never opens a device or plays a sound.
fn audio(config: &SkydiveConfig) -> Option<Box<dyn AudioStart>> {
    if on_test_server(config) {
        return None;
    }
    #[cfg(windows)]
    return Some(Box::new(system_audio(config.microphone.as_deref())));
    // No audio lanes off Windows yet.
    #[cfg(not(windows))]
    None
}

/// The system's devices, with the microphone `microphone` names when one by that name is plugged
/// in; else (or with none named) the default communications microphone. The name is not logged:
/// it can carry a person's name.
#[cfg(windows)]
fn system_audio(microphone: Option<&str>) -> SystemAudio {
    let mut audio = SystemAudio::default();
    if let Some(name) = microphone {
        audio.microphone.endpoint = portos_skydive_audio::microphone_named(name);
        if audio.microphone.endpoint.is_none() {
            tracing::info!("skydive: the chosen microphone is not plugged in; the call uses the default one");
        }
    }
    audio
}

#[cfg(test)]
mod tests;
