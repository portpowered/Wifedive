//! Where an action's time goes: the response cycle split by owner (us, the app and Windows, the
//! network, the server), and our own time for one action split by stage. Each part is measured per
//! action; a part with fewer than [`MIN_SAMPLES`] samples, or whose fields the recording lacks, is
//! not recorded (never 0).
//!
//! Of the waits before an action is selected (`waits`), only `sleep_ns` is the server's: the agent
//! asked for a sleep command and the action waited it out. It is taken out of our time (the queued
//! and dispatch stages, the measured whole and Us) and counted as the server's. `in_flight_ns` (an
//! earlier command of ours still running, or our drawings still being presented), `outbox_ns` (our
//! outbox owing answers or full) and `quiet_ns` (our guard waiting for the person's own input to go
//! quiet) are this client's own work or policy, so they stay ours.

use std::collections::BTreeMap;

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
pub const OWNERS: [&str; 4] = ["Us (client)", "App / OS", "Network (ICE round trip)", "Server (agent)"];
/// The server-requested sleep an action waited out before it was selected: the server's time, shown
/// beside each chart rather than stacked in it.
pub const SLEEP: &str = "server-requested sleep";

/// Our own time for one action, in drawing order. They tile command received → changed frame sent;
/// the last is the four frame stages in one, for rows before version 3.
pub const STAGES: [&str; 11] = [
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
    "capture → sent (combined, v1/v2)",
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

/// What an action's change was measured on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basis {
    /// The app-specific change of the action's own check, before the next action's input and the
    /// next command.
    AppSpecific,
    /// The first new composite after the input: no `e2e.visual_evidence` row named the action.
    NoRecord,
    /// The first new composite after the input: the action's check found no app-specific change.
    NoneFound,
    /// The first new composite after the input: the app-specific change came only after the next
    /// action's input or the next command arrived, so it may be that one's.
    AfterNext,
}

