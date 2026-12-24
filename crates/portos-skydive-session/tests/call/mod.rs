//! The session tests' deps: a call to a fake Skydive server on loopback, its input lane on a
//! `FakeSink`. Each test crate uses only some of it.
#![allow(dead_code, unreachable_pub, clippy::unwrap_used)]

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_input::coords::{DisplayRect, Mapper, ScreenPx};
use portos_skydive_input::edge::InputEpoch;
use portos_skydive_input::executor::{Config, FixedMap};
use portos_skydive_input::fake::{FakeSink, SinkLog};
use portos_skydive_session::edge::MediaLane;
use portos_skydive_session::edge::input::{InputStart, SinkLane};
use portos_skydive_session::session::SessionDeps;
use portos_skydive_transport::str0m_transport::{IceLiveness, Str0mConfig};
use portos_skydive_transport::{FakeCredentials, Profile};

/// Long enough for a loaded machine; every wait ends as soon as its state is reached.
pub const LIMIT: Duration = Duration::from_secs(15);

/// An executor on a `FakeSink` (the M2 executor), and the log of what it did.
pub fn fake_input() -> (Box<dyn InputStart>, SinkLog) {
    let (sink, log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    let maps = Arc::new(FixedMap(Mapper::new(DisplayRect::new(0, 0, 2048, 1320, 96)).unwrap()));
    (Box::new(SinkLane { sink, maps, epoch: InputEpoch::new(), config: Config::default() }), log)
}

/// A loopback transport for `profile`, with the tests' budgets.
pub fn transport(profile: &Profile) -> Str0mConfig {
    let mut transport = Str0mConfig::from_profile(profile);
    transport.host = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
    // A loaded machine must not end the connect before the tests' own deadline.
    transport.connect_timeout = LIMIT;
    // A killed server is noticed in a few seconds, not after the product's 8 retransmits; the
    // product's 1 s retransmit interval, so a loaded machine does not lose a live peer while the
    // call is still opening (200 ms x 4 did, once).
    transport.ice_liveness = Some(IceLiveness { max_rto: IceLiveness::PRODUCT.max_rto, retransmits: 4 });
    transport
}

/// A call to the server at `endpoint`, with fake credentials and its executor on a `FakeSink`.
pub fn deps(endpoint: &str) -> (SessionDeps, SinkLog) {
    let mut profile = Profile::macos_recorded().unwrap();
    endpoint.clone_into(&mut profile.endpoint);
    let (input, log) = fake_input();
    let deps = SessionDeps {
        overlay: Some(Box::<portos_skydive_session::edge::overlay::FakeOverlay>::default()),
        output: portos_skydive_session::session::OutputOptions::default(),
        init: profile.first_run_init(7),
        store: portos_skydive_session::edge::StoreStart::memory(),
        media: Box::new(MediaLane::synthetic(profile.screen)),
        transport: transport(&profile),
        profile,
        credentials: Arc::new(FakeCredentials::dummy()),
        quiet: QuietPeriods::default(),
        slow_action_threshold_ms: portos_skydive_session::latency::DEFAULT_SLOW_ACTION_MS,
        hooks: Box::new(portos_skydive_session::edge::hooks::NoHooks),
        desktop: Box::new(portos_skydive_session::edge::desktop::NoDesktop),
        input,
        audio: None,
    };
    (deps, log)
}

/// Now, as a frame's STIME: taken once the session is open, every later frame's mark counts. The
/// newest frame the server has by then is not enough: one captured before the opening, whose mark
/// the client dropped, can still be on its way to it.
pub fn stime_now() -> u64 {
    portos_skydive_transport::events::ntp_now_ms()
}

/// The STIME to stamp a command with, as the real server would: of the newest frame the server
/// has that a later frame has followed (and, for a `context` stamp such as an inspect's, that is
/// not a keyframe), if it is newer than `after`.
///
/// Not the newest frame: the lane sends a frame, then tells the loop the frame's capture mark,
/// then sends the next one. Until the next frame is here the mark can still be on its way (on a
/// loaded runner, tens of milliseconds), and a command stamped with the frame would reach the loop
/// first and be skipped as `stale_context`. Once a later frame is here, the mark is already
/// queued ahead of any command. The real server answers long after the mark arrived.
pub fn marked_stime(peer: &portos_testkit::skydive::FakeSkydive, context: bool, after: Option<u64>) -> Option<u64> {
    let frames = peer.video_frames();
    let newest = frames.iter().rev().find_map(|f| f.stime)?;
    frames
        .iter()
        .rev()
        .filter(|f| !(context && f.idr))
        .filter_map(|f| f.stime)
        .find(|t| *t < newest)
        .filter(|t| after.is_none_or(|a| *t > a))
}
