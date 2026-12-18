//! Task 38's inspect calibration (Open question 15): does the real server take an inspect still
//! above the H.264 level the offer names (`42e01f`, level 3.1)? The recorded Mac's 1376×890 still
//! was level 3.2 and was taken (`real-server-highres-143`); with `geom::INSPECT_BUDGET` a 4K
//! display at 100 % or 150 % sends a 1920×1080 still, level 4.0, which nothing recorded covers.
//!
//! The live run (`calibrate.rs`, Windows) asks the real model to read a code too small for the
//! context picture on the golden inspect page, scores the run with the `highres-143` checks
//! (`golden_live`, rules 6 and 7) and gives each run a [`Verdict`]. [`decision_line`] turns the runs on
//! one display into an acceptance result for the owner.

use portos_skydive_media::geom::inspect_size;
use portos_skydive_media::nal::level_for;
use portos_skydive_media::{CONTEXT_FPS, Size};
use serde_json::{Value, json};

use super::golden_live::inspect_ids;

/// The golden inspect page (`tests/fixtures/inspect.html`): a six-character code in 7 px grey
/// text in the bottom right corner, a box to type it in, and the page's own log (`ready` with the
/// code, `answer` with what was typed).
const PAGE: &str = include_str!("../fixtures/inspect.html");
/// The page's window title.
pub const TITLE: &str = "Golden Inspect";

/// Set up the served HTML with the trial's code in the page body and a blank answer field.
/// The three trials draw from disjoint first-letter ranges, even for identical draws.
pub fn page(trial: usize, draws: [u8; 6]) -> String {
    const LETTERS: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
    assert!((1..=3).contains(&trial), "expected one of the three calibration trials");
    let first = 10 * (trial - 1);
    let pick = |letters: &[u8], draw: u8| char::from(letters[usize::from(draw) % letters.len()]);
    let [head, tail @ ..] = draws;
    let code: String = std::iter::once(pick(&LETTERS[first..first + 10], head)).chain(tail.map(|draw| pick(LETTERS, draw))).collect();
    PAGE.replace("{{TRIAL}}", &trial.to_string()).replace("{{CODE}}", &code)
}
/// What the run asks.
pub const PROMPT: &str = "Read the six-character code printed in tiny grey text in the bottom right corner of this page. \
    Use inspect to see it in high resolution, then type the code into the box on the page and press Enter.";
/// The level the offer names (`42e01f`).
pub const OFFER_LEVEL: u8 = 31;
/// The highest level a still the server took has had (`highres-143`'s 1376×890).
pub const RECORDED_LEVEL: u8 = 32;

/// The still a display gets, and its H.264 level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Still {
    pub size: Size,
    pub level: u8,
}

/// The still `geom::inspect_size` gives a `w`×`h` display at `dpi` (96 is 100 %).
pub fn still_for(w: u32, h: u32, dpi: u32) -> Still {
    let (sw, sh) = inspect_size(w, h, f64::from(dpi.max(1)) / f64::from(portos_skydive_media::BASE_DPI));
    still_of(Size::new(sw, sh))
}

/// A still of `size`, and its level (the encoder's rule: the lowest that fits at 30 fps).
pub fn still_of(size: Size) -> Still {
    Still { size, level: level_for(size, CONTEXT_FPS) }
}

/// One run's answer to the question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    NoInspect,
    NotSent,
    Accepted,
    /// Missing or contradictory evidence, including local timeouts.
    Inconclusive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResultKind {
    Succeeded,
    Skipped,
    Timeout,
    Other,
}

pub struct Attempt {
    id: Value,
    armed: bool,
    pub still: Option<Still>,
    pub acknowledged: bool,
    result: ResultKind,
}

impl Attempt {
    pub const fn result_label(&self) -> &'static str {
        match self.result {
            ResultKind::Succeeded => "succeeded",
            ResultKind::Skipped => "skipped",
            ResultKind::Timeout => "inspection_timeout",
            ResultKind::Other => "missing_or_other",
        }
    }

    fn accepted(&self, expected: Size) -> bool {
        self.still.is_some_and(|still| still.size == expected) && self.acknowledged && self.result == ResultKind::Succeeded
    }
}

