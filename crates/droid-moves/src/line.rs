//! The move line: a typed line of tokens, each one or more robot moves (spec 3.3).
//!
//! ```text
//! F0.6   forward 0.6 m          B0.3   back 0.3 m
//! L45    turn left 45 degrees   R90    turn right 90 degrees
//! U20    tilt up 20 degrees     D20    tilt down 20 degrees (a pan-tilt camera only)
//! AL0.5  quarter-circle arc to the left with radius 0.5 m (AR to the right)
//! M0.2,0,0.5  one raw robot move: velocity m/s, omega rad/s, seconds
//! W2     wait 2 s               @square  a saved macro (@name*0.5 scales it)
//! ♪twinkle  a saved sound
//! ```
//!
//! The rule for F, B, L, R and the arcs: take the shortest time that fits within the limits, round
//! it up to the route's step, and lower the speed so the move lands exactly. One move holds at most
//! `max_ms`: a longer one is split. A bad token refuses the whole line. Pure functions, no I/O.

use std::f64::consts::FRAC_PI_2;
use std::fmt;

use skydive_sim::Bounds;

use crate::robot::MoveCmd;

/// At most this many tokens in one line.
pub const MAX_TOKENS: usize = 12;
/// The longest wait one `W` token may ask for, in milliseconds.
pub const MAX_WAIT_MS: u32 = 60_000;
/// The longest one move token (F, B, L, R, AL, AR) may drive, in milliseconds: a longer one is
/// refused before it is fitted.
pub const MAX_TOKEN_MS: u32 = 60_000;
/// The most items (moves, waits, sounds and the macros that hold them) one line or macro may come
/// to as its macros are looked up: a wide nest of short macros is refused before it fans out.
pub const MAX_EXPANDED: usize = 4096;
/// The most one `U` or `D` token may tilt, in degrees: from straight down to straight up.
pub const MAX_TILT_DEG: f64 = 180.0;

/// Why a line or macro past [`MAX_EXPANDED`] is refused.
#[must_use]
pub fn too_long_expanded() -> String {
    format!("too long: more than {MAX_EXPANDED} moves, waits and sounds once its macros are played")
}

/// What a move may be: the fastest speed and turn rate (either way), the shortest and longest
/// duration, and the step every duration is a multiple of.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    pub max_velocity: f64,
    pub max_omega: f64,
    pub min_ms: u32,
    pub max_ms: u32,
    pub step_ms: u32,
}

impl From<&Bounds> for Limits {
    /// The robot's bounds as limits: the slower of the two directions, durations rounded inwards to
    /// the increment.
    fn from(b: &Bounds) -> Limits {
        let either_way = |min: f64, max: f64| if min < 0.0 { max.min(-min) } else { max }.max(0.0);
        let step_ms = b.duration_increment_ms.max(1);
        let min_ms = b.min_duration_ms.div_ceil(step_ms).max(1) * step_ms;
        let max_ms = (b.max_duration_ms / step_ms * step_ms).max(min_ms);
        Limits {
            max_velocity: either_way(b.min_velocity, b.max_velocity),
            max_omega: either_way(b.min_omega, b.max_omega),
            min_ms,
            max_ms,
            step_ms,
        }
    }
}

/// One thing a line asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// A robot move.
    Move(MoveCmd),
    /// Do nothing for this many milliseconds.
    Wait(u32),
    /// A saved macro, its moves scaled by `scale`.
    Macro { name: String, scale: f64 },
    /// A saved sound.
    Sound(String),
    /// Tilt a pan-tilt camera by this many degrees, positive up. A robot refuses it.
    Tilt(f64),
}

/// Why a line was refused: the first bad token (`index` counts from 0) and what is wrong with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineError {
    pub index: usize,
    pub token: String,
    pub reason: String,
}

impl fmt::Display for LineError {
    /// `token 3 "F9x": <reason>`, counting tokens from 1 as people do.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "token {} {:?}: {}", self.index + 1, self.token, self.reason)
    }
}

impl std::error::Error for LineError {}

