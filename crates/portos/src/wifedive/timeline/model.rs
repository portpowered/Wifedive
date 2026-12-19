//! Reads `index.jsonl` rows into messages, action stages, memory acknowledgements and speech turns,
//! all on the recording's own axis (`dt_ns`, in milliseconds).

use std::collections::BTreeMap;

use serde_json::Value;

use super::server::{self, Decision, Frames};

/// The `e2e.action_stages` stamps, in stage order.
pub const STAMPS: [&str; 18] = [
    "received",
    "decoded",
    "staged",
    "selected",
    "dispatched",
    "decided",
    "input_first",
    "input_last",
    "executed",
    "presented",
    "result_queued",
    "result_sent",
    "frame_captured",
    "frame_composed",
    "frame_arrived",
    "frame_encode_start",
    "frame_encoded",
    "frame_sent",
];
pub const ACK_STAMPS: [&str; 5] = ["received", "applied", "committed", "ack_queued", "ack_sent"];
/// How far a legacy `e2e.batch_received` may sit from its `computer.commands` row.
const LEGACY_MATCH_MS: f64 = 5.0;
const NS_PER_MS: f64 = 1_000_000.0;
const US_PER_MS: f64 = 1_000.0;

/// The turn boundaries of [`Model::boundaries`].
pub const INTERRUPTED: &str = "interrupted in between";
pub const SPOKEN_SUMMARY: &str = "spoken summary in between";
pub const TASK_UPDATE: &str = "task changed in between";

/// The message lanes, in drawing order: what a message is about.
pub const CATEGORIES: [&str; 4] = ["commands", "memory", "telemetry", "control"];

/// Why a paced context frame went out (`send_reason`), in the order the tables list them: a
/// change sent as it arrived (or at the first slot the gap allowed), an input's first picture sent
/// without waiting for its change reading, the steady stream, and a steady slot that carried a
/// forced IDR. Older recordings know only `change` and `steady`.
pub const SEND_REASONS: [&str; 4] = ["change", "after_action", "steady", "keyframe"];

/// One `video.h264` row's stages, in ms.
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameTimes {
    /// Why it went out, one of [`SEND_REASONS`] (absent for an inspect still or an unknown reason).
    pub reason: Option<&'static str>,
    /// The picture's composition time on the recording axis (`composed_mono_ns`, recordings since it was added).
    pub composed: Option<f64>,
    /// A frame that sent an earlier picture again.
    pub repeat: bool,
    /// Written minus composed, signed; first sends of a picture only.
    pub composition_to_send: Option<f64>,
    pub capture_to_send: Option<f64>,
    pub capture_to_encoder: Option<f64>,
    /// New pictures only (absent on repeats and before the fields existed).
    pub composed_to_arrived: Option<f64>,
    pub arrived_to_encoder: Option<f64>,
    pub encode: Option<f64>,
    pub encoded_to_send: Option<f64>,
}

pub struct Message {
    pub t: f64,
    pub incoming: bool,
    /// A `client_log` row (signalling, the data channel opening): ours, drawn with what we send.
    pub log: bool,
    pub kind: String,
    pub data: Value,
}

impl Message {
    /// One of [`CATEGORIES`]: commands and their input acks, memory, telemetry, or session and control.
    pub fn category(&self) -> &'static str {
        let kind = self.kind.as_str();
        if kind.starts_with("computer.") || kind.starts_with("input.") {
            "commands"
        } else if kind.starts_with("memory.") {
            "memory"
        } else if kind.starts_with("telemetry.") {
            "telemetry"
        } else {
            "control"
        }
    }

    /// `command_id`s with `op: ready`, or of `results`.
    pub fn commands(&self, key: &str, op: Option<&str>) -> Vec<String> {
        let items = self.data[key].as_array().map_or_default(Vec::as_slice);
        items.iter().filter(|u| op.is_none_or(|op| u["op"] == op)).filter_map(|u| u["command_id"].as_str().map(str::to_owned)).collect()
    }

    pub fn update_id(&self) -> Option<&str> {
        let d = &self.data;
        d["update_id"].as_str().or_else(|| d["update"]["update_id"].as_str()).or_else(|| d["chunk"]["update_id"].as_str())
    }
}

