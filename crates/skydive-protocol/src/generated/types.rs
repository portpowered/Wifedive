// Generated from api/skydive/ by tests/generate.rs. Do not edit: change the JSON and run
// `PORTOS_UPDATE_PROTOCOL=1 cargo test -p skydive-protocol --test generate`.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::opaque_debug;

/// How hard the model thinks before it acts. Less thinking answers sooner. It is set when the session is created and cannot be changed during a session: start a new one to change it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReasoningEffort {
    /// The least thinking and the fastest reaction.
    #[serde(rename = "minimal")]
    Minimal,
    /// A little thinking. In single measured runs it reacted 50 to 60 ms sooner than `xhigh`.
    #[serde(rename = "low")]
    Low,
    /// A middle setting.
    #[serde(rename = "medium")]
    Medium,
    /// More thinking.
    #[serde(rename = "high")]
    High,
    /// The most thinking. The recorded macOS app always asks for this, and so does this client when no effort is given.
    #[serde(rename = "xhigh")]
    Xhigh,
}

impl ReasoningEffort {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 5] = [Self::Minimal, Self::Low, Self::Medium, Self::High, Self::Xhigh];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 5] = ["minimal", "low", "medium", "high", "xhigh"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "minimal" => Some(Self::Minimal),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" => Some(Self::Xhigh),
            _ => None,
        }
    }
}

/// Which conversation a session starts or continues. The client sends it when it creates the session, and `session.created` must echo every field unchanged.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryCursor<'a> {
    /// The history's id: an upper-case UUID v4 the client makes. A new conversation, and every continuation of an earlier one, takes a new id.
    pub id: Cow<'a, str>,
    /// The session's number on this device. Add 1 for each new session. The ids of history items start with it (`session91/window0/item000012`).
    pub number: u64,
    /// True only to resume the same history after a dropped connection, with the same `id` and `number`. A new or continued conversation sends false. This client has never had a `true` accepted by the live server, so its products always send false.
    pub resume: bool,
    /// How many days the client keeps history items. The recorded app sends 30.
    pub retention_days: u64,
    /// How many history items the server must still fetch with `memory.history.request`. 0 when there are none, or when they are all inline in `state_snapshot.items`.
    pub remaining_items: u64,
    /// Only with `resume: true`: the highest item number the client holds of this history (the N of `session<number>/window0/item<N>`). Leave it out otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_item_sequence: Option<u64>,
}

/// Where a piece of user text came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TextSource {
    /// The user, or the program using the client, typed it.
    #[serde(rename = "typed")]
    Typed,
    /// The server wrote it down from the user's speech.
    #[serde(rename = "spoken_summary")]
    SpokenSummary,
}

impl TextSource {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 2] = [Self::Typed, Self::SpokenSummary];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 2] = ["typed", "spoken_summary"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Typed => "typed",
            Self::SpokenSummary => "spoken_summary",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "typed" => Some(Self::Typed),
            "spoken_summary" => Some(Self::SpokenSummary),
            _ => None,
        }
    }
}

/// Where a task is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TaskState {
    /// Waiting for the model to start it.
    #[serde(rename = "queued")]
    Queued,
    /// The model is working on it.
    #[serde(rename = "active")]
    Active,
    /// Finished.
    #[serde(rename = "done")]
    Done,
}

impl TaskState {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 3] = [Self::Queued, Self::Active, Self::Done];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 3] = ["queued", "active", "done"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Active => "active",
            Self::Done => "done",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "queued" => Some(Self::Queued),
            "active" => Some(Self::Active),
            "done" => Some(Self::Done),
            _ => None,
        }
    }
}

/// One thing the user asked for. The server writes tasks; the client stores and returns them. Keep fields you do not know: they must come back unchanged.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Task<'a> {
    /// The task's number, unique in the client's state. New tasks take `next_task_id`.
    pub id: u64,
    /// What the user asked for, in words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<Cow<'a, str>>,
    /// How the request was given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<TextSource>,
    /// Where the task is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<TaskState>,
    /// True when the task should not be shown to the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
    /// A short title the model gave the task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<Cow<'a, str>>,
    /// The `submission_id` of the `input.text.append` that made the task. Match it to know which of your texts is done. The server may send it back without the UUID's hyphens or in another case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission_id: Option<Cow<'a, str>>,
    /// The id of the history item the request came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_item_id: Option<Cow<'a, str>>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A note the model keeps for itself. Its text is usually encrypted by the server and opaque to the client, which must store and return it byte for byte. Keep fields you do not know.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryFile<'a> {
    /// The file's id.
    pub id: Cow<'a, str>,
    /// The task the file belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_task_id: Option<u64>,
    /// The file's own revision. A later update with the same id replaces the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    /// A title, when it is readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<Cow<'a, str>>,
    /// The text, when it is readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Cow<'a, str>>,
    /// The text, encrypted by the server. The client cannot read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ciphertext: Option<Cow<'a, str>>,
    /// Tasks the file mentions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub referenced_task_ids: Option<Cow<'a, [u64]>>,
    /// History items the file mentions. Keep those items even after they expire. History page 1 leaves this field out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub referenced_item_ids: Option<Cow<'a, [Cow<'a, str>]>>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// What a history item records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HistoryItemKind {
    /// Something the user said or typed.
    #[serde(rename = "user_text")]
    UserText,
    /// Something the model said.
    #[serde(rename = "assistant_text")]
    AssistantText,
    /// The model's thinking. Encrypted.
    #[serde(rename = "reasoning")]
    Reasoning,
    /// A command the model sent.
    #[serde(rename = "command")]
    Command,
    /// What a command returned.
    #[serde(rename = "command_result")]
    CommandResult,
    /// What the model saw. Short lived: do not keep it between sessions.
    #[serde(rename = "observation")]
    Observation,
    /// The header of a picture. Short lived: do not keep it between sessions.
    #[serde(rename = "image_header")]
    ImageHeader,
    /// The server's own prompt. Short lived: do not keep it between sessions.
    #[serde(rename = "system_prompt")]
    SystemPrompt,
}

impl HistoryItemKind {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 8] = [Self::UserText, Self::AssistantText, Self::Reasoning, Self::Command, Self::CommandResult, Self::Observation, Self::ImageHeader, Self::SystemPrompt];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 8] = ["user_text", "assistant_text", "reasoning", "command", "command_result", "observation", "image_header", "system_prompt"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UserText => "user_text",
            Self::AssistantText => "assistant_text",
            Self::Reasoning => "reasoning",
            Self::Command => "command",
            Self::CommandResult => "command_result",
            Self::Observation => "observation",
            Self::ImageHeader => "image_header",
            Self::SystemPrompt => "system_prompt",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "user_text" => Some(Self::UserText),
            "assistant_text" => Some(Self::AssistantText),
            "reasoning" => Some(Self::Reasoning),
            "command" => Some(Self::Command),
            "command_result" => Some(Self::CommandResult),
            "observation" => Some(Self::Observation),
            "image_header" => Some(Self::ImageHeader),
            "system_prompt" => Some(Self::SystemPrompt),
            _ => None,
        }
    }
}

/// One entry of the conversation. The server writes it and usually encrypts it; the client stores it and returns it byte for byte. Keep fields you do not know.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryItem<'a> {
    /// The item's id: `session<number>/window<index>/item<sequence>`.
    pub id: Cow<'a, str>,
    /// What a history item records.
    pub kind: HistoryItemKind,
    /// The tasks the item belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_ids: Option<Cow<'a, [u64]>>,
    /// The item's own revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    /// When it was made, in Unix seconds. History pages are sorted by it, newest first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<f64>,
    /// When the client should forget it, in Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<f64>,
    /// The text, when it is readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<Cow<'a, str>>,
    /// The content, encrypted by the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ciphertext: Option<Cow<'a, str>>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Tasks the client has but did not put in the snapshot. The server fetches them as history page 0. Leave the whole object out when there are none: the server refuses an empty `ids` with `invalid_session`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct DeferredTasks<'a> {
    /// The task ids, highest first. Never empty.
    pub ids: Cow<'a, [u64]>,
    /// The `submission_id`s of those tasks.
    pub submission_ids: Cow<'a, [Cow<'a, str>]>,
    /// How many of them are shown to the user.
    pub visible_count: u64,
    /// How many bytes those tasks take as JSON.
    pub wire_bytes: u64,
}

/// How many files of one task the client has but did not put in the snapshot. The server fetches them as history page 1.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct DeferredFiles {
    /// The task that owns the files.
    pub task_id: u64,
    /// How many files.
    pub count: u64,
}

/// The body of `POST /realtime/sd`: the session to make and the WebRTC offer for its connection.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateSessionRequest<'a> {
    /// What the session is: the device, the conversation, what the client can do and what it remembers. At most 8 MiB as JSON. There is no field for instructions: send them as the first `input.text.append` once `session.created` has arrived.
    pub session: SessionConfig<'a>,
    /// The client's half of the connection.
    pub transport: TransportOffer<'a>,
}

/// The kind of realtime session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SessionType {
    /// A computer-use session: the model watches a video of a screen and sends input commands.
    #[serde(rename = "skydive")]
    Skydive,
}

impl SessionType {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 1] = [Self::Skydive];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 1] = ["skydive"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Skydive => "skydive",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "skydive" => Some(Self::Skydive),
            _ => None,
        }
    }
}

/// What the session is: the device, the conversation, what the client can do and what it remembers. At most 8 MiB as JSON. There is no field for instructions: send them as the first `input.text.append` once `session.created` has arrived.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionConfig<'a> {
    /// The kind of realtime session.
    #[serde(rename = "type")]
    pub kind: SessionType,
    /// The device's id: a UUID that stays the same for one installation.
    pub dot_id: Cow<'a, str>,
    /// Asks for `telemetry.frame` events. The recorded app sends true.
    pub frame_telemetry: bool,
    /// Facts about the screen, as lines of plain text. The first line gives the size of the video picture and of inspect stills, in pixels: `Screen W×H, inspect W×H.` (the sign is U+00D7). Then come the default size of `text1` ink and the default save folder. It is not the place for instructions.
    pub context: Cow<'a, str>,
    /// Which conversation a session starts or continues. The client sends it when it creates the session, and `session.created` must echo every field unchanged.
    pub history: HistoryCursor<'a>,
    /// What the client can do on the computer. The server only sends commands the client says it supports, and replies in `session.created` with the profile it will really use.
    pub computer: ComputerConfig<'a>,
    /// Input that was waiting when the session was made. The recorded app always sends an empty list, so the shape of an entry is not known. Send `[]` and use `input.text.append`.
    pub input: Cow<'a, [Value]>,
    /// What the client remembers: the tasks, notes and, when they fit, the history items of earlier sessions. Send tasks, files and items exactly as the server wrote them. A first run sends revision 0, `next_task_id` 1 and empty lists.
    pub state_snapshot: Cow<'a, Value>,
}

/// The computer the client says it is. The model picks its shortcuts by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ComputerPlatform {
    /// macOS key names and shortcuts (`cmd`, `option`). The only value ever recorded, so clients on other systems send it too and translate the keys.
    #[serde(rename = "macos")]
    Macos,
}

impl ComputerPlatform {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 1] = [Self::Macos];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 1] = ["macos"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Macos => "macos",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "macos" => Some(Self::Macos),
            _ => None,
        }
    }
}

/// What the client can do on the computer. The server only sends commands the client says it supports, and replies in `session.created` with the profile it will really use.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ComputerConfig<'a> {
    /// The computer the client says it is. The model picks its shortcuts by it.
    pub platform: ComputerPlatform,
    /// How hard the model thinks before it acts. This is the one place effort is set.
    pub reasoning_effort: ReasoningEffort,
    /// The client can answer `computer.inspect` with one larger, sharper picture.
    pub inspect: bool,
    /// Optional commands the client supports beside the basic ones.
    pub command_extensions: Cow<'a, [CommandExtension]>,
    /// What the client can draw over the screen.
    pub drawing: DrawingConfig<'a>,
    /// How the client treats time.
    pub timing: TimingConfig,
    /// Parts of a command the client wants while the model is still writing it.
    pub previews: Cow<'a, [PreviewKind]>,
    /// Keys beyond the basic set. The basic set (letters, digits, `cmd`, `enter`, arrows and so on, see `KeyName`) is always allowed.
    pub keyboard: KeyboardConfig<'a>,
}

/// An optional command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CommandExtension {
    /// `computer.confirm` and `computer.confirm.cancel`: show the user an action before it happens.
    #[serde(rename = "confirm")]
    Confirm,
    /// `computer.hangup`: the model may end the session.
    #[serde(rename = "hangup")]
    Hangup,
}