/// Reads a whole line: at most [`MAX_TOKENS`] tokens separated by white space. An empty line asks
/// for nothing.
///
/// # Errors
/// The first token that is not a move, a wait, a macro or a sound, or the 13th token.
pub fn parse_line(text: &str, limits: &Limits) -> Result<Vec<Item>, LineError> {
    let mut items = Vec::new();
    for (index, tok) in text.split_whitespace().enumerate() {
        let refuse = |reason: String| LineError { index, token: tok.to_owned(), reason };
        if index >= MAX_TOKENS {
            return Err(refuse(format!("a line holds at most {MAX_TOKENS} tokens")));
        }
        items.extend(compile_token(tok, limits).map_err(refuse)?);
    }
    Ok(items)
}

/// One token's items.
///
/// # Errors
/// Why the token is not a move, a wait, a macro or a sound.
pub fn compile_token(tok: &str, limits: &Limits) -> Result<Vec<Item>, String> {
    if let Some(rest) = tok.strip_prefix('@') {
        return macro_token(rest);
    }
    if let Some(name) = tok.strip_prefix('♪') {
        if !is_name(name) {
            return Err("expected a sound's name after ♪".into());
        }
        return Ok(vec![Item::Sound(name.to_owned())]);
    }
    let upper = tok.to_ascii_uppercase();
    let (head, arg) = upper.split_at(upper.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(upper.len()));
    let moves = |d: f64, a: f64| {
        within_a_minute(d, a, limits)?;
        Ok(fit(d, a, limits).into_iter().map(Item::Move).collect())
    };
    match head {
        "F" => moves(positive(arg, "metres")?, 0.0),
        "B" => moves(-positive(arg, "metres")?, 0.0),
        "L" => moves(0.0, positive(arg, "degrees")?.to_radians()),
        "R" => moves(0.0, -positive(arg, "degrees")?.to_radians()),
        "AL" | "AR" => {
            let radius = positive(arg, "metres of radius")?;
            let angle = if head == "AL" { FRAC_PI_2 } else { -FRAC_PI_2 };
            within_a_minute(radius * FRAC_PI_2, angle, limits)?;
            Ok(split_equally(&fit(radius * FRAC_PI_2, angle, limits), limits.step_ms).into_iter().map(Item::Move).collect())
        }
        "U" | "D" => {
            let degrees = positive(arg, "degrees")?;
            if degrees > MAX_TILT_DEG {
                return Err(format!("a tilt is at most {MAX_TILT_DEG}°"));
            }
            Ok(vec![Item::Tilt(if head == "U" { degrees } else { -degrees })])
        }
        "M" => raw_move(arg, limits).map(|m| vec![Item::Move(m)]),
        "W" => {
            let secs = number(arg, "seconds")?;
            let ms = secs * 1000.0;
            if !(0.0..=f64::from(MAX_WAIT_MS)).contains(&ms) {
                return Err(format!("a wait is 0 to {} s", MAX_WAIT_MS / 1000));
            }
            Ok(vec![Item::Wait(whole_ms(ms))])
        }
        _ => Err("expected F, B, L, R, AL, AR, U, D, M, W, @name or ♪name".into()),
    }
}

/// The shortest time, in seconds, the limits allow for `distance_m` and `angle_rad` (infinite for
/// a robot that cannot drive or turn at all).
fn shortest_secs(distance_m: f64, angle_rad: f64, limits: &Limits) -> f64 {
    let secs = |amount: f64, max: f64| if amount == 0.0 { 0.0 } else { amount.abs() / max };
    secs(distance_m, limits.max_velocity).max(secs(angle_rad, limits.max_omega))
}

/// Refuses a move token that would drive longer than [`MAX_TOKEN_MS`].
fn within_a_minute(distance_m: f64, angle_rad: f64, limits: &Limits) -> Result<(), String> {
    let shortest = shortest_secs(distance_m, angle_rad, limits);
    if shortest * 1000.0 > f64::from(MAX_TOKEN_MS) + 1e-6 {
        let shown = if shortest.is_finite() && shortest < 1e6 { format!("{shortest:.1} s") } else { "for ever".to_owned() };
        return Err(format!("too far: it drives {shown}, at most {} s", MAX_TOKEN_MS / 1000));
    }
    Ok(())
}

