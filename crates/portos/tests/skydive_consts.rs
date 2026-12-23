//! No magic numbers in Skydive (wire Task 25). A value a person or a test may tune is a plugin
//! setting (`docs/reference/config.md`); a value the reference fixes is a `const` citing its spec row;
//! everything else is a named `const` next to its user. So the shipped source of every
//! `crates/portos-skydive*` crate, and of the droid's call path, has no bare numeric literal other
//! than 0, 1 or 2 outside:
//!
//! - a `const` or `static` item (the place a number gets its name);
//! - a `#[cfg(test)]` item, a `tests.rs` or `*_tests.rs` file or `tests/`;
//! - an explicit enum discriminant (`Hooks = 3,`), which names its number;
//! - the [`ALLOWED`] list below, each entry with its reason: values that are a format's own (a
//!   codec, a bitstream, a header layout), where a name per number would only repeat the spec.
//!   A mixed file lists its allowed values; only a pure table or format file allows any.
//!
//! Strings are not scanned: a tunable string (a URL, a path, a name) is a `const` or a setting by
//! review, while messages and reason ids stay inline.
//!
//! Every `crates/portos-skydive*` crate is found automatically, as in `skydive_size.rs`, and the
//! packages Skydive's Windows edges and sound devices moved to ([`MOVED_TO`]) are scanned with them.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

/// Any literal in the file.
const ANY: &[&str] = &["*"];

