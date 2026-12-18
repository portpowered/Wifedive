//! History (C12) through the tick with the sim's fake store (Task 5): a snapshot behind the puts of
//! its tick, frames in (page, chunk) order with consistent headers (I7), pacing by the send-buffer
//! credit, no frames after `session.close`, and attachments answered unavailable.
#![allow(clippy::disallowed_methods, clippy::too_many_lines, clippy::unwrap_used, clippy::indexing_slicing, clippy::assert_is_empty)]

use std::fmt::Write;
use std::io::Read;

use flate2::read::GzDecoder;
use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::{Epoch, Revision};
use portos_skydive_core::input::InputKind;
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::schedule::SessionConfig;
use portos_skydive_core::sim::{FakeCapture, FakeStore, FakeTransport, Sent, Sim};
use portos_skydive_core::systems::history::{DEFAULT_CREDIT, FRAME_COST};
use portos_skydive_core::systems::lifecycle::{LifecycleConfig, SessionExpect};
use portos_skydive_core::time::{MonoTime, NtpMs};
use portos_skydive_core::wire::history::{FRAME_CHUNK_MAX, FRAME_HEADER_LEN, FrameHeader, decode_frame};
use portos_skydive_core::wire::types::Out;
use serde_json::{Value, json};

const REV: u64 = 11_144;

fn ms(n: u64) -> MonoTime {
    MonoTime::from_ms(n)
}

/// Open at revision 11144 by 1 200 ms over `store`, which answers 20 ms after each effect.
fn open(store: FakeStore) -> Sim {
    open_with(store, false)
}

/// Like `open`; with `capture`, the fake capture marks frames, so commands are fresh.
fn open_with(store: FakeStore, capture: bool) -> Sim {
    let cfg = SessionConfig {
        seed: 9,
        epoch: Epoch(1),
        lifecycle: LifecycleConfig {
            t_offer: ms(1_000),
            t_answer: ms(1_050),
            expect: SessionExpect { ids: None, window_index: 0, revision: Some(Revision(REV)), history_number: Some(91), history: None },
        },
        quiet: portos_skydive_core::systems::guard::QuietPeriods::default(),
    };
    let mut s = Sim::new(cfg, ms(1_000), NtpMs(4_006_385_000_000));
    if capture {
        s.capture = Some(FakeCapture::new(ms(1_000), Epoch(1)));
    }
    s.attach_store(store);
    s.push(ms(1_131), InputKind::DcOpen);
    let created = json!({"type":"session.created","event_id":"evt:1","session":{"id":"sess_1","state_revision":REV,
        "window_index":0,"history":{"number":91,"id":"hist:1"},"tools":[]}});
    s.push_text(ms(1_131), &created.to_string());
    s.run_until(ms(1_200));
    assert_eq!(s.schedule().phase(), Phase::Open);
    s.take_sent();
    s
}

fn request(page: u64) -> String {
    json!({"type":"memory.history.request","event_id":"evt:h","origin_revision":REV,"page_index":page,"stream":"gzip-binary-v1"})
        .to_string()
}

/// Deterministic text gzip cannot shrink much: hex of a linear congruential sequence.
fn noise(seed: u64, len: usize) -> String {
    let mut x = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    let mut s = String::with_capacity(len);
    while s.len() < len {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        write!(s, "{:016x}", x >> 1).unwrap();
    }
    s.truncate(len);
    s
}

/// A store holding two tasks, a file and `items` items of `size` bytes of noise each.
fn store_with(items: u64, size: usize) -> FakeStore {
    let mut store = FakeStore::new(20);
    store.preload(&json!({"upsert_tasks":[{"id":1},{"id":2}],"upsert_files":[{"id":"f1","name":"a.txt"}]}).to_string());
    for i in 0..items {
        store.preload(&json!({"upsert_items":[{"id":format!("i{i}"),"created":i,"text":noise(i, size)}]}).to_string());
    }
    store
}

