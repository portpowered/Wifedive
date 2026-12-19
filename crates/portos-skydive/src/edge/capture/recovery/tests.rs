#![allow(clippy::panic, clippy::unwrap_used, reason = "fixtures assert successful startup and delivery")]

use super::super::*;
use crate::edge::capture::fake::{Fake, IDR, Script, builder, session_rings};
use crate::edge::{InspectCell, MediaCounts, MediaSignals};
use portos_skydive_core::ids::FrameSeq;
use portos_skydive_core::input::InputKind;
use portos_skydive_media::Epoch as MediaEpoch;
use portos_skydive_media::nal::{NAL_IDR, NAL_PPS, NAL_SEI, NAL_SPS, nal_type, nal_units};
use portos_skydive_transport::transport::Outbound;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

fn context_frame(clock: crate::clock::SessionClock, source: &Fake, seq: u64, bytes: &[u8]) -> Taken {
    let kind = FrameKind::Context;
    let letterbox = source.letterbox(kind);
    let mono = media::MonoTime(clock.media.mono0.0 + seq * media::NS_PER_MS);
    let mark = portos_skydive_media::CaptureMark::new(&clock.media, portos_skydive_media::FrameSeq(seq), mono, letterbox.epoch, false);
    let mut annex_b = Vec::new();
    mark.stime(mono).write_nal(&mut annex_b);
    annex_b.extend_from_slice(bytes);
    Taken::of(&Frame {
        mark,
        kind,
        letterbox,
        annex_b: &annex_b,
        source: mono,
        arrived: mono,
        source_fresh: true,
        reason: None,
        postponed: false,
        submitted: mono,
        encoded: mono,
        accepted: None,
        inspect_selected: None,
    })
}

#[test]
fn a_replacement_waits_for_an_idr_with_parameters_that_the_link_accepts() {
    let ((senders, mut rings), time) = session_rings();
    let (link, rx) = sync_channel(1);
    let clock = crate::clock::SessionClock::from(media::ClockMap {
        mono0: media::MonoTime(time.map().mono0.0),
        ntp0: media::NtpMs(time.map().ntp0.0),
    });
    let ctx = MediaCtx {
        link: link.clone(),
        time,
        clock,
        marks: senders.capture,
        inspect: Arc::new(InspectCell::default()),
        signals: MediaSignals::default(),
        stop: Arc::new(AtomicBool::new(false)),
        counts: Arc::new(MediaCounts::default()),
        release: crate::edge::input::ReleaseHandle::default(),
    };
    let script = Arc::new(Mutex::new(Script::default()));
    let mut build = builder(Arc::clone(&script));
    let source = build().unwrap();
    let mut real = Real::new(source, build, Arc::new(EpochMaps::new()), ctx);
    let mut source = Fake(script);
    let kind = FrameKind::Context;
    real.recovery.require_idr(kind);
    let mut deliver = |seq, bytes: &[u8]| {
        let frame = context_frame(clock, &source, seq, bytes);
        let stime = nal_units(&frame.annex_b).next().unwrap().to_vec();
        assert!(real.deliver(&mut source, frame));
        stime
    };
    let delta = &[0, 0, 1, 0x41, 0x9a];
    let bare_idr = &[0, 0, 1, 0x65, 0xb4];
    deliver(1, bare_idr);
    assert!(rx.try_recv().is_err() && rings.capture.try_next().is_none(), "bare IDR was refused");
    link.try_send(Outbound::Text("occupies the link".into())).unwrap();
    deliver(2, IDR);
    assert!(matches!(rx.try_recv().unwrap(), Outbound::Text(_)));
    assert!(rings.capture.try_next().is_none(), "refused IDR did not advance freshness");
    deliver(3, delta);
    assert!(rx.try_recv().is_err() && rings.capture.try_next().is_none(), "refused IDR did not open the gate");
    let stime = deliver(4, bare_idr);
    let Outbound::ObservedVideo { annex_b, .. } = rx.try_recv().unwrap() else { panic!("expected the rebuilt IDR") };
    let nals: Vec<_> = nal_units(&annex_b).collect();
    assert_eq!(nals.iter().map(|nal| nal_type(nal)).collect::<Vec<_>>(), [NAL_SEI, NAL_SPS, NAL_PPS, NAL_IDR]);
    assert_eq!(nals.first().copied(), Some(stime.as_slice()));
    assert!(nals.iter().copied().skip(1).eq(nal_units(IDR).take(2).chain(nal_units(bare_idr))));
    assert!(matches!(rings.capture.try_next().unwrap().item, InputKind::CaptureMark(m) if m.seq == FrameSeq(4)));
    deliver(5, delta);
    assert!(matches!(rx.try_recv().unwrap(), Outbound::ObservedVideo { .. }));
    assert!(matches!(rings.capture.try_next().unwrap().item, InputKind::CaptureMark(m) if m.seq == FrameSeq(5)));
}

#[test]
fn retained_parameters_belong_to_the_replacement_lane_and_display_epoch() {
    let mut recovery = Recovery::default();
    let kind = FrameKind::Context;
    let first = MediaEpoch(1);
    let next = MediaEpoch(2);
    let bare_idr = [0, 0, 1, 0x65, 0x9a];
    recovery.require_idr(kind);
    recovery.require_idr(FrameKind::Inspect);
    assert!(recovery.prepare(kind, first, first, &mut IDR.to_vec()));
    assert!(!recovery.prepare(FrameKind::Inspect, first, first, &mut bare_idr.to_vec()));
    assert!(!recovery.prepare(kind, first, next, &mut IDR.to_vec()));
    assert!(!recovery.prepare(kind, next, next, &mut bare_idr.to_vec()));
    assert!(recovery.prepare(kind, next, next, &mut IDR.to_vec()));
    recovery.require_idr(kind);
    assert!(!recovery.prepare(kind, next, next, &mut bare_idr.to_vec()));
}