/// Literals allowed in one file, as `(file, literals, reason)`. A literal is written as its value
/// (`"16"`, `"0.5"`); hex and suffixed literals are compared by value.
const ALLOWED: &[(&str, &[&str], &str)] = &[
    // Whole files: tables and layouts that are a format's own, every number in them.
    ("portos-skydive-core/src/wire/base64.rs", ANY, "the base64 alphabet and 6-bit groups (RFC 4648)"),
    ("portos-skydive-core/src/wire/types/records.rs", ANY, "the archive's record tags and field widths: the numbers are the file format"),
    ("portos-skydive-media/src/nal.rs", ANY, "H.264 NAL and SPS syntax and the level table (ITU-T H.264 7.3, A.3)"),
    ("portos-skydive-audio/src/wav.rs", ANY, "the RIFF/WAVE header layout and PCM sample scales"),
    // Mixed files: only these values, each a format's own.
    (
        "portos-skydive-media/src/encode/bench.rs",
        &[
            "0.50",
            "0.90",
            "0.99",
            "2685821657736338717",
            "13",
            "7",
            "17",
            "240",
            "4",
            "18",
            "12",
            "9",
            "3",
            "32",
            "120",
            "128",
            "255",
            "256",
            "300",
            "8",
            "16",
            "500",
            "200",
            "10000000",
            "1000",
            "1000.0",
        ],
        "the owner-run, local-only encode bench (never shipped, not on a call path): percentile levels, a xorshift64 generator's \
         shifts and seed, the synthetic test picture's run, stripe and colour sizes, and unit conversions",
    ),
    (
        "portos-skydive-overlay/src/smooth.rs",
        &["3.0"],
        "the cubic Bézier and centripetal Catmull-Rom coefficients (Barry and Goldman; Yuksel et al. 2011)",
    ),
    ("portos-skydive-overlay/src/window/hover.rs", &["0.5"], "a pixel's centre is half a pixel in from its corner"),
    (
        "portos-skydive-core/src/wire/json/text.rs",
        &["4", "6", "8", "10", "12", "16", "55296", "56319", "56320", "65536"],
        "`\\uXXXX` escapes (4 hex digits, 6 and 12 bytes long) and UTF-16 surrogates (RFC 8259 7)",
    ),
    (
        "portos-skydive-core/src/wire/json/validate.rs",
        &["4", "5", "6", "16", "32", "55296", "56319", "56320", "57343"],
        "`\\uXXXX` escapes, control characters below 0x20 and UTF-16 surrogates (RFC 8259 7)",
    ),
    ("portos-skydive-core/src/wire/json/number.rs", &["10", "308", "1e308"], "decimal digits and the f64 exponent range (IEEE 754)"),
    (
        "portos-skydive-core/src/ids.rs",
        &[
            "4",
            "6",
            "8",
            "10",
            "15",
            "16",
            "17",
            "23",
            "26",
            "27",
            "30",
            "31",
            "63",
            "64",
            "128",
            "7640891576956012809",
            "10723151780598845931",
            "11400714819323198485",
            "13787848793156543929",
        ],
        "splitmix64 and xoroshiro128+ constants and shifts, and the UUID v4 layout: 16 bytes, version and variant bits, dashes after bytes 4, 6, 8, 10 (RFC 4122 4.4)",
    ),
    (
        "portos-skydive-core/src/sim/rng.rs",
        &["27", "30", "31", "64", "10723151780598845931", "11400714819323198485", "13787848793156543929"],
        "splitmix64's constants and shifts, and a 128-bit product's high half",
    ),
    (
        "portos-skydive-core/src/metrics.rs",
        &["3", "4", "5", "6", "7", "8", "9"],
        "metric slot indices, one arm per entry of the `*_NAMES` table beside them",
    ),
    (
        "portos-skydive-core/src/wire/history.rs",
        &["4", "8", "16", "20"],
        "the binary history frame's header offsets and field widths (spec 5.8)",
    ),
    ("skydive-sound/src/wasapi/mod.rs", &["4", "22", "32"], "WAVEFORMATEXTENSIBLE: 32-bit float samples of 4 bytes, `cbSize` 22 (mmreg.h)"),
    ("skydive-sound/src/wasapi/capture.rs", &["4"], "bytes per f32 sample"),
    ("skydive-sound/src/wasapi/render.rs", &["4"], "bytes per f32 sample"),
    (
        "portos-skydive-media/src/stime.rs",
        &["3", "6", "8", "16", "24", "31", "32", "40", "128", "255", "512", "4294967295"],
        "the STIME SEI layout (UUID, then three u64 at 16, 24, 32; 40 bytes), SEI type 6, emulation prevention (H.264 7.4.1), NTP 32.32 fixed point (RFC 5905)",
    ),
    (
        "portos-skydive-transport/src/synthetic.rs",
        &["3", "4", "5", "7", "8", "16", "31", "32", "40", "64", "66", "96", "128", "4294967295"],
        "the hand-built H.264 bitstream of the test still picture: SPS/slice syntax, 16-pixel macroblocks, start codes, emulation prevention (ITU-T H.264 7.3), NTP 32.32",
    ),
    (
        "portos-skydive-transport/src/signalling.rs",
        &["200", "201", "299", "400", "401", "500", "599"],
        "HTTP status codes and classes (RFC 9110 15)",
    ),
    ("portos-skydive-transport/src/error.rs", &["403", "429"], "HTTP status codes (RFC 9110 15.5.4, RFC 6585 4)"),
    (
        "portos-skydive-transport/src/str0m_transport.rs",
        &["16", "64", "95", "127", "128", "191"],
        "hex parsing and the RTP/RTCP demux ranges (RFC 7983)",
    ),
    (
        "portos-skydive-input/src/keymap.rs",
        &["4", "8", "16", "38", "186", "187", "188", "190", "191", "192", "219", "220", "221", "222"],
        "Win32 virtual-key codes (WinUser.h `VK_OEM_*`, `VK_UP`) and the reference's modifier bits",
    ),
    (
        "portos-skydive-input/src/classify.rs",
        &["4", "5", "6", "16", "17", "18", "255"],
        "Win32 virtual-key codes: mouse buttons, generic modifiers, 0xFF reserved (WinUser.h)",
    ),
    (
        "skydive-windows/src/hooks.rs",
        &["3", "4", "16"],
        "X buttons 1 and 2 (buttons 3 and 4) and `mouseData`'s high word (WinUser.h `MSLLHOOKSTRUCT`)",
    ),
    // The add-on's own desktop surface (part 2, E1), scanned since its package took the session's
    // Windows edges.
    (
        "skydive-windows/src/place.rs",
        &["3", "4", "33", "40", "44", "46", "60", "64", "91", "93", "111", "120", "144", "163", "165", "255"],
        "Win32 extended virtual keys (WinUser.h), a wheel notch of 120 (`WHEEL_DELTA`) rounded at half, the H.264 encoder's 64-pixel smallest side, and 3-byte RGB to 4-byte opaque RGBA",
    ),
    ("skydive-windows/src/desktop.rs", &["4"], "bytes per RGBA pixel"),
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Skydive packages outside the `portos-skydive*` names: the Windows desktop package and the sound
/// devices (platform plan P1 step 5), scanned with the Skydive crates.
const MOVED_TO: &[&str] = &["skydive-windows", "skydive-sound"];

/// The droid's call path, scanned with the Skydive crates.
const DROID: &[&str] = &[
    "crates/portos-agent/src/wifedive.rs",
    "crates/portos-agent/src/wifedive/run.rs",
    "crates/portos-agent/src/wifedive/watch.rs",
    "crates/portos-agent/src/wifedive/view.rs",
    "crates/portos-agent/src/plugin/call.rs",
    "crates/portos-agent/src/plugin/line.rs",
];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        // A `tests/` directory is test code (the doc above), as `src/wire/tests/` is under `src/wire/tests.rs`.
        if path.is_dir() && path.file_name().is_some_and(|n| n != "tests") {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs")
            && path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n != "tests.rs" && !n.ends_with("_tests.rs"))
        {
            out.push(path);
        }
    }
}

