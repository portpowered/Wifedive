//! The core's edge (wire Task 1): what the job decodes, what the codec closes on, and what a close
//! frees, through the tick with the sim.
#![allow(clippy::disallowed_methods, clippy::unwrap_used, clippy::indexing_slicing, clippy::assert_is_empty)]

mod support;

use portos_skydive_core::effects::{Effect, JobRef, TextAt};
use portos_skydive_core::ids::{Epoch, FrameSeq, IdStr, Revision};
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::{CaptureMark, ExecReport, FullRing, Input, InputKind, Source};
use portos_skydive_core::schedule::{Emitted, Schedule};
use portos_skydive_core::sim::{FakeStore, Sent};
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_core::time::{MonoTime, Now, NtpMs};
use portos_skydive_core::wire::types::{Command, HeldKeys, Key, Out, ResultStatus};
use serde_json::{Value, json};
use support::{CREATED, NTP0, batch, cfg, ms, ntp, open, press, wires};

/// What a driver does with one emitted thing, through the public API only.
#[derive(Debug, PartialEq)]
enum Did {
    Wire(Value),
    /// A key the executor is asked to press, by name, and the command id to report for.
    Press(String, String),
    /// A store write with its bytes.
    Store(Value),
    Other,
}

fn resolve(e: Emitted<'_>) -> Did {
    match e {
        Emitted::Wire { text, .. } => Did::Wire(serde_json::from_str(text).unwrap()),
        Emitted::Body { effect: Effect::StorePut { update: JobRef::Text { at: TextAt::Held(_), .. }, .. }, body } => {
            Did::Store(serde_json::from_str(body).unwrap())
        }
        Emitted::Effect { effect: Effect::Execute { id, cmd: Command::Press { key: Key::Named(r) | Key::Character(r) }, .. }, arena } => {
            Did::Press(id.as_str().to_owned(), core::str::from_utf8(arena.get(r)).unwrap().to_owned())
        }
        Emitted::Body { .. } | Emitted::Effect { .. } => Did::Other,
    }
}

/// One tick at `at` ms with `kinds`, every emitted thing resolved.
fn tick(s: &mut Schedule, seq: &mut u32, at: u64, kinds: Vec<InputKind>) -> Vec<Did> {
    let now = Now { mono: ms(at), ntp: NtpMs(NTP0 + at - 1_000) };
    let inputs: Vec<Input> = kinds
        .into_iter()
        .map(|k| {
            *seq += 1;
            Input::new(ms(at), *seq, k)
        })
        .collect();
    let mut did = Vec::new();
    s.tick(now, inputs, |e| did.push(resolve(e)));
    did.retain(|d| *d != Did::Other);
    did
}

fn mark(n: u64, at: u64) -> InputKind {
    InputKind::CaptureMark(CaptureMark { seq: FrameSeq(n), ntp: NtpMs(ntp(at)), mono: ms(at), epoch: Epoch(1), inspect: false })
}

