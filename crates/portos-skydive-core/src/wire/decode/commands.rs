//! `computer.commands` batches: each update's command, parsed into arena records.

use core::fmt::Write as _;

use super::super::json::Val;
use super::super::json::text::SHORT;
use super::super::types::{
    Command, CommandBatch, CommandUpdate, Coord, DrawForm, Key, Point, Points, RejectReason, Rejected, TaskAction, UpdateList, UpdateOp,
};
use super::{EVENT_MAX, Obj, capture, ink, present, rej, req_id, req_u64};
use crate::bounded::{ArenaRef, BumpArena};
use crate::ids::{BatchSeq, IdStr};

/// A batch the codec cannot read in full closes the session: every field rejection becomes
/// [`RejectReason::BadBatch`] (spec 2.3). An unknown op and a full arena keep their own reasons.
pub(super) const fn batch_rejected(r: Rejected) -> Rejected {
    match r.reason {
        RejectReason::MissingField(f) | RejectReason::BadField(f) => Rejected::new(RejectReason::BadBatch(f)),
        RejectReason::IdTooLong => Rejected::new(RejectReason::BadBatch("updates[].command_id")),
        RejectReason::InvalidJson
        | RejectReason::UnknownType
        | RejectReason::UnknownOp
        | RejectReason::ArenaFull
        | RejectReason::Oversized
        | RejectReason::BadBatch(_)
        | RejectReason::BadEvent(_) => r,
    }
}

pub(super) fn commands<const N: usize>(o: &Obj<'_>, arena: &mut BumpArena<N>) -> Result<CommandBatch, Rejected> {
    let batch_seq = BatchSeq(req_u64(o, "batch_seq", "batch_seq")?);
    let ups = present(o, "updates").ok_or(rej(RejectReason::MissingField("updates")))?;
    let ups = ups.as_array().ok_or(rej(RejectReason::BadField("updates")))?;
    let n = ups.items().count();
    let count = u16::try_from(n).map_err(|_| rej(RejectReason::BadField("updates")))?;
    let total = UpdateList::RECORD_LEN.checked_mul(n).ok_or(rej(RejectReason::ArenaFull))?;
    let at = arena.alloc_zeroed(total)?;
    // Reused across the batch. No decoded point can be longer than the capped wire text.
    #[expect(clippy::large_stack_arrays, reason = "point validation needs the wire cap without a heap or arena allocation")]
    let mut point_text = [0u8; EVENT_MAX];
    for (i, u) in ups.items().enumerate() {
        let upd = command_update(u, arena, &mut point_text)?;
        let mut rec = [0u8; UpdateList::RECORD_LEN];
        upd.write(&mut rec)?;
        let start = i.checked_mul(UpdateList::RECORD_LEN).ok_or(rej(RejectReason::ArenaFull))?;
        let end = start.checked_add(UpdateList::RECORD_LEN).ok_or(rej(RejectReason::ArenaFull))?;
        arena.get_mut(at).get_mut(start..end).ok_or(rej(RejectReason::ArenaFull))?.copy_from_slice(&rec);
    }
    Ok(CommandBatch { batch_seq, updates: UpdateList { at, count } })
}

fn command_update<const N: usize>(u: Val<'_>, arena: &mut BumpArena<N>, point_text: &mut [u8]) -> Result<CommandUpdate, Rejected> {
    let u = u.object().ok_or(rej(RejectReason::BadField("updates[]")))?;
    let u = &u;
    let mut buf = [0u8; SHORT];
    let op = present(u, "op").and_then(Val::as_str).map(|s| s.short(&mut buf));
    let op = match op {
        Some("ready") => UpdateOp::Ready,
        Some("begin") => UpdateOp::Begin,
        Some("delta") => UpdateOp::Delta,
        Some("cancelled") => UpdateOp::Cancelled,
        // Missing, `null` or not a string is no op the protocol has either: the batch cannot be
        // answered in order, so it closes like an unknown op (spec 2.3, F13), never a silent drop.
        Some(_) | None => return Err(rej(RejectReason::UnknownOp)),
    };
    let command_id = req_id(u, "command_id", "updates[].command_id")?;
    let begins_typing = ink::preview(u, op, point_text)?;
    let command = if op == UpdateOp::Ready { Some(command(present(u, "command"), arena, point_text)?) } else { None };
    Ok(CommandUpdate { op, command_id, capture: capture(u), command, begins_typing })
}