/// The moves that cover `distance_m` (negative is backwards) while turning `angle_rad` (positive is
/// left) in the shortest time the limits allow, rounded up to the step, at the speed that lands
/// exactly, split into moves of at most `max_ms`. Nothing to do is no moves, and so is anything
/// longer than [`MAX_TOKEN_MS`] (a token asking for it is refused before it gets here).
#[must_use]
pub fn fit(distance_m: f64, angle_rad: f64, limits: &Limits) -> Vec<MoveCmd> {
    if !(distance_m.is_finite() && angle_rad.is_finite()) || (distance_m == 0.0 && angle_rad == 0.0) {
        return Vec::new();
    }
    let step = limits.step_ms.max(1);
    let shortest = shortest_secs(distance_m, angle_rad, limits);
    if !shortest.is_finite() || shortest * 1000.0 > f64::from(MAX_TOKEN_MS) + 1e-6 {
        return Vec::new(); // a robot that cannot drive (or turn) at all, or far too far
    }
    // Whole steps, never below the shortest move; one more step if rounding left it too fast.
    let mut steps = whole_ms((shortest * 1000.0 / f64::from(step) - 1e-9).ceil()).max(1);
    steps = steps.max(limits.min_ms.div_ceil(step));
    let rates = |steps: u32| {
        let total = f64::from(steps) * f64::from(step) / 1000.0;
        (distance_m / total, angle_rad / total)
    };
    while steps < u32::MAX && {
        let (v, w) = rates(steps);
        v.abs() > limits.max_velocity || w.abs() > limits.max_omega
    } {
        steps = steps.saturating_add(1);
    }
    let (velocity, omega) = rates(steps);
    let total_ms = u64::from(steps) * u64::from(step);
    let max_ms = u64::from(limits.max_ms.max(limits.min_ms).max(step));
    let mut durations = Vec::new();
    let mut left = total_ms;
    while left > max_ms {
        durations.push(max_ms);
        left -= max_ms;
    }
    if left > 0 {
        // A last piece shorter than the shortest move borrows from the one before it.
        let min = u64::from(limits.min_ms);
        if left < min
            && let Some(last) = durations.last_mut()
        {
            *last -= min - left;
            left = min;
        }
        durations.push(left);
    }
    durations.into_iter().map(|ms| MoveCmd { velocity, omega, duration_ms: u32::try_from(ms).unwrap_or(u32::MAX) }).collect()
}

/// The same moves re-cut into as few pieces of nearly equal length (whole steps, longer ones first):
/// an arc is driven in equal parts.
fn split_equally(moves: &[MoveCmd], step_ms: u32) -> Vec<MoveCmd> {
    let (Some(first), true) = (moves.first(), moves.len() > 1) else {
        return moves.to_vec();
    };
    let total: u32 = moves.iter().map(|m| m.duration_ms).sum();
    let step = step_ms.max(1);
    let n = u32::try_from(moves.len()).unwrap_or(u32::MAX);
    let units = total / step;
    (0..n).map(|i| MoveCmd { duration_ms: (units / n + u32::from(i < units % n)) * step, ..*first }).collect()
}

/// `@name` or `@name*scale`.
fn macro_token(rest: &str) -> Result<Vec<Item>, String> {
    let (name, scale) = match rest.split_once('*') {
        Some((name, scale)) => (name, scale.parse::<f64>().map_err(|_| format!("`{scale}` is not a scale"))?),
        None => (rest, 1.0),
    };
    if !is_name(name) {
        return Err("expected a macro's name after @".into());
    }
    if !(scale.is_finite() && scale > 0.0 && scale <= 10.0) {
        return Err("a scale is more than 0 and at most 10".into());
    }
    Ok(vec![Item::Macro { name: name.to_owned(), scale }])
}

/// A macro or sound name: letters, digits, `-` and `_`.
fn is_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_')
}

