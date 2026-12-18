//! The events W21 sends and their parameters (plan §9.4's table): a closed vocabulary. Every value
//! is one of the labels declared here, a bucket ([`super::bucket`]), a setup step number or one of
//! our own version numbers. There is no free-text field, so a title, a typed or spoken word, a file
//! name, an id or a token has nowhere to go.

use serde_json::{Map, Value, json};

use super::bucket::{CountBucket, DurationBucket};

/// Defines a closed set of labels: the enum, its labels in order, and `label`/`parse`.
macro_rules! labels {
    ($(#[$doc:meta])* $name:ident { $($variant:ident => $label:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name { $($variant),+ }

        impl $name {
            /// Every value, in order.
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            #[must_use]
            pub const fn label(self) -> &'static str {
                match self { $(Self::$variant => $label),+ }
            }

            /// The value a label names.
            #[must_use]
            pub fn parse(label: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|v| v.label() == label)
            }
        }
    };
}

labels!(
    /// How a session was started (`wd_session_start.trigger`).
    Trigger { Click => "click", Talk => "talk", WakeWord => "wake_word", Hotkey => "hotkey", Cli => "cli" }
);
labels!(
    /// How the person spoke to it (`wd_session_start.input`).
    Input { Voice => "voice", Text => "text" }
);
labels!(
    /// Who ended a session (`wd_session_end.reason`).
    EndReason { User => "user", Hangup => "hangup", Server => "server", Error => "error" }
);
labels!(
    /// How a first-run step went (`wd_setup_step.outcome`).
    StepOutcome { Done => "done", Skipped => "skipped", Failed => "failed", Quit => "quit" }
);
labels!(
    /// A menu item that was used (`wd_feature.name`).
    Feature { Screen => "screen", TasksAndNotes => "tasks_and_notes" }
);
labels!(
    /// The tool families `wd_tools` counts, in its parameter order.
    Tool {
        Pointer => "pointer", Keyboard => "keyboard", Text => "text", Scroll => "scroll", Drag => "drag", Ink => "ink",
        Inspect => "inspect", Review => "review", Spotlight => "spotlight", Sleep => "sleep", Memory => "memory",
    }
);

/// How many tool families there are.
pub const TOOL_FAMILIES: usize = 11;

/// The error codes an event may carry: the CX §5 cards (the droid's and the call's own), the call
/// link's failures, the first-run steps' errors, and `OTHER` for any other reason, which is never
/// sent as itself.
pub const ERROR_CODES: [&str; 23] = [
    "SKYDIVE_CONNECTION_LOST",
    "SKYDIVE_PROTOCOL_ERROR",
    "SKYDIVE_CALL_ENDED",
    "SKYDIVE_STORE_UNREADABLE",
    "SECURE_DESKTOP",
    "DISPLAY_GRANT_REQUIRED",
    "SKYDIVE_NO_ACCESS",
    "SKYDIVE_BUSY",
    "SKYDIVE_BUSY_UNSURE",
    "SKYDIVE_CLIENT_OUTDATED",
    "SCREEN_CAPTURE_UNAVAILABLE",
    "AGENT_NOT_READY",
    "CALL_FAILED",
    "WIFEDIVE_REFUSED",
    "WIFEDIVE_UNREACHABLE",
    "WIFEDIVE_CALL_FAILED",
    "WIFEDIVE_OUTCOME_UNKNOWN",
    "MICROPHONE_UNAVAILABLE",
    "DISPLAY_NOT_CONFIRMED",
    "WIFEDIVE_NOT_SAVED",
    "WIFEDIVE_NOT_SET_UP",
    "SKYDIVE_NOT_INTERACTIVE",
    OTHER,
];

const OTHER: &str = "OTHER";

/// The codes a call's end carries: the tracker sends them with `wd_session_end`, so a `say`
/// refused with one of them does not send it again.
pub const CALL_ENDS: [&str; 5] =
    ["SKYDIVE_CONNECTION_LOST", "SKYDIVE_PROTOCOL_ERROR", "SKYDIVE_CALL_ENDED", "SKYDIVE_STORE_UNREADABLE", "SECURE_DESKTOP"];

/// One of [`ERROR_CODES`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrorCode(&'static str);

impl ErrorCode {
    /// The declared code `reason` is, if it is one.
    #[must_use]
    pub fn known(reason: &str) -> Option<Self> {
        ERROR_CODES.iter().find(|c| **c == reason).map(|c| Self(c))
    }

    /// The declared code `reason` is, else `OTHER`.
    #[must_use]
    pub fn or_other(reason: &str) -> Self {
        Self::known(reason).unwrap_or(Self(OTHER))
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        self.0
    }
}

/// The CX §3.1 first-run steps, 1 to 7.
pub const SETUP_STEPS: std::ops::RangeInclusive<u8> = 1..=7;

/// One of [`SETUP_STEPS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step(u8);

impl Step {
    #[must_use]
    pub fn new(n: u64) -> Option<Self> {
        u8::try_from(n).ok().filter(|n| SETUP_STEPS.contains(n)).map(Self)
    }
}

/// One of our release versions, `major.minor.patch` (a pre-release's suffix is not sent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    major: u32,
    minor: u32,
    patch: u32,
}