/// One chart for one kind of action: its parts, the measured whole, and how many actions of the kind
/// there were. `app_specific` counts the actions whose change was the action's own check, and
/// `any_composite` those measured on the first new composite after the input instead, split by why in
/// `no_record`, `none_found` and `after_next`.
#[derive(Debug)]
pub struct Breakdown {
    pub kind: &'static str,
    pub actions: usize,
    pub parts: Vec<Part>,
    pub whole: Part,
    pub app_specific: usize,
    pub any_composite: usize,
    pub no_record: usize,
    pub none_found: usize,
    pub after_next: usize,
    /// Cycles left out, per reason (owner chart).
    pub excluded: Vec<(&'static str, usize)>,
    /// Actions whose combined capture → sent came out negative and was not used (client chart).
    pub invalid: usize,
    /// The [`SLEEP`] in it: of the server's part (owner chart), or taken out of our stages (client
    /// chart). Its `n` counts the actions whose rows say how long they slept (0 before `waits`).
    pub sleep: Option<Part>,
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
    basis: Basis,
    /// Version 2's capture mark, when the stage row's frame is the change's.
    captured: Option<f64>,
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
/// action and found one before `deadline` (the next action's input or the next command, whichever came
/// first), else the first new composite after the input. A change is never after its picture was
/// taken from capture: rows before `stages_version` 4 stamped the composition with Windows' present
/// target, about a refresh after that.
fn change(a: &Action, pictures: &Pictures, deadline: f64) -> Option<Change> {
    let stage_frame = |at: f64, basis: Basis| Change {
        at,
        basis,
        captured: a.at("frame_composed").and(a.at("frame_captured")),
        arrived: a.at("frame_arrived"),
        encode_start: a.at("frame_encode_start"),
        encoded: a.at("frame_encoded"),
        sent: a.at("frame_sent"),
    };
    let app = match (a.evidence, a.app_change) {
        (false, _) => Err(Basis::NoRecord),
        (true, None) => Err(Basis::NoneFound),
        (true, Some(at)) if at >= deadline => Err(Basis::AfterNext),
        (true, Some(at)) => Ok(at),
    };
    let c = match app {
        Err(basis) => stage_frame(a.visible()?, basis),
        Ok(at) if a.at("frame_composed").is_some_and(|c| (c - at).abs() <= SAME_FRAME_MS) => stage_frame(at, Basis::AppSpecific),
        // A later picture than the stage row's: its own video row has the split.
        Ok(at) => match pictures.from(at) {
            None => Change { at, basis: Basis::AppSpecific, captured: None, arrived: None, encode_start: None, encoded: None, sent: None },
            Some((composed, f)) => {
                let arrived = f.composed_to_arrived.map(|d| composed + d);
                let encode_start = arrived.zip(f.arrived_to_encoder).map(|(t, d)| t + d);
                let encoded = encode_start.zip(f.encode).map(|(t, d)| t + d);
                let sent = f.composition_to_send.map(|d| composed + d).or_else(|| encoded.zip(f.encoded_to_send).map(|(t, d)| t + d));
                Change { at, basis: Basis::AppSpecific, captured: None, arrived, encode_start, encoded, sent }
            }
        },
    };
    Some(Change { at: c.arrived.map_or(c.at, |arrived| c.at.min(arrived)), ..c })
}

fn diff(to: Option<f64>, from: Option<f64>) -> Option<f64> {
    Some(to? - from?)
}

/// The round trip measured last before `t`, or the first after it.
fn rtt_at(rtt: &[(f64, f64)], t: f64) -> Option<f64> {
    let i = rtt.partition_point(|r| r.0 <= t);
    i.checked_sub(1).and_then(|p| rtt.get(p)).or_else(|| rtt.get(i)).map(|r| r.1)
}

/// Why a response cycle was left out, in the order they are checked.
pub const NOT_LAST_IN_BATCH: &str = "not the last command of its batch (the model sent the next with it)";
pub const NO_NEXT: &str = "no later command";
pub const OTHER_TURN: &str = "next command in another request turn";
pub const USER_SPEECH: &str = "user speech in between";
pub const INVALID_FRAME: &str = "frame stamps out of order (invalid)";
pub const NEGATIVE_RESIDUAL: &str = "server residual negative (the next command arrived before our frame could have reached the server)";

/// What the cycles and frame lookups need from the whole recording.
struct Context<'a> {
    pictures: Pictures<'a>,
    /// Each action's received time and index, sorted by time.
    arrivals: Vec<(f64, usize)>,
    /// Each action's first input, sorted.
    inputs: Vec<f64>,
    rtt: Vec<(f64, f64)>,
    /// The highest action ordinal of each batch.
    last_in_batch: BTreeMap<u64, u64>,
    model: &'a Model,
}

impl<'a> Context<'a> {
    fn new(model: &'a Model) -> Self {
        let mut arrivals: Vec<(f64, usize)> = model.actions.iter().enumerate().filter_map(|(i, a)| Some((a.at("received")?, i))).collect();
        arrivals.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut rtt: Vec<(f64, f64)> = model.rtt.iter().filter_map(|(t, ms)| Some(((*t)?, *ms))).collect();
        rtt.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut last_in_batch: BTreeMap<u64, u64> = BTreeMap::new();
        for a in &model.actions {
            if let (Some(batch), Some(ordinal)) = (a.batch_seq, a.ordinal) {
                let last = last_in_batch.entry(batch).or_insert(ordinal);
                *last = (*last).max(ordinal);
            }
        }
        let mut inputs: Vec<f64> = model.actions.iter().filter_map(input_start).collect();
        inputs.sort_by(f64::total_cmp);
        Self { pictures: Pictures::new(&model.frames), arrivals, inputs, rtt, last_in_batch, model }
    }

    /// The latest `a`'s app-specific change can be its own: before the next action's first input and
    /// before the next command arrived. Infinite when neither came.
    fn deadline(&self, a: &Action) -> f64 {
        let next_input = input_start(a).and_then(|t| self.inputs.iter().copied().find(|x| *x > t));
        let next_command = a.at("received").and_then(|t| self.arrivals.iter().map(|(x, _)| *x).find(|x| *x > t));
        next_input.unwrap_or(f64::INFINITY).min(next_command.unwrap_or(f64::INFINITY))
    }