#[derive(Default)]
pub struct Action {
    pub kind: String,
    /// The protocol command type (`computer.click`), when its `computer.commands` row named it.
    pub command_type: Option<String>,
    pub command_id: Option<String>,
    /// The call-local action ordinal of the `e2e.*` rows.
    pub ordinal: Option<u64>,
    pub batch_seq: Option<u64>,
    pub outcome: Option<String>,
    pub stamps: [Option<f64>; STAMPS.len()],
    /// `e2e.visible_change`, for actions whose stage row names no frame.
    pub visible_change: Option<f64>,
    /// A `visible_change` was seen but belonged to the next action of the kind, or came too late.
    pub superseded: bool,
    /// `e2e.visual_evidence.first_region_ns`: the first change the action's own check accepts, so
    /// app-specific, where the stage row's frame is any new composite (the cursor, the avatar).
    pub app_change: Option<f64>,
    /// An `e2e.visual_evidence` row named this action, so [`Self::app_change`] was looked for.
    pub evidence: bool,
    /// The row's `stages_version` (1 when absent); `None` for actions paired from older rows.
    pub stages_version: Option<u64>,
    /// The executor's injected steps (version 3).
    pub steps: Vec<Step>,
    /// How long it queued behind an earlier command still running (`waited_for.overlap_ns`): 0 when
    /// a version 3 row names none, `None` before version 3.
    pub queued: Option<f64>,
    /// The request turn `e2e.command_ready` attributed it to, when it did.
    pub turn: Option<u64>,
    pub extra: Value,
}

impl Action {
    pub fn at(&self, name: &str) -> Option<f64> {
        STAMPS.iter().position(|s| *s == name).and_then(|i| self.stamps.get(i).copied().flatten())
    }

    /// `computer.click`, or the scheduler's kind when the command type is unknown.
    pub fn label(&self) -> &str {
        self.command_type.as_deref().unwrap_or(&self.kind)
    }

    fn set(&mut self, name: &str, at: Option<f64>) {
        if let Some(stamp) = STAMPS.iter().position(|s| *s == name).and_then(|i| self.stamps.get_mut(i)) {
            *stamp = at;
        }
    }

    pub fn result(&self) -> Option<f64> {
        self.at("result_sent").or_else(|| self.at("result_queued"))
    }

    /// When the change reached the screen: the frame's composition time. Rows before
    /// `stages_version` 2 wrote it as `frame_captured`; since then that is the capture mark.
    pub fn visible(&self) -> Option<f64> {
        self.at("frame_composed").or_else(|| self.at("frame_captured")).or(self.visible_change)
    }

    /// When it first showed: [`Self::visible`], or for ink and other drawings the overlay's `presented`
    /// stamp. The flag is true for that stamp.
    pub fn shown(&self) -> Option<(f64, bool)> {
        self.visible().map(|t| (t, false)).or_else(|| self.at("presented").map(|t| (t, true)))
    }
}

/// One injected input step of an `e2e.action_stages` row (version 3), on the recording axis.
#[derive(Debug, Clone, Default)]
pub struct Step {
    /// `move`, `button_down`, `button_up`, `wheel`, `key_down` and so on.
    pub kind: String,
    /// Its first `SendInput` call started.
    pub send_start: Option<f64>,
    /// Its last `SendInput` call returned.
    pub send_end: Option<f64>,
}

pub struct Ack {
    pub update_id: Option<String>,
    pub revision: Option<u64>,
    pub stamps: [Option<f64>; ACK_STAMPS.len()],
}

