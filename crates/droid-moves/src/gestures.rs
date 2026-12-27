//! The ready-made gestures: short moves, some with a sound, that say something without words.
//!
//! They come from the desktop's Ring panel, written as move lines (see [`crate::line`]). A pan-tilt
//! camera nods with its head. A vacuum has no head: it nods by driving a little forward and back, and
//! has no gesture for what only a head can do. Every gesture ends where it began, unless the camera
//! comes to the end of its range.

use crate::macros::Macro;

/// The sound the desktop has and the droid sounds had not.
const CURIOUS: (&str, &str) = ("curious", "droid curious 0.8 #1");

/// A pan-tilt camera's gestures: name and move line. A Ring turns in steps of about 15 degrees, so a turn
/// back is twice a turn that is itself whole steps: after `L20 R40 L20` it was left one step off.
const CAMERA: [(&str, &str); 7] = [
    ("nod", "U20 D20"),
    ("shake", "L15 R30 L15"),
    ("hello", "♪happy U20 D20"),
    ("excited", "♪happy U20 D20 U20 D20"),
    ("thinking", "U20 W0.5 D20"),
    ("confused", "♪curious L15 R30 L15"),
    ("look-around", "L45 W1 R90 W1 L45"),
];

/// A vacuum's gestures: name and move line.
const VACUUM: [(&str, &str); 6] = [
    ("nod", "F0.1 B0.1 F0.1 B0.1"),
    ("shake", "L20 R40 L20"),
    ("hello", "♪happy F0.1 B0.1"),
    ("excited", "♪happy L20 R40 L40 R20"),
    ("confused", "♪curious L15 R30 L15"),
    ("look-around", "L45 W1 R90 W1 L45"),
];

/// The gestures, and the sound they use, for a pan-tilt camera or a vacuum: built-in macros.
#[must_use]
pub fn gestures(pan_tilts: bool) -> Vec<Macro> {
    let moves: &[(&str, &str)] = if pan_tilts { &CAMERA } else { &VACUUM };
    // Their moves are compiled from the text when they are played, as a tilt or a sound is not a move.
    let moves = moves.iter().map(|(name, text)| Macro::moves(name, text, &[]));
    std::iter::once(Macro::sound(CURIOUS.0, CURIOUS.1)).chain(moves).map(Macro::built_in).collect()
}

/// Whether a built-in macro of this name gives way to a saved one. The gestures came after droids had
/// saved macros of their own, and those must keep working.
#[must_use]
pub fn gives_way(name: &str) -> bool {
    let same = |(n, _): &(&str, &str)| n.eq_ignore_ascii_case(name);
    same(&CURIOUS) || CAMERA.iter().any(same) || VACUUM.iter().any(same)
}

#[cfg(test)]
mod tests {
    use skydive_sim::Bounds;

    use super::*;
    use crate::line::{Item, Limits};
    use crate::macros::{Book, Filter, Kind};
    use crate::sounds::builtin_sounds;

    fn book(pan_tilts: bool) -> Book {
        Book::new(builtin_sounds().into_iter().chain(gestures(pan_tilts)).collect())
    }

    #[test]
    fn every_gesture_plays_on_its_device_and_ends_where_it_began() {
        let limits = Limits::from(&Bounds::default());
        for pan_tilts in [true, false] {
            let book = book(pan_tilts);
            for m in gestures(pan_tilts).iter().filter(|m| m.kind == Kind::Moves) {
                let (mut tilt, mut drive, mut turn) = (0.0, 0.0, 0.0);
                for item in crate::line::parse_line(&m.text, &limits).unwrap() {
                    match item {
                        Item::Tilt(degrees) => {
                            assert!(pan_tilts, "a vacuum cannot tilt: {}", m.name);
                            tilt += degrees;
                        }
                        Item::Move(mv) => {
                            assert!(!pan_tilts || mv.velocity == 0.0, "a camera cannot drive: {}", m.name);
                            drive += mv.velocity * f64::from(mv.duration_ms);
                            turn += mv.omega * f64::from(mv.duration_ms);
                        }
                        Item::Sound(s) => assert!(book.get(&s).is_some_and(|m| m.kind == Kind::Sound), "{}: {s}", m.name),
                        Item::Wait(_) => {}
                        Item::Macro { .. } => panic!("{} plays another macro", m.name),
                    }
                }
                assert!(tilt.abs() < 1e-6 && drive.abs() < 1e-6 && turn.abs() < 1e-6, "{} ends elsewhere", m.name);
            }
        }
    }

    #[test]
    fn a_gesture_is_a_move_macro_not_a_letter_and_its_sound_a_sound() {
        let book = book(true);
        assert_eq!(book.page(Filter::Letters, 0).total, 0);
        assert_eq!(book.page(Filter::Moves, 0).total, CAMERA.len());
        assert!(book.page(Filter::Sounds, 0).items.iter().any(|n| n == "curious"));
        assert!(crate::sounds::saved_notes(CURIOUS.1).is_ok());
    }

    #[test]
    fn a_macro_just_saved_comes_before_the_gestures() {
        let mut book = book(false);
        let mine = book.draft_moves("zigzag", "L30 R30").unwrap();
        book.save(mine, false).unwrap();
        assert_eq!(book.page(Filter::All, 0).items[..6], ["happy", "sad", "alarm", "nod", "shake", "zigzag"]);
    }
}
