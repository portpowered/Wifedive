//! The summary tables and the JSON the page draws.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::model::{ACK_STAMPS, Action, CATEGORIES, Model, SEND_REASONS, STAMPS};
use super::server;

const PERCENT: f64 = 100.0;
const RANKS: usize = 100;
const MEDIAN: usize = 50;
const P90: usize = 90;
const P95: usize = 95;
const P99: usize = 99;

/// Count, mean, median, p90, p95, p99 and max (p100) of durations in milliseconds; percentiles by nearest rank.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spread {
    pub count: usize,
    pub avg: f64,
    pub median: f64,
    pub p90: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

impl Spread {
    pub fn of(values: &[f64]) -> Option<Self> {
        let values = finite_sorted(values.to_vec());
        let rank = |p: usize| values.get((values.len() * p).div_ceil(RANKS).saturating_sub(1)).copied();
        #[allow(clippy::cast_precision_loss)]
        let avg = values.iter().sum::<f64>() / values.len() as f64;
        Some(Self {
            count: values.len(),
            avg,
            median: rank(MEDIAN)?,
            p90: rank(P90)?,
            p95: rank(P95)?,
            p99: rank(P99)?,
            max: *values.last()?,
        })
    }
}

fn finite_sorted(mut values: Vec<f64>) -> Vec<f64> {
    values.retain(|v| v.is_finite());
    values.sort_by(f64::total_cmp);
    values
}

/// One table row: what it measures, its durations (finite, sorted), their spread, and for a cycle
/// the share of it we held a command.
pub struct Row {
    pub name: String,
    pub values: Vec<f64>,
    pub spread: Option<Spread>,
    pub share: Option<f64>,
}

impl Row {
    fn new(name: impl Into<String>, values: Vec<f64>) -> Self {
        let values = finite_sorted(values);
        Self { name: name.into(), spread: Spread::of(&values), values, share: None }
    }
}

/// The page's tables. `ack`: receive → our answer sent, per operation. `visible`: receive → first
/// visible change (a frame, or the overlay's `presented` for ink), only for operations that have one;
/// `visible_input` the same operations measured from `input_first`; `unmeasured` the command types with
/// no visible evidence, each with why. `server` and `cycles`: the server's side.
pub struct Tables {
    pub ack: Vec<Row>,
    pub visible: Vec<Row>,
    pub visible_input: Vec<Row>,
    pub unmeasured: Vec<String>,
    /// Client: receive → first input, per command type.
    pub wait: Vec<Row>,
    /// Agent: the frame it decided on → its command arriving, per command type.
    pub frame: Vec<Row>,
    /// Agent: the frame it decided on → the command ready (its decision), per command type.
    pub decision: Vec<Row>,
    /// Agent: our last result → its next command, per command type.
    pub gap: Vec<Row>,
    /// Agent: our visible change → the next command to arrive after it, per command type of our action.
    pub react: Vec<Row>,
    pub cycles: Vec<Row>,
    /// Paced frames' composition → send and send-slot wait (taken from capture → encoder), by why
    /// they went out, the frames' stages, and the ICE round trips.
    pub video: Vec<Row>,
    /// Inputs whose change landed on the predicted composite, and all inputs predicted.
    pub predictions: (usize, usize),
    /// The response cycle by owner and our time by stage, per kind of action.
    pub breakdowns: super::breakdown::Breakdowns,
}

/// One row per command type (`computer.click`), and last one mixing them when there is more than one,
/// of `value(action index, action)`; rows with no values are left out.
fn by_type(model: &Model, value: impl Fn(usize, &Action) -> Option<f64>) -> Vec<Row> {
    let mut kinds: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    let mut all = Vec::new();
    for (i, a) in model.actions.iter().enumerate() {
        let entry = kinds.entry(a.label()).or_default();
        if let Some(v) = value(i, a) {
            entry.push(v);
            all.push(v);
        }
    }
    let mixes = kinds.len() > 1;
    let mut rows: Vec<Row> = kinds.into_iter().map(|(name, values)| Row::new(name, values)).collect();
    if mixes {
        rows.push(Row::new("all commands (mixes types)", all));
    }
    rows.retain(|r| r.spread.is_some());
    rows
}