/// The `WireHistory` frames sent, with their tick and header.
fn frames(s: &Sim) -> Vec<(MonoTime, u32, FrameHeader)> {
    let pool = s.store().unwrap().frames();
    s.sent()
        .iter()
        .filter_map(|(t, e)| match e {
            Sent::Effect(Effect::WireHistory(f)) => {
                let bytes = pool[f.index as usize].bytes();
                let h = decode_frame(bytes).unwrap();
                assert_eq!(h.payload_len as usize, bytes.len() - FRAME_HEADER_LEN);
                Some((*t, f.index, h))
            }
            Sent::Wire { .. } | Sent::Body { .. } | Sent::Effect(_) => None,
        })
        .collect()
}

/// The raw JSON of each page sent, by joining its chunks and gunzipping.
fn pages(s: &Sim) -> Vec<Value> {
    let pool = s.store().unwrap().frames();
    let mut out: Vec<Vec<u8>> = Vec::new();
    for (_, index, h) in frames(s) {
        if h.chunk_index == 0 {
            out.push(Vec::new());
        }
        out.last_mut().unwrap().extend_from_slice(&pool[index as usize].bytes()[FRAME_HEADER_LEN..]);
    }
    out.iter()
        .map(|gz| {
            let mut raw = String::new();
            GzDecoder::new(&gz[..]).read_to_string(&mut raw).unwrap();
            serde_json::from_str(&raw).unwrap()
        })
        .collect()
}

/// I7: per page, chunks `0..count` in order with one count; pages ascending; one origin.
fn assert_i7(got: &[(MonoTime, u32, FrameHeader)], origin: u64) {
    let mut want_page = None::<u64>;
    let mut want_chunk = 0;
    for (_, _, h) in got {
        assert_eq!(h.origin, Revision(origin));
        if h.chunk_index == 0 {
            if let Some(p) = want_page {
                assert!(want_chunk == 0, "page {p} ended early");
                assert!(h.page > p, "pages ascend: {} after {p}", h.page);
            }
            want_page = Some(h.page);
        }
        assert_eq!((Some(h.page), h.chunk_index), (want_page, want_chunk), "{h:?}");
        want_chunk = if h.chunk_index + 1 == h.chunk_count { 0 } else { want_chunk + 1 };
    }
    assert_eq!(want_chunk, 0, "the last page is complete");
}

#[test]
fn the_frame_cost_is_a_full_chunk_and_its_header() {
    assert_eq!(FRAME_COST as usize, FRAME_HEADER_LEN + FRAME_CHUNK_MAX);
    assert_eq!(DEFAULT_CREDIT, 262_144);
}

#[test]
fn a_snapshot_follows_the_put_of_its_tick_and_keeps_the_requested_origin() {
    let mut s = open(FakeStore::new(20));
    // The request arrives first, in the same tick as the update.
    s.push_text(ms(1_500), &request(0));
    let update = json!({"type":"memory.update","event_id":"evt:u","update":{"update_id":"upd:1","base_revision":REV,
        "next_task_id":8,"upsert_items":[{"id":"new","created":1}],"upsert_tasks":[{"id":7}],"delete_task_ids":[],"upsert_files":[],
        "delete_file_ids":[]}});
    s.push_text(ms(1_500), &update.to_string());
    s.run_until(ms(2_000));
    let order: Vec<&str> = s
        .sent()
        .iter()
        .filter_map(|(_, e)| match e {
            Sent::Body { effect: Effect::StorePut { .. }, .. } => Some("put"),
            Sent::Effect(Effect::Snapshot { .. }) => Some("snapshot"),
            Sent::Wire { .. } | Sent::Body { .. } | Sent::Effect(_) => None,
        })
        .collect();
    assert_eq!(order, ["put", "snapshot"]);
    assert_i7(&frames(&s), REV);
    assert_eq!(pages(&s), [json!([]), json!([])]);
    s.take_sent();
    let mut latest: Value = serde_json::from_str(&request(0)).unwrap();
    latest["origin_revision"] = json!(REV + 1);
    s.push_text(ms(2_010), &latest.to_string());
    s.run_until(ms(2_300));
    assert_i7(&frames(&s), REV + 1);
    assert_eq!(pages(&s), [json!([{"id":7}]), json!([]), json!([{"id":"new","created":1}])]);
}

