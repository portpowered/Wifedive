//! Feed encoder output directly to the production sink without opening a display or GPU.
#![allow(clippy::unwrap_used, reason = "fixture access units have known NALs")]

use super::*;
use crate::clock::NtpMs;
use crate::nal::{INSPECT_LEVEL, NAL_IDR, NAL_PPS, NAL_SEI, NAL_SPS, level_for, nal_type, nal_units};
use crate::{FrameSeq, stime::hex};

fn output(nals: &str, time: i64) -> Vec<u8> {
    let now = MonoTime(0);
    let map = ClockMap { mono0: now, ntp0: NtpMs(0) };
    let kind = FrameKind::Inspect;
    let letterbox = Letterbox::new(Size::new(1920, 1080), kind, 1.0, Epoch(1));
    let pending = Pending {
        mark: CaptureMark::new(&map, FrameSeq(1), now, letterbox.epoch, true),
        source: now,
        arrived_at: now,
        fresh: true,
        submitted_at: now,
        accepted_at: Some(now),
        inspect_selected_at: Some(now),
        letterbox,
        send: None,
    };
    let mut sent = Vec::new();
    let mut sink = Sink {
        kind,
        level: level_for(letterbox.picture, crate::CONTEXT_FPS),
        ring: &mut SurfaceRing::default(),
        inflight: &mut InflightMarks::default(),
        keyframe: &mut KeyframeLatch::default(),
        gate: &mut StreamGate::default(),
        scheduler: &mut FrameScheduler::new(crate::pace::Pacing::default()),
        out: &mut Vec::new(),
        on_frame: &mut |frame| sent.extend_from_slice(frame.annex_b),
        own: None,
        own_out: false,
        error: None,
    };
    sink.submitted(0, 1, pending, true);
    sink.submitted(1, 2, pending, true);
    sink.accept(&hex(nals), time);
    assert!(sink.error.is_none());
    sent
}

// Test vectors from transport::synthetic::StillPicture for a 1080p display.
// Each flat grey macroblock takes one byte, so the slices need no binary fixture.
const CONTEXT_SPS: &str = "0000012742001f95a010012640";
const INSPECT_SPS: &str = "0000012742001f95a01781afe9";

fn grey(sps: &str, blocks: usize) -> String {
    format!("{sps}00000128ce3c800000016588804a{}80", "27".repeat(blocks))
}

#[test]
fn one_decoder_switches_from_context_to_the_written_still_and_back() {
    let context = hex(&grey(CONTEXT_SPS, 64 * 36));
    let still = output(&grey(INSPECT_SPS, 94 * 53), 2);
    let sps = crate::nal::summarize(&still).sps.unwrap();
    assert_eq!(sps.profile_level_id()[2], INSPECT_LEVEL);
    let mut decoder = portos_rtc_receiver::Decoder::new().unwrap();
    for (au, size) in [(&context, (1024, 576)), (&still, (1504, 846)), (&context, (1024, 576))] {
        let decoded = decoder.decode(au).unwrap().map(|p| (p.width, p.height));
        // Some Windows editions hold the picture back until asked for it.
        let decoded = decoded.or_else(|| decoder.flush().unwrap().map(|p| (p.width, p.height)));
        assert_eq!(decoded, Some(size));
    }
}

#[test]
fn only_the_requested_sample_with_both_parameter_sets_leaves_the_inspect_encoder() {
    let sps = INSPECT_SPS;
    let pps = "00000128ce3c80";
    let idr = "000001659a";
    let good = format!("{sps}{pps}{idr}");
    let wrong_size = grey(CONTEXT_SPS, 64 * 36);
    assert_eq!(crate::nal::inspect_picture(&hex(&wrong_size)), Some(Size::new(1024, 576)));
    assert!(output(&wrong_size, 2).is_empty(), "current sample has context dimensions");
    assert!(output(&good, 1).is_empty(), "old sample");
    for bad in [idr.to_owned(), format!("{sps}{idr}"), format!("{pps}{idr}"), format!("{sps}{pps}000001419a")] {
        assert_eq!(output(&bad, 2).len(), 0);
    }
    assert_eq!(nal_units(&output(&good, 2)).map(nal_type).collect::<Vec<_>>(), [NAL_SEI, NAL_SPS, NAL_PPS, NAL_IDR]);
}