#[derive(Default)]
pub struct Model {
    pub messages: Vec<Message>,
    pub actions: Vec<Action>,
    pub acks: Vec<Ack>,
    /// The server's side, from our `telemetry.report` command records.
    pub decisions: Vec<Decision>,
    /// Turn, start and end.
    pub speech: Vec<(u64, f64, Option<f64>)>,
    /// Where one model turn ends and another starts, besides speech: `e2e.interrupted`,
    /// `e2e.spoken_summary`, and each `memory.update` that changes a task (a request starting,
    /// changing or finishing). Time and what it was, sorted by time.
    pub boundaries: Vec<(f64, &'static str)>,
    pub end: f64,
    /// Rows from before `e2e.action_stages` and `e2e.memory_ack`: bars come from the messages.
    pub legacy: bool,
    /// Each paced context frame written: why it went out (one of [`SEND_REASONS`]), and its
    /// composition to send in milliseconds.
    pub sends: Vec<(String, f64)>,
    /// ICE round trips of the selected pair: when (recording axis, if the row had a time), and the
    /// round trip, in milliseconds.
    pub rtt: Vec<(Option<f64>, f64)>,
    /// Each recorded frame's own stages, in ms (recordings since these fields were added).
    pub frames: Vec<FrameTimes>,
    /// Each input's prediction: did its change land on the predicted composite.
    pub predictions: Vec<bool>,
    pub skipped: usize,
}

impl Model {
    pub fn read(rows: impl IntoIterator<Item = Value>) -> Self {
        let mut m = Self::default();
        let mut diagnostics = Vec::new();
        let (mut offset, mut rec_ns, mut video) = (0i64, None, Vec::new());
        let mut composed_mono = Vec::new();
        for row in rows {
            let t = row["dt_ns"].as_f64().map(|ns| ns / NS_PER_MS).or_else(|| row["dt_ms"].as_f64());
            let Some(t) = t else {
                m.skipped += 1;
                continue;
            };
            m.end = m.end.max(t);
            match row["signal"].as_str() {
                Some(dir @ ("client_in" | "client_out" | "client_log")) => m.messages.push(Message {
                    t,
                    incoming: dir == "client_in",
                    log: dir == "client_log",
                    kind: row["type"].as_str().unwrap_or("unknown").to_owned(),
                    data: row["data"].clone(),
                }),
                Some("diagnostic") => {
                    let data = &row["data"];
                    if data["event"] == "e2e.clock_origin" {
                        let n = |k: &str| i64::try_from(data[k].as_u64().unwrap_or(0)).unwrap_or(0);
                        offset = n("mono_ns") - n("rec_ns");
                        rec_ns = Some(n("rec_ns"));
                    }
                    diagnostics.push(row["data"].clone());
                }
                Some("client_media_out") if row["type"] == "video.h264" => {
                    let mark = &row["data"]["capture_mark"];
                    if let Some(ntp) = mark["ntp_ms"].as_f64() {
                        video.push((ntp, mark["mono_ns"].as_i64(), t));
                    }
                    let data = &row["data"];
                    // A repeat (a picture sent again) has no composition → send since this was added.
                    if let (Some(reason), Some(us), false) =
                        (data["send_reason"].as_str(), data["composition_to_send_us"].as_f64(), data["repeat"] == true)
                    {
                        m.sends.push((reason.to_owned(), us / US_PER_MS));
                    }
                    let ms = |k: &str| data[k].as_f64().map(|us| us / US_PER_MS);
                    if data["capture_to_send_us"].is_number() {
                        composed_mono.push(data["composed_mono_ns"].as_i64());
                        m.frames.push(FrameTimes {
                            reason: data["send_reason"].as_str().and_then(|r| SEND_REASONS.into_iter().find(|&k| k == r)),
                            composed: None,
                            repeat: data["repeat"] == true,
                            composition_to_send: ms("composition_to_send_us"),
                            capture_to_send: ms("capture_to_send_us"),
                            capture_to_encoder: ms("capture_to_encoder_us"),
                            composed_to_arrived: ms("composed_to_arrived_us"),
                            arrived_to_encoder: ms("arrived_to_encoder_us"),
                            encode: ms("encode_us"),
                            encoded_to_send: ms("encoded_to_send_us"),
                        });
                    }
                }
                _ => {}
            }
        }
        // Composition times are on the capture mark's clock, whose recording origin is `rec_ns`.
        #[allow(clippy::cast_precision_loss)]
        for (f, mono) in m.frames.iter_mut().zip(composed_mono) {
            f.composed = mono.zip(rec_ns).map(|(mono, rec)| (mono - rec) as f64 / NS_PER_MS);
        }
        // Diagnostic `at_ns` counts from the session clock, `dt_ns` from the recorder's origin.
        #[allow(clippy::cast_precision_loss)]
        let ms = |ns: &Value| ns.as_i64().map(|ns| (ns + offset) as f64 / NS_PER_MS);
        m.diagnostics(&diagnostics, ms);
        m.legacy = !diagnostics.iter().any(|d| d["event"] == "e2e.action_stages" || d["event"] == "e2e.memory_ack");
        if m.legacy {
            m.legacy_actions(&diagnostics, ms);
            m.legacy_acks();
        }
        let tasks = m.messages.iter().filter(|msg| msg.incoming && msg.kind == "memory.update");
        let changed = tasks.filter(|msg| msg.data["update"]["upsert_tasks"].as_array().is_some_and(|t| !t.is_empty()));
        m.boundaries.extend(changed.map(|msg| (msg.t, TASK_UPDATE)));
        m.boundaries.sort_by(|a, b| a.0.total_cmp(&b.0));
        let types = server::command_types(&m.messages);
        for a in &mut m.actions {
            a.command_type = a.command_id.as_ref().and_then(|id| types.get(id)).cloned();
        }
        server::window_visible(&mut m.actions);
        m.decisions = server::decisions(&m.messages, &Frames::new(&video, rec_ns));
        m
    }

