//! A duplex voice session. The host owns capture, playback, secrets and tool
//! policy. Providers own the wire protocol. Audio in both directions is
//! mono, signed 16-bit little-endian PCM at [`SAMPLE_RATE`] Hz.
pub mod grok;
mod handoff;
pub use handoff::Handoff;

use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

pub const SAMPLE_RATE: u32 = 16_000;
pub const MAX_TEXT_BYTES: usize = 65_536;

/// Inputs are never replayed after a lost connection.
#[derive(Debug, PartialEq)]
pub enum Input {
    Audio(Vec<u8>),
    /// Discard uncommitted microphone audio. After a change of control,
    /// wait for `InputCleared` before accepting a new spoken request.
    ClearAudio,
    Text {
        text: String,
        /// When the host received the request, before any queuing. None for
        /// status updates and other text that must not authorize new work.
        requested: Option<std::time::Instant>,
    },
    ToolResult {
        id: String,
        output: Value,
        respond: bool,
    },
    /// Acknowledge the part actually heard when playback is interrupted.
    Truncate {
        item: String,
        played_ms: u64,
    },
}

impl Input {
    /// A fresh request from a user.
    #[must_use]
    pub fn request(text: String) -> Self {
        Self::Text { text, requested: Some(std::time::Instant::now()) }
    }
}

#[derive(Debug, PartialEq)]
pub enum Event {
    /// The remote session accepted the settings. Capture may start now.
    Ready,
    /// While recovering a lost socket, pause microphone capture.
    Reconnecting(bool),
    Audio {
        item: Option<String>,
        pcm: Vec<u8>,
    },
    /// The provider successfully finished the response containing this audio.
    /// The host may still have samples waiting to play.
    AudioCompleted {
        item: String,
    },
    /// An interruption or cancellation stopped playback. Discard queued samples immediately.
    Clear,
    /// Local observation of the start of a spoken user turn. The same
    /// timestamp is carried by the turn's tool calls.
    SpeechStarted {
        at: std::time::Instant,
        /// If present, ties late transcript snapshots to this utterance.
        item: Option<String>,
    },
    SpeechStopped,
    /// The provider acknowledged `ClearAudio` and any pending voice turn
    /// has been isolated from the next request.
    InputCleared,
    TranscriptDelta(String),
    Transcript {
        /// Identity shared with the corresponding audio, when supplied.
        item: Option<String>,
        assistant: bool,
        text: String,
    },
    ToolCall {
        /// Origin of the user turn, preserved across tool results. Hosts can
        /// reject calls that were in flight when the user withdrew permission.
        started: Option<std::time::Instant>,
        id: String,
        name: String,
        arguments: Value,
    },
}

/// Errors deliberately omit remote messages, request headers and media.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("The voice API key is missing or invalid")]
    Credential,
    #[error("xAI rejected this API key. Check the key and try again.")]
    Rejected,
    #[error("The voice key changed. Start a new call to use it.")]
    CredentialChanged,
    #[error("This xAI account or plan does not allow access to voice.")]
    PlanRefused,
    #[error("xAI refused access to the selected Grok agent model. Check the plan and model.")]
    AgentRefused,
    #[error("The Grok agent stopped after starting a tool. Check what happened before repeating the task.")]
    AgentOutcomeUnknown,
    #[error("The person stopped computer control. Wait for a new request before continuing.")]
    AgentInterrupted,
    #[error("Sign in to your Grok account in Droid settings.")]
    SignInExpired,
    #[error("Grok account sign-in was denied.")]
    SignInDenied,
    #[error("xAI declined the sign-in client or its requested access. Check this build's client registration or use an API key.")]
    ClientRefused,
    #[error("The private Grok account store is unavailable. Close other sign-in attempts and try again.")]
    AccountStore,
    #[error("End the current Grok call before changing accounts or signing out.")]
    CallActive,
    #[error("The voice settings are invalid")]
    Settings,
    #[error("The voice service did not respond in time")]
    Timeout,
    #[error("The voice service disconnected")]
    Disconnected,
    #[error("The voice service refused the session or response")]
    Refused,
    #[error("The voice service sent an invalid message")]
    Protocol,
    #[error("Invalid voice input")]
    InvalidInput,
    #[error("Voice playback fell behind")]
    Backpressure,
}

/// Implement this at the provider boundary. Dropping the future ends the call.
pub trait Provider: Send + 'static {
    fn run(self, inputs: mpsc::Receiver<Input>, events: mpsc::Sender<Event>) -> impl Future<Output = Result<(), Error>> + Send;
}

/// One call with bounded queues. Dropping it also cancels pending connection
/// attempts, writes and reads, even if the host never reaches `Ready`.
pub struct Session {
    pub input: mpsc::Sender<Input>,
    events: mpsc::Receiver<Event>,
    task: JoinHandle<Result<(), Error>>,
}

impl Session {
    #[must_use]
    pub fn start(provider: impl Provider) -> Self {
        let (input, rx) = mpsc::channel(32);
        let (tx, events) = mpsc::channel(32);
        let task = tokio::spawn(provider.run(rx, tx));
        Self { input, events, task }
    }

    /// Cancel-safe for use in `select!`. An error is terminal.
    pub async fn next(&mut self) -> Result<Event, Error> {
        if let Some(event) = self.events.recv().await {
            return Ok(event);
        }
        (&mut self.task).await.map_err(|_| Error::Disconnected)??;
        Err(Error::Disconnected)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.task.abort();
    }
}
