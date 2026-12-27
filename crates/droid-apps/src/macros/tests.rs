use droid_devices::Bounds;
use droid_moves::builtins;
use droid_moves::line::Limits;
use droid_moves::sounds::parse_notes;

use super::view::FOCUS_OUTLINE;
use super::writer::{BAR, END, Preview, START, note_name, piano_bars, preview_rect};
use super::*;
use crate::bench::Bench;
use crate::canvas::{Color, Rect, contains};
use crate::look::{FIELD_FILL, GREYED_FILL, MACRO_FILL, OUTLINE, PRESSED_FILL, ROW_BUTTON_FILL, ROW_LABEL, SOUND_FILL, STOP_FILL};

const FULL: Scale = Scale { width: 1280, height: 720 };
/// 0.1 m out, a twist, 0.1 m back.
const WIGGLE: &str = "M0.2,0,0.5 M0,0.8,0.5 M0,-0.8,1 M0,0.8,0.5 M-0.2,0,0.5";

/// The tab of a droid that has the built-in macros only.
fn droid(pan_tilts: bool) -> Bench<Macros> {
    let limits = Limits::from(&Bounds::default());
    let mut book = Book::new(builtins(&limits, pan_tilts));
    book.set_limits(limits);
    book.set_pan_tilts(pan_tilts);
    Bench::new(FULL, Macros::new(FULL, pan_tilts, Arc::new(Mutex::new(book))))
}

fn writer(b: &Bench<Macros>) -> &Writer {
    b.app.writer.as_ref().unwrap()
}

/// New, the text, the name, Save.
fn saves(b: &mut Bench<Macros>, name: &str, text: &str) {
    b.click("New");
    b.text(text);
    b.text_in("name", name);
    b.click("Save");
    assert!(b.app.writer.is_none(), "{}", writer(b).summary);
}

fn text_of(b: &Bench<Macros>, name: &str) -> Option<String> {
    b.app.book().get(name).map(|m| m.text.clone())
}

/// The macros on the page.
fn shown(b: &Bench<Macros>) -> Vec<String> {
    b.names().iter().filter_map(|n| n.strip_prefix("macro ").map(str::to_owned)).collect()
}

fn page(b: &Bench<Macros>) -> String {
    b.app.book().page(b.app.filter, b.app.page).label()
}

fn pixel(picture: &[u8], (x, y): (u32, u32)) -> Color {
    picture.as_chunks::<4>().0[(y * FULL.width + x) as usize]
}

/// How many pixels of `r` have that colour.
fn count(picture: &[u8], (x, y, w, h): Rect, color: Color) -> usize {
    (y..y + h).flat_map(|y| (x..x + w).map(move |x| (x, y))).filter(|p| pixel(picture, *p) == color).count()
}

/// What the button is filled with.
fn fill(b: &Bench<Macros>, name: &str) -> Color {
    let (x, y, ..) = b.place(name).unwrap();
    pixel(&b.picture(), (x + 4, y + 4))
}

#[test]
fn a_macro_moves_the_droid_and_a_sound_is_heard_and_lit_as_long_as_it_lasts() {
    let mut b = droid(true);
    b.click("macro nod");
    b.run_ms(100);
    b.text_in("MOVE", "@shake*0.5\nL45 U20\n");
    assert_eq!(b.moves(), ["nod", "shake*0.5", "L45 U20"]);
    assert_eq!(b.app.move_text, "", "a line that ran is cleared");

    let from = b.sound().len();
    assert_eq!(fill(&b, "macro happy"), SOUND_FILL);
    b.click("macro happy");
    b.run_ms(100);
    assert_eq!([fill(&b, "macro happy"), fill(&b, "macro sad"), fill(&b, "macro nod")], [PRESSED_FILL, GREYED_FILL, MACRO_FILL]);
    b.click("macro sad");
    assert!(b.note().starts_with("sad: "), "one at a time: {}", b.note());
    b.run_ms(4000);
    assert_eq!(fill(&b, "macro sad"), SOUND_FILL);
    let happy = b.app.book().sound("happy").unwrap();
    let heard = b.sound()[from..].iter().filter(|s| **s != 0).count();
    assert!(heard > happy.len() / 2 && heard <= happy.len(), "{heard} of {}", happy.len());
    assert_eq!(b.rows("sound").iter().map(|r| r["ok"].as_bool().unwrap()).collect::<Vec<_>>(), [true, false]);
}