    /// The next command after `sent` and whether it is still `a`'s model turn: `Err` says why not.
    /// Batches are one server message each; the recording has no response ids, so a turn ends at user
    /// speech, `e2e.interrupted`, `e2e.spoken_summary`, a task change or a different request turn.
    fn next_in_turn(&self, a: &Action, received: f64, sent: f64) -> Result<f64, &'static str> {
        if let (Some(batch), Some(ordinal)) = (a.batch_seq, a.ordinal)
            && self.last_in_batch.get(&batch).is_some_and(|last| *last > ordinal)
        {
            return Err(NOT_LAST_IN_BATCH);
        }
        let i = self.arrivals.partition_point(|(t, _)| *t <= sent);
        let Some(&(next, index)) = self.arrivals.get(i) else { return Err(NO_NEXT) };
        let next_turn = self.model.actions.get(index).and_then(|n| n.turn);
        if a.turn.zip(next_turn).is_some_and(|(x, y)| x != y) {
            return Err(OTHER_TURN);
        }
        if self.model.speech.iter().any(|(_, start, end)| *start <= next && end.is_none_or(|end| end > received)) {
            return Err(USER_SPEECH);
        }
        let from = self.model.boundaries.partition_point(|(t, _)| *t <= received);
        match self.model.boundaries.get(from) {
            Some((t, why)) if *t <= next => Err(why),
            _ => Ok(next),
        }
    }
}

/// When an action's input began: its first step's `SendInput` or `input_first`, whichever is earlier.
fn input_start(a: &Action) -> Option<f64> {
    let step = a.steps.first().and_then(|s| s.send_start);
    match (step, a.at("input_first")) {
        (Some(s), Some(f)) => Some(s.min(f)),
        (s, f) => s.or(f),
    }
}

/// One action's samples: its change's basis, its stages and the whole
/// received → changed frame sent (less any server-requested sleep, `sleep`), and its cycle by owner
/// and the whole received → next command (`cycle_sleep`: the sleep in its server part), or why its
/// cycle was left out. `invalid`: an older row's capture stage came out negative.
struct Samples {
    basis: Option<Basis>,
    stages: [Option<f64>; STAGES.len()],
    whole: Option<f64>,
    invalid: bool,
    sleep: Option<f64>,
    owners: [Option<f64>; OWNERS.len()],
    cycle: Option<f64>,
    cycle_sleep: Option<f64>,
    excluded: Option<&'static str>,
}

/// The first `stages_version` whose rows split the input into steps and the frame into its stages.
const SPLIT_VERSION: u64 = 3;
/// [`STAGES`]' queue and dispatch, which hold the waits before selection.
const QUEUED: usize = 1;
const DISPATCH: usize = 2;
const NS_PER_MS: f64 = 1_000_000.0;

/// The server-requested sleep `a` waited out before it was selected (`waits.sleep_ns`), in ms: taken
/// out of the stages that hold it, and how much was. Version 3 rows hold it in the queue when the
/// action queued behind the sleep itself, the rest in dispatch (decode → button down, selection
/// included); older rows in the queue (decoded → selected). `None`: the row has no `waits`.
fn take_sleep(a: &Action, split: bool, stages: &mut [Option<f64>; STAGES.len()]) -> Option<f64> {
    #[allow(clippy::cast_precision_loss)]
    let asked = a.extra["waits"]["sleep_ns"].as_u64()? as f64 / NS_PER_MS;
    // A wait command (`computer.wait`, until a timestamp) is a sleep too: the same scheduler state.
    let behind_sleep = matches!(a.extra["waited_for"]["kind"].as_str(), Some("sleep" | "wait"));
    let from: &[(usize, bool)] = if split { &[(QUEUED, behind_sleep), (DISPATCH, true)] } else { &[(QUEUED, true)] };
    let mut left = asked;
    for &(i, holds) in from {
        if let Some(stage) = stages.get_mut(i)
            && let Some(v) = stage.filter(|_| holds)
        {
            let take = left.min(v.max(0.0));
            *stage = Some(v - take);
            left -= take;
        }
    }
    Some(asked - left)
}