/// `velocity,omega,seconds`: one move exactly as the robot takes it.
fn raw_move(arg: &str, limits: &Limits) -> Result<MoveCmd, String> {
    let parts: Vec<&str> = arg.split(',').collect();
    let [v, w, s] = parts.as_slice() else {
        return Err("expected M<velocity>,<omega>,<seconds>".into());
    };
    let (velocity, omega, secs) = (number(v, "m/s")?, number(w, "rad/s")?, number(s, "seconds")?);
    if velocity.abs() > limits.max_velocity + 1e-9 {
        return Err(format!("velocity {velocity} is faster than {} m/s", limits.max_velocity));
    }
    if omega.abs() > limits.max_omega + 1e-9 {
        return Err(format!("omega {omega} is faster than {} rad/s", limits.max_omega));
    }
    let ms = secs * 1000.0;
    let whole = whole_ms(ms);
    if (ms - f64::from(whole)).abs() > 1e-6
        || !(limits.min_ms..=limits.max_ms).contains(&whole)
        || !whole.is_multiple_of(limits.step_ms.max(1))
    {
        return Err(format!(
            "{secs} s is not a multiple of {} s from {} to {} s",
            f64::from(limits.step_ms) / 1000.0,
            f64::from(limits.min_ms) / 1000.0,
            f64::from(limits.max_ms) / 1000.0
        ));
    }
    Ok(MoveCmd { velocity, omega, duration_ms: whole })
}

fn number(text: &str, what: &str) -> Result<f64, String> {
    match text.parse::<f64>() {
        Ok(n) if n.is_finite() => Ok(n),
        _ => Err(format!("expected a number of {what}, not `{text}`")),
    }
}

fn positive(text: &str, what: &str) -> Result<f64, String> {
    let n = number(text, what)?;
    if n > 0.0 { Ok(n) } else { Err(format!("expected more than 0 {what}")) }
}