/// When each move was sent, in milliseconds, and what.
fn sent(b: &Bench<Macros>) -> Vec<(u128, String)> {
    b.timed_moves().into_iter().map(|(at, what)| (at.as_millis(), what)).collect()
}

#[test]
fn with_hold_on_a_click_repeats_a_macro_and_a_second_one_lets_it_go() {
    let mut b = droid(true);
    b.click("Hold");
    assert_eq!(fill(&b, "Hold"), PRESSED_FILL);
    b.click("macro nod");
    assert_eq!([fill(&b, "macro nod"), fill(&b, "macro shake")], [PRESSED_FILL, MACRO_FILL]);
    b.run_ms(5000);
    assert_eq!(sent(&b), [0, 2000, 4000].map(|at| (at, "nod".to_owned())));
    // The switch says what the next click does, and changes nothing that repeats.
    b.click("Hold");
    b.click("macro nod");
    assert_eq!(fill(&b, "macro nod"), MACRO_FILL);
    b.run_ms(3000);
    assert_eq!(b.moves().len(), 3);
    b.click("macro nod");
    b.run_ms(3000);
    assert_eq!(b.moves().len(), 4, "with Hold off a click plays it once");
}

#[test]
fn a_macro_repeats_while_its_button_is_kept_pressed() {
    let mut b = droid(true);
    b.press("macro nod");
    b.run_ms(100);
    b.release();
    b.run_ms(3000);
    assert_eq!(b.moves().len(), 1, "a click");

    b.press("macro nod");
    b.run_ms(5000);
    assert_eq!((b.moves().len(), fill(&b, "macro nod")), (1 + 1 + 3, PRESSED_FILL), "once at once, and then it repeats");
    b.release();
    b.run_ms(3000);
    assert_eq!((b.moves().len(), fill(&b, "macro nod")), (5, MACRO_FILL));

    // STOP forgets a button that is about to repeat, and one that does.
    for pressed in [100, 300] {
        b.press("macro nod");
        b.run_ms(pressed);
        b.input(Input::Stop);
        let sent = b.moves().len();
        b.run_ms(3000);
        assert_eq!(b.moves().len(), sent, "pressed for {pressed} ms");
        b.release();
    }

    // A sound is repeated when it is over, and on its own as long as it lasts.
    let begun = b.host.clock.now().as_millis();
    b.press("macro happy");
    b.run_ms(4000);
    b.input(Input::Close);
    let lasts = length(&b.app.book().sound("happy").unwrap());
    let (at, what) = sent(&b).into_iter().find(|(at, _)| *at >= begun).unwrap();
    assert_eq!(what, format!("\u{266a}happy W{}", lasts.as_secs_f64()));
    assert!((0..=20).contains(&(at - begun - lasts.as_millis())), "{at} {begun} {lasts:?}");
    let sofar = b.moves().len();
    b.run_ms(4000);
    assert_eq!(b.moves().len(), sofar, "another tab opened: it is let go");
}

#[test]
fn a_cameras_macro_says_how_long_it_turns() {
    let mut b = droid(true);
    b.click("New");
    b.text("U20 D20 W0.5 L45\n");
    assert_eq!((writer(&b).summary.as_str(), writer(&b).ok), ("3 moves \u{b7} 5.3 s", true));
}

