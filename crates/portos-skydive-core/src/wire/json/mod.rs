//! A borrowing JSON reader that never allocates (spec 3.4).
//!
//! [`Val::parse`] validates the whole text once, as strictly as `serde_json::from_str::<Value>`
//! (the codec's reader until core Task 11; [`validate`]), and then every lookup walks the
//! validated bytes in place: a [`Val`] is a byte range of the text, an object member is found by
//! its unescaped key (the last duplicate wins, as in `serde_json`'s map), and a string is a
//! [`JStr`] that borrows the text. Only a string that has escapes is ever copied, once, by the
//! caller's choice: into a small stack buffer for an id or a type name, or into the decode arena
//! for text that is kept ([`text`]).
//!
//! Numbers keep `serde_json`'s meaning: [`Val::as_u64`] is a plain non-negative integer that fits,
//! and [`Val::as_f64`] reads it by `serde_json`'s own float rule ([`number`], which the validator
//! also uses for range), so every value is bit for bit what `Value::as_f64` gave.

mod number;
pub(super) mod text;
mod validate;

pub(super) use text::JStr;

/// Skips JSON whitespace (the four bytes `serde_json` skips) from `i`.
pub(super) fn ws(b: &[u8], mut i: usize) -> usize {
    while matches!(b.get(i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        i = i.saturating_add(1);
    }
    i
}

/// `b[i]` is `"` of a validated string; returns the index after the closing quote.
fn skip_string(b: &[u8], i: usize) -> Option<usize> {
    let mut j = i.checked_add(1)?;
    loop {
        match *b.get(j)? {
            b'\\' => j = j.checked_add(2)?,
            b'"' => return j.checked_add(1),
            _ => j = j.checked_add(1)?,
        }
    }
}

/// Returns the index after the validated value starting at `i`.
fn skip_value(b: &[u8], i: usize) -> Option<usize> {
    match *b.get(i)? {
        b'"' => skip_string(b, i),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut j = i;
            loop {
                match *b.get(j)? {
                    b'"' => {
                        j = skip_string(b, j)?;
                        continue;
                    }
                    b'{' | b'[' => depth = depth.checked_add(1)?,
                    b'}' | b']' => {
                        depth = depth.checked_sub(1)?;
                        if depth == 0 {
                            return j.checked_add(1);
                        }
                    }
                    _ => {}
                }
                j = j.checked_add(1)?;
            }
        }
        _ => {
            let mut j = i;
            while let Some(c) = b.get(j) {
                if matches!(c, b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r') {
                    break;
                }
                j = j.saturating_add(1);
            }
            (j > i).then_some(j)
        }
    }
}

/// Not JSON as `serde_json` reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct NotJson;

/// One value of a validated text: its byte range.
#[derive(Debug, Clone, Copy)]
pub(super) struct Val<'a> {
    text: &'a str,
    start: usize,
    end: usize,
}

impl<'a> Val<'a> {
    const EMPTY: Self = Self { text: "", start: 0, end: 0 };

    /// The value `text` holds, after checking that all of it is one JSON value.
    ///
    /// # Errors
    /// [`NotJson`] where `serde_json` would fail.
    pub(super) fn parse(text: &'a str) -> Result<Self, NotJson> {
        validate::validate(text.as_bytes())?;
        let start = ws(text.as_bytes(), 0);
        let end = text.trim_end_matches([' ', '\t', '\n', '\r']).len();
        Ok(Self { text, start, end })
    }

    /// The byte range of the value in the text.
    pub(super) const fn span(self) -> (usize, usize) {
        (self.start, self.end)
    }

    fn bytes(self) -> &'a [u8] {
        self.text.as_bytes().get(self.start..self.end).unwrap_or_default()
    }

    fn first(self) -> Option<u8> {
        self.bytes().first().copied()
    }

    pub(super) fn is_null(self) -> bool {
        self.bytes() == b"null"
    }

    /// Itself when it is an object.
    pub(super) fn as_object(self) -> Option<Self> {
        (self.first() == Some(b'{')).then_some(self)
    }

    /// Its members, found in one pass, when it is an object.
    pub(super) fn object(self) -> Option<Fields<'a>> {
        self.as_object().map(Fields::new)
    }

    /// Itself when it is an array.
    pub(super) fn as_array(self) -> Option<Self> {
        (self.first() == Some(b'[')).then_some(self)
    }

    /// The string, still escaped as written, when it is one.
    pub(super) fn as_str(self) -> Option<JStr<'a>> {
        if self.first() != Some(b'"') {
            return None;
        }
        let inner = self.text.get(self.start.checked_add(1)?..self.end.checked_sub(1)?)?;
        Some(JStr::new(inner))
    }

    /// `true` or `false`, when it is one.
    pub(super) fn as_bool(self) -> Option<bool> {
        match self.bytes() {
            b"true" => Some(true),
            b"false" => Some(false),
            _ => None,
        }
    }

    /// A non-negative integer that fits in `u64`, written without fraction or exponent, as
    /// `serde_json`'s `Value::as_u64`.
    pub(super) fn as_u64(self) -> Option<u64> {
        let b = self.bytes();
        if b.is_empty() || !b.iter().all(u8::is_ascii_digit) {
            return None;
        }
        core::str::from_utf8(b).ok()?.parse().ok()
    }

    /// An integer that fits in `i64`, written without fraction or exponent, as `serde_json`'s
    /// `Value::as_i64`.
    pub(super) fn as_i64(self) -> Option<i64> {
        let b = self.bytes();
        let digits = b.strip_prefix(b"-").unwrap_or(b);
        if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        core::str::from_utf8(b).ok()?.parse().ok()
    }

    /// Any number, read by `serde_json`'s rule (so the value is exactly `Value::as_f64`'s, and the
    /// validator has already refused any number this would not read).
    pub(super) fn as_f64(self) -> Option<f64> {
        if !matches!(self.first(), Some(b'-' | b'0'..=b'9')) {
            return None;
        }
        number::read_f64(self.bytes())
    }

    /// The value of `key` when this is an object that has it, `null` included; the last of
    /// duplicate keys wins.
    pub(super) fn get(self, key: &str) -> Option<Self> {
        self.members().filter(|(k, _)| k.eq_str(key)).last().map(|(_, v)| v)
    }

    /// As [`Self::get`], treating `null` as absent.
    pub(super) fn field(self, key: &str) -> Option<Self> {
        self.get(key).filter(|v| !v.is_null())
    }

    /// The members, in order, when this is an object (none otherwise).
    pub(super) fn members(self) -> Members<'a> {
        Members { text: self.text, at: self.as_object().map(|o| o.start.saturating_add(1)), end: self.end }
    }

    /// The elements, in order, when this is an array (none otherwise).
    pub(super) fn items(self) -> Items<'a> {
        Items { text: self.text, at: self.as_array().map(|a| a.start.saturating_add(1)), end: self.end }
    }
}

