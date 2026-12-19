//! Match bounded spatial evidence against accepted actions. A repeat,
//! epoch boundary or change in an already animated tile is not a response.
use super::actions::Action;
use portos_skydive_core::latency::{
    CommandKind,
    e2e::{Quality, Reason},
};
use std::collections::VecDeque;

const SCROLL_TILES: u32 = 3;
const TILES_PER_ROW: u32 = 8;
const MOTION_WINDOW_NS: u64 = 200_000_000;
const MOTION_FRAMES: usize = 4;

#[derive(Clone, Copy)]
pub(super) struct Frame {
    pub at: u64,
    pub ordinal: u64,
    pub epoch: u32,
    pub baseline: bool,
    pub gap: bool,
    pub tiles: u64,
    pub marker: bool,
}

pub(super) fn qualifies(kind: CommandKind, region: u64, tiles: u64, marker: bool) -> Option<Quality> {
    match kind {
        CommandKind::Click | CommandKind::Scroll if marker => Some(Quality::Marker),
        CommandKind::Click if tiles & region != 0 => Some(Quality::PixelChange),
        CommandKind::Scroll
            if tiles.count_ones() >= SCROLL_TILES && tiles.leading_zeros() + tiles.trailing_zeros() < u64::BITS - TILES_PER_ROW =>
        {
            Some(Quality::PixelChange)
        }
        _ => None,
    }
}

/// Mirrors the sharing rule in `overlaps`.
pub(super) fn contends(a: &Action, b: &Action) -> bool {
    a.kind == CommandKind::Scroll || b.kind == CommandKind::Scroll || a.region & b.region != 0
}

/// How far after its input an action's evidence is counted.
const EVIDENCE_NS: u64 = 2_000_000_000;

/// Tiles that changed in the frames just before `input`: already animating, so not a response.
fn noisy(epoch: u32, input: u64, frames: &VecDeque<Frame>) -> u64 {
    frames
        .iter()
        .rev()
        .filter(|f| f.epoch == epoch && f.at <= input && input - f.at <= MOTION_WINDOW_NS)
        .take(MOTION_FRAMES)
        .fold(0, |mask, f| mask | f.tiles)
}

/// What change detection reported after `a`'s first input, up to `now` (`e2e.visual_evidence`).
pub(super) fn evidence(a: &Action, frames: &VecDeque<Frame>, now: u64) -> Option<super::Data> {
    let input = a.input?;
    let noisy = noisy(a.epoch, input, frames);
    let end = now.min(input.saturating_add(EVIDENCE_NS));
    let (mut seen, mut gaps, mut changed, mut region) = (0, 0, 0, 0);
    let (mut first_frame, mut first_change, mut first_region) = (None, None, None);
    for f in frames.iter().filter(|f| f.at > input && f.at <= end) {
        if f.gap {
            gaps += 1;
            continue;
        }
        if f.epoch != a.epoch {
            continue;
        }
        seen += 1;
        first_frame.get_or_insert(f.at);
        if f.tiles != 0 || f.marker {
            changed += 1;
            first_change.get_or_insert(f.at);
        }
        if qualifies(a.kind, a.region, f.tiles & !noisy, f.marker).is_some() {
            region += 1;
            first_region.get_or_insert(f.at);
        }
    }
    Some(super::Data::VisualEvidence {
        action: a.id,
        input_ns: input,
        region: a.region,
        noisy,
        frames: seen,
        gaps,
        changed_frames: changed,
        region_frames: region,
        first_frame_ns: first_frame,
        first_change_ns: first_change,
        first_region_ns: first_region,
    })
}

