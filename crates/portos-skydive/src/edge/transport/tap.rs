//! Translate the real link's application traffic into local writer events.

use portos_skydive_transport::str0m_transport::WireEvent;

use crate::trace::Tap;

#[cfg(any(test, feature = "test-util"))]
mod test_hook;
#[cfg(any(test, feature = "test-util"))]
pub use test_hook::{Dir, Tapped, dropped, install, install_calibration, install_wire, remove, video_written};
#[cfg(any(test, feature = "test-util"))]
pub(crate) use test_hook::{attach_wire, inspect_frame, note, observe, observe_wheel};

pub(crate) fn observe_wire(tap: &Tap, event: WireEvent<'_>) {
    match event {
        WireEvent::Message { incoming, binary, data } => tap.message(incoming, binary, data),
        WireEvent::Video { rtp_time, mark, timing, data } => tap.video(data, mark, rtp_time, timing),
        WireEvent::Audio { incoming, rtp_time, data, pcm } => tap.audio(incoming, rtp_time, data, pcm),
        WireEvent::ChannelOpen => tap.channel_open(),
    }
}