/// `computer.click` and `computer.drag` buttons.
const BUTTONS: [&str; 3] = ["left", "right", "middle"];
/// `computer.confirm`: `0 < ms <= 10 000`, and each `at` coordinate in `0..=32 768` (plan 8.5).
const CONFIRM_MS_MAX: f64 = 10_000.0;
const CONFIRM_AT_MAX: f64 = 32_768.0;

/// A field of a command is missing or malformed (the command becomes `Invalid`), or the arena is
/// full (the whole message is rejected).
pub(super) enum CmdErr {
    Bad,
    Full,
}

impl From<crate::bounded::Full> for CmdErr {
    fn from(_: crate::bounded::Full) -> Self {
        Self::Full
    }
}

fn command<const N: usize>(v: Option<Val<'_>>, arena: &mut BumpArena<N>, point_text: &mut [u8]) -> Result<Command, Rejected> {
    let invalid = |name: &str| Command::Invalid { type_name: IdStr::new_truncated(name) };
    let Some(c) = v.and_then(Val::object) else { return Ok(invalid("")) };
    let c = &c;
    let Some(ty) = present(c, "type").and_then(Val::as_str) else { return Ok(invalid("")) };
    let mut buf = [0u8; SHORT];
    let ty = ty.short(&mut buf);
    let mark = arena.used();
    match parse_command(ty, c, arena, point_text) {
        Ok(cmd) => Ok(cmd),
        Err(CmdErr::Full) => Err(rej(RejectReason::ArenaFull)),
        Err(CmdErr::Bad) => {
            arena.truncate(mark);
            Ok(invalid(ty))
        }
    }
}