#[test]
fn a_line_that_is_refused_stays_to_be_fixed() {
    let mut b = droid(false);
    b.text_in("MOVE", "X1 F0.3\n");
    assert_eq!((b.app.move_text.as_str(), b.moves().len()), ("X1 F0.3", 0));
    assert!(b.rows("refused")[0]["why"].as_str().unwrap().contains(r#"token 1 "X1""#), "{:?}", b.rows("refused"));
    b.text("\u{8}6");
    assert_eq!(b.app.move_text, "X1 F0.6");

    b.text_in("NOTES", &["C5"; 17].join(" "));
    b.click("Play");
    assert!(b.note().contains("at most 16"), "{}", b.note());
    b.text(&"\u{8}".repeat(60));
    b.text("C5 E5\n");
    assert_eq!(b.app.notes_text, "");
    assert_eq!(b.rows("sound").last().unwrap()["ok"], true);
    assert_eq!(b.rows("input").len(), 3, "each line is in the trace: {:?}", b.rows("input"));
}

#[test]
fn a_new_macro_is_typed_looked_at_and_saved() {
    let mut b = droid(false);
    b.click("New");
    assert_eq!((writer(&b).kind, b.app.focus), (Kind::Moves, Some(Field::Text)));
    assert!(b.place("Delete").is_none() && b.place("Go").is_none(), "the writer takes the place of MOVE");
    b.text(WIGGLE);
    b.text("\n");
    let w = writer(&b);
    assert!(w.ok && w.summary.starts_with("5 moves \u{b7} 0.2 m \u{b7} 3.0 s \u{b7} ends "), "{}", w.summary);
    assert!(matches!(&w.preview, Preview::Path(p) if p.len() > 10), "{:?}", w.preview);
    b.click("Try on robot");
    assert_eq!(b.moves().len(), 1);
    assert!(b.app.writer.is_some() && b.app.book().names().iter().all(|n| n != "draft"), "nothing is saved yet");
    b.text_in("name", "wiggle");
    b.click("Save");
    assert_eq!(text_of(&b, "wiggle").as_deref(), Some(WIGGLE));
    b.click("macro wiggle");
    assert_eq!(b.moves().last().unwrap(), "wiggle");
    b.click("New");
    b.text("F0.1");
    b.click("Cancel");
    assert!(b.app.writer.is_none() && b.place("Go").is_some());
}

#[test]
fn a_bad_token_is_named_in_the_summary() {
    let mut b = droid(false);
    b.click("New");
    b.text("F0.3 X1 L90\n");
    assert!(writer(&b).summary.contains(r#"token 2 "X1""#) && !writer(&b).ok, "{}", writer(&b).summary);
    assert_eq!(writer(&b).preview, Preview::Empty);
    b.text_in("name", "bad");
    b.click("Save");
    assert!(writer(&b).summary.contains(r#"token 2 "X1""#), "Save is refused with the same reason");
    assert!(text_of(&b, "bad").is_none());
    b.click("tab Sound");
    b.text_in("text", &"\u{8}".repeat(20));
    b.text("C5 H9\n");
    assert!(writer(&b).summary.contains("\"H9\""), "{}", writer(&b).summary);
}

#[test]
fn save_over_an_existing_name_asks_first() {
    let mut b = droid(false);
    saves(&mut b, "sq", "F0.1");
    b.click("New");
    b.text("F0.2");
    b.text_in("name", "sq");
    b.click("Save");
    assert!(writer(&b).summary.contains("replace sq?"), "{}", writer(&b).summary);
    // Anything in between (here a typed character) forgets the first click.
    b.text(" ");
    b.click("Save");
    assert_eq!(text_of(&b, "sq").as_deref(), Some("F0.1"), "asked again");
    b.click("Save");
    assert!(b.app.writer.is_none());
    assert_eq!(text_of(&b, "sq").as_deref(), Some("F0.2"));
}

#[test]
fn edit_opens_a_macro_and_delete_needs_two_clicks() {
    let mut b = droid(false);
    saves(&mut b, "zz", "F0.1");
    saves(&mut b, "zzz", "@zz F0.1");
    b.click("filter Moves");
    b.click(">");
    b.click("Edit");
    assert_eq!(fill(&b, "Edit"), PRESSED_FILL);
    b.click("macro zz");
    assert!(!b.app.edit, "edit mode is over once a macro opens");
    assert_eq!((writer(&b).name.as_str(), writer(&b).text.as_str()), ("zz", "F0.1"));
    b.click("Delete");
    assert!(writer(&b).delete_armed);
    b.click("Preview");
    b.click("Delete");
    assert!(b.app.writer.is_some(), "anything else in between leaves it");
    b.click("Delete");
    assert!(b.app.writer.is_none() && text_of(&b, "zz").is_none());
    assert!(b.note().contains("deleted zz") && b.note().contains("zzz"), "names what used it: {}", b.note());

    // A built-in opens as a copy to save under a new name.
    b.click("filter Sounds");
    b.click("Edit");
    b.click("macro happy");
    assert_eq!((writer(&b).name.as_str(), writer(&b).kind), ("happy-copy", Kind::Sound));
    assert!(b.place("Delete").is_none());
}

#[test]
fn rec_opens_what_was_driven_in_the_writer() {
    let mut b = droid(false);
    b.click("Rec");
    assert_eq!(fill(&b, "Rec"), STOP_FILL);
    b.click("Rec");
    assert_eq!(b.note(), "Rec: nothing was recorded");
    b.click("Rec");
    b.app.recorder().lock().unwrap().as_mut().unwrap().push("L30".into());
    b.text_in("MOVE", "F0.2 W1\n");
    b.click("macro nod");
    b.click("macro happy");
    b.click("Rec");
    assert_eq!(writer(&b).text, "L30 F0.2 W1 @nod \u{266a}happy");
    assert_eq!((writer(&b).ok, b.app.focus), (true, Some(Field::Name)), "{}", writer(&b).summary);
}

#[test]
fn filters_and_pages() {
    let mut b = droid(false);
    for i in 1..=9 {
        saves(&mut b, &format!("m{i}"), "F0.1");
    }
    assert_eq!(page(&b), "page 1 of 3 \u{b7} 20 macros");
    assert_eq!(shown(&b), ["happy", "sad", "alarm", "nod", "shake", "m1", "m2", "m3"], "pins first, then the saved ones A to Z");
    b.click(">");
    assert_eq!(shown(&b), ["m4", "m5", "m6", "m7", "m8", "m9", "confused", "curious"]);
    b.click(">");
    assert_eq!(shown(&b), ["excited", "hello", "look-around", "twinkle"]);
    b.click(">");
    assert_eq!(page(&b), "page 3 of 3 \u{b7} 20 macros", "the last page stays");
    b.click("filter Letters");
    assert_eq!(page(&b), "page 1 of 5 \u{b7} 37 macros", "a filter goes back to page 1");
    assert_eq!(shown(&b)[0], "0", "digits sort before letters");
    b.click("<");
    assert_eq!(page(&b), "page 1 of 5 \u{b7} 37 macros");
    b.click("filter Sounds");
    assert_eq!(shown(&b), ["happy", "sad", "alarm", "curious", "twinkle"]);
    assert_eq!([fill(&b, "filter Sounds"), fill(&b, "filter Moves")], [PRESSED_FILL, ROW_BUTTON_FILL]);

    // A pin brings one to the first page; a draft is pinned once it is saved.
    b.click("filter Moves");
    b.click(">");
    b.click("Edit");
    b.click("macro m9");
    b.click("Pin");
    assert!(writer(&b).pinned(&b.app.book()));
    b.click("Cancel");
    b.click("New");
    b.text("F0.1");
    b.text_in("name", "aa");
    b.click("Pin");
    b.click("Save");
    b.click("filter All");
    assert_eq!(shown(&b), ["happy", "sad", "alarm", "nod", "shake", "m9", "aa", "m1"], "in the order pinned");
}

#[test]
fn a_saved_sound_may_last_10_s_and_shows_one_bar_a_note() {
    let mut b = droid(false);
    b.click("New");
    b.click("tab Sound");
    b.text_in("text", "C5 C5 G5 G5 A5 A5 G5:2 /normal\n");
    assert_eq!(writer(&b).summary, "7 notes \u{b7} 2.0 s");
    let preview = preview_rect(FULL);
    let Preview::Notes(notes) = &writer(&b).preview else { panic!("a piano roll") };
    let bars = piano_bars(notes, preview);
    assert_eq!(bars.len(), 7);
    assert_eq!(bars[0].1, bars[1].1, "the same note on the same row");
    assert!(bars[2].1 < bars[0].1 && bars[4].1 < bars[2].1, "higher notes higher up: {bars:?}");
    assert!(bars[6].2 > bars[5].2 * 3 / 2, "G5:2 is twice as long");
    assert!(bars.windows(2).all(|w| w[0].0 + w[0].2 <= w[1].0), "left to right in time");
    assert_eq!(piano_bars(&parse_notes("C5 - C5").unwrap().notes, preview).len(), 2, "a rest has no bar");
    let picture = b.picture();
    assert!(count(&picture, preview, BAR) > 200);
    // The pitches are named left of the bars, and the length under them.
    let left = (preview.0 + 4, preview.1 + 24, 40, preview.3 - 30);
    let bottom = (preview.0 + 44, preview.1 + preview.3 - 22, preview.2 - 50, 18);
    assert!(count(&picture, left, ROW_LABEL) > 60 && count(&picture, bottom, ROW_LABEL) > 60);
    assert_eq!(count(&picture, left, BAR), 0);
    assert_eq!([72, 66, 96].map(note_name), ["C5", "F#4", "C7"]);

    b.text(&"\u{8}".repeat(40));
    b.text(&["C5"; 40].join(" "));
    b.text_in("name", "long");
    b.click("Preview");
    assert_eq!(writer(&b).summary, "40 notes \u{b7} 10.0 s");
    b.click("Save");
    assert!(text_of(&b, "long").is_some());
}

#[test]
fn new_over_an_unsaved_draft_asks_first() {
    let mut b = droid(false);
    b.click("New");
    b.click("New");
    assert_eq!(b.note(), "", "an empty draft is not asked about");
    b.text("F0.3 L90");
    b.click("New");
    assert_eq!(writer(&b).text, "F0.3 L90", "the draft stays");
    assert!(b.note().contains("click New again"));
    b.click("New");
    assert_eq!(writer(&b).text, "", "dropped on the second click");
    b.text("F0.1");
    b.click("New");
    b.click("Preview");
    b.click("New");
    assert_eq!(writer(&b).text, "F0.1", "anything in between forgets the first click");
    assert!(!b.app.open_tune("keys 0:C4".into()), "nor does a tune take its place");
}

#[test]
fn the_path_shows_where_it_starts_and_ends() {
    let mut b = droid(false);
    b.click("New");
    b.text("F0.3\n");
    let (picture, preview) = (b.picture(), preview_rect(FULL));
    // A dot of 7x7 and a letter each.
    assert!(count(&picture, preview, START) > 49 + 10 && count(&picture, preview, END) > 49 + 10);
}

#[test]
fn a_line_with_the_focus_keeps_its_end_in_view_and_inside() {
    let mut b = droid(false);
    let ink: Color = [230, 230, 160, 255];
    let corner = |b: &Bench<Macros>, name| {
        let (x, y, ..) = b.place(name).unwrap();
        pixel(&b.picture(), (x, y))
    };
    b.text_in("MOVE", &"F0.1 ".repeat(50));
    assert_eq!(b.app.move_text.chars().count(), LINE_MAX);
    assert_eq!([corner(&b, "MOVE"), corner(&b, "NOTES")], [FOCUS_OUTLINE, OUTLINE]);
    let ((x, y, w, h), go) = (b.place("MOVE").unwrap(), b.place("Go").unwrap());
    let picture = b.picture();
    assert!(count(&picture, (x, y, w, h), ink) > 300);
    assert_eq!(count(&picture, (x + w, y, go.0 + go.2 - x - w, h), ink), 0, "nothing spills to the right");
    b.click("New");
    b.text(&"F0.1 ".repeat(100));
    let (x, y, w, h) = b.place("text").unwrap();
    let picture = b.picture();
    assert!(count(&picture, (x, y, w, h), ink) > 300);
    assert_eq!(count(&picture, (x, y + h, w, 4), ink), 0, "nor below");
    assert_eq!(pixel(&picture, (x + 4, y + 4)), FIELD_FILL);
}

#[test]
fn every_button_is_apart_from_the_others_at_any_size() {
    for scale in [FULL, Scale { width: 1024, height: 576 }, Scale { width: 1920, height: 1080 }] {
        for pan_tilts in [false, true] {
            let mut b = droid(pan_tilts);
            b.app.scale = scale;
            for open in [false, true] {
                if open {
                    b.click("New");
                    b.text("F0.1\n");
                }
                let hits = b.app.paint(&mut Canvas::new(&mut [], 0));
                assert!(hits.len() > 18);
                for (i, ((x, y, w, h), button)) in hits.iter().enumerate() {
                    assert!(w * 1280 / scale.width >= 79 && h * 720 / scale.height >= 27, "{button:?} is big enough");
                    for (other, name) in &hits[i + 1..] {
                        let apart = other.0 >= x + w || x >= &(other.0 + other.2) || other.1 >= y + h || y >= &(other.1 + other.3);
                        assert!(apart, "{button:?} and {name:?}");
                    }
                    let clear = !contains(preview_rect(scale), (*x, *y)) && !contains(preview_rect(scale), (x + w - 1, y + h - 1));
                    assert!(!open || clear, "{button:?} is clear of the preview");
                }
            }
        }
    }
}
