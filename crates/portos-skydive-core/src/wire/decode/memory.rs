//! `memory.update` and `memory.attachment.chunk`: large bodies stay in the message text as spans.

use super::super::base64::base64_decoded_len;
use super::super::json::Val;
use super::super::types::{
    AttachmentChunk, InlineUpdate, MemoryUpdate, RejectReason, Rejected, SubmissionTask, TaskChanges, TaskQuery, TextSpan, UpdateChunk,
    UpdateHeader,
};
use super::session::attachment_ref;
use super::{Obj, is_str, present, rej, req_id, req_u32, req_u64};
use crate::bounded::Gen;
use crate::ids::{Revision, compact_event_id};

/// A span stamped `generation`, that of the arena the message is decoded beside.
fn span(start: usize, end: usize, name: &'static str, generation: Gen) -> Result<TextSpan, Rejected> {
    let bad = || rej(RejectReason::BadField(name));
    let len = end.checked_sub(start).ok_or_else(bad)?;
    Ok(TextSpan { start: u32::try_from(start).map_err(|_| bad())?, len: u32::try_from(len).map_err(|_| bad())?, generation })
}

/// The base64 string at `key` of `o`: its span (without quotes) and decoded length. Escapes are
/// refused so the span is the base64 text itself.
fn base64_member(o: &Obj<'_>, key: &str, name: &'static str, g: Gen) -> Result<(TextSpan, u32), Rejected> {
    let bad = || rej(RejectReason::BadField(name));
    let v = present(o, key).ok_or(rej(RejectReason::MissingField(name)))?;
    let raw = v.as_str().ok_or_else(bad)?.raw();
    if raw.contains(&b'\\') {
        return Err(bad());
    }
    let (vs, ve) = v.span();
    let (s, e) = (vs.checked_add(1).ok_or_else(bad)?, ve.checked_sub(1).ok_or_else(bad)?);
    let len = base64_decoded_len(raw).ok_or_else(bad)?;
    Ok((span(s, e, name, g)?, u32::try_from(len).map_err(|_| bad())?))
}

/// The lists of a memory update under either name, the real server's first (`tasks`, `items`,
/// `files`, as in `model-fs-tools-153`) then the reference's (`upsert_*`), and whether one is
/// required.
const LISTS: [(&str, &str, bool); 3] = [("tasks", "upsert_tasks", true), ("items", "upsert_items", false), ("files", "upsert_files", true)];
/// The deletions, whether each is required, and whether its ids are integers (task ids) or strings.
const DELETIONS: [(&str, bool, bool); 3] =
    [("delete_task_ids", true, true), ("delete_item_ids", false, false), ("delete_file_ids", true, false)];

/// Whether `v` is an array whose items are all objects.
fn objects(v: Val<'_>) -> bool {
    v.as_array().is_some_and(|a| a.items().all(|i| i.as_object().is_some()))
}

/// Whether `v` is an array of integer ids (`ints`) or of string ids.
fn ids(v: Val<'_>, ints: bool) -> bool {
    v.as_array().is_some_and(|a| a.items().all(|i| if ints { i.as_u64().is_some() } else { i.as_str().is_some() }))
}