impl CommandExtension {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 2] = [Self::Confirm, Self::Hangup];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 2] = ["confirm", "hangup"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Confirm => "confirm",
            Self::Hangup => "hangup",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "confirm" => Some(Self::Confirm),
            "hangup" => Some(Self::Hangup),
            _ => None,
        }
    }
}

/// What the client can draw over the screen.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct DrawingConfig<'a> {
    /// The kinds of drawing.
    pub supported: Cow<'a, [DrawingFeature]>,
}

/// A kind of drawing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DrawingFeature {
    /// `computer.ink` and `computer.angle`: pens, text, highlighter, selection and eraser.
    #[serde(rename = "ink")]
    Ink,
    /// `computer.annotations.clear`: remove every drawing.
    #[serde(rename = "annotations.clear")]
    AnnotationsClear,
}

impl DrawingFeature {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 2] = [Self::Ink, Self::AnnotationsClear];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 2] = ["ink", "annotations.clear"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ink => "ink",
            Self::AnnotationsClear => "annotations.clear",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "ink" => Some(Self::Ink),
            "annotations.clear" => Some(Self::AnnotationsClear),
            _ => None,
        }
    }
}

/// How the client treats time.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct TimingConfig {
    /// Times in results and refusals are seconds of the client's own monotonic clock. The recorded app sends true.
    pub client_monotonic: bool,
    /// What `computer.sleep` counts from.
    pub sleep_mode: SleepMode,
    /// The client itself checks that a command was decided on a recent enough picture, and answers `skipped/stale_context` when it was not. The recorded app sends true.
    pub client_action_freshness: bool,
}

/// What `computer.sleep` counts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SleepMode {
    /// From the moment the client starts the sleep.
    #[serde(rename = "relative")]
    Relative,
}

impl SleepMode {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 1] = [Self::Relative];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 1] = ["relative"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Relative => "relative",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "relative" => Some(Self::Relative),
            _ => None,
        }
    }
}

/// A part of a command that can be previewed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PreviewKind {
    /// The text of a label as the model writes it.
    #[serde(rename = "label_text")]
    LabelText,
}

impl PreviewKind {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 1] = [Self::LabelText];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 1] = ["label_text"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LabelText => "label_text",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "label_text" => Some(Self::LabelText),
            _ => None,
        }
    }
}

/// Keys beyond the basic set. The basic set (letters, digits, `cmd`, `enter`, arrows and so on, see `KeyName`) is always allowed.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyboardConfig<'a> {
    /// System shortcuts the client can perform by name.
    pub symbolic_hotkeys: Cow<'a, [SymbolicHotkey]>,
    /// More named keys the client can press.
    pub keys: Cow<'a, [ExtraKey]>,
}

/// A system shortcut with a name of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SymbolicHotkey {
    /// Open the system's search. Not requested by the recorded app; the server allows it anyway and lists it in its answer.
    #[serde(rename = "spotlight")]
    Spotlight,
    /// Go to the desktop on the left.
    #[serde(rename = "space_left")]
    SpaceLeft,
    /// Go to the desktop on the right.
    #[serde(rename = "space_right")]
    SpaceRight,
}

impl SymbolicHotkey {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 3] = [Self::Spotlight, Self::SpaceLeft, Self::SpaceRight];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 3] = ["spotlight", "space_left", "space_right"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Spotlight => "spotlight",
            Self::SpaceLeft => "space_left",
            Self::SpaceRight => "space_right",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "spotlight" => Some(Self::Spotlight),
            "space_left" => Some(Self::SpaceLeft),
            "space_right" => Some(Self::SpaceRight),
            _ => None,
        }
    }
}

/// A named key beyond the basic set. The server's answer keeps `f1` to `f12` and drops the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExtraKey {
    /// The F1 key.
    #[serde(rename = "f1")]
    F1,
    /// The F2 key.
    #[serde(rename = "f2")]
    F2,
    /// The F3 key.
    #[serde(rename = "f3")]
    F3,
    /// The F4 key.
    #[serde(rename = "f4")]
    F4,
    /// The F5 key.
    #[serde(rename = "f5")]
    F5,
    /// The F6 key.
    #[serde(rename = "f6")]
    F6,
    /// The F7 key.
    #[serde(rename = "f7")]
    F7,
    /// The F8 key.
    #[serde(rename = "f8")]
    F8,
    /// The F9 key.
    #[serde(rename = "f9")]
    F9,
    /// The F10 key.
    #[serde(rename = "f10")]
    F10,
    /// The F11 key.
    #[serde(rename = "f11")]
    F11,
    /// The F12 key.
    #[serde(rename = "f12")]
    F12,
    /// The F13 key.
    #[serde(rename = "f13")]
    F13,
    /// The F14 key.
    #[serde(rename = "f14")]
    F14,
    /// The F15 key.
    #[serde(rename = "f15")]
    F15,
    /// The F16 key.
    #[serde(rename = "f16")]
    F16,
    /// The F17 key.
    #[serde(rename = "f17")]
    F17,
    /// The F18 key.
    #[serde(rename = "f18")]
    F18,
    /// The F19 key.
    #[serde(rename = "f19")]
    F19,
    /// The F20 key.
    #[serde(rename = "f20")]
    F20,
    /// The Help key.
    #[serde(rename = "help")]
    Help,
}

impl ExtraKey {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 21] = [Self::F1, Self::F2, Self::F3, Self::F4, Self::F5, Self::F6, Self::F7, Self::F8, Self::F9, Self::F10, Self::F11, Self::F12, Self::F13, Self::F14, Self::F15, Self::F16, Self::F17, Self::F18, Self::F19, Self::F20, Self::Help];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 21] = ["f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9", "f10", "f11", "f12", "f13", "f14", "f15", "f16", "f17", "f18", "f19", "f20", "help"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::F1 => "f1",
            Self::F2 => "f2",
            Self::F3 => "f3",
            Self::F4 => "f4",
            Self::F5 => "f5",
            Self::F6 => "f6",
            Self::F7 => "f7",
            Self::F8 => "f8",
            Self::F9 => "f9",
            Self::F10 => "f10",
            Self::F11 => "f11",
            Self::F12 => "f12",
            Self::F13 => "f13",
            Self::F14 => "f14",
            Self::F15 => "f15",
            Self::F16 => "f16",
            Self::F17 => "f17",
            Self::F18 => "f18",
            Self::F19 => "f19",
            Self::F20 => "f20",
            Self::Help => "help",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "f1" => Some(Self::F1),
            "f2" => Some(Self::F2),
            "f3" => Some(Self::F3),
            "f4" => Some(Self::F4),
            "f5" => Some(Self::F5),
            "f6" => Some(Self::F6),
            "f7" => Some(Self::F7),
            "f8" => Some(Self::F8),
            "f9" => Some(Self::F9),
            "f10" => Some(Self::F10),
            "f11" => Some(Self::F11),
            "f12" => Some(Self::F12),
            "f13" => Some(Self::F13),
            "f14" => Some(Self::F14),
            "f15" => Some(Self::F15),
            "f16" => Some(Self::F16),
            "f17" => Some(Self::F17),
            "f18" => Some(Self::F18),
            "f19" => Some(Self::F19),
            "f20" => Some(Self::F20),
            "help" => Some(Self::Help),
            _ => None,
        }
    }
}

/// What the client remembers: the tasks, notes and, when they fit, the history items of earlier sessions. Send tasks, files and items exactly as the server wrote them. A first run sends revision 0, `next_task_id` 1 and empty lists.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct StateSnapshot<'a> {
    /// The version of this shape. Always 1.
    pub version: u64,
    /// The revision of the client's state: how many memory updates it has committed. 0 on a first run. `session.created` echoes it as `state_revision`, and the first `memory.update` builds on it.
    pub revision: u64,
    /// The number the next new task takes. 1 on a first run.
    pub next_task_id: u64,
    /// The `update_id` of the last committed update. Leave it out when there has never been one; do not make one up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_update_id: Option<Cow<'a, str>>,
    /// Tasks sent with the snapshot.
    pub tasks: Cow<'a, [Task<'a>]>,
    /// Notes sent with the snapshot.
    pub files: Cow<'a, [MemoryFile<'a>]>,
    /// History items sent with the snapshot. Use it when they fit the 8 MiB session limit and nothing is deferred; then `history.remaining_items` is 0 and the server fetches no item pages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Cow<'a, [HistoryItem<'a>]>>,
    /// Tasks the client has but did not put in the snapshot. The server fetches them as history page 0. Leave the whole object out when there are none: the server refuses an empty `ids` with `invalid_session`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_tasks: Option<DeferredTasks<'a>>,
    /// Files the server must fetch. May be empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_files: Option<Cow<'a, [DeferredFiles]>>,
}

/// How media and events travel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransportType {
    /// One WebRTC peer connection.
    #[serde(rename = "webrtc")]
    Webrtc,
}

impl TransportType {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 1] = [Self::Webrtc];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 1] = ["webrtc"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Webrtc => "webrtc",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "webrtc" => Some(Self::Webrtc),
            _ => None,
        }
    }
}

/// The client's half of the connection.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct TransportOffer<'a> {
    /// How media and events travel.
    #[serde(rename = "type")]
    pub kind: TransportType,
    /// The SCTP stream id of the data channel, which both sides open without in-band negotiation. Always 0. It must match `data_channel.id` in `webrtc.json`.
    pub dcid: u16,
    /// The SDP offer, with every ICE candidate already in it (there is no trickle ICE). At most 10 MiB. It holds the ICE password: never log it.
    pub sdp: Cow<'a, str>,
    /// True only when reconnecting, to reserve an answer ahead of time. Leave it out on a first connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instant_connect: Option<bool>,
}

/// The session that was made and the server's half of the connection.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateSessionResponse<'a> {
    /// The new session.
    pub session: CreatedSession<'a>,
    /// The server's half of the connection.
    pub transport: TransportAnswer<'a>,
}

/// The new session.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CreatedSession<'a> {
    /// The session's id, not empty. The first event on the data channel must name the same id. Treat it as a secret: never log it.
    pub id: Cow<'a, str>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The server's half of the connection.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct TransportAnswer<'a> {
    /// The SDP answer. It starts with `v=0` and has an `m=application` line. It holds the ICE password: never log it.
    pub sdp: Cow<'a, str>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Why a request was refused. Some errors carry `code` at the top level in place of an `error` object.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorResponse<'a> {
    /// The error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ApiError<'a>>,
    /// The code, when there is no `error` object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<Cow<'a, str>>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The error.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiError<'a> {
    /// The class of error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "type")]
    pub kind: Option<Cow<'a, str>>,
    /// The error's code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<Cow<'a, str>>,
    /// A text for people. It may quote the request, so do not log it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<Cow<'a, str>>,
    /// The field at fault.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub param: Option<Cow<'a, str>>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The session is open. Always the first event, within 1.553 s of the data channel opening. The server sends it only once video is arriving, so start the video first. Check that `id`, `state_revision` and `history` match the request, and close if they do not. Then send the startup `telemetry.report`, and after it the instructions.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionCreated<'a> {
    /// The event's id. The server puts one on every event; the client does not need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Cow<'a, str>>,
    /// The session as the server opened it.
    pub session: SessionInfo<'a>,
}

/// The session as the server opened it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionInfo<'a> {
    /// The session's id, the one the HTTP answer gave. At most 64 UTF-8 bytes.
    pub id: Cow<'a, str>,
    /// The revision of the snapshot the client sent.
    pub state_revision: u64,
    /// Which context window of the history this is.
    pub window_index: u32,
    /// The `history` of the request, unchanged.
    pub history: HistoryCursor<'a>,
    /// What the server will really use, which can differ from the request. In the recordings the keyboard `layout` is `en-US`, `keys` holds the basic set plus `f1` to `f12`, `symbolic_hotkeys` gains `spotlight`, `drawing.style_profile` is `ink` with 12 named colours, and `previews` is empty. This client does not read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer: Option<EffectiveComputer<'a>>,
    /// Tools the server may call with `tool.call`. This client declares none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Cow<'a, [Value]>>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// What the server will really use, which can differ from the request. In the recordings the keyboard `layout` is `en-US`, `keys` holds the basic set plus `f1` to `f12`, `symbolic_hotkeys` gains `spotlight`, `drawing.style_profile` is `ink` with 12 named colours, and `previews` is empty. This client does not read it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectiveComputer<'a> {
    /// The platform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<Cow<'a, str>>,
    /// The keyboard: `layout`, `keys` and `symbolic_hotkeys`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyboard: Option<Cow<'a, Value>>,
    /// The drawing profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drawing: Option<Cow<'a, Value>>,
    /// The previews that will be sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previews: Option<Cow<'a, [Cow<'a, str>]>>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A batch of input commands, or previews of commands the model is still writing. Run the `ready` ones in order and answer each with its own `computer.command.results`. One command that fails does not stop the batch; real input from the user stops the rest of it. A batch that cannot be read closes the session. A single malformed command only fails itself, with `failed/invalid_command`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ComputerCommands<'a> {
    /// The event's id. The server puts one on every event; the client does not need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Cow<'a, str>>,
    /// The batch's number, rising.
    pub batch_seq: u64,
    /// The changes, in order. At most 128 `ready` commands are kept waiting.
    pub updates: Cow<'a, [CommandUpdate<'a>]>,
}