/// Members an object's [`Fields`] keep; an object with more is searched in place.
const FIELDS: usize = 16;

/// An object with its members found once, so that reading several fields walks it once.
#[derive(Debug)]
pub(super) struct Fields<'a> {
    obj: Val<'a>,
    /// Members found, or `None` when the object has more than [`FIELDS`].
    len: Option<usize>,
    members: [(JStr<'a>, Val<'a>); FIELDS],
}

impl<'a> Fields<'a> {
    fn new(obj: Val<'a>) -> Self {
        let mut f = Self { obj, len: Some(0), members: [(JStr::EMPTY, Val::EMPTY); FIELDS] };
        for (i, m) in obj.members().enumerate() {
            let Some(slot) = f.members.get_mut(i) else {
                f.len = None;
                break;
            };
            *slot = m;
            f.len = i.checked_add(1);
        }
        f
    }

    /// The object's byte range in the text.
    pub(super) const fn span(&self) -> (usize, usize) {
        self.obj.span()
    }

    /// Whether every member's key is one of `keys` (`null` members included).
    pub(super) fn only(&self, keys: &[&str]) -> bool {
        self.obj.members().all(|(k, _)| keys.iter().any(|w| k.eq_str(w)))
    }

    /// As [`Val::get`]: the value of `key`, the last duplicate winning, `null` kept (a member that
    /// is there but `null` is not an absent one).
    pub(super) fn get(&self, key: &str) -> Option<Val<'a>> {
        let Some(len) = self.len else { return self.obj.get(key) };
        let found = self.members.get(..len)?.iter().rev().find(|(k, _)| k.eq_str(key));
        found.map(|(_, v)| *v)
    }

    /// As [`Val::field`]: the value of `key`, the last duplicate winning, `null` as absent.
    pub(super) fn field(&self, key: &str) -> Option<Val<'a>> {
        let Some(len) = self.len else { return self.obj.field(key) };
        let found = self.members.get(..len)?.iter().rev().find(|(k, _)| k.eq_str(key));
        found.map(|(_, v)| *v).filter(|v| !v.is_null())
    }
}

/// The members of an object.
pub(super) struct Members<'a> {
    text: &'a str,
    /// Just after the `{` or a `,`; `None` once done.
    at: Option<usize>,
    end: usize,
}

impl<'a> Iterator for Members<'a> {
    type Item = (JStr<'a>, Val<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        let b = self.text.as_bytes();
        let i = ws(b, self.at.take()?);
        if i >= self.end || *b.get(i)? != b'"' {
            return None;
        }
        let kend = skip_string(b, i)?;
        let key = JStr::new(self.text.get(i.checked_add(1)?..kend.checked_sub(1)?)?);
        let colon = ws(b, kend);
        let vstart = ws(b, colon.checked_add(1)?);
        let vend = skip_value(b, vstart)?;
        let after = ws(b, vend);
        if b.get(after) == Some(&b',') {
            self.at = after.checked_add(1);
        }
        Some((key, Val { text: self.text, start: vstart, end: vend }))
    }
}

/// The elements of an array.
pub(super) struct Items<'a> {
    text: &'a str,
    at: Option<usize>,
    end: usize,
}

impl<'a> Iterator for Items<'a> {
    type Item = Val<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let b = self.text.as_bytes();
        let i = ws(b, self.at.take()?);
        if i >= self.end || *b.get(i)? == b']' {
            return None;
        }
        let vend = skip_value(b, i)?;
        let after = ws(b, vend);
        if b.get(after) == Some(&b',') {
            self.at = after.checked_add(1);
        }
        Some(Val { text: self.text, start: i, end: vend })
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::float_cmp)]
mod tests;
