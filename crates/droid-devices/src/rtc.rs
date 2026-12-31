//! The robot's camera over WebRTC, the way the real robot sends it: [`RtcCamera`] is the
//! controller's side (it offers, receives H.264 and Opus, and sends audio back), and
//! [`SimStreamer`] is the simulated robot's side (it answers and streams the simulator's camera).

use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use skydive_rtc::{MediaPacket, PacketPath, RtcError, RtcStats, Streamer, StreamerSession, UdpPath, Viewer, ViewerOptions, ViewerSession};

use crate::SAMPLE_RATE;
use crate::robot::{Camera, CameraFrame, RobotError, Speaker};
use crate::sim::LocalSim;

/// One Opus frame: 20 ms at 48 kHz.
const AUDIO_FRAME: usize = SAMPLE_RATE as usize / 50;
const AUDIO_FRAME_TIME: Duration = Duration::from_millis(20);
/// How long a thread waits before it looks at its stop flag again.
const POLL: Duration = Duration::from_millis(100);
/// The simulated camera's frame rate.
const SIM_FPS: u32 = 15;

/// The controller's side of a camera session: the newest decoded picture, the round trip, and a
/// paced audio lane to the robot's speaker.
pub struct RtcCamera {
    session: Arc<ViewerSession>,
    latest: Arc<Mutex<Option<(CameraFrame, u32)>>>,
    frames: Arc<AtomicU64>,
    sound: SyncSender<Vec<i16>>,
    playing: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl RtcCamera {
    /// Offers a session from a UDP socket on `host` and hands the offer to `answer`, which
    /// returns the robot's answer (the simulated robot's [`SimStreamer`], or Port OS).
    ///
    /// # Errors
    /// The socket, the offer, or the answer failed.
    pub fn open(host: IpAddr, answer: impl FnOnce(&str) -> Result<String, RobotError>) -> Result<RtcCamera, RobotError> {
        let path = UdpPath::bind(host).map_err(|e| RobotError::Unavailable(format!("camera socket: {e}")))?;
        Self::open_on(Box::new(path), answer)
    }

    /// [`RtcCamera::open`] on a packet path of the caller's (a TURN relay, say).
    ///
    /// # Errors
    /// The offer or the answer failed.
    pub fn open_on(path: Box<dyn PacketPath>, answer: impl FnOnce(&str) -> Result<String, RobotError>) -> Result<RtcCamera, RobotError> {
        Self::open_with_speaker(path, true, answer)
    }
    pub(crate) fn open_with_speaker(
        path: Box<dyn PacketPath>,
        speaker: bool,
        answer: impl FnOnce(&str) -> Result<String, RobotError>,
    ) -> Result<RtcCamera, RobotError> {
        let (viewer, offer) = Viewer::offer_with_speaker(path, ViewerOptions::default(), speaker).map_err(rtc)?;
        let answer_sdp = answer(&offer)?;
        let session = Arc::new(viewer.accept(&answer_sdp).map_err(rtc)?);
        let latest = Arc::new(Mutex::new(None));
        let frames = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let playing = Arc::new(AtomicBool::new(false));
        let (sound, sounds) = sync_channel::<Vec<i16>>(1);
        let mut threads = Vec::new();
        threads.push(spawn("skydive-camera-in", {
            let (rx, latest, frames, stop) = (session.frames(), Arc::clone(&latest), Arc::clone(&frames), Arc::clone(&stop));
            move || receive(&rx, &latest, &frames, &stop)
        })?);
        threads.push(spawn("skydive-speaker-out", {
            let (session, playing, stop) = (Arc::clone(&session), Arc::clone(&playing), Arc::clone(&stop));
            move || speak(&sounds, &session, &playing, &stop)
        })?);
        Ok(RtcCamera { session, latest, frames, sound, playing, stop, threads: Mutex::new(threads) })
    }

    /// Whether ICE and DTLS are up.
    #[must_use]
    pub fn connected(&self) -> bool {
        self.session.connected()
    }

    /// Pictures decoded so far.
    #[must_use]
    pub fn frames_received(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn stats(&self) -> RtcStats {
        self.session.stats()
    }

    /// Whether the robot's answer took the audio this side sends (its speaker).
    #[must_use]
    pub fn sends_audio(&self) -> bool {
        self.session.sends_audio()
    }

    /// For a caller with its own paced mixer, used instead of `Speaker::play`.
    #[must_use]
    pub fn send_mixed_frame(&self, pcm: &[i16; 960]) -> bool {
        self.session.try_audio(pcm)
    }

    /// Count frames accepted by the RTC writer.
    #[must_use]
    pub fn outgoing_audio(&self) -> u64 {
        self.session.outgoing_audio()
    }

    /// Whether a sound is still going out.
    #[must_use]
    pub fn playing(&self) -> bool {
        self.playing.load(Ordering::Acquire)
    }

    /// Sees every access unit and Opus packet as it arrived (for recording).
    pub fn on_packet(&self, f: impl FnMut(MediaPacket) + Send + 'static) {
        self.session.on_packet(f);
    }

    /// The newest picture and the camera's own (RTP, 90 kHz) time of it, which is even where the pictures come in bursts.
    #[must_use]
    pub fn latest_timed(&self) -> Option<(CameraFrame, u32)> {
        self.latest.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Asks the camera for a keyframe.
    pub fn request_keyframe(&self) {
        self.session.request_keyframe();
    }

    /// The robot's microphone: decoded 48 kHz mono audio. The first call takes it.
    #[must_use]
    pub fn microphone(&self) -> Receiver<skydive_rtc::AudioChunk> {
        self.session.audio()
    }

    /// Stops the threads and closes the session.
    pub fn close(&self) {
        self.stop.store(true, Ordering::Release);
        let threads = std::mem::take(&mut *self.threads.lock().unwrap_or_else(PoisonError::into_inner));
        for t in threads {
            if t.join().is_err() {
                tracing::error!("a camera thread panicked");
            }
        }
    }
}

impl Drop for RtcCamera {
    fn drop(&mut self) {
        self.close();
    }
}

impl Camera for RtcCamera {
    fn latest(&self) -> Option<CameraFrame> {
        self.latest_timed().map(|(frame, _)| frame)
    }
}

impl Speaker for RtcCamera {
    /// Queues the sound; it goes out in 20 ms frames at real-time pace.
    fn play(&self, pcm: &[i16]) -> Result<(), RobotError> {
        if self.playing() {
            return Err(RobotError::SoundBusy);
        }
        self.playing.store(true, Ordering::Release);
        match self.sound.try_send(pcm.to_vec()) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(RobotError::SoundBusy),
            Err(TrySendError::Disconnected(_)) => {
                self.playing.store(false, Ordering::Release);
                Err(RobotError::Unavailable("the camera session is closed".into()))
            }
        }
    }
}

fn receive(rx: &Receiver<skydive_rtc::VideoFrame>, latest: &Mutex<Option<(CameraFrame, u32)>>, frames: &AtomicU64, stop: &AtomicBool) {
    while !stop.load(Ordering::Acquire) {
        match rx.recv_timeout(POLL) {
            Ok(f) => {
                let frame = CameraFrame { rgba: Arc::new(f.rgba), width: f.width, height: f.height, captured: f.received };
                *latest.lock().unwrap_or_else(PoisonError::into_inner) = Some((frame, f.rtp_time));
                frames.fetch_add(1, Ordering::Relaxed);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn speak(sounds: &Receiver<Vec<i16>>, session: &ViewerSession, playing: &AtomicBool, stop: &AtomicBool) {
    while !stop.load(Ordering::Acquire) {
        let pcm = match sounds.recv_timeout(POLL) {
            Ok(pcm) => pcm,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let start = Instant::now();
        for (i, chunk) in pcm.chunks(AUDIO_FRAME).enumerate() {
            if stop.load(Ordering::Acquire) {
                break;
            }
            let mut frame = chunk.to_vec();
            frame.resize(AUDIO_FRAME, 0);
            session.send_audio(&frame);
            // Real-time pacing of the outgoing audio (not a wait for state).
            let due = start + AUDIO_FRAME_TIME * u32::try_from(i + 1).unwrap_or(u32::MAX);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
        }
        playing.store(false, Ordering::Release);
    }
}

/// The simulated robot's side of a camera session: streams [`LocalSim`]'s camera at 15 fps and
/// counts the audio the controller sends to its speaker.
pub struct SimStreamer {
    session: Arc<StreamerSession>,
    heard: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl SimStreamer {
    /// Answers `offer` from a loopback socket and starts streaming `sim`'s camera.
    ///
    /// # Errors
    /// The socket or the SDP failed.
    pub fn answer(sim: Arc<LocalSim>, offer: &str) -> Result<(SimStreamer, String), RobotError> {
        let path = UdpPath::bind(IpAddr::V4(Ipv4Addr::LOCALHOST)).map_err(|e| RobotError::Unavailable(format!("sim socket: {e}")))?;
        let (session, answer) = Streamer::answer(Box::new(path), offer).map_err(rtc)?;
        let session = Arc::new(session);
        let heard = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let feed = spawn("skydive-sim-stream", {
            let (session, stop) = (Arc::clone(&session), Arc::clone(&stop));
            move || stream(&sim, &session, &stop)
        })?;
        let listen = spawn("skydive-sim-speaker", {
            let (rx, heard, stop) = (session.audio(), Arc::clone(&heard), Arc::clone(&stop));
            move || {
                while !stop.load(Ordering::Acquire) {
                    match rx.recv_timeout(POLL) {
                        Ok(chunk) => {
                            heard.fetch_add(u64::try_from(chunk.pcm.len()).unwrap_or(0), Ordering::Relaxed);
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
            }
        })?;
        Ok((SimStreamer { session, heard, stop, threads: vec![feed, listen] }, answer))
    }

    /// Has the robot's microphone hear a steady tone from now on (440 Hz).
    ///
    /// # Errors
    /// The thread could not be started.
    pub fn hear_a_tone(&mut self) -> Result<(), RobotError> {
        let (session, stop) = (Arc::clone(&self.session), Arc::clone(&self.stop));
        self.threads.push(spawn("skydive-sim-mic", move || {
            // 440 Hz: 11 whole waves in 1200 samples.
            #[allow(clippy::cast_possible_truncation)]
            let wave: Vec<i16> =
                (0..1200_i32).map(|i| (f64::from(i) * 11.0 / 1200.0 * std::f64::consts::TAU).sin() * 8000.0).map(|s| s as i16).collect();
            let mut samples = wave.iter().copied().cycle();
            let mut next = Instant::now();
            while !stop.load(Ordering::Acquire) {
                session.push_audio(&samples.by_ref().take(AUDIO_FRAME).collect::<Vec<_>>());
                // Real-time pacing (not a wait for state).
                next = (next + AUDIO_FRAME_TIME).max(Instant::now());
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
        })?);
        Ok(())
    }

    /// Samples of audio the robot's speaker received.
    #[must_use]
    pub fn heard_samples(&self) -> u64 {
        self.heard.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn connected(&self) -> bool {
        self.session.connected()
    }
}

impl Drop for SimStreamer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for t in self.threads.drain(..) {
            if t.join().is_err() {
                tracing::error!("a simulated camera thread panicked");
            }
        }
    }
}

fn stream(sim: &LocalSim, session: &StreamerSession, stop: &AtomicBool) {
    let every = Duration::from_secs(1) / SIM_FPS;
    let mut next = Instant::now();
    let mut last: Option<Instant> = None;
    while !stop.load(Ordering::Acquire) {
        if let Some(frame) = sim.latest()
            && last != Some(frame.captured)
            && frame.is_complete()
        {
            session.push_frame(&frame.rgba, frame.width, frame.height);
            last = Some(frame.captured);
        }
        // Frame pacing (not a wait for state).
        next += every;
        let now = Instant::now();
        if next < now {
            next = now;
        }
        std::thread::sleep(next - now);
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Result<JoinHandle<()>, RobotError> {
    std::thread::Builder::new().name(name.into()).spawn(f).map_err(|e: io::Error| RobotError::Unavailable(format!("thread: {e}")))
}

fn rtc(e: RtcError) -> RobotError {
    RobotError::Unavailable(format!("camera: {e}"))
}

/// The simulated robot wired as the real one will be: moves straight to the simulator, the
/// camera and the speaker over a loopback WebRTC session with [`SimStreamer`].
pub struct SimRig {
    pub sim: Arc<LocalSim>,
    pub camera: Arc<RtcCamera>,
    streamer: Arc<Mutex<Option<SimStreamer>>>,
    stationary: bool,
}

impl SimRig {
    /// Starts the simulator and connects its camera.
    ///
    /// # Errors
    /// The camera session could not be set up.
    pub fn start(world: crate::World, bounds: crate::Bounds) -> Result<SimRig, RobotError> {
        SimRig::open(world, bounds, false)
    }

    /// Starts the simulator and connects its camera, as a stationary run: the panel's robot
    /// refuses every move and its speaker every sound ([`RobotError::Stationary`]), as
    /// [`PortOsRig::start_stationary`](crate::portos::PortOsRig::start_stationary) does.
    ///
    /// # Errors
    /// The camera session could not be set up.
    pub fn start_stationary(world: crate::World, bounds: crate::Bounds) -> Result<SimRig, RobotError> {
        SimRig::open(world, bounds, true)
    }

    fn open(world: crate::World, bounds: crate::Bounds, stationary: bool) -> Result<SimRig, RobotError> {
        let sim = LocalSim::start(world, bounds);
        let streamer = Arc::new(Mutex::new(None));
        let camera = RtcCamera::open(IpAddr::V4(Ipv4Addr::LOCALHOST), |offer| {
            let (s, answer) = SimStreamer::answer(Arc::clone(&sim), offer)?;
            *streamer.lock().unwrap_or_else(PoisonError::into_inner) = Some(s);
            Ok(answer)
        })?;
        Ok(SimRig { sim, camera: Arc::new(camera), streamer, stationary })
    }

    /// Whether this rig is a stationary run's ([`SimRig::start_stationary`]).
    #[must_use]
    pub fn stationary(&self) -> bool {
        self.stationary
    }

    /// The robot, camera and speaker for the panel; in a stationary rig a
    /// [`StationaryRobot`](crate::StationaryRobot) and a [`SilentSpeaker`](crate::SilentSpeaker).
    #[must_use]
    pub fn parts(&self) -> crate::Parts {
        if self.stationary {
            return crate::Parts {
                robot: Arc::new(crate::StationaryRobot::new(crate::Robot::bounds(self.sim.as_ref()))),
                camera: Arc::clone(&self.camera) as Arc<dyn Camera>,
                speaker: Arc::new(crate::SilentSpeaker),
            };
        }
        crate::Parts {
            robot: Arc::clone(&self.sim) as Arc<dyn crate::Robot>,
            camera: Arc::clone(&self.camera) as Arc<dyn Camera>,
            speaker: Arc::new(SimSpeaker { sim: Arc::clone(&self.sim), camera: Arc::clone(&self.camera) }),
        }
    }

    /// Samples of audio the simulated robot's speaker received over the session.
    #[must_use]
    pub fn heard_samples(&self) -> u64 {
        self.streamer.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map_or(0, SimStreamer::heard_samples)
    }

    /// Closes the camera session and stops the simulator.
    pub fn stop(&self) {
        self.camera.close();
        drop(self.streamer.lock().unwrap_or_else(PoisonError::into_inner).take());
        self.sim.shutdown();
    }
}

impl Drop for SimRig {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The simulator keeps the robot's rule (one sound at a time); the sound itself goes over the
/// camera session.
struct SimSpeaker {
    sim: Arc<LocalSim>,
    camera: Arc<RtcCamera>,
}

impl Speaker for SimSpeaker {
    fn play(&self, pcm: &[i16]) -> Result<(), RobotError> {
        self.sim.play(pcm)?;
        match self.camera.play(pcm) {
            Ok(()) | Err(RobotError::SoundBusy) => Ok(()),
            Err(e) => Err(e),
        }
    }
}
