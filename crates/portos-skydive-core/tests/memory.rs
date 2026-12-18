//! Memory (C11) through the tick with the sim's fake store and job (Task 5): the accept rules and
//! the service's memory rules, acknowledgements only after the commit and in order (I6, O2),
//! chunked updates, store failure, and the memory replays of two recordings.
#![allow(clippy::disallowed_methods, clippy::too_many_lines, clippy::unwrap_used, clippy::indexing_slicing, clippy::assert_is_empty)]

use portos_skydive_core::effects::{Effect, JobRef, TextAt};
use portos_skydive_core::ids::{Epoch, Revision};
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::input::{InputKind, PhysicalInput, PhysicalKind, Scope};
use portos_skydive_core::schedule::SessionConfig;
use portos_skydive_core::sim::{FakeStore, Sent, Sim};
use portos_skydive_core::systems::lifecycle::{LifecycleConfig, SessionExpect};
use portos_skydive_core::time::{MonoTime, NtpMs};
use portos_skydive_core::wire::types::{MemoryUpdated, Out, TextSource, UpdateOutcome};
use serde_json::{Value, json};

#[path = "support/private_goldens.rs"]
mod private_goldens;
#[path = "memory/replays.rs"]
mod replays;

const NTP0: u64 = 4_006_385_000_000;
const REV: u64 = 11_144;

fn ms(n: u64) -> MonoTime {
    MonoTime::from_ms(n)
}

fn sim_for(history: u64, delay_ms: u64) -> Sim {
    let cfg = SessionConfig {
        seed: 5,
        epoch: Epoch(1),
        lifecycle: LifecycleConfig {
            t_offer: ms(1_000),
            t_answer: ms(1_050),
            expect: SessionExpect {
                ids: None,
                window_index: 0,
                revision: Some(Revision(REV)),
                history_number: Some(history),
                history: None,
            },
        },
        quiet: portos_skydive_core::systems::guard::QuietPeriods::default(),
    };
    let mut s = Sim::new(cfg, ms(1_000), NtpMs(NTP0));
    s.attach_store(FakeStore::new(delay_ms));
    s
}

/// Open at revision 11144 by 1 200 ms, store answering 20 ms after each effect.
fn open() -> Sim {
    let mut s = sim_for(91, 20);
    s.push(ms(1_131), InputKind::DcOpen);
    let created = json!({"type":"session.created","event_id":"evt:1","session":{"id":"sess_1","state_revision":REV,
        "window_index":0,"history":{"number":91,"id":"hist:1"},"tools":[]}});
    s.push_text(ms(1_131), &created.to_string());
    s.run_until(ms(1_200));
    assert_eq!(s.schedule().phase(), Phase::Open);
    s.take_sent();
    s
}

fn update_obj(uid: &str, base: u64) -> Value {
    json!({"update_id":uid,"base_revision":base,"next_task_id":209,"upsert_tasks":[],"delete_task_ids":[],
        "upsert_items":[{"id":format!("item-{uid}"),"created":base}],"upsert_files":[],"delete_file_ids":[]})
}

fn inline(uid: &str, base: u64) -> String {
    json!({"type":"memory.update","event_id":format!("evt:{uid}"),"update":update_obj(uid, base)}).to_string()
}

fn chunk_msg(uid: &str, index: u32, count: u32, data: &str) -> String {
    json!({"type":"memory.update","event_id":"evt:c","chunk":{"update_id":uid,"index":index,"count":count,"data":data}}).to_string()
}