impl Version {
    /// `1.2.3` or `1.2.3-rc.1`, digits only in the three numbers.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let core = text.split(['-', '+']).next()?;
        let mut parts = core.split('.').map(|p| p.parse::<u32>().ok().filter(|_| p.bytes().all(|b| b.is_ascii_digit())));
        let v = Self { major: parts.next()??, minor: parts.next()??, patch: parts.next()?? };
        parts.next().is_none().then_some(v)
    }

    fn text(self) -> String {
        format!("{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// `wd_session_end`'s parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionEnd {
    pub reason: EndReason,
    pub error_code: Option<ErrorCode>,
    pub duration: DurationBucket,
    pub commands: CountBucket,
    pub interrupts: CountBucket,
    pub talk_to_listening: DurationBucket,
    pub first_audio: DurationBucket,
}

/// An event of plan §9.4's table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Install,
    Update { from: Version },
    SetupStep { step: Step, outcome: StepOutcome, error_code: Option<ErrorCode> },
    SetupComplete { duration: DurationBucket },
    SessionStart { trigger: Trigger, input: Input },
    SessionEnd(SessionEnd),
    Tools([CountBucket; TOOL_FAMILIES]),
    Error { code: ErrorCode },
    Feature { name: Feature },
}

impl Event {
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Install => "wd_install",
            Self::Update { .. } => "wd_update",
            Self::SetupStep { .. } => "wd_setup_step",
            Self::SetupComplete { .. } => "wd_setup_complete",
            Self::SessionStart { .. } => "wd_session_start",
            Self::SessionEnd(_) => "wd_session_end",
            Self::Tools(_) => "wd_tools",
            Self::Error { .. } => "wd_error",
            Self::Feature { .. } => "wd_feature",
        }
    }

    /// The install and update pings: each is sent for a fresh `client_id` of its own.
    #[must_use]
    pub const fn is_ping(&self) -> bool {
        matches!(self, Self::Install | Self::Update { .. })
    }

    /// This event's own parameters (the common ones are added by [`Self::to_json`]).
    fn own(&self, p: &mut Map<String, Value>) {
        let mut put = |k: &str, v: Value| drop(p.insert(k.to_owned(), v));
        match *self {
            Self::Install => {}
            Self::Update { from } => put("from_version", json!(from.text())),
            Self::SetupStep { step, outcome, error_code } => {
                put("step", json!(step.0));
                put("outcome", json!(outcome.label()));
                if let Some(c) = error_code {
                    put("error_code", json!(c.label()));
                }
            }
            Self::SetupComplete { duration } => put("duration_bucket", json!(duration.label())),
            Self::SessionStart { trigger, input } => {
                put("trigger", json!(trigger.label()));
                put("input", json!(input.label()));
            }
            Self::SessionEnd(e) => {
                put("reason", json!(e.reason.label()));
                if let Some(c) = e.error_code {
                    put("error_code", json!(c.label()));
                }
                put("duration_bucket", json!(e.duration.label()));
                put("commands_bucket", json!(e.commands.label()));
                put("interrupts_bucket", json!(e.interrupts.label()));
                put("talk_to_listening_bucket", json!(e.talk_to_listening.label()));
                put("first_audio_bucket", json!(e.first_audio.label()));
            }
            Self::Tools(counts) => {
                for (tool, count) in Tool::ALL.iter().zip(counts) {
                    put(tool.label(), json!(count.label()));
                }
            }
            Self::Error { code } => put("error_code", json!(code.label())),
            Self::Feature { name } => put("name", json!(name.label())),
        }
    }

    /// The event as the Measurement Protocol takes it: `{name, params}`, the params with the
    /// common ones (`app_version`, `os_build`, `arch`, `channel`).
    #[must_use]
    pub fn to_json(&self, common: &Common) -> Value {
        let mut params = Map::new();
        params.insert("app_version".into(), json!(common.app_version.text()));
        params.insert("os_build".into(), common.os_build.map_or(Value::Null, |b| json!(b.to_string())));
        params.insert("arch".into(), json!(common.arch));
        params.insert("channel".into(), json!(common.channel));
        params.retain(|_, v| !v.is_null());
        self.own(&mut params);
        json!({"name": self.name(), "params": params})
    }
}

/// What every event carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Common {
    pub app_version: Version,
    /// Windows' build number (`26100`), when it could be read.
    pub os_build: Option<u32>,
    /// `x86_64` or `aarch64`.
    pub arch: &'static str,
    /// `release`, or `prerelease` for a version with a suffix.
    pub channel: &'static str,
}

impl Common {
    /// This build on this computer.
    #[must_use]
    pub fn here() -> Self {
        let version = env!("CARGO_PKG_VERSION");
        Self {
            app_version: Version::parse(version).unwrap_or(Version { major: 0, minor: 0, patch: 0 }),
            os_build: os_build(),
            arch: std::env::consts::ARCH,
            channel: if version.contains('-') { "prerelease" } else { "release" },
        }
    }
}

fn os_build() -> Option<u32> {
    #[cfg(windows)]
    return portos_windows_desktop::os_build();
    #[cfg(not(windows))]
    return None;
}
