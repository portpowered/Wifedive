//! The model behind a droid, as the runner sees it.
//!
//! A [`Model`] starts a [`ModelCall`]: the runner pushes pictures into a [`Surface`], says
//! instructions, and the model answers with pointer and key actions on an [`InputSink`]. Nothing
//! here knows a device, a panel or Port OS, so another model can be added behind the same trait.
//! [`SkydiveModel`] works with a pointer and keys, [`GptLiveModel`] watches and talks, and [`VoiceModel`] can delegate to a host-authorized agent.
//!
//! What a model remembers between calls lives in a folder the runner names
//! ([`CallSetup::memory`]). Only the model knows what is in it: the runner copies it out and back in
//! as bytes ([`Model::export`], [`Model::import`]).
#![forbid(unsafe_code)]

mod delegate;
mod gpt_live;
mod greeting;
mod microphone;
mod skydive_model;
mod voice;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub use delegate::{VoiceDevice, VoiceTools};
pub use gpt_live::{GptLiveModel, OpenPath, PlaceCall, PlacedCall, Timing};
pub use skydive::{
    AudioIn, Button, Credentials, Effort, Frame, Frames, InputError, InputSink, Key, Samples, Size, Stop, Surface, audio_in, surface,
};
pub use skydive_model::{SkydiveAccess, SkydiveModel};
pub use skydive_rtc::{PacketPath, UdpPath};
pub use voice::VoiceModel;

/// Is told what the model writes.
pub type Writes = Box<dyn FnMut(&str) + Send>;

/// Is given each picture the model is sent, as an H.264 access unit (Annex B), and whether it is a
/// keyframe, which needs none before it. The first one of a call is.
pub type Sent = Box<dyn FnMut(&[u8], bool) + Send>;

/// Is given the model's own voice as it comes: 48 kHz mono, mostly 20 ms at a time, silence included.
/// Says how long it is until all of it so far has been played: what comes late delays the rest.
/// Returns `None` when audio could not be handed to the speaker.
pub type Speaker = Box<dyn FnMut(&[i16]) -> Option<Duration> + Send>;

/// Is told once that the model wants to hang up, with the note it leaves (empty when it left none).
/// The call ends by itself, once the model has finished speaking.
pub type OnEndCall = Box<dyn FnMut(String) + Send>;

/// What a call is made of.
pub struct CallSetup {
    /// The picture the model sees.
    pub surface: Surface,
    /// What the model hears (made with [`audio_in`]); `None` for a model that hears nothing.
    pub hears: Option<Samples>,
    /// Where the model's clicks and keys go.
    pub input: Box<dyn InputSink>,
    /// Told of each text the model writes on the picture with its text tool, once it is whole.
    /// Return quickly.
    pub writes: Option<Writes>,
    /// Given each picture as it is sent, to record what the model saw. Return quickly.
    pub sent: Option<Sent>,
    /// Plays what the model says, for a model with a voice of its own. Return quickly.
    pub speaker: Option<Speaker>,
    /// For a model that hangs up with a note. Return quickly.
    pub end_call: Option<OnEndCall>,
    /// One visit's audio control and optional guarded tools. Only a voice model
    /// with an explicit delegate may use tools.
    pub voice_device: Option<Arc<dyn VoiceDevice>>,
    /// What a model that talks was told to say first, to ask for it again.
    pub greeting: Option<String>,
    /// The call's first message.
    pub instructions: String,
    /// How hard the model thinks before each step; `None` for the model's default.
    pub effort: Option<Effort>,
    /// The folder with what the model remembers; `None` keeps everything in memory.
    pub memory: Option<PathBuf>,
    /// Gives up connecting once it is set.
    pub stop: Stop,
}

/// A model a runner can call.
pub trait Model: Send + Sync {
    /// The model's stable name. What one model saves only that model can read, so saves are filed
    /// under it.
    fn runtime(&self) -> &'static str;

    /// Connects a call, waits for it to open and says the instructions. Blocks.
    ///
    /// # Errors
    /// See [`ModelError`].
    fn start(&self, setup: CallSetup) -> Result<Box<dyn ModelCall>, ModelError>;

    /// Whether another call goes on where one that was lost stopped. Without it, a new one would know
    /// nothing of what was said.
    fn calls_again(&self) -> bool {
        true
    }

    /// A direct voice session takes its instructions and tasks here and receives no pictures.
    fn audio_only(&self) -> bool {
        false
    }

    /// A direct voice call with a host-authorized background agent.
    fn voice_agent(&self) -> bool {
        false
    }

    /// What all calls of this model have used so far, as its service counts it. Also right after a call
    /// has ended. Empty for a model that doesn't tell, or that the owner's own plan pays for.
    fn usage(&self) -> Usage {
        Usage::default()
    }