/// Every shipped Skydive source file and the droid's call path, relative to `crates/`.
fn scanned() -> Vec<(String, PathBuf)> {
    let crates = repo().join("crates");
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&crates).unwrap() {
        let dir = entry.unwrap().path();
        if dir.is_dir()
            && dir.file_name().is_some_and(|n| n.to_string_lossy().starts_with("portos-skydive") || MOVED_TO.iter().any(|m| n == *m))
        {
            rust_files(&dir.join("src"), &mut files);
        }
    }
    files.extend(DROID.iter().map(|f| repo().join(f)));
    let mut out: Vec<_> = files.into_iter().map(|p| (p.strip_prefix(&crates).unwrap().to_string_lossy().replace('\\', "/"), p)).collect();
    out.sort();
    out
}

/// `text` with comments, string and char literals blanked (newlines kept, so lines still count).
fn strip(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let blank = |out: &mut String, from: usize, to: usize| out.extend(text[from..to].chars().filter(|&c| c == '\n'));
    while i < b.len() {
        let word_before = i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
        let end = if text[i..].starts_with("//") {
            text[i..].find('\n').map_or(b.len(), |n| i + n)
        } else if text[i..].starts_with("/*") {
            text[i + 2..].find("*/").map_or(b.len(), |n| i + n + 4)
        } else if let Some((hashes, body)) = raw_open(text, i).filter(|_| !word_before) {
            let close = format!("\"{}", "#".repeat(hashes));
            text[body..].find(&close).map_or(b.len(), |n| body + n + close.len())
        } else if b[i] == b'"' || (!word_before && text[i..].starts_with("b\"")) {
            let mut j = i + if b[i] == b'b' { 2 } else { 1 };
            while j < b.len() && b[j] != b'"' {
                j += if b[j] == b'\\' { 2 } else { 1 };
            }
            j + 1
        } else if b[i] == b'\'' {
            // A char literal (`'a'`, `'\n'`, `'\u{1F}'`), not a lifetime.
            let close = if b.get(i + 1) == Some(&b'\\') { text[i + 2..].find('\'').map(|n| i + 3 + n) } else { char_end(text, i) };
            close.unwrap_or(i)
        } else {
            i
        };
        if end > i {
            blank(&mut out, i, end.min(b.len()));
            out.push(' ');
            i = end.min(b.len());
        } else {
            let c = text[i..].chars().next().unwrap();
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

/// A raw string opening at `i` (`r"`, `r#"`, `br"`): its `#` count and where its body starts.
fn raw_open(text: &str, i: usize) -> Option<(usize, usize)> {
    let rest = text[i..].strip_prefix('b').unwrap_or(&text[i..]).strip_prefix('r')?;
    let hashes = rest.bytes().take_while(|&c| c == b'#').count();
    rest[hashes..].starts_with('"').then(|| (hashes, text.len() - rest.len() + hashes + 1))
}

/// The end of the one-char literal opening at `i`, if it is one.
fn char_end(text: &str, i: usize) -> Option<usize> {
    let mut chars = text[i + 1..].char_indices();
    let (_, c) = chars.next()?;
    let (at, q) = chars.next()?;
    (c != '\'' && q == '\'').then_some(i + 1 + at + 1)
}

/// Replaces the bytes from `from` to the end of the item there with blanks, newlines kept: to the
/// `;` that ends it or the `}` that closes its first block, whichever comes first at depth 0.
fn blank_item(chars: &mut [char], from: usize) {
    let mut depth = 0usize;
    let mut i = from;
    while i < chars.len() {
        match chars[i] {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    break;
                }
            }
            ';' if depth == 0 => break,
            _ => {}
        }
        i += 1;
    }
    let last = i.min(chars.len() - 1);
    for c in &mut chars[from..=last] {
        if *c != '\n' {
            *c = ' ';
        }
    }
}

/// Replaces a `#[cfg(test)]` field from `from` with blanks: to the `,` that ends it, or up to the
/// `}` or `)` that closes its struct.
fn blank_field(chars: &mut [char], from: usize) {
    let mut depth = 0usize;
    let mut i = from;
    while i < chars.len() {
        match chars[i] {
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' | '>' if depth == 0 => break,
            ')' | ']' | '}' | '>' => depth -= 1,
            ',' if depth == 0 => {
                i += 1;
                break;
            }
            _ => {}
        }
        i += 1;
    }
    for c in &mut chars[from..i] {
        if *c != '\n' {
            *c = ' ';
        }
    }
}

/// Whether the attribute at `at` (`#[cfg(test)]`) is on a struct field (`name: Type,`): after it and
/// any more attributes, an optional `pub`, a name and a single `:`.
fn on_field(chars: &[char], at: usize) -> bool {
    let rest: String = chars[at..].iter().collect();
    let mut t = rest.as_str();
    while let Some(attr) = t.strip_prefix("#[") {
        t = attr.split_once(']').map_or("", |(_, r)| r).trim_start();
    }
    if let Some(r) = t.strip_prefix("pub") {
        t = r.trim_start();
        if t.starts_with('(') {
            t = t.split_once(')').map_or("", |(_, r)| r).trim_start();
        }
    }
    let name = t.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').count();
    let after = t[name..].trim_start();
    name > 0 && t.starts_with(|c: char| c.is_ascii_lowercase() || c == '_') && after.starts_with(':') && !after.starts_with("::")
}

/// Whether `line` opens a `const` or `static` item (not a `const fn`, nor a `const N: usize,`
/// generic parameter on a line of its own).
fn opens_const(line: &str) -> bool {
    let end = line.trim_end();
    if end.ends_with(',') || end.ends_with('>') {
        return false;
    }
    let mut t = line.trim_start();
    if let Some(rest) = t.strip_prefix("pub") {
        t = rest.trim_start();
        if t.starts_with('(') {
            t = t.split_once(')').map_or("", |(_, r)| r).trim_start();
        }
    }
    let Some(rest) = t.strip_prefix("const ").or_else(|| t.strip_prefix("static ")) else { return false };
    let rest = rest.trim_start();
    !rest.starts_with("fn ") && !rest.starts_with("unsafe ") && !rest.starts_with("extern ")
}

/// The scanned code: comments and literals blanked, `#[cfg(test)]` items and `const`/`static` items
/// removed.
fn code(text: &str) -> String {
    let mut chars: Vec<char> = strip(text).chars().collect();
    let joined: String = chars.iter().collect();
    let marks: Vec<usize> = joined.match_indices("#[cfg(test)]").map(|(at, _)| joined[..at].chars().count()).collect();
    for at in marks.into_iter().rev() {
        if on_field(&chars, at) {
            blank_field(&mut chars, at);
        } else {
            blank_item(&mut chars, at);
        }
    }
    let mut start = 0;
    let joined: String = chars.iter().collect();
    let mut opens = Vec::new();
    for line in joined.split('\n') {
        if opens_const(line) {
            opens.push(start);
        }
        start += line.chars().count() + 1;
    }
    for at in opens.into_iter().rev() {
        blank_item(&mut chars, at);
    }
    chars.into_iter().collect()
}

/// A numeric literal's value, `None` for 0, 1 and 2 (and their float forms).
fn value(lit: &str) -> Option<String> {
    let mut s = lit.replace('_', "");
    let radix = s.starts_with("0x") || s.starts_with("0b");
    for suffix in ["u128", "usize", "u64", "u32", "u16", "u8", "i128", "isize", "i64", "i32", "i16", "i8", "f64", "f32"] {
        // `f32` and `f64` are hex digits, never a hex literal's suffix.
        if !(radix && suffix.starts_with('f')) && s.len() > suffix.len() && s.ends_with(suffix) {
            s.truncate(s.len() - suffix.len());
            break;
        }
    }
    let int = if let Some(h) = s.strip_prefix("0x") {
        u128::from_str_radix(h, 16).ok()
    } else if let Some(b) = s.strip_prefix("0b") {
        u128::from_str_radix(b, 2).ok()
    } else {
        s.parse::<u128>().ok()
    };
    match int {
        Some(0..=2) => None,
        Some(n) => Some(n.to_string()),
        None => match s.parse::<f64>() {
            Ok(f) if [0.0, 1.0, 2.0].iter().any(|w: &f64| w.to_bits() == f.to_bits()) => None,
            _ => Some(s),
        },
    }
}

/// Whether `line` is an explicit enum discriminant: `Name = 3,`.
fn is_discriminant(line: &str) -> bool {
    let t = line.trim().trim_end_matches(',');
    t.split_once(" = ").is_some_and(|(name, v)| {
        name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && v.chars().all(|c| c.is_ascii_hexdigit() || c == '_' || c == 'x')
    })
}

/// Brace depth bookkeeping for [`literals`]: whether a line is directly in an `enum` body.
#[derive(Default)]
struct Enums {
    depth: usize,
    /// An `enum` was named and its `{` is still to come.
    pending: bool,
    /// The depths of the enum bodies open now.
    bodies: Vec<usize>,
}

impl Enums {
    fn in_body(&self) -> bool {
        self.bodies.last() == Some(&self.depth)
    }

    fn after(&mut self, line: &str) {
        let words: Vec<&str> = line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).collect();
        if words.contains(&"enum") {
            self.pending = true;
        }
        for c in line.chars() {
            match c {
                '{' => {
                    self.depth += 1;
                    if std::mem::take(&mut self.pending) {
                        self.bodies.push(self.depth);
                    }
                }
                '}' => {
                    if self.bodies.last() == Some(&self.depth) {
                        self.bodies.pop();
                    }
                    self.depth = self.depth.saturating_sub(1);
                }
                ';' => self.pending = false,
                _ => {}
            }
        }
    }
}

