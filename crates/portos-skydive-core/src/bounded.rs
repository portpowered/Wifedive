//! Fixed-capacity containers. A full container returns [`Full`]; nothing grows or panics.

use crate::ids::SlotIdx;

mod read;
pub use read::ArenaRead;
use read::Marks;
mod queue;
pub use queue::SlotQueue;

/// The container has no room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Full;

/// FIFO ring of at most `N` items.
pub struct Ring<T, const N: usize> {
    buf: [Option<T>; N],
    head: usize,
    len: usize,
}

impl<T, const N: usize> Default for Ring<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, const N: usize> Ring<T, N> {
    #[must_use]
    pub fn new() -> Self {
        Self { buf: core::array::from_fn(|_| None), head: 0, len: 0 }
    }

    fn wrap(i: usize) -> usize {
        i.checked_rem(N).unwrap_or(0)
    }

    /// # Errors
    /// [`Full`] when the ring holds `N` items.
    pub fn push(&mut self, v: T) -> Result<(), Full> {
        if self.is_full() {
            return Err(Full);
        }
        let at = Self::wrap(self.head.wrapping_add(self.len));
        let slot = self.buf.get_mut(at).ok_or(Full)?;
        *slot = Some(v);
        self.len = self.len.saturating_add(1);
        Ok(())
    }

    pub fn pop(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        let v = self.buf.get_mut(self.head)?.take();
        self.head = Self::wrap(self.head.wrapping_add(1));
        self.len = self.len.saturating_sub(1);
        v
    }

    #[must_use]
    pub fn peek(&self) -> Option<&T> {
        self.buf.get(self.head)?.as_ref()
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[must_use]
    pub const fn is_full(&self) -> bool {
        self.len >= N
    }

    /// Oldest first.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        (0..self.len).filter_map(move |i| self.buf.get(Self::wrap(self.head.wrapping_add(i)))?.as_ref())
    }
}

/// Slots addressed by [`SlotIdx`]; at most `N` (and at most `u16::MAX + 1`) entries.
pub struct Slab<T, const N: usize> {
    slots: [Option<T>; N],
    len: usize,
}

impl<T, const N: usize> Default for Slab<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, const N: usize> Slab<T, N> {
    #[must_use]
    pub fn new() -> Self {
        Self { slots: core::array::from_fn(|_| None), len: 0 }
    }

