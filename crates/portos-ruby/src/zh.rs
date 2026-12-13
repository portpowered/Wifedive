//! Chinese: pinyin with tone marks over each hanzi. A character takes its
//! customary reading (Unihan `kMandarin`) unless the longest phrase that covers
//! it reads it otherwise (银行 háng, while 行走 keeps xíng). Phrases are stored
//! in Simplified characters; Traditional text is looked up through them.

use crate::caption::CaptionLang;

use crate::script::is_han;
use crate::segments::Segments;
use crate::table::{Corrupt, Table};

/// Traditional when more characters exist only in Traditional than only in
/// Simplified; Simplified otherwise, including when nothing tells them apart.
pub(crate) fn variant(chars: &Table, sentence: &str) -> Result<CaptionLang, Corrupt> {
    let mut score = 0_i64;
    for c in sentence.chars().filter(|&c| is_han(c)) {
        match entry(chars, c)?.flag.chars().next() {
            Some('T') => score += 1,
            Some('S') => score -= 1,
            _ => {}
        }
    }
    Ok(if score > 0 { CaptionLang::ZhHant } else { CaptionLang::ZhHans })
}

#[derive(Debug, Default)]
struct Entry {
    reading: &'static str,
    flag: &'static str,
}

fn entry(chars: &Table, c: char) -> Result<Entry, Corrupt> {
    let mut buffer = [0; 4];
    Ok(chars.get_str(c.encode_utf8(&mut buffer))?.map_or_default(|value| {
        let (reading, flag) = value.split_once('\t').unwrap_or((value, ""));
        Entry { reading, flag }
    }))
}

/// One hanzi of the sentence: where it is, and its readings.
struct Hanzi {
    at: usize,
    end: usize,
    reading: &'static str,
}

pub(crate) fn annotate(chars: &Table, phrases: &Table, sentence: &str, out: &mut Segments) -> Result<(), Corrupt> {
    let mut rest = sentence;
    while !rest.is_empty() {
        let split = rest.find(is_han).unwrap_or(rest.len());
        let (plain, tail) = rest.split_at(split);
        out.text(plain);
        let run = tail.find(|c| !is_han(c)).unwrap_or(tail.len());
        let (han, tail) = tail.split_at(run);
        annotate_run(chars, phrases, han, out)?;
        rest = tail;
    }
    Ok(())
}

/// A run of hanzi: the longest phrase at each place, else each character.
fn annotate_run(chars: &Table, phrases: &Table, run: &str, out: &mut Segments) -> Result<(), Corrupt> {
    let mut hanzi = Vec::new();
    let mut simplified = String::with_capacity(run.len());
    let mut offsets = Vec::new();
    for (at, c) in run.char_indices() {
        let found = entry(chars, c)?;
        offsets.push(simplified.len());
        match found.flag.strip_prefix('T').and_then(|form| form.chars().next()) {
            Some(form) => simplified.push(form),
            None => simplified.push(c),
        }
        let end = at + c.len_utf8();
        hanzi.push(Hanzi { at, end, reading: found.reading });
    }
    offsets.push(simplified.len());
    let mut i = 0;
    while i < hanzi.len() {
        let count = if let Some((count, readings)) = phrase(phrases, &simplified, &offsets, i)? {
            let mut readings = readings.split(' ');
            for one in hanzi.get(i..i + count).ok_or(Corrupt)? {
                one_ruby(run, one, readings.next().ok_or(Corrupt)?, out)?;
            }
            if readings.next().is_some() {
                return Err(Corrupt);
            }
            count
        } else {
            let one = hanzi.get(i).ok_or(Corrupt)?;
            one_ruby(run, one, one.reading, out)?;
            1
        };
        i += count;
    }
    Ok(())
}

fn one_ruby(run: &str, hanzi: &Hanzi, reading: &str, out: &mut Segments) -> Result<(), Corrupt> {
    out.ruby(run.get(hanzi.at..hanzi.end).ok_or(Corrupt)?, reading);
    Ok(())
}

/// The longest phrase of two or more hanzi at hanzi `i`.
fn phrase(phrases: &Table, simplified: &str, offsets: &[usize], i: usize) -> Result<Option<(usize, &'static str)>, Corrupt> {
    let left = offsets.len().saturating_sub(1 + i);
    let at = offsets.get(i).copied().ok_or(Corrupt)?;
    for count in (2..=phrases.longest().min(left)).rev() {
        let end = offsets.get(i + count).copied().ok_or(Corrupt)?;
        if let Some(readings) = phrases.get_str(simplified.get(at..end).ok_or(Corrupt)?)? {
            return Ok(Some((count, readings)));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::{annotate, variant};
    use crate::caption::{CaptionLang, CaptionSegment};
    use crate::segments::Segments;
    use crate::table::{Corrupt, Table};

    const CHARS: &[u8] = "#echo-ruby zh-chars 1 5 1\n行\txíng\n走\tzǒu\n銀\tyín\tT银\n银\tyín\tS\n髮\tfà\tT发\n".as_bytes();
    const PHRASES: &[u8] = "#echo-ruby zh-phrases 1 1 2\n银行\tyín háng\n".as_bytes();

    fn readings(sentence: &str) -> Vec<String> {
        let chars = Table::parse("zh-chars", CHARS).unwrap();
        let phrases = Table::parse("zh-phrases", PHRASES).unwrap();
        let mut out = Segments::default();
        annotate(&chars, &phrases, sentence, &mut out).unwrap();
        out.finish()
            .into_iter()
            .map(|segment| match segment {
                CaptionSegment::Ruby { text, reading } => format!("{text}:{reading}"),
                CaptionSegment::Text { text } => text,
            })
            .collect()
    }

    #[test]
    fn a_phrase_overrides_the_customary_reading() {
        assert_eq!(readings("银行"), ["银:yín", "行:háng"]);
        assert_eq!(readings("銀行"), ["銀:yín", "行:háng"]);
        assert_eq!(readings("行走"), ["行:xíng", "走:zǒu"]);
        assert_eq!(readings("a走, 中"), ["a", "走:zǒu", ", 中"]);
    }

    #[test]
    fn traditional_only_characters_pick_zh_hant() {
        let chars = Table::parse("zh-chars", CHARS).unwrap();
        assert_eq!(variant(&chars, "銀行"), Ok(CaptionLang::ZhHant));
        assert_eq!(variant(&chars, "银行"), Ok(CaptionLang::ZhHans));
        assert_eq!(variant(&chars, "行走"), Ok(CaptionLang::ZhHans));
        assert_eq!(variant(&chars, "银髮銀"), Ok(CaptionLang::ZhHant));
    }

    #[test]
    fn a_phrase_with_too_few_readings_is_corrupt() {
        let chars = Table::parse("zh-chars", CHARS).unwrap();
        let phrases = Table::parse("zh-phrases", "#echo-ruby zh-phrases 1 1 2\n行走\txíng\n".as_bytes()).unwrap();
        assert_eq!(annotate(&chars, &phrases, "行走", &mut Segments::default()), Err(Corrupt));
    }
}
