//! Revised Romanization of one hangul word, with the sound changes between
//! its syllables: liaison (한국어 hangugeo), palatalization (같이 gachi),
//! aspiration (좋다 jota), nasalization (합니다 hamnida) and the ㄹ rules
//! (신라 silla, 종로 jongno). Tensing is not written, as the system says.

const INITIALS: [&str; 19] = ["g", "kk", "n", "d", "tt", "r", "m", "b", "pp", "s", "ss", "", "j", "jj", "ch", "k", "t", "p", "h"];
const MEDIALS: [&str; 21] =
    ["a", "ae", "ya", "yae", "eo", "e", "yeo", "ye", "o", "wa", "wae", "oe", "yo", "u", "wo", "we", "wi", "yu", "eu", "ui", "i"];
/// A final consonant at the end of a word or before a consonant.
const FINALS: [&str; 28] = [
    "", "k", "k", "k", "n", "n", "n", "t", "l", "k", "m", "l", "l", "l", "p", "l", "m", "p", "p", "t", "t", "ng", "t", "t", "k", "t", "p",
    "t",
];

// Initial consonants, by their index in a syllable.
const I_G: u8 = 0;
const I_GG: u8 = 1;
const I_N: u8 = 2;
const I_D: u8 = 3;
const I_R: u8 = 5;
const I_M: u8 = 6;
const I_B: u8 = 7;
const I_S: u8 = 9;
const I_SS: u8 = 10;
const I_O: u8 = 11;
const I_J: u8 = 12;
const I_C: u8 = 14;
const I_K: u8 = 15;
const I_T: u8 = 16;
const I_P: u8 = 17;
const I_H: u8 = 18;

// Final consonants, by their index in a syllable.
const F_NONE: u8 = 0;
const F_G: u8 = 1;
const F_GG: u8 = 2;
const F_GS: u8 = 3;
const F_N: u8 = 4;
const F_NJ: u8 = 5;
const F_NH: u8 = 6;
const F_D: u8 = 7;
const F_L: u8 = 8;
const F_LG: u8 = 9;
const F_LM: u8 = 10;
const F_LB: u8 = 11;
const F_LS: u8 = 12;
const F_LT: u8 = 13;
const F_LP: u8 = 14;
const F_LH: u8 = 15;
const F_M: u8 = 16;
const F_B: u8 = 17;
const F_BS: u8 = 18;
const F_S: u8 = 19;
const F_SS: u8 = 20;
const F_NG: u8 = 21;
const F_J: u8 = 22;
const F_C: u8 = 23;
const F_K: u8 = 24;
const F_T: u8 = 25;
const F_P: u8 = 26;
const F_H: u8 = 27;

const MEDIAL_I: u8 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Syllable {
    initial: u8,
    medial: u8,
    last: u8,
}

impl Syllable {
    /// A precomposed hangul syllable, U+AC00..U+D7A3.
    pub(crate) fn of(c: char) -> Option<Self> {
        let index = u32::from(c).checked_sub(0xAC00).filter(|&index| index < 11_172)?;
        Some(Self {
            initial: u8::try_from(index / 588).ok()?,
            medial: u8::try_from(index % 588 / 28).ok()?,
            last: u8::try_from(index % 28).ok()?,
        })
    }
}

/// The romanization of one word's syllables.
pub(crate) fn romanize(word: &[Syllable]) -> String {
    let mut sounds = word.to_vec();
    for i in 1..sounds.len() {
        if let (Some(&before), Some(&after)) = (sounds.get(i - 1), sounds.get(i)) {
            let (last, initial) = junction(before.last, after.initial, after.medial);
            if let Some(before) = sounds.get_mut(i - 1) {
                before.last = last;
            }
            if let Some(after) = sounds.get_mut(i) {
                after.initial = initial;
            }
        }
    }
    let mut out = String::new();
    let mut after_l = false;
    for sound in &sounds {
        let initial = if sound.initial == I_R && after_l { "l" } else { name(&INITIALS, sound.initial) };
        out.push_str(initial);
        out.push_str(name(&MEDIALS, sound.medial));
        let last = name(&FINALS, sound.last);
        out.push_str(last);
        after_l = last == "l";
    }
    out
}

