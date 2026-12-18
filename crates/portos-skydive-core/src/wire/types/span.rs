//! Spans into the decoded text and the arena-string helper.

use crate::bounded::{ArenaRef, BumpArena, Gen};

/// Byte range inside the text given to `decode_text`. The caller keeps that text until the bytes
/// have been handed on. Equality compares the range, not the debug [`Gen`] stamp.
#[derive(Debug, Clone, Copy)]
pub struct TextSpan {
    pub start: u32,
    pub len: u32,
    /// The generation of the arena `decode_text` was given (debug builds only): the text and the
    /// arena are both good for one tick, so a span read after the arena's reset is stale.
    pub generation: Gen,
}

impl PartialEq for TextSpan {
    fn eq(&self, other: &Self) -> bool {
        (self.start, self.len) == (other.start, other.len)
    }
}

impl Eq for TextSpan {}

impl TextSpan {
    /// A span stamped with the first generation, for tests.
    #[must_use]
    pub const fn new(start: u32, len: u32) -> Self {
        Self { start, len, generation: Gen::FIRST }
    }

    /// The spanned text; `None` when the span does not lie inside `text` on char boundaries, or
    /// (debug builds) when `arena`, the one `decode_text` was given, has been reset since. The
    /// stale read is counted in [`BumpArena::stale`].
    #[must_use]
    pub fn slice<'a, const N: usize>(&self, text: &'a str, arena: &BumpArena<N>) -> Option<&'a str> {
        if !arena.is_current(self.generation) {
            return None;
        }
        let start = usize::try_from(self.start).ok()?;
        let end = start.checked_add(usize::try_from(self.len).ok()?)?;
        text.get(start..end)
    }
}

/// Text stored in an arena; empty when `r` is not valid UTF-8 inside the arena.
#[must_use]
pub fn arena_str<const N: usize>(arena: &BumpArena<N>, r: ArenaRef) -> &str {
    core::str::from_utf8(arena.get(r)).unwrap_or("")
}
