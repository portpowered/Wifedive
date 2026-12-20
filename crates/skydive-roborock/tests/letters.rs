//! The driving letter font (spec 3.5): every letter ends at the next letter's start within the
//! robot's limits, P is the spec's P, the trail the moves leave covers the letter's strokes (also
//! for the word PORTOS at full and half size), and `assets/letters.json` is up to date.

use std::f64::consts::FRAC_PI_2;
use std::path::Path;

use skydive_roborock::controls::Resolver;
use skydive_roborock::letters::{self, GLYPHS, Stroke, advance, compile, font, name, outline, strokes, text};
use skydive_roborock::line::{Item, Limits};
use skydive_roborock::macros::Book;
use skydive_roborock::{Bounds, MoveCmd};
use skydive_sim::{overlap, trail};

/// The simulator's limits (the Roborock's: 0.3 m/s, 1.57 rad/s, 100 ms steps).
fn sim() -> Limits {
    Limits::from(&Bounds::default())
}

/// Other routes: the spec table's (0.8 rad/s, 0.5 s steps), Port OS's new (50 ms steps) and today's
/// whole seconds.
fn routes() -> Vec<Limits> {
    vec![
        sim(),
        Limits { max_velocity: 0.3, max_omega: 0.8, min_ms: 500, max_ms: 5000, step_ms: 500 },
        Limits { max_velocity: 0.3, max_omega: 1.0, min_ms: 100, max_ms: 5000, step_ms: 50 },
        Limits { max_velocity: 0.3, max_omega: 0.8, min_ms: 1000, max_ms: 5000, step_ms: 1000 },
    ]
}

fn triples(moves: &[MoveCmd]) -> Vec<[f64; 3]> {
    moves.iter().map(|m| [m.velocity, m.omega, f64::from(m.duration_ms)]).collect()
}

/// Where the moves end, exactly: (x, y, heading in degrees), from (0, 0) facing up.
fn end_pose(moves: &[MoveCmd]) -> (f64, f64, f64) {
    let (mut x, mut y, mut h) = (0.0_f64, 0.0_f64, FRAC_PI_2);
    for m in moves {
        let t = f64::from(m.duration_ms) / 1000.0;
        if m.omega == 0.0 {
            x += m.velocity * t * h.cos();
            y += m.velocity * t * h.sin();
        } else {
            let h1 = h + m.omega * t;
            x += m.velocity / m.omega * (h1.sin() - h.sin());
            y -= m.velocity / m.omega * (h1.cos() - h.cos());
            h = h1;
        }
    }
    (x, y, h.to_degrees())
}

fn degrees_off(a: f64, b: f64) -> f64 {
    let d = (a - b).rem_euclid(360.0);
    d.min(360.0 - d)
}

#[test]
fn every_letter_ends_at_the_next_start() {
    assert_eq!(GLYPHS.chars().count(), 37, "A-Z, 0-9 and gap");
    for limits in routes() {
        for c in GLYPHS.chars() {
            let s = strokes(c).unwrap_or_else(|| panic!("{c:?} has no strokes"));
            let (x, y, h) = end_pose(&compile(&s, &limits));
            let want = advance(c).unwrap_or(f64::NAN);
            assert!((x - want).abs() < 0.01 && y.abs() < 0.01, "{c:?} ends at ({x:.3}, {y:.3}), want ({want}, 0) on {limits:?}");
            assert!(degrees_off(h, 90.0) < 1.0, "{c:?} ends facing {h:.2} degrees on {limits:?}");
        }
    }
    assert_eq!(strokes('#'), None);
    assert_eq!(strokes('p'), strokes('P'), "lower case is the capital");
}

#[test]
fn every_move_within_limits() {
    for limits in routes() {
        for c in GLYPHS.chars() {
            let moves = compile(&strokes(c).unwrap_or_default(), &limits);
            let total: u32 = moves.iter().map(|m| m.duration_ms).sum();
            assert!(total <= 60_000, "{c:?} drives {total} ms on {limits:?}");
            for m in &moves {
                assert!(m.velocity.abs() <= limits.max_velocity + 1e-9 && m.omega.abs() <= limits.max_omega + 1e-9, "{c:?}: {m:?}");
                assert!((limits.min_ms..=limits.max_ms).contains(&m.duration_ms), "{c:?}: {m:?} on {limits:?}");
                assert_eq!(m.duration_ms % limits.step_ms, 0, "{c:?}: {m:?} on {limits:?}");
            }
        }
    }
}