fn since(a: &Action, at: Option<f64>) -> Option<f64> {
    Some(at? - a.at("received")?)
}

pub fn tables(model: &Model) -> Tables {
    let mut kinds: BTreeMap<&str, Vec<&Action>> = BTreeMap::new();
    for a in &model.actions {
        kinds.entry(a.label()).or_default().push(a);
    }
    let all: Vec<&Action> = model.actions.iter().collect();
    let mut operations: Vec<(String, &[&Action])> = kinds.iter().map(|(kind, actions)| ((*kind).to_owned(), actions.as_slice())).collect();
    if kinds.len() > 1 {
        operations.push(("all commands".into(), &all));
    }
    let durations = |actions: &[&Action], to: fn(&Action) -> Option<f64>| actions.iter().filter_map(|a| since(a, to(a))).collect();
    let mut ack: Vec<Row> = operations.iter().map(|(name, actions)| Row::new(name.clone(), durations(actions, Action::result))).collect();
    let acked = model.acks.iter().filter_map(|a| Some(a.stamps[4]? - a.stamps[0]?)).collect();
    ack.push(Row::new("memory.update → memory.updated", acked));
    ack.retain(|r| r.spread.is_some());
    let (mut visible, mut visible_input) = (Vec::new(), Vec::new());
    let mut unmeasured = Vec::new();
    for (name, actions) in &operations {
        let from_received: Vec<f64> = actions.iter().filter_map(|a| Some(a.shown()?.0 - a.at("received")?)).collect();
        let from_input = actions.iter().filter_map(|a| Some(a.shown()?.0 - a.at("input_first")?)).collect();
        let mixes = name == "all commands";
        if from_received.is_empty() {
            if !mixes {
                let why = if name.ends_with("move") { "cursor not captured" } else { "no frame or presented stamp" };
                unmeasured.push(format!("{name} ({why})"));
            }
            continue;
        }
        let presented = actions.iter().filter_map(|a| a.shown()).all(|(_, p)| p);
        let label = match (mixes, presented) {
            (true, _) => "all commands (mixes types)".to_owned(),
            (false, true) => format!("{name} (presented on overlay)"),
            (false, false) => name.clone(),
        };
        // The rows above take any new composite (the cursor, the avatar); this one only the change
        // the action's own check accepts, where it was recorded.
        let app: Vec<f64> = actions.iter().filter_map(|a| Some(a.app_change? - a.at("received")?)).collect();
        let app_input = actions.iter().filter_map(|a| Some(a.app_change? - a.at("input_first")?)).collect();
        visible.push(Row::new(label.clone(), from_received));
        visible_input.push(Row::new(label.clone(), from_input));
        if !app.is_empty() {
            visible.push(Row::new(format!("{label}: app-specific change"), app));
            visible_input.push(Row::new(format!("{label}: app-specific change"), app_input));
        }
    }

    let wait = by_type(model, |_, a| Some(a.at("input_first")? - a.at("received")?));
    let index: BTreeMap<&str, usize> = model.actions.iter().enumerate().filter_map(|(i, a)| Some((a.command_id.as_deref()?, i))).collect();
    let frame_of: BTreeMap<usize, f64> =
        model.decisions.iter().filter_map(|d| Some((*index.get(d.command_id.as_str())?, d.capture))).collect();
    let frame = by_type(model, |i, a| Some(a.at("received")? - frame_of.get(&i)?));
    let took: BTreeMap<usize, f64> = model.decisions.iter().filter_map(|d| Some((*index.get(d.command_id.as_str())?, d.took_ms))).collect();
    let decision = by_type(model, |i, _| took.get(&i).copied());
    let gaps: BTreeMap<usize, f64> =
        server::gaps(&model.actions, &model.messages).into_iter().map(|(i, from, to)| (i, to - from)).collect();
    let gap = by_type(model, |i, _| gaps.get(&i).copied());
    let mut arrivals: Vec<f64> = model.actions.iter().filter_map(|a| a.at("received")).collect();
    arrivals.sort_by(f64::total_cmp);
    let react = by_type(model, |_, a| {
        let shown = a.shown()?.0;
        Some(arrivals.iter().copied().find(|t| *t > shown)? - shown)
    });
    let cycles = server::cycles(&model.actions)
        .into_iter()
        .map(|(kind, cycles)| {
            let (span, ours) = cycles.iter().fold((0.0, 0.0), |(span, ours), (from, to, held)| (span + to - from, ours + held));
            Row {
                share: (span > 0.0).then(|| PERCENT * ours / span),
                ..Row::new(format!("{kind} → next {kind}"), cycles.iter().map(|(a, b, _)| b - a).collect())
            }
        })
        .collect();
    let sent = |reason: &str| model.sends.iter().filter(|(r, _)| r == reason).map(|(_, ms)| *ms).collect();
    let frames = |pick: fn(&super::model::FrameTimes) -> Option<f64>| model.frames.iter().filter_map(pick).collect();
    // The send-slot wait (taken from capture → encoder, new pictures) by why the frame went out.
    let slot = |reason: &str| model.frames.iter().filter(|f| f.reason == Some(reason)).filter_map(|f| f.arrived_to_encoder).collect();
    let mut video: Vec<Row> = SEND_REASONS.iter().map(|r| Row::new(format!("composition → send ({r})"), sent(r))).collect();
    video.extend([
        Row::new("capture → send (every frame)", frames(|f| f.capture_to_send)),
        Row::new("capture → encoder", frames(|f| f.capture_to_encoder)),
        Row::new("composition → taken from capture (new pictures)", frames(|f| f.composed_to_arrived)),
        Row::new("taken from capture → encoder (new pictures)", frames(|f| f.arrived_to_encoder)),
    ]);
    video.extend(SEND_REASONS.iter().map(|r| Row::new(format!("taken from capture → encoder ({r})"), slot(r))));
    video.extend([
        Row::new("encode", frames(|f| f.encode)),
        Row::new("encoded → send", frames(|f| f.encoded_to_send)),
        Row::new("ICE round trip", model.rtt.iter().map(|(_, ms)| *ms).collect()),
    ]);
    video.retain(|r| r.spread.is_some());
    let predictions = (model.predictions.iter().filter(|hit| **hit).count(), model.predictions.len());
    let breakdowns = super::breakdown::breakdowns(model);
    Tables { ack, visible, visible_input, unmeasured, wait, frame, decision, gap, react, cycles, video, predictions, breakdowns }
}

