//! Golden sentences (`golden.json`, shared with the end-to-end caption tests)
//! and the line caps, through the built-in dictionaries. T1: no network.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use portos_ruby::caption::{CaptionLang, CaptionSegment, MAX_LINE_BYTES, MAX_LINE_SEGMENTS};
use portos_ruby::{Annotator, Bare, Builtin, Chinese, Japanese, Korean, language};
use serde_json::Value;

const GOLDEN: &str = include_str!("golden.json");

fn joined(segments: &[CaptionSegment]) -> String {
    segments.iter().map(CaptionSegment::text).collect()
}

fn fits(_lang: CaptionLang, segments: Vec<CaptionSegment>) -> bool {
    portos_ruby::caption::fits(&segments)
}

// The fixture is in Echo's caption wire form (`lang` a kebab-case name,
// segments tagged by `kind`); the vendored types have no serde, so it is read
// by hand.
fn lang_of(value: &Value) -> CaptionLang {
    match value.as_str().unwrap() {
        "und" => CaptionLang::Und,
        "ja" => CaptionLang::Ja,
        "zh-hans" => CaptionLang::ZhHans,
        "zh-hant" => CaptionLang::ZhHant,
        "ko" => CaptionLang::Ko,
        other => panic!("unknown lang {other}"),
    }
}

fn segments_of(value: &Value) -> Vec<CaptionSegment> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|segment| {
            let text = segment["text"].as_str().unwrap().to_owned();
            match segment["kind"].as_str().unwrap() {
                "text" => CaptionSegment::Text { text },
                "ruby" => CaptionSegment::Ruby { text, reading: segment["reading"].as_str().unwrap().to_owned() },
                other => panic!("unknown kind {other}"),
            }
        })
        .collect()
}

#[test]
fn golden_sentences_read_as_recorded() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let cases = golden["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 10);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let sentence = case["sentence"].as_str().unwrap();
        let lang = lang_of(&case["lang"]);
        let segments = segments_of(&case["segments"]);
        assert_eq!(joined(&segments), sentence, "{name}: fixture text");
        assert_eq!(Builtin.annotate(sentence), (lang, segments), "{name}");
        assert_eq!(language(sentence), lang, "{name}: language");
    }
}

#[test]
fn every_t5_reading_is_present() {
    let ruby = |text: &str, reading: &str| CaptionSegment::Ruby { text: text.into(), reading: reading.into() };
    let (_, ja) = Builtin.annotate("今日は家で寿司を食べます");
    for expected in [ruby("今日", "きょう"), ruby("家", "いえ"), ruby("寿司", "すし"), ruby("食", "た")] {
        assert!(ja.contains(&expected), "{expected:?} in {ja:?}");
    }
    let (_, zh) = Builtin.annotate("我要去银行，然后走路回家");
    for expected in [ruby("银", "yín"), ruby("行", "háng"), ruby("走", "zǒu")] {
        assert!(zh.contains(&expected), "{expected:?} in {zh:?}");
    }
    let (_, ko) = Builtin.annotate("안녕하세요, 같이 갈까요?");
    for expected in [ruby("안녕하세요", "annyeonghaseyo"), ruby("같이", "gachi"), ruby("갈까요", "galkkayo")] {
        assert!(ko.contains(&expected), "{expected:?} in {ko:?}");
    }
}

#[test]
fn a_long_line_keeps_to_the_segment_cap() {
    let sentence = "银行".repeat(75);
    assert!(sentence.len() <= MAX_LINE_BYTES);
    let (lang, segments) = Builtin.annotate(&sentence);
    assert_eq!(lang, CaptionLang::ZhHans);
    assert_eq!(segments.len(), MAX_LINE_SEGMENTS);
    assert!(matches!(segments.last(), Some(CaptionSegment::Text { text }) if text.chars().count() == 150 - 127));
    assert_eq!(joined(&segments), sentence);
    assert!(fits(lang, segments));
}

#[test]
fn an_over_long_sentence_is_one_bare_segment() {
    let sentence = "今日は家で寿司を食べます".repeat(15);
    assert!(sentence.len() > MAX_LINE_BYTES);
    assert_eq!(Builtin.annotate(&sentence), (CaptionLang::Ja, vec![CaptionSegment::Text { text: sentence.clone() }]));
}

#[test]
fn bare_and_forced_annotators() {
    let text = |text: &str| vec![CaptionSegment::Text { text: text.into() }];
    assert_eq!(Bare.annotate("銀行"), (CaptionLang::ZhHant, text("銀行")));
    assert_eq!(Bare.annotate("같이"), (CaptionLang::Ko, text("같이")));
    assert_eq!(Builtin.annotate("\u{0}\u{301}x\u{200d}"), (CaptionLang::Und, text("\u{0}\u{301}x\u{200d}")));
    let (lang, segments) = Japanese.annotate("銀行");
    assert_eq!(lang, CaptionLang::Ja);
    assert_eq!(segments, [CaptionSegment::Ruby { text: "銀行".into(), reading: "ぎんこう".into() }]);
    assert_eq!(Chinese.annotate("hi").0, CaptionLang::ZhHans);
    assert_eq!(Korean.annotate("hi"), (CaptionLang::Ko, text("hi")));
}
