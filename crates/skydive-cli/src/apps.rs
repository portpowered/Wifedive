//! One Skydive surface, session and media journal shared across application tabs.
mod device;
mod input;
mod memory;
mod panel;
mod ring;
mod trace;
mod voice;
pub use ring::Target;
use trace::{AudioStats, Timings};
#[cfg(test)]
mod tests;

use super::{Ended, Failure, RunArgs, Session, connect, io_failure, sessions};
use device::Device;
use input::Action;
use memory::Memory;
use panel::Panel;
use serde_json::json;
use skydive::{Config, Frame, Stop};
use std::sync::mpsc;
use std::time::{Duration, Instant};
const W: u32 = 960;
const H: u32 = 640;
type Point = (u32, u32);

#[derive(Clone, Copy, clap::ValueEnum, PartialEq, Debug)]
pub enum Tab {
    #[value(alias = "ring")]
    RingCamera,
    Roborock,
    Lights,
    Piano,
    Clicker,
    #[value(alias = "blackboard")]
    Notes,
}
impl Tab {
    fn label(self) -> &'static str {
        match self {
            Self::RingCamera => "Ring camera",
            Self::Roborock => "Roborock",
            Self::Lights => "Lights",
            Self::Piano => "Piano",
            Self::Clicker => "Clicker",
            Self::Notes => "Notes",
        }
    }
}
pub fn validate(args: &RunArgs) -> Result<(), Failure> {
    let Some(tab) = args.application else { return Ok(()) };
    if args.record_voice && (args.simulate || !matches!(tab, Tab::RingCamera | Tab::Roborock)) {
        return Err(Failure::usage("--record-voice requires a live Ring or Roborock camera"));
    }
    if args.no_agent && args.effort.is_some() {
        return Err(Failure::usage("--thinking requires an agent"));
    }
    if (args.return_home || args.follow.is_some() || args.ring_macro.is_some() || !args.define_macro.is_empty()) && tab != Tab::RingCamera {
        return Err(Failure::usage("motion and sound macros require --application ring-camera"));
    }
    if args.follow.is_some() && args.seconds.is_none() && !args.view {
        return Err(Failure::usage("tracking needs --seconds or --view"));
    }
    if args.session.is_none() && !args.new {
        return Err(Failure::usage("--application needs --session-id NAME or --new"));
    }
    if args.view && !cfg!(feature = "viewer") {
        return Err(Failure::usage("--view requires the viewer build"));
    }
    if matches!(tab, Tab::RingCamera | Tab::Roborock | Tab::Lights) {
        if !args.simulate && args.endpoint_id.as_deref().is_none_or(|s| s.trim().is_empty()) {
            return Err(Failure::usage("device tabs need --endpoint-id or --simulate"));
        }
    } else if args.endpoint_id.is_some() || args.simulate {
        return Err(Failure::usage("only device tabs take an endpoint or --simulate"));
    }
    if args.test_server.is_some() && args.endpoint_id.is_some() {
        return Err(Failure::usage("test servers only accept simulated devices"));
    }
    Ok(())
}

fn camera_ready(device: &Device) -> bool {
    device.frame().is_some_and(|f| f.is_complete() && f.captured.elapsed() <= Duration::from_secs(2))
}

fn start_agent(
    args: &RunArgs,
    session: &mut Session,
    surface: skydive::Surface,
    tx: input::Input,
    has_audio: bool,
    samples: skydive::Samples,
) -> Result<Option<skydive::Call>, Failure> {
    Ok(if args.no_agent {
        None
    } else {
        let mut builder = Config::builder().surface(surface).input(tx);
        if has_audio {
            builder = builder.audio_in(samples);
        }
        Some(connect(
            args,
            builder,
            "Use the active panel and its bottom tabs. Save image stores the panel for Notes. Only operate devices or record when requested. \
            On Ring, a tap moves one step. For a smooth horizontal pan or sweep, click Sweep L 2s or Sweep R 2s once. \
            For a sustained hold, hold the matching arrow key for the requested duration, then release. STOP interrupts. \
            Watch for completion before another turn. Never repeat uncertain moves. Use Happy, Sad or Curious for expressions.",
            Some(session),
        )?)
    })
}
fn drain_audio(
    source: &mpsc::Receiver<skydive_rtc::AudioChunk>,
    mic: Option<&skydive::AudioIn>,
    memory: &mut Memory,
    stats: &mut AudioStats,
) -> Result<(), Failure> {
    for chunk in source.try_iter().take(100) {
        if let Some(mic) = mic {
            mic.push(&chunk.pcm);
        }
        stats.push(&chunk.pcm, chunk.received);
        if let Some(voice) = &mut memory.voice
            && let Err(e) = voice.push(&chunk.pcm, chunk.received)
        {
            eprintln!("Voice recording stopped: {e}");
            memory.voice = None;
        }
        if let Some(clip) = &mut memory.clip {
            clip.audio(&chunk.pcm, chunk.received).map_err(io_failure)?;
        }
    }
    Ok(())
}

