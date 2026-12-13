//! Korean: Revised Romanization over each word (eojeol) of hangul. Hanja first
//! become their hangul reading (Unihan `kHangul`); the hanja stay on screen.

use crate::ko_roman::{Syllable, romanize};
use crate::script::is_han;
use crate::segments::Segments;
use crate::table::{Corrupt, Table};

pub(crate) fn annotate(hanja: &Table, sentence: &str, out: &mut Segments) -> Result<(), Corrupt> {
    let mut word = Word::default();
    for (at, c) in sentence.char_indices() {
        let text = sentence.get(at..at + c.len_utf8()).ok_or(Corrupt)?;
        if let Some(syllable) = sound(hanja, c)? {
            word.push(text, syllable);
        } else {
            word.flush(out);
            out.text(text);
        }
    }
    word.flush(out);
    Ok(())
}

/// The syllable a character is read as: itself, or a hanja's hangul.
fn sound(hanja: &Table, c: char) -> Result<Option<Syllable>, Corrupt> {
    if let Some(syllable) = Syllable::of(c) {
        return Ok(Some(syllable));
    }
    if !is_han(c) {
        return Ok(None);
    }
    let mut buffer = [0; 4];
    let reading = hanja.get_str(c.encode_utf8(&mut buffer))?;
    Ok(reading.and_then(|reading| reading.chars().next()).and_then(Syllable::of))
}

#[derive(Debug, Default)]
struct Word {
    text: String,
    syllables: Vec<Syllable>,
}

impl Word {
    fn push(&mut self, text: &str, syllable: Syllable) {
        self.text.push_str(text);
        self.syllables.push(syllable);
    }

    fn flush(&mut self, out: &mut Segments) {
        if !self.syllables.is_empty() {
            out.ruby(&self.text, &romanize(&self.syllables));
        }
        self.text.clear();
        self.syllables.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::annotate;
    use crate::caption::CaptionSegment;
    use crate::segments::Segments;
    use crate::table::Table;

    #[test]
    fn hanja_read_as_hangul_and_words_split_at_spaces() {
        let hanja = Table::parse("ko-hanja", "#echo-ruby ko-hanja 1 3 1\n國\t국\n語\t어\n韓\t한\n".as_bytes()).unwrap();
        let mut out = Segments::default();
        annotate(&hanja, "韓國語 공부, 漢", &mut out).unwrap();
        assert_eq!(
            out.finish(),
            [
                CaptionSegment::Ruby { text: "韓國語".into(), reading: "hangugeo".into() },
                CaptionSegment::Text { text: " ".into() },
                CaptionSegment::Ruby { text: "공부".into(), reading: "gongbu".into() },
                CaptionSegment::Text { text: ", 漢".into() },
            ]
        );
    }
}
