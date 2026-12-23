//! W8: the synthetic video lane against the fake Skydive server. Every frame the server receives
//! carries, in its STIME SEI, the NTP time of the capture mark the loop hands the core for that
//! frame (I8); an inspect request makes the next frame an IDR and is answered with `InspectSent`;
//! a full link drops frames without blocking the lane.
//!
//! The test thread plays the session's pump (it tells the lane when the transport is up) and its
//! loop (it drains the capture ring as `run_loop::drain` does; `run_loop::drain`'s own test checks
//! that a capture item reaches the core's `Input` unchanged). The I8 test runs the lane on a
//! `ManualClock` the test moves one frame at a time, as fast as the loopback link carries them.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use portos_skydive_core::bounded::BumpArena;
use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::{Epoch, IdStr};
use portos_skydive_core::input::{CaptureMark, InputKind};
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::time::{MonoTime, NtpMs};
use portos_skydive_session::clock::SessionClock;
use portos_skydive_session::edge::{
    EffectSink, InspectCell, InspectSink, LoopClock, ManualClock, MediaCounts, MediaCtx, MediaLane, MediaSignals, MediaStart, OsClock,
    Pictures, PicturesLane,
};
use portos_skydive_session::rings::{RingRx, Rings, Stamped};
use portos_skydive_transport::str0m_transport::{Str0mConfig, Str0mTransport};
use portos_skydive_transport::synthetic::StillPicture;
use portos_skydive_transport::{FakeCredentials, Inbound, Link, Outbound, Profile, SignallingClient, Transport};
use portos_testkit::skydive::{FakeSkydive, Script, VideoSeen, nal_types};

/// Long enough for a loaded machine; every wait ends once its state holds.
const LIMIT: Duration = Duration::from_secs(20);
/// The acceptance count: I8 holds for this many frames.
const FRAMES: usize = 300;
/// The command’s base frame is distinct from its request serial and its still’s STIME.
const INSPECT_T: NtpMs = NtpMs(3_975_000_000_123);
/// An IDR slice's NAL type.
const IDR: u8 = 5;
/// Frames the lane may have sent that the server has not received yet before the test moves its
/// clock on: the lane runs as fast as the link carries frames, never faster.
const IN_FLIGHT: u64 = 32;

/// Posts an offer to `fake` and starts the link on its answer.
fn connect(fake: &FakeSkydive, profile: &Profile) -> Link {
    let mut profile = profile.clone();
    profile.endpoint = fake.endpoint();
    let init = profile.first_run_init(3);
    let mut config = Str0mConfig::from_profile(&profile);
    config.host = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
    config.connect_timeout = LIMIT;
    let mut transport = Str0mTransport::new(config).unwrap();
    let offer = transport.offer().unwrap();
    let body = profile.request_body(&init, &offer).unwrap();
    let client = SignallingClient::new(profile).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let answer = runtime.block_on(client.post_offer(&FakeCredentials::dummy(), body)).unwrap();
    Box::new(transport).start(&answer.sdp).unwrap()
}

