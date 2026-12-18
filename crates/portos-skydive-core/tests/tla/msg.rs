//! The walks' actions and the server messages they send.

use serde_json::{Value, json};

use super::ntp;

pub const CREATED: &str = r#"{"type":"session.created","event_id":"evt:1","session":{"id":"sess_1","state_revision":11144,"window_index":0,"history":{"number":91,"id":"hist:1"},"tools":[]}}"#;
/// A `session.created` for another window: the session request does not match it.
pub const CREATED_OTHER: &str = r#"{"type":"session.created","event_id":"evt:2","session":{"id":"sess_2","state_revision":11144,"window_index":1,"history":{"number":91,"id":"hist:1"},"tools":[]}}"#;

/// A command in a batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmd {
    Press,
    Sleep(u64),
    Inspect,
    /// `computer.confirm` for this many ms; its action text is the command id.
    Confirm(u64),
    ConfirmCancel,
}

impl Cmd {
    fn json(self, id: &str) -> Value {
        match self {
            Self::Press => json!({"type": "computer.press", "key": "a"}),
            Self::Sleep(ms) => json!({"type": "computer.sleep", "ms": ms}),
            Self::Inspect => json!({"type": "computer.inspect"}),
            Self::Confirm(ms) => json!({"type": "computer.confirm", "at": [0, 0], "ms": ms, "action": id}),
            Self::ConfirmCancel => json!({"type": "computer.confirm.cancel"}),
        }
    }
}

/// What a walk step did; the step list a failing seed prints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    /// The data channel opened and `session.created` arrived.
    Open,
    DcOpenOnly,
    CreatedAgain,
    /// `session.created` that does not match the request (`protocol_error`).
    CreatedOther,
    UserStop,
    Hangup,
    TransportLost,
    ServerClosed,
    UnknownType,
    UserText(u64),
    /// `input.accepted` on the inference transport.
    Receipt {
        client: String,
        sub: Option<String>,
    },
    /// `input.accepted` on another transport (the model's `BadDelivery`).
    BadDelivery,
    /// `computer.commands` with the next `batch_seq`.
    Batch {
        seq: u64,
        cmds: Vec<(String, Cmd)>,
        capture: u64,
    },
    /// `computer.commands` with a gap or a repeat.
    BadBatch {
        seq: u64,
        id: String,
    },
    /// An inline `memory.update`.
    Update {
        uid: Option<String>,
        base: u64,
    },
    /// One `memory.update` chunk; `payload_uid` is the `update_id` inside the joined bytes.
    Chunk {
        uid: String,
        index: u32,
        count: u32,
    },
    StorePause,
    StoreResume,
    StoreFailNext,
    /// The store's `StoreFailed` answer arrives: queued by the walk at its stamp once the fake
    /// store has scheduled it, not an action the walk takes.
    StoreFailed,
    /// `computer.inspect.started`.
    Started(Option<u64>),
    /// `telemetry.frame`.
    Frame(u64),
    /// Tab on the review card.
    ReviewTab,
    /// The loop ran late: no tick from `from` until this step's tick, so the backlog lands at once.
    Late {
        from: u64,
    },
}

/// `computer.commands` with `ready` updates for `cmds`, captured at `capture` (NTP ms).
pub fn batch(seq: u64, cmds: &[(String, Cmd)], capture: u64) -> String {
    let ups: Vec<Value> = cmds
        .iter()
        .map(|(id, c)| json!({"op": "ready", "command_id": id, "command": c.json(id), "input_video_capture_ntp_ms": capture}))
        .collect();
    json!({"type": "computer.commands", "event_id": format!("b{seq}"), "batch_seq": seq, "updates": ups}).to_string()
}

pub fn update_obj(uid: Option<&str>, base: u64) -> Value {
    let mut v = json!({"base_revision":base,"next_task_id":209,"upsert_tasks":[],"delete_task_ids":[],
        "upsert_items":[{"id":"item","created":base}],"upsert_files":[],"delete_file_ids":[]});
    if let Some(uid) = uid {
        v["update_id"] = json!(uid);
    }
    v
}

pub fn update(uid: Option<&str>, base: u64) -> String {
    json!({"type":"memory.update","event_id":"evt:u","update":update_obj(uid, base)}).to_string()
}

pub fn chunk(uid: &str, index: u32, count: u32, data: &str) -> String {
    json!({"type":"memory.update","event_id":"evt:c","chunk":{"update_id":uid,"index":index,"count":count,"data":data}}).to_string()
}

pub fn receipt(client: &str, sub: Option<&str>, delivery: &str) -> String {
    let mut v = json!({"type": "input.accepted", "delivery": delivery, "client_event_id": client});
    if let Some(sub) = sub {
        v["submission_id"] = json!(sub);
    }
    v.to_string()
}

pub fn started(capture: Option<u64>) -> String {
    let mut v = json!({"type": "computer.inspect.started"});
    if let Some(c) = capture {
        v["input_video_capture_ntp_ms"] = json!(c);
    }
    v.to_string()
}

pub fn frame(n: u64, capture: u64) -> String {
    json!({"type": "telemetry.frame", "frame_id": n, "input_video_capture_ntp_ms": capture}).to_string()
}

/// Standard base64 with padding.
pub fn b64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = c.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= c.len() {
                out.push(char::from(ABC[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A capture time `ago` ms before the tick at `at`.
pub const fn capture(at: u64, ago: u64) -> u64 {
    ntp(at) - ago
}
