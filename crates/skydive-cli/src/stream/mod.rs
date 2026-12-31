//! `wifedive stream`: a camera's live picture as an HLS stream on the local network, for a player that
//! takes no WebRTC, such as a Chromecast. Pictures only: the camera's sound is left out.

mod hls;
mod serve;
mod ts;

use std::io::Write as _;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::json;
use skydive_roborock::rtc::{RtcCamera, SimRig};
use skydive_roborock::{Bounds, World, portos::PortOsCamera};
use skydive_rtc::MediaKind;

use crate::Failure;
use hls::Hls;
use serve::Server;

/// How often the camera is asked for a keyframe, which is where segments are cut.
const KEYFRAME_EVERY: Duration = Duration::from_secs(2);
/// Segments a player wants before it starts.
const READY: u64 = 3;
/// How long the first picture may take, and how long a camera may go without one.
const NO_PICTURE: Duration = Duration::from_secs(30);
const LOOK: Duration = Duration::from_millis(100);

#[derive(clap::Args, Debug)]
pub struct StreamArgs {
    /// The camera's Port OS endpoint.
    #[arg(long, required_unless_present = "simulate", conflicts_with = "simulate")]
    endpoint_id: Option<String>,
    /// A simulated camera, without Port OS.
    #[arg(long)]
    simulate: bool,
    /// The player's address, such as the Chromecast's. Nothing else is answered.
    #[arg(long, value_name = "ADDRESS")]
    to: IpAddr,
    /// The address of this computer to serve on; the one it reaches the network by otherwise.
    #[arg(long, value_name = "ADDRESS")]
    host: Option<IpAddr>,
    /// The port to serve on; any free one otherwise.
    #[arg(long, default_value_t = 0)]
    port: u16,
    /// Stop after this many seconds.
    #[arg(long, default_value_t = 3600, value_parser = clap::value_parser!(u32).range(1..=3600))]
    seconds: u32,
}

enum Source {
    Camera(PortOsCamera),
    Sim(SimRig),
}

impl Source {
    fn rtc(&self) -> &RtcCamera {
        match self {
            Source::Camera(camera) => camera.rtc(),
            Source::Sim(rig) => &rig.camera,
        }
    }

    fn over(&self) -> bool {
        matches!(self, Source::Camera(camera) if camera.over())
    }
}

/// Streams until the time is up, `stopped` says so, or the camera ends. Prints one JSON line with the
/// stream's address when a player can start, and one at the end.
pub fn run(args: &StreamArgs, stopped: &dyn Fn() -> bool) -> Result<(), Failure> {
    let host = match args.host {
        Some(host) => host,
        None => {
            skydive_rtc::stun::default_route_addr().ok_or_else(|| Failure::failed("this computer has no network address to serve on"))?
        }
    };
    let hls = Arc::new(Mutex::new(Hls::default()));
    let server =
        Server::start(host, args.port, args.to, Arc::clone(&hls)).map_err(|e| Failure::failed(format!("cannot serve on {host}: {e}")))?;
    let source = match &args.endpoint_id {
        Some(id) => Source::Camera(crate::apps::watch_camera(id, args.seconds)?),
        None => Source::Sim(SimRig::start(World::demo(), Bounds::default()).map_err(|e| Failure::failed(e.to_string()))?),
    };
    let began = Instant::now();
    let newest = Arc::new(Mutex::new(began));
    source.rtc().on_packet({
        let (hls, newest) = (Arc::clone(&hls), Arc::clone(&newest));
        move |packet| {
            if packet.kind == MediaKind::Video {
                hls.lock().unwrap_or_else(PoisonError::into_inner).picture(packet.rtp_time, &packet.data);
                *newest.lock().unwrap_or_else(PoisonError::into_inner) = packet.at;
            }
        }
    });
    let mut asked: Option<Instant> = None;
    let mut told = false;
    let ended = loop {
        if stopped() {
            break "stopped";
        }
        if began.elapsed() >= Duration::from_secs(args.seconds.into()) {
            break "time";
        }
        if source.over() || newest.lock().unwrap_or_else(PoisonError::into_inner).elapsed() > NO_PICTURE {
            break "camera";
        }
        if asked.is_none_or(|at| at.elapsed() >= KEYFRAME_EVERY) {
            source.rtc().request_keyframe();
            asked = Some(Instant::now());
        }
        let segments = hls.lock().unwrap_or_else(PoisonError::into_inner).segments();
        if !told && segments >= READY {
            told = true;
            say(
                &json!({ "event": "ready", "url": server.url(), "after_ms": u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX) }),
            );
        }
        std::thread::sleep(LOOK);
    };
    let segments = hls.lock().unwrap_or_else(PoisonError::into_inner).segments();
    say(&json!({ "event": "ended", "reason": ended, "segments": segments, "segments_sent": server.sent() }));
    if ended == "camera" {
        return Err(Failure::failed(if told { "the camera's stream ended" } else { "the camera sent no pictures" }));
    }
    Ok(())
}

fn say(line: &serde_json::Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}
