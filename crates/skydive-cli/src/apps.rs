//! One Skydive surface, session and media journal shared across application tabs.
mod device;
mod input;
mod memory;
mod panel;
mod ring;
pub use ring::Target;
#[cfg(test)]
mod tests;

use super::{Ended, Failure, RunArgs, Session, connect, io_failure, sessions};
use device::Device;
use input::Action;
use memory::Memory;
use panel::Panel;
use serde_json::json;
use skydive::{Config, Frame, Stop};
use std::fs::File;
use std::io::Write;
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

struct Timings(Option<File>, Instant);
impl Timings {
    fn open(memory: &Memory, enabled: bool) -> Result<Self, Failure> {
        let file = if enabled {
            Some(File::options().append(true).create(true).open(memory.dir.join("timings.jsonl")).map_err(io_failure)?)
        } else {
            None
        };
        let mut timing = Self(file, Instant::now());
        timing.write(json!({"run_start":sessions::rfc3339(sessions::wall_now())}))?;
        Ok(timing)
    }

    fn write(&mut self, mut value: serde_json::Value) -> Result<(), Failure> {
        if let Some(f) = &mut self.0 {
            value["elapsed_ms"] = json!(self.1.elapsed().as_millis());
            writeln!(f, "{value}").map_err(io_failure)?;
        }
        Ok(())
    }
    fn status(&mut self, status: &skydive::Status, render: Duration) -> Result<(), Failure> {
        let t = status.timing;
        self.write(json!({"network_ms":t.network_ms,"server_inference_estimate_ms":t.model_ms,
            "client_render_us":render.as_micros(),"action_ms":t.action_ms,"reaction_ms":t.reaction_ms,"samples":t.samples,"actions":status.actions}))
    }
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
            "Use the visible controls. Tabs are along the bottom. Save image stores the panel for Notes. Only operate devices or record when requested.",
            Some(session),
        )?)
    })
}
fn drain_audio(
    source: &mpsc::Receiver<skydive_rtc::AudioChunk>,
    mic: Option<&skydive::AudioIn>,
    memory: &mut Memory,
) -> Result<usize, Failure> {
    let mut count = 0;
    for chunk in source.try_iter().take(100) {
        if let Some(mic) = mic {
            mic.push(&chunk.pcm);
        }
        count += chunk.pcm.len();
        if let Some(clip) = &mut memory.clip {
            clip.audio(&chunk.pcm, chunk.received).map_err(io_failure)?;
        }
    }
    Ok(count)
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

fn apply_actions(panel: &mut Panel, rx: &mpsc::Receiver<Action>, timing: &mut Timings) -> Result<(), Failure> {
    for action in rx.try_iter().take(128) {
        let t = Instant::now();
        let was_recording = panel.memory.clip.is_some();
        panel.action(action)?;
        timing.write(json!({"client_action_us":t.elapsed().as_micros()}))?;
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
    samples: &mut usize,
) -> Result<(), Failure> {
    let interrupted = panel.head.begin_finish(home);
    while panel.head.active() {
        let t = Instant::now();
        panel.head.tick(&mut panel.device, &panel.memory)?;
        if let Some(source) = audio {
            *samples += drain_audio(source, None, &mut panel.memory)?;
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

fn announcement(panel: &mut Panel, timing: &mut Timings, i: usize, state: &str) -> Result<(), Failure> {
    let packets = if let Device::Ring(c) = &panel.device { c.rtc().outgoing_audio() } else { 0 };
    let event = ["initiate", "terminate"][i];
    eprintln!("Ring {event} {state} (RTC writer {packets} packets)");
    timing.write(json!({"ring_event":event,"state":state,"rtc_audio_out":packets}))
}

fn cue(panel: &mut Panel, timing: &mut Timings, i: usize) -> Result<bool, Failure> {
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

fn farewell(panel: &mut Panel, timing: &mut Timings) -> Result<(), Failure> {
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
pub fn run(tab: Tab, args: &RunArgs, stop: &Stop, session: Option<&mut Session>) -> Result<Ended, Failure> {
    let (tx, rx) = mpsc::sync_channel(256);
    let tx = input::Input(tx, std::sync::Arc::default());
    #[cfg(feature = "viewer")]
    if args.view {
        let mut view = input::View::open(tx.clone())?;
        let display = Display::default();
        return std::thread::scope(|scope| {
            let handle = scope.spawn(|| operate(tab, args, stop, session, (tx.clone(), rx), Some(&display)));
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
    operate(tab, args, stop, session, (tx, rx), None)
}
#[allow(clippy::too_many_lines)]
fn operate(
    tab: Tab,
    args: &RunArgs,
    stop: &Stop,
    session: Option<&mut Session>,
    (tx, rx): (input::Input, mpsc::Receiver<Action>),
    display: Option<&Display>,
) -> Result<Ended, Failure> {
    let session = session.ok_or_else(|| Failure::usage("no session"))?;
    let mut memory = Memory::open(&session.dir).map_err(io_failure)?;
    let mut head = ring::Head::configure(args, &mut memory)?;
    let mut timing = Timings::open(&memory, args.timings)?;
    let previous_clips = memory.board.clips.len();
    let device = Device::open(tab, args, &mut head)?;
    let audio = device.audio();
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
    let mut audio_samples = 0usize;
    let mut drawn = 0;
    let ready = Instant::now();
    let mut initiating = false;
    let mut loop_result = Ok(());
    while !stop.is_stopped() {
        let started = Instant::now();
        if let Some(source) = &audio {
            audio_samples += drain_audio(source, call.as_ref().map(|_| &mic), &mut panel.memory)?;
        }
        if tx.1.swap(false, std::sync::atomic::Ordering::AcqRel) {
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
                    initiating = cue(&mut panel, &mut timing, 0)?;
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
                announcement(&mut panel, &mut timing, 0, state)?;
                initiating = false;
                panel.head.announcing = false;
            }
        }
        apply_actions(&mut panel, &rx, &mut timing)?;
        if panel.pictures > 0 && !initiating {
            panel.gesture_tick();
            if let Err(e) = panel.head.tick(&mut panel.device, &panel.memory) {
                if args.ring_macro.is_none() && e.0.code == portos_jsonrpc::error_codes::INVALID_PARAMS {
                    panel.head.stop();
                    panel.message = e.0.message;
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
            timing.status(&status, render)?;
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
    if initiating {
        announcement(&mut panel, &mut timing, 0, "cancelled")?;
    }
    let sent = call.as_ref().map_or(0, skydive::Call::audio_packets_sent);
    if args.timings
        && let Some(c) = &call
    {
        timing.write(json!({"transport_audio_packets":sent,"latency":c.latency_summary()}))?;
    }
    let report = call.map_or_default(skydive::Call::end);
    let result = settle(&mut panel, args.return_home && loop_result.is_ok(), audio.as_ref(), &mut audio_samples);
    if result.is_ok() && loop_result.is_ok() {
        farewell(&mut panel, &mut timing)?;
    }
    let recording = panel.memory.finish(previous_clips);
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
