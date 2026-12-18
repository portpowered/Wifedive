//! Replay the recorded request against an identifiable opening archive. The recording
//! contains the request and updates, but omits the original item payloads.

use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::Revision;
use portos_skydive_core::sim::Sent;
use portos_skydive_core::wire::history::{FRAME_HEADER_LEN, decode_frame, inflate_page};
use portos_skydive_core::wire::types::Out;
use serde_json::json;

use super::golden::{Opts, run_with, scenario};

#[test]
fn pagination_replays_11144_after_the_11151_ack() {
    if crate::private_goldens::require().is_none() {
        return;
    }
    let rec = scenario("model-tools").into_iter().find(|r| r.id == "model-history-pagination-155").unwrap();
    let original = json!([{"id":"opening-item","created":1}]);
    let run = run_with(&rec, Opts::CORE, |r| {
        r.sim.store_mut().unwrap().preload(&json!({"items":original}).to_string());
    });
    let sim = &run.replay.sim;
    let ack = sim
        .sent()
        .iter()
        .find_map(|(t, s)| match s {
            Sent::Wire { out: Out::MemoryUpdated(m), .. } if m.revision == Some(Revision(11_151)) => Some(*t),
            _ => None,
        })
        .unwrap();
    let (requested, request) = run.history_requests.first().unwrap();
    assert!(ack <= *requested);
    assert_eq!(request["origin_revision"], 11_144);
    let pool = sim.store().unwrap().frames();
    let mut stream = Vec::new();
    for (time, s) in sim.sent() {
        let Sent::Effect(Effect::WireHistory(f)) = s else { continue };
        assert!(time >= requested);
        let frame = pool.get(f.index as usize).unwrap().bytes();
        let header = decode_frame(frame).unwrap();
        assert_eq!(header.origin, Revision(11_144));
        if header.page == 2 {
            stream.extend_from_slice(frame.get(FRAME_HEADER_LEN..).unwrap());
        }
    }
    let item_page = inflate_page(&stream, 4096).unwrap();
    assert!(item_page == original.to_string().as_bytes(), "the opening page must exclude later commits");
}