    /// Stores `v` in the lowest free slot.
    ///
    /// # Errors
    /// [`Full`] when every slot is taken.
    pub fn insert(&mut self, v: T) -> Result<SlotIdx, Full> {
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if slot.is_none() {
                let idx = u16::try_from(i).map_err(|_| Full)?;
                *slot = Some(v);
                self.len = self.len.saturating_add(1);
                return Ok(SlotIdx(idx));
            }
        }
        Err(Full)
    }

    #[must_use]
    pub fn get(&self, i: SlotIdx) -> Option<&T> {
        self.slots.get(usize::from(i.0))?.as_ref()
    }

    pub fn get_mut(&mut self, i: SlotIdx) -> Option<&mut T> {
        self.slots.get_mut(usize::from(i.0))?.as_mut()
    }

    pub fn remove(&mut self, i: SlotIdx) -> Option<T> {
        let v = self.slots.get_mut(usize::from(i.0))?.take();
        if v.is_some() {
            self.len = self.len.saturating_sub(1);
        }
        v
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Which reset of a [`BumpArena`] a reference was made in.
///
/// Debug builds stamp every [`ArenaRef`] (and every decoded `TextSpan`) with the arena's generation
/// and check it on read: a reference kept past a reset (that is, across ticks) reads as empty and is
/// counted in [`BumpArena::stale`], which the schedule reports as a violation. Release builds carry
/// nothing: the type is zero-sized and every check passes.
#[derive(Debug, Clone, Copy, Default)]
pub struct Gen(#[cfg(debug_assertions)] u32);

impl Gen {
    /// The generation of a new arena.
    #[cfg(debug_assertions)]
    pub const FIRST: Self = Self(0);
    /// The generation of a new arena.
    #[cfg(not(debug_assertions))]
    pub const FIRST: Self = Self();

    /// Whether a reference stamped `self` may be read in an arena at generation `now`.
    #[must_use]
    #[cfg_attr(not(debug_assertions), allow(clippy::unused_self, reason = "release builds keep no stamp"))]
    pub const fn matches(self, now: Self) -> bool {
        #[cfg(debug_assertions)]
        {
            self.0 == now.0
        }
        #[cfg(not(debug_assertions))]
        {
            let _ = now;
            true
        }
    }

    #[cfg_attr(not(debug_assertions), allow(clippy::unused_self, reason = "release builds keep no stamp"))]
    const fn next(self) -> Self {
        #[cfg(debug_assertions)]
        {
            Self(self.0.wrapping_add(1))
        }
        #[cfg(not(debug_assertions))]
        {
            Self()
        }
    }
}

/// A span inside a [`BumpArena`]. Equality compares the span, not the debug [`Gen`] stamp.
#[derive(Debug, Clone, Copy)]
pub struct ArenaRef {
    pub off: u32,
    pub len: u32,
    /// The arena generation it was allocated in (debug builds only; see [`Gen`]).
    pub generation: Gen,
}

impl ArenaRef {
    /// A span stamped with the first generation, for tests and fixed layouts.
    #[must_use]
    pub const fn new(off: u32, len: u32) -> Self {
        Self { off, len, generation: Gen::FIRST }
    }
}

impl PartialEq for ArenaRef {
    fn eq(&self, other: &Self) -> bool {
        (self.off, self.len) == (other.off, other.len)
    }
}

impl Eq for ArenaRef {}

/// Bump allocator over `N` bytes; freed all at once by [`BumpArena::reset`], which also moves it
/// to the next [`Gen`].
pub struct BumpArena<const N: usize> {
    marks: Marks,
    buf: [u8; N],
    used: usize,
    failed_fill: Option<usize>,
    generation: Gen,
    /// Reads through a reference from an earlier generation (debug builds only).
    #[cfg(debug_assertions)]
    stale: core::cell::Cell<u32>,
}

impl<const N: usize> Default for BumpArena<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> BumpArena<N> {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            buf: [0; N],
            used: 0,
            failed_fill: None,
            marks: Marks::EMPTY,
            generation: Gen::FIRST,
            #[cfg(debug_assertions)]
            stale: core::cell::Cell::new(0),
        }
    }

    /// The generation references allocated now are stamped with.
    #[must_use]
    pub const fn generation(&self) -> Gen {
        self.generation
    }

    /// Reads through a reference from an earlier generation; always 0 in release builds.
    #[must_use]
    pub fn stale(&self) -> u32 {
        #[cfg(debug_assertions)]
        {
            self.stale.get()
        }
        #[cfg(not(debug_assertions))]
        {
            0
        }
    }

    /// Whether something stamped `stamp` (an [`ArenaRef`], or a span decoded alongside this arena's
    /// text) belongs to this generation; counts a stale read when it does not.
    #[must_use]
    pub fn is_current(&self, stamp: Gen) -> bool {
        current(self.generation, self.stale_cell(), stamp)
    }

    #[cfg(debug_assertions)]
    const fn stale_cell(&self) -> StaleCell<'_> {
        StaleCell(&self.stale)
    }

    #[cfg(not(debug_assertions))]
    #[allow(clippy::unused_self, reason = "release builds count nothing")]
    const fn stale_cell(&self) -> StaleCell<'_> {
        StaleCell(core::marker::PhantomData)
    }

    /// # Errors
    /// [`Full`] when the bytes do not fit in the remaining space.
    pub fn alloc(&mut self, bytes: &[u8]) -> Result<ArenaRef, Full> {
        let end = self.checked_end(bytes.len())?;
        let off = u32::try_from(self.used).map_err(|_| Full)?;
        let len = u32::try_from(bytes.len()).map_err(|_| Full)?;
        self.buf.get_mut(self.used..end).ok_or(Full)?.copy_from_slice(bytes);
        self.used = end;
        Ok(ArenaRef { off, len, generation: self.generation })
    }

    /// # Errors
    /// [`Full`] when the string does not fit.
    pub fn alloc_str(&mut self, s: &str) -> Result<ArenaRef, Full> {
        self.alloc(s.as_bytes())
    }

    /// Reserves `len` zeroed bytes, to be filled through [`Self::get_mut`].
    ///
    /// # Errors
    /// [`Full`] when `len` bytes do not fit in the remaining space.
    pub fn alloc_zeroed(&mut self, len: usize) -> Result<ArenaRef, Full> {
        let end = self.checked_end(len)?;
        let off = u32::try_from(self.used).map_err(|_| Full)?;
        let len32 = u32::try_from(len).map_err(|_| Full)?;
        self.buf.get_mut(self.used..end).ok_or(Full)?.fill(0);
        self.used = end;
        Ok(ArenaRef { off, len: len32, generation: self.generation })
    }

    fn checked_end(&mut self, len: usize) -> Result<usize, Full> {
        let end = self.used.saturating_add(len);
        if end > N {
            self.failed_fill = Some(self.used);
            return Err(Full);
        }
        Ok(end)
    }

    /// Occupancy at the last failed allocation, before a caller may have rolled back.
    #[must_use]
    pub const fn failed_fill(&self) -> Option<usize> {
        self.failed_fill
    }

    /// The bytes behind `r`; empty when `r` does not lie inside the used part, or (debug builds)
    /// comes from an earlier generation.
    #[must_use]
    pub fn get(&self, r: ArenaRef) -> &[u8] {
        if !self.is_current(r.generation) {
            return &[];
        }
        let off = usize::try_from(r.off).unwrap_or(usize::MAX);
        let len = usize::try_from(r.len).unwrap_or(usize::MAX);
        let Some(end) = off.checked_add(len) else { return &[] };
        if end > self.used {
            return &[];
        }
        self.buf.get(off..end).unwrap_or(&[])
    }

    /// Mutable view of the bytes behind `r`; empty when `r` does not lie inside the used part, or
    /// (debug builds) comes from an earlier generation.
    pub fn get_mut(&mut self, r: ArenaRef) -> &mut [u8] {
        if !self.is_current(r.generation) {
            return &mut [];
        }
        let off = usize::try_from(r.off).unwrap_or(usize::MAX);
        let len = usize::try_from(r.len).unwrap_or(usize::MAX);
        let Some(end) = off.checked_add(len) else { return &mut [] };
        if end > self.used {
            return &mut [];
        }
        self.buf.get_mut(off..end).unwrap_or_default()
    }

    /// Frees everything allocated after the first `used` bytes (a value from [`Self::used`]).
    /// A value at or past the current use does nothing.
    pub fn truncate(&mut self, used: usize) {
        if used < self.used {
            self.used = used;
        }
    }

    /// Frees everything; references allocated before become stale.
    pub fn reset(&mut self) {
        self.used = 0;
        self.marks = Marks::EMPTY;
        self.generation = self.generation.next();
        self.failed_fill = None;
    }

    #[must_use]
    pub const fn used(&self) -> usize {
        self.used
    }

    /// A read-only view of what is allocated.
    #[must_use]
    pub fn read(&self) -> ArenaRead<'_> {
        ArenaRead {
            marks: &self.marks,
            used: self.buf.get(..self.used).unwrap_or(&[]),
            generation: self.generation,
            stale: self.stale_cell(),
        }
    }

    /// Appends what `write` writes, as one allocation. `write` can read the earlier allocations
    /// through the [`ArenaRead`] while it writes, so text can be built from text already here.
    ///
    /// # Errors
    /// [`Full`] when the written bytes do not fit; nothing is allocated then.
    pub fn append_with<F>(&mut self, write: F) -> Result<ArenaRef, Full>
    where
        F: FnOnce(ArenaRead<'_>, &mut SliceWriter<'_>) -> core::fmt::Result,
    {
        #[cfg(debug_assertions)]
        let stale = StaleCell(&self.stale);
        #[cfg(not(debug_assertions))]
        let stale = StaleCell(core::marker::PhantomData);
        let (head, tail) = self.buf.split_at_mut_checked(self.used).ok_or(Full)?;
        let mut w = SliceWriter { buf: tail, len: 0 };
        write(ArenaRead { marks: &self.marks, used: head, generation: self.generation, stale }, &mut w).map_err(|_| Full)?;
        let off = u32::try_from(self.used).map_err(|_| Full)?;
        let len = u32::try_from(w.len).map_err(|_| Full)?;
        self.used = self.used.checked_add(w.len).ok_or(Full)?;
        Ok(ArenaRef { off, len, generation: self.generation })
    }
}