/// What a message is about, for its tooltip.
fn label(m: &super::model::Message) -> String {
    let mut ids = Vec::new();
    if let Some(seq) = m.data["batch_seq"].as_u64() {
        ids.push(format!("batch {seq}"));
    }
    ids.extend(m.commands("updates", None));
    ids.extend(m.commands("results", None));
    ids.extend(m.update_id().map(str::to_owned));
    if let Some(rev) = m.data["revision"].as_u64() {
        ids.push(format!("rev {rev}"));
    }
    ids.join(" ")
}

/// The message lanes that have messages: `in` (server → us) then `out` (us → server), each in
/// [`CATEGORIES`] order.
fn message_lanes(model: &Model) -> Vec<Value> {
    let mut lanes = Vec::new();
    for incoming in [true, false] {
        for cat in CATEGORIES {
            let count = model.messages.iter().filter(|m| m.incoming == incoming && m.category() == cat).count();
            if count > 0 {
                lanes.push(json!({"dir": if incoming { "in" } else { "out" }, "cat": cat, "count": count}));
            }
        }
    }
    lanes
}

fn stamps(names: &[&str], at: &[Option<f64>]) -> serde_json::Map<String, Value> {
    names.iter().zip(at).filter_map(|(k, v)| Some(((*k).to_owned(), json!((*v)?)))).collect()
}