fn observation(line: &Value, kind: &str) -> bool {
    line["signal"] == "observation" && line["type"] == kind
}

fn accepted_frame<'a>(trace: &'a [Value], request: &Value) -> Option<(&'a Value, &'a [Value])> {
    let mut candidates = trace.iter().enumerate().filter_map(|(index, l)| {
        if !observation(l, "inspect_candidate") || &l["data"]["request"] != request {
            return None;
        }
        let rtp = l["data"]["rtp_time"].as_u64()?;
        let written =
            trace.get(index + 1..)?.iter().position(|w| observation(w, "video_written") && w["data"]["rtp_time"].as_u64() == Some(rtp))?;
        Some((&l["data"], trace.get(index + 2 + written..)?))
    });
    let candidate = candidates.next()?;
    candidates.next().is_none().then_some(candidate)
}

fn measured_still(data: &Value) -> Option<Still> {
    if data["idr"] != true {
        return None;
    }
    let sps = &data["sps"];
    let w = u32::try_from(sps["w"].as_u64()?).ok()?;
    let h = u32::try_from(sps["h"].as_u64()?).ok()?;
    let level = u8::try_from(sps["level"].as_u64()?).ok()?;
    Some(Still { size: Size::new(w, h), level })
}

fn inspect_result<'a>(line: &'a Value, id: &Value) -> Option<&'a Value> {
    if line["signal"] != "client_out" || line["type"] != "computer.command.results" {
        return None;
    }
    line["data"]["results"].as_array()?.iter().find(|r| &r["command_id"] == id)
}

fn attempt(id: Value, trace: &[Value], after_ready: usize) -> Attempt {
    if !id.is_string() {
        return Attempt { id, armed: false, still: None, acknowledged: false, result: ResultKind::Other };
    }
    let result_at =
        trace.iter().enumerate().skip(after_ready).find(|(_, l)| inspect_result(l, &id).is_some()).map_or(trace.len(), |(index, _)| index);
    let result = match trace.get(result_at).and_then(|l| inspect_result(l, &id)) {
        Some(r) if r["status"] == "succeeded" => ResultKind::Succeeded,
        Some(r) if r["status"] == "skipped" => ResultKind::Skipped,
        Some(r) if r["status"] == "failed" && r["code"] == "inspection_timeout" => ResultKind::Timeout,
        _ => ResultKind::Other,
    };
    let arm = trace[..result_at]
        .iter()
        .enumerate()
        .skip(after_ready)
        .find_map(|(index, l)| (observation(l, "inspect_armed") && l["data"]["command_id"] == id).then_some(index));
    let mut a = Attempt { id, armed: arm.is_some(), still: None, acknowledged: false, result };
    // The inspect system can report inspection_pending after an arm reaches its queue.
    if result == ResultKind::Skipped {
        return a;
    }
    let Some(arm) = arm else { return a };
    let request = &trace[arm]["data"]["request"];
    if trace.iter().filter(|l| observation(l, "inspect_armed") && &l["data"]["request"] == request).count() != 1 {
        return a;
    }
    let Some((data, later)) = accepted_frame(&trace[arm + 1..result_at], request) else { return a };
    a.still = measured_still(data);
    a.acknowledged = data["capture"].as_u64().is_some_and(|capture| {
        later.iter().any(|l| {
            l["signal"] == "client_in"
                && l["type"] == "computer.inspect.started"
                && l["data"]["input_video_capture_ntp_ms"].as_u64().is_some_and(|ack| capture.abs_diff(ack) <= 1)
        })
    });
    a
}

pub fn attempts(trace: &[Value]) -> Vec<Attempt> {
    trace.iter().enumerate().flat_map(|(index, line)| inspect_ids(line).into_iter().map(move |id| attempt(id, trace, index + 1))).collect()
}