/// The bare literals of `text` other than 0, 1 and 2: `(line, value)`.
fn literals(text: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    let mut enums = Enums::default();
    for (n, line) in code(text).lines().enumerate() {
        let discriminant = enums.in_body() && is_discriminant(line);
        enums.after(line);
        if discriminant {
            continue;
        }
        let b = line.as_bytes();
        let mut i = 0;
        while i < b.len() {
            // Not part of a name (`u8`), nor a field (`x.0`); a range's end (`0..4`) is a literal.
            let field = i > 0 && b[i - 1] == b'.' && (i < 2 || b[i - 2] != b'.');
            let starts = b[i].is_ascii_digit() && !field && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_'));
            if !starts {
                i += 1;
                continue;
            }
            let mut j = i;
            while j < b.len()
                && (b[j].is_ascii_alphanumeric() || b[j] == b'_' || (b[j] == b'.' && b.get(j + 1).is_some_and(u8::is_ascii_digit)))
            {
                // `1e9`, `1e-3`
                j += 1;
                if (b[j - 1] == b'e' || b[j - 1] == b'E') && !line[i..j].starts_with("0x") && matches!(b.get(j), Some(b'-' | b'+')) {
                    j += 1;
                }
            }
            if let Some(v) = value(&line[i..j]) {
                found.push((n + 1, v));
            }
            i = j;
        }
    }
    found
}