#[test]
fn p_matches_the_spec() {
    let p = strokes('P').unwrap_or_default();
    assert_eq!(text(&p).as_deref(), Some("F0.6 R90 F0.1 AR0.15 AR0.15 F0.1 L90 F0.3 L90 F0.45 L90"));
    let length: f64 = p
        .iter()
        .map(|s| match *s {
            Stroke::Line { len_m, .. } => len_m.abs(),
            Stroke::Arc { radius_m, sweep_deg } => radius_m * sweep_deg.to_radians().abs(),
        })
        .sum();
    assert!((length - 2.0).abs() < 0.05, "about 2 m of driving: {length}");
    // The spec table's route (0.3 m/s, 0.8 rad/s, 0.5 s steps): about 15 s.
    let table = routes()[1];
    let secs = f64::from(compile(&p, &table).iter().map(|m| m.duration_ms).sum::<u32>()) / 1000.0;
    assert!((12.0..=18.0).contains(&secs), "P takes {secs} s");
    // The font macro plays the same moves as the strokes compile to.
    let fonts = font(&sim());
    let macro_p = fonts.iter().find(|m| m.name == "P").map(skydive_roborock::macros::Macro::move_cmds);
    assert_eq!(macro_p, Some(compile(&p, &sim())));
    assert!(fonts.iter().all(|m| m.builtin && m.is_letter()), "built in, under the Letters filter");
    assert_eq!(fonts.len(), 37);
    assert!(fonts.iter().any(|m| m.name == "gap"));
}

#[test]
fn trail_overlap_at_least_0_7() {
    for c in GLYPHS.chars().filter(|c| *c != ' ') {
        let s = strokes(c).unwrap_or_default();
        let driven = trail(&triples(&compile(&s, &sim())));
        let o = overlap(&driven, &outline(&s), 0.05);
        assert!(o >= 0.7, "{c:?}: overlap {o:.3}");
    }
}

/// The word's moves played through a book of the font, as the queue would get them.
fn word_moves(book: &Book, line: &str) -> Vec<MoveCmd> {
    let items = book.expand(line).unwrap_or_else(|e| unreachable!("{line}: {e}"));
    items.into_iter().filter_map(|i| if let Item::Move(m) = i { Some(m) } else { None }).collect()
}

/// The letters' outlines laid side by side at `scale`.
fn word_outline(word: &str, scale: f64) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let mut x0 = 0.0;
    for c in word.chars() {
        out.extend(outline(&strokes(c).unwrap_or_default()).into_iter().map(|(x, y)| (x0 + x * scale, y * scale)));
        x0 += advance(c).unwrap_or(0.0) * scale;
    }
    out
}

#[test]
fn portos_at_full_and_half_size() {
    let mut book = Book::new(font(&sim()));
    let portos = book.draft_moves("PORTOS", "@P @O @R @T @gap @O @S").unwrap_or_else(|e| panic!("{e}"));
    book.save(portos, false).unwrap_or_else(|e| panic!("{e}"));
    for (scale, line, width) in [(1.0, "@PORTOS", 3.45), (0.5, "@PORTOS*0.5", 1.725)] {
        let moves = word_moves(&book, line);
        let secs = f64::from(moves.iter().map(|m| m.duration_ms).sum::<u32>()) / 1000.0;
        assert!(secs <= 120.0, "{line} takes {secs} s");
        let (x, y, h) = end_pose(&moves);
        assert!((x - width).abs() < 0.02 && y.abs() < 0.02 && degrees_off(h, 90.0) < 1.0, "{line} ends at ({x}, {y}) facing {h}");
        let o = overlap(&trail(&triples(&moves)), &word_outline("PORT OS", scale), 0.05);
        assert!(o >= 0.7, "{line}: overlap {o:.3}");
    }
}

#[test]
fn a_letter_played_from_the_book_ends_where_its_strokes_do() {
    // What the queue gets for `@P` is what was compiled from P's strokes, on every route.
    for limits in routes() {
        let mut book = Book::new(font(&limits));
        book.set_limits(limits);
        for c in GLYPHS.chars() {
            let want = end_pose(&compile(&strokes(c).unwrap_or_default(), &limits));
            let items = book.moves(&name(c), 1.0).unwrap_or_else(|e| unreachable!("{c:?}: {e}"));
            let played: Vec<MoveCmd> = items.into_iter().filter_map(|i| if let Item::Move(m) = i { Some(m) } else { None }).collect();
            let got = end_pose(&played);
            let off = (got.0 - want.0).hypot(got.1 - want.1);
            assert!(off < 0.01 && degrees_off(got.2, want.2) < 1.0, "{c:?} on {limits:?}: ends {got:?}, strokes end {want:?}");
        }
    }
}

#[test]
fn letters_json_is_up_to_date() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets").join("letters.json");
    let want = letters::font_json();
    if std::env::var_os("SKYDIVE_UPDATE_FONT").is_some() {
        std::fs::write(&path, &want).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    }
    let have = std::fs::read_to_string(&path).unwrap_or_default().replace("\r\n", "\n");
    assert!(have == want, "assets/letters.json is out of date: run SKYDIVE_UPDATE_FONT=1 cargo test -p skydive-roborock --test letters");
}
