//! Where an encoder's output goes on its way to the caller.

use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

use super::{EncodedFrame, INFLIGHT, Pending, SURFACES};
use crate::capture::Gpu;
use crate::clock;
use crate::encode::H264Encoder;
use crate::flow::{Admit, StreamGate, SurfaceRing};
use crate::nal::{NalError, write_access_unit};
use crate::schedule::{FrameScheduler, InflightMarks, KeyframeLatch};
use crate::{FrameKind, MediaError};

/// Where an encoder's output goes: stamped, checked against the stream
/// order, and handed to the caller.
pub(super) struct Sink<'a> {
    pub(super) kind: FrameKind,
    pub(super) level: u8,
    pub(super) ring: &'a mut SurfaceRing<SURFACES>,
    pub(super) inflight: &'a mut InflightMarks<Pending, INFLIGHT>,
    pub(super) keyframe: &'a mut KeyframeLatch,
    pub(super) gate: &'a mut StreamGate,
    pub(super) scheduler: &'a mut FrameScheduler,
    pub(super) out: &'a mut Vec<u8>,
    pub(super) on_frame: &'a mut dyn FnMut(EncodedFrame<'_>),
    /// This step's frame's sample time, and whether it came out.
    pub(super) own: Option<i64>,
    pub(super) own_out: bool,
    pub(super) error: Option<NalError>,
}

impl Sink<'_> {
    pub(super) fn encode(
        &mut self,
        encoder: &mut H264Encoder,
        gpu: &Gpu,
        index: usize,
        surface: &ID3D11Texture2D,
        time: i64,
        force_idr: bool,
    ) -> Result<u32, MediaError> {
        encoder.encode(gpu, index, surface, time, force_idr, self.kind == FrameKind::Inspect, &mut |event| match event {
            crate::encode::EncodeEvent::Accepted(at) => {
                if let Some(pending) = self.inflight.get_mut(time) {
                    pending.accepted_at = Some(at);
                }
            }
            crate::encode::EncodeEvent::Output(data, t) => self.accept(data, t),
        })
    }

    /// This step's frame went into the encoder at `time` from surface `index`.
    pub(super) fn submitted(&mut self, index: usize, time: i64, pending: Pending, force_idr: bool) {
        // A full table forgets the oldest frame: if it ever comes out it is dropped.
        let _ = self.inflight.push(time, pending);
        self.ring.submit(index, time);
        self.gate.submitted(self.kind, time, force_idr);
        if self.kind == FrameKind::Context {
            self.keyframe.submitted(time, force_idr);
        }
        self.own = Some(time);
    }

    pub(super) fn accept(&mut self, data: &[u8], sample_time: i64) {
        let encoded_at = clock::now();
        self.ring.returned(sample_time);
        self.own_out |= self.own == Some(sample_time);
        // An access unit whose mark was forgotten is dropped: it cannot be stamped.
        let Some(p) = self.inflight.take(sample_time) else {
            self.came_out(sample_time, false);
            return;
        };
        // Output left over from an earlier drain cannot answer a new request.
        if self.kind == FrameKind::Inspect && self.own != Some(sample_time) {
            return;
        }
        let au = match write_access_unit(data, &p.mark.stime(p.source), self.level, self.out) {
            Ok(au) => au,
            Err(e) => {
                self.error = Some(e);
                self.came_out(sample_time, false);
                return;
            }
        };
        self.came_out(sample_time, au.idr);
        if self.kind == FrameKind::Inspect && crate::nal::inspect_picture(self.out) != Some(p.letterbox.picture) {
            // The capture worker owns the retry budget across pipeline rebuilds. A drained,
            // unusable sample consumes the job without emitting a frame or poisoning context.
            return;
        }
        match self.gate.admit(self.kind, au.idr, sample_time) {
            Admit::Send => (self.on_frame)(EncodedFrame {
                mark: p.mark,
                kind: self.kind,
                idr: au.idr,
                size: p.letterbox.picture,
                letterbox: p.letterbox,
                annex_b: self.out,
                encoded_at,
                submitted_at: p.submitted_at,
                accepted_at: p.accepted_at,
                inspect_selected_at: p.inspect_selected_at,
                source: p.source,
                arrived_at: p.arrived_at,
                source_fresh: p.fresh,
                reason: p.send.map(|s| s.reason),
                postponed: p.send.is_some_and(|s| s.postponed),
            }),
            // Late, behind the other lane's IDR: the decoder no longer
            // holds its reference. The lane restarts with an IDR.
            Admit::Drop { force_idr } => {
                if force_idr && self.kind == FrameKind::Context {
                    self.scheduler.force_idr();
                }
            }
        }
    }

    /// A frame left the encoder; an asked-for IDR that did not come out as
    /// one is asked for again (context only: inspect has its own retry).
    fn came_out(&mut self, sample_time: i64, idr: bool) {
        if self.keyframe.came_out(sample_time, idr) {
            self.scheduler.force_idr();
        }
    }

    /// The lane's encoder was drained: it holds nothing any more.
    pub(super) fn forget_lane(&mut self) {
        self.ring.release_all();
        self.inflight.clear();
        self.gate.reset_lane(self.kind);
        if self.keyframe.reset() {
            self.scheduler.force_idr();
        }
    }

    pub(super) fn finish(self, produced: u32) -> Result<u32, MediaError> {
        match self.error {
            Some(e) => Err(e.into()),
            None => Ok(produced),
        }
    }
}