#[test]
fn the_scanner_finds_bare_literals_only() {
    let text = "//! 99 in a doc\nconst A: u64 = 30;\npub(crate) const B: [u8; 3] = [\n    4, 5,\n];\nfn f() -> u64 {\n    let s = \"77\";\n    let c = '9';\n    x.0 + 1 + 2 + 0.5 + 2.0 + 0x10 + 3u32 + 1_000 + 1e9 + v[0..4]\n}\nenum E {\n    Hooks = 3,\n}\nconst fn g() -> u8 { 41 }\nfn h<'a>(v: &'a [u8; 8]) {}\n#[cfg(test)]\nmod tests {\n    fn t() { 42 }\n}\nfn after() { 43 }\nstruct S<\n    const N: usize,\n> {\n    a: [u8; 44],\n    #[cfg(test)]\n    b: Ring<u8, 45>,\n    c: u8,\n}\nfn i() { Upper = 300 }\nenum F {\n    Upper = 301,\n}\nfn j() { 0x10_u32 + 0x2f32 }\n";
    let got: Vec<(usize, String)> = literals(text);
    let want: Vec<(usize, String)> = [
        (9, "0.5"),
        (9, "16"),
        (9, "3"),
        (9, "1000"),
        (9, "1e9"),
        (9, "4"),
        (14, "41"),
        (15, "8"),
        (20, "43"),
        (24, "44"),
        (29, "300"),
        (33, "16"),
        (33, "12082"),
    ]
    .iter()
    .map(|(l, v)| (*l, (*v).to_owned()))
    .collect();
    assert_eq!(got, want);
}