/// A started lane with the session's ends of it. Dropping it stops and joins the lane thread.
struct Lane {
    clock: SessionClock,
    /// The lane's clock when the test moves it; released when the lane stops.
    manual: Option<Arc<ManualClock>>,
    signals: MediaSignals,
    inspect: Arc<InspectCell>,
    counts: Arc<MediaCounts>,
    capture: RingRx<InputKind>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Lane {
    /// A lane on the session clock (`OsClock`), or on a [`ManualClock`] with the same map.
    fn start(profile: &Profile, link: SyncSender<Outbound>, manual: bool) -> Self {
        Self::start_on(Box::new(MediaLane::synthetic(profile.screen)), link, manual)
    }

    fn start_on(media: Box<dyn MediaStart>, link: SyncSender<Outbound>, manual: bool) -> Self {
        let clock = SessionClock::sample();
        let manual = manual.then(|| Arc::new(ManualClock::new(MonoTime(clock.core.mono0.0 + 1_000_000_000), clock.core)));
        let loop_clock: Arc<dyn LoopClock> = match &manual {
            Some(m) => Arc::clone(m) as Arc<dyn LoopClock>,
            None => Arc::new(OsClock::new(clock)),
        };
        let (senders, rings) = Rings::new(&loop_clock);
        let (signals, inspect, counts) = (MediaSignals::default(), Arc::new(InspectCell::default()), Arc::new(MediaCounts::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let ctx = MediaCtx {
            link,
            marks: senders.capture.clone(),
            clock,
            time: loop_clock,
            signals: signals.clone(),
            inspect: Arc::clone(&inspect),
            counts: Arc::clone(&counts),
            stop: Arc::clone(&stop),
            release: portos_skydive_session::edge::input::ReleaseHandle::default(),
        };
        let thread = media.start(ctx).unwrap();
        Self { clock, manual, signals, inspect, counts, capture: rings.capture, stop, thread: Some(thread) }
    }

    /// Everything the capture ring holds now.
    fn drain(&mut self) -> Vec<Stamped<InputKind>> {
        std::iter::from_fn(|| self.capture.try_next()).collect()
    }

    /// Stops the lane and waits (deadline loop) for its thread to end: a lane blocked on the link
    /// would not.
    fn finish(&mut self) {
        self.release();
        let deadline = Instant::now() + LIMIT;
        let thread = self.thread.take().unwrap();
        while !thread.is_finished() {
            assert!(Instant::now() < deadline, "the media lane did not stop");
            std::thread::yield_now();
        }
        thread.join().expect("the media lane did not panic");
    }
}

impl Lane {
    /// Sets the stop flag and lets a lane asleep on the manual clock wake.
    fn release(&self) {
        self.stop.store(true, Ordering::Release);
        if let Some(m) = &self.manual {
            m.release();
        }
    }

    /// Moves the manual clock to the lane's next frame once the server has nearly caught up.
    fn step(&self, received: usize) {
        let Some(m) = &self.manual else { return };
        let sent = self.counts.snapshot().frames_sent;
        if sent <= u64::try_from(received).unwrap() + IN_FLIGHT
            && let Some(at) = m.asleep(Duration::ZERO)
        {
            m.set(at);
        }
    }
}

impl Drop for Lane {
    fn drop(&mut self) {
        self.release();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What the loop got from the capture ring.
#[derive(Default)]
struct Seen {
    marks: HashMap<u64, Stamped<CaptureMark>>,
    inspects: Vec<(u64, u64)>,
}

impl Seen {
    fn take(&mut self, items: Vec<Stamped<InputKind>>) {
        for Stamped { stamp, seq, item } in items {
            match item {
                InputKind::CaptureMark(m) => {
                    assert!(self.marks.insert(m.seq.0, Stamped { stamp, seq, item: m }).is_none(), "one mark per frame: {m:?}");
                }
                other => panic!("the capture ring carries marks only: {other:?}"),
            }
        }
    }
}

/// Asks the lane for an inspect as the loop's capture sink does.
fn ask_inspect(cell: &Arc<InspectCell>) {
    let store = BumpArena::<16>::new();
    let effect =
        Effect::InspectCapture { request: 17, deadline: MonoTime(u64::MAX), id: IdStr::new("call_inspect").unwrap(), t: INSPECT_T };
    InspectSink::new(Arc::clone(cell)).send(Emitted::Effect { effect, arena: store.read() }).unwrap();
}

/// Pumps the link and drains the capture ring until the server has [`FRAMES`] frames; asks for one
/// inspect once frames flow.
fn run_until_frames(link: &Link, fake: &FakeSkydive, lane: &mut Lane, seen: &mut Seen) {
    let deadline = Instant::now() + LIMIT;
    let mut asked = false;
    while fake.video_frames().len() < FRAMES {
        assert!(Instant::now() < deadline, "{} frames arrived: {:?}", fake.video_frames().len(), lane.counts.snapshot());
        // The pump's part: the lane starts once the transport is up.
        // No wait: the lane's clock is the test's, so the loop runs as fast as frames arrive.
        match link.recv_timeout(Duration::ZERO) {
            Some(Inbound::Connected { .. }) => lane.signals.connected.store(true, Ordering::Release),
            Some(Inbound::InspectWritten { request, capture, .. }) => seen.inspects.push((request, capture)),
            Some(Inbound::KeyframeRequest) => lane.signals.keyframe.store(true, Ordering::Release),
            Some(Inbound::Closed(r)) => panic!("the link closed: {r:?}"),
            _ => {}
        }
        seen.take(lane.drain());
        if !asked && seen.marks.len() >= 30 {
            ask_inspect(&lane.inspect);
            asked = true;
        }
        lane.step(fake.video_frames().len());
        std::thread::yield_now();
    }
}

#[test]
fn every_frame_carries_the_stime_of_its_capture_mark() {
    let profile = Profile::macos_recorded().unwrap();
    let fake = FakeSkydive::start(Script::default());
    let link = connect(&fake, &profile);
    let mut lane = Lane::start(&profile, link.sender(), true);
    let mut seen = Seen::default();
    run_until_frames(&link, &fake, &mut lane, &mut seen);
    lane.finish();
    seen.take(lane.drain());

    // I8: each received frame's STIME is the `ntp` of the mark the core got for its seq (the
    // frame's slot, RTP time `seq * 3000`).
    let frames = fake.video_frames();
    assert!(frames.len() >= FRAMES, "{}", frames.len());
    for frame in &frames {
        assert_eq!(frame.rtp_time % 3000, 0, "{frame:?}");
        let mark = seen.marks.get(&(frame.rtp_time / 3000)).unwrap_or_else(|| panic!("no mark for {frame:?}")).item;
        assert_eq!(frame.stime, Some(mark.ntp.0), "{frame:?} {mark:?}");
        assert_eq!(mark.epoch, Epoch(0), "{mark:?}");
    }
    let mut marks: Vec<&Stamped<CaptureMark>> = seen.marks.values().collect();
    marks.sort_by_key(|m| m.item.seq);
    for m in &marks {
        assert_eq!(m.stamp, m.item.mono, "a mark is stamped when its frame was captured: {m:?}");
        // Same origin (core spec 5.4 rule 4): the mark's NTP time is the session map's at its mono.
        assert_eq!(m.item.ntp, lane.clock.core.ntp_at(m.item.mono), "{m:?}");
    }
    assert!(marks.windows(2).all(|w| w[0].item.mono < w[1].item.mono && w[0].item.ntp <= w[1].item.ntp), "marks move forward");

    // The inspect: its frame is an IDR, marked `inspect`, and the transport echoes the serial and actual STIME.
    assert_eq!(seen.inspects.len(), 1, "{:?}", seen.inspects);
    let sent = seen.inspects[0];
    assert_eq!(sent.0, 17);
    let inspected: Vec<CaptureMark> = marks.iter().map(|m| m.item).filter(|m| m.inspect).collect();
    assert_eq!(inspected.len(), 1, "{inspected:?}");
    assert_eq!(sent.1, inspected[0].ntp.0);
    let frame: &VideoSeen = frames.iter().find(|f| f.rtp_time / 3000 == inspected[0].seq.0).expect("the inspect frame arrived");
    assert!(frame.idr, "the inspect frame is an IDR: {frame:?}");

    let counts = lane.counts.snapshot();
    assert_eq!(counts.inspects_sent, 1, "{counts:?}");
    assert_eq!(u64::try_from(marks.len()).unwrap(), counts.frames_sent, "a mark for every frame the link took: {counts:?}");
    drop(lane);
    link.close();
}

/// The next frame on `rx` (deadline loop).
fn next_frame(rx: &Receiver<Outbound>) -> Vec<u8> {
    let deadline = Instant::now() + LIMIT;
    loop {
        match rx.try_recv() {
            Ok(Outbound::ObservedVideo { annex_b, .. }) => return annex_b,
            Ok(other) => panic!("only video: {other:?}"),
            Err(_) => {
                assert!(Instant::now() < deadline, "no frame");
                std::thread::yield_now();
            }
        }
    }
}

/// Waits (deadline loop) until the lane has dropped more than `than` frames; returns the count.
fn dropped_more_than(lane: &Lane, than: u64) -> u64 {
    let deadline = Instant::now() + LIMIT;
    loop {
        let dropped = lane.counts.snapshot().frames_dropped;
        if dropped > than {
            return dropped;
        }
        assert!(Instant::now() < deadline, "the lane dropped no frame: {:?}", lane.counts.snapshot());
        std::thread::yield_now();
    }
}

#[test]
fn a_full_link_drops_frames_without_blocking() {
    let profile = Profile::macos_recorded().unwrap();
    // A link with room for one frame that nobody reads until the test does.
    let (tx, rx) = sync_channel(1);
    let mut lane = Lane::start(&profile, tx, false);
    lane.signals.connected.store(true, Ordering::Release);
    let first = dropped_more_than(&lane, 0);
    let later = dropped_more_than(&lane, first);
    assert!(later > first, "the counter rises while the link is full");

    // The frame that fit was the first (a keyframe); the one after the drops is a keyframe too.
    assert!(nal_types(&next_frame(&rx)).contains(&IDR), "the first frame is an IDR");
    assert!(nal_types(&next_frame(&rx)).contains(&IDR), "a frame after a drop is an IDR");

    lane.finish();
    let counts = lane.counts.snapshot();
    let mut seen = Seen::default();
    seen.take(lane.drain());
    assert_eq!(u64::try_from(seen.marks.len()).unwrap(), counts.frames_sent, "no mark for a dropped frame: {counts:?}");
    assert!(counts.frames_sent >= 2 && counts.frames_dropped >= later, "{counts:?}");
}

/// The still picture, with one picture showing a newer input after the `after`th frame.
struct FreshOnce {
    still: StillPicture,
    frames: u64,
    after: u64,
}

impl Pictures for FreshOnce {
    fn next_access_unit(&mut self, capture_ntp_ms: u64, clock_us: u64) -> (Vec<u8>, bool) {
        self.frames += 1;
        self.still.next_access_unit(capture_ntp_ms, clock_us)
    }

    fn request_keyframe(&mut self) {
        self.still.request_keyframe();
    }

    fn coded_size(&self) -> Option<[u32; 2]> {
        Pictures::coded_size(&self.still)
    }

    fn wait_for_fresh(&mut self, _timeout: Duration) -> bool {
        self.frames == self.after
    }
}

#[test]
fn a_fresh_picture_sends_the_next_slot_at_once() {
    const AFTER: u64 = 40;
    let profile = Profile::macos_recorded().unwrap();
    let fake = FakeSkydive::start(Script::default());
    let link = connect(&fake, &profile);
    let (w, h) = (profile.screen.width, profile.screen.height);
    let pictures = FreshOnce { still: StillPicture::new(w, h), frames: 0, after: AFTER };
    let mut lane = Lane::start_on(Box::new(PicturesLane::new(profile.screen, Box::new(pictures))), link.sender(), true);
    let mut seen = Seen::default();
    run_until_frames(&link, &fake, &mut lane, &mut seen);
    lane.finish();
    seen.take(lane.drain());

    assert_eq!(lane.counts.snapshot().early_frames, 1, "{:?}", lane.counts.snapshot());
    // The early frame is its slot's, stamped when it left: after the slot before's RTP time and
    // no later than its own; every other frame is on the grid. Each STIME is its mark's.
    let frames = fake.video_frames();
    for frame in &frames {
        let slot = frame.rtp_time.div_ceil(3000);
        assert!(frame.rtp_time % 3000 == 0 || slot == AFTER, "{frame:?}");
        let mark = seen.marks.get(&slot).unwrap_or_else(|| panic!("no mark for {frame:?}")).item;
        assert_eq!(frame.stime, Some(mark.ntp.0), "{frame:?} {mark:?}");
    }
    let early = frames.iter().find(|f| f.rtp_time.div_ceil(3000) == AFTER).expect("the early frame arrived");
    assert_eq!(early.rtp_time, (AFTER - 1) * 3000 + 1, "sent with slot AFTER - 1 on the test's clock: {early:?}");
    // On the test's clock a slot leaves exactly when due, and the early one with the frame before
    // it: slot AFTER (the frame after the AFTERth) did not wait for its time.
    let mono = |slot: u64| seen.marks[&slot].item.mono;
    let early: Vec<u64> = (1..AFTER + 20).filter(|&s| mono(s) == mono(s - 1)).collect();
    assert_eq!(early, [AFTER], "slots that left with the one before");
    assert!((AFTER + 2..AFTER + 20).all(|s| mono(s) > mono(s - 1)), "the slots after go back to their times");
    drop(lane);
    link.close();
}