/// The main input step: the button for a click or drag, the wheel, the key; a move only for a move.
fn main_step(a: &Action) -> Option<&Step> {
    a.steps.iter().find(|s| s.kind != "move").or_else(|| a.steps.first())
}

/// A version 3 row's stages: the input in its steps, the frame in its stages.
fn split_stages(a: &Action, c: Option<&Change>, input_end: Option<f64>) -> [Option<f64>; STAGES.len()] {
    let (received, decoded) = (a.at("received"), a.at("decoded"));
    let (main, last) = (main_step(a), a.steps.last());
    let frame = |pick: fn(&Change) -> Option<f64>| c.and_then(pick);
    [
        diff(decoded, received),
        a.queued,
        main.and_then(|m| Some(m.send_start? - decoded? - a.queued?)),
        main.and_then(|m| diff(m.send_end, m.send_start)),
        main.zip(last).and_then(|(m, l)| diff(l.send_end, m.send_end)),
        diff(c.map(|c| c.at), input_end),
        diff(frame(|c| c.arrived), c.map(|c| c.at)),
        diff(frame(|c| c.encode_start), frame(|c| c.arrived)),
        diff(frame(|c| c.encoded), frame(|c| c.encode_start)),
        diff(frame(|c| c.sent), frame(|c| c.encoded)),
        None,
    ]
}

/// An older row's stages: decode → selected is the queue, selected → first input the dispatch, first
/// → last input the button down → up; their `SendInput` wait cannot be told apart. `to_capture` and
/// `combined`: the frame's older stamps (see [`Samples::of`]).
fn older_stages(
    a: &Action,
    c: Option<&Change>,
    input_end: Option<f64>,
    to_capture: Option<f64>,
    combined: Option<f64>,
) -> [Option<f64>; STAGES.len()] {
    let (received, decoded, selected, first) = (a.at("received"), a.at("decoded"), a.at("selected"), a.at("input_first"));
    let at = c.map(|c| c.at);
    let frame = |pick: fn(&Change) -> Option<f64>| c.and_then(pick);
    [
        diff(decoded, received),
        diff(selected, decoded),
        diff(first, selected),
        None,
        diff(a.at("input_last"), first),
        diff(at, input_end),
        to_capture.or_else(|| diff(frame(|c| c.arrived), at)),
        diff(frame(|c| c.encode_start), frame(|c| c.arrived)),
        diff(frame(|c| c.encoded), frame(|c| c.encode_start)),
        diff(frame(|c| c.sent), frame(|c| c.encoded)),
        combined,
    ]
}

