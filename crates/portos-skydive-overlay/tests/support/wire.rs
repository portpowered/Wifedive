//! Wire round trips: an overlay command as the server sends it (`computer.commands`), decoded by
//! the core's own decoder, and read back into an overlay command. The angle position comes from the caller.

use portos_skydive_core::bounded::BumpArena;
use portos_skydive_core::wire::decode_text;
use portos_skydive_core::wire::types::{Command, In, arena_str};
use portos_skydive_overlay::{Point, Pt};
use serde_json::{Value, json};

use super::{Owned, OwnedInk};

type Arena = BumpArena<65_536>;

/// The wire JSON of one command.
fn wire(c: &Owned) -> Value {
    match c {
        Owned::Clear => json!({"type": "computer.annotations.clear"}),
        Owned::Angle(_, degrees) => json!({"type": "computer.angle", "degrees": degrees}),
        Owned::Ink(i) => {
            let points: Vec<String> = i
                .points
                .iter()
                .map(|p| match p {
                    Pt::Abs(p) => format!("{},{}", p.x, p.y),
                    Pt::Rel(p) => format!("{:+},{}", p.x, p.y),
                })
                .collect();
            let mut v = json!({"type": "computer.ink", "tool": i.tool, "points": points});
            for (k, f) in [("gesture", &i.gesture), ("color", &i.color), ("text", &i.text)] {
                if let Some(s) = f {
                    v[k] = json!(s);
                }
            }
            if let Some(speed) = i.speed {
                v["speed"] = json!(speed);
            }
            if let Some(size) = i.size {
                v["size"] = json!(size);
            }
            v
        }
    }
}

/// `c` sent through the core decoder and read back; panics if the decoder refused it or the round
/// trip changed it.
pub fn through_decoder(c: &Owned) -> Owned {
    let text = json!({"type": "computer.commands", "batch_seq": 1, "updates": [
        {"op": "ready", "command_id": "c1", "command": wire(c)}
    ]})
    .to_string();
    let mut arena = Box::new(Arena::new());
    let In::Commands(batch) = decode_text(&text, &mut *arena).unwrap_or_else(|e| panic!("{text}: {e:?}")) else {
        panic!("{text}: not a command batch")
    };
    let update = batch.updates.iter(&arena).next().unwrap_or_else(|| panic!("{text}: no update"));
    let back = match update.command {
        Some(Command::Ink(ink)) => {
            let s = |r: Option<_>| r.map(|r| arena_str(&arena, r).to_string());
            Owned::Ink(OwnedInk {
                tool: s(ink.tool).unwrap_or_default(),
                gesture: s(ink.gesture),
                points: ink
                    .points
                    .marked_in(arena.read())
                    .map(|(p, relative)| {
                        let point = Point::new(p.x, p.y);
                        if relative { Pt::Rel(point) } else { Pt::Abs(point) }
                    })
                    .collect(),
                color: s(ink.color),
                size: ink.style.size(),
                text: s(ink.text),
                speed: ink.style.speed(),
            })
        }
        Some(Command::Angle { degrees }) => Owned::Angle(if let Owned::Angle(at, _) = c { *at } else { Point::default() }, degrees),
        Some(Command::AnnotationsClear) => Owned::Clear,
        other => panic!("{text}: decoded as {other:?}"),
    };
    assert!(same(&back, c), "the round trip through the decoder changed the command: {c:?} came back as {back:?}");
    back
}

/// Equal, with numbers equal to the last bit or two: the core's number parser may round the last
/// bit differently from Rust's.
fn same(a: &Owned, b: &Owned) -> bool {
    let close = |x: f64, y: f64| (x - y).abs() <= y.abs() * 1e-12;
    match (a, b) {
        (Owned::Ink(a), Owned::Ink(b)) => {
            let sizes = match (a.size, b.size) {
                (Some(x), Some(y)) => close(x, y),
                (x, y) => x == y,
            };
            let speeds = match (a.speed, b.speed) {
                (Some(x), Some(y)) => close(x, y),
                (x, y) => x == y,
            };
            sizes
                && speeds
                && format!("{:?}", OwnedInk { size: None, speed: None, ..a.clone() })
                    == format!("{:?}", OwnedInk { size: None, speed: None, ..b.clone() })
        }
        (Owned::Angle(p, x), Owned::Angle(q, y)) => p == q && close(*x, *y),
        (Owned::Clear, Owned::Clear) => true,
        _ => false,
    }
}