/// What a command update says. Any other value closes the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UpdateOp {
    /// The command is complete: run it.
    #[serde(rename = "ready")]
    Ready,
    /// The model has started writing a command. Nothing to run.
    #[serde(rename = "begin")]
    Begin,
    /// More of the command's text or points. Nothing to run.
    #[serde(rename = "delta")]
    Delta,
    /// The model gave up a command it had begun. Nothing to run.
    #[serde(rename = "cancelled")]
    Cancelled,
}

impl UpdateOp {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 4] = [Self::Ready, Self::Begin, Self::Delta, Self::Cancelled];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 4] = ["ready", "begin", "delta", "cancelled"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Begin => "begin",
            Self::Delta => "delta",
            Self::Cancelled => "cancelled",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "ready" => Some(Self::Ready),
            "begin" => Some(Self::Begin),
            "delta" => Some(Self::Delta),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

/// One change to one command.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandUpdate<'a> {
    /// What a command update says. Any other value closes the session.
    pub op: UpdateOp,
    /// The command's id. Results name it. At most 64 UTF-8 bytes.
    pub command_id: Cow<'a, str>,
    /// The capture time of the picture the model decided on. See the freshness rule in the guide: a command decided on too old a picture is not run. `computer.stop` comes without one. A value below 1 counts as absent. NTP milliseconds (milliseconds since 1900-01-01 UTC, which is Unix milliseconds plus 2208988800000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_video_capture_ntp_ms: Option<u64>,
    /// The command. Always there with `ready`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Command<'a>>,
    /// The type of the command being written, on `begin` and `delta`. A `begin` of `computer.text` means the model has started typing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_type: Option<Cow<'a, str>>,
    /// Which field `append` adds to: `text` or `points`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<Cow<'a, str>>,
    /// What a `delta` adds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub append: Option<PreviewAppend<'a>>,
    /// The command so far. For `computer.ink` it has the fields of that command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<Cow<'a, Value>>,
}

/// What a `delta` adds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PreviewAppend<'a> {
    /// More text, when `field` is `text`.
    Text(Cow<'a, str>),
    /// More points as `"x,y"`, when `field` is `points`.
    Points(Cow<'a, [Cow<'a, str>]>),
}

/// The server has the larger picture and is looking at it. It ends the client's wait for a `computer.inspect`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct InspectStarted<'a> {
    /// The event's id. The server puts one on every event; the client does not need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Cow<'a, str>>,
    /// The capture time of the picture. A value below 1 is ignored. NTP milliseconds (milliseconds since 1900-01-01 UTC, which is Unix milliseconds plus 2208988800000).
    pub input_video_capture_ntp_ms: u64,
}

/// The server has begun a safety check, which may hold the model back. Show it to the user if you like.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SafetyStarted<'a> {
    /// The event's id. The server puts one on every event; the client does not need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Cow<'a, str>>,
    /// The check's id. At most 64 UTF-8 bytes.
    pub check_id: Cow<'a, str>,
}

/// How a safety check ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SafetyOutcome {
    /// The model may go on.
    #[serde(rename = "allowed")]
    Allowed,
    /// The model may not do it. `explanation` says why.
    #[serde(rename = "blocked")]
    Blocked,
    /// The check was dropped.
    #[serde(rename = "cancelled")]
    Cancelled,
    /// The check could not be made.
    #[serde(rename = "unavailable")]
    Unavailable,
}

impl SafetyOutcome {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 4] = [Self::Allowed, Self::Blocked, Self::Cancelled, Self::Unavailable];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 4] = ["allowed", "blocked", "cancelled", "unavailable"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::Blocked => "blocked",
            Self::Cancelled => "cancelled",
            Self::Unavailable => "unavailable",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "allowed" => Some(Self::Allowed),
            "blocked" => Some(Self::Blocked),
            "cancelled" => Some(Self::Cancelled),
            "unavailable" => Some(Self::Unavailable),
            _ => None,
        }
    }
}

/// A safety check has ended. Answer with a `guardian` record in a `telemetry.report`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SafetyFinished<'a> {
    /// The event's id. The server puts one on every event; the client does not need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Cow<'a, str>>,
    /// The check's id. At most 64 UTF-8 bytes.
    pub check_id: Cow<'a, str>,
    /// How a safety check ended.
    pub outcome: SafetyOutcome,
    /// Why it was blocked. Always there when `outcome` is `blocked`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<Cow<'a, str>>,
}

/// A label's title has changed. This client only counts it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct LabelUpdated<'a> {
    /// The event's id. The server puts one on every event; the client does not need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Cow<'a, str>>,
    /// The label's id. At most 64 UTF-8 bytes.
    pub label_id: Cow<'a, str>,
    /// The new title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<Cow<'a, str>>,
}

/// A change to the client's state: tasks, notes and history items. It has exactly one of `update` and `chunk`; both or neither closes the session. Save the change first, then answer with `memory.updated`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryUpdate<'a> {
    /// The event's id. The server puts one on every event; the client does not need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Cow<'a, str>>,
    /// One change, applied as a whole or not at all. An entry in a list replaces the stored one with the same id. The live server names the lists `tasks`, `files` and `items`; the macOS app also reads `upsert_tasks`, `upsert_files` and `upsert_items`. Accept both, and use the short name when both are there. A tasks list and a files list are always there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<MemoryUpdateBody<'a>>,
    /// One piece of a change too large for one event. Join the decoded pieces in order; together they are the JSON of a `MemoryUpdateBody` with the same `update_id`. Drop an unfinished change when no piece has come for 10 s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk: Option<MemoryUpdateChunk<'a>>,
}

/// One change, applied as a whole or not at all. An entry in a list replaces the stored one with the same id. The live server names the lists `tasks`, `files` and `items`; the macOS app also reads `upsert_tasks`, `upsert_files` and `upsert_items`. Accept both, and use the short name when both are there. A tasks list and a files list are always there.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryUpdateBody<'a> {
    /// The update's id. At most 64 UTF-8 bytes.
    pub update_id: Cow<'a, str>,
    /// The revision the change builds on: the client's current one. Applying the update raises the revision by 1. Anything else is a protocol error.
    pub base_revision: u64,
    /// The number the next new task takes.
    pub next_task_id: u64,
    /// Tasks to add or replace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tasks: Option<Cow<'a, [Task<'a>]>>,
    /// The same as `tasks`, under the app's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upsert_tasks: Option<Cow<'a, [Task<'a>]>>,
    /// Notes to add or replace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Cow<'a, [MemoryFile<'a>]>>,
    /// The same as `files`, under the app's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upsert_files: Option<Cow<'a, [MemoryFile<'a>]>>,
    /// History items to add or replace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Cow<'a, [HistoryItem<'a>]>>,
    /// The same as `items`, under the app's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upsert_items: Option<Cow<'a, [HistoryItem<'a>]>>,
    /// Tasks to forget.
    pub delete_task_ids: Cow<'a, [u64]>,
    /// Notes to forget.
    pub delete_file_ids: Cow<'a, [Cow<'a, str>]>,
    /// History items to forget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_item_ids: Option<Cow<'a, [Cow<'a, str>]>>,
    /// The client event that caused the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_event_id: Option<Cow<'a, str>>,
    /// Tasks the client has but did not put in the snapshot. The server fetches them as history page 0. Leave the whole object out when there are none: the server refuses an empty `ids` with `invalid_session`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_tasks: Option<DeferredTasks<'a>>,
    /// Files left out of the update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_files: Option<Cow<'a, [DeferredFiles]>>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One piece of a change too large for one event. Join the decoded pieces in order; together they are the JSON of a `MemoryUpdateBody` with the same `update_id`. Drop an unfinished change when no piece has come for 10 s.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryUpdateChunk<'a> {
    /// The update's id, the same on every piece. At most 64 UTF-8 bytes.
    pub update_id: Cow<'a, str>,
    /// The piece's place, from 0. Pieces come in order.
    pub index: u32,
    /// How many pieces there are, 1 to 255.
    pub count: u32,
    /// The piece in base64. At most 32768 bytes when decoded.
    pub data: Cow<'a, str>,
}

/// How to send a history page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HistoryStream {
    /// Binary frames of gzip data: see the `historyFrame` message.
    #[serde(rename = "gzip-binary-v1")]
    GzipBinaryV1,
}

impl HistoryStream {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 1] = [Self::GzipBinaryV1];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 1] = ["gzip-binary-v1"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GzipBinaryV1 => "gzip-binary-v1",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "gzip-binary-v1" => Some(Self::GzipBinaryV1),
            _ => None,
        }
    }
}

/// The server wants saved history. It asks early in most sessions. Page 0 holds the deferred tasks, highest id first. Page 1 holds the deferred files, in the order of `deferred_files` and then by id. Pages 2 and up hold the history items, newest first (`created`, then `id`, both descending), split at 262144 bytes of JSON. Each page is a JSON list. A wrong answer closes the session.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryRequest<'a> {
    /// The event's id. The server puts one on every event; the client does not need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Cow<'a, str>>,
    /// The revision to answer from: the snapshot's, or a later committed one. At a later one, pages 0 and 1 hold every task and file.
    pub origin_revision: u64,
    /// The page, from 0. With `gzip-binary-v1`, page 0 asks for every page in one go.
    pub page_index: u64,
    /// How to answer. When it is absent, answer with `memory.history.page` events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<HistoryStream>,
}

/// The server wants a file the client has. This client keeps none and answers `memory.attachment.unavailable`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct AttachmentRequest<'a> {
    /// The event's id. The server puts one on every event; the client does not need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Cow<'a, str>>,
    /// The transfer's id. At most 64 UTF-8 bytes.
    pub transfer_id: Cow<'a, str>,
    /// The attachment's id. At most 64 UTF-8 bytes.
    pub attachment_id: Cow<'a, str>,
    /// The memory update that mentioned it. At most 64 UTF-8 bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_id: Option<Cow<'a, str>>,
}

/// One piece of a file the server sends. This client ignores it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct AttachmentChunk<'a> {
    /// The event's id. The server puts one on every event; the client does not need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Cow<'a, str>>,
    /// The transfer's id. At most 64 UTF-8 bytes.
    pub transfer_id: Cow<'a, str>,
    /// The attachment's id. At most 64 UTF-8 bytes.
    pub attachment_id: Cow<'a, str>,
    /// The piece's place, from 0.
    pub index: u32,
    /// How many pieces there are.
    pub count: u32,
    /// The piece in base64.
    pub data: Cow<'a, str>,
}

/// The sender does not have the attachment. Either side can send it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct AttachmentUnavailable<'a> {
    /// The event's id. The client always sends one: an upper-case UUID v4. At most 64 UTF-8 bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Cow<'a, str>>,
    /// The transfer's id. At most 64 UTF-8 bytes.
    pub transfer_id: Cow<'a, str>,
    /// The attachment's id. At most 64 UTF-8 bytes.
    pub attachment_id: Cow<'a, str>,
}

/// The model calls a tool. This client declares none, so it answers every call with `tool.result.submit`, status `failed`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall<'a> {
    /// The event's id. The server puts one on every event; the client does not need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Cow<'a, str>>,
    /// The call's id. At most 64 UTF-8 bytes.
    pub call_id: Cow<'a, str>,
    /// The tool's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Cow<'a, str>>,
    /// The tool's name, in an older spelling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<Cow<'a, str>>,
}

/// How far a text got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InputDelivery {
    /// It is on its way to the model. The only value; any other closes the session.
    #[serde(rename = "inference_transport")]
    InferenceTransport,
}

impl InputDelivery {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 1] = [Self::InferenceTransport];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 1] = ["inference_transport"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InferenceTransport => "inference_transport",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "inference_transport" => Some(Self::InferenceTransport),
            _ => None,
        }
    }
}

/// The server has taken an `input.text.append`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct InputAccepted<'a> {
    /// The event's id. The server puts one on every event; the client does not need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Cow<'a, str>>,
    /// How far a text got.
    pub delivery: InputDelivery,
    /// The `event_id` of the text. At most 64 UTF-8 bytes.
    pub client_event_id: Cow<'a, str>,
    /// The `submission_id` of the text. At most 64 UTF-8 bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission_id: Option<Cow<'a, str>>,
}

