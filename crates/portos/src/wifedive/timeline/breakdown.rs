//! Where an action's time goes: the response cycle split by owner (us, the app and Windows, the
//! network, the server), and our own time for one action split by stage. Each part is measured per
//! action; a part with fewer than [`MIN_SAMPLES`] samples, or whose fields the recording lacks, is
//! not recorded (never 0).

use super::model::{Action, FrameTimes, Model, Step};
use super::stats::Spread;

/// Fewer samples than this and a part is shown as not recorded.
pub const MIN_SAMPLES: usize = 3;
/// An app-specific change this close to the stage row's frame is that frame.
const SAME_FRAME_MS: f64 = 0.5;
/// The latest a sent picture may be composed after a change and still be the frame that carried it.
const FRAME_WINDOW_MS: f64 = 2000.0;

/// The kinds a chart can show: its name and the scheduler kinds in it (none: every action).
pub const KINDS: [(&str, &[&str]); 5] = [
    ("click", &["click"]),
    ("move", &["move"]),
    ("scroll", &["scroll"]),
    ("key", &["press", "hotkey", "hold", "release", "text"]),
    ("all", &[]),
];

/// The owners of one response cycle, in drawing order.
pub const OWNERS: [&str; 4] = ["Us (client)", "App / OS", "Network (ICE round trip)", "Server (residual)"];

/// Our own time for one action, in drawing order. They tile command received → changed frame sent.
pub const STAGES: [&str; 10] = [
    "decode",
    "queued behind earlier command",
    "dispatch → button down",
    "button-down SendInput wait",
    "button down → up",
    "up → change (app/OS)",
    "change → capture arrival",
    "encoder wait (send slot)",
    "encode",
    "hand-off / send",
];

/// One part of a chart: its samples' count and, with at least [`MIN_SAMPLES`] of them, their spread.
#[derive(Debug)]
pub struct Part {
    pub name: &'static str,
    pub n: usize,
    pub spread: Option<Spread>,
}

impl Part {
    fn new(name: &'static str, values: &[f64]) -> Self {
        let spread = Spread::of(values);
        Self { name, n: spread.map_or(0, |s| s.count), spread: spread.filter(|s| s.count >= MIN_SAMPLES) }
    }
}

/// One chart for one kind of action: its parts, the measured whole, and how many actions of the kind
/// there were. `app_specific` and `any_composite` count the actions whose change was the action's own
/// check, or (no app-specific record) the first new composite after the input.
#[derive(Debug)]
pub struct Breakdown {
    pub kind: &'static str,
    pub actions: usize,
    pub parts: Vec<Part>,
    pub whole: Part,
    pub app_specific: usize,
    pub any_composite: usize,
}

/// `owner`: the response cycle by owner, `client`: our time by stage; one breakdown per kind present.
#[derive(Debug, Default)]
pub struct Breakdowns {
    pub owner: Vec<Breakdown>,
    pub client: Vec<Breakdown>,
}

/// When an action's change showed and the frame that carried it went through our pipeline.
struct Change {
    at: f64,
    app_specific: bool,
    arrived: Option<f64>,
    encode_start: Option<f64>,
    encoded: Option<f64>,
    sent: Option<f64>,
}

/// First sends of a picture, by composition time.
struct Pictures<'a>(Vec<(f64, &'a FrameTimes)>);

impl<'a> Pictures<'a> {
    fn new(frames: &'a [FrameTimes]) -> Self {
        let mut pictures: Vec<(f64, &FrameTimes)> = frames.iter().filter(|f| !f.repeat).filter_map(|f| Some((f.composed?, f))).collect();
        pictures.sort_by(|a, b| a.0.total_cmp(&b.0));
        Self(pictures)
    }

    /// The first picture composed at or after `at`.
    fn from(&self, at: f64) -> Option<(f64, &'a FrameTimes)> {
        let i = self.0.partition_point(|p| p.0 < at - SAME_FRAME_MS);
        self.0.get(i).copied().filter(|p| p.0 <= at + FRAME_WINDOW_MS)
    }
}

/// The change an action made: the app-specific change when an `e2e.visual_evidence` row named the
/// action (none if it found none), else the first new composite after the input.
fn change(a: &Action, pictures: &Pictures) -> Option<Change> {
    let stage_frame = |at: f64, app_specific: bool| Change {
        at,
        app_specific,
        arrived: a.at("frame_arrived"),
        encode_start: a.at("frame_encode_start"),
        encoded: a.at("frame_encoded"),
        sent: a.at("frame_sent"),
    };
    if !a.evidence {
        return a.visible().map(|at| stage_frame(at, false));
    }
    let at = a.app_change?;
    if a.at("frame_composed").is_some_and(|c| (c - at).abs() <= SAME_FRAME_MS) {
        return Some(stage_frame(at, true));
    }
    // A later picture than the stage row's: its own video row has the split.
    let Some((composed, f)) = pictures.from(at) else {
        return Some(Change { at, app_specific: true, arrived: None, encode_start: None, encoded: None, sent: None });
    };
    let arrived = f.composed_to_arrived.map(|d| composed + d);
    let encode_start = arrived.zip(f.arrived_to_encoder).map(|(t, d)| t + d);
    let encoded = encode_start.zip(f.encode).map(|(t, d)| t + d);
    let sent = f.composition_to_send.map(|d| composed + d).or_else(|| encoded.zip(f.encoded_to_send).map(|(t, d)| t + d));
    Some(Change { at, app_specific: true, arrived, encode_start, encoded, sent })
}

