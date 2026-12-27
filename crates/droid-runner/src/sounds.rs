//! The droid sounds and note lines of [`droid_sound::sounds`], and the sound macros every droid has.

pub use droid_sound::sounds::*;

use crate::macros::Macro;

/// The built-in sound macros: happy, sad and alarm (droid phrases; they start pinned) and
/// twinkle (a public-domain tune).
#[must_use]
pub fn builtin_sounds() -> Vec<Macro> {
    [
        ("happy", "droid happy 1 #1"),
        ("sad", "droid sad 1.2 #1"),
        ("alarm", "droid alarm 1 #1"),
        ("twinkle", "C5 C5 G5 G5 A5 A5 G5:2 /normal"),
    ]
    .into_iter()
    .map(|(name, text)| Macro::sound(name, text).built_in())
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::macros::Kind;

    #[test]
    fn builtin_sounds_are_happy_sad_alarm_and_twinkle() {
        let b = builtin_sounds();
        let names: Vec<&str> = b.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["happy", "sad", "alarm", "twinkle"]);
        for m in &b {
            assert!(m.builtin && m.kind == Kind::Sound, "{}", m.name);
            let l = parse_saved_notes(&m.text).unwrap();
            assert!(l.ms() <= MAX_SOUND_MS, "{}", m.name);
        }
        let twinkle = parse_saved_notes(&b[3].text).unwrap();
        assert_eq!((twinkle.notes.len(), twinkle.ms()), (7, 2000), "twinkle is 7 notes, 2.0 s");
    }
}