/// The server has received a video picture. It comes when the session asked for `frame_telemetry`. This client only measures with it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct TelemetryFrame<'a> {
    /// The event's id. The server puts one on every event; the client does not need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Cow<'a, str>>,
    /// The picture's number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_id: Option<u64>,
    /// The capture time the client wrote into the picture. NTP milliseconds (milliseconds since 1900-01-01 UTC, which is Unix milliseconds plus 2208988800000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_video_capture_ntp_ms: Option<u64>,
}

/// The server refused something. It does not end the session by itself; a `session.closed` follows when it does.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerError<'a> {
    /// The event's id. The server puts one on every event; the client does not need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Cow<'a, str>>,
    /// The error.
    pub error: ServerErrorDetail<'a>,
}

/// The error.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerErrorDetail<'a> {
    /// The class of error: `server_error` or `invalid_request_error`, for example. At most 64 UTF-8 bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "type")]
    pub kind: Option<Cow<'a, str>>,
    /// The error's code: `invalid_event`, `invalid_result`, `invalid_session` or `protocol_error`, for example. At most 64 UTF-8 bytes.
    pub code: Cow<'a, str>,
    /// A text for people. It may quote what the client sent, so do not log it.
    pub message: Cow<'a, str>,
    /// The field at fault.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub param: Option<Cow<'a, str>>,
    /// The client event at fault. At most 64 UTF-8 bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_event_id: Option<Cow<'a, str>>,
}

/// The session is over. Nothing comes after it. Start a new session to go on.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionClosed<'a> {
    /// The event's id. The server puts one on every event; the client does not need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Cow<'a, str>>,
    /// Why. Treat it as an open list: any other text is a normal close too.
    pub reason: Cow<'a, str>,
    /// The client event that caused it. At most 64 UTF-8 bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_event_id: Option<Cow<'a, str>>,
}

/// Drop audio that is waiting to play. The recordings do not show which side sends it, and this client has no audio to drop, so it ignores the event.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioClear<'a> {
    /// The event's id. The server puts one on every event; the client does not need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Cow<'a, str>>,
}

/// Every event the server sends. The list is closed: an event with any other `type` is a protocol error, and the client closes the session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ServerEvent<'a> {
    /// The session is open. Always the first event, within 1.553 s of the data channel opening. The server sends it only once video is arriving, so start the video first. Check that `id`, `state_revision` and `history` match the request, and close if they do not. Then send the startup `telemetry.report`, and after it the instructions.
    #[serde(rename = "session.created")]
    SessionCreated(SessionCreated<'a>),
    /// A batch of input commands, or previews of commands the model is still writing. Run the `ready` ones in order and answer each with its own `computer.command.results`. One command that fails does not stop the batch; real input from the user stops the rest of it. A batch that cannot be read closes the session. A single malformed command only fails itself, with `failed/invalid_command`.
    #[serde(rename = "computer.commands")]
    ComputerCommands(ComputerCommands<'a>),
    /// The server has the larger picture and is looking at it. It ends the client's wait for a `computer.inspect`.
    #[serde(rename = "computer.inspect.started")]
    InspectStarted(InspectStarted<'a>),
    /// The server has begun a safety check, which may hold the model back. Show it to the user if you like.
    #[serde(rename = "computer.safety.started")]
    SafetyStarted(SafetyStarted<'a>),
    /// A safety check has ended. Answer with a `guardian` record in a `telemetry.report`.
    #[serde(rename = "computer.safety.finished")]
    SafetyFinished(SafetyFinished<'a>),
    /// A label's title has changed. This client only counts it.
    #[serde(rename = "computer.label.updated")]
    LabelUpdated(LabelUpdated<'a>),
    /// A change to the client's state: tasks, notes and history items. It has exactly one of `update` and `chunk`; both or neither closes the session. Save the change first, then answer with `memory.updated`.
    #[serde(rename = "memory.update")]
    MemoryUpdate(MemoryUpdate<'a>),
    /// The server wants saved history. It asks early in most sessions. Page 0 holds the deferred tasks, highest id first. Page 1 holds the deferred files, in the order of `deferred_files` and then by id. Pages 2 and up hold the history items, newest first (`created`, then `id`, both descending), split at 262144 bytes of JSON. Each page is a JSON list. A wrong answer closes the session.
    #[serde(rename = "memory.history.request")]
    HistoryRequest(HistoryRequest<'a>),
    /// The server wants a file the client has. This client keeps none and answers `memory.attachment.unavailable`.
    #[serde(rename = "memory.attachment.request")]
    AttachmentRequest(AttachmentRequest<'a>),
    /// One piece of a file the server sends. This client ignores it.
    #[serde(rename = "memory.attachment.chunk")]
    AttachmentChunk(AttachmentChunk<'a>),
    /// The sender does not have the attachment. Either side can send it.
    #[serde(rename = "memory.attachment.unavailable")]
    AttachmentUnavailable(AttachmentUnavailable<'a>),
    /// The model calls a tool. This client declares none, so it answers every call with `tool.result.submit`, status `failed`.
    #[serde(rename = "tool.call")]
    ToolCall(ToolCall<'a>),
    /// The server has taken an `input.text.append`.
    #[serde(rename = "input.accepted")]
    InputAccepted(InputAccepted<'a>),
    /// The server has received a video picture. It comes when the session asked for `frame_telemetry`. This client only measures with it.
    #[serde(rename = "telemetry.frame")]
    TelemetryFrame(TelemetryFrame<'a>),
    /// The server refused something. It does not end the session by itself; a `session.closed` follows when it does.
    #[serde(rename = "error")]
    ServerError(ServerError<'a>),
    /// The session is over. Nothing comes after it. Start a new session to go on.
    #[serde(rename = "session.closed")]
    SessionClosed(SessionClosed<'a>),
    /// Drop audio that is waiting to play. The recordings do not show which side sends it, and this client has no audio to drop, so it ignores the event.
    #[serde(rename = "audio_clear")]
    AudioClear(AudioClear<'a>),
}

/// The `type` of every [`ServerEvent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ServerEventType {
    #[serde(rename = "session.created")]
    SessionCreated,
    #[serde(rename = "computer.commands")]
    ComputerCommands,
    #[serde(rename = "computer.inspect.started")]
    InspectStarted,
    #[serde(rename = "computer.safety.started")]
    SafetyStarted,
    #[serde(rename = "computer.safety.finished")]
    SafetyFinished,
    #[serde(rename = "computer.label.updated")]
    LabelUpdated,
    #[serde(rename = "memory.update")]
    MemoryUpdate,
    #[serde(rename = "memory.history.request")]
    HistoryRequest,
    #[serde(rename = "memory.attachment.request")]
    AttachmentRequest,
    #[serde(rename = "memory.attachment.chunk")]
    AttachmentChunk,
    #[serde(rename = "memory.attachment.unavailable")]
    AttachmentUnavailable,
    #[serde(rename = "tool.call")]
    ToolCall,
    #[serde(rename = "input.accepted")]
    InputAccepted,
    #[serde(rename = "telemetry.frame")]
    TelemetryFrame,
    #[serde(rename = "error")]
    ServerError,
    #[serde(rename = "session.closed")]
    SessionClosed,
    #[serde(rename = "audio_clear")]
    AudioClear,
}

impl ServerEventType {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 17] = [Self::SessionCreated, Self::ComputerCommands, Self::InspectStarted, Self::SafetyStarted, Self::SafetyFinished, Self::LabelUpdated, Self::MemoryUpdate, Self::HistoryRequest, Self::AttachmentRequest, Self::AttachmentChunk, Self::AttachmentUnavailable, Self::ToolCall, Self::InputAccepted, Self::TelemetryFrame, Self::ServerError, Self::SessionClosed, Self::AudioClear];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 17] = ["session.created", "computer.commands", "computer.inspect.started", "computer.safety.started", "computer.safety.finished", "computer.label.updated", "memory.update", "memory.history.request", "memory.attachment.request", "memory.attachment.chunk", "memory.attachment.unavailable", "tool.call", "input.accepted", "telemetry.frame", "error", "session.closed", "audio_clear"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SessionCreated => "session.created",
            Self::ComputerCommands => "computer.commands",
            Self::InspectStarted => "computer.inspect.started",
            Self::SafetyStarted => "computer.safety.started",
            Self::SafetyFinished => "computer.safety.finished",
            Self::LabelUpdated => "computer.label.updated",
            Self::MemoryUpdate => "memory.update",
            Self::HistoryRequest => "memory.history.request",
            Self::AttachmentRequest => "memory.attachment.request",
            Self::AttachmentChunk => "memory.attachment.chunk",
            Self::AttachmentUnavailable => "memory.attachment.unavailable",
            Self::ToolCall => "tool.call",
            Self::InputAccepted => "input.accepted",
            Self::TelemetryFrame => "telemetry.frame",
            Self::ServerError => "error",
            Self::SessionClosed => "session.closed",
            Self::AudioClear => "audio_clear",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "session.created" => Some(Self::SessionCreated),
            "computer.commands" => Some(Self::ComputerCommands),
            "computer.inspect.started" => Some(Self::InspectStarted),
            "computer.safety.started" => Some(Self::SafetyStarted),
            "computer.safety.finished" => Some(Self::SafetyFinished),
            "computer.label.updated" => Some(Self::LabelUpdated),
            "memory.update" => Some(Self::MemoryUpdate),
            "memory.history.request" => Some(Self::HistoryRequest),
            "memory.attachment.request" => Some(Self::AttachmentRequest),
            "memory.attachment.chunk" => Some(Self::AttachmentChunk),
            "memory.attachment.unavailable" => Some(Self::AttachmentUnavailable),
            "tool.call" => Some(Self::ToolCall),
            "input.accepted" => Some(Self::InputAccepted),
            "telemetry.frame" => Some(Self::TelemetryFrame),
            "error" => Some(Self::ServerError),
            "session.closed" => Some(Self::SessionClosed),
            "audio_clear" => Some(Self::AudioClear),
            _ => None,
        }
    }
}

/// A position in the picture.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct AbsoluteCoordinate {
    /// Pixels from the left or top edge of the video picture.
    pub absolute: u64,
}

/// A step from where the pointer is.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct RelativeCoordinate {
    /// Pixels of the video picture. Positive is right or down.
    pub relative: i64,
}

/// One axis of a pointer move, in pixels of the video picture the command was decided on, not of the screen. The client scales it to the screen. When both forms are given, `absolute` wins.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Coordinate {
    /// A position in the picture.
    Absolute(AbsoluteCoordinate),
    /// A step from where the pointer is.
    Relative(RelativeCoordinate),
}

/// A mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MouseButton {
    /// The main button.
    #[serde(rename = "left")]
    Left,
    /// The context menu button.
    #[serde(rename = "right")]
    Right,
    /// The wheel button.
    #[serde(rename = "middle")]
    Middle,
}

impl MouseButton {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 3] = [Self::Left, Self::Right, Self::Middle];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 3] = ["left", "right", "middle"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Middle => "middle",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "middle" => Some(Self::Middle),
            _ => None,
        }
    }
}

/// Move the pointer. With a button held by `computer.drag`, this drags.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct MoveCommand {
    /// One axis of a pointer move, in pixels of the video picture the command was decided on, not of the screen. The client scales it to the screen. When both forms are given, `absolute` wins.
    pub x: Coordinate,
    /// One axis of a pointer move, in pixels of the video picture the command was decided on, not of the screen. The client scales it to the screen. When both forms are given, `absolute` wins.
    pub y: Coordinate,
}

/// Press and let go of a mouse button where the pointer is.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ClickCommand {
    /// A mouse button.
    pub button: MouseButton,
}

/// Press a mouse button where the pointer is and keep it down. Moves then drag, and `computer.release` lets go.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct DragCommand {
    /// A mouse button.
    pub button: MouseButton,
}

/// The basic named keys. The client reports held keys by these names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum KeyName {
    /// Delete the character to the left.
    #[serde(rename = "backspace")]
    Backspace,
    /// Command. Clients on Windows and Linux use Ctrl, except where the shortcut differs.
    #[serde(rename = "cmd")]
    Cmd,
    /// Control.
    #[serde(rename = "ctrl")]
    Ctrl,
    /// Delete: on a Mac, the character to the left.
    #[serde(rename = "delete")]
    Delete,
    /// Arrow down.
    #[serde(rename = "down")]
    Down,
    /// End.
    #[serde(rename = "end")]
    End,
    /// Enter.
    #[serde(rename = "enter")]
    Enter,
    /// Escape.
    #[serde(rename = "escape")]
    Escape,
    /// The Fn key.
    #[serde(rename = "fn")]
    Fn,
    /// Home.
    #[serde(rename = "home")]
    Home,
    /// Arrow left.
    #[serde(rename = "left")]
    Left,
    /// Option, which is Alt elsewhere.
    #[serde(rename = "option")]
    Option,
    /// Page down.
    #[serde(rename = "pagedown")]
    Pagedown,
    /// Page up.
    #[serde(rename = "pageup")]
    Pageup,
    /// Arrow right.
    #[serde(rename = "right")]
    Right,
    /// Shift.
    #[serde(rename = "shift")]
    Shift,
    /// The space bar.
    #[serde(rename = "space")]
    Space,
    /// Tab.
    #[serde(rename = "tab")]
    Tab,
    /// Arrow up.
    #[serde(rename = "up")]
    Up,
    /// The F1 key.
    #[serde(rename = "f1")]
    F1,
    /// The F2 key.
    #[serde(rename = "f2")]
    F2,
    /// The F3 key.
    #[serde(rename = "f3")]
    F3,
    /// The F4 key.
    #[serde(rename = "f4")]
    F4,
    /// The F5 key.
    #[serde(rename = "f5")]
    F5,
    /// The F6 key.
    #[serde(rename = "f6")]
    F6,
    /// The F7 key.
    #[serde(rename = "f7")]
    F7,
    /// The F8 key.
    #[serde(rename = "f8")]
    F8,
    /// The F9 key.
    #[serde(rename = "f9")]
    F9,
    /// The F10 key.
    #[serde(rename = "f10")]
    F10,
    /// The F11 key.
    #[serde(rename = "f11")]
    F11,
    /// The F12 key.
    #[serde(rename = "f12")]
    F12,
}

impl KeyName {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 31] = [Self::Backspace, Self::Cmd, Self::Ctrl, Self::Delete, Self::Down, Self::End, Self::Enter, Self::Escape, Self::Fn, Self::Home, Self::Left, Self::Option, Self::Pagedown, Self::Pageup, Self::Right, Self::Shift, Self::Space, Self::Tab, Self::Up, Self::F1, Self::F2, Self::F3, Self::F4, Self::F5, Self::F6, Self::F7, Self::F8, Self::F9, Self::F10, Self::F11, Self::F12];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 31] = ["backspace", "cmd", "ctrl", "delete", "down", "end", "enter", "escape", "fn", "home", "left", "option", "pagedown", "pageup", "right", "shift", "space", "tab", "up", "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9", "f10", "f11", "f12"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Backspace => "backspace",
            Self::Cmd => "cmd",
            Self::Ctrl => "ctrl",
            Self::Delete => "delete",
            Self::Down => "down",
            Self::End => "end",
            Self::Enter => "enter",
            Self::Escape => "escape",
            Self::Fn => "fn",
            Self::Home => "home",
            Self::Left => "left",
            Self::Option => "option",
            Self::Pagedown => "pagedown",
            Self::Pageup => "pageup",
            Self::Right => "right",
            Self::Shift => "shift",
            Self::Space => "space",
            Self::Tab => "tab",
            Self::Up => "up",
            Self::F1 => "f1",
            Self::F2 => "f2",
            Self::F3 => "f3",
            Self::F4 => "f4",
            Self::F5 => "f5",
            Self::F6 => "f6",
            Self::F7 => "f7",
            Self::F8 => "f8",
            Self::F9 => "f9",
            Self::F10 => "f10",
            Self::F11 => "f11",
            Self::F12 => "f12",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "backspace" => Some(Self::Backspace),
            "cmd" => Some(Self::Cmd),
            "ctrl" => Some(Self::Ctrl),
            "delete" => Some(Self::Delete),
            "down" => Some(Self::Down),
            "end" => Some(Self::End),
            "enter" => Some(Self::Enter),
            "escape" => Some(Self::Escape),
            "fn" => Some(Self::Fn),
            "home" => Some(Self::Home),
            "left" => Some(Self::Left),
            "option" => Some(Self::Option),
            "pagedown" => Some(Self::Pagedown),
            "pageup" => Some(Self::Pageup),
            "right" => Some(Self::Right),
            "shift" => Some(Self::Shift),
            "space" => Some(Self::Space),
            "tab" => Some(Self::Tab),
            "up" => Some(Self::Up),
            "f1" => Some(Self::F1),
            "f2" => Some(Self::F2),
            "f3" => Some(Self::F3),
            "f4" => Some(Self::F4),
            "f5" => Some(Self::F5),
            "f6" => Some(Self::F6),
            "f7" => Some(Self::F7),
            "f8" => Some(Self::F8),
            "f9" => Some(Self::F9),
            "f10" => Some(Self::F10),
            "f11" => Some(Self::F11),
            "f12" => Some(Self::F12),
            _ => None,
        }
    }
}