fn name(names: &[&'static str], index: u8) -> &'static str {
    names.get(usize::from(index)).copied().unwrap_or_default()
}

/// The final of one syllable and the initial of the next, as pronounced.
fn junction(last: u8, initial: u8, medial: u8) -> (u8, u8) {
    if last == F_NONE {
        return (last, initial);
    }
    match initial {
        I_O => liaison(last, medial),
        I_H => aspirate_before_h(last, medial),
        _ if matches!(last, F_H | F_NH | F_LH) => after_h(last, initial),
        _ => assimilate(class(last), initial),
    }
}

/// Before a vowel the final moves over; ㅎ drops; ㄷ and ㅌ before 이 become ㅈ and ㅊ.
fn liaison(last: u8, medial: u8) -> (u8, u8) {
    let (kept, moved) = match last {
        F_NG => return (F_NG, I_O),
        F_H => (F_NONE, I_O),
        F_NH => (F_NONE, I_N),
        F_LH => (F_NONE, I_R),
        F_GS => (F_G, I_S),
        F_NJ => (F_N, I_J),
        F_LG => (F_L, I_G),
        F_LM => (F_L, I_M),
        F_LB => (F_L, I_B),
        F_LS => (F_L, I_S),
        F_LT => (F_L, I_T),
        F_LP => (F_L, I_P),
        F_BS => (F_B, I_S),
        single => (F_NONE, moved_initial(single)),
    };
    (kept, palatalize(moved, medial))
}

fn moved_initial(last: u8) -> u8 {
    match last {
        F_G => I_G,
        F_GG => I_GG,
        F_N => I_N,
        F_D => I_D,
        F_L => I_R,
        F_M => I_M,
        F_B => I_B,
        F_S => I_S,
        F_SS => I_SS,
        F_J => I_J,
        F_C => I_C,
        F_K => I_K,
        F_T => I_T,
        F_P => I_P,
        _ => I_O,
    }
}

fn palatalize(initial: u8, medial: u8) -> u8 {
    match (initial, medial) {
        (I_D, MEDIAL_I) => I_J,
        (I_T, MEDIAL_I) => I_C,
        _ => initial,
    }
}

/// ㄱ, ㄷ, ㅂ and ㅈ before ㅎ merge with it (축하 chuka, 입학 ipak, 굳히다 guchida).
fn aspirate_before_h(last: u8, medial: u8) -> (u8, u8) {
    match last {
        F_G | F_GG | F_K => (F_NONE, I_K),
        F_LG => (F_L, I_K),
        F_D | F_S | F_SS | F_T => (F_NONE, palatalize(I_T, medial)),
        F_J | F_C => (F_NONE, I_C),
        F_NJ => (F_N, I_C),
        F_B | F_P => (F_NONE, I_P),
        F_LB => (F_L, I_P),
        _ => (last, I_H),
    }
}

/// A final ㅎ aspirates ㄱ, ㄷ and ㅈ, doubles ㅅ and becomes ㄴ before ㄴ.
fn after_h(last: u8, initial: u8) -> (u8, u8) {
    let kept = match last {
        F_NH => F_N,
        F_LH => F_L,
        _ => F_NONE,
    };
    match initial {
        I_G => (kept, I_K),
        I_D => (kept, I_T),
        I_J => (kept, I_C),
        I_S => (kept, I_SS),
        I_N if kept == F_L => (F_L, I_R),
        I_N => (F_N, I_N),
        _ => assimilate(class(last), initial),
    }
}

/// A final before a consonant sounds as one of seven: k, n, t, l, m, p, ng.
fn class(last: u8) -> u8 {
    match last {
        F_G | F_GG | F_GS | F_K | F_LG => F_G,
        F_N | F_NJ | F_NH => F_N,
        F_L | F_LB | F_LS | F_LT | F_LH => F_L,
        F_M | F_LM => F_M,
        F_B | F_BS | F_P | F_LP => F_B,
        F_NG => F_NG,
        F_NONE => F_NONE,
        _ => F_D,
    }
}

/// Nasalization before ㄴ and ㅁ, and the ㄹ rules.
fn assimilate(last: u8, initial: u8) -> (u8, u8) {
    match (last, initial) {
        (F_G, I_N | I_M) => (F_NG, initial),
        (F_D, I_N | I_M) => (F_N, initial),
        (F_B, I_N | I_M) => (F_M, initial),
        (F_L, I_N) | (F_N | F_L, I_R) => (F_L, I_R),
        (F_M | F_NG, I_R) => (last, I_N),
        (F_G, I_R) => (F_NG, I_N),
        (F_B, I_R) => (F_M, I_N),
        (F_D, I_R) => (F_N, I_N),
        _ => (last, initial),
    }
}

#[cfg(test)]
mod tests {
    use super::{Syllable, romanize};

    fn roman(word: &str) -> String {
        let syllables: Vec<Syllable> = word.chars().filter_map(Syllable::of).collect();
        assert_eq!(syllables.len(), word.chars().count(), "{word}");
        romanize(&syllables)
    }

    #[test]
    fn sound_changes_follow_revised_romanization() {
        for (word, expected) in [
            ("안녕하세요", "annyeonghaseyo"),
            ("같이", "gachi"),
            ("갈까요", "galkkayo"),
            ("감사합니다", "gamsahamnida"),
            ("한국어", "hangugeo"),
            ("좋아요", "joayo"),
            ("좋다", "jota"),
            ("많이", "mani"),
            ("읽어요", "ilgeoyo"),
            ("없어요", "eopseoyo"),
            ("축하", "chuka"),
            ("굳이", "guji"),
            ("신라", "silla"),
            ("설날", "seollal"),
            ("종로", "jongno"),
            ("백마", "baengma"),
            ("독립", "dongnip"),
            ("서울", "seoul"),
            ("라면", "ramyeon"),
            ("닭", "dak"),
            ("의사", "uisa"),
            ("놓는", "nonneun"),
        ] {
            assert_eq!(roman(word), expected, "{word}");
        }
    }

    #[test]
    fn only_precomposed_syllables_decompose() {
        assert_eq!(Syllable::of('가').map(|s| (s.initial, s.medial, s.last)), Some((0, 0, 0)));
        assert_eq!(Syllable::of('힣').map(|s| (s.initial, s.medial, s.last)), Some((18, 20, 27)));
        assert_eq!(Syllable::of('ㄱ'), None);
        assert_eq!(Syllable::of('a'), None);
    }
}
