//! Transport timings that need no command to match: writes, video, network and audio.

use std::collections::VecDeque;

use portos_skydive_core::time::MonoTime;
use portos_skydive_transport::timing::{TextTiming, Timing, VideoTiming};

use super::{Key, Snapshot, Stage, duration, memory, push, us};
use crate::edge::input::InstantMap;

/// Thousandths in one.
const PER_MILLE: f32 = 1_000.0;

pub(super) fn observe(
    t: Timing,
    map: &InstantMap,
    snap: &mut Snapshot,
    writes: &mut VecDeque<(Key, MonoTime, MonoTime)>,
    frames: &mut VecDeque<(VideoTiming, MonoTime)>,
    acks: &mut memory::Acks,
) {
    match t {
        Timing::ServerReceipt(_) | Timing::TextWritten { tag: TextTiming::Typed { .. }, .. } => {}
        Timing::TextWritten { tag: TextTiming::Result { key, enqueued }, at } => push(writes, (key, map.at(enqueued), map.at(at))),
        Timing::TextWritten { tag: TextTiming::Ack { key, enqueued }, at } => {
            acks.written(key, map.at(at));
            snap.record(Stage::AckToStr0m, duration(at.saturating_duration_since(enqueued)));
        }
        Timing::VideoWritten { tag, at } => {
            if tag.inspect_for.is_some() {
                snap.last_inspect_size = tag.inspect_size;
            }
            let written = map.at(at);
            // Every frame, repeats and inspect stills included: from its capture mark (for a repeat,
            // when it was resent) and through the encoder.
            snap.record(Stage::FrameCaptureToSend, us(MonoTime(tag.marked), written));
            snap.record(Stage::FrameEncode, us(MonoTime(tag.submitted), MonoTime(tag.encoded)));
            snap.record(Stage::FrameEncodedToSend, us(MonoTime(tag.encoded), written));
            // A new picture only: a repeat's arrival is its picture's.
            if tag.fresh {
                snap.record(Stage::FrameArrival, us(MonoTime(tag.captured), MonoTime(tag.arrived)));
                snap.record(Stage::FrameArrivedToEncoder, us(MonoTime(tag.arrived), MonoTime(tag.submitted)));
            }
            let video = &mut snap.video;
            // A change sent as it arrived or after an action is a change; a keyframe on a steady
            // slot is steady.
            let stage = match tag.reason.map(portos_skydive_media::pace::SendReason::parse) {
                Some(Some(r)) if r.carries_change() => Some((Stage::ChangeToSend, &mut video.change_frames)),
                Some(_) => Some((Stage::SteadyToSend, &mut video.steady_frames)),
                None => None,
            };
            if let Some((stage, count)) = stage {
                *count += 1;
                video.postponed_frames += u64::from(tag.postponed);
                snap.record(stage, us(MonoTime(tag.captured), written));
            }
            push(frames, (tag, written));
        }
        Timing::IceRtt(us) => snap.record(Stage::IceRtt, us),
        Timing::RemoteCandidate(_) => {}
        Timing::VideoEgress { nacks, plis, firs, packets_lost, loss } => {
            let video = &mut snap.video;
            (video.nacks, video.plis, video.firs) = (nacks, plis, firs);
            video.packets_lost = packets_lost.or(video.packets_lost);
            // A fraction from 0 to 1, in thousandths.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let per_mille = loss.map(|l| (l.clamp(0.0, 1.0) * PER_MILLE) as u32);
            video.loss_per_mille = per_mille.or(video.loss_per_mille);
        }
        Timing::AudioSendJitter(us) => snap.record(Stage::AudioSendJitter, us),
        Timing::AudioReceiveJitter(us) => snap.record(Stage::AudioReceiveJitter, us),
    }
}
