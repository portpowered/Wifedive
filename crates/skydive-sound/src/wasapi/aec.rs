//! What the capture stream's echo cancellation is doing, and pointing its
//! reference at the speaker (Windows 11 22H2 and later; older systems answer
//! neither interface).

use windows::Win32::Media::Audio::{
    AUDIO_EFFECT, AUDIO_EFFECT_STATE_ON, IAcousticEchoCancellationControl, IAudioClient2, IAudioEffectsManager,
};
use windows::Win32::Media::KernelStreaming::{
    AUDIO_EFFECT_TYPE_ACOUSTIC_ECHO_CANCELLATION, AUDIO_EFFECT_TYPE_AUTOMATIC_GAIN_CONTROL, AUDIO_EFFECT_TYPE_BEAMFORMING,
    AUDIO_EFFECT_TYPE_DEEP_NOISE_SUPPRESSION, AUDIO_EFFECT_TYPE_NOISE_SUPPRESSION,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::{GUID, HSTRING};

use portos_skydive_audio::{AecEffect, EchoCancellation};

fn name(id: &GUID) -> String {
    let known = [
        (AUDIO_EFFECT_TYPE_ACOUSTIC_ECHO_CANCELLATION, "AEC"),
        (AUDIO_EFFECT_TYPE_NOISE_SUPPRESSION, "NS"),
        (AUDIO_EFFECT_TYPE_AUTOMATIC_GAIN_CONTROL, "AGC"),
        (AUDIO_EFFECT_TYPE_DEEP_NOISE_SUPPRESSION, "DNS"),
        (AUDIO_EFFECT_TYPE_BEAMFORMING, "BF"),
    ];
    known.iter().find(|(g, _)| g == id).map_or_else(|| format!("{id:?}"), |(_, n)| (*n).to_owned())
}

/// The effects `IAudioEffectsManager` lists for the stream; `None` if the
/// system has no such interface.
fn effects(manager: &IAudioEffectsManager) -> Option<Vec<AUDIO_EFFECT>> {
    let mut list: *mut AUDIO_EFFECT = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: both out-pointers are valid; the list is freed below.
    unsafe { manager.GetAudioEffects(&raw mut list, &raw mut count) }.ok()?;
    if list.is_null() {
        return Some(Vec::new());
    }
    // SAFETY: `GetAudioEffects` returned `count` effects at `list`.
    let found = unsafe { std::slice::from_raw_parts(list, count as usize) }.to_vec();
    // SAFETY: allocated by `GetAudioEffects` with the COM allocator; freed once.
    unsafe { CoTaskMemFree(Some(list.cast_const().cast())) };
    Some(found)
}

/// Reads the AEC effect (switching it on if it is off and can be, in the
/// communications category only: a plain stream is the comparison run and
/// stays as Windows set it), and points the reference at `reference` (an
/// endpoint id).
pub(super) fn probe(client: &IAudioClient2, communications: bool, reference: Option<&str>) -> EchoCancellation {
    let mut report = EchoCancellation { communications, effect: AecEffect::Unknown, reference_set: false, effects: Vec::new() };
    // SAFETY: plain call on an initialised client.
    if let Ok(manager) = unsafe { client.GetService::<IAudioEffectsManager>() }
        && let Some(list) = effects(&manager)
    {
        report.effects =
            list.iter().map(|e| format!("{}{}", name(&e.id), if e.state == AUDIO_EFFECT_STATE_ON { '+' } else { '-' })).collect();
        report.effect = match list.iter().find(|e| e.id == AUDIO_EFFECT_TYPE_ACOUSTIC_ECHO_CANCELLATION) {
            None => AecEffect::Absent,
            Some(e) if e.state == AUDIO_EFFECT_STATE_ON => AecEffect::On,
            // Switched on only in communications mode: a raw stream has no
            // reference to cancel against.
            Some(e) if communications && e.canSetState.as_bool() && switch_on(&manager, e.id) => AecEffect::On,
            Some(_) => AecEffect::Off,
        };
    }
    if let Some(id) = reference {
        report.reference_set = point_reference(client, id);
    }
    report
}

/// Points the echo canceller's reference at the render endpoint `id`;
/// whether the system took it.
pub(super) fn point_reference(client: &IAudioClient2, id: &str) -> bool {
    // SAFETY: plain call on an initialised client.
    let Ok(control) = (unsafe { client.GetService::<IAcousticEchoCancellationControl>() }) else { return false };
    let id = HSTRING::from(id);
    // SAFETY: `id` is a valid string for the call.
    unsafe { control.SetEchoCancellationRenderEndpoint(&id) }.is_ok()
}

/// Asks the manager to switch effect `id` on.
fn switch_on(manager: &IAudioEffectsManager, id: GUID) -> bool {
    // SAFETY: plain call; the id came from the manager's own list.
    unsafe { manager.SetAudioEffectState(id, AUDIO_EFFECT_STATE_ON) }.is_ok()
}