/// Where stale reads are counted: the arena's counter in debug builds, nothing in release.
#[derive(Debug, Clone, Copy)]
struct StaleCell<'a>(#[cfg(debug_assertions)] &'a core::cell::Cell<u32>, #[cfg(not(debug_assertions))] core::marker::PhantomData<&'a ()>);

/// Whether a reference stamped `stamp` may be read at generation `now`; counts a stale read in
/// `stale` when it may not.
#[cfg_attr(not(debug_assertions), allow(clippy::needless_pass_by_value, reason = "release builds count nothing"))]
fn current(now: Gen, stale: StaleCell<'_>, stamp: Gen) -> bool {
    if stamp.matches(now) {
        return true;
    }
    #[cfg(debug_assertions)]
    stale.0.set(stale.0.get().saturating_add(1));
    #[cfg(not(debug_assertions))]
    let _ = stale;
    false
}

/// A `fmt::Write` over a fixed byte slice; a write that does not fit fails and writes nothing.
pub struct SliceWriter<'a> {
    buf: &'a mut [u8],
    len: usize,
}

impl<'a> SliceWriter<'a> {
    /// A writer that fills `buf` from the start.
    #[must_use]
    pub const fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, len: 0 }
    }

    /// What was written.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.buf.get(..self.len).unwrap_or(&[])
    }

    /// Bytes written so far.
    #[must_use]
    pub const fn written(&self) -> usize {
        self.len
    }
}

