//! Legacy writes are REC tap times. No native evidence exists in those
//! recordings, so decoded motion can corroborate activity but cannot prove I or V.
use super::Analysis;
use crate::latency::{
    e2e::{Data, Engine},
    speech::{Audio, Speech},
};
use crate::recording::{Recording, read_media};
use portos_skydive_audio::{FRAME, RATE};
use portos_skydive_core::latency::{CommandKind, e2e::Quality};
use portos_skydive_core::time::NS_PER_S;
use std::io;

const PACKET_NS: u64 = FRAME as u64 * NS_PER_S / RATE as u64;
const PCM_SCALE: f32 = 32768.0;

#[derive(Default)]
struct Legacy {
    engine: Engine,
    speech: Speech,
    turn: u64,
    voice: u64,
    action: u64,
    batch: u64,
    first_audio: Option<(u64, u64)>,
}

impl Legacy {
    fn audio(&mut self, at: u64, rtp: u64, samples: &[f32]) {
        let (start, base) = *self.first_audio.get_or_insert((at.saturating_sub(PACKET_NS), rtp));
        let index = rtp.saturating_sub(base);
        let fallback = start + index.saturating_mul(NS_PER_S) / u64::from(RATE);
        self.speech.pcm(index, fallback, samples, &[], |a| match a {
            Audio::Start { at, index } => {
                self.turn += 1;
                self.voice = self.turn;
                self.engine.observe(at, Data::SpeechStart { turn: self.turn, sample_index: index, vad_version: 1 });
            }
            Audio::End { at, index, detected } => self.engine.observe(
                at,
                Data::SpeechEnd {
                    turn: self.voice,
                    sample_index: index,
                    detected_ns: detected,
                    vad_version: 1,
                    quality: Quality::LegacyEstimate,
                },
            ),
            Audio::Gap { at, index } => self.engine.observe(at, Data::Discontinuity { sample_index: index }),
            Audio::Anchor { .. } => {}
        });
    }

    fn batch(&mut self, at: u64, body: &serde_json::Value) {
        self.batch += 1;
        let turn = self.engine.active(at);
        for update in body["updates"].as_array().into_iter().flatten().filter(|u| u["op"] == "ready") {
            let name = update["command"]["type"].as_str().unwrap_or_default().trim_start_matches("computer.");
            let kind = serde_json::from_value(serde_json::json!(name)).unwrap_or(CommandKind::Unknown);
            self.action += 1;
            self.engine.observe(at, Data::CommandReady { turn, batch: self.batch, action: self.action, kind });
        }
    }
}

pub(super) fn estimate(rec: &mut Recording) -> io::Result<Analysis> {
    let mut report = Analysis { legacy_estimate: true, incomplete: true, ..Analysis::default() };
    let mut state = Legacy::default();
    let mut now = 0;
    #[cfg(all(windows, feature = "test-util"))]
    let mut decoder = rec.rows().any(|r| r["type"] == "video.h264").then(portos_skydive_media::LegacyDecoder::open).flatten();
    for row in &rec.rows {
        let r = &row.value;
        now = r["dt_ns"].as_u64().unwrap_or(now);
        let d = &r["data"];
        match (r["signal"].as_str(), r["type"].as_str()) {
            (Some("client_out"), Some("input.text.append")) if d["source"] != "spoken_summary" => {
                state.turn += 1;
                state.engine.observe(now, Data::TextSent { turn: state.turn });
            }
            (Some("client_in"), Some("computer.commands")) => state.batch(now, d),
            (Some("client_media_out"), Some("audio.opus")) if d["wav_bytes"].as_u64().unwrap_or(0) > 0 => {
                let bytes = read_media(&mut rec.wav, d, "wav_offset", "wav_bytes")?;
                let pcm: Vec<_> = bytes.as_chunks::<2>().0.iter().map(|&b| f32::from(i16::from_le_bytes(b)) / PCM_SCALE).collect();
                if let Some(rtp) = d["rtp_time"].as_u64() {
                    state.audio(now, rtp, &pcm);
                }
            }
            #[cfg(all(windows, feature = "test-util"))]
            (Some("client_media_out"), Some("video.h264")) => {
                if let Some(decoder) = &mut decoder {
                    let unit = read_media(&mut rec.video, d, "offset", "bytes")?;
                    let mark = &d["capture_mark"];
                    let source = portos_skydive_media::nal::nal_units(&unit)
                        .find_map(portos_skydive_media::stime::Stime::parse_nal)
                        .map(|s| s.source_us.saturating_mul(portos_skydive_core::time::NS_PER_US))
                        .or_else(|| mark["mono_ns"].as_u64());
                    if let (Some(epoch), Some(t)) = (mark["epoch"].as_u64().and_then(|v| u32::try_from(v).ok()), source)
                        && let Some(c) = decoder.observe(&unit, epoch, t)
                        && c.fresh
                        && c.tiles != 0
                    {
                        report.changed_frames += 1;
                    }
                }
            }
            _ => {}
        }
        state.engine.evaluate(now, false);
        report.actions.extend(state.engine.completions());
    }
    state.engine.evaluate(now, true);
    report.actions.extend(state.engine.completions());
    for (_, m) in &mut report.actions {
        if m.speech_quality.is_some() {
            m.speech_quality = Some(Quality::LegacyEstimate);
        }
    }
    report.summary = state.engine.summary();
    report.summary.last = report.actions.last().map(|(_, m)| *m);
    Ok(report)
}