    fn diagnostics(&mut self, rows: &[Value], ms: impl Fn(&Value) -> Option<f64>) {
        let mut visible = BTreeMap::new();
        let mut evidence = BTreeMap::new();
        let mut turns: BTreeMap<u64, (Option<f64>, Option<f64>)> = BTreeMap::new();
        let mut ready_turns = BTreeMap::new();
        for d in rows {
            let at = ms(&d["at_ns"]);
            match d["event"].as_str().unwrap_or("") {
                "e2e.speech_start" => turns.entry(d["turn"].as_u64().unwrap_or(0)).or_default().0 = at,
                "e2e.speech_end" => turns.entry(d["turn"].as_u64().unwrap_or(0)).or_default().1 = at,
                "e2e.command_ready" => {
                    ready_turns.insert(d["action"].as_u64(), d["turn"].as_u64());
                }
                "e2e.interrupted" => self.boundaries.extend(at.map(|t| (t, INTERRUPTED))),
                "e2e.spoken_summary" => self.boundaries.extend(at.map(|t| (t, SPOKEN_SUMMARY))),
                "e2e.visible_change" => {
                    visible.insert(d["action"].as_u64(), at);
                }
                "e2e.visual_evidence" => {
                    let first = |key: &str| ms(&d[key]);
                    evidence.insert(d["action"].as_u64(), [first("first_frame_ns"), first("first_change_ns"), first("first_region_ns")]);
                }
                "e2e.action_stages" => self.actions.push(Action {
                    stages_version: Some(d["stages_version"].as_u64().unwrap_or(1)),
                    steps: d["input_steps"].as_array().map_or_default(Vec::as_slice).iter().map(|s| step(s, &ms)).collect(),
                    queued: queued(d),
                    turn: None,
                    evidence: false,
                    kind: d["kind"].as_str().unwrap_or("unknown").to_owned(),
                    command_type: None,
                    command_id: d["command_id"].as_str().map(str::to_owned),
                    ordinal: d["action"].as_u64(),
                    batch_seq: d["batch_seq"].as_u64(),
                    outcome: d["outcome"].as_str().map(str::to_owned),
                    stamps: STAMPS.map(|s| ms(&d["stamps"][format!("{s}_ns")])),
                    visible_change: None,
                    superseded: false,
                    app_change: None,
                    extra: serde_json::json!({
                        "ticks_waited": d["ticks_waited"], "waiting_for": d["waiting_for"], "frame_seq": d["frame_seq"], "waits": d["waits"],
                        "input_steps": d["input_steps"], "waited_for": d["waited_for"],
                    }),
                }),
                "e2e.ice_rtt" => self.rtt.extend(d["rtt_us"].as_f64().map(|us| (at, us / US_PER_MS))),
                "e2e.prediction" => self.predictions.extend(d["hit"].as_bool()),
                "e2e.memory_ack" => self.acks.push(Ack {
                    update_id: d["update_id"].as_str().map(str::to_owned),
                    revision: d["revision"].as_u64(),
                    stamps: ACK_STAMPS.map(|s| ms(&d["stamps"][format!("{s}_ns")])),
                }),
                _ => {}
            }
        }
        for a in &mut self.actions {
            a.turn = ready_turns.get(&a.ordinal).copied().flatten();
            a.visible_change = visible.get(&a.ordinal).copied().flatten();
            if let Some(&[frame, change, region]) = evidence.get(&a.ordinal) {
                a.app_change = region;
                a.evidence = true;
                a.extra["evidence"] = serde_json::json!({ "first_frame": frame, "first_change": change, "first_region": region });
            }
        }
        self.speech = turns.into_iter().filter_map(|(turn, (start, end))| Some((turn, start?, end))).collect();
    }