#[test]
fn page_0_sends_every_page_in_order_with_consistent_headers_i7() {
    // Two pages of items, several chunks each.
    let mut s = open(store_with(12, 40_000));
    s.push(ms(1_300), InputKind::DcBuffered { free: u32::MAX, taken: 0 });
    s.push_text(ms(1_500), &request(0));
    s.run_until(ms(3_000));
    let got = frames(&s);
    assert!(got.len() > 8, "{}", got.len());
    assert_i7(&got, REV);
    let indices: Vec<u32> = got.iter().map(|(_, i, _)| *i).collect();
    assert_eq!(indices, (0..u32::try_from(got.len()).unwrap()).collect::<Vec<_>>(), "pool order");
    let pages = pages(&s);
    assert_eq!(pages.len(), 4);
    assert_eq!(pages[0], json!([{"id":2},{"id":1}]), "tasks by id descending, as the native app");
    let ids: Vec<&str> = pages[2..].iter().flat_map(|p| p.as_array().unwrap()).map(|i| i["id"].as_str().unwrap()).collect();
    assert_eq!(ids, (0..12).rev().map(|i| format!("i{i}")).collect::<Vec<_>>(), "items newest first across both pages");
}

#[test]
fn a_later_page_is_sent_alone_and_a_page_past_the_end_is_refused() {
    let mut s = open(store_with(1, 10));
    s.push_text(ms(1_500), &request(2));
    s.run_until(ms(2_000));
    let got = frames(&s);
    assert!(!got.is_empty() && got.iter().all(|(_, _, h)| h.page == 2));
    s.take_sent();
    s.push_text(ms(2_000), &request(9));
    s.run_until(ms(3_000));
    assert!(frames(&s).is_empty());
    assert!(s.sent().iter().any(|(_, e)| matches!(e, Sent::Effect(Effect::Snapshot { page: 9, .. }))));
    assert_eq!(s.schedule().close_reason(), Some(CloseReason::ProtocolError));
}

#[test]
fn frames_are_paced_by_the_send_buffer_credit() {
    let mut s = open(store_with(10, 60_000));
    s.push_text(ms(1_500), &request(0));
    s.run_until(ms(2_000));
    let first = frames(&s);
    // 256 KiB before any report: 7 frames, all in the tick the store answered.
    assert_eq!(first.len(), 7);
    assert!(first.iter().all(|(t, ..)| *t == ms(1_520)));
    // Then one frame per report of a little more than a frame's room, none on a smaller one.
    for (k, at) in [2_000, 2_100, 2_200].into_iter().enumerate() {
        let taken = u32::try_from(7 + k).unwrap();
        s.push(ms(at), InputKind::DcBuffered { free: FRAME_COST + 10, taken });
        s.push(ms(at + 50), InputKind::DcBuffered { free: FRAME_COST - 1, taken: taken + 1 });
        s.run_until(ms(at + 99));
        let got = frames(&s);
        assert_eq!(got.len(), 8 + k, "one more per report");
        assert_eq!(got.last().unwrap().0, ms(at));
    }
    // A report measured before the transport took the last frame leaves room for that frame.
    s.push(ms(2_500), InputKind::DcBuffered { free: 2 * FRAME_COST, taken: 9 });
    s.run_until(ms(2_599));
    assert_eq!(frames(&s).len(), 11, "room for 2, less the 1 in flight");
    // Room for everything: the rest go, in order.
    s.push(ms(3_000), InputKind::DcBuffered { free: u32::MAX, taken: 11 });
    s.run_until(ms(4_000));
    let all = frames(&s);
    assert_i7(&all, REV);
    assert_eq!(all.len(), s.store().unwrap().frames().len());
}

#[test]
fn a_transport_that_reports_on_drain_gets_a_122_frame_archive_through() {
    // As `minimal-memory-updated-139`, where the reference replayed 122 frames for one request.
    let mut s = open(store_with(24, 262_000));
    // A 1 MiB send buffer, reporting below 256 KiB, draining 2 MB/s (about 60 frames a second).
    s.attach_transport(FakeTransport::new(1 << 20, 1 << 18, 2_000));
    s.push_text(ms(1_500), &request(0));
    s.run_until(ms(20_000));
    let got = frames(&s);
    assert_eq!(s.store().unwrap().frames().len(), 122);
    assert_eq!(got.len(), 122, "every frame went, no wait without a report");
    assert_i7(&got, REV);
    let last = got.last().unwrap().0;
    assert!(last < ms(5_000), "paced by the drain, not stuck: last frame at {last:?}");
    let t = s.transport().unwrap();
    assert_eq!(t.taken(), 122);
    assert!(t.reports > 3, "{}", t.reports);
    assert_eq!(s.schedule().phase(), Phase::Open);
}