impl Samples {
    fn of(a: &Action, cx: &Context) -> Self {
        let received = a.at("received");
        let split = a.stages_version.is_some_and(|v| v >= SPLIT_VERSION);
        let input_end = a.steps.last().and_then(|s| s.send_end).or_else(|| a.at("input_last"));
        let c = change(a, &cx.pictures, cx.deadline(a));
        let at = c.as_ref().map(|c| c.at);
        let frame = |pick: fn(&Change) -> Option<f64>| c.as_ref().and_then(pick);
        let sent = frame(|c| c.sent);
        // Before version 3 the frame is one stage, `frame_captured` → sent (v1: `frame_captured` is the
        // composition, the change itself; v2: the capture mark, after the composition). Those stamps
        // could be taken after the capture, so a negative stage is invalid and not used.
        let older = !split && frame(|c| c.arrived).is_none();
        let captured = frame(|c| c.captured);
        let to_capture = diff(captured, at).filter(|_| older);
        let combined = diff(sent, captured.or(at)).filter(|_| older);
        let invalid = combined.is_some_and(|d| d < 0.0) || to_capture.is_some_and(|d| d < 0.0);
        let mut stages =
            if split { split_stages(a, c.as_ref(), input_end) } else { older_stages(a, c.as_ref(), input_end, to_capture, combined) };
        let sleep = take_sleep(a, split, &mut stages);
        let slept = sleep.unwrap_or(0.0);
        // An invalid action is counted, not used: none of its stages, so the rest still tile the whole.
        let (stages, whole, sleep) =
            if invalid { ([None; STAGES.len()], None, None) } else { (stages, diff(sent, received).map(|w| w - slept), sleep) };
        let (mut owners, mut cycle, mut cycle_sleep, mut excluded) = ([None; OWNERS.len()], None, None, None);
        if let (Some(received), Some(sent), Some(at)) = (received, sent, at) {
            match cx.next_in_turn(a, received, sent) {
                Err(why) => excluded = Some(why),
                Ok(_) if invalid || sent < at => excluded = Some(INVALID_FRAME),
                Ok(next) => {
                    let network = rtt_at(&cx.rtt, next);
                    let server = network.map(|n| next - sent - n);
                    if server.is_some_and(|s| s < 0.0) {
                        excluded = Some(NEGATIVE_RESIDUAL);
                    } else {
                        // The sleep the server asked for is its time, not ours.
                        let us = input_end.map(|end| end - received + sent - at - slept);
                        owners = [us, input_end.map(|end| at - end), network, server.map(|s| s + slept)];
                        cycle = Some(next - received);
                        cycle_sleep = sleep;
                    }
                }
            }
        }
        Self { basis: c.map(|c| c.basis), stages, whole, invalid, sleep, owners, cycle, cycle_sleep, excluded }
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
    let count = |basis: Basis| samples.iter().filter(|s| s.basis == Some(basis)).count();
    Breakdown {
        kind,
        actions: samples.len(),
        parts,
        whole: Part::new("measured whole", &wholes),
        app_specific: count(Basis::AppSpecific),
        any_composite: samples.iter().filter(|s| s.basis.is_some_and(|b| b != Basis::AppSpecific)).count(),
        no_record: count(Basis::NoRecord),
        none_found: count(Basis::NoneFound),
        after_next: count(Basis::AfterNext),
        excluded: Vec::new(),
        invalid: 0,
        sleep: None,
    }
}

/// How many of `samples` were left out for each reason, in the order first seen.
fn excluded(samples: &[&Samples]) -> Vec<(&'static str, usize)> {
    let mut out: Vec<(&'static str, usize)> = Vec::new();
    for why in samples.iter().filter_map(|s| s.excluded) {
        match out.iter_mut().find(|(w, _)| *w == why) {
            Some((_, n)) => *n += 1,
            None => out.push((why, 1)),
        }
    }
    out.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    out
}

pub fn breakdowns(model: &Model) -> Breakdowns {
    let cx = Context::new(model);
    let samples: Vec<(&Action, Samples)> = model.actions.iter().map(|a| (a, Samples::of(a, &cx))).collect();
    let mut out = Breakdowns::default();
    for (kind, members) in KINDS {
        let chosen: Vec<&Samples> =
            samples.iter().filter(|(a, _)| members.is_empty() || members.contains(&a.kind.as_str())).map(|(_, s)| s).collect();
        if chosen.is_empty() {
            continue;
        }
        let sleep = |pick: fn(&Samples) -> Option<f64>| Some(Part::new(SLEEP, &chosen.iter().filter_map(|s| pick(s)).collect::<Vec<_>>()));
        let owner = breakdown(kind, &chosen, &OWNERS, |s| s.owners, |s| s.cycle);
        out.owner.push(Breakdown { excluded: excluded(&chosen), sleep: sleep(|s| s.cycle_sleep), ..owner });
        let invalid = chosen.iter().filter(|s| s.invalid).count();
        let client = breakdown(kind, &chosen, &STAGES, |s| s.stages, |s| s.whole);
        let mut client = Breakdown { invalid, sleep: sleep(|s| s.sleep), ..client };
        // The combined stage only for older rows: a version 3 recording has none to show.
        if client.parts.last().is_some_and(|p| p.n == 0) && invalid == 0 {
            client.parts.pop();
        }
        out.client.push(client);
    }
    out
}
