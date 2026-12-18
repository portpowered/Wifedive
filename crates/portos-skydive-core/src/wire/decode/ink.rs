//! `computer.ink` and the previews of a `computer.commands` update, as the reference decodes them
//! (plan 8.5, M8): the `Tool` and `Gesture` enums, a finite positive `size` and `speed`, and the
//! preview `begin`/`delta` fields.

use super::super::json::Val;
use super::super::types::{Ink, InkStyle, RejectReason, Rejected, UpdateOp};
use super::commands::{CmdErr, cmd_opt_str, finite, num, point_strings, points};
use super::{Obj, present, rej};
use crate::bounded::BumpArena;

/// Reference tools plus the plan’s eraser alias.
const INK_TOOLS: [&str; 12] = ["erase", "pen", "pen2", "pen3", "pen4", "pen5", "pen6", "pen7", "bg", "eraser", "selection", "text1"];
/// Reference gestures plus the explicit selection outline spelling.
const INK_GESTURES: [&str; 11] = ["outline", "stroke", "hold", "lift", "move", "down", "on", "off", "copy", "cut", "paste"];

/// Whether `v` is a string equal to one of `allowed`.
fn is_one_of(v: Val<'_>, allowed: &[&str]) -> bool {
    v.as_str().is_some_and(|s| allowed.iter().any(|a| s.eq_str(a)))
}

/// What the reference's `Ink` decoder requires, allocation aside: `tool` from its enum and
/// well-formed `points` (`[]` allowed); and where given, `gesture` from its enum, string `color` and `text`,
/// and a finite positive `size` and `speed`.
fn ink_ok(c: &Obj<'_>, point_text: &mut [u8]) -> bool {
    let opt = |key: &str, ok: fn(Val<'_>) -> bool| present(c, key).is_none_or(ok);
    let positive = |v: Val<'_>| finite(v).is_some_and(|f| f > 0.0);
    present(c, "tool").is_some_and(|t| is_one_of(t, &INK_TOOLS))
        && present(c, "points").is_some_and(|v| point_strings(v, point_text))
        && opt("gesture", |g| is_one_of(g, &INK_GESTURES))
        && opt("color", |v| v.as_str().is_some())
        && opt("text", |v| v.as_str().is_some())
        && opt("size", positive)
        && opt("speed", positive)
}

/// `computer.ink`.
pub(super) fn ink<const N: usize>(c: &Obj<'_>, arena: &mut BumpArena<N>, point_text: &mut [u8]) -> Result<Ink, CmdErr> {
    if !ink_ok(c, point_text) {
        return Err(CmdErr::Bad);
    }
    Ok(Ink {
        tool: cmd_opt_str(c, "tool", arena)?,
        points: points(c, arena, point_text)?,
        gesture: cmd_opt_str(c, "gesture", arena)?,
        color: cmd_opt_str(c, "color", arena)?,
        style: InkStyle::new(num(c, "size")?, num(c, "speed")?),
        text: cmd_opt_str(c, "text", arena)?,
    })
}

/// The preview fields of update `u`, checked as the reference decodes them, by operation; a field
/// it cannot read fails the whole batch (`BadBatch`, through `batch_rejected`). Returns whether the
/// update begins typing: a `begin` of `computer.text` (the reference's `beginsTyping`).
///
/// `field` is optional, on a `delta` too, as in the reference (we are never stricter than it about
/// what the real server sends: the recordings strip `field`, so they cannot show it always comes);
/// where given it is a string, and `"points"` needs `append` as point strings and `"text"` an
/// optional string `append`. `command_type` is a string; with `"computer.ink"` the `preview` is an
/// `Ink`, required, whose points are point strings; otherwise any object (the recordings keep only that a
/// preview was there, `{}`).
pub(super) fn preview(u: &Obj<'_>, op: UpdateOp, point_text: &mut [u8]) -> Result<bool, Rejected> {
    let bad = |f| rej(RejectReason::BadField(f));
    // An omitted `field` passes, as in the reference; one that is there, `null` included, is a string.
    if let Some(f) = u.get("field") {
        let f = f.as_str().ok_or(bad("updates[].field"))?;
        let append = present(u, "append");
        let ok = if f.eq_str("points") {
            append.is_some_and(|v| point_strings(v, point_text))
        } else {
            !f.eq_str("text") || append.is_none_or(|a| a.as_str().is_some())
        };
        if !ok {
            return Err(bad("updates[].append"));
        }
    }
    let kind = present(u, "command_type").map(|k| k.as_str().ok_or(bad("updates[].command_type"))).transpose()?;
    let is = |want: &str| kind.is_some_and(|k| k.eq_str(want));
    let preview = present(u, "preview").map(|p| p.object().ok_or(bad("updates[].preview"))).transpose()?;
    if is("computer.ink") {
        // The reference decodes an ink update's preview as a required `Ink`.
        let p = preview.ok_or(bad("updates[].preview"))?;
        if !ink_ok(&p, point_text) {
            return Err(bad("updates[].preview"));
        }
    }
    Ok(op == UpdateOp::Begin && is("computer.text"))
}