#[test]
fn no_binary_history_after_session_close() {
    let mut s = open(store_with(4, 60_000));
    s.push_text(ms(1_500), &request(0));
    s.push(ms(1_510), InputKind::Hangup);
    s.run_until(ms(3_000));
    assert!(frames(&s).is_empty(), "the frames came back after the close");
    assert!(s.sent().iter().any(|(_, e)| matches!(e, Sent::Wire { out: Out::SessionClose, .. })));
}

#[test]
fn an_absent_stream_sends_only_the_requested_legacy_json_page() {
    let mut s = open(store_with(1, 10));
    let legacy = json!({"type":"memory.history.request","event_id":"evt:h","origin_revision":REV,"page_index":0});
    s.push_text(ms(1_500), &legacy.to_string());
    s.run_until(ms(2_000));
    let sent: Vec<_> = s
        .sent()
        .iter()
        .filter_map(|(_, e)| match e {
            Sent::Effect(Effect::WireHistory(f)) => s.store().unwrap().frames().get(f.index as usize),
            _ => None,
        })
        .collect();
    let [portos_skydive_core::wire::history::HistoryPacket::Json(text)] = sent.as_slice() else { panic!("expected one JSON page") };
    let page: Value = serde_json::from_str(text).unwrap();
    assert_eq!(page["type"], "memory.history.page");
    assert_eq!(page["origin_revision"], REV);
    assert_eq!(page["page_index"], 0);
    assert_eq!(page["chunk_index"], 0);
    assert_eq!(page["chunk_count"], 1);
    assert_eq!(page["event_id"].as_str().unwrap().len(), 36);
    assert_eq!(page["data"], portos_skydive_core::wire::encode_base64(br#"[{"id":2},{"id":1}]"#));
    assert!(page.get("page").is_none());
    assert_eq!(s.schedule().phase(), Phase::Open);
}

#[test]
fn an_attachment_request_is_answered_unavailable() {
    let mut s = open(FakeStore::new(20));
    let req = json!({"type":"memory.attachment.request","event_id":"evt:a","transfer_id":"t1","attachment_id":"a1"});
    s.push_text(ms(1_500), &req.to_string());
    s.run_until(ms(1_600));
    let texts: Vec<Value> = s
        .sent()
        .iter()
        .filter_map(|(_, e)| match e {
            Sent::Wire { text, .. } => Some(serde_json::from_str(text).unwrap()),
            Sent::Body { .. } | Sent::Effect(_) => None,
        })
        .collect();
    assert_eq!(texts.len(), 1);
    let mut got = texts[0].clone();
    got.as_object_mut().unwrap().remove("event_id");
    assert_eq!(got, json!({"type":"memory.attachment.unavailable","transfer_id":"t1","attachment_id":"a1"}));
}

/// The ids of the command results sent, in order.
fn results(s: &Sim) -> Vec<String> {
    s.sent()
        .iter()
        .filter_map(|(_, e)| match e {
            Sent::Wire { out: Out::CommandResult(r), .. } => Some(r.command_id.as_str().to_owned()),
            Sent::Wire { .. } | Sent::Body { .. } | Sent::Effect(_) => None,
        })
        .collect()
}

#[test]
fn a_120_ink_batch_in_the_tick_frames_arrive_leaves_history_its_outbox_reserve() {
    // The reviewer's repro: Commands used to fill the outbox, and History's frames in the same
    // tick overflowed it (CLIENT_OVERLOADED).
    let run = |with_batch: bool| {
        // Enough history that the first tick of frames sends a full 32: History's whole share of
        // the reserve is used in the tick Commands answers inks.
        let mut s = open_with(store_with(60, 60_000), true);
        s.push(ms(1_300), InputKind::DcBuffered { free: u32::MAX, taken: 0 });
        s.push_text(ms(1_500), &request(0));
        if with_batch {
            let ink = json!({"type": "computer.ink", "tool": "pen", "points": ["350,185", "351,186", "352,187"]});
            let ups: Vec<Value> = (0..120)
                .map(|i| json!({"op":"ready","command_id":format!("ink{i}"),"command":ink,"input_video_capture_ntp_ms":4_006_385_000_500u64}))
                .collect();
            s.push_text(ms(1_520), &json!({"type":"computer.commands","event_id":"b1","batch_seq":1,"updates":ups}).to_string());
        }
        s.run_until(ms(3_000));
        s
    };
    let s = run(true);
    assert_eq!((s.schedule().phase(), s.schedule().close_reason()), (Phase::Open, None));
    assert_eq!(results(&s), (0..120).map(|i| format!("ink{i}")).collect::<Vec<_>>(), "every id once, in order");
    let got = frames(&s);
    let first = got.first().unwrap().0;
    assert!(results_at(&s, first) > 0, "frames and answers share a tick");
    assert!(got.len() > 32, "{} frames", got.len());
    assert_eq!(got.iter().filter(|(t, ..)| *t == first).count(), 32, "as many frames as one tick takes");
    assert_i7(&got, REV);
    let alone = frames(&run(false));
    let headers = |f: &[(MonoTime, u32, FrameHeader)]| f.iter().map(|(_, _, h)| *h).collect::<Vec<_>>();
    assert_eq!(headers(&got), headers(&alone), "history is served whole");
    assert_eq!(s.schedule().check(), Ok(()));
}

/// History's share of the outbox reserve is exactly what it needs: Commands fills the outbox up to
/// the reserve in the tick History sends its 32 frames. The batch is 62 stale inks (one effect and
/// about 160 bytes each) and then 66 fresh ones (three effects each: draw, result, telemetry), so
/// the outbox runs out of effects before text. Commands answers only with room for an answer's
/// worst case (4 effects): after 62 + 50 * 3 = 212 effects, 44 of 256 are free and 41 reserved
/// (History 33, the other systems after Commands 8), and 3 is short of 4. With History's share at
/// 32 (the reserve 40) a 51st fresh ink starts in this tick and this test fails; at 33 it passes. The overflow
/// itself cannot be shown one slot short: the snapshot left a tick earlier, and Review, Memory and
/// Lifecycle queue nothing in this tick, so their 8 reserved slots and the snapshot's stay free.
#[test]
fn commands_fill_the_outbox_exactly_to_the_reserve_in_the_tick_frames_go() {
    let mut s = open_with(store_with(60, 60_000), true);
    s.push(ms(1_300), InputKind::DcBuffered { free: u32::MAX, taken: 0 });
    s.push_text(ms(1_500), &request(0));
    let ink = json!({"type": "computer.ink", "tool": "pen", "points": ["350,185", "351,186", "352,187"]});
    let ups: Vec<Value> = (0..128)
        .map(|i| {
            let at = if i < 62 { 4_006_384_000_000u64 } else { 4_006_385_000_500 };
            json!({"op":"ready","command_id":format!("c{i}"),"command":ink,"input_video_capture_ntp_ms":at})
        })
        .collect();
    s.push_text(ms(1_520), &json!({"type":"computer.commands","event_id":"b1","batch_seq":1,"updates":ups}).to_string());
    s.run_until(ms(3_000));
    assert_eq!((s.schedule().phase(), s.schedule().close_reason()), (Phase::Open, None));
    assert_eq!(results(&s), (0..128).map(|i| format!("c{i}")).collect::<Vec<_>>(), "every id once, in order");
    let got = frames(&s);
    let first = got.first().unwrap().0;
    assert_eq!(got.iter().filter(|(t, ..)| *t == first).count(), 32, "History's 32 frames in that tick");
    let draws = s.sent().iter().filter(|(t, e)| *t == first && matches!(e, Sent::Effect(Effect::Draw(..)))).count();
    assert_eq!((results_at(&s, first), draws), (62 + 50, 50), "Commands stops at the reserve");
    assert_eq!(s.sent().iter().filter(|(t, _)| *t == first).count(), 62 + 50 * 3 + 32 + 1, "and the UiState after phase B");
    assert_eq!(s.schedule().check(), Ok(()));
}

/// How many command results left in the tick at `t`.
fn results_at(s: &Sim, t: MonoTime) -> usize {
    s.sent().iter().filter(|(at, e)| *at == t && matches!(e, Sent::Wire { out: Out::CommandResult(_), .. })).count()
}