impl core::fmt::Write for SliceWriter<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let end = self.len.checked_add(s.len()).ok_or(core::fmt::Error)?;
        self.buf.get_mut(self.len..end).ok_or(core::fmt::Error)?.copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// A handle to a text in a [`TextHold`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextRef(pub u16);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    Free,
    /// Waiting to be used.
    Live {
        off: u32,
        len: u32,
    },
    /// Used this tick; freed by [`TextHold::end_tick`].
    Spent {
        off: u32,
        len: u32,
    },
}

impl Held {
    const fn span(self) -> Option<(u32, u32)> {
        match self {
            Self::Live { off, len } | Self::Spent { off, len } => Some((off, len)),
            Self::Free => None,
        }
    }
}

/// Texts kept across ticks, freed one by one: `BYTES` bytes and `SLOTS` handles, allocated once on
/// the heap. When the bytes run out it compacts what is still held, keeping the handles valid.
pub struct TextHold<const BYTES: usize, const SLOTS: usize> {
    bytes: Box<[u8]>,
    slots: Box<[Held]>,
    /// Scratch for [`Self::compact`]: handles in offset order.
    order: Box<[u16]>,
    /// End of the last text written; bytes past it are free.
    used: usize,
    /// Bytes of the texts still held (live or spent): what `used` comes down to after compacting.
    held: usize,
}

impl<const BYTES: usize, const SLOTS: usize> Default for TextHold<BYTES, SLOTS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const BYTES: usize, const SLOTS: usize> TextHold<BYTES, SLOTS> {
    #[must_use]
    pub fn new() -> Self {
        Self {
            bytes: vec![0; BYTES].into_boxed_slice(),
            slots: vec![Held::Free; SLOTS].into_boxed_slice(),
            order: vec![0; SLOTS].into_boxed_slice(),
            used: 0,
            held: 0,
        }
    }

    /// Whether [`Self::hold`] would take a text of `len` bytes now: a handle is free and the bytes
    /// fit beside what is held (after compacting, if need be).
    #[must_use]
    pub fn fits(&self, len: usize) -> bool {
        self.slots.contains(&Held::Free) && self.held.checked_add(len).is_some_and(|end| end <= BYTES)
    }

