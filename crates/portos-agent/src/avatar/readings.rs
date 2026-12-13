//! `POST /v1/readings`: a subtitle line's readings, for the page to draw as
//! ruby above the text (`captions.js`): hiragana over Japanese kanji, pinyin
//! with tone marks over Chinese hanzi, Revised Romanization over Korean words.
//! Kana, Latin text, digits and punctuation get none. The dictionaries are
//! compiled in ([`portos_ruby`], vendored from portos-echo's `echo-ruby`), so
//! nothing leaves the computer.

use portos_ruby::caption::CaptionSegment;
use portos_ruby::{Annotator, Builtin};
use serde::Serialize;

/// The longest line the page asks about, in UTF-8 bytes. A subtitle line is
/// at most 84 characters (`captions.js`), so 336 bytes at most; anything
/// longer is refused (413) rather than annotated.
pub const MAX_TEXT: usize = 2048;

/// One line: its language (a BCP 47 tag for the page's `lang` attribute)
/// and its segments, whose texts joined are the line, unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Line {
    pub lang: &'static str,
    pub segments: Vec<Segment>,
}

/// Plain text, or text with its reading drawn above it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Segment {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reading: Option<String>,
}

/// The readings of `text`. Never fails: text the dictionaries do not cover
/// (or a line past the annotator's caps) is one plain segment.
#[must_use]
pub fn line(text: &str) -> Line {
    let (lang, segments) = Builtin.annotate(text);
    let segments = segments
        .into_iter()
        .map(|segment| match segment {
            CaptionSegment::Text { text } => Segment { text, reading: None },
            CaptionSegment::Ruby { text, reading } => Segment { text, reading: Some(reading) },
        })
        .collect();
    Line { lang: lang.tag(), segments }
}

#[cfg(test)]
mod tests {
    use super::{Line, Segment, line};

    fn ruby(text: &str, reading: &str) -> Segment {
        Segment { text: text.into(), reading: Some(reading.into()) }
    }

    fn plain(text: &str) -> Segment {
        Segment { text: text.into(), reading: None }
    }

    // The sentences are Echo's golden caption lines (echo-ruby's
    // tests/golden.json).
    #[test]
    fn japanese_has_furigana_over_kanji_only() {
        assert_eq!(
            line("今日は家で寿司を食べます"),
            Line {
                lang: "ja",
                segments: vec![
                    ruby("今日", "きょう"),
                    plain("は"),
                    ruby("家", "いえ"),
                    plain("で"),
                    ruby("寿司", "すし"),
                    plain("を"),
                    ruby("食", "た"),
                    plain("べます"),
                ],
            }
        );
        // Katakana, digits and Latin text stay bare.
        assert_eq!(line("東京タワーは333メートルです。").segments, [ruby("東京", "とうきょう"), plain("タワーは333メートルです。")]);
    }

    #[test]
    fn chinese_has_pinyin_with_tone_marks_over_each_hanzi() {
        let zh = line("我要去银行，然后走路回家");
        assert_eq!(zh.lang, "zh-Hans");
        assert_eq!(&zh.segments[3..6], [ruby("银", "yín"), ruby("行", "háng"), plain("，")]);
        assert_eq!(line("行走").segments, [ruby("行", "xíng"), ruby("走", "zǒu")]);
        assert_eq!(line("我要去銀行").lang, "zh-Hant");
        assert_eq!(line("我爱Rust！").segments, [ruby("我", "wǒ"), ruby("爱", "ài"), plain("Rust！")]);
    }

    #[test]
    fn korean_has_romanization_over_each_word() {
        assert_eq!(
            line("안녕하세요, 같이 갈까요?"),
            Line {
                lang: "ko",
                segments: vec![
                    ruby("안녕하세요", "annyeonghaseyo"),
                    plain(", "),
                    ruby("같이", "gachi"),
                    plain(" "),
                    ruby("갈까요", "galkkayo"),
                    plain("?"),
                ],
            }
        );
    }

    #[test]
    fn other_text_is_one_plain_segment_and_the_json_leaves_out_no_reading() {
        let english = line("Hello, world! It is 9:30.");
        assert_eq!(english, Line { lang: "und", segments: vec![plain("Hello, world! It is 9:30.")] });
        assert_eq!(line("").segments, []);
        let json = serde_json::to_value(line("食べる")).unwrap();
        assert_eq!(json, serde_json::json!({"lang": "ja", "segments": [{"text": "食", "reading": "た"}, {"text": "べる"}]}));
    }
}
