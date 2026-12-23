//! Fake video receiver, microphone source and speaker for recorded media.

use std::collections::hash_map::DefaultHasher;
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;
use std::sync::{Arc, Mutex};

use portos_skydive_audio::{AudioDown, AudioError, AudioUp, FRAME, PcmSource, PlayTap, Pushed};
use portos_skydive_media::nal::{NAL_IDR, NAL_SLICE, nal_type, nal_units};
use portos_skydive_media::stime::Stime;
use portos_skydive_session::recording::Recording;
use portos_skydive_transport::synthetic::split_stap_a;
use portos_skydive_transport::transport::VideoMark;

const PCM_SCALE: f32 = 32768.0;

#[derive(Default)]
pub(super) struct Payloads {
    pub packets: usize,
    bytes: usize,
    hash: DefaultHasher,
}

impl Payloads {
    fn consume(&mut self, bytes: &[u8]) {
        self.packets += 1;
        self.bytes += bytes.len();
        bytes.hash(&mut self.hash);
    }

    fn signature(&self) -> (usize, usize, u64) {
        (self.packets, self.bytes, self.hash.finish())
    }

    pub fn matches_file(&self, dir: &Path, reader: &Recording, file: &str, signal: &str, kind: &str, pcm: bool) {
        let mut file = File::open(dir.join(file)).unwrap();
        let mut expected = Self::default();
        let mut buf = Vec::new();
        for row in reader.rows().filter(|row| row["signal"] == signal && row["type"] == kind) {
            let offset = if pcm { "wav_offset" } else { "offset" };
            let len = if pcm { "wav_bytes" } else { "bytes" };
            let data = &row["data"];
            buf.resize(data[len].as_u64().unwrap().try_into().unwrap(), 0);
            file.seek(SeekFrom::Start(data[offset].as_u64().unwrap())).unwrap();
            file.read_exact(&mut buf).unwrap();
            expected.consume(&buf);
        }
        assert!(expected.packets > 0 && expected.bytes > 0);
        assert!(self.signature() == expected.signature(), "replayed {kind} payloads differ from the indexed file");
    }
}

#[derive(Default)]
pub(super) struct Video {
    pub consumed: Payloads,
}

impl Video {
    pub fn receive(&mut self, annex_b: &[u8], mark: VideoMark) {
        let mut stime = None;
        let mut slice = false;
        let mut inspect_nal = |nal| {
            stime = stime.or_else(|| Stime::parse_nal(nal));
            slice |= matches!(nal_type(nal), NAL_SLICE | NAL_IDR) && nal.len() > 1;
        };
        for unit in nal_units(annex_b) {
            inspect_nal(unit);
            for nested in split_stap_a(unit) {
                inspect_nal(nested);
            }
        }
        assert!(slice, "recorded H.264 access unit has no picture slice");
        assert!(stime.unwrap().ntp_ms().0.abs_diff(mark.ntp_ms) <= 1);
        self.consumed.consume(annex_b);
    }
}

#[derive(Clone, Default)]
struct Samples(Arc<Mutex<Vec<f32>>>);

impl PcmSource for Samples {
    fn read(&mut self, out: &mut Vec<f32>) -> Result<(), AudioError> {
        out.append(&mut self.0.lock().unwrap());
        Ok(())
    }
}

pub(super) struct Mic {
    source: Samples,
    up: AudioUp,
    pub consumed: Payloads,
}

impl Mic {
    pub fn new() -> Self {
        let source = Samples::default();
        let up = AudioUp::new(Box::new(source.clone()), Arc::default()).unwrap();
        Self { source, up, consumed: Payloads::default() }
    }

    pub fn capture(&mut self, pcm: &[u8]) {
        assert_eq!(pcm.len(), FRAME * 2, "each uplink packet needs one PCM frame");
        let recorded = pcm.as_chunks::<2>().0.iter().map(|pair| f32::from(i16::from_le_bytes(*pair)) / PCM_SCALE);
        self.source.0.lock().unwrap().extend(recorded.clone());
        let made = self
            .up
            .poll_with_pcm(&mut |packet, samples| {
                assert_ne!(packet.opus.len(), 0);
                assert!(samples.iter().copied().eq(recorded.clone()), "microphone encoder consumed different samples");
                self.consumed.consume(pcm);
                true
            })
            .unwrap();
        assert_eq!(made, 1);
    }
}

pub(super) struct Speaker {
    down: AudioDown,
    tap: PlayTap,
    pub consumed: Payloads,
}

impl Speaker {
    pub fn new() -> Self {
        let (down, tap) = AudioDown::with_tap(Arc::default()).unwrap();
        Self { down, tap, consumed: Payloads::default() }
    }

    pub fn play(&mut self, opus: &[u8]) {
        assert_ne!(opus.len(), 0);
        assert_eq!(self.down.push(opus), Pushed::Queued, "recorded Opus did not decode");
        let _ = self.tap.pull(FRAME);
        self.consumed.consume(opus);
    }

    pub fn clear(&mut self) {
        self.down.clear();
    }
}