/// Every refusal is `CmdErr::Bad`, so `failed/invalid_command` (plan 8.5, M8).
fn parse_command<const N: usize>(ty: &str, c: &Obj<'_>, arena: &mut BumpArena<N>, point_text: &mut [u8]) -> Result<Command, CmdErr> {
    Ok(match ty {
        "computer.move" => Command::Move { x: coord(present(c, "x"))?, y: coord(present(c, "y"))? },
        "computer.click" => Command::Click { button: Some(one_of(c, "button", &BUTTONS, arena)?) },
        "computer.drag" => Command::Drag { button: Some(one_of(c, "button", &BUTTONS, arena)?) },
        "computer.press" => Command::Press { key: key(c, arena)? },
        "computer.hold" => Command::Hold { key: key(c, arena)? },
        "computer.release" => Command::Release,
        "computer.text" => Command::Text { text: cmd_opt_str(c, "text", arena)?.ok_or(CmdErr::Bad)? },
        "computer.hotkey" => {
            let name = hotkey(c, arena)?;
            // Some senders supply an initial query. Missing or unrelated fields are harmless.
            let argument = if arena.get(name).eq_ignore_ascii_case(b"spotlight") {
                present(c, "argument").and_then(Val::as_str).map(|s| s.alloc(arena)).transpose()?
            } else {
                None
            };
            Command::Hotkey { name, argument }
        }
        "computer.scroll" => Command::Scroll { dx: int(present(c, "dx"))?, dy: int(present(c, "dy"))? },
        "computer.sleep" => Command::Sleep { ms: non_negative(c, "ms")? },
        "computer.wait" => Command::Wait { timestamp: non_negative(c, "timestamp")? },
        "computer.stop" => Command::Stop,
        "computer.hangup" => Command::Hangup,
        "computer.inspect" => only_type(c, Command::Inspect)?,
        "computer.confirm" => confirm(c, arena)?,
        "computer.confirm.cancel" => Command::ConfirmCancel,
        "computer.ink" => Command::Ink(ink::ink(c, arena, point_text)?),
        "computer.box" => draw(DrawForm::Box, c, arena, point_text)?,
        "computer.fill" => draw(DrawForm::Fill, c, arena, point_text)?,
        "computer.rect" => draw(DrawForm::Rect, c, arena, point_text)?,
        "computer.line" => draw(DrawForm::Line, c, arena, point_text)?,
        "computer.circle" => draw(DrawForm::Circle, c, arena, point_text)?,
        "computer.arc" => draw(DrawForm::Arc, c, arena, point_text)?,
        "computer.polyline" => draw(DrawForm::Polyline, c, arena, point_text)?,
        "computer.label" => draw(DrawForm::Label, c, arena, point_text)?,
        "computer.canvas" => draw(DrawForm::Canvas, c, arena, point_text)?,
        "computer.platter" => draw(DrawForm::Platter, c, arena, point_text)?,
        "computer.angle" => Command::Angle { degrees: req_num(c, "degrees")? },
        "computer.annotations.clear" => only_type(c, Command::AnnotationsClear)?,
        "computer.canvas.list" => Command::CanvasList,
        "computer.task.activate" => Command::Task { action: TaskAction::Activate, task_id: task_id(c)? },
        "computer.task.dismiss" => Command::Task { action: TaskAction::Dismiss, task_id: task_id(c)? },
        "computer.task.finish" => Command::Task { action: TaskAction::Finish, task_id: task_id(c)? },
        // Without the `computer.` prefix too: unknown, so `failed/invalid_command`.
        _ => Command::Unknown { type_name: IdStr::new_truncated(ty) },
    })
}

/// The draw forms keep today's `points` strings: they are not advertised (plan 7.1, 8.5).
fn draw<const N: usize>(form: DrawForm, c: &Obj<'_>, arena: &mut BumpArena<N>, point_text: &mut [u8]) -> Result<Command, CmdErr> {
    let points = points(c, arena, point_text)?;
    let text = if form == DrawForm::Label { cmd_opt_str(c, "text", arena)? } else { None };
    Ok(Command::Draw { form, points, text })
}

pub(super) fn cmd_opt_str<const N: usize>(c: &Obj<'_>, key: &str, arena: &mut BumpArena<N>) -> Result<Option<ArenaRef>, CmdErr> {
    match present(c, key) {
        None => Ok(None),
        Some(v) => Ok(Some(v.as_str().ok_or(CmdErr::Bad)?.alloc(arena)?)),
    }
}

/// The string at `key`, required and one of `allowed`.
fn one_of<const N: usize>(c: &Obj<'_>, key: &str, allowed: &[&str], arena: &mut BumpArena<N>) -> Result<ArenaRef, CmdErr> {
    let s = present(c, key).and_then(Val::as_str).ok_or(CmdErr::Bad)?;
    if !allowed.iter().any(|a| s.eq_str(a)) {
        return Err(CmdErr::Bad);
    }
    Ok(s.alloc(arena)?)
}

/// `inspect` and `annotations.clear` take nothing but `type`.
fn only_type(c: &Obj<'_>, cmd: Command) -> Result<Command, CmdErr> {
    if c.only(&["type"]) { Ok(cmd) } else { Err(CmdErr::Bad) }
}

/// A finite number, `None` when not one.
pub(super) fn finite(v: Val<'_>) -> Option<f64> {
    v.as_f64().filter(|f| f.is_finite())
}

/// A finite number, `None` when absent.
pub(super) fn num(c: &Obj<'_>, key: &str) -> Result<Option<f64>, CmdErr> {
    match present(c, key) {
        None => Ok(None),
        Some(v) => finite(v).map(Some).ok_or(CmdErr::Bad),
    }
}

