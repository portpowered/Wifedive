//! `wifedive stream`: a camera's live picture as an HLS stream on the local network, for a player that
//! takes no WebRTC, such as a Chromecast. Pictures only: the camera's sound is left out.

mod hls;
mod serve;
mod ts;

use std::io::Write as _;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::json;
use skydive_roborock::rtc::{RtcCamera, SimRig};
use skydive_roborock::{Bounds, World, portos::PortOsCamera};
use skydive_rtc::{MediaKind, Shrinker};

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
/// How often a new picture is looked for when they are scaled.
const NEXT_PICTURE: Duration = Duration::from_millis(5);
/// What scaled pictures are coded in, in bits a second.
const SCALED_BITRATE: u32 = 3_000_000;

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
    /// The largest picture the player takes, such as 1280x720. The picture is then scaled and coded again;
    /// without this it goes out as the camera sent it.
    #[arg(long, value_name = "WxH", value_parser = picture_size)]
    max_size: Option<(u32, u32)>,
    /// Stop after this many seconds.
    #[arg(long, default_value_t = 3600, value_parser = clap::value_parser!(u32).range(1..=3600))]
    seconds: u32,
}

fn picture_size(text: &str) -> Result<(u32, u32), String> {
    let side = |v: &str| v.parse().ok().filter(|v| (64..=4096).contains(v));
    text.split_once('x').and_then(|(w, h)| Some((side(w)?, side(h)?))).ok_or_else(|| "expected WxH, each 64 to 4096".into())
}

/// Whether a picture is the last one again, or so soon after it (within 1/60 s of RTP's 90 kHz) that it is left out: a
/// Ring camera sends a keyframe some 7 ms after the picture before it, and a Chromecast refuses uneven times.
fn too_soon(last: u32, time: u32) -> bool {
    (0..1500).contains(&time.wrapping_sub(last).cast_signed())
}

/// Scales the camera's pictures on a thread of its own, until it is dropped.
struct Scaling {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Scaling {
    fn start(source: Arc<Source>, most: (u32, u32), hls: Arc<Mutex<Hls>>) -> Result<Scaling, Failure> {
        let mut shrinker = Shrinker::new(most, SCALED_BITRATE).map_err(|e| Failure::failed(e.to_string()))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let work = move || {
            let (mut last, mut key) = (None, None::<Instant>);
            while !stopped.load(Ordering::Acquire) {
                // The camera's own time: pictures come in bursts, and a Chromecast refuses a stream timed as they come.
                let Some((frame, time)) = source.rtc().latest_timed().filter(|(_, time)| last.is_none_or(|last| !too_soon(last, *time)))
                else {
                    std::thread::sleep(NEXT_PICTURE);
                    continue;
                };
                last = Some(time);
                let wanted = key.is_none_or(|at| frame.captured.saturating_duration_since(at) >= KEYFRAME_EVERY);
                match shrinker.code(&frame.rgba, frame.width, frame.height, wanted) {
                    Ok(Some(unit)) => {
                        if wanted {
                            key = Some(frame.captured);
                        }
                        hls.lock().unwrap_or_else(PoisonError::into_inner).picture(time, &unit);
                    }
                    Ok(None) => {}
                    Err(e) => tracing::warn!(error = %e, "a picture could not be scaled"),
                }
            }
        };
        let thread = std::thread::Builder::new().name("stream-scale".into()).spawn(work).map_err(|e| Failure::failed(e.to_string()))?;
        Ok(Scaling { stop, thread: Some(thread) })
    }
}

impl Drop for Scaling {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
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
    let source = Arc::new(source);
    let began = Instant::now();
    let newest = Arc::new(Mutex::new(began));
    source.rtc().on_packet({
        let (hls, newest, as_sent) = (Arc::clone(&hls), Arc::clone(&newest), args.max_size.is_none());
        move |packet| {
            if packet.kind == MediaKind::Video {
                if as_sent {
                    hls.lock().unwrap_or_else(PoisonError::into_inner).picture(packet.rtp_time, &packet.data);
                }
                *newest.lock().unwrap_or_else(PoisonError::into_inner) = packet.at;
            }
        }
    });
    let _scaling = args.max_size.map(|most| Scaling::start(Arc::clone(&source), most, Arc::clone(&hls))).transpose()?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_right_after_another_is_left_out() {
        assert!(too_soon(9000, 9000) && too_soon(9000, 9700) && too_soon(u32::MAX - 100, 200));
        assert!(!too_soon(9000, 12_750) && !too_soon(u32::MAX - 100, 3000) && !too_soon(3_000_000_000, 5));
    }

    #[test]
    fn a_size_is_two_sides() {
        assert_eq!(picture_size("1280x720"), Ok((1280, 720)));
        for wrong in ["1280", "0x720", "1280x", "9000x9000", "axb"] {
            assert!(picture_size(wrong).is_err(), "{wrong}");
        }
    }
}