/// A non-negative number of milliseconds (already checked to fit) as a `u32`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn whole_ms(ms: f64) -> u32 {
    ms.round().clamp(0.0, f64::from(u32::MAX)) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(step: u32) -> Limits {
        Limits { max_velocity: 0.3, max_omega: 0.8, min_ms: step, max_ms: 5000, step_ms: step }
    }

    #[test]
    fn a_token_longer_than_a_minute_is_refused_before_it_is_fitted() {
        // These once looped for ever (F1e9, L1e12) or built hundreds of millions of moves (F1e7).
        let l = limits(500);
        for tok in ["F1e9", "B1e9", "L1e12", "R1e12", "F1e7", "AL1e9", "AR1e7", "F18.1"] {
            let e = compile_token(tok, &l).expect_err(tok);
            assert!(e.contains("at most 60 s"), "{tok}: {e}");
            let line = parse_line(&format!("F0.3 {tok}"), &l).expect_err(tok);
            assert_eq!((line.index, line.token.as_str()), (1, tok));
        }
        // 18 m at 0.3 m/s is exactly a minute: allowed, in moves of at most 5 s.
        let longest = moves("F18", &l);
        assert_eq!(longest.iter().map(|m| m.2).sum::<u32>(), MAX_TOKEN_MS);
        assert!(compile_token("W1e9", &l).is_err() && compile_token("@m*1e9", &l).is_err() && compile_token("M0.1,0,1e9", &l).is_err());
    }

    fn moves(tok: &str, l: &Limits) -> Vec<(f64, f64, u32)> {
        match compile_token(tok, l) {
            Ok(items) => items
                .into_iter()
                .map(|i| match i {
                    Item::Move(m) => (m.velocity, m.omega, m.duration_ms),
                    other => panic!("{tok}: not a move: {other:?}"),
                })
                .collect(),
            Err(e) => panic!("{tok}: refused: {e}"),
        }
    }

    fn assert_moves(tok: &str, l: &Limits, want: &[(f64, f64, u32)]) {
        let got = moves(tok, l);
        assert_eq!(got.len(), want.len(), "{tok}: {got:?}");
        for (g, w) in got.iter().zip(want) {
            assert!((g.0 - w.0).abs() < 1e-3 && (g.1 - w.1).abs() < 1e-3 && g.2 == w.2, "{tok}: got {got:?}, want {want:?}");
        }
    }

    #[test]
    fn u_and_d_tilt_up_and_down_within_half_a_turn() {
        let l = limits(500);
        assert_eq!(one("U20", &l), Item::Tilt(20.0));
        assert_eq!(one("d12.5", &l), Item::Tilt(-12.5));
        assert!(compile_token("U181", &l).is_err_and(|e| e.contains("at most 180")));
        assert!(compile_token("D", &l).is_err());
        assert!(compile_token("X1", &l).is_err_and(|e| e.contains("U, D")));
    }

    fn one(tok: &str, l: &Limits) -> Item {
        match compile_token(tok, l) {
            Ok(items) if items.len() == 1 => items.into_iter().next().unwrap_or(Item::Wait(0)),
            other => panic!("{tok}: {other:?}"),
        }
    }

    #[test]
    fn rows_of_the_table_on_a_half_second_route() {
        let l = limits(500);
        assert_moves("F0.6", &l, &[(0.3, 0.0, 2000)]);
        assert_moves("F0.5", &l, &[(0.25, 0.0, 2000)]);
        assert_moves("F0.1", &l, &[(0.2, 0.0, 500)]);
        assert_moves("B0.3", &l, &[(-0.3, 0.0, 1000)]);
        assert_moves("F2", &l, &[(0.2857, 0.0, 5000), (0.2857, 0.0, 2000)]);
        assert_moves("L45", &l, &[(0.0, 0.785, 1000)]);
        assert_moves("R90", &l, &[(0.0, -0.785, 2000)]);
        assert_moves("AL0.5", &l, &[(0.262, 0.524, 3000)]);
        assert_moves("AR0.5", &l, &[(0.262, -0.524, 3000)]);
        assert_moves("M0.2,0,0.5", &l, &[(0.2, 0.0, 500)]);
        assert_eq!(one("W2", &l), Item::Wait(2000));
        assert_eq!(one("@square", &l), Item::Macro { name: "square".into(), scale: 1.0 });
        assert_eq!(one("@PORTOS*0.5", &l), Item::Macro { name: "PORTOS".into(), scale: 0.5 });
        assert_eq!(one("♪twinkle", &l), Item::Sound("twinkle".into()));
    }

    #[test]
    fn lowercase_tokens_are_accepted() {
        let l = limits(500);
        assert_moves("f0.6", &l, &[(0.3, 0.0, 2000)]);
        assert_moves("al0.5", &l, &[(0.262, 0.524, 3000)]);
        assert_moves("m0.2,0,0.5", &l, &[(0.2, 0.0, 500)]);
        assert_eq!(one("w0.5", &l), Item::Wait(500));
    }

    #[test]
    fn whole_second_route() {
        assert_moves("F0.1", &limits(1000), &[(0.1, 0.0, 1000)]);
    }

    #[test]
    fn a_long_arc_is_split_equally() {
        // Radius 2: 3.14 m at 0.3 m/s is 10.47 s, so 10.5 s in three equal moves (not 5 + 5 + 0.5).
        let got = moves("AL2", &limits(500));
        assert_eq!(got.iter().map(|m| m.2).collect::<Vec<_>>(), [3500, 3500, 3500], "{got:?}");
        // Radius 2.05: 3.22 m is 10.73 s, so 11 s: 22 steps of 500 ms in three moves of 8, 7 and 7.
        let uneven = moves("AL2.05", &limits(500));
        assert_eq!(uneven.iter().map(|m| m.2).collect::<Vec<_>>(), [4000, 3500, 3500], "{uneven:?}");
        let (v, w) = (got[0].0, got[0].1);
        assert!(got.iter().all(|m| (m.0 - v).abs() < 1e-12 && (m.1 - w).abs() < 1e-12), "{got:?}");
        assert!((v / w - 2.0).abs() < 1e-9, "velocity / omega is the radius");
    }

    #[test]
    fn nothing_exceeds_the_limits() {
        for step in [100, 250, 500, 1000] {
            let l = limits(step);
            for cm in 1..=300 {
                let d = f64::from(cm) / 100.0;
                for deg in [0, 1, 5, 30, 45, 90, 179, 180, 360, 720] {
                    let a = f64::from(deg).to_radians();
                    for (dd, aa) in [(d, 0.0), (-d, 0.0), (0.0, a), (0.0, -a), (d, a), (-d, -a)] {
                        let ms = fit(dd, aa, &l);
                        if dd == 0.0 && aa == 0.0 {
                            assert_eq!(ms, Vec::new());
                            continue;
                        }
                        assert!(!ms.is_empty(), "{dd} {aa}");
                        let total: f64 = ms.iter().map(|m| f64::from(m.duration_ms) / 1000.0).sum();
                        let covered: f64 = ms.iter().map(|m| m.velocity * f64::from(m.duration_ms) / 1000.0).sum();
                        let turned: f64 = ms.iter().map(|m| m.omega * f64::from(m.duration_ms) / 1000.0).sum();
                        assert!((covered - dd).abs() < 1e-9 && (turned - aa).abs() < 1e-9, "lands exactly: {dd} {aa} {ms:?}");
                        assert!(total > 0.0);
                        for m in &ms {
                            assert!(m.velocity.abs() <= l.max_velocity, "{dd} {aa} {m:?}");
                            assert!(m.omega.abs() <= l.max_omega, "{dd} {aa} {m:?}");
                            assert_eq!(m.duration_ms % step, 0, "{dd} {aa} {m:?}");
                            assert!((l.min_ms..=l.max_ms).contains(&m.duration_ms), "{dd} {aa} {m:?}");
                        }
                    }
                }
            }
            for deg in 1..=720 {
                for m in fit(0.0, f64::from(deg).to_radians(), &l) {
                    assert!(m.omega.abs() <= l.max_omega && m.duration_ms % step == 0, "{deg}: {m:?}");
                    assert!((l.min_ms..=l.max_ms).contains(&m.duration_ms), "{deg}: {m:?}");
                }
            }
        }
    }

    #[test]
    fn a_bad_token_refuses_the_line() {
        let l = limits(500);
        let err = parse_line("F0.6 X1 L45", &l);
        assert!(matches!(&err, Err(LineError { index: 1, token, .. }) if token == "X1"), "{err:?}");
        let Err(err) = err else { unreachable!() };
        assert!(err.to_string().starts_with("token 2 \"X1\": "), "{err}");
        for bad in ["M0.5,0,1", "M0.2,0,0.3", "M0.2,0", "F", "F-1", "F0", "Lx", "AL0", "W-1", "@", "@a*0", "@a*x", "♪", "Z"] {
            assert!(compile_token(bad, &l).is_err(), "{bad} should be refused");
            assert!(parse_line(&format!("F0.6 {bad}"), &l).is_err_and(|e| e.index == 1), "{bad}");
        }
        let twelve = ["L10"; MAX_TOKENS].join(" ");
        assert_eq!(parse_line(&twelve, &l).map(|items| items.len()), Ok(MAX_TOKENS));
        let thirteen = vec!["L10"; MAX_TOKENS + 1].join(" ");
        let err = parse_line(&thirteen, &l);
        assert!(matches!(&err, Err(LineError { index: 12, .. })), "{err:?}");
    }

    #[test]
    fn a_line_keeps_its_order() {
        let l = limits(500);
        let items = parse_line("  F0.6 L45   W1 @square ♪happy ", &l);
        let items = items.unwrap_or_default();
        assert_eq!(items.len(), 5, "{items:?}");
        assert!(matches!(items[0], Item::Move(MoveCmd { duration_ms: 2000, .. })));
        assert!(matches!(items[1], Item::Move(MoveCmd { duration_ms: 1000, .. })));
        assert_eq!(items[2], Item::Wait(1000));
        assert_eq!(items[3], Item::Macro { name: "square".into(), scale: 1.0 });
        assert_eq!(items[4], Item::Sound("happy".into()));
        assert_eq!(parse_line("   ", &l), Ok(Vec::new()));
    }

    #[test]
    fn limits_come_from_the_bounds() {
        let b = Bounds {
            min_velocity: -0.2,
            max_velocity: 0.3,
            min_omega: -0.8,
            max_omega: 1.0,
            min_duration_ms: 1000,
            max_duration_ms: 5000,
            duration_increment_ms: 1000,
        };
        let l = Limits::from(&b);
        assert_eq!(l, Limits { max_velocity: 0.2, max_omega: 0.8, min_ms: 1000, max_ms: 5000, step_ms: 1000 });
        let odd = Bounds { min_duration_ms: 150, max_duration_ms: 1050, duration_increment_ms: 100, ..b };
        let l = Limits::from(&odd);
        assert_eq!((l.min_ms, l.max_ms, l.step_ms), (200, 1000, 100), "rounded inwards to the step");
        let l = Limits::from(&Bounds { duration_increment_ms: 0, min_duration_ms: 0, ..b });
        assert_eq!((l.min_ms, l.step_ms), (1, 1));
    }
}