#[test]
fn a_driver_runs_a_press_and_a_memory_update_through_the_public_api() {
    let mut s = Schedule::new(cfg(QuietPeriods::default()));
    let mut seq = 0;
    let text = |s: &mut Schedule, t: &str| s.receive_text(t).unwrap();
    let created = text(&mut s, CREATED);
    tick(&mut s, &mut seq, 1_135, vec![InputKind::DcOpen, created, mark(1, 1_100)]);
    let cmds = text(&mut s, &batch(1, &[("c1", press("a"))], Some(ntp(1_100))));
    let update = json!({"type":"memory.update","event_id":"evt:u","update":{"update_id":"upd:1","base_revision":11_144,
        "next_task_id":1,"upsert_tasks":[],"delete_task_ids":[],"upsert_items":[],"upsert_files":[],"delete_file_ids":[]}});
    let update = text(&mut s, &update.to_string());
    let did = tick(&mut s, &mut seq, 1_140, vec![mark(2, 1_133), cmds, update]);
    assert!(did.contains(&Did::Press("c1".into(), "a".into())), "{did:?}");
    assert!(did.iter().any(|d| matches!(d, Did::Store(v) if v["update_id"] == "upd:1")), "{did:?}");
    let report =
        ExecReport { id: IdStr::new("c1").unwrap(), status: ResultStatus::Succeeded, code: None, held: HeldKeys::new(), at: ms(1_142) };
    let did = tick(&mut s, &mut seq, 1_145, vec![InputKind::ExecReport(report), InputKind::StoreCommitted(Revision(11_145))]);
    let wire: Vec<&Value> = did.iter().filter_map(|d| if let Did::Wire(v) = d { Some(v) } else { None }).collect();
    let result = wire.iter().find(|v| v["type"] == "computer.command.results").expect("the press is answered");
    let r = &result["results"][0];
    assert_eq!((&r["command_id"], &r["status"], &result["held_modifiers"]), (&json!("c1"), &json!("succeeded"), &json!([])));
    let ack = wire.iter().find(|v| v["type"] == "memory.updated").expect("the update is acknowledged");
    assert_eq!(ack["update_id"], "upd:1");
}

fn job_effects(sent: &[(MonoTime, Sent)]) -> Vec<Effect> {
    sent.iter()
        .filter_map(|(_, e)| match e {
            Sent::Effect(e @ (Effect::StorePut { .. } | Effect::ChunkDrop { .. })) => Some(*e),
            Sent::Body { effect, .. } => Some(*effect),
            Sent::Wire { .. } | Sent::Effect(_) => None,
        })
        .collect()
}

const OVERSIZED: &str = "Skydive event exceeds 65,536 bytes.";