/// A finite number, required.
fn req_num(c: &Obj<'_>, key: &str) -> Result<f64, CmdErr> {
    num(c, key)?.ok_or(CmdErr::Bad)
}

/// A finite number of at least 0, required (`sleep.ms`, `wait.timestamp`).
fn non_negative(c: &Obj<'_>, key: &str) -> Result<f64, CmdErr> {
    Some(req_num(c, key)?).filter(|v| *v >= 0.0).ok_or(CmdErr::Bad)
}

/// An integer of at least 1: no float, bool or string.
fn task_id(c: &Obj<'_>) -> Result<u64, CmdErr> {
    present(c, "task_id").and_then(Val::as_u64).filter(|t| *t > 0).ok_or(CmdErr::Bad)
}

/// A signed integer, required (the reference's `Int`: `scroll`'s `dx` and `dy`, a `relative`
/// coordinate). No float, bool or string.
#[allow(clippy::cast_precision_loss)]
fn int(v: Option<Val<'_>>) -> Result<f64, CmdErr> {
    v.and_then(Val::as_i64).map(|i| i as f64).ok_or(CmdErr::Bad)
}

/// `{"absolute": n}` (an unsigned integer) or `{"relative": n}` (a signed one), required; every
/// one given well typed, `absolute` first.
#[allow(clippy::cast_precision_loss)]
fn coord(v: Option<Val<'_>>) -> Result<Coord, CmdErr> {
    let m = v.and_then(Val::object).ok_or(CmdErr::Bad)?;
    let abs = present(&m, "absolute").map(|a| a.as_u64().map(|a| a as f64).ok_or(CmdErr::Bad)).transpose()?;
    let rel = present(&m, "relative").map(|r| int(Some(r))).transpose()?;
    match (abs, rel) {
        (Some(a), _) => Ok(Coord::Absolute(a)),
        (None, Some(r)) => Ok(Coord::Relative(r)),
        (None, None) => Err(CmdErr::Bad),
    }
}

/// A hotkey name the keymap knows ([`crate::wire::hotkey`]).
fn hotkey<const N: usize>(c: &Obj<'_>, arena: &mut BumpArena<N>) -> Result<ArenaRef, CmdErr> {
    let s = present(c, "name").and_then(Val::as_str).ok_or(CmdErr::Bad)?;
    // The whole name, of any length, checked as it decodes, without the arena: a malformed name is
    // `invalid_command` however full the arena is. Only a name that passes is kept.
    if !super::super::hotkey::is_hotkey_chars(s.chars()) {
        return Err(CmdErr::Bad);
    }
    Ok(s.alloc(arena)?)
}

/// A key name or character: not empty, no control characters.
fn key_ok(v: Val<'_>) -> bool {
    v.as_str().is_some_and(|s| s.chars().next().is_some() && s.chars().all(|c| c >= ' '))
}

/// `key` (a named key) or else `character`; at least one, and each one given well formed.
fn key<const N: usize>(c: &Obj<'_>, arena: &mut BumpArena<N>) -> Result<Key, CmdErr> {
    let (k, ch) = (present(c, "key"), present(c, "character"));
    if !k.or(ch).is_some_and(key_ok) || !ch.is_none_or(key_ok) {
        return Err(CmdErr::Bad);
    }
    if let Some(k) = cmd_opt_str(c, "key", arena)? {
        return Ok(Key::Named(k));
    }
    cmd_opt_str(c, "character", arena)?.map(Key::Character).ok_or(CmdErr::Bad)
}