fn diff(to: Option<f64>, from: Option<f64>) -> Option<f64> {
    Some(to? - from?)
}

/// The round trip measured last before `t`, or the first after it.
fn rtt_at(rtt: &[(f64, f64)], t: f64) -> Option<f64> {
    let i = rtt.partition_point(|r| r.0 <= t);
    i.checked_sub(1).and_then(|p| rtt.get(p)).or_else(|| rtt.get(i)).map(|r| r.1)
}

/// One action's samples: its change's basis (`Some(true)`: app-specific), its stages and the whole
/// received → changed frame sent, and its cycle by owner and the whole received → next command.
struct Samples {
    basis: Option<bool>,
    stages: [Option<f64>; STAGES.len()],
    whole: Option<f64>,
    owners: [Option<f64>; OWNERS.len()],
    cycle: Option<f64>,
}

impl Samples {
    /// `arrivals` and `rtt` sorted by time.
    fn of(a: &Action, pictures: &Pictures, arrivals: &[f64], rtt: &[(f64, f64)]) -> Self {
        let (received, decoded) = (a.at("received"), a.at("decoded"));
        // The main step: the button for a click or drag, the wheel, the key; a move only for a move.
        let main: Option<&Step> = a.steps.iter().find(|s| s.kind != "move").or_else(|| a.steps.first());
        let last = a.steps.last();
        let input_end = last.and_then(|s| s.send_end).or_else(|| a.at("input_last"));
        let c = change(a, pictures);
        let at = c.as_ref().map(|c| c.at);
        let frame = |pick: fn(&Change) -> Option<f64>| c.as_ref().and_then(pick);
        let sent = frame(|c| c.sent);
        let stages = [
            diff(decoded, received),
            a.queued,
            main.and_then(|m| Some(m.send_start? - decoded? - a.queued?)),
            main.and_then(|m| diff(m.send_end, m.send_start)),
            main.zip(last).and_then(|(m, l)| diff(l.send_end, m.send_end)),
            diff(at, input_end),
            diff(frame(|c| c.arrived), at),
            diff(frame(|c| c.encode_start), frame(|c| c.arrived)),
            diff(frame(|c| c.encoded), frame(|c| c.encode_start)),
            diff(sent, frame(|c| c.encoded)),
        ];
        // The model's answer to the frame: the first command to arrive after it was sent.
        let next = sent.and_then(|s| arrivals.get(arrivals.partition_point(|t| *t <= s)).copied());
        let network = next.and_then(|t| rtt_at(rtt, t));
        let owners = [
            diff(input_end, received).zip(diff(sent, at)).map(|(before, after)| before + after),
            diff(at, input_end),
            network,
            diff(diff(next, sent), network),
        ];
        Self { basis: c.map(|c| c.app_specific), stages, whole: diff(sent, received), owners, cycle: diff(next, received) }
    }
}

fn breakdown<const N: usize>(
    kind: &'static str,
    samples: &[&Samples],
    names: &[&'static str; N],
    parts: impl Fn(&Samples) -> [Option<f64>; N],
    whole: impl Fn(&Samples) -> Option<f64>,
) -> Breakdown {
    let columns: Vec<[Option<f64>; N]> = samples.iter().map(|s| parts(s)).collect();
    let parts = names
        .iter()
        .enumerate()
        .map(|(i, name)| Part::new(name, &columns.iter().filter_map(|c| c.get(i).copied().flatten()).collect::<Vec<_>>()))
        .collect();
    let wholes: Vec<f64> = samples.iter().filter_map(|s| whole(s)).collect();
    Breakdown {
        kind,
        actions: samples.len(),
        parts,
        whole: Part::new("measured whole", &wholes),
        app_specific: samples.iter().filter(|s| s.basis == Some(true)).count(),
        any_composite: samples.iter().filter(|s| s.basis == Some(false)).count(),
    }
}

pub fn breakdowns(model: &Model) -> Breakdowns {
    let pictures = Pictures::new(&model.frames);
    let mut arrivals: Vec<f64> = model.actions.iter().filter_map(|a| a.at("received")).collect();
    arrivals.sort_by(f64::total_cmp);
    let mut rtt: Vec<(f64, f64)> = model.rtt.iter().filter_map(|(t, ms)| Some(((*t)?, *ms))).collect();
    rtt.sort_by(|a, b| a.0.total_cmp(&b.0));
    let samples: Vec<(&Action, Samples)> = model.actions.iter().map(|a| (a, Samples::of(a, &pictures, &arrivals, &rtt))).collect();
    let mut out = Breakdowns::default();
    for (kind, members) in KINDS {
        let chosen: Vec<&Samples> =
            samples.iter().filter(|(a, _)| members.is_empty() || members.contains(&a.kind.as_str())).map(|(_, s)| s).collect();
        if chosen.is_empty() {
            continue;
        }
        out.owner.push(breakdown(kind, &chosen, &OWNERS, |s| s.owners, |s| s.cycle));
        out.client.push(breakdown(kind, &chosen, &STAGES, |s| s.stages, |s| s.whole));
    }
    out
}