#[test]
fn values_compare_by_value() {
    assert_eq!(value("0x1F"), Some("31".into()));
    assert_eq!(value("16u32"), Some("16".into()));
    assert_eq!(value("1_000"), Some("1000".into()));
    assert_eq!(value("2.0"), None);
    assert_eq!(value("0b10"), None);
    assert_eq!(value("24.0"), Some("24.0".into()));
    assert_eq!(value("0x1F_u8"), Some("31".into()), "a hex literal's suffix");
    assert_eq!(value("0x1f32"), Some("7986".into()), "f32 is hex digits, not a suffix");
}

#[test]
fn skydive_has_no_magic_numbers() {
    let files = scanned();
    assert!(files.len() > 100, "found only {} files", files.len());
    for (file, _, reason) in ALLOWED {
        assert!(files.iter().any(|(f, _)| f == file), "the allow-list names {file}, which is not scanned");
        assert!(!reason.is_empty(), "{file}: an allow-list entry needs its reason");
    }
    let mut breaches = Vec::new();
    for (rel, path) in &files {
        let allowed = ALLOWED.iter().find(|(f, _, _)| f == rel).map_or(&[][..], |(_, l, _)| *l);
        if allowed == ANY {
            continue;
        }
        for (line, v) in literals(&std::fs::read_to_string(path).unwrap()) {
            if !allowed.contains(&v.as_str()) {
                breaches.push(format!("{rel}:{line}: {v}"));
            }
        }
    }
    assert!(
        breaches.is_empty(),
        "{} bare numeric literals: name each in a `const` with its source, make it a setting, or allow-list it with a reason:\n{}",
        breaches.len(),
        breaches.join("\n")
    );
}
