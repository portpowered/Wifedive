//! Reading allocated spans and their packed per-word markers.

use super::{ArenaRef, BumpArena, Full, Gen, StaleCell, current};

/// The allocated part of a [`BumpArena`], for reading.
#[derive(Debug, Clone, Copy)]
pub struct ArenaRead<'a> {
    pub(super) used: &'a [u8],
    pub(super) generation: Gen,
    pub(super) marks: &'a Marks,
    pub(super) stale: StaleCell<'a>,
}

impl<'a> ArenaRead<'a> {
    /// The generation references read through this view must carry.
    #[must_use]
    pub const fn generation(self) -> Gen {
        self.generation
    }

    /// The bytes behind `r`; empty when `r` does not lie inside the allocated part, or (debug
    /// builds) comes from an earlier generation.
    #[must_use]
    pub fn get(self, r: ArenaRef) -> &'a [u8] {
        if !current(self.generation, self.stale, r.generation) {
            return &[];
        }
        let off = usize::try_from(r.off).unwrap_or(usize::MAX);
        let len = usize::try_from(r.len).unwrap_or(usize::MAX);
        let Some(end) = off.checked_add(len) else { return &[] };
        self.used.get(off..end).unwrap_or(&[])
    }
}

const WORD_BYTES: usize = size_of::<u64>();
const BITS: usize = u64::BITS as usize;
const MARK_WORDS: usize = 65_536 / WORD_BYTES / BITS;

/// One bit per eight-byte word of the 64 KiB wire, queue and output arenas.
/// A list may start unaligned. Its points occupy disjoint whole words, so
/// flooring each start offset to a word index cannot alias another list.
#[derive(Debug)]
pub(super) struct Marks([u64; MARK_WORDS]);

impl Marks {
    pub(super) const EMPTY: Self = Self([0; MARK_WORDS]);

    fn index(span: ArenaRef, i: usize) -> (usize, u64) {
        let word = (span.off as usize / WORD_BYTES).saturating_add(i);
        (word / BITS, 1 << (word % BITS))
    }
}

impl ArenaRead<'_> {
    pub(crate) fn marked(self, span: ArenaRef, i: usize) -> bool {
        let (index, bit) = Marks::index(span, i);
        self.marks.0.get(index).is_some_and(|bits| bits & bit != 0)
    }
}

impl<const N: usize> BumpArena<N> {
    pub(crate) fn mark(&mut self, span: ArenaRef, i: usize, marked: bool) -> Result<(), Full> {
        let (index, bit) = Marks::index(span, i);
        let bits = self.marks.0.get_mut(index).ok_or(Full)?;
        *bits = if marked { *bits | bit } else { *bits & !bit };
        Ok(())
    }
}