    /// Maximum length of one instruction passed to [`ModelCall::say`], in UTF-8 bytes.
    fn max_text_bytes(&self) -> usize {
        usize::MAX
    }

    /// What the model remembers in `memory`, as one block of bytes; `None` when there is nothing.
    /// A call may be using the folder.
    ///
    /// # Errors
    /// The folder cannot be read.
    fn export(&self, memory: &Path) -> io::Result<Option<Vec<u8>>>;

    /// Puts what [`export`](Model::export) returned into the empty folder `memory`.
    ///
    /// # Errors
    /// `InvalidData` for bytes this version cannot read, or the folder cannot be written.
    fn import(&self, memory: &Path, saved: &[u8]) -> io::Result<()>;
}

/// A call that is open, or was.
pub trait ModelCall: Send {
    /// Says `text` to the model.
    ///
    /// # Errors
    /// [`ModelError::Ended`] once the call is over, [`ModelError::Unavailable`] when it cannot take
    /// the text now.
    fn say(&self, text: &str) -> Result<(), ModelError>;
    /// Retain the original request time across host queues. A notification
    /// without a user request may prompt speech but cannot delegate actions.
    ///
    /// # Errors
    /// As for [`Self::say`].
    fn say_with_origin(&self, text: &str, _requested: Option<std::time::Instant>) -> Result<(), ModelError> {
        self.say(text)
    }
    /// How the call is doing.
    fn state(&self) -> CallState;
    /// Ends the call and lets its memory folder go.
    fn end(self: Box<Self>);
}

/// What calls have used, in the units that their service bills. `None` is not known, which is not nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// Of the model that talks.
    pub voice: Option<std::time::Duration>,
    /// Of the model behind the voice.
    pub thinking: Option<Tokens>,
}

/// Tokens that a model read and wrote.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tokens {
    /// Neither read from a cache nor written to one.
    pub input: u64,
    pub cached_input: u64,
    /// Read, and kept in a cache for later, which has a price of its own.
    pub cache_write: u64,
    pub output: u64,
}

/// How a call is doing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallState {
    /// The model is working on something.
    pub thinking: bool,
    /// Actions run on the input sink so far.
    pub actions: u64,
    /// The model would not take, or could not read, some of what it had saved.
    pub forgot: bool,
    /// Pieces of speech so far, the model's and those it heard: more than at the last look means that
    /// somebody spoke since. Stays 0 for a model that doesn't tell.
    pub speech: u64,
    /// When the service ends the call at the latest (RFC 3339), when it said so.
    pub ends_at: Option<String>,
    /// How the call ended, once it has.
    pub ended: Option<Ended>,
}

/// How a call ended. Not because of [`ModelCall::end`]: nobody asks after that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    pub why: EndKind,
    /// The same in a word or two, for the log. Never text that the service chose.
    pub reason: String,
}

/// What the end of a call means to whoever made it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndKind {
    /// The model hung up: it is done.
    HungUp,
    /// The service ended the call for a policy, or gave no reason that is known here.
    Refused,
    /// The service ended the call because nothing happened for too long.
    Idle,
    /// The call reached the longest that one may last.
    Expired,
    /// The connection dropped, or this side of the call failed.
    Lost,
}

/// Why a call could not be made or kept. Never a token or an account.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModelError {
    /// The model's service refused the sign-in. A fresh one is needed.
    #[error("the model refused the sign-in: {0}")]
    SignInRefused(String),
    /// The account has used up what it may use.
    #[error("the account's usage limit is reached: {0}")]
    UsageLimit(String),
    /// The service will not take this account or this program, and asking again does not help.
    #[error("the model refused the call: {0}")]
    Refused(String),
    /// The service or the network did not do its part this time: safe to try again.
    #[error("the model is unavailable: {0}")]
    Unavailable(String),
    /// A call may have been started on the service although this side has none.
    #[error("whether the call started is unknown: {0}")]
    OutcomeUnknown(String),
    /// The call has ended, or the stop was set before it opened.
    #[error("the call has ended")]
    Ended,
    /// The call ended like this before the model was told anything.
    #[error("the call ended before it opened ({})", .0.reason)]
    Closed(Ended),
    /// The memory folder cannot be used, or the call was set up wrong.
    #[error("the call could not be set up: {0}")]
    Setup(String),
}

impl ModelError {
    /// Whether calling again may work. After [`ModelError::OutcomeUnknown`] too: a call nobody is
    /// connected to moves nothing and ends by itself.
    #[must_use]
    pub fn worth_retrying(&self) -> bool {
        matches!(self, Self::Unavailable(_) | Self::OutcomeUnknown(_))
    }
}
