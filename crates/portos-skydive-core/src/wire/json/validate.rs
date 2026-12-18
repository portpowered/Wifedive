//! Whole-text validation, as strict as `serde_json::from_str::<Value>`, with no allocation: one
//! pass, the open containers on a fixed stack.
//!
//! What `serde_json` refuses, this refuses: anything but one value and whitespace; trailing
//! commas; a control character or an unknown escape in a string; a lone or unpaired UTF-16
//! surrogate in a `\u` escape; a number with a leading zero, a bare sign or point or exponent, or
//! out of `f64`'s range; and more than 127 open containers (its recursion limit).

use super::number::read_f64;
use super::{NotJson, ws};

/// `serde_json`'s recursion limit: the 128th open container is refused.
const DEPTH_MAX: usize = 127;

/// The open containers: `true` for an object.
struct Stack {
    open: [bool; DEPTH_MAX],
    len: usize,
}

impl Stack {
    fn push(&mut self, object: bool) -> Result<(), NotJson> {
        *self.open.get_mut(self.len).ok_or(NotJson)? = object;
        self.len = self.len.checked_add(1).ok_or(NotJson)?;
        Ok(())
    }

    fn top(&self) -> Option<bool> {
        self.open.get(self.len.checked_sub(1)?).copied()
    }

    const fn pop(&mut self) {
        self.len = self.len.saturating_sub(1);
    }
}

fn at(b: &[u8], i: usize) -> Result<u8, NotJson> {
    b.get(i).copied().ok_or(NotJson)
}

fn next(i: usize) -> Result<usize, NotJson> {
    i.checked_add(1).ok_or(NotJson)
}

/// Checks that `b` (UTF-8) is exactly one JSON value, with whitespace around it.
pub(super) fn validate(b: &[u8]) -> Result<(), NotJson> {
    let mut stack = Stack { open: [false; DEPTH_MAX], len: 0 };
    let mut i = ws(b, 0);
    loop {
        // A value starts at `i`.
        i = match at(b, i)? {
            b'{' => {
                stack.push(true)?;
                let j = ws(b, next(i)?);
                if at(b, j)? == b'}' {
                    stack.pop();
                    next(j)?
                } else {
                    i = member_value(b, j)?;
                    continue;
                }
            }
            b'[' => {
                stack.push(false)?;
                let j = ws(b, next(i)?);
                if at(b, j)? == b']' {
                    stack.pop();
                    next(j)?
                } else {
                    i = j;
                    continue;
                }
            }
            b'"' => string(b, i)?,
            b't' => literal(b, i, b"true")?,
            b'f' => literal(b, i, b"false")?,
            b'n' => literal(b, i, b"null")?,
            b'-' | b'0'..=b'9' => number(b, i)?,
            _ => return Err(NotJson),
        };
        // After a value: close containers until one goes on, or the text ends.
        loop {
            i = ws(b, i);
            match stack.top() {
                None => return if i == b.len() { Ok(()) } else { Err(NotJson) },
                Some(object) => match (at(b, i)?, object) {
                    (b',', true) => {
                        i = member_value(b, ws(b, next(i)?))?;
                        break;
                    }
                    (b',', false) => {
                        i = ws(b, next(i)?);
                        break;
                    }
                    (b'}', true) | (b']', false) => {
                        stack.pop();
                        i = next(i)?;
                    }
                    _ => return Err(NotJson),
                },
            }
        }
    }
}

/// A member's key and colon at `i`; returns where its value starts.
fn member_value(b: &[u8], i: usize) -> Result<usize, NotJson> {
    if at(b, i)? != b'"' {
        return Err(NotJson);
    }
    let j = ws(b, string(b, i)?);
    if at(b, j)? != b':' {
        return Err(NotJson);
    }
    Ok(ws(b, next(j)?))
}

fn literal(b: &[u8], i: usize, word: &[u8]) -> Result<usize, NotJson> {
    let end = i.checked_add(word.len()).ok_or(NotJson)?;
    if b.get(i..end) == Some(word) { Ok(end) } else { Err(NotJson) }
}

fn hex4(b: &[u8], i: usize) -> Result<u32, NotJson> {
    let digits = b.get(i..i.checked_add(4).ok_or(NotJson)?).ok_or(NotJson)?;
    let s = core::str::from_utf8(digits).map_err(|_| NotJson)?;
    if !digits.iter().all(u8::is_ascii_hexdigit) {
        return Err(NotJson);
    }
    u32::from_str_radix(s, 16).map_err(|_| NotJson)
}

/// The string whose `"` is at `i`; returns the index after its closing quote.
fn string(b: &[u8], i: usize) -> Result<usize, NotJson> {
    let mut j = next(i)?;
    loop {
        match at(b, j)? {
            b'"' => return next(j),
            b'\\' => j = escape(b, next(j)?)?,
            c if c < 0x20 => return Err(NotJson),
            _ => j = next(j)?,
        }
    }
}

/// The escape whose letter is at `i` (after the backslash); returns the index after it.
fn escape(b: &[u8], i: usize) -> Result<usize, NotJson> {
    match at(b, i)? {
        b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => next(i),
        b'u' => {
            let n = hex4(b, next(i)?)?;
            let after = i.checked_add(5).ok_or(NotJson)?;
            match n {
                0xDC00..=0xDFFF => Err(NotJson),
                0xD800..=0xDBFF => {
                    // A leading surrogate must be followed by `\u` and a trailing one.
                    if b.get(after..after.checked_add(2).ok_or(NotJson)?) != Some(b"\\u") {
                        return Err(NotJson);
                    }
                    let low = hex4(b, after.checked_add(2).ok_or(NotJson)?)?;
                    if !(0xDC00..=0xDFFF).contains(&low) {
                        return Err(NotJson);
                    }
                    after.checked_add(6).ok_or(NotJson)
                }
                _ => Ok(after),
            }
        }
        _ => Err(NotJson),
    }
}

fn digits(b: &[u8], mut i: usize) -> usize {
    while b.get(i).is_some_and(u8::is_ascii_digit) {
        i = i.saturating_add(1);
    }
    i
}

/// The number at `i`; returns the index after it.
fn number(b: &[u8], i: usize) -> Result<usize, NotJson> {
    let mut j = i;
    if at(b, j)? == b'-' {
        j = next(j)?;
    }
    match at(b, j)? {
        b'0' => j = next(j)?,
        b'1'..=b'9' => j = digits(b, j),
        _ => return Err(NotJson),
    }
    // `serde_json` refuses a digit after a leading zero ("01").
    if b.get(j).is_some_and(u8::is_ascii_digit) {
        return Err(NotJson);
    }
    if b.get(j) == Some(&b'.') {
        let k = digits(b, next(j)?);
        if k == next(j)? {
            return Err(NotJson);
        }
        j = k;
    }
    if matches!(b.get(j), Some(b'e' | b'E')) {
        j = next(j)?;
        if matches!(b.get(j), Some(b'+' | b'-')) {
            j = next(j)?;
        }
        let k = digits(b, j);
        if k == j {
            return Err(NotJson);
        }
        j = k;
    }
    // Out of `f64`'s range is an error in `serde_json`, not infinity, by its own rule (`number.rs`).
    read_f64(b.get(i..j).ok_or(NotJson)?).map(|_| j).ok_or(NotJson)
}
