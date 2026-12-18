//! Strings of a validated text: borrowed as written, unescaped only on demand and never onto the
//! heap.

use core::fmt::Write as _;

use crate::bounded::{ArenaRef, BumpArena, Full};
use crate::ids::{IdStr, IdTooLong};

/// The longest id or type name kept (`IdStr`'s capacity).
pub(in crate::wire) const SHORT: usize = 64;

/// A JSON string's contents between the quotes, escapes as written.
#[derive(Debug, Clone, Copy)]
pub(in crate::wire) struct JStr<'a> {
    raw: &'a str,
    escaped: bool,
}

impl<'a> JStr<'a> {
    pub(super) const EMPTY: Self = Self { raw: "", escaped: false };

    pub(super) fn new(raw: &'a str) -> Self {
        Self { raw, escaped: raw.as_bytes().contains(&b'\\') }
    }

    /// The text itself, when it has no escapes (borrowed, nothing copied).
    pub(in crate::wire) const fn plain(self) -> Option<&'a str> {
        if self.escaped { None } else { Some(self.raw) }
    }

    /// The bytes as written, escapes included.
    pub(in crate::wire) const fn raw(self) -> &'a [u8] {
        self.raw.as_bytes()
    }

    /// The unescaped characters.
    pub(in crate::wire) fn chars(self) -> Chars<'a> {
        Chars { rest: self.raw }
    }

    /// Whether the unescaped string is `s`.
    pub(in crate::wire) fn eq_str(self, s: &str) -> bool {
        match self.plain() {
            Some(p) => p == s,
            None => self.chars().eq(s.chars()),
        }
    }

    /// The unescaped string as an id.
    ///
    /// # Errors
    /// [`IdTooLong`] over 64 bytes.
    pub(in crate::wire) fn id(self) -> Result<IdStr, IdTooLong> {
        if let Some(p) = self.plain() {
            return IdStr::new(p);
        }
        let mut buf = [0u8; SHORT];
        let mut w = crate::bounded::SliceWriter::new(&mut buf);
        for c in self.chars() {
            w.write_char(c).map_err(|_| IdTooLong)?;
        }
        IdStr::new(core::str::from_utf8(w.as_bytes()).map_err(|_| IdTooLong)?)
    }

    /// The unescaped string, or its first 64 bytes cut on a character boundary when it has escapes
    /// (as `IdStr::new_truncated` cuts): enough to match a type name, all of which are shorter, and
    /// to name an unknown one. Escapes are written into `buf`.
    pub(in crate::wire) fn short(self, buf: &'a mut [u8; SHORT]) -> &'a str {
        if let Some(p) = self.plain() {
            return p;
        }
        let mut w = crate::bounded::SliceWriter::new(buf.as_mut_slice());
        for c in self.chars() {
            if w.write_char(c).is_err() {
                break;
            }
        }
        let n = w.written();
        let buf: &'a [u8] = buf;
        buf.get(..n).and_then(|b| core::str::from_utf8(b).ok()).unwrap_or_default()
    }

    /// Copies the unescaped string into `arena`, in one allocation.
    ///
    /// # Errors
    /// [`Full`] when it does not fit; nothing is allocated then.
    pub(in crate::wire) fn alloc<const N: usize>(self, arena: &mut BumpArena<N>) -> Result<ArenaRef, Full> {
        if let Some(p) = self.plain() {
            return arena.alloc_str(p);
        }
        arena.append_with(|_, w| self.chars().try_for_each(|c| w.write_char(c)))
    }
}

/// The unescaped characters of a validated string.
pub(in crate::wire) struct Chars<'a> {
    rest: &'a str,
}

fn hex4(s: &str, at: usize) -> Option<u32> {
    u32::from_str_radix(s.get(at..at.checked_add(4)?)?, 16).ok()
}

impl Iterator for Chars<'_> {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        let c = self.rest.chars().next()?;
        if c != '\\' {
            self.rest = self.rest.get(c.len_utf8()..)?;
            return Some(c);
        }
        let (c, used) = match self.rest.as_bytes().get(1)? {
            b'"' => ('"', 2),
            b'\\' => ('\\', 2),
            b'/' => ('/', 2),
            b'b' => ('\u{8}', 2),
            b'f' => ('\u{c}', 2),
            b'n' => ('\n', 2),
            b'r' => ('\r', 2),
            b't' => ('\t', 2),
            b'u' => {
                let n = hex4(self.rest, 2)?;
                if (0xD800..=0xDBFF).contains(&n) {
                    // Validated: a trailing surrogate's `\uXXXX` follows.
                    let low = hex4(self.rest, 8)?;
                    let code = 0x1_0000u32.checked_add((n.checked_sub(0xD800)? << 10) | low.checked_sub(0xDC00)?)?;
                    (char::from_u32(code)?, 12)
                } else {
                    (char::from_u32(n)?, 6)
                }
            }
            _ => return None,
        };
        self.rest = self.rest.get(used..)?;
        Some(c)
    }
}