fn show_notice(call: Option<&skydive::Call>, previous: &mut Option<skydive::StoreNotice>) {
    let current = call.and_then(skydive::Call::notice);
    if current != *previous {
        *previous = current;
        if let Some(n) = current {
            eprintln!("{}", sessions::notice_line(n));
        }
    }
}

fn publish(panel: &mut Panel, frames: &skydive::Frames) -> Result<(), Failure> {
    if let Some(clip) = &mut panel.memory.clip {
        clip.frame(&panel.pixels).map_err(io_failure)?;
    }
    if frames.wanted() {
        frames.push_seen(Frame::Rgba { width: W, height: H, stride: W as usize * 4, pixels: &panel.pixels }, Instant::now(), panel.moves);
    }
    Ok(())
}

fn apply_actions(panel: &mut Panel, rx: &mpsc::Receiver<Action>, timing: &Timings) -> Result<(), Failure> {
    for action in rx.try_iter().take(128) {
        let event = timing.action(&action);
        let t = Instant::now();
        let was_recording = panel.memory.clip.is_some();
        panel.action(action)?;
        if let Some(mut event) = event {
            event["client_action_us"] = json!(t.elapsed().as_micros());
            event["tab"] = json!(panel.tab().label());
            event["direction"] = json!(panel.pressed_direction().map(|d| ring::DIRECTIONS[d]));
            event["holding"] = json!(panel.head.holding());
            timing.event(|| event);
        }
        if was_recording != panel.memory.clip.is_some() {
            timing.write(json!({"recording":panel.memory.clip.is_some()}))?;
        }
    }
    Ok(())
}

fn settle(
    panel: &mut Panel,
    home: bool,
    audio: Option<&mpsc::Receiver<skydive_rtc::AudioChunk>>,
    stats: &mut AudioStats,
) -> Result<(), Failure> {
    let interrupted = panel.head.begin_finish(home);
    while panel.head.active() {
        let t = Instant::now();
        panel.head.tick(&mut panel.device, &panel.memory)?;
        if let Some(source) = audio {
            drain_audio(source, None, &mut panel.memory, stats)?;
        }
        if panel.memory.clip.is_some() {
            panel.draw();
            if let Some(clip) = &mut panel.memory.clip {
                clip.frame(&panel.pixels).map_err(io_failure)?;
            }
        }
        if panel.head.active() {
            std::thread::sleep(super::DRAW_EVERY.saturating_sub(t.elapsed()));
        }
    }
    if interrupted {
        return Err(Failure::failed("Ring macro interrupted before completion"));
    }
    Ok(())
}

fn announcement(panel: &mut Panel, timing: &Timings, i: usize, state: &str) -> Result<(), Failure> {
    let packets = if let Device::Ring(c) = &panel.device { c.rtc().outgoing_audio() } else { 0 };
    let event = ["initiate", "terminate"][i];
    eprintln!("Ring {event} {state} (RTC writer {packets} packets)");
    timing.write(json!({"ring_event":event,"state":state,"rtc_audio_out":packets}))
}

