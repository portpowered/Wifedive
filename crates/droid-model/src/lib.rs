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

pub use portos_inference::live::{CallState, EndKind, Ended, ModelCall, ModelError, Tokens, Usage};
