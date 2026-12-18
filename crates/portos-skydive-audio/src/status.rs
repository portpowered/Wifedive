//! What the lanes report about their devices: which state each is in, which
//! device it is, and what the microphone's echo cancellation is doing.

/// Where a lane stands with its device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceState {
    /// Open and running.
    Live,
    /// It failed or went away (a headset unplugged, a new default device);
    /// the lane reopens on the next device notification or backoff step.
    Lost,
    /// Opening a device now.
    Reopening,
    /// There is no device for this direction at all; the lane opens one as
    /// soon as Windows reports one.
    Absent,
}

/// A lane's device: its state and, while known, its friendly name. The
/// worker shows `Lost` and `Absent` on the microphone as the "Couldn't use
/// the microphone" card (the call goes on; typed input still works) and
/// clears it on `Live`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceStatus {
    pub state: DeviceState,
    /// The device's friendly name (for example "Headset Microphone (Astro
    /// A50 Voice)"): the open one, or the one that was lost; `None` when
    /// `Absent` or not known.
    pub name: Option<String>,
    /// The microphone's echo cancellation while `Live`; `None` for the
    /// speaker, and for a microphone that is not live.
    pub echo_cancellation: Option<AecEffect>,
}

/// The acoustic echo cancellation effect on the capture stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AecEffect {
    /// Listed and on.
    On,
    /// Listed, off, and it could not be switched on (or the stream is not in
    /// the communications category, where it is not switched on).
    Off,
    /// Not listed: this endpoint has no echo canceller in this mode.
    Absent,
    /// The system cannot say (no `IAudioEffectsManager`: before Windows 11 22H2).
    Unknown,
}

/// What the microphone's echo cancellation is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EchoCancellation {
    /// The capture stream was opened in the communications category (the
    /// mode in which Windows runs its echo canceller).
    pub communications: bool,
    pub effect: AecEffect,
    /// The canceller's reference was pointed at a speaker endpoint
    /// (`IAcousticEchoCancellationControl`). Otherwise it uses the default
    /// communications render endpoint.
    pub reference_set: bool,
    /// Every effect on the stream, by name where known (`AEC`, `NS`, `AGC`,
    /// `DNS`, `BF`), else by GUID, with `+` when on and `-` when off.
    pub effects: Vec<String>,
}

/// Which microphone runs, and what its echo cancellation is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicReport {
    /// The capture endpoint's id.
    pub endpoint_id: String,
    /// The endpoint's friendly name, if the system gave one.
    pub name: Option<String>,
    /// The device's rate and channel count (before conversion to 48 kHz mono).
    pub device_format: (u32, u16),
    /// The endpoint is muted in Windows (it then captures silence); `None`
    /// if the system would not say.
    pub muted: Option<bool>,
    pub echo: EchoCancellation,
}
