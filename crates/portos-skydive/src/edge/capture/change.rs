//! Translate the source epoch only after the normal delivery path has
//! registered it. A diagnostic observation must never advance the lane.
use super::{FrameSource, Real};
use portos_skydive_media::pace::Prediction;
use portos_skydive_media::{MediaError, change::Change};
use portos_skydive_transport::timing::ObservationSender;

#[derive(Default)]
pub(crate) struct Changes(pub Option<ObservationSender<(u64, Change)>>);

impl std::fmt::Debug for Changes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Changes")
    }
}

/// Where the lane sends each input's prediction outcome (the latency lane records them).
#[derive(Default)]
pub(crate) struct Predictions(pub Option<ObservationSender<Prediction>>);

impl std::fmt::Debug for Predictions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Predictions")
    }
}

impl<S: FrameSource, B: FnMut() -> Result<S, MediaError>> Real<S, B> {
    pub(super) fn observe_changes(&mut self, source: &mut S, closing: bool) {
        let Some(tx) = &self.ctx.counts.changes.0 else { return };
        // During resize the source already exposes the new geometry, but
        // the pending slots belong to the last registered source epoch.
        let mapping = self.epochs.source.zip(self.epochs.display);
        source.drain_changes(closing, &mut |mut sample| {
            if let Some((registered, (epoch, _))) = mapping
                && sample.epoch == registered.0
            {
                sample.epoch = epoch.0;
            } else {
                sample.dropped = sample.dropped.max(1);
                sample.fresh = false;
            }
            self.change_seq += 1;
            tx.observe((self.change_seq, sample));
        });
    }

    pub(super) fn observe_predictions(&mut self, source: &mut S) {
        while let Some(p) = source.take_prediction() {
            if let Some(tx) = &self.ctx.counts.predictions.0 {
                tx.observe(p);
            }
        }
    }
}