/// Standard base64 with padding.
fn b64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = c.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= c.len() {
                out.push(char::from(ABC[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn acks(sent: &[(MonoTime, Sent)]) -> Vec<(MonoTime, String, u64)> {
    sent.iter()
        .filter_map(|(t, e)| match e {
            Sent::Wire { out: Out::MemoryUpdated(MemoryUpdated { update_id, outcome, revision, .. }), .. } => {
                assert_eq!(*outcome, UpdateOutcome::Committed);
                Some((*t, update_id.as_str().to_owned(), revision.unwrap().0))
            }
            Sent::Wire { .. } | Sent::Body { .. } | Sent::Effect(_) => None,
        })
        .collect()
}

fn ack_ids(sent: &[(MonoTime, Sent)]) -> Vec<(String, u64)> {
    acks(sent).into_iter().map(|(_, u, r)| (u, r)).collect()
}

fn store_revisions(s: &Sim) -> Vec<u64> {
    s.store().unwrap().revisions().iter().map(|r| r.0).collect()
}

fn send_text(s: &mut Sim, at: u64, source: TextSource) -> String {
    s.push_user_text(ms(at), "hello", source);
    s.run_until(ms(at));
    s.sent()
        .iter()
        .rev()
        .find_map(|(_, e)| match e {
            Sent::Wire { event_id, out: Out::InputText { .. }, .. } => Some(event_id.as_str()),
            _ => None,
        })
        .unwrap()
        .to_owned()
}

fn accept_text(s: &mut Sim, at: u64, id: &str) {
    let receipt = json!({"type":"input.accepted", "delivery":"inference_transport", "client_event_id":id, "submission_id":id});
    s.push_text(ms(at), &receipt.to_string());
    s.run_until(ms(at));
}

fn submit(s: &mut Sim, at: u64, source: TextSource) {
    let id = send_text(s, at, source);
    accept_text(s, at + 10, &id);
}

fn thinking_changes(s: &Sim) -> Vec<(MonoTime, bool)> {
    s.sent()
        .iter()
        .filter_map(|(t, e)| match e {
            Sent::Effect(Effect::UiState(ui)) => Some((*t, ui.thinking)),
            _ => None,
        })
        .collect()
}

#[test]
fn thinking_expires_thirty_seconds_after_the_last_matching_receipt() {
    let mut s = open();
    submit(&mut s, 2_000, TextSource::Typed);
    submit(&mut s, 3_000, TextSource::Typed);
    s.push_text(ms(4_000), r#"{"type":"input.accepted","delivery":"inference_transport","client_event_id":"other"}"#);
    s.run_until(ms(33_009));
    assert_eq!(thinking_changes(&s), [(ms(2_010), true)]);
    assert_eq!(s.schedule().deadline(), Some(ms(33_010)));
    s.run_until(ms(33_010));
    assert_eq!(thinking_changes(&s), [(ms(2_010), true), (ms(33_010), false)]);
    assert_eq!(s.schedule().deadline(), None);
}

fn task_update(s: &mut Sim, at: u64, base: u64, next: u64, tasks: Value, chunked: bool) {
    let uid = format!("u:{at}");
    let mut body = update_obj(&uid, base);
    body["next_task_id"] = json!(next);
    body["upsert_tasks"] = tasks;
    let update = if chunked {
        chunk_msg(&uid, 0, 1, &b64(body.to_string().as_bytes()))
    } else {
        json!({"type":"memory.update","update":body}).to_string()
    };
    s.push_text(ms(at), &update);
}

#[test]
fn only_the_accepted_turns_completion_ends_thinking() {
    for chunked in [false, true] {
        let mut s = open();
        let id = send_text(&mut s, 2_000, TextSource::Typed);
        let linked = json!({"id":219,"source":"typed","state":"queued","submission_id":id});
        task_update(&mut s, 2_005, REV, 220, json!([linked]), chunked);
        // For inline the task is known before the receipt. The assembly answers after it.
        accept_text(&mut s, 2_010, &id);
        let historical = json!({"id":218,"source":"typed","state":"done"});
        let completed = json!({"id":219,"state":"done"});
        task_update(&mut s, 2_040, REV + 1, 220, json!([historical, linked]), chunked);
        task_update(&mut s, 2_070, REV + 1, 220, json!([completed]), chunked); // stale
        task_update(&mut s, 2_100, REV + 2, 220, json!([historical, completed]), chunked);
        s.run_until(ms(2_150));
        let cleared = if chunked { 2_120 } else { 2_100 };
        assert_eq!(thinking_changes(&s), [(ms(2_010), true), (ms(cleared), false)]);
        assert_eq!(s.schedule().phase(), Phase::Open);
    }
}

fn replay_finished_task_during_new_turn(chunked: bool) -> Sim {
    let mut s = open();
    let old_id = send_text(&mut s, 2_000, TextSource::Typed);
    let old_task = json!({"id":218,"state":"queued","submission_id":old_id});
    let old_done = json!({"id":218,"state":"done"});
    task_update(&mut s, 2_005, REV, 219, json!([old_task]), chunked);
    task_update(&mut s, 2_040, REV + 1, 219, json!([old_done]), chunked);
    let new_id = send_text(&mut s, 2_075, TextSource::Typed);
    let new_task = json!({"id":219,"state":"queued","submission_id":new_id});
    task_update(&mut s, 2_080, REV + 2, 220, json!([old_task, new_task]), chunked);
    accept_text(&mut s, 2_110, &new_id);
    accept_text(&mut s, 2_120, &old_id);
    task_update(&mut s, 2_130, REV + 3, 220, json!([old_done]), chunked);
    s
}

#[test]
fn a_late_receipt_for_an_already_done_task_leaves_a_newer_turn_thinking() {
    for chunked in [false, true] {
        let mut s = replay_finished_task_during_new_turn(chunked);
        s.run_until(ms(2_175));
        assert_eq!(thinking_changes(&s), [(ms(2_110), true)]);
        assert_eq!(s.schedule().deadline(), Some(ms(32_110)));

        task_update(&mut s, 2_180, REV + 4, 220, json!([{"id":219,"state":"done"}]), chunked);
        s.run_until(ms(2_230));
        let cleared = if chunked { 2_200 } else { 2_180 };
        assert_eq!(thinking_changes(&s), [(ms(2_110), true), (ms(cleared), false)]);
        assert_eq!(s.schedule().deadline(), None);
        assert_eq!(store_revisions(&s), [REV + 1, REV + 2, REV + 3, REV + 4, REV + 5]);
    }
}

#[test]
fn stopping_the_call_clears_thinking_and_its_deadline() {
    for chunked in [false, true] {
        let mut s = replay_finished_task_during_new_turn(chunked);
        s.run_until(ms(32_100));
        assert_eq!(store_revisions(&s), [REV + 1, REV + 2, REV + 3, REV + 4]);
        assert_eq!(s.schedule().deadline(), Some(ms(32_110)), "the newer turn keeps its original deadline");
        assert_eq!(thinking_changes(&s), [(ms(2_110), true)]);

        // Stop one tick before Thinking expires, so a leftover deadline would precede the close deadline.
        s.push(ms(32_105), InputKind::UserStop);
        s.run_until(ms(32_105));
        assert!(matches!(s.sent().last(), Some((_, Sent::Effect(Effect::UiState(ui)))) if ui.phase == Phase::Closing && !ui.thinking));
        assert_eq!(s.schedule().deadline(), Some(ms(34_105)));
        s.run_until(ms(34_105));
        assert_eq!(s.schedule().phase(), Phase::Closed);
        assert_eq!(s.schedule().deadline(), None);
    }
}

#[test]
fn only_an_applied_new_microphone_task_starts_thinking() {
    for chunked in [false, true] {
        let mut s = open();
        let spoken = json!({"id":219,"source":"spoken_summary","state":"active"});
        let done = json!({"id":219,"state":"done"});
        task_update(&mut s, 2_000, REV - 1, 220, json!([spoken]), chunked); // stale
        task_update(&mut s, 2_050, REV, 220, json!([spoken]), chunked);
        task_update(&mut s, 2_100, REV + 1, 220, json!([done]), chunked);
        task_update(&mut s, 2_150, REV + 2, 220, json!([spoken]), chunked); // existing task
        s.run_until(ms(2_200));
        let delay = if chunked { 20 } else { 0 };
        assert_eq!(thinking_changes(&s), [(ms(2_050 + delay), true), (ms(2_100 + delay), false)]);
    }
}

#[test]
fn guard_interrupt_clears_thinking_on_an_open_call() {
    let mut s = open();
    submit(&mut s, 2_000, TextSource::Typed);
    s.push(ms(2_020), InputKind::Physical(PhysicalInput { at: ms(2_020), scope: Scope::Pointer, kind: PhysicalKind::Motion }));
    s.run_until(ms(2_025));
    assert_eq!(thinking_changes(&s), [(ms(2_010), true), (ms(2_020), false)]);
    assert_eq!(s.schedule().phase(), Phase::Open);
    assert_eq!(s.schedule().deadline(), None);
}

#[test]
fn server_error_clears_thinking_on_an_open_call() {
    let mut s = open();
    submit(&mut s, 2_000, TextSource::Typed);
    s.push_text(ms(2_020), TRANSIENT_ERROR);
    s.run_until(ms(2_025));
    assert_eq!(thinking_changes(&s), [(ms(2_010), true), (ms(2_020), false)]);
    assert_eq!(s.schedule().phase(), Phase::Open);
    assert_eq!(s.schedule().deadline(), None);
}

const TRANSIENT_ERROR: &str = r#"{"type":"error","error":{"code":"transient","message":"Try again"}}"#;

#[test]
fn a_delayed_microphone_assembly_cannot_restart_thinking_after_an_error() {
    let mut s = open();
    let spoken = json!({"id":219,"source":"spoken_summary","state":"active"});
    task_update(&mut s, 2_000, REV, 220, json!([spoken]), true);
    s.push_text(ms(2_010), TRANSIENT_ERROR);
    s.run_until(ms(2_100));
    assert!(thinking_changes(&s).is_empty());
    assert_eq!(store_revisions(&s), [REV + 1]);
}

// ---------------------------------------------------------------------------------------------
// Accept, commit, acknowledge
// ---------------------------------------------------------------------------------------------

#[test]
fn an_update_is_written_with_its_body_and_acknowledged_only_after_the_commit() {
    let mut s = open();
    s.push_text(ms(1_500), &inline("upd:1", REV));
    s.run_until(ms(1_515));
    let sent = s.take_sent();
    let put = sent.iter().find_map(|(t, e)| match e {
        Sent::Body { effect: Effect::StorePut { revision, update }, body } => Some((*t, *revision, *update, body.clone())),
        Sent::Wire { .. } | Sent::Body { .. } | Sent::Effect(_) => None,
    });
    let (t, revision, update, body) = put.expect("the put carries its bytes");
    assert_eq!((t, revision), (ms(1_500), Revision(REV + 1)));
    assert!(matches!(update, JobRef::Text { at: TextAt::Held(_), .. }));
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), update_obj("upd:1", REV), "the span is the `update` object");
    assert!(acks(&sent).is_empty(), "no acknowledgement before the store commits");
    s.run_until(ms(1_600));
    assert_eq!(acks(s.sent()), [(ms(1_520), "upd:1".to_owned(), REV + 1)]);
    assert_eq!(store_revisions(&s), [REV + 1]);
}

#[test]
fn acks_leave_in_update_order_when_the_store_commits_in_a_burst() {
    let mut s = open();
    s.store_mut().unwrap().pause();
    for n in 0..6 {
        s.push_text(ms(1_500 + 10 * n), &inline(&format!("upd:{n}"), REV + n));
    }
    s.run_until(ms(2_000));
    assert!(acks(s.sent()).is_empty());
    s.resume_store(ms(2_100));
    s.run_until(ms(2_200));
    let got = acks(s.sent());
    assert!(got.iter().all(|(t, _, _)| *t == ms(2_100)), "one burst: {got:?}");
    let want: Vec<(String, u64)> = (0..6).map(|n| (format!("upd:{n}"), REV + n + 1)).collect();
    assert_eq!(ack_ids(s.sent()), want);
}

/// The fake store is FIFO (spec O2): a resume does not let a held answer overtake a write still in
/// flight, so no acknowledgement leaves before its own write's commit.
#[test]
fn a_resumed_store_answers_after_the_write_still_in_flight() {
    let mut s = open();
    s.push_text(ms(1_500), &inline("upd:1", REV));
    s.run_until(ms(1_505));
    s.store_mut().unwrap().pause();
    s.push_text(ms(1_510), &inline("upd:2", REV + 1));
    s.run_until(ms(1_512));
    s.resume_store(ms(1_514));
    s.run_until(ms(1_600));
    let got = acks(s.sent());
    assert_eq!(ack_ids(s.sent()), [("upd:1".to_owned(), REV + 1), ("upd:2".to_owned(), REV + 2)]);
    assert!(got.iter().all(|(t, _, _)| *t >= ms(1_520)), "upd:1 commits at 1 520, upd:2 not before it: {got:?}");
}

// ---------------------------------------------------------------------------------------------
// The memory rules: refused, never acknowledged, nothing written
// ---------------------------------------------------------------------------------------------

fn refused(text: &str) {
    let mut s = open();
    s.push_text(ms(1_500), text);
    s.run_until(ms(2_000));
    assert!(acks(s.sent()).is_empty(), "{text}");
    assert!(store_revisions(&s).is_empty(), "{text}");
    // Then a good update at the unchanged revision is still accepted.
    s.push_text(ms(2_000), &inline("upd:ok", REV));
    s.run_until(ms(2_100));
    if s.schedule().phase() == Phase::Open {
        assert_eq!(ack_ids(s.sent()), [("upd:ok".to_owned(), REV + 1)], "{text}");
    }
}

#[test]
fn stale_base_revision_is_refused() {
    refused(&inline("upd:1", REV - 1));
    refused(&inline("upd:1", REV + 1));
}

#[test]
fn missing_base_revision_is_refused() {
    let mut u = update_obj("upd:1", REV);
    u.as_object_mut().unwrap().remove("base_revision");
    refused(&json!({"type":"memory.update","event_id":"evt:3","update":u}).to_string());
}

#[test]
fn missing_update_id_is_refused() {
    let mut u = update_obj("upd:1", REV);
    u.as_object_mut().unwrap().remove("update_id");
    refused(&json!({"type":"memory.update","event_id":"evt:3","update":u}).to_string());
}

#[test]
fn both_bodies_are_refused() {
    let chunk = json!({"update_id":"upd:1","index":0,"count":1,"data":b64(update_obj("upd:1", REV).to_string().as_bytes())});
    refused(&json!({"type":"memory.update","event_id":"evt:3","update":update_obj("upd:1", REV),"chunk":chunk}).to_string());
}

#[test]
fn chunk_out_of_order_is_refused() {
    let body = update_obj("upd:c", REV).to_string();
    let (a, b) = body.split_at(body.len() / 2);
    let mut s = open();
    // A stream that starts past index 0 is not started.
    s.push_text(ms(1_500), &chunk_msg("upd:c", 1, 2, &b64(b.as_bytes())));
    s.run_until(ms(2_000));
    assert!(acks(s.sent()).is_empty());
    assert!(!s.sent().iter().any(|(_, e)| matches!(e, Sent::Body { effect: Effect::ChunkPut { .. }, .. })));
    // And a stream that skips an index is broken and stays broken.
    s.push_text(ms(2_000), &chunk_msg("upd:d", 0, 3, &b64(a.as_bytes())));
    s.push_text(ms(2_010), &chunk_msg("upd:d", 2, 3, &b64(b.as_bytes())));
    s.push_text(ms(2_020), &chunk_msg("upd:d", 1, 3, &b64(b.as_bytes())));
    s.run_until(ms(3_000));
    assert!(acks(s.sent()).is_empty());
    assert!(s.sent().iter().any(|(_, e)| matches!(e, Sent::Effect(Effect::ChunkDrop { .. }))));
    assert!(store_revisions(&s).is_empty());
}

#[test]
fn interleaved_chunks_are_refused_and_the_first_update_completes() {
    let first = update_obj("upd:a", REV).to_string();
    let (a1, a2) = first.split_at(first.len() / 2);
    let mut s = open();
    s.push_text(ms(1_500), &chunk_msg("upd:a", 0, 2, &b64(a1.as_bytes())));
    s.push_text(ms(1_510), &chunk_msg("upd:b", 0, 2, &b64(b"{\"update_id\":")));
    s.push_text(ms(1_520), &chunk_msg("upd:a", 1, 2, &b64(a2.as_bytes())));
    s.run_until(ms(2_000));
    assert_eq!(ack_ids(s.sent()), [("upd:a".to_owned(), REV + 1)]);
    assert_eq!(s.store().unwrap().bodies().last().map(|b| serde_json::from_slice::<Value>(b).unwrap()), Some(update_obj("upd:a", REV)));
}

#[test]
fn oversize_and_empty_chunks_are_refused() {
    refused(&chunk_msg("upd:1", 0, 1, &b64(&vec![b' '; 32_769])));
    refused(&chunk_msg("upd:1", 0, 1, ""));
    refused(&chunk_msg("upd:1", 0, 256, &b64(b"{}")));
}

#[test]
fn chunk_uid_mismatch_is_refused() {
    let body = update_obj("upd:other", REV).to_string();
    let mut s = open();
    s.push_text(ms(1_500), &chunk_msg("upd:c", 0, 1, &b64(body.as_bytes())));
    s.run_until(ms(2_000));
    assert!(acks(s.sent()).is_empty());
    assert!(s.sent().iter().any(|(_, e)| matches!(e, Sent::Effect(Effect::ChunkDrop { assembly: 0 }))));
    assert!(store_revisions(&s).is_empty());
}

#[test]
fn a_chunked_update_is_joined_by_the_job_written_and_acknowledged() {
    let body = update_obj("upd:c", REV).to_string();
    let parts: Vec<&[u8]> = body.as_bytes().chunks(20).collect();
    let count = u32::try_from(parts.len()).unwrap();
    let mut s = open();
    for (i, p) in parts.iter().enumerate() {
        let i = u32::try_from(i).unwrap();
        s.push_text(ms(1_500 + u64::from(i)), &chunk_msg("upd:c", i, count, &b64(p)));
    }
    s.run_until(ms(2_000));
    assert_eq!(ack_ids(s.sent()), [("upd:c".to_owned(), REV + 1)]);
    let put = s.sent().iter().find_map(|(_, e)| match e {
        Sent::Effect(Effect::StorePut { update, .. }) => Some(*update),
        Sent::Wire { .. } | Sent::Body { .. } | Sent::Effect(_) => None,
    });
    assert_eq!(put, Some(JobRef::Assembly(0)));
    assert_eq!(s.store().unwrap().bodies(), [body.into_bytes()]);
}

/// Review 32 ruling: the body under the real server's names (`tasks`, `items`, `files`, recorded
/// in `real-server-active-submit-144`) is written and acknowledged, inline and joined from chunks.
#[test]
fn an_update_under_the_real_servers_names_is_written_and_acknowledged() {
    let real = |uid: &str, base: u64| {
        json!({"update_id":uid,"base_revision":base,"next_task_id":209,"tasks":[],"delete_task_ids":[],
            "items":[{"id":"session#/window0/item000002","kind":"reasoning","task_ids":[],"revision":1,"ciphertext_len":164}],
            "files":[],"delete_file_ids":[]})
    };
    let mut s = open();
    s.push_text(ms(1_500), &json!({"type":"memory.update","event_id":"evt:r","update":real("upd:1", REV)}).to_string());
    let body = real("upd:2", REV + 1).to_string();
    let parts: Vec<&[u8]> = body.as_bytes().chunks(40).collect();
    let count = u32::try_from(parts.len()).unwrap();
    for (i, p) in parts.iter().enumerate() {
        let i = u32::try_from(i).unwrap();
        s.push_text(ms(1_600 + u64::from(i)), &chunk_msg("upd:2", i, count, &b64(p)));
    }
    s.run_until(ms(2_000));
    assert_eq!(ack_ids(s.sent()), [("upd:1".to_owned(), REV + 1), ("upd:2".to_owned(), REV + 2)]);
    assert_eq!(s.schedule().phase(), Phase::Open);
}

/// Plan 8.5, M8: a body the reference cannot decode closes `protocol_error` before any store
/// write, inline or joined from chunks: one without a required field, and joined bytes that are not
/// UTF-8, not JSON, or JSON but not one object.
#[test]
fn a_malformed_body_closes_before_any_store_write() {
    let mut bad = update_obj("upd:1", REV);
    bad.as_object_mut().unwrap().remove("next_task_id");
    let mut cases = vec![json!({"type":"memory.update","event_id":"evt:b","update":bad}).to_string()];
    let bad_text = bad.to_string();
    let joined: [&[u8]; 6] = [bad_text.as_bytes(), &[0xff, 0xfe, 0x7b], br#"{"update_id":"upd:1","#, b"[1,2]", b"null", br#""upd:1""#];
    cases.extend(joined.iter().map(|bytes| chunk_msg("upd:1", 0, 1, &b64(bytes))));
    for text in cases {
        let mut s = open();
        s.push_text(ms(1_500), &text);
        s.run_until(ms(2_000));
        assert_eq!(s.schedule().close_reason(), Some(CloseReason::ProtocolError), "{text}");
        assert!(store_revisions(&s).is_empty() && acks(s.sent()).is_empty(), "{text}");
        let put = s
            .sent()
            .iter()
            .any(|(_, e)| matches!(e, Sent::Effect(Effect::StorePut { .. }) | Sent::Body { effect: Effect::StorePut { .. }, .. }));
        assert!(!put, "{text}");
    }
}

#[test]
fn a_stalled_chunk_stream_is_dropped_after_10_s_o_s2() {
    let mut s = open();
    s.push_text(ms(1_500), &chunk_msg("upd:c", 0, 2, &b64(b"{\"update_id\":")));
    s.run_until(ms(11_495));
    assert!(!s.sent().iter().any(|(_, e)| matches!(e, Sent::Effect(Effect::ChunkDrop { .. }))));
    s.run_until(ms(11_600));
    let drop = s.sent().iter().find(|(_, e)| matches!(e, Sent::Effect(Effect::ChunkDrop { .. }))).map(|(t, _)| *t);
    assert_eq!(drop, Some(ms(11_500)));
    assert_eq!(s.schedule().phase(), Phase::Open);
}

#[test]
fn a_store_failure_closes_store_unreadable_without_acknowledging() {
    let mut s = open();
    s.push_text(ms(1_500), &inline("upd:1", REV));
    s.run_until(ms(1_600));
    s.store_mut().unwrap().fail_next();
    s.push_text(ms(1_700), &inline("upd:2", REV + 1));
    s.run_until(ms(2_000));
    assert_eq!(ack_ids(s.sent()), [("upd:1".to_owned(), REV + 1)]);
    assert_eq!(s.schedule().close_reason(), Some(CloseReason::StoreUnreadable));
    assert!(matches!(s.schedule().phase(), Phase::Closing | Phase::Closed));
}

/// While `Closing`, routing drops a `memory.update` (spec 2.3): applied after the stop, even in the
/// stop's own tick, it is neither written nor acknowledged.
#[test]
fn a_memory_update_applied_while_closing_is_not_written_or_acknowledged() {
    let mut s = open();
    s.push(ms(1_500), InputKind::UserStop);
    s.push_text(ms(1_502), &inline("upd:same-tick", REV));
    s.tick_at(ms(1_505));
    assert_eq!(s.schedule().phase(), Phase::Closing);
    s.push_text(ms(1_600), &inline("upd:later", REV));
    s.push_text(ms(1_610), &chunk_msg("upd:c", 0, 1, &b64(b"{}")));
    s.run_until(ms(2_000));
    assert!(acks(s.sent()).is_empty());
    assert!(store_revisions(&s).is_empty(), "nothing written");
    assert_eq!(s.schedule().metrics().dropped_after_close, 3);
}

/// Where `session.close` sits among the sent messages.
fn close_index(s: &Sim) -> Option<usize> {
    s.sent().iter().position(|(_, e)| matches!(e, Sent::Wire { out: Out::SessionClose, .. }))
}

/// `AckRevTracksState`: an update applied before the stop is acknowledged before `session.close`
/// (follow-up Q7), so the store's revision and the last acknowledged one agree.
#[test]
fn a_commit_in_flight_at_user_stop_is_acked_before_close() {
    let mut s = open();
    s.push_text(ms(1_500), &inline("upd:1", REV));
    s.push(ms(1_505), InputKind::UserStop);
    s.run_until(ms(2_000));
    assert_eq!(store_revisions(&s), [REV + 1]);
    assert_eq!(ack_ids(s.sent()), [("upd:1".to_owned(), REV + 1)]);
    let ack = s.sent().iter().position(|(_, e)| matches!(e, Sent::Wire { out: Out::MemoryUpdated(_), .. })).unwrap();
    assert!(ack < close_index(&s).unwrap(), "the ack goes out before session.close");
    assert_eq!(s.schedule().close_reason(), Some(CloseReason::UserStop));
}

/// A commit that never lands does not hold the close for ever: no ack, `session.close` after the wait.
#[test]
fn a_commit_that_never_lands_delays_the_close_only_briefly() {
    let mut s = open();
    s.store_mut().unwrap().pause();
    s.push_text(ms(1_500), &inline("upd:1", REV));
    s.push(ms(1_505), InputKind::UserStop);
    s.run_until(ms(1_900));
    assert_eq!(close_index(&s), None, "waiting for the commit");
    s.run_until(ms(3_000));
    assert!(close_index(&s).is_some());
    assert!(acks(s.sent()).is_empty());
}