/// Press and let go of one key, together with any held modifiers. Give `key` or `character`; when both are there, `key` wins.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct PressCommand<'a> {
    /// A named key: one of `KeyName`, or an extra key the session offered. Not empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<Cow<'a, str>>,
    /// A character to type. Not empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub character: Option<Cow<'a, str>>,
}

/// Press one key and keep it down until `computer.release`. Give `key` or `character`; when both are there, `key` wins.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct HoldCommand<'a> {
    /// A named key: one of `KeyName`, or an extra key the session offered. Not empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<Cow<'a, str>>,
    /// A character to type. Not empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub character: Option<Cow<'a, str>>,
}

/// Let go of every key and button the client holds. It succeeds when nothing is held.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ReleaseCommand {
}

/// Type a text into whatever has the focus.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct TextCommand<'a> {
    /// The text, in any script.
    pub text: Cow<'a, str>,
}

/// Press a shortcut.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct HotkeyCommand<'a> {
    /// A name of `SymbolicHotkey`, or modifiers and one key joined with `+`. Case does not matter. Modifiers: `cmd` (`command`, `meta`, `super`), `option` (`alt`), `ctrl` (`control`), `shift`, `fn`. An unknown name fails with `invalid_command`.
    pub name: Cow<'a, str>,
    /// With `spotlight`, a text to search for. Ignored otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument: Option<Cow<'a, str>>,
}

/// Turn the wheel where the pointer is.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ScrollCommand {
    /// Pixels. Positive scrolls right.
    pub dx: i64,
    /// Pixels. Positive scrolls up, so the usual scroll down is negative.
    pub dy: i64,
}

/// Wait before the next command.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SleepCommand {
    /// Milliseconds from now.
    pub ms: f64,
}

/// Wait until a moment before the next command.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct WaitCommand {
    /// Seconds on the client's monotonic clock, the one results carry. A moment that has passed does not wait.
    pub timestamp: f64,
}

/// Stop. The live server ends its batches with one. It comes without a capture time, so it is answered `skipped/stale_context`, but the client still lets go of every held key and button.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct StopCommand {
}

/// End the session. Let go of everything held, answer `succeeded`, then send `session.close`. The server does not close by itself.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct HangupCommand {
}

/// Send one larger, sharper picture: a keyframe on the video track. Later commands go on meanwhile. Answer `succeeded` once `computer.inspect.started` has come for it, `failed/inspection_timeout` after 3 s without it, or `skipped/inspection_pending` when another inspect is open. It has no other field.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InspectCommand {
}

/// Show the user an action before it happens, with a countdown. It never clicks. Answer `succeeded` with `output.review` when the user lets it go on or the time runs out. The server refuses a success without that output.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfirmCommand<'a> {
    /// The point `[x, y]` the action is about, in pixels of the video picture, each 0 to 32768.
    pub at: Cow<'a, [f64]>,
    /// How long to show it, in milliseconds: above 0, at most 10000.
    pub ms: f64,
    /// What is about to happen, on one line. Not empty.
    pub action: Cow<'a, str>,
}

/// Take the open review away. The review ends `interrupted/review_cancelled`; this command succeeds even when none is open.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfirmCancelCommand {
}

/// What ink does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InkTool {
    /// Draw a line.
    #[serde(rename = "pen")]
    Pen,
    /// Pen 2: a separate pen with its own colour, size and last point.
    #[serde(rename = "pen2")]
    Pen2,
    /// Pen 3: a separate pen with its own colour, size and last point.
    #[serde(rename = "pen3")]
    Pen3,
    /// Pen 4: a separate pen with its own colour, size and last point.
    #[serde(rename = "pen4")]
    Pen4,
    /// Pen 5: a separate pen with its own colour, size and last point.
    #[serde(rename = "pen5")]
    Pen5,
    /// Pen 6: a separate pen with its own colour, size and last point.
    #[serde(rename = "pen6")]
    Pen6,
    /// Pen 7: a separate pen with its own colour, size and last point.
    #[serde(rename = "pen7")]
    Pen7,
    /// Write a text at a point.
    #[serde(rename = "text1")]
    Text1,
    /// The highlighter behind text and strokes: `gesture` turns it on and off or moves it.
    #[serde(rename = "bg")]
    Bg,
    /// Outline a part of the drawing, then copy, cut or paste it.
    #[serde(rename = "selection")]
    Selection,
    /// Rub out along the points.
    #[serde(rename = "eraser")]
    Eraser,
    /// The same as `eraser`.
    #[serde(rename = "erase")]
    Erase,
}

impl InkTool {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 12] = [Self::Pen, Self::Pen2, Self::Pen3, Self::Pen4, Self::Pen5, Self::Pen6, Self::Pen7, Self::Text1, Self::Bg, Self::Selection, Self::Eraser, Self::Erase];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 12] = ["pen", "pen2", "pen3", "pen4", "pen5", "pen6", "pen7", "text1", "bg", "selection", "eraser", "erase"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pen => "pen",
            Self::Pen2 => "pen2",
            Self::Pen3 => "pen3",
            Self::Pen4 => "pen4",
            Self::Pen5 => "pen5",
            Self::Pen6 => "pen6",
            Self::Pen7 => "pen7",
            Self::Text1 => "text1",
            Self::Bg => "bg",
            Self::Selection => "selection",
            Self::Eraser => "eraser",
            Self::Erase => "erase",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "pen" => Some(Self::Pen),
            "pen2" => Some(Self::Pen2),
            "pen3" => Some(Self::Pen3),
            "pen4" => Some(Self::Pen4),
            "pen5" => Some(Self::Pen5),
            "pen6" => Some(Self::Pen6),
            "pen7" => Some(Self::Pen7),
            "text1" => Some(Self::Text1),
            "bg" => Some(Self::Bg),
            "selection" => Some(Self::Selection),
            "eraser" => Some(Self::Eraser),
            "erase" => Some(Self::Erase),
            _ => None,
        }
    }
}

/// What a tool does with the points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InkGesture {
    /// `selection`: mark an area.
    #[serde(rename = "outline")]
    Outline,
    /// Draw the points as one stroke.
    #[serde(rename = "stroke")]
    Stroke,
    /// Keep the pen down after the points.
    #[serde(rename = "hold")]
    Hold,
    /// Take the pen or highlighter up.
    #[serde(rename = "lift")]
    Lift,
    /// Move without drawing.
    #[serde(rename = "move")]
    Move,
    /// Put the pen or highlighter down.
    #[serde(rename = "down")]
    Down,
    /// `bg`: turn the highlighter on.
    #[serde(rename = "on")]
    On,
    /// `bg`: turn the highlighter off.
    #[serde(rename = "off")]
    Off,
    /// `selection`: copy the marked area.
    #[serde(rename = "copy")]
    Copy,
    /// `selection`: cut the marked area.
    #[serde(rename = "cut")]
    Cut,
    /// `selection`: paste at the point.
    #[serde(rename = "paste")]
    Paste,
}

impl InkGesture {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 11] = [Self::Outline, Self::Stroke, Self::Hold, Self::Lift, Self::Move, Self::Down, Self::On, Self::Off, Self::Copy, Self::Cut, Self::Paste];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 11] = ["outline", "stroke", "hold", "lift", "move", "down", "on", "off", "copy", "cut", "paste"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Outline => "outline",
            Self::Stroke => "stroke",
            Self::Hold => "hold",
            Self::Lift => "lift",
            Self::Move => "move",
            Self::Down => "down",
            Self::On => "on",
            Self::Off => "off",
            Self::Copy => "copy",
            Self::Cut => "cut",
            Self::Paste => "paste",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "outline" => Some(Self::Outline),
            "stroke" => Some(Self::Stroke),
            "hold" => Some(Self::Hold),
            "lift" => Some(Self::Lift),
            "move" => Some(Self::Move),
            "down" => Some(Self::Down),
            "on" => Some(Self::On),
            "off" => Some(Self::Off),
            "copy" => Some(Self::Copy),
            "cut" => Some(Self::Cut),
            "paste" => Some(Self::Paste),
            _ => None,
        }
    }
}