/// One waterfall row per command, in arrival order: the stages as `{stage, from, to}` segments on the
/// recording axis (server → us, our wait, input and answer, result sent → visible) and, when nothing
/// showed, `note` saying why.
pub fn waterfall(model: &Model) -> Vec<Value> {
    let captures: BTreeMap<&str, f64> = model.decisions.iter().map(|d| (d.command_id.as_str(), d.capture)).collect();
    let mut order: Vec<usize> =
        (0..model.actions.len()).filter(|&i| model.actions.get(i).is_some_and(|a| a.at("received").is_some())).collect();
    order.sort_by(|&p, &q| {
        let at = |i: usize| model.actions.get(i).and_then(|a| a.at("received")).unwrap_or(0.0);
        at(p).total_cmp(&at(q))
    });
    order
        .into_iter()
        .filter_map(|i| {
            let a = model.actions.get(i)?;
            let received = a.at("received")?;
            let mut segments = Vec::new();
            let mut seg = |stage: &str, from: f64, to: f64| segments.push(json!({"stage": stage, "from": from, "to": to}));
            if let Some(capture) = a.command_id.as_deref().and_then(|id| captures.get(id)).copied().filter(|c| *c < received) {
                seg("server → us", capture, received);
            }
            let result = a.result().or_else(|| a.at("executed")).unwrap_or(received);
            let input = a.at("input_first").filter(|t| *t >= received && *t <= result);
            if let Some(input) = input {
                seg("received → input", received, input);
            }
            seg("input → result sent", input.unwrap_or(received), result);
            let shown = a.shown();
            if let Some((t, _)) = shown {
                seg(if shown.is_some_and(|(_, p)| p) { "result → presented" } else { "result → visible" }, result.min(t), t);
            }
            let note = shown.is_none().then(|| {
                if a.superseded {
                    "superseded: the change came after the next action started"
                } else if a.label().ends_with("move") {
                    "cursor not captured"
                } else {
                    "unmeasured: no frame or presented stamp"
                }
            });
            Some(json!({"action": i, "label": format!("{} {}", a.label().trim_start_matches("computer."), a.command_id.as_deref().unwrap_or("")).trim_end(), "segments": segments, "note": note}))
        })
        .collect()
}

pub fn page(model: &Model, title: &str) -> Value {
    let messages: Vec<Value> = model
        .messages
        .iter()
        .map(|m| json!({"t": m.t, "in": m.incoming, "log": m.log, "type": m.kind, "cat": m.category(), "label": label(m)}))
        .collect();
    let actions: Vec<Value> = model
        .actions
        .iter()
        .map(|a| {
            json!({
                "kind": a.kind, "type": a.label(), "command_id": a.command_id, "action": a.ordinal, "batch_seq": a.batch_seq,
                "stages_version": a.stages_version,
                "outcome": a.outcome, "stamps": stamps(&STAMPS, &a.stamps), "visible": a.visible(), "extra": a.extra,
            })
        })
        .collect();
    let acks: Vec<Value> = model
        .acks
        .iter()
        .map(|a| json!({"update_id": a.update_id, "revision": a.revision, "stamps": stamps(&ACK_STAMPS, &a.stamps)}))
        .collect();
    let types: BTreeMap<&str, &str> = model.actions.iter().filter_map(|a| Some((a.command_id.as_deref()?, a.label()))).collect();
    let decisions: Vec<Value> = model
        .decisions
        .iter()
        .map(|d| {
            json!({"command_id": d.command_id, "type": types.get(d.command_id.as_str()), "capture": d.capture, "ready": d.ready,
                   "decision": d.took_ms, "execution": d.execution_ms})
        })
        .collect();
    let gaps: Vec<Value> = server::gaps(&model.actions, &model.messages)
        .into_iter()
        .filter_map(|(i, from, to)| {
            let a = model.actions.get(i)?;
            Some(json!({"from": from, "to": to, "type": a.label(), "command_id": a.command_id}))
        })
        .collect();
    let speech: Vec<Value> = model.speech.iter().map(|(turn, start, end)| json!({"turn": turn, "start": start, "end": end})).collect();
    json!({
        "title": title, "legacy": model.legacy, "end": model.end, "message_lanes": message_lanes(model),
        "messages": messages, "actions": actions, "waterfall": waterfall(model), "acks": acks, "speech": speech, "decisions": decisions, "gaps": gaps,
    })
}
