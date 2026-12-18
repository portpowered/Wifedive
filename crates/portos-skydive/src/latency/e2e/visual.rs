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
    let noisy = frames
        .iter()
        .rev()
        .filter(|f| f.epoch == a.epoch && f.at <= input && input - f.at <= MOTION_WINDOW_NS)
        .take(MOTION_FRAMES)
        .fold(0, |mask, f| mask | f.tiles);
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