    /// Before stage rows: `e2e.command_ready`, `e2e.result` and `e2e.visible_change` by action, named
    /// by the `computer.commands` row its batch arrived in.
    fn legacy_actions(&mut self, rows: &[Value], ms: impl Fn(&Value) -> Option<f64>) {
        let event = |name: &'static str| rows.iter().filter(move |d| d["event"] == name);
        let batches: BTreeMap<u64, f64> =
            event("e2e.batch_received").filter_map(|d| Some((d["batch"].as_u64()?, ms(&d["at_ns"])?))).collect();
        let at =
            |name: &'static str, action: u64| event(name).find(|d| d["action"] == action).and_then(|d| ms(&d["at_ns"]).map(|t| (t, d)));
        let event_at = |stage: &str, action: u64| {
            let name = format!("e2e.{stage}");
            rows.iter().find(|d| d["event"] == name.as_str() && d["action"] == action).and_then(|d| ms(&d["at_ns"]))
        };
        let mut taken: BTreeMap<usize, usize> = BTreeMap::new();
        // The `batch` ordinal counts `computer.commands` rows; the time check guards a recording that lost one.
        let batch_rows: Vec<usize> = (0..self.messages.len())
            .filter(|&i| self.messages.get(i).is_some_and(|m| m.incoming && m.kind == "computer.commands"))
            .collect();
        for d in event("e2e.command_ready") {
            let (Some(action), Some(at_ready)) = (d["action"].as_u64(), ms(&d["at_ns"])) else { continue };
            let batch = d["batch"].as_u64();
            let batch_t = batch.and_then(|b| batches.get(&b).copied()).unwrap_or(at_ready);
            let fits = |i: &usize| {
                self.messages.get(*i).is_some_and(|m| {
                    (m.t - batch_t).abs() <= LEGACY_MATCH_MS
                        && m.commands("updates", Some("ready")).len() > taken.get(i).copied().unwrap_or(0)
                })
            };
            let nth = batch.and_then(|b| usize::try_from(b).ok()?.checked_sub(1)).and_then(|k| batch_rows.get(k).copied());
            let row = nth.filter(&fits).or_else(|| batch_rows.iter().copied().find(&fits));
            let command_id = row.and_then(|i| {
                let n = taken.entry(i).or_default();
                *n += 1;
                self.messages.get(i)?.commands("updates", Some("ready")).get(*n - 1).cloned()
            });
            let mut a = Action {
                kind: d["kind"].as_str().unwrap_or("unknown").to_owned(),
                batch_seq: row.and_then(|i| self.messages.get(i)?.data["batch_seq"].as_u64()),
                ordinal: Some(action),
                turn: d["turn"].as_u64(),
                visible_change: at("e2e.visible_change", action).map(|(t, _)| t),
                ..Action::default()
            };
            a.set("received", Some(row.and_then(|i| self.messages.get(i)).map_or(at_ready, |m| m.t)));
            for stage in ["input_first", "input_last"] {
                a.set(stage, event_at(stage, action));
            }
            if let Some((t, r)) = at("e2e.result", action) {
                a.set("executed", Some(t));
                a.outcome = r["outcome"].as_str().map(str::to_owned);
            }
            let sent = command_id.as_deref().and_then(|id| self.answer(id, a.at("received").unwrap_or(0.0)));
            a.set("result_sent", sent);
            a.command_id = command_id;
            self.actions.push(a);
        }
    }

    fn answer(&self, command_id: &str, after: f64) -> Option<f64> {
        let out = self.messages.iter().filter(|m| !m.incoming && m.t >= after && m.kind == "computer.command.results");
        out.into_iter().find(|m| m.commands("results", None).iter().any(|c| c == command_id)).map(|m| m.t)
    }

    /// Before ack rows: each `memory.updated` and the last `memory.update` with its id before it.
    fn legacy_acks(&mut self) {
        for out in self.messages.iter().filter(|m| !m.incoming && m.kind == "memory.updated") {
            let id = out.update_id();
            let received = self.messages.iter().rfind(|m| m.incoming && m.kind == "memory.update" && m.t <= out.t && m.update_id() == id);
            self.acks.push(Ack {
                update_id: id.map(str::to_owned),
                revision: out.data["revision"].as_u64(),
                stamps: [received.map(|m| m.t), None, None, None, Some(out.t)],
            });
        }
    }
}

/// One `input_steps` entry.
fn step(s: &Value, ms: impl Fn(&Value) -> Option<f64>) -> Step {
    Step { kind: s["kind"].as_str().unwrap_or("unknown").to_owned(), send_start: ms(&s["send_start_ns"]), send_end: ms(&s["send_end_ns"]) }
}

/// `waited_for.overlap_ns` in ms; 0 when a version 3 row has none, `None` before version 3.
fn queued(d: &Value) -> Option<f64> {
    const WAITED_FOR_VERSION: u64 = 3;
    if d["stages_version"].as_u64().unwrap_or(1) < WAITED_FOR_VERSION {
        return None;
    }
    #[allow(clippy::cast_precision_loss)]
    Some(d["waited_for"]["overlap_ns"].as_u64().map_or(0.0, |ns| ns as f64 / NS_PER_MS))
}
