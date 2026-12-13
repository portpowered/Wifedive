//! Which script a character belongs to, and so which language a sentence is.

/// The language a sentence's script points to, before Chinese is told apart
/// into Simplified and Traditional.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Script {
    Japanese,
    Korean,
    Chinese,
    Other,
}

/// Kana anywhere means Japanese, then hangul means Korean, then Han characters
/// alone mean Chinese.
pub(crate) fn of(sentence: &str) -> Script {
    let (mut hangul, mut han) = (false, false);
    for c in sentence.chars() {
        if is_kana(c) {
            return Script::Japanese;
        }
        hangul |= is_hangul(c);
        han |= is_han(c);
    }
    if hangul {
        Script::Korean
    } else if han {
        Script::Chinese
    } else {
        Script::Other
    }
}

/// Hiragana, katakana (not the middle dot, which Chinese also uses) and
/// halfwidth katakana.
pub(crate) fn is_kana(c: char) -> bool {
    matches!(
        c,
        '\u{3041}'..='\u{3096}'
            | '\u{309D}'..='\u{309F}'
            | '\u{30A1}'..='\u{30FA}'
            | '\u{30FC}'..='\u{30FF}'
            | '\u{31F0}'..='\u{31FF}'
            | '\u{FF66}'..='\u{FF9D}'
    )
}

/// Hangul syllables and jamo.
pub(crate) fn is_hangul(c: char) -> bool {
    matches!(
        c,
        '\u{AC00}'..='\u{D7A3}'
            | '\u{1100}'..='\u{11FF}'
            | '\u{3131}'..='\u{318E}'
            | '\u{A960}'..='\u{A97F}'
            | '\u{D7B0}'..='\u{D7FF}'
    )
}

/// CJK unified and compatibility ideographs.
pub(crate) fn is_han(c: char) -> bool {
    matches!(
        c,
        '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{20000}'..='\u{3FFFF}'
    )
}

/// What a Japanese reading sits over: kanji, the iteration mark 々, 〆, 〇
/// and the small ヵ and ヶ of counters (一ヶ月).
pub(crate) fn is_kanji_like(c: char) -> bool {
    is_han(c) || matches!(c, '\u{3005}' | '\u{3006}' | '\u{3007}' | '\u{30F5}' | '\u{30F6}')
}

#[cfg(test)]
mod tests {
    use super::{Script, of};

    #[test]
    fn script_order_is_kana_then_hangul_then_han() {
        assert_eq!(of("今日は"), Script::Japanese);
        assert_eq!(of("カメラ"), Script::Japanese);
        assert_eq!(of("韓國語 한국어 です"), Script::Japanese);
        assert_eq!(of("韓國語 한국어"), Script::Korean);
        assert_eq!(of("银行"), Script::Chinese);
        assert_eq!(of("銀行・郵便"), Script::Chinese);
        assert_eq!(of("Hello, world! 123"), Script::Other);
        assert_eq!(of(""), Script::Other);
    }
}