pub(super) fn find(a: &Action, frames: &VecDeque<Frame>) -> Result<Option<(Frame, Quality)>, Reason> {
    let Some(input) = a.input else { return Ok(None) };
    let Some(before) = frames.iter().rev().find(|f| f.at <= input && input - f.at <= super::WINDOW) else {
        return Err(Reason::MissingFrame);
    };
    if before.gap {
        return Err(Reason::Dropped);
    }
    if a.epoch != before.epoch {
        return Err(Reason::EpochChange);
    }
    let noisy = noisy(a.epoch, input, frames);
    // A later action's input owns what follows unless no frame came first:
    // then both could explain the change and `overlaps` decides.
    let mut first = None;
    let after = |bound: Option<u64>, f: &Frame, first: Option<u64>| bound.zip(first).is_some_and(|(at, seen)| seen < at && f.at >= at);
    for &f in frames.iter().filter(|f| f.at > input && f.at - a.ready <= super::WINDOW) {
        if a.cutoff.is_some_and(|at| f.at >= at) {
            break;
        }
        if after(a.until, &f, first) || (f.marker && after(a.marker_until, &f, first)) {
            return Err(Reason::Superseded);
        }
        if f.gap {
            return Err(Reason::Dropped);
        }
        if f.epoch != a.epoch || !f.baseline {
            return Err(Reason::EpochChange);
        }
        first.get_or_insert(f.at);
        if let Some(q) = qualifies(a.kind, a.region, f.tiles & !noisy, f.marker) {
            return Ok(Some((f, q)));
        }
    }
    if first.is_some() { Ok(None) } else { Err(Reason::MissingFrame) }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::latency::e2e::Data;

    const MS: u64 = 1_000_000;

    fn frame(at_ms: u64, tiles: u64) -> Frame {
        Frame { at: at_ms * MS, ordinal: at_ms, epoch: 0, baseline: true, gap: false, tiles, marker: false }
    }

    #[test]
    fn a_clicks_evidence_counts_changes_anywhere_and_in_its_tile_apart() {
        let mut click = Action::new(1, Some(1), 1, CommandKind::Click, 90 * MS);
        (click.input, click.region) = (Some(100 * MS), 1 << 9);
        let gap = Frame { gap: true, ..frame(140, 0) };
        // Tile 0 is animating before the click; 2 changes elsewhere, 1 in the click's tile, a later
        // epoch and frames past the window do not count.
        let frames: VecDeque<Frame> = [
            frame(90, 1),
            frame(105, 0),
            frame(110, 1),
            frame(120, 1 << 3),
            gap,
            frame(150, 1 << 9 | 1),
            Frame { epoch: 1, ..frame(160, 1 << 9) },
            frame(2_200, 1 << 9),
        ]
        .into();
        let Some(Data::VisualEvidence {
            action,
            input_ns,
            region,
            noisy,
            frames: seen,
            gaps,
            changed_frames,
            region_frames,
            first_frame_ns,
            first_change_ns,
            first_region_ns,
        }) = evidence(&click, &frames, 3_000 * MS)
        else {
            panic!("no evidence")
        };
        assert_eq!((action, input_ns, region, noisy), (1, 100 * MS, 1 << 9, 1));
        assert_eq!((seen, gaps, changed_frames, region_frames), (4, 1, 3, 1));
        assert_eq!(
            (first_frame_ns, first_change_ns, first_region_ns),
            (Some(105 * MS), Some(110 * MS), Some(150 * MS)),
            "any new composite first"
        );
    }

    #[test]
    fn nothing_changing_after_a_click_is_recorded_as_evidence_too() {
        let mut click = Action::new(2, None, 1, CommandKind::Click, 0);
        (click.input, click.region) = (Some(10 * MS), 1);
        let frames: VecDeque<Frame> = [frame(20, 0), frame(36, 0)].into();
        let Some(Data::VisualEvidence { frames, changed_frames, region_frames, first_region_ns, .. }) = evidence(&click, &frames, 30 * MS)
        else {
            panic!("no evidence")
        };
        assert_eq!((frames, changed_frames, region_frames, first_region_ns), (1, 0, 0, None), "only frames up to completion");
        assert!(evidence(&Action::new(3, None, 1, CommandKind::Click, 0), &VecDeque::new(), 0).is_none(), "no input, no evidence");
    }
}