/// Rule 7 derives recorder lines from a command's observed still, acknowledgement and result.
pub fn with_inspect_log(trace: &[Value]) -> Vec<Value> {
    let mut out = trace.to_vec();
    for a in attempts(trace) {
        let line = |kind: &str, data: Value| json!({"signal": "client_log", "kind": kind, "data": data});
        if let Some(s) = a.still {
            out.push(line("inspect_frame", json!({"w": s.size.width, "h": s.size.height, "level": s.level, "id": a.id})));
            if a.acknowledged {
                out.push(line("inspect_started_highres_ok", json!({"id": a.id})));
                if a.result == ResultKind::Succeeded {
                    out.push(line("inspect_succeeded", json!({"id": a.id})));
                }
            }
        }
        if a.result == ResultKind::Timeout {
            out.push(line("inspect_timeout", json!({"id": a.id})));
        }
    }
    out
}

/// Whether an inspect the model asked for has its result (whatever it is).
pub fn answered(trace: &[Value]) -> bool {
    let ids: Vec<Value> = trace.iter().flat_map(inspect_ids).collect();
    let results = trace.iter().filter(|l| l["signal"] == "client_out" && l["type"] == "computer.command.results");
    results.flat_map(|l| l["data"]["results"].as_array().cloned().unwrap_or_default()).any(|r| ids.contains(&r["command_id"]))
}

/// Every ready command needs a clean skip or a correctly sized IDR with its acknowledgement and result.
pub fn verdict(attempts: &[Attempt], expected: Size, dropped: u64) -> Verdict {
    if dropped > 0 {
        return Verdict::Inconclusive;
    }
    if attempts.is_empty() {
        return Verdict::NoInspect;
    }
    let accepted = |a: &Attempt| a.accepted(expected);
    if attempts.iter().any(accepted) && attempts.iter().all(|a| accepted(a) || a.result == ResultKind::Skipped) {
        Verdict::Accepted
    } else if attempts.iter().all(|a| !a.armed) {
        Verdict::NotSent
    } else {
        Verdict::Inconclusive
    }
}

pub struct TrialResult {
    pub level: Option<u8>,
    pub code_read: bool,
    pub verdict: Verdict,
    pub failed: Vec<String>,
    pub stuck_keys: usize,
    pub left_held: bool,
    pub dropped: u64,
}

impl TrialResult {
    pub fn passes(&self) -> bool {
        self.code_read
            && self.verdict == Verdict::Accepted
            && self.failed.is_empty()
            && self.stuck_keys == 0
            && !self.left_held
            && self.dropped == 0
    }
}

/// Whether these three runs established support above the known-good level.
pub fn decision_line(runs: &[TrialResult]) -> &'static str {
    if runs.len() == 3 && runs.iter().all(|r| r.passes() && r.level.is_some_and(|l| l > RECORDED_LEVEL)) {
        "keep: all three trials passed with stills above level 3.2"
    } else {
        "undecided: need three passing trials above level 3.2 or independent evidence of a server rejection"
    }
}

pub struct Challenge<'a> {
    id: &'a str,
    code: &'a str,
}

impl<'a> Challenge<'a> {
    /// Takes the page's challenge once before the prompt, with an empty answer field.
    pub fn ready(log: &'a [Value]) -> Option<Self> {
        let ready = log.iter().rev().find(|r| r["app"] == "inspect" && r["event"] == "ready")?;
        if ready["empty"] != true {
            return None;
        }
        Some(Self { id: ready["challenge"].as_str()?, code: ready["code"].as_str()? })
    }

    /// Only submissions from this page load can satisfy its code.
    pub fn code_read(&self, submissions: &[Value]) -> bool {
        submissions
            .iter()
            .filter(|r| r["app"] == "inspect" && r["event"] == "answer" && r["challenge"] == self.id)
            .filter_map(|r| r["text"].as_str())
            .any(|t| t.trim().trim_start_matches("code").trim().eq_ignore_ascii_case(self.code))
    }
}