/// Draw over the screen, without touching the app below. Answer `succeeded` as soon as the drawing is handed over; do not wait for an animation to end.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct InkCommand<'a> {
    /// What ink does.
    pub tool: InkTool,
    /// Points as `"x,y"` in pixels of the video picture. A sign in front of the first number (`"+10,0"`, `"-4,8"`) makes the point relative to the tool's last one. May be empty.
    pub points: Cow<'a, [Cow<'a, str>]>,
    /// What a tool does with the points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gesture: Option<InkGesture>,
    /// A name (black, blue, cyan, gray, green, orange, primary, purple, red, secondary, white, yellow) or a hex value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<Cow<'a, str>>,
    /// The width of the line, or the size of the text. Above 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<f64>,
    /// How fast to animate the drawing. Above 0. Without it, a stroke appears at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
    /// The text of `text1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<Cow<'a, str>>,
}

/// Turn the drawn pointer at its place.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct AngleCommand {
    /// Degrees. May be negative.
    pub degrees: f64,
}

/// Remove every drawing. It has no other field.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnnotationsClearCommand {
}

/// The model now works on this task. Nothing to do on the desktop: answer `succeeded`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskActivateCommand {
    /// The task.
    pub task_id: u64,
}

/// The task is dropped. Nothing to do on the desktop: answer `succeeded`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskDismissCommand {
    /// The task.
    pub task_id: u64,
}

/// The task is done. Nothing to do on the desktop: answer `succeeded`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskFinishCommand {
    /// The task.
    pub task_id: u64,
}

/// Draw a box. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct BoxCommand<'a> {
    /// Points as `"x,y"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub points: Option<Cow<'a, [Cow<'a, str>]>>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Draw a filled area. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct FillCommand<'a> {
    /// Points as `"x,y"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub points: Option<Cow<'a, [Cow<'a, str>]>>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Draw a rectangle. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct RectCommand<'a> {
    /// Points as `"x,y"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub points: Option<Cow<'a, [Cow<'a, str>]>>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Draw a line. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct LineCommand<'a> {
    /// Points as `"x,y"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub points: Option<Cow<'a, [Cow<'a, str>]>>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Draw a circle. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CircleCommand<'a> {
    /// Points as `"x,y"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub points: Option<Cow<'a, [Cow<'a, str>]>>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Draw an arc. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ArcCommand<'a> {
    /// Points as `"x,y"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub points: Option<Cow<'a, [Cow<'a, str>]>>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Draw a line through several points. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct PolylineCommand<'a> {
    /// Points as `"x,y"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub points: Option<Cow<'a, [Cow<'a, str>]>>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Draw a label. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct LabelCommand<'a> {
    /// Points as `"x,y"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub points: Option<Cow<'a, [Cow<'a, str>]>>,
    /// The label's text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<Cow<'a, str>>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Draw a canvas. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CanvasCommand<'a> {
    /// Points as `"x,y"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub points: Option<Cow<'a, [Cow<'a, str>]>>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Draw a platter. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct PlatterCommand<'a> {
    /// Points as `"x,y"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub points: Option<Cow<'a, [Cow<'a, str>]>>,
    /// Fields this description does not name, kept as they came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// List the canvases. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CanvasListCommand {
}

/// A command from the model. A command with any other `type`, or with a field missing or malformed, is answered `failed/invalid_command`, and the batch goes on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Command<'a> {
    /// Move the pointer. With a button held by `computer.drag`, this drags.
    #[serde(rename = "computer.move")]
    Move(MoveCommand),
    /// Press and let go of a mouse button where the pointer is.
    #[serde(rename = "computer.click")]
    Click(ClickCommand),
    /// Press a mouse button where the pointer is and keep it down. Moves then drag, and `computer.release` lets go.
    #[serde(rename = "computer.drag")]
    Drag(DragCommand),
    /// Press and let go of one key, together with any held modifiers. Give `key` or `character`; when both are there, `key` wins.
    #[serde(rename = "computer.press")]
    Press(PressCommand<'a>),
    /// Press one key and keep it down until `computer.release`. Give `key` or `character`; when both are there, `key` wins.
    #[serde(rename = "computer.hold")]
    Hold(HoldCommand<'a>),
    /// Let go of every key and button the client holds. It succeeds when nothing is held.
    #[serde(rename = "computer.release")]
    Release(ReleaseCommand),
    /// Type a text into whatever has the focus.
    #[serde(rename = "computer.text")]
    Text(TextCommand<'a>),
    /// Press a shortcut.
    #[serde(rename = "computer.hotkey")]
    Hotkey(HotkeyCommand<'a>),
    /// Turn the wheel where the pointer is.
    #[serde(rename = "computer.scroll")]
    Scroll(ScrollCommand),
    /// Wait before the next command.
    #[serde(rename = "computer.sleep")]
    Sleep(SleepCommand),
    /// Wait until a moment before the next command.
    #[serde(rename = "computer.wait")]
    Wait(WaitCommand),
    /// Stop. The live server ends its batches with one. It comes without a capture time, so it is answered `skipped/stale_context`, but the client still lets go of every held key and button.
    #[serde(rename = "computer.stop")]
    Stop(StopCommand),
    /// End the session. Let go of everything held, answer `succeeded`, then send `session.close`. The server does not close by itself.
    #[serde(rename = "computer.hangup")]
    Hangup(HangupCommand),
    /// Send one larger, sharper picture: a keyframe on the video track. Later commands go on meanwhile. Answer `succeeded` once `computer.inspect.started` has come for it, `failed/inspection_timeout` after 3 s without it, or `skipped/inspection_pending` when another inspect is open. It has no other field.
    #[serde(rename = "computer.inspect")]
    Inspect(InspectCommand),
    /// Show the user an action before it happens, with a countdown. It never clicks. Answer `succeeded` with `output.review` when the user lets it go on or the time runs out. The server refuses a success without that output.
    #[serde(rename = "computer.confirm")]
    Confirm(ConfirmCommand<'a>),
    /// Take the open review away. The review ends `interrupted/review_cancelled`; this command succeeds even when none is open.
    #[serde(rename = "computer.confirm.cancel")]
    ConfirmCancel(ConfirmCancelCommand),
    /// Draw over the screen, without touching the app below. Answer `succeeded` as soon as the drawing is handed over; do not wait for an animation to end.
    #[serde(rename = "computer.ink")]
    Ink(InkCommand<'a>),
    /// Turn the drawn pointer at its place.
    #[serde(rename = "computer.angle")]
    Angle(AngleCommand),
    /// Remove every drawing. It has no other field.
    #[serde(rename = "computer.annotations.clear")]
    AnnotationsClear(AnnotationsClearCommand),
    /// The model now works on this task. Nothing to do on the desktop: answer `succeeded`.
    #[serde(rename = "computer.task.activate")]
    TaskActivate(TaskActivateCommand),
    /// The task is dropped. Nothing to do on the desktop: answer `succeeded`.
    #[serde(rename = "computer.task.dismiss")]
    TaskDismiss(TaskDismissCommand),
    /// The task is done. Nothing to do on the desktop: answer `succeeded`.
    #[serde(rename = "computer.task.finish")]
    TaskFinish(TaskFinishCommand),
    /// Draw a box. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
    #[serde(rename = "computer.box")]
    Box(BoxCommand<'a>),
    /// Draw a filled area. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
    #[serde(rename = "computer.fill")]
    Fill(FillCommand<'a>),
    /// Draw a rectangle. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
    #[serde(rename = "computer.rect")]
    Rect(RectCommand<'a>),
    /// Draw a line. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
    #[serde(rename = "computer.line")]
    Line(LineCommand<'a>),
    /// Draw a circle. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
    #[serde(rename = "computer.circle")]
    Circle(CircleCommand<'a>),
    /// Draw an arc. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
    #[serde(rename = "computer.arc")]
    Arc(ArcCommand<'a>),
    /// Draw a line through several points. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
    #[serde(rename = "computer.polyline")]
    Polyline(PolylineCommand<'a>),
    /// Draw a label. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
    #[serde(rename = "computer.label")]
    Label(LabelCommand<'a>),
    /// Draw a canvas. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
    #[serde(rename = "computer.canvas")]
    Canvas(CanvasCommand<'a>),
    /// Draw a platter. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
    #[serde(rename = "computer.platter")]
    Platter(PlatterCommand<'a>),
    /// List the canvases. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.
    #[serde(rename = "computer.canvas.list")]
    CanvasList(CanvasListCommand),
}

/// The `type` of every [`Command`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CommandType {
    #[serde(rename = "computer.move")]
    Move,
    #[serde(rename = "computer.click")]
    Click,
    #[serde(rename = "computer.drag")]
    Drag,
    #[serde(rename = "computer.press")]
    Press,
    #[serde(rename = "computer.hold")]
    Hold,
    #[serde(rename = "computer.release")]
    Release,
    #[serde(rename = "computer.text")]
    Text,
    #[serde(rename = "computer.hotkey")]
    Hotkey,
    #[serde(rename = "computer.scroll")]
    Scroll,
    #[serde(rename = "computer.sleep")]
    Sleep,
    #[serde(rename = "computer.wait")]
    Wait,
    #[serde(rename = "computer.stop")]
    Stop,
    #[serde(rename = "computer.hangup")]
    Hangup,
    #[serde(rename = "computer.inspect")]
    Inspect,
    #[serde(rename = "computer.confirm")]
    Confirm,
    #[serde(rename = "computer.confirm.cancel")]
    ConfirmCancel,
    #[serde(rename = "computer.ink")]
    Ink,
    #[serde(rename = "computer.angle")]
    Angle,
    #[serde(rename = "computer.annotations.clear")]
    AnnotationsClear,
    #[serde(rename = "computer.task.activate")]
    TaskActivate,
    #[serde(rename = "computer.task.dismiss")]
    TaskDismiss,
    #[serde(rename = "computer.task.finish")]
    TaskFinish,
    #[serde(rename = "computer.box")]
    Box,
    #[serde(rename = "computer.fill")]
    Fill,
    #[serde(rename = "computer.rect")]
    Rect,
    #[serde(rename = "computer.line")]
    Line,
    #[serde(rename = "computer.circle")]
    Circle,
    #[serde(rename = "computer.arc")]
    Arc,
    #[serde(rename = "computer.polyline")]
    Polyline,
    #[serde(rename = "computer.label")]
    Label,
    #[serde(rename = "computer.canvas")]
    Canvas,
    #[serde(rename = "computer.platter")]
    Platter,
    #[serde(rename = "computer.canvas.list")]
    CanvasList,
}

impl CommandType {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 33] = [Self::Move, Self::Click, Self::Drag, Self::Press, Self::Hold, Self::Release, Self::Text, Self::Hotkey, Self::Scroll, Self::Sleep, Self::Wait, Self::Stop, Self::Hangup, Self::Inspect, Self::Confirm, Self::ConfirmCancel, Self::Ink, Self::Angle, Self::AnnotationsClear, Self::TaskActivate, Self::TaskDismiss, Self::TaskFinish, Self::Box, Self::Fill, Self::Rect, Self::Line, Self::Circle, Self::Arc, Self::Polyline, Self::Label, Self::Canvas, Self::Platter, Self::CanvasList];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 33] = ["computer.move", "computer.click", "computer.drag", "computer.press", "computer.hold", "computer.release", "computer.text", "computer.hotkey", "computer.scroll", "computer.sleep", "computer.wait", "computer.stop", "computer.hangup", "computer.inspect", "computer.confirm", "computer.confirm.cancel", "computer.ink", "computer.angle", "computer.annotations.clear", "computer.task.activate", "computer.task.dismiss", "computer.task.finish", "computer.box", "computer.fill", "computer.rect", "computer.line", "computer.circle", "computer.arc", "computer.polyline", "computer.label", "computer.canvas", "computer.platter", "computer.canvas.list"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Move => "computer.move",
            Self::Click => "computer.click",
            Self::Drag => "computer.drag",
            Self::Press => "computer.press",
            Self::Hold => "computer.hold",
            Self::Release => "computer.release",
            Self::Text => "computer.text",
            Self::Hotkey => "computer.hotkey",
            Self::Scroll => "computer.scroll",
            Self::Sleep => "computer.sleep",
            Self::Wait => "computer.wait",
            Self::Stop => "computer.stop",
            Self::Hangup => "computer.hangup",
            Self::Inspect => "computer.inspect",
            Self::Confirm => "computer.confirm",
            Self::ConfirmCancel => "computer.confirm.cancel",
            Self::Ink => "computer.ink",
            Self::Angle => "computer.angle",
            Self::AnnotationsClear => "computer.annotations.clear",
            Self::TaskActivate => "computer.task.activate",
            Self::TaskDismiss => "computer.task.dismiss",
            Self::TaskFinish => "computer.task.finish",
            Self::Box => "computer.box",
            Self::Fill => "computer.fill",
            Self::Rect => "computer.rect",
            Self::Line => "computer.line",
            Self::Circle => "computer.circle",
            Self::Arc => "computer.arc",
            Self::Polyline => "computer.polyline",
            Self::Label => "computer.label",
            Self::Canvas => "computer.canvas",
            Self::Platter => "computer.platter",
            Self::CanvasList => "computer.canvas.list",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "computer.move" => Some(Self::Move),
            "computer.click" => Some(Self::Click),
            "computer.drag" => Some(Self::Drag),
            "computer.press" => Some(Self::Press),
            "computer.hold" => Some(Self::Hold),
            "computer.release" => Some(Self::Release),
            "computer.text" => Some(Self::Text),
            "computer.hotkey" => Some(Self::Hotkey),
            "computer.scroll" => Some(Self::Scroll),
            "computer.sleep" => Some(Self::Sleep),
            "computer.wait" => Some(Self::Wait),
            "computer.stop" => Some(Self::Stop),
            "computer.hangup" => Some(Self::Hangup),
            "computer.inspect" => Some(Self::Inspect),
            "computer.confirm" => Some(Self::Confirm),
            "computer.confirm.cancel" => Some(Self::ConfirmCancel),
            "computer.ink" => Some(Self::Ink),
            "computer.angle" => Some(Self::Angle),
            "computer.annotations.clear" => Some(Self::AnnotationsClear),
            "computer.task.activate" => Some(Self::TaskActivate),
            "computer.task.dismiss" => Some(Self::TaskDismiss),
            "computer.task.finish" => Some(Self::TaskFinish),
            "computer.box" => Some(Self::Box),
            "computer.fill" => Some(Self::Fill),
            "computer.rect" => Some(Self::Rect),
            "computer.line" => Some(Self::Line),
            "computer.circle" => Some(Self::Circle),
            "computer.arc" => Some(Self::Arc),
            "computer.polyline" => Some(Self::Polyline),
            "computer.label" => Some(Self::Label),
            "computer.canvas" => Some(Self::Canvas),
            "computer.platter" => Some(Self::Platter),
            "computer.canvas.list" => Some(Self::CanvasList),
            _ => None,
        }
    }
}

/// Timings from the client. Three kinds: `startup` is the client's first event of all, `command` follows each command result at once, and `guardian` follows each safety check.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct TelemetryReport<'a> {
    /// A new id for this event: an upper-case UUID v4. The server's `error` and `input.accepted` events name it as `client_event_id`. At most 64 UTF-8 bytes.
    pub event_id: Cow<'a, str>,
    /// The records. The recorded app sends one per event.
    pub records: Cow<'a, [TelemetryRecord<'a>]>,
}

/// How long the connection took.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct StartupRecord {
    /// When it was measured. NTP milliseconds (milliseconds since 1900-01-01 UTC, which is Unix milliseconds plus 2208988800000).
    pub observed_at_ntp_ms: u64,
    /// The timings.
    pub data: StartupTimings,
}

/// The timings.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct StartupTimings {
    /// Milliseconds from sending the offer to the data channel opening.
    pub offer_to_data_channel_open_ms: u64,
    /// Milliseconds from the data channel opening to `session.created`.
    pub data_channel_open_to_session_created_ms: u64,
}

/// How long one command took.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandRecord<'a> {
    /// When it was measured. NTP milliseconds (milliseconds since 1900-01-01 UTC, which is Unix milliseconds plus 2208988800000).
    pub observed_at_ntp_ms: u64,
    /// The timings.
    pub data: CommandTimings<'a>,
}

/// The timings.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandTimings<'a> {
    /// The command. At most 64 UTF-8 bytes.
    pub command_id: Cow<'a, str>,
    /// The capture time the command came with. NTP milliseconds (milliseconds since 1900-01-01 UTC, which is Unix milliseconds plus 2208988800000).
    pub input_video_capture_ntp_ms: u64,
    /// Milliseconds from that picture to the command's arrival.
    pub capture_to_ready_ms: u64,
    /// Milliseconds from its arrival to its start.
    pub ready_to_start_ms: u64,
    /// Milliseconds it ran.
    pub execution_ms: u64,
}

/// How long the client waited for a safety check.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct GuardianRecord<'a> {
    /// When it was measured. NTP milliseconds (milliseconds since 1900-01-01 UTC, which is Unix milliseconds plus 2208988800000).
    pub observed_at_ntp_ms: u64,
    /// The timings.
    pub data: GuardianTimings<'a>,
}

/// The timings.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct GuardianTimings<'a> {
    /// The check. At most 64 UTF-8 bytes.
    pub check_id: Cow<'a, str>,
    /// Milliseconds from `computer.safety.started` to `computer.safety.finished`.
    pub client_wait_ms: u64,
}

/// One measurement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum TelemetryRecord<'a> {
    /// How long the connection took.
    #[serde(rename = "startup")]
    Startup(StartupRecord),
    /// How long one command took.
    #[serde(rename = "command")]
    Command(CommandRecord<'a>),
    /// How long the client waited for a safety check.
    #[serde(rename = "guardian")]
    Guardian(GuardianRecord<'a>),
}

/// The `type` of every [`TelemetryRecord`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TelemetryRecordType {
    #[serde(rename = "startup")]
    Startup,
    #[serde(rename = "command")]
    Command,
    #[serde(rename = "guardian")]
    Guardian,
}

impl TelemetryRecordType {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 3] = [Self::Startup, Self::Command, Self::Guardian];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 3] = ["startup", "command", "guardian"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Startup => "startup",
            Self::Command => "command",
            Self::Guardian => "guardian",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "startup" => Some(Self::Startup),
            "command" => Some(Self::Command),
            "guardian" => Some(Self::Guardian),
            _ => None,
        }
    }
}

