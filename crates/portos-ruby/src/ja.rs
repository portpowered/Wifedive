//! Japanese: hiragana over kanji runs only, from a greedy longest match over
//! the IPADIC word table. Kana and okurigana stay bare; a kanji no word covers
//! stays bare too.

use crate::script::{is_kana, is_kanji_like};
use crate::segments::Segments;
use crate::table::{Corrupt, Table};

/// The table stores hiragana U+3041..U+3096 as the bytes 0x21..0x76.
const KANA_FIRST: u8 = 0x21;
const KANA_LAST: u8 = 0x76;
const CHOON: u8 = b'~';

pub(crate) fn annotate(words: &Table, sentence: &str, out: &mut Segments) -> Result<(), Corrupt> {
    let starts: Vec<usize> = sentence.char_indices().map(|(at, _)| at).collect();
    let mut i = 0;
    while let Some(&at) = starts.get(i) {
        let c = sentence.get(at..).and_then(|rest| rest.chars().next()).ok_or(Corrupt)?;
        if starts_word(sentence, &starts, i, c)
            && let Some((count, readings)) = longest(words, sentence, &starts, i)?
        {
            let end = end_of(sentence, &starts, i + count);
            emit(sentence.get(at..end).ok_or(Corrupt)?, readings, out)?;
            i += count;
            continue;
        }
        out.text(sentence.get(at..end_of(sentence, &starts, i + 1)).ok_or(Corrupt)?);
        i += 1;
    }
    Ok(())
}

/// A word starts at a kanji, or at one kana right before a kanji (お茶, ご飯).
fn starts_word(sentence: &str, starts: &[usize], i: usize, c: char) -> bool {
    if is_kanji_like(c) {
        return true;
    }
    let next = starts.get(i + 1).and_then(|&at| sentence.get(at..)).and_then(|rest| rest.chars().next());
    is_kana(c) && next.is_some_and(is_kanji_like)
}

fn end_of(sentence: &str, starts: &[usize], i: usize) -> usize {
    starts.get(i).copied().unwrap_or(sentence.len())
}

/// The longest word at character `i`: its length in characters and readings.
fn longest(words: &Table, sentence: &str, starts: &[usize], i: usize) -> Result<Option<(usize, &'static [u8])>, Corrupt> {
    let at = starts.get(i).copied().ok_or(Corrupt)?;
    let most = words.longest().min(starts.len() - i);
    for count in (1..=most).rev() {
        let surface = sentence.get(at..end_of(sentence, starts, i + count)).ok_or(Corrupt)?;
        if let Some(readings) = words.get(surface.as_bytes())? {
            return Ok(Some((count, readings)));
        }
    }
    Ok(None)
}

/// One matched word: each kanji run gets its reading, kana stay bare.
fn emit(surface: &str, readings: &[u8], out: &mut Segments) -> Result<(), Corrupt> {
    let mut readings = readings.split(|&byte| byte == b' ');
    let mut rest = surface;
    while let Some(first) = rest.chars().next() {
        let kanji = is_kanji_like(first);
        let split = rest.char_indices().find(|&(_, c)| is_kanji_like(c) != kanji).map_or(rest.len(), |(at, _)| at);
        let (run, tail) = rest.split_at(split);
        if kanji {
            let reading = decode(readings.next().ok_or(Corrupt)?)?;
            out.ruby(run, &reading);
        } else {
            out.text(run);
        }
        rest = tail;
    }
    if readings.next().is_some() {
        return Err(Corrupt);
    }
    Ok(())
}

fn decode(stored: &[u8]) -> Result<String, Corrupt> {
    if stored.is_empty() {
        return Err(Corrupt);
    }
    stored
        .iter()
        .map(|&byte| match byte {
            KANA_FIRST..=KANA_LAST => char::from_u32(0x3041 + u32::from(byte - KANA_FIRST)).ok_or(Corrupt),
            CHOON => Ok('\u{30FC}'),
            _ => Err(Corrupt),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{annotate, decode};
    use crate::caption::CaptionSegment;
    use crate::segments::Segments;
    use crate::table::{Corrupt, Table};

    fn ruby(text: &str, reading: &str) -> CaptionSegment {
        CaptionSegment::Ruby { text: text.into(), reading: reading.into() }
    }

    fn text(text: &str) -> CaptionSegment {
        CaptionSegment::Text { text: text.into() }
    }

    #[test]
    fn stored_kana_decode_to_hiragana() {
        assert_eq!(decode(b"-g&"), Ok("きょう".into()));
        assert_eq!(decode(b"~"), Ok("ー".into()));
        assert_eq!(decode(b""), Err(Corrupt));
        assert_eq!(decode(b"\x7f"), Err(Corrupt));
    }

    #[test]
    fn every_kanji_run_of_a_word_gets_its_own_reading() {
        let words = Table::parse("ja", "#echo-ruby ja 1 2 4\n引き出し\tR @\n食べ\t?\n".as_bytes()).unwrap();
        let mut out = Segments::default();
        annotate(&words, "引き出しで食べる", &mut out).unwrap();
        assert_eq!(out.finish(), [ruby("引", "ひ"), text("き"), ruby("出", "だ"), text("しで"), ruby("食", "た"), text("べる"),]);
    }

    #[test]
    fn a_reading_count_that_does_not_match_the_runs_is_corrupt() {
        let words = Table::parse("ja", "#echo-ruby ja 1 1 2\n食べ\t? ?\n".as_bytes()).unwrap();
        assert_eq!(annotate(&words, "食べ", &mut Segments::default()), Err(Corrupt));
    }
}