    /// Copies `text` in.
    ///
    /// # Errors
    /// [`Full`] when it does not [fit](Self::fits); nothing changes then.
    pub fn hold(&mut self, text: &str) -> Result<TextRef, Full> {
        let len = text.len();
        if !self.fits(len) {
            return Err(Full);
        }
        let idx = self.slots.iter().position(|h| *h == Held::Free).ok_or(Full)?;
        let id = TextRef(u16::try_from(idx).map_err(|_| Full)?);
        if self.used.checked_add(len).is_none_or(|end| end > BYTES) {
            self.compact();
        }
        let end = self.used.checked_add(len).ok_or(Full)?;
        self.bytes.get_mut(self.used..end).ok_or(Full)?.copy_from_slice(text.as_bytes());
        let held = Held::Live { off: u32::try_from(self.used).map_err(|_| Full)?, len: u32::try_from(len).map_err(|_| Full)? };
        *self.slots.get_mut(idx).ok_or(Full)? = held;
        self.used = end;
        self.held = self.held.saturating_add(len);
        Ok(id)
    }

    /// The text behind `r`, live or spent this tick; empty for a freed handle.
    #[must_use]
    pub fn get(&self, r: TextRef) -> &str {
        let (off, len) = match self.slots.get(usize::from(r.0)) {
            Some(Held::Live { off, len } | Held::Spent { off, len }) => (*off, *len),
            Some(Held::Free) | None => return "",
        };
        let off = usize::try_from(off).unwrap_or(usize::MAX);
        let Some(end) = off.checked_add(usize::try_from(len).unwrap_or(usize::MAX)) else { return "" };
        self.bytes.get(off..end).and_then(|b| core::str::from_utf8(b).ok()).unwrap_or("")
    }

    /// Marks `r` used: it stays readable until [`Self::end_tick`].
    pub fn spend(&mut self, r: TextRef) {
        if let Some(h) = self.slots.get_mut(usize::from(r.0))
            && let Held::Live { off, len } = *h
        {
            *h = Held::Spent { off, len };
        }
    }

    /// Frees every text spent this tick.
    pub fn end_tick(&mut self) {
        for h in &mut self.slots {
            if let Held::Spent { len, .. } = *h {
                *h = Held::Free;
                self.held = self.held.saturating_sub(usize::try_from(len).unwrap_or(usize::MAX));
            }
        }
        if self.held == 0 && self.slots.iter().all(|h| *h == Held::Free) {
            self.used = 0;
        }
    }

    /// Texts still held (live or spent).
    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.iter().filter(|h| **h != Held::Free).count()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Bytes in use, including gaps left by freed texts.
    #[must_use]
    pub const fn used(&self) -> usize {
        self.used
    }