/// What the client did with a memory update.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UpdateOutcome {
    /// It is saved.
    #[serde(rename = "committed")]
    Committed,
    /// It is not saved.
    #[serde(rename = "rejected")]
    Rejected,
}

impl UpdateOutcome {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 2] = [Self::Committed, Self::Rejected];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 2] = ["committed", "rejected"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Committed => "committed",
            Self::Rejected => "rejected",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "committed" => Some(Self::Committed),
            "rejected" => Some(Self::Rejected),
            _ => None,
        }
    }
}

/// The answer to a `memory.update`. Send it only once the change is safely saved, and in the order the updates came.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryUpdated<'a> {
    /// A new id for this event: an upper-case UUID v4. The server's `error` and `input.accepted` events name it as `client_event_id`. At most 64 UTF-8 bytes.
    pub event_id: Cow<'a, str>,
    /// The update. At most 64 UTF-8 bytes.
    pub update_id: Cow<'a, str>,
    /// What the client did with a memory update.
    pub outcome: UpdateOutcome,
    /// The client's revision after a committed update: `base_revision` plus 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    /// Why it was rejected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<Cow<'a, str>>,
}

/// How a command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ResultStatus {
    /// It ran.
    #[serde(rename = "succeeded")]
    Succeeded,
    /// It could not run. `code` says why.
    #[serde(rename = "failed")]
    Failed,
    /// It was not run, on purpose. `code` says why.
    #[serde(rename = "skipped")]
    Skipped,
    /// It was stopped. `code` says why.
    #[serde(rename = "interrupted")]
    Interrupted,
}

impl ResultStatus {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 4] = [Self::Succeeded, Self::Failed, Self::Skipped, Self::Interrupted];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 4] = ["succeeded", "failed", "skipped", "interrupted"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Interrupted => "interrupted",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "succeeded" => Some(Self::Succeeded),
            "failed" => Some(Self::Failed),
            "skipped" => Some(Self::Skipped),
            "interrupted" => Some(Self::Interrupted),
            _ => None,
        }
    }
}

/// Why a command did not succeed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ResultCode {
    /// With `skipped`: the command was decided on too old a picture, or came without a capture time.
    #[serde(rename = "stale_context")]
    StaleContext,
    /// With `interrupted`: the user moved the mouse or pressed a key.
    #[serde(rename = "user_input")]
    UserInput,
    /// With `failed`: the type is unknown, or a field is missing or malformed.
    #[serde(rename = "invalid_command")]
    InvalidCommand,
    /// With `failed`: the desktop refused it, a position was outside the picture, or too many commands were waiting.
    #[serde(rename = "execution_failed")]
    ExecutionFailed,
    /// With `failed`: no `computer.inspect.started` came in time.
    #[serde(rename = "inspection_timeout")]
    InspectionTimeout,
    /// With `skipped`: another inspect was open.
    #[serde(rename = "inspection_pending")]
    InspectionPending,
    /// With `interrupted`: the review was cancelled or replaced.
    #[serde(rename = "review_cancelled")]
    ReviewCancelled,
    /// The inspect would show nothing the video does not. Known from the macOS app; this client never sends it.
    #[serde(rename = "no_more_detail")]
    NoMoreDetail,
}

impl ResultCode {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 8] = [Self::StaleContext, Self::UserInput, Self::InvalidCommand, Self::ExecutionFailed, Self::InspectionTimeout, Self::InspectionPending, Self::ReviewCancelled, Self::NoMoreDetail];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 8] = ["stale_context", "user_input", "invalid_command", "execution_failed", "inspection_timeout", "inspection_pending", "review_cancelled", "no_more_detail"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StaleContext => "stale_context",
            Self::UserInput => "user_input",
            Self::InvalidCommand => "invalid_command",
            Self::ExecutionFailed => "execution_failed",
            Self::InspectionTimeout => "inspection_timeout",
            Self::InspectionPending => "inspection_pending",
            Self::ReviewCancelled => "review_cancelled",
            Self::NoMoreDetail => "no_more_detail",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "stale_context" => Some(Self::StaleContext),
            "user_input" => Some(Self::UserInput),
            "invalid_command" => Some(Self::InvalidCommand),
            "execution_failed" => Some(Self::ExecutionFailed),
            "inspection_timeout" => Some(Self::InspectionTimeout),
            "inspection_pending" => Some(Self::InspectionPending),
            "review_cancelled" => Some(Self::ReviewCancelled),
            "no_more_detail" => Some(Self::NoMoreDetail),
            _ => None,
        }
    }
}

/// How a review ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReviewOutcome {
    /// The user let it go on (the Tab key).
    #[serde(rename = "continued")]
    Continued,
    /// The time ran out.
    #[serde(rename = "elapsed")]
    Elapsed,
}

impl ReviewOutcome {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 2] = [Self::Continued, Self::Elapsed];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 2] = ["continued", "elapsed"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Continued => "continued",
            Self::Elapsed => "elapsed",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "continued" => Some(Self::Continued),
            "elapsed" => Some(Self::Elapsed),
            _ => None,
        }
    }
}

/// The output of `computer.confirm`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewOutput {
    /// How a review ended.
    pub review: ReviewOutcome,
}

/// What a command returned. Only `computer.confirm` returns something, and must; the server refuses an output on any other command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CommandOutput<'a> {
    /// The output of `computer.confirm`.
    Review(ReviewOutput),
    /// A text. Known from the macOS app; this client never sends it.
    Text(Cow<'a, str>),
}

/// How one command ended.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandResult<'a> {
    /// The command. At most 64 UTF-8 bytes.
    pub command_id: Cow<'a, str>,
    /// How a command ended.
    pub status: ResultStatus,
    /// Why it did not succeed. Leave it out with `succeeded`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<ResultCode>,
    /// When it ended, with `succeeded` only: seconds on the client's monotonic clock, written with six decimals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<crate::Seconds>,
    /// What a command returned. Only `computer.confirm` returns something, and must; the server refuses an output on any other command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<CommandOutput<'a>>,
}

/// How a command ended. Send one event per command, in the order of the commands (inspect and confirm answer when they are done), each followed at once by its `command` telemetry record.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandResults<'a> {
    /// A new id for this event: an upper-case UUID v4. The server's `error` and `input.accepted` events name it as `client_event_id`. At most 64 UTF-8 bytes.
    pub event_id: Cow<'a, str>,
    /// The keys the client holds down now, in the order they were pressed: names of `KeyName`, or one printable ASCII character.
    pub held_modifiers: Cow<'a, [Cow<'a, str>]>,
    /// The results. The recorded app sends one per event.
    pub results: Cow<'a, [CommandResult<'a>]>,
}