/// The body an update must have, beside its `update_id` and `base_revision` (plan 8.5, M8): an
/// integer `next_task_id`, the task and file lists (objects) and their deletions (ids), and where
/// given the item list and its deletions. Either naming of the lists is accepted: requiring the
/// reference's `upsert_*` would close every real call that saves memory. `Err` names the field.
fn body_shape(u: &Obj<'_>) -> Result<(), &'static str> {
    present(u, "next_task_id").and_then(Val::as_u64).ok_or("next_task_id")?;
    for (real, reference, required) in LISTS {
        let (a, b) = (present(u, real), present(u, reference));
        if (required && a.is_none() && b.is_none()) || !a.is_none_or(objects) || !b.is_none_or(objects) {
            return Err(real);
        }
    }
    for (key, required, ints) in DELETIONS {
        match present(u, key) {
            Some(v) if ids(v, ints) => {}
            None if !required => {}
            Some(_) | None => return Err(key),
        }
    }
    Ok(())
}

/// The header of an assembled chunked update: `bytes` must be one JSON object with the body an
/// inline update has. Runs on the job thread; it reads the body in place, as the loop's codec does,
/// and allocates nothing.
///
/// # Errors
/// `BadEvent`, which closes the session before any store write: `BadEvent("memory.update")` when
/// `bytes` are not UTF-8, not JSON or not one object (a body the reference could not decode, as an
/// inline one would be), and the field's name for a missing or malformed `update_id`,
/// `base_revision` or body field, or an `update_id` longer than 64 bytes.
pub fn decode_update_header(bytes: &[u8], query: &TaskQuery) -> Result<UpdateHeader, Rejected> {
    let bad = |f| rej(RejectReason::BadEvent(f));
    let text = core::str::from_utf8(bytes).map_err(|_| bad("memory.update"))?;
    let o = Val::parse(text).ok().and_then(Val::object).ok_or(bad("memory.update"))?;
    let o = &o;
    let update_id = present(o, "update_id").and_then(Val::as_str).ok_or(bad("update_id"))?.id().map_err(|_| bad("update_id"))?;
    let base_revision = present(o, "base_revision").and_then(Val::as_u64).ok_or(bad("base_revision"))?;
    body_shape(o).map_err(bad)?;
    Ok(UpdateHeader { update_id: Some(update_id), base_revision: Some(Revision(base_revision)), tasks: task_changes(o, query) })
}

/// Reads the relevant task metadata from a decoded inline update's body.
pub(crate) fn decode_task_changes(body: &str, query: &TaskQuery) -> Option<TaskChanges> {
    let update = Val::parse(body).ok().and_then(Val::object)?;
    Some(task_changes(&update, query))
}

fn task_changes(update: &Obj<'_>, query: &TaskQuery) -> TaskChanges {
    let mut changes = TaskChanges {
        next_id: present(update, "next_task_id").and_then(Val::as_u64),
        generation: query.generation,
        ..TaskChanges::default()
    };
    // Use the same precedence as the store when both names are present.
    let Some(tasks) = present(update, "tasks").or_else(|| present(update, "upsert_tasks")) else { return changes };
    for task in tasks.items().filter_map(Val::object) {
        let Some(id) = present(&task, "id").and_then(Val::as_u64) else { continue };
        let done = is_str(&task, "state", "done");
        let submission = present(&task, "submission_id").and_then(Val::as_str);
        if done && query.task == Some(id) {
            changes.completed = Some(id);
        }
        if submission.is_none()
            && is_str(&task, "source", "spoken_summary")
            && (is_str(&task, "state", "active") || is_str(&task, "state", "queued"))
        {
            changes.spoken = changes.spoken.max(Some(id));
        }
        let mut scratch = [0; super::json::text::SHORT];
        let event = submission.and_then(|s| compact_event_id(s.short(&mut scratch)));
        if event.is_none() && !done {
            continue;
        }
        for (slot, (key, known)) in changes.submissions.iter_mut().zip(query.submissions()) {
            let Some(key) = key else { continue };
            let matched = match known {
                Some(known) => known == id && (done || event == Some(key.event)),
                None => event == Some(key.event),
            };
            if matched && slot.is_none_or(|s| s.id <= id) {
                let done = done || slot.is_some_and(|s| s.id == id && s.done);
                *slot = Some(SubmissionTask { token: key.token, id, done });
            }
        }
    }
    changes
}

/// `memory.update`: exactly one of `update` or `chunk` ("A Skydive memory update must have one
/// body."), an inline update with its string `update_id`, integer `base_revision` and the body
/// [`body_shape`] checks, and a chunk with all its fields (plan 8.5, M8). The router turns a missing or malformed field into a close.
pub(super) fn memory_update(o: &Obj<'_>, g: Gen) -> Result<MemoryUpdate, Rejected> {
    let (update, chunk) = (present(o, "update"), present(o, "chunk"));
    if update.is_some() == chunk.is_some() {
        return Err(rej(RejectReason::BadEvent("memory.update")));
    }
    Ok(MemoryUpdate { update: update.map(|u| inline_update(u, g)).transpose()?, chunk: chunk.map(|c| update_chunk(c, g)).transpose()? })
}

fn inline_update(u: Val<'_>, g: Gen) -> Result<InlineUpdate, Rejected> {
    let u = u.object().ok_or(rej(RejectReason::BadField("update")))?;
    let u = &u;
    let (s, e) = u.span();
    let update_id = req_id(u, "update_id", "update.update_id")?;
    let base_revision = req_u64(u, "base_revision", "update.base_revision")?;
    body_shape(u).map_err(|f| rej(RejectReason::BadEvent(f)))?;
    Ok(InlineUpdate {
        update_id: Some(update_id),
        base_revision: Some(Revision(base_revision)),
        next_task_id: present(u, "next_task_id").and_then(Val::as_u64),
        body: span(s, e, "update", g)?,
    })
}

fn update_chunk(c: Val<'_>, g: Gen) -> Result<UpdateChunk, Rejected> {
    let c = c.object().ok_or(rej(RejectReason::BadField("chunk")))?;
    let c = &c;
    let (data, len) = base64_member(c, "data", "chunk.data", g)?;
    Ok(UpdateChunk {
        update_id: req_id(c, "update_id", "chunk.update_id")?,
        index: req_u32(c, "index", "chunk.index")?,
        count: req_u32(c, "count", "chunk.count")?,
        data,
        len,
    })
}

pub(super) fn attachment_chunk(o: &Obj<'_>, g: Gen) -> Result<AttachmentChunk, Rejected> {
    let (data, len) = base64_member(o, "data", "data", g)?;
    Ok(AttachmentChunk {
        transfer: attachment_ref(o)?,
        index: req_u32(o, "index", "index")?,
        count: req_u32(o, "count", "count")?,
        data,
        len,
    })
}
