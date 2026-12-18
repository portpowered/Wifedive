use std::sync::mpsc::TrySendError;

use portos_skydive_core::ids::{Epoch, FrameSeq};
use portos_skydive_core::input::{CaptureMark, DisplayEpoch, InputKind};
use portos_skydive_core::time::{MonoTime, NtpMs};
use portos_skydive_input::coords::{DisplayRect, Mapper};
use portos_skydive_input::edge::CoordEpoch;
use portos_skydive_input::executor::MapSource;
use portos_skydive_media::geom::Letterbox;
use portos_skydive_media::{FrameKind, MediaError};
use portos_skydive_transport::transport::{Outbound, VideoMark};

use super::{FrameSource, Place, Real, Shape, Taken, bump, rtp_time, tell_capture};

impl<S: FrameSource, B: FnMut() -> Result<S, MediaError>> Real<S, B> {
    /// Sends one frame and tells the loop of it. False when the link or the loop has gone.
    pub(super) fn deliver(&mut self, source: &mut S, mut f: Taken) -> bool {
        let current = source.letterbox(FrameKind::Context).epoch;
        if !self.recovery.prepare(f.kind, f.mark.display_epoch, current, &mut f.annex_b)
            || (f.kind == FrameKind::Inspect && !self.prepare_still(&mut f, current))
        {
            self.retry_picture(source);
            return true;
        }
        let epoch = match self.epochs.place(f.mark.display_epoch, current, || Shape::of(&*source)) {
            Place::Current(epoch) => {
                if f.mark.display_epoch == current {
                    self.repair_mapper(source, &f, epoch);
                }
                Some(epoch)
            }
            Place::New { epoch, announce } => {
                if !self.enter(source, &f, epoch, announce) {
                    return false;
                }
                Some(epoch)
            }
            Place::Stale => None,
        };
        let inspect = f.kind == FrameKind::Inspect;
        let (mark, rtp_time) = (f.mark, rtp_time(self.ctx.clock.media.mono0, f.mark.mono));
        let mut timing = f.timing;
        timing.fresh &= epoch.is_some();
        timing.inspect_for = self.pending.filter(|_| inspect && epoch.is_some()).map(|p| p.request);
        #[cfg(any(test, feature = "test-util"))]
        if let Some(t) = timing.inspect_for {
            crate::edge::transport::tap::inspect_frame(t, rtp_time, &f.annex_b);
        }
        let seq = self.seq_base.saturating_add(mark.seq.0);
        let mono = MonoTime(mark.mono.0);
        let capture = epoch.map(|epoch| CaptureMark { seq: FrameSeq(seq), ntp: NtpMs(mark.ntp_ms.0), mono, epoch, inspect });
        let wire_mark = self.wire_mark(mark, epoch);
        match self.ctx.link.try_send(Outbound::ObservedVideo { annex_b: f.annex_b, rtp_time, timing, mark: Some(wire_mark) }) {
            Ok(()) => bump(&self.ctx.counts.frames_sent),
            Err(TrySendError::Full(_)) => {
                self.retry_picture(source);
                return true;
            }
            Err(TrySendError::Disconnected(_)) => return false,
        }
        let Some(core) = capture else {
            bump(&self.ctx.counts.stale_frames);
            return true;
        };
        if timing.fresh {
            self.progress.accepted();
            self.finish_stall();
        }
        self.recovery.accepted(f.kind);
        self.last_seq = self.last_seq.max(seq);
        if !self.tell(mono, InputKind::CaptureMark(core)) {
            return false;
        }
        if inspect && self.pending.take().is_some() {
            bump(&self.ctx.counts.inspects_sent);
        }
        true
    }

    fn prepare_still(&self, f: &mut Taken, current: portos_skydive_media::Epoch) -> bool {
        if self.pending.is_none() || f.mark.display_epoch != current || !f.mark.inspect {
            return false;
        }
        let Some(size) = portos_skydive_media::nal::inspect_picture(&f.annex_b) else { return false };
        f.timing.inspect_size = Some([size.width, size.height]);
        size == f.letterbox.picture
    }

    /// The two pictures can agree again before the next display change.
    fn repair_mapper(&mut self, source: &S, f: &Taken, epoch: Epoch) {
        if self.maps.mapper(CoordEpoch(u64::from(epoch.0))).is_none() && self.register(source, f, epoch) {
            self.epochs.display = Some((epoch, Shape::of(source)));
        }
    }

    fn wire_mark(&self, mark: portos_skydive_media::CaptureMark, epoch: Option<Epoch>) -> VideoMark {
        let display = self.epochs.display.filter(|(known, _)| Some(*known) == epoch).map(|(epoch, shape)| shape.video_display(epoch));
        VideoMark {
            seq: mark.seq.0,
            epoch: mark.display_epoch.0,
            ntp_ms: mark.ntp_ms.0,
            mono_ns: mark.mono.0,
            inspect: mark.inspect,
            display,
        }
    }

    /// The first frame of a display: old transforms are retired and the new mapper is registered
    /// if available. After the call's first display, held input is released and the loop gets
    /// `DisplayEpoch`, stamped as the frame so it sorts before the frame's mark.
    /// False when the loop has gone.
    fn enter(&mut self, source: &S, f: &Taken, epoch: Epoch, announce: bool) -> bool {
        // Invalidate the old coordinates even if the new pictures cannot supply a transform.
        self.maps.retire_before(CoordEpoch(u64::from(epoch.0)));
        if !self.register(source, f, epoch) {
            tracing::warn!("skydive media: the display's two pictures disagree; commands on it will fail");
        }
        if !announce {
            return true;
        }
        self.ctx.release.release_all();
        bump(&self.ctx.counts.display_epochs);
        tracing::info!("skydive media: the display changed (display epoch {})", epoch.0);
        self.tell(MonoTime(f.mark.mono.0), InputKind::DisplayEpoch(DisplayEpoch(epoch)))
    }

    /// Registers `epoch`'s transforms: `f`'s own, and the source's for the other picture (the same
    /// epoch: `f` is of the source's current one), under the core's number for it.
    fn register(&self, source: &S, f: &Taken, epoch: Epoch) -> bool {
        let as_core = |l: Letterbox| Letterbox { epoch: portos_skydive_media::Epoch(epoch.0), ..l };
        let (context, inspect) = match f.kind {
            FrameKind::Context => (f.letterbox, source.letterbox(FrameKind::Inspect)),
            FrameKind::Inspect => (source.letterbox(FrameKind::Context), f.letterbox),
        };
        let rect = source.monitor_rect();
        // The captured size: the monitor's own, unless the process is not DPI aware (logged).
        let display = DisplayRect::new(rect.left, rect.top, context.display.width, context.display.height, rect.dpi);
        let Some(mapper) = Mapper::from_letterboxes(display, as_core(context), as_core(inspect)) else { return false };
        self.maps.set(mapper);
        true
    }

    /// Hands the loop the mark or required capture report, stamped as it happened.
    fn tell(&self, at: MonoTime, kind: InputKind) -> bool {
        tell_capture(&self.ctx.marks, at, kind)
    }
}