fn cue(panel: &mut Panel, timing: &Timings, i: usize) -> Result<bool, Failure> {
    let lib = &panel.memory.library;
    if lib.muted[i] || !ring::speaker::Lane::ready(&panel.device) {
        announcement(panel, timing, i, "skipped")?;
        return Ok(false);
    }
    let name = lib.cue(i).to_owned();
    announcement(panel, timing, i, "requested")?;
    let result = ring::book::validate_cue(&panel.memory, &name).and_then(|mut audio| {
        for sample in &mut audio.samples {
            *sample /= 2;
        }
        panel.head.speaker.play(&panel.device, &panel.memory, audio)
    });
    if let Err(e) = result {
        eprintln!("Ring announcement skipped: {}", e.0.message);
        announcement(panel, timing, i, "failed")?;
        return Ok(false);
    }
    announcement(panel, timing, i, "queued")?;
    Ok(true)
}

fn farewell(panel: &mut Panel, timing: &Timings) -> Result<(), Failure> {
    if !panel.head.started || !matches!(panel.device, Device::Ring(_)) {
        return Ok(());
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    if cue(panel, timing, 1)? {
        while panel.head.speaker.busy() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let failed = panel.head.speaker.failed() || panel.head.speaker.busy();
        announcement(panel, timing, 1, if failed { "failed" } else { "drained" })?;
    }
    Ok(())
}

#[derive(Default)]
struct Display {
    #[cfg(feature = "viewer")]
    latest: std::sync::Mutex<Vec<u8>>,
}
impl Display {
    #[cfg_attr(not(feature = "viewer"), allow(clippy::unused_self))]
    fn publish(&self, pixels: &[u8]) {
        #[cfg(not(feature = "viewer"))]
        let _ = pixels;
        #[cfg(feature = "viewer")]
        if let Ok(mut buffer) = self.latest.try_lock() {
            buffer.clear();
            buffer.extend_from_slice(pixels);
        }
    }
}
#[derive(Default)]
pub struct Progress {
    pub moves: u64,
    pub recording: Option<std::path::PathBuf>,
}
pub fn run(tab: Tab, args: &RunArgs, stop: &Stop, session: Option<&mut Session>, progress: &mut Progress) -> Result<Ended, Failure> {
    let (tx, rx) = mpsc::sync_channel(256);
    let tx = input::Input(tx, std::sync::Arc::default());
    #[cfg(feature = "viewer")]
    if args.view {
        let mut view = input::View::open(tx.clone())?;
        let display = Display::default();
        return std::thread::scope(|scope| {
            let handle = scope.spawn(|| operate(tab, args, stop, session, (tx.clone(), rx), Some(&display), progress));
            let mut latest = vec![0; (W * H * 4) as usize];
            let mut closed = Ok(());
            while !handle.is_finished() {
                if let Ok(mut next) = display.latest.try_lock()
                    && !next.is_empty()
                {
                    std::mem::swap(&mut latest, &mut *next);
                    next.clear();
                }
                match view.show(&latest, &tx) {
                    Ok(true) => {}
                    result => {
                        stop.stop();
                        closed = result.map(drop);
                        break;
                    }
                }
            }
            let result = handle.join().map_err(|_| Failure::failed("application loop stopped unexpectedly"))?;
            closed?;
            result
        });
    }
    operate(tab, args, stop, session, (tx, rx), None, progress)
}
fn operate(
    tab: Tab,
    args: &RunArgs,
    stop: &Stop,
    session: Option<&mut Session>,
    (tx, rx): (input::Input, mpsc::Receiver<Action>),
    display: Option<&Display>,
    progress: &mut Progress,
) -> Result<Ended, Failure> {
    let session = session.ok_or_else(|| Failure::usage("no session"))?;
    let memory = Memory::open(&session.dir).map_err(io_failure)?;
    let once = !args.no_record_voice
        && !args.no_agent
        && !args.simulate
        && matches!(tab, Tab::RingCamera | Tab::Roborock)
        && memory.dir.join(voice::NEXT).is_file();
    let timing = Timings::open(&memory, args.timings || args.record_voice || once)?;
    let result = run_session(tab, args, stop, session, (tx, rx), display, (memory, &timing, progress, once));
    match &result {
        Ok(end) => timing.event(|| json!({"run_end":end.reason,"moves":end.moves})),
        Err(e) => timing.error("run_end", e),
    }
    result
}

#[allow(clippy::too_many_lines)]
fn run_session(
    tab: Tab,
    args: &RunArgs,
    stop: &Stop,
    session: &mut Session,
    (tx, rx): (input::Input, mpsc::Receiver<Action>),
    display: Option<&Display>,
    (mut memory, timing, progress, once): (Memory, &Timings, &mut Progress, bool),
) -> Result<Ended, Failure> {
    let mut head = ring::Head::configure(args, &mut memory)?;
    head.trace = timing.clone();
    head.speaker.trace = timing.clone();
    let previous_clips = memory.board.clips.len();
    let device = Device::open(tab, args, &mut head)?;
    // A model may send its first key-down as soon as the call opens.
    // Do not present an empty panel, or defer a blind turn until video arrives.
    if !args.no_agent && matches!(device, Device::Ring(_)) {
        let waiting = Instant::now();
        while !camera_ready(&device) {
            if stop.is_stopped() {
                return Ok(Ended { recording: None, reason: "user_stop".into(), moves: 0, reaction_ms: None });
            }
            if waiting.elapsed() >= Duration::from_secs(20) {
                return Err(Failure::failed("camera video missing or stopped"));
            }
            std::thread::sleep(super::DRAW_EVERY);
        }
        timing.event(|| json!({"camera_ready_ms":waiting.elapsed().as_millis()}));
    }
    let audio = device.audio();
    if args.record_voice || once {
        if audio.is_none() {
            return Err(Failure::failed("camera audio unavailable for recording"));
        }
        let (track, path) = voice::Voice::open(&memory.dir, timing, once).map_err(io_failure)?;
        memory.voice = Some(track);
        progress.recording = Some(path);
    }
    let mut panel = Panel::new(memory, device, tab);
    panel.head = head;
    let (mic, samples) = skydive::audio_in(48000);
    let (surface, frames) = skydive::surface(skydive::Size::new(W, H));
    panel.draw();
    let call = start_agent(args, session, surface, tx.clone(), audio.is_some(), samples)?;
    if args.record {
        panel.memory.record().map_err(io_failure)?;
    }
    let mut snapshot = args.snapshot;
    if call.is_some() {
        timing.write(json!({"reasoning_effort":args.effort.map_or("xhigh",skydive::Effort::as_str)}))?;
    }
    let mut last = None;
    let mut reaction_ms = None;
    let mut notice = None;
    let mut audio_stats = AudioStats::default();
    let mut last_action = (0, Instant::now());
    let mut drawn = 0;
    let ready = Instant::now();
    let mut initiating = false;
    let mut loop_result = Ok(());
    while !stop.is_stopped() {
        let started = Instant::now();
        if let Some(source) = &audio {
            drain_audio(source, call.as_ref().map(|_| &mic), &mut panel.memory, &mut audio_stats)?;
        }
        if tx.1.swap(false, std::sync::atomic::Ordering::AcqRel) {
            timing.event(|| json!({"failure":"input_overflow"}));
            for _ in rx.try_iter().take(256) {}
            panel.action(Action::Cancel)?;
            panel.head.emergency();
        }
        if call.as_ref().is_some_and(skydive::Call::is_finished) {
            break;
        }
        if panel.pictures > 0 {
            if !panel.head.started {
                panel.head.started = true;
                if matches!(panel.device, Device::Ring(_)) {
                    initiating = cue(&mut panel, timing, 0)?;
                    panel.head.announcing = initiating;
                }
            }
            if initiating && (!panel.head.announcing || !panel.head.speaker.busy()) {
                let state = if !panel.head.announcing {
                    "cancelled"
                } else if panel.head.speaker.failed() {
                    "failed"
                } else {
                    "drained"
                };
                announcement(&mut panel, timing, 0, state)?;
                initiating = false;
                panel.head.announcing = false;
            }
        }
        apply_actions(&mut panel, &rx, timing)?;
        progress.moves = panel.moves;
        // A turn that begins during the startup cue must not lose most of
        // its hold while the speaker drains. Keep scripted macros serialized.
        if panel.pictures > 0 && (!initiating || panel.pressed_direction().is_some() || panel.head.holding()) {
            panel.gesture_tick();
            if let Err(e) = panel.head.tick(&mut panel.device, &panel.memory) {
                timing.error("controller", &e);
                if (args.view || call.is_some()) && args.ring_macro.is_none() && args.follow.is_none() {
                    panel.recover_controller(&e);
                } else {
                    loop_result = Err(e);
                    break;
                }
            }
        }
        let draw = Instant::now();
        panel.draw();
        drawn += 1;
        let render = draw.elapsed();
        if snapshot && (panel.pictures > 0 || !matches!(tab, Tab::RingCamera | Tab::Roborock)) {
            panel.snapshot(tab)?;
            snapshot = false;
        }
        publish(&mut panel, &frames)?;
        if let Some(screen) = display {
            screen.publish(&panel.pixels);
        }
        let status = call.as_ref().map_or_default(skydive::Call::status);
        show_notice(call.as_ref(), &mut notice);
        if last.is_none_or(|t: Instant| t.elapsed() >= Duration::from_secs(1)) || status.ended {
            reaction_ms = status.timing.reaction_ms.or(reaction_ms);
            if last_action.0 != status.actions {
                last_action = (status.actions, Instant::now());
            }
            panel.agent_status = audio_stats.feedback(&panel, call.is_some(), last_action.1.elapsed());
            timing.status(&status, render, &panel, &audio_stats, call.as_ref().map_or(0, skydive::Call::audio_packets_sent), mic.dropped());
            audio_stats.peak = 0;
            last = Some(Instant::now());
        }
        if panel.lost_video(ready.elapsed())
            || status.ended
            || (args.no_agent
                && !args.view
                && args.seconds.is_none()
                && ((!snapshot && !initiating && !panel.head.active() && (audio.is_none() || panel.head.started))
                    || (panel.pictures == 0 && ready.elapsed() > Duration::from_secs(20))))
        {
            break;
        }
        std::thread::sleep(super::DRAW_EVERY.saturating_sub(started.elapsed()));
    }
    drop(rx);
    let interrupted = panel.head.begin_finish(false);
    // Only record input during the run, never during shutdown or homing.
    panel.memory.voice = None;
    if initiating {
        announcement(&mut panel, timing, 0, "cancelled")?;
    }
    let sent = call.as_ref().map_or(0, skydive::Call::audio_packets_sent);
    if (args.timings || args.record_voice || once)
        && let Some(c) = &call
    {
        timing.write(json!({"transport_audio_packets":sent,"latency":c.latency_summary()}))?;
    }
    let report = call.map_or_default(skydive::Call::end);
    timing.event(|| {
        json!({"call_end":report.reason,"moves":panel.moves,"actions":report.actions,"pictures":report.frames_sent,
       "device_frames":panel.pictures,"audio_samples":audio_stats.samples,"mic_dropped":mic.dropped(),"frame_age_ms":panel.frame_age_ms()})
    });
    let home = args.return_home && loop_result.is_ok() && !panel.head.blocked;
    let result = settle(&mut panel, home, audio.as_ref(), &mut audio_stats);
    if let Err(e) = &result {
        timing.error("settle", e);
    }
    let audio_samples = audio_stats.samples;
    if result.is_ok() && loop_result.is_ok() {
        farewell(&mut panel, timing)?;
    }
    let recording = panel.memory.finish(previous_clips);
    if let Ok(Some(path)) = &recording {
        progress.recording = Some(path.clone());
    }
    eprintln!(
        "{}: {drawn} draws, {} device frames, {audio_samples} incoming audio samples, {sent} audio packets sent, {} dropped samples, {} agent actions, {} pictures sent",
        tab.label(),
        panel.pictures,
        mic.dropped(),
        report.actions,
        report.frames_sent
    );
    result?;
    loop_result?;
    let recording = recording.map_err(io_failure)?;
    if panel.head.blocked {
        return Err(device::failure(skydive_roborock::RobotError::OutcomeUnknown("Check the camera before moving again".into())));
    }
    if audio.is_some() && (panel.pictures == 0 || panel.lost_video(ready.elapsed())) {
        return Err(Failure::failed("camera video missing or stopped"));
    }
    if interrupted && args.ring_macro.is_some() {
        return Err(Failure::failed("Ring macro interrupted before completion"));
    }
    if snapshot {
        return Err(Failure::failed("no camera picture arrived to save"));
    }
    Ok(Ended { recording, reason: report.reason.unwrap_or_else(|| "user_stop".into()), moves: panel.moves, reaction_ms })
}