/// One of each event the reference caps at 65,536 bytes, each over it.
fn oversized_events() -> [(&'static str, String); 5] {
    let long = json!({"type": "computer.text", "text": "a".repeat(70_000)});
    let commands = batch(1, &[("big", long), ("after", press("a"))], Some(ntp(1_480)));
    let tool = json!({"type":"tool.call","event_id":"evt:t","call_id":"call:1","name":"x".repeat(70_000)}).to_string();
    let error = json!({"type":"error","event_id":"evt:e","error":{"message":"x".repeat(70_000)}}).to_string();
    let label = json!({"type":"computer.label.updated","event_id":"evt:l","title":"x".repeat(70_000)}).to_string();
    let update = json!({"type":"memory.update","event_id":"evt:u","update":{"update_id":"upd:u","base_revision":11_144,
        "upsert_items":[{"id":"i","text":"x".repeat(70_000)}]}})
    .to_string();
    [("computer.commands", commands), ("tool.call", tool), ("error", error), ("computer.label.updated", label), ("memory.update", update)]
}

#[test]
fn an_event_over_65_536_bytes_handed_to_the_tick_closes_the_same_way() {
    // `receive_text` rejects an oversized text without holding it; the same close follows.
    for (name, text) in oversized_events() {
        let mut s = open();
        s.push_text(ms(1_500), &text);
        s.run_until(ms(4_000));
        let sched = s.schedule();
        assert_eq!((sched.close_reason(), sched.close_detail()), (Some(CloseReason::ProtocolError), Some(OVERSIZED)), "{name}");
        assert_eq!(wires(s.sent()), [Out::SessionClose], "{name}");
    }
}

#[test]
fn audio_clear_from_the_server_is_counted_and_ignored() {
    let mut s = open();
    s.push_text(ms(1_500), r#"{"type":"audio_clear","event_id":"evt:a"}"#);
    s.run_until(ms(1_600));
    assert_eq!((s.schedule().close_reason(), s.schedule().counters().audio_clears), (None, 1));
    assert!(wires(s.sent()).is_empty());
}

#[test]
fn a_batch_without_an_op_a_command_id_or_a_batch_seq_closes_like_an_unknown_op() {
    // A rejected batch never vanishes: one the codec cannot read in full closes (spec 2.3, M8).
    for text in [
        r#"{"type":"computer.commands","event_id":"b1","batch_seq":1,"updates":[{"command_id":"x"}]}"#,
        r#"{"type":"computer.commands","event_id":"b1","batch_seq":1,"updates":[{"op":"begin"}]}"#,
        r#"{"type":"computer.commands","event_id":"b1","updates":[{"op":"begin","command_id":"x"}]}"#,
        r#"{"type":"computer.commands","event_id":"b1","batch_seq":"1","updates":[]}"#,
    ] {
        let mut s = open();
        s.push_text(ms(1_500), text);
        s.run_until(ms(1_600));
        let sched = s.schedule();
        let want = (Some(CloseReason::ProtocolError), Some("Skydive event does not match the v1 protocol."));
        assert_eq!((sched.close_reason(), sched.close_detail()), want, "{text}");
        assert_eq!(wires(s.sent()), [Out::SessionClose], "{text}");
    }
}

#[test]
fn a_chunked_update_joined_after_the_close_is_dropped_by_the_job() {
    // phase C: a `StorePut(Assembly(n))` dropped after `session.close` becomes `ChunkDrop(n)`.
    let body = json!({"update_id":"upd:c","base_revision":11_144,"next_task_id":209,"upsert_tasks":[],"delete_task_ids":[],
        "upsert_items":[],"upsert_files":[],"delete_file_ids":[]})
    .to_string();
    let half = body.len() / 2;
    let mut s = open();
    s.attach_store(FakeStore::new(20));
    for (i, part) in [&body[..half], &body[half..]].into_iter().enumerate() {
        let chunk = json!({"type":"memory.update","event_id":"evt:c","chunk":{"update_id":"upd:c","index":i,"count":2,"data":b64(part.as_bytes())}});
        s.push_text(ms(1_500 + 5 * i as u64), &chunk.to_string());
    }
    // The job joins the chunks 20 ms after the last one; the stop goes out before that.
    s.push(ms(1_510), InputKind::UserStop);
    s.run_until(ms(2_000));
    assert_eq!(s.schedule().close_reason(), Some(CloseReason::UserStop));
    assert!(s.schedule().counters().dropped_after_close > 0, "the put went after the close");
    let after: Vec<Effect> = job_effects(s.sent()).into_iter().filter(|e| !matches!(e, Effect::ChunkPut { .. })).collect();
    assert_eq!(after, [Effect::ChunkDrop { assembly: 0 }], "freed, not written");
    assert!(s.store().unwrap().bodies().is_empty());
}

/// Standard base64 with padding.
fn b64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = c.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= c.len() { char::from(ABC[(n >> (18 - 6 * i) & 63) as usize]) } else { '=' });
        }
    }
    out
}

#[test]
fn a_driver_ring_that_fills_is_an_input_that_closes_client_overloaded_and_replays() {
    // Spec 7: the store and job rings must not fill; the driver says so with an input on that
    // ring's source, so the applied log holds it and a replay closes the same way.
    let overflow = portos_skydive_core::overflow::Overflow::full(portos_skydive_core::overflow::OverflowSource::StoreQueue, 32);
    let run = |ring: FullRing| {
        let mut s = open();
        s.push(ms(1_250), InputKind::RingFull(ring, overflow));
        s.run_until(ms(1_300));
        s
    };
    for (ring, source) in [(FullRing::Store, Source::Store), (FullRing::Job, Source::Job)] {
        let s = run(ring);
        assert_eq!(s.schedule().close_reason(), Some(CloseReason::ClientOverloaded(overflow)));
        assert_eq!(wires(s.sent()), [Out::SessionClose]);
        let key = s.schedule().applied().find(|k| k.stamp == ms(1_250)).expect("applied");
        assert_eq!(key.source, source);
        assert_eq!(s.sent(), run(ring).sent(), "the same inputs close the same way");
    }
}
