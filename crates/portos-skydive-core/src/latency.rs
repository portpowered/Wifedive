//! Local observations on the session clock, independent of wire telemetry.

pub mod e2e;
pub mod event;
mod summary;
pub use summary::{LatencySummary, Percentiles, SlowAction, Stage, VideoSummary};

use serde::{Deserialize, Serialize};

pub use crate::telemetry::{CommandTrace, Decode, WaitDurations, WaitReason};
use crate::wire::types::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandKind {
    Move,
    Click,
    Drag,
    Press,
    Hold,
    Release,
    Text,
    Hotkey,
    Scroll,
    Sleep,
    Wait,
    Stop,
    Hangup,
    Inspect,
    Confirm,
    ConfirmCancel,
    Ink,
    Draw,
    Angle,
    AnnotationsClear,
    CanvasList,
    Task,
    Unknown,
    Invalid,
}

impl From<Command> for CommandKind {
    fn from(cmd: Command) -> Self {
        match cmd {
            Command::Move { .. } => Self::Move,
            Command::Click { .. } => Self::Click,
            Command::Drag { .. } => Self::Drag,
            Command::Press { .. } => Self::Press,
            Command::Hold { .. } => Self::Hold,
            Command::Release => Self::Release,
            Command::Text { .. } => Self::Text,
            Command::Hotkey { .. } => Self::Hotkey,
            Command::Scroll { .. } => Self::Scroll,
            Command::Sleep { .. } => Self::Sleep,
            Command::Wait { .. } => Self::Wait,
            Command::Stop => Self::Stop,
            Command::Hangup => Self::Hangup,
            Command::Inspect => Self::Inspect,
            Command::Confirm { .. } => Self::Confirm,
            Command::ConfirmCancel => Self::ConfirmCancel,
            Command::Ink(_) => Self::Ink,
            Command::Draw { .. } => Self::Draw,
            Command::Angle { .. } => Self::Angle,
            Command::AnnotationsClear => Self::AnnotationsClear,
            Command::CanvasList => Self::CanvasList,
            Command::Task { .. } => Self::Task,
            Command::Unknown { .. } => Self::Unknown,
            Command::Invalid { .. } => Self::Invalid,
        }
    }
}
