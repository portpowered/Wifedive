//! Encoder restart policy and admission at the link boundary.

use portos_skydive_core::time::{MonoTime, NS_PER_S};
use portos_skydive_media::nal::{NAL_IDR, NAL_PPS, NAL_SEI, NAL_SLICE, NAL_SPS, nal_type, nal_units};
use portos_skydive_media::{Epoch, FrameKind, MediaError};

use super::{FrameSource, Real, bump};

const SPS_HEADER_BYTES: usize = 4;
const REPEAT_STALL_NS: u64 = 5 * NS_PER_S;

#[derive(Default)]
pub(super) struct Recovery {
    context: Lane,
    inspect: Lane,
}

#[derive(Default)]
struct Lane {
    last_attempt: Option<MonoTime>,
    awaiting_idr: bool,
    parameter_epoch: Option<Epoch>,
    parameters: Vec<u8>,
}

impl Recovery {
    fn lane(&mut self, kind: FrameKind) -> &mut Lane {
        match kind {
            FrameKind::Context => &mut self.context,
            FrameKind::Inspect => &mut self.inspect,
        }
    }

    /// The lane owns this history across capture rebuilds, including failed reopen attempts.
    pub(super) fn repeat(&mut self, kind: FrameKind, now: MonoTime) -> bool {
        self.lane(kind).last_attempt.is_some_and(|at| now.saturating_since(at) <= REPEAT_STALL_NS)
    }

    pub(super) fn attempted(&mut self, kind: FrameKind, now: MonoTime) {
        self.lane(kind).last_attempt = Some(now);
    }

    pub(super) fn require_idr(&mut self, kind: FrameKind) {
        let lane = self.lane(kind);
        lane.awaiting_idr = true;
        lane.parameter_epoch = None;
        lane.parameters.clear();
    }

    pub(super) fn prepare(&mut self, kind: FrameKind, epoch: Epoch, current: Epoch, annex_b: &mut Vec<u8>) -> bool {
        let lane = self.lane(kind);
        if !lane.awaiting_idr {
            return true;
        }
        if epoch != current {
            return false;
        }
        if lane.parameter_epoch != Some(epoch) {
            lane.parameters.clear();
            lane.parameter_epoch = Some(epoch);
        }
        lane.prepare_idr(annex_b)
    }

    pub(super) fn accepted(&mut self, kind: FrameKind) {
        let lane = self.lane(kind);
        lane.awaiting_idr = false;
        lane.parameters.clear();
    }
}

impl Lane {
    fn prepare_idr(&mut self, annex_b: &mut Vec<u8>) -> bool {
        let (mut sps, mut pps) = (false, false);
        for nal in nal_units(annex_b) {
            match nal_type(nal) {
                NAL_SPS => sps = nal.len() >= SPS_HEADER_BYTES,
                NAL_PPS => pps = nal.len() > 1,
                NAL_IDR if sps && pps => {
                    // Keep the replacement's SPS and PPS even if this IDR is refused.
                    self.parameters.clear();
                    for nal in nal_units(annex_b).take_while(|nal| nal_type(nal) != NAL_IDR) {
                        if matches!(nal_type(nal), NAL_SPS | NAL_PPS) {
                            append_nal(&mut self.parameters, nal);
                        }
                    }
                    return true;
                }
                NAL_IDR if !self.parameters.is_empty() => {
                    *annex_b = self.with_parameters(annex_b);
                    return true;
                }
                NAL_SLICE | NAL_IDR => return false,
                _ => {}
            }
        }
        false
    }

    fn with_parameters(&self, annex_b: &[u8]) -> Vec<u8> {
        let mut rebuilt = Vec::with_capacity(annex_b.len() + self.parameters.len());
        let mut units = nal_units(annex_b).peekable();
        // Keep the new frame's STIME SEI first and insert the retained sets before its slices.
        while let Some(sei) = units.next_if(|nal| nal_type(nal) == NAL_SEI) {
            append_nal(&mut rebuilt, sei);
        }
        rebuilt.extend_from_slice(&self.parameters);
        for nal in units {
            append_nal(&mut rebuilt, nal);
        }
        rebuilt
    }
}

fn append_nal(out: &mut Vec<u8>, nal: &[u8]) {
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(nal);
}

impl<S: FrameSource, B> Real<S, B> {
    pub(super) fn retry_inspect(&mut self, source: &mut S) {
        let Some(pending) = self.pending.as_mut() else { return };
        if pending.retried || self.ctx.time.now() >= pending.deadline {
            self.pending = None;
            source.cancel_inspect();
            return;
        }
        pending.retried = true;
        source.request_inspect();
    }

    pub(super) fn recover_encoder(&mut self, source: &mut S, stall: &MediaError) -> bool {
        let Some(kind) = source.stalled_encoder() else { return false };
        let repeat = self.recovery.repeat(kind, self.ctx.time.now());
        let restarted = source.restart_encoder(repeat);
        self.recovery.attempted(kind, self.ctx.time.now());
        match restarted {
            Ok(()) => {
                self.recovery.require_idr(kind);
                self.retry_inspect(source);
                bump(&self.ctx.counts.encoder_restarts);
                tracing::warn!("skydive media: encoder restarted after a stall ({stall})");
                true
            }
            Err(e) => {
                tracing::warn!("skydive media: encoder could not restart ({e})");
                false
            }
        }
    }

    pub(super) fn retry_picture(&self, source: &mut S) {
        bump(&self.ctx.counts.frames_dropped);
        source.request_keyframe();
    }
}

#[cfg(test)]
mod tests;