    /// Moves every held text down over the gaps, in offset order, and updates its handle.
    /// O(n log n) in the handles: one sort of the held handles by offset, then one pass.
    fn compact(&mut self) {
        let Self { bytes, slots, order, .. } = self;
        let mut n = 0usize;
        for (i, h) in slots.iter().enumerate() {
            if h.span().is_some()
                && let (Ok(id), Some(o)) = (u16::try_from(i), order.get_mut(n))
            {
                *o = id;
                n = n.saturating_add(1);
            }
        }
        let held = order.get_mut(..n).unwrap_or_default();
        held.sort_unstable_by_key(|&i| slots.get(usize::from(i)).and_then(|h| h.span()).map_or(0, |(off, _)| off));
        let mut write = 0usize;
        for &i in &*held {
            let Some(h) = slots.get_mut(usize::from(i)) else { continue };
            let Some((off, len)) = h.span() else { continue };
            let from = usize::try_from(off).unwrap_or(0);
            let len_n = usize::try_from(len).unwrap_or(0);
            let Some(end) = from.checked_add(len_n) else { continue };
            // Texts move down in offset order, so a move never overwrites one not yet moved.
            if from != write && end <= bytes.len() {
                bytes.copy_within(from..end, write);
            }
            let new_off = u32::try_from(write).unwrap_or(0);
            *h = match *h {
                Held::Live { .. } => Held::Live { off: new_off, len },
                Held::Spent { .. } => Held::Spent { off: new_off, len },
                Held::Free => Held::Free,
            };
            write = write.saturating_add(len_n);
        }
        self.used = write;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_with_reads_earlier_text_and_fails_whole() {
        use core::fmt::Write as _;
        let mut a: BumpArena<16> = BumpArena::new();
        let hi = a.alloc_str("hi").unwrap();
        let r = a.append_with(|src, w| write!(w, "<{}>", core::str::from_utf8(src.get(hi)).unwrap())).unwrap();
        assert_eq!(a.get(r), b"<hi>");
        assert_eq!(a.append_with(|_, w| w.write_str("0123456789AB")), Err(Full));
        assert_eq!(a.used(), 6, "a failed append allocates nothing");
        assert_eq!(a.read().get(r), b"<hi>");
    }

    #[test]
    fn text_hold_frees_spent_texts_at_the_end_of_the_tick_and_compacts() {
        let mut h: TextHold<10, 3> = TextHold::new();
        let a = h.hold("aaaa").unwrap();
        let b = h.hold("bbbb").unwrap();
        assert!(h.fits(2) && !h.fits(3));
        assert_eq!(h.hold("cccc"), Err(Full), "no room even after compacting");
        h.spend(a);
        assert_eq!(h.get(a), "aaaa", "spent texts stay readable this tick");
        assert_eq!(h.hold("cccc"), Err(Full));
        h.end_tick();
        assert_eq!(h.get(a), "");
        let c = h.hold("cccc").unwrap(); // reuses a's handle; compacts b to the front
        assert_eq!((c, h.get(b), h.get(c), h.used()), (TextRef(0), "bbbb", "cccc", 8));
        assert_eq!(h.hold("dd").unwrap(), TextRef(2));
        assert!(!h.fits(0), "no handle left");
        assert_eq!(h.hold("e"), Err(Full));
        for r in [b, c, TextRef(2)] {
            h.spend(r);
        }
        h.end_tick();
        assert!(h.is_empty());
        assert_eq!(h.used(), 0);
    }

    #[test]
    fn text_hold_compacts_in_offset_order_whatever_the_handle_order() {
        let mut h: TextHold<64, 8> = TextHold::new();
        let r: Vec<TextRef> = (b'a'..=b'h').map(|c| h.hold(&char::from(c).to_string().repeat(8)).unwrap()).collect();
        let [a, b, c, d, e, f, g, last] = <[TextRef; 8]>::try_from(r).unwrap();
        for k in [b, d, f, g] {
            h.spend(k);
        }
        h.end_tick();
        // Held: a, c, e, last at offsets 0, 16, 32, 56. 16 more bytes do not fit after 64: compact.
        let x = h.hold(&"x".repeat(16)).unwrap();
        assert_eq!((x, h.used()), (b, 48), "a reused handle, now after `last` in the bytes");
        for (k, want) in [(a, "a"), (c, "c"), (e, "e"), (last, "h")] {
            assert_eq!(h.get(k), want.repeat(8));
        }
        // Handle order (x = 1, c = 2, last = 7) now differs from offset order (c, last, x): a pass in
        // handle order would move x over c before c moved.
        h.spend(a);
        h.spend(e);
        h.end_tick();
        let y = h.hold(&"y".repeat(32)).unwrap();
        assert_eq!(h.used(), 64);
        for (k, want) in [(c, "c".repeat(8)), (last, "h".repeat(8)), (x, "x".repeat(16)), (y, "y".repeat(32))] {
            assert_eq!(h.get(k), want);
        }
        assert!(h.fits(0) && !h.fits(1));
    }

    #[test]
    fn a_reference_kept_past_a_reset_reads_empty_and_is_counted_in_debug() {
        let mut a: BumpArena<16> = BumpArena::new();
        let old = a.alloc_str("old").unwrap();
        a.reset();
        let new = a.alloc_str("new").unwrap();
        assert_eq!(old, new, "same span");
        assert_eq!(a.get(new), b"new");
        assert_eq!(a.read().get(new), b"new");
        if cfg!(debug_assertions) {
            assert_eq!(a.get(old), b"", "a stale reference reads nothing");
            assert_eq!(a.read().get(old), b"");
            assert_eq!(a.get_mut(old), b"");
            assert_eq!(a.stale(), 3);
        } else {
            assert_eq!(a.stale(), 0);
        }
    }

    #[test]
    fn ring_is_fifo_and_wraps() {
        let mut r: Ring<u32, 3> = Ring::new();
        assert!(r.is_empty() && r.pop().is_none() && r.peek().is_none());
        for i in 0..3 {
            r.push(i).unwrap();
        }
        assert!(r.is_full());
        assert_eq!(r.push(9), Err(Full));
        assert_eq!(r.peek(), Some(&0));
        assert_eq!(r.pop(), Some(0));
        r.push(3).unwrap();
        assert_eq!(r.iter().copied().collect::<Vec<_>>(), vec![1, 2, 3]);
        assert_eq!(r.len(), 3);
        assert_eq!((r.pop(), r.pop(), r.pop(), r.pop()), (Some(1), Some(2), Some(3), None));
    }

    #[test]
    fn ring_of_zero_is_always_full() {
        let mut r: Ring<u8, 0> = Ring::new();
        assert!(r.is_full() && r.is_empty());
        assert_eq!(r.push(1), Err(Full));
        assert_eq!(r.pop(), None);
    }

    #[test]
    fn slab_reuses_lowest_free_slot() {
        let mut s: Slab<&str, 2> = Slab::new();
        let a = s.insert("a").unwrap();
        let b = s.insert("b").unwrap();
        assert_eq!((a, b), (SlotIdx(0), SlotIdx(1)));
        assert_eq!(s.insert("c"), Err(Full));
        assert_eq!(s.remove(a), Some("a"));
        assert_eq!(s.remove(a), None);
        assert_eq!(s.len(), 1);
        assert_eq!(s.get(a), None);
        *s.get_mut(b).unwrap() = "B";
        assert_eq!(s.get(b), Some(&"B"));
        assert_eq!(s.insert("d").unwrap(), SlotIdx(0));
        assert_eq!(s.get(SlotIdx(99)), None);
        assert_eq!(s.remove(SlotIdx(99)), None);
        assert!(!s.is_empty());
    }

    #[test]
    fn arena_allocs_fills_and_resets() {
        let mut a: BumpArena<8> = BumpArena::new();
        let x = a.alloc_str("abc").unwrap();
        let y = a.alloc(&[1, 2, 3, 4, 5]).unwrap();
        assert_eq!(a.get(x), b"abc");
        assert_eq!(a.get(y), &[1, 2, 3, 4, 5]);
        assert_eq!(a.alloc(&[0]), Err(Full));
        assert_eq!(a.used(), 8);
        a.reset();
        assert_eq!(a.used(), 0);
        assert_eq!(a.get(x), b"");
        let z = a.alloc_str("hi").unwrap();
        assert_eq!(z, ArenaRef::new(0, 2));
        assert_eq!(a.get(z), b"hi");
        assert_eq!(a.get(ArenaRef { off: u32::MAX, len: u32::MAX, generation: a.generation() }), b"");
    }

    #[test]
    fn arena_zeroed_get_mut_and_truncate() {
        let mut a: BumpArena<8> = BumpArena::new();
        let x = a.alloc_str("ab").unwrap();
        let mark = a.used();
        let z = a.alloc_zeroed(4).unwrap();
        assert_eq!(a.get(z), &[0, 0, 0, 0]);
        a.get_mut(z).copy_from_slice(&[1, 2, 3, 4]);
        assert_eq!(a.get(z), &[1, 2, 3, 4]);
        assert_eq!(a.alloc_zeroed(3), Err(Full));
        assert_eq!(a.get_mut(ArenaRef::new(6, 4)), b"");
        a.truncate(mark);
        assert_eq!(a.used(), 2);
        assert_eq!(a.get(z), b"");
        a.truncate(100);
        assert_eq!(a.used(), 2);
        assert_eq!(a.get(x), b"ab");
        let again = a.alloc_zeroed(2).unwrap();
        assert_eq!(a.get(again), &[0, 0], "rewound bytes are zeroed again");
    }
}