/// Which real input a refusal is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NackScope {
    /// The mouse moved.
    #[serde(rename = "pointer")]
    Pointer,
    /// A key or modifier.
    #[serde(rename = "keyboard")]
    Keyboard,
    /// A button, a drag, the wheel or a gesture.
    #[serde(rename = "all")]
    All,
}

impl NackScope {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 3] = [Self::Pointer, Self::Keyboard, Self::All];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 3] = ["pointer", "keyboard", "all"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pointer => "pointer",
            Self::Keyboard => "keyboard",
            Self::All => "all",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "pointer" => Some(Self::Pointer),
            "keyboard" => Some(Self::Keyboard),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

/// The user is using the mouse or keyboard, so the client is not running commands. Send it once per video picture while the user is active, for each scope, with the same `since` and a later `latest`, and stop when the user stops. Never send it without real input.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct InputNack<'a> {
    /// A new id for this event: an upper-case UUID v4. The server's `error` and `input.accepted` events name it as `client_event_id`. At most 64 UTF-8 bytes.
    pub event_id: Cow<'a, str>,
    /// `NACK user-input scope=<scope> since=<seconds> latest=<seconds>`. The scope is a `NackScope`. The times are the first and the last real input, in seconds on the client's monotonic clock with exactly six decimals; the server refuses another form with `invalid_event`.
    pub nack: Cow<'a, str>,
    /// The keys the client holds down now, as in `computer.command.results`.
    pub held_modifiers: Cow<'a, [Cow<'a, str>]>,
}

/// Text for the model: a request from the user, or the instructions of a program. This is how instructions are set: send them as the first text, right after the startup telemetry. Every text becomes a task.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct InputTextAppend<'a> {
    /// A new id for this event: an upper-case UUID v4. The server's `error` and `input.accepted` events name it as `client_event_id`. At most 64 UTF-8 bytes.
    pub event_id: Cow<'a, str>,
    /// The text's id. Use the same value as `event_id`. The task it makes carries it. At most 64 UTF-8 bytes.
    pub submission_id: Cow<'a, str>,
    /// Where a piece of user text came from.
    pub source: TextSource,
    /// The text. This client sends 1 to 8192 bytes of UTF-8.
    pub text: Cow<'a, str>,
}

/// How a tool call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ToolStatus {
    /// It ran.
    #[serde(rename = "succeeded")]
    Succeeded,
    /// It did not.
    #[serde(rename = "failed")]
    Failed,
}

impl ToolStatus {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 2] = [Self::Succeeded, Self::Failed];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 2] = ["succeeded", "failed"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "succeeded" => Some(Self::Succeeded),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// The answer to a `tool.call`. A client that declares no tools answers `failed` with the output `Tool not declared by Skydive.`
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResultSubmit<'a> {
    /// A new id for this event: an upper-case UUID v4. The server's `error` and `input.accepted` events name it as `client_event_id`. At most 64 UTF-8 bytes.
    pub event_id: Cow<'a, str>,
    /// The call. At most 64 UTF-8 bytes.
    pub call_id: Cow<'a, str>,
    /// How a tool call ended.
    pub status: ToolStatus,
    /// What the tool returned.
    pub output: Cow<'a, str>,
}

/// End the session. Send nothing after it. The server answers `session.closed`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionClose<'a> {
    /// A new id for this event: an upper-case UUID v4. The server's `error` and `input.accepted` events name it as `client_event_id`. At most 64 UTF-8 bytes.
    pub event_id: Cow<'a, str>,
}

/// What went wrong in the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ClientErrorCode {
    /// A command could not run.
    #[serde(rename = "command_failed")]
    CommandFailed,
}

impl ClientErrorCode {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 1] = [Self::CommandFailed];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 1] = ["command_failed"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CommandFailed => "command_failed",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "command_failed" => Some(Self::CommandFailed),
            _ => None,
        }
    }
}

/// Something went wrong in the client. Sent after the result of a failed command. Skipped commands do not get one.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientErrorReport<'a> {
    /// A new id for this event: an upper-case UUID v4. The server's `error` and `input.accepted` events name it as `client_event_id`. At most 64 UTF-8 bytes.
    pub event_id: Cow<'a, str>,
    /// What went wrong in the client.
    pub code: ClientErrorCode,
    /// A fixed text: `Command failed.`, `Invalid Skydive command.` or `Client command queue is full.`
    pub message: Cow<'a, str>,
    /// When it happened. NTP milliseconds (milliseconds since 1900-01-01 UTC, which is Unix milliseconds plus 2208988800000).
    pub observed_at_ntp_ms: u64,
    /// The command. At most 64 UTF-8 bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_id: Option<Cow<'a, str>>,
}

/// One piece of a history page, for a `memory.history.request` without `stream`. The page's JSON is cut into pieces of at most 32768 bytes; a character may be split between two.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryPage<'a> {
    /// A new id for this event: an upper-case UUID v4. The server's `error` and `input.accepted` events name it as `client_event_id`. At most 64 UTF-8 bytes.
    pub event_id: Cow<'a, str>,
    /// From the request.
    pub origin_revision: u64,
    /// From the request.
    pub page_index: u64,
    /// The piece's place, from 0.
    pub chunk_index: u32,
    /// How many pieces the page has.
    pub chunk_count: u32,
    /// The piece in base64, with padding.
    pub data: Cow<'a, str>,
}

/// Every text event the client sends. History also goes out as binary messages (`historyFrame`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ClientEvent<'a> {
    /// Timings from the client. Three kinds: `startup` is the client's first event of all, `command` follows each command result at once, and `guardian` follows each safety check.
    #[serde(rename = "telemetry.report")]
    TelemetryReport(TelemetryReport<'a>),
    /// The answer to a `memory.update`. Send it only once the change is safely saved, and in the order the updates came.
    #[serde(rename = "memory.updated")]
    MemoryUpdated(MemoryUpdated<'a>),
    /// How a command ended. Send one event per command, in the order of the commands (inspect and confirm answer when they are done), each followed at once by its `command` telemetry record.
    #[serde(rename = "computer.command.results")]
    CommandResults(CommandResults<'a>),
    /// The user is using the mouse or keyboard, so the client is not running commands. Send it once per video picture while the user is active, for each scope, with the same `since` and a later `latest`, and stop when the user stops. Never send it without real input.
    #[serde(rename = "computer.input.nack")]
    InputNack(InputNack<'a>),
    /// Text for the model: a request from the user, or the instructions of a program. This is how instructions are set: send them as the first text, right after the startup telemetry. Every text becomes a task.
    #[serde(rename = "input.text.append")]
    InputTextAppend(InputTextAppend<'a>),
    /// The answer to a `tool.call`. A client that declares no tools answers `failed` with the output `Tool not declared by Skydive.`
    #[serde(rename = "tool.result.submit")]
    ToolResultSubmit(ToolResultSubmit<'a>),
    /// End the session. Send nothing after it. The server answers `session.closed`.
    #[serde(rename = "session.close")]
    SessionClose(SessionClose<'a>),
    /// Something went wrong in the client. Sent after the result of a failed command. Skipped commands do not get one.
    #[serde(rename = "client.error")]
    ClientErrorReport(ClientErrorReport<'a>),
    /// The sender does not have the attachment. Either side can send it.
    #[serde(rename = "memory.attachment.unavailable")]
    AttachmentUnavailable(AttachmentUnavailable<'a>),
    /// One piece of a history page, for a `memory.history.request` without `stream`. The page's JSON is cut into pieces of at most 32768 bytes; a character may be split between two.
    #[serde(rename = "memory.history.page")]
    HistoryPage(HistoryPage<'a>),
}

/// The `type` of every [`ClientEvent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ClientEventType {
    #[serde(rename = "telemetry.report")]
    TelemetryReport,
    #[serde(rename = "memory.updated")]
    MemoryUpdated,
    #[serde(rename = "computer.command.results")]
    CommandResults,
    #[serde(rename = "computer.input.nack")]
    InputNack,
    #[serde(rename = "input.text.append")]
    InputTextAppend,
    #[serde(rename = "tool.result.submit")]
    ToolResultSubmit,
    #[serde(rename = "session.close")]
    SessionClose,
    #[serde(rename = "client.error")]
    ClientErrorReport,
    #[serde(rename = "memory.attachment.unavailable")]
    AttachmentUnavailable,
    #[serde(rename = "memory.history.page")]
    HistoryPage,
}

impl ClientEventType {
    /// Every value, in the schema's order.
    pub const ALL: [Self; 10] = [Self::TelemetryReport, Self::MemoryUpdated, Self::CommandResults, Self::InputNack, Self::InputTextAppend, Self::ToolResultSubmit, Self::SessionClose, Self::ClientErrorReport, Self::AttachmentUnavailable, Self::HistoryPage];
    /// [`Self::ALL`] as the wire writes them.
    pub const NAMES: [&'static str; 10] = ["telemetry.report", "memory.updated", "computer.command.results", "computer.input.nack", "input.text.append", "tool.result.submit", "session.close", "client.error", "memory.attachment.unavailable", "memory.history.page"];

    /// The value as the wire writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TelemetryReport => "telemetry.report",
            Self::MemoryUpdated => "memory.updated",
            Self::CommandResults => "computer.command.results",
            Self::InputNack => "computer.input.nack",
            Self::InputTextAppend => "input.text.append",
            Self::ToolResultSubmit => "tool.result.submit",
            Self::SessionClose => "session.close",
            Self::ClientErrorReport => "client.error",
            Self::AttachmentUnavailable => "memory.attachment.unavailable",
            Self::HistoryPage => "memory.history.page",
        }
    }

    /// The value the wire writes as `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "telemetry.report" => Some(Self::TelemetryReport),
            "memory.updated" => Some(Self::MemoryUpdated),
            "computer.command.results" => Some(Self::CommandResults),
            "computer.input.nack" => Some(Self::InputNack),
            "input.text.append" => Some(Self::InputTextAppend),
            "tool.result.submit" => Some(Self::ToolResultSubmit),
            "session.close" => Some(Self::SessionClose),
            "client.error" => Some(Self::ClientErrorReport),
            "memory.attachment.unavailable" => Some(Self::AttachmentUnavailable),
            "memory.history.page" => Some(Self::HistoryPage),
            _ => None,
        }
    }
}

opaque_debug!(AbsoluteCoordinate, AngleCommand, AnnotationsClearCommand, ApiError<'_>, ArcCommand<'_>, AttachmentChunk<'_>, AttachmentRequest<'_>, AttachmentUnavailable<'_>, AudioClear<'_>, BoxCommand<'_>, CanvasCommand<'_>, CanvasListCommand, CircleCommand<'_>, ClickCommand, ClientErrorReport<'_>, CommandRecord<'_>, CommandResult<'_>, CommandResults<'_>, CommandTimings<'_>, CommandUpdate<'_>, ComputerCommands<'_>, ComputerConfig<'_>, ConfirmCancelCommand, ConfirmCommand<'_>, CreateSessionRequest<'_>, CreateSessionResponse<'_>, CreatedSession<'_>, DeferredFiles, DeferredTasks<'_>, DragCommand, DrawingConfig<'_>, EffectiveComputer<'_>, ErrorResponse<'_>, FillCommand<'_>, GuardianRecord<'_>, GuardianTimings<'_>, HangupCommand, HistoryCursor<'_>, HistoryItem<'_>, HistoryPage<'_>, HistoryRequest<'_>, HoldCommand<'_>, HotkeyCommand<'_>, InkCommand<'_>, InputAccepted<'_>, InputNack<'_>, InputTextAppend<'_>, InspectCommand, InspectStarted<'_>, KeyboardConfig<'_>, LabelCommand<'_>, LabelUpdated<'_>, LineCommand<'_>, MemoryFile<'_>, MemoryUpdate<'_>, MemoryUpdateBody<'_>, MemoryUpdateChunk<'_>, MemoryUpdated<'_>, MoveCommand, PlatterCommand<'_>, PolylineCommand<'_>, PressCommand<'_>, RectCommand<'_>, RelativeCoordinate, ReleaseCommand, ReviewOutput, SafetyFinished<'_>, SafetyStarted<'_>, ScrollCommand, ServerError<'_>, ServerErrorDetail<'_>, SessionClose<'_>, SessionClosed<'_>, SessionConfig<'_>, SessionCreated<'_>, SessionInfo<'_>, SleepCommand, StartupRecord, StartupTimings, StateSnapshot<'_>, StopCommand, Task<'_>, TaskActivateCommand, TaskDismissCommand, TaskFinishCommand, TelemetryFrame<'_>, TelemetryReport<'_>, TextCommand<'_>, TimingConfig, ToolCall<'_>, ToolResultSubmit<'_>, TransportAnswer<'_>, TransportOffer<'_>, WaitCommand);
