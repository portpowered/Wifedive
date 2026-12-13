//! A caption line's language and segments, and the line caps. Upstream these
//! are `echo_screen_contract::caption` (portos-echo's screen contract, with
//! serde and JSON Schema derives); here they are plain types, so the crate has
//! no dependencies. The names and caps are the same.

/// The most text one line carries, in UTF-8 bytes; a sender splits longer sentences.
pub const MAX_LINE_BYTES: usize = 512;
/// The most segments one line carries.
pub const MAX_LINE_SEGMENTS: usize = 128;

/// Plain text, or text with its reading drawn above it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptionSegment {
    Text { text: String },
    Ruby { text: String, reading: String },
}

impl CaptionSegment {
    /// The segment's own text, without its reading.
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::Text { text } | Self::Ruby { text, .. } => text,
        }
    }

    /// The reading drawn above the text, if any.
    #[must_use]
    pub fn reading(&self) -> Option<&str> {
        match self {
            Self::Text { .. } => None,
            Self::Ruby { reading, .. } => Some(reading),
        }
    }
}

/// The line's language, so a page picks the right glyph forms for unified Han
/// characters. `Und` is any other text, which gets no readings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionLang {
    Und,
    Ja,
    ZhHans,
    ZhHant,
    Ko,
}

impl CaptionLang {
    /// The BCP 47 tag, as an HTML `lang` attribute takes it.
    #[must_use]
    pub fn tag(self) -> &'static str {
        match self {
            Self::Und => "und",
            Self::Ja => "ja",
            Self::ZhHans => "zh-Hans",
            Self::ZhHant => "zh-Hant",
            Self::Ko => "ko",
        }
    }
}

/// Whether a line is within the caps.
#[must_use]
pub fn fits(segments: &[CaptionSegment]) -> bool {
    segments.len() <= MAX_LINE_SEGMENTS && segments.iter().map(|segment| segment.text().len()).sum::<usize>() <= MAX_LINE_BYTES
}

#[cfg(test)]
mod tests {
    use super::{CaptionLang, CaptionSegment, MAX_LINE_BYTES, MAX_LINE_SEGMENTS, fits};

    #[test]
    fn caps_and_tags() {
        let byte = |n: usize| CaptionSegment::Text { text: "a".repeat(n) };
        assert!(fits(&[byte(MAX_LINE_BYTES)]));
        assert!(!fits(&[byte(MAX_LINE_BYTES - 1), byte(2)]));
        assert!(fits(&vec![byte(1); MAX_LINE_SEGMENTS]));
        assert!(!fits(&vec![byte(1); MAX_LINE_SEGMENTS + 1]));
        assert_eq!(CaptionLang::ZhHant.tag(), "zh-Hant");
        let ruby = CaptionSegment::Ruby { text: "家".into(), reading: "いえ".into() };
        assert_eq!((ruby.text(), ruby.reading()), ("家", Some("いえ")));
        assert_eq!(byte(1).reading(), None);
    }
}