/// `at`, `ms` and `action` are all required, as in the reference's decoder (plan 8.5).
fn confirm<const N: usize>(c: &Obj<'_>, arena: &mut BumpArena<N>) -> Result<Command, CmdErr> {
    let ms = Some(req_num(c, "ms")?).filter(|ms| *ms > 0.0 && *ms <= CONFIRM_MS_MAX).ok_or(CmdErr::Bad)?;
    let action = present(c, "action").and_then(Val::as_str).ok_or(CmdErr::Bad)?;
    if action.chars().next().is_none() || action.chars().any(|ch| ch == '\r' || ch == '\n') {
        return Err(CmdErr::Bad);
    }
    Ok(Command::Confirm { at: Some(confirm_at(present(c, "at"))?), ms: Some(ms), action: Some(action.alloc(arena)?) })
}

fn confirm_at(v: Option<Val<'_>>) -> Result<Point, CmdErr> {
    let mut items = v.and_then(Val::as_array).ok_or(CmdErr::Bad)?.items();
    let coord = |v: Option<Val<'_>>| v.and_then(finite).filter(|f| (0.0..=CONFIRM_AT_MAX).contains(f)).ok_or(CmdErr::Bad);
    let (x, y) = (coord(items.next())?, coord(items.next())?);
    if items.next().is_some() {
        return Err(CmdErr::Bad);
    }
    #[allow(clippy::cast_possible_truncation)]
    Ok(Point { x: x as f32, y: y as f32 })
}

/// `"x,y"` as the reference reads it: the first two comma-separated numbers.
fn parse_point(s: &str) -> Option<(Point, bool)> {
    let mut it = s.split(',');
    let x = it.next()?.trim().parse::<f32>().ok().filter(|f| f.is_finite())?;
    let y = it.next()?.trim().parse::<f32>().ok().filter(|f| f.is_finite())?;
    Some((Point { x, y }, s.trim_start().starts_with(['+', '-'])))
}

/// Parse both spellings with the same grammar, using the batch's scratch space for escapes.
fn point(p: Val<'_>, point_text: &mut [u8]) -> Option<(Point, bool)> {
    let s = p.as_str()?;
    if let Some(plain) = s.plain() {
        return parse_point(plain);
    }
    let mut w = crate::bounded::SliceWriter::new(point_text);
    let mut comma = false;
    for c in s.chars() {
        if c == ',' {
            if comma {
                break;
            }
            comma = true;
        }
        w.write_char(c).ok()?;
    }
    parse_point(core::str::from_utf8(w.as_bytes()).ok()?)
}

/// Whether `v` is an array of `"x,y"` point strings the reference can read (a preview's `append`
/// and ink `points`). Nothing is allocated.
pub(super) fn point_strings(v: Val<'_>, point_text: &mut [u8]) -> bool {
    v.as_array().is_some_and(|list| list.items().all(|p| point(p, point_text).is_some()))
}

pub(super) fn points<const N: usize>(c: &Obj<'_>, arena: &mut BumpArena<N>, point_text: &mut [u8]) -> Result<Points, CmdErr> {
    let Some(v) = present(c, "points") else { return Ok(Points(arena.alloc(&[])?)) };
    let list = v.as_array().ok_or(CmdErr::Bad)?;
    let count = list.items().count();
    let bytes = count.checked_mul(Points::POINT_BYTES).ok_or(CmdErr::Full)?;
    let r = arena.alloc_zeroed(bytes)?;
    for (i, p) in list.items().enumerate() {
        let (p, relative) = point(p, point_text).ok_or(CmdErr::Bad)?;
        let start = i.checked_mul(Points::POINT_BYTES).ok_or(CmdErr::Bad)?;
        let end = start.checked_add(Points::POINT_BYTES).ok_or(CmdErr::Bad)?;
        arena.mark(r, i, relative)?;
        let coords = arena.get_mut(r).get_mut(start..end).ok_or(CmdErr::Bad)?;
        let (dx, dy) = coords.split_at_mut(Points::COORD_BYTES);
        dx.copy_from_slice(&p.x.to_le_bytes());
        dy.copy_from_slice(&p.y.to_le_bytes());
    }
    Ok(Points(r))
}
