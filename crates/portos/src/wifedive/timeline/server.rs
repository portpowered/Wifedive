//! The server's side of each command: the frame it decided from, when the command was ready, and the
//! wait between our last result and its next command.

use std::collections::BTreeMap;

use super::model::{Action, Message};

/// A `visible_change` later than this after its command is someone else's change.
pub const VISIBLE_CAP_MS: f64 = 2000.0;

/// One `telemetry.report` command record, on the recording axis.
pub struct Decision {
    pub command_id: String,
    /// The capture time of the frame the server decided from.
    pub capture: f64,
    /// `capture + capture_to_ready_ms`.
    pub ready: f64,
    pub took_ms: f64,
    pub execution_ms: Option<f64>,
}

/// Capture NTP times and their recording-axis times, from the `video.h264` rows, sorted by NTP.
#[derive(Default)]
pub struct Frames(Vec<(f64, f64)>);

impl Frames {
    /// `video` holds each row's capture NTP ms, capture `mono_ns` and row time (ms); `rec_ns` is the
    /// recorder's origin on the mono clock, from `e2e.clock_origin`.
    pub fn new(video: &[(f64, Option<i64>, f64)], rec_ns: Option<i64>) -> Self {
        #[allow(clippy::cast_precision_loss)]
        let at = |mono: Option<i64>, row: f64| mono.zip(rec_ns).map_or(row, |(mono, rec)| (mono - rec) as f64 / 1e6);
        let mut frames: Vec<(f64, f64)> = video.iter().map(|&(ntp, mono, row)| (ntp, at(mono, row))).collect();
        frames.sort_by(|a, b| a.0.total_cmp(&b.0));
        Self(frames)
    }

    /// The recording-axis time of capture NTP `ntp`, from the nearest frame.
    pub fn at(&self, ntp: f64) -> Option<f64> {
        let i = self.0.partition_point(|f| f.0 < ntp);
        let near = [i.checked_sub(1).and_then(|p| self.0.get(p)), self.0.get(i)];
        let (fntp, t) = near.into_iter().flatten().min_by(|a, b| (a.0 - ntp).abs().total_cmp(&(b.0 - ntp).abs()))?;
        Some(t + (ntp - fntp))
    }
}

pub fn decisions(messages: &[Message], frames: &Frames) -> Vec<Decision> {
    let reports = messages.iter().filter(|m| !m.incoming && m.kind == "telemetry.report");
    let records = reports.flat_map(|m| m.data["records"].as_array().cloned().unwrap_or_default());
    records
        .filter(|r| r["type"] == "command")
        .filter_map(|r| {
            let d = &r["data"];
            let capture = frames.at(d["input_video_capture_ntp_ms"].as_f64()?)?;
            let took_ms = d["capture_to_ready_ms"].as_f64()?;
            Some(Decision {
                command_id: d["command_id"].as_str()?.to_owned(),
                capture,
                ready: capture + took_ms,
                took_ms,
                execution_ms: d["execution_ms"].as_f64(),
            })
        })
        .collect()
}

/// `computer.click` and the like, by command id, from the `computer.commands` updates.
pub fn command_types(messages: &[Message]) -> BTreeMap<String, String> {
    let mut types = BTreeMap::new();
    for m in messages.iter().filter(|m| m.incoming && m.kind == "computer.commands") {
        for u in m.data["updates"].as_array().map_or_default(Vec::as_slice) {
            let kind = u["command"]["type"].as_str().or_else(|| u["command_type"].as_str()).or_else(|| u["preview"]["type"].as_str());
            if let (Some(id), Some(kind)) = (u["command_id"].as_str(), kind) {
                types.entry(id.to_owned()).or_insert_with(|| kind.to_owned());
            }
        }
    }
    types
}

/// Drops a `visible_change` that came after the next action of the same kind started, or later than
/// [`VISIBLE_CAP_MS`]: the change was not this action's.
pub fn window_visible(actions: &mut [Action]) {
    let starts: Vec<(String, f64)> = actions.iter().filter_map(|a| Some((a.kind.clone(), a.at("received")?))).collect();
    for a in actions.iter_mut() {
        let (Some(seen), Some(start)) = (a.visible_change, a.at("received")) else { continue };
        let next = starts.iter().filter(|(kind, t)| *kind == a.kind && *t > start).map(|(_, t)| *t).fold(f64::INFINITY, f64::min);
        if seen < start || seen > next.min(start + VISIBLE_CAP_MS) {
            a.visible_change = None;
            a.superseded = true;
        }
    }
}

/// For each action, the time since our latest result before it arrived.
pub fn gaps(actions: &[Action], messages: &[Message]) -> Vec<(usize, f64, f64)> {
    let results: Vec<f64> = messages.iter().filter(|m| !m.incoming && m.kind == "computer.command.results").map(|m| m.t).collect();
    let mut gaps = Vec::new();
    for (i, a) in actions.iter().enumerate() {
        let Some(arrived) = a.at("received") else { continue };
        if let Some(last) = results.iter().copied().filter(|t| *t < arrived).reduce(f64::max) {
            gaps.push((i, last, arrived));
        }
    }
    gaps
}

/// One cycle per action that has a next action of the same type: its start, the next start, and
/// how much of the span we held any command (the union of received → result).
pub fn cycles(actions: &[Action]) -> BTreeMap<String, Vec<(f64, f64, f64)>> {
    let mut busy: Vec<(f64, f64)> = actions.iter().filter_map(|a| Some((a.at("received")?, a.result()?))).collect();
    busy.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut order: Vec<(&str, f64)> = actions.iter().filter_map(|a| Some((a.label(), a.at("received")?))).collect();
    order.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut cycles: BTreeMap<String, Vec<(f64, f64, f64)>> = BTreeMap::new();
    for (i, (kind, start)) in order.iter().enumerate() {
        let Some((_, next)) = order.iter().skip(i + 1).find(|(k, _)| k == kind) else { continue };
        let ours = held(&busy, *start, *next);
        cycles.entry((*kind).to_owned()).or_default().push((*start, *next, ours));
    }
    cycles
}

/// The length of the union of `spans` inside `[from, to)`; `spans` sorted by start.
fn held(spans: &[(f64, f64)], from: f64, to: f64) -> f64 {
    let (mut total, mut reach) = (0.0, from);
    for &(a, b) in spans {
        let (a, b) = (a.max(reach), b.min(to));
        if b > a {
            total += b - a;
            reach = b;
        }
    }
    total
}
