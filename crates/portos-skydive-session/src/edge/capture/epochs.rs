//! The frames and coordinate transforms that belong to each display epoch.

use portos_skydive_core::ids::Epoch;
use portos_skydive_media::geom::Letterbox;
use portos_skydive_media::{FrameKind, MonitorRect};
use portos_skydive_transport::transport::VideoDisplay;

use super::{FIRST_EPOCH, FrameSource};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place {
    /// The epoch the loop knows.
    Current(Epoch),
    /// The source's current epoch, a display new to the loop: `announce` unless it is the call's
    /// first.
    New { epoch: Epoch, announce: bool },
    /// An epoch the source has already left: its mark is not sent.
    Stale,
}

/// What a display epoch's transforms are made of: the monitor's rect and DPI, and the two
/// pictures' letterboxes (their epoch numbers left out). Equal shapes map every point alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Shape {
    pub(super) rect: MonitorRect,
    pub(super) context: Letterbox,
    pub(super) inspect: Letterbox,
}

impl Shape {
    pub(crate) fn of<S: FrameSource + ?Sized>(source: &S) -> Self {
        let bare = |l: Letterbox| Letterbox { epoch: portos_skydive_media::Epoch(0), ..l };
        Self {
            rect: source.monitor_rect(),
            context: bare(source.letterbox(FrameKind::Context)),
            inspect: bare(source.letterbox(FrameKind::Inspect)),
        }
    }

    pub(super) fn video_display(self, epoch: Epoch) -> VideoDisplay {
        VideoDisplay {
            epoch: epoch.0,
            left: self.rect.left,
            top: self.rect.top,
            width: self.context.display.width,
            height: self.context.display.height,
            dpi: self.rect.dpi,
        }
    }
}

/// The core's display epochs, numbered from the sources' (see the module doc).
#[derive(Debug)]
pub(crate) struct Epochs {
    /// The source epoch the loop's display was last seen in, while the source lasts.
    pub(super) source: Option<portos_skydive_media::Epoch>,
    /// The loop's display: its core epoch and shape.
    pub(super) display: Option<(Epoch, Shape)>,
    next: Epoch,
}

impl Default for Epochs {
    fn default() -> Self {
        Self { source: None, display: None, next: FIRST_EPOCH }
    }
}

impl Epochs {
    /// Where a frame of source epoch `frame` stands, the source being at `now` with `shape`.
    pub(crate) fn place(
        &mut self,
        frame: portos_skydive_media::Epoch,
        now: portos_skydive_media::Epoch,
        shape: impl FnOnce() -> Shape,
    ) -> Place {
        if self.source == Some(frame)
            && let Some((epoch, _)) = self.display
        {
            return Place::Current(epoch);
        }
        if frame != now {
            return Place::Stale;
        }
        self.source = Some(frame);
        let shape = shape();
        match self.display {
            Some((epoch, known)) if known == shape => Place::Current(epoch),
            known => {
                let epoch = self.next;
                self.next = Epoch(epoch.0.saturating_add(1));
                self.display = Some((epoch, shape));
                Place::New { epoch, announce: known.is_some() }
            }
        }
    }

    /// A new source: its epochs start again; one with the same display keeps the loop's epoch.
    pub(crate) fn new_source(&mut self) {
        self.source = None;
    }
}
