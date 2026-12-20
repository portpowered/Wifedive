//! The fake overlay: records what it was asked to show, and can press Tab on a review.

use crate::effects::Effect;
use crate::time::MonoTime;

#[derive(Debug, Clone, Default)]
pub struct FakeOverlay {
    /// `Draw`, `ClearAnnotations`, `ShowReview` and `HideReview`, with the tick they arrived on.
    pub shown: Vec<(MonoTime, Effect)>,
    /// When set, every review gets a Tab this long after it is shown.
    pub continue_after_ns: Option<u64>,
}

impl FakeOverlay {
    /// Records `e` if it is the overlay's; returns when to send `ReviewContinue`, if it should.
    pub fn take(&mut self, t: MonoTime, e: Effect) -> Option<(MonoTime, u64)> {
        match e {
            Effect::Draw(..) | Effect::ClearAnnotations | Effect::HideReview => self.shown.push((t, e)),
            Effect::ShowReview { generation, .. } => {
                self.shown.push((t, e));
                return self.continue_after_ns.map(|d| (t.saturating_add_ns(d), generation));
            }
            Effect::Wire(_)
            | Effect::WireHistory(_)
            | Effect::Execute { .. }
            | Effect::CancelSpotlight
            | Effect::ReleaseAll
            | Effect::InspectCapture { .. }
            | Effect::StorePut { .. }
            | Effect::Snapshot { .. }
            | Effect::StoreSession
            | Effect::UiState(_)
            | Effect::ChunkPut { .. }
            | Effect::ChunkDrop { .. }
            | Effect::ChunkRelease { .. } => {}
        }
        None
    }
}
