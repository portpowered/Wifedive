//! What the model saw and heard, as short films in the agent's folder.
//!
//! ```text
//! recordings/{session}/00000031-0001.mp4   about a minute: the pictures as they were sent, and the sound
//! ```
//!
//! The pictures are the call's own, already coded, so filming costs next to nothing. The call and the
//! microphone only put copies in a queue. One thread makes the films and writes them, so a folder that
//! hangs fills the queue and then costs pictures, not the call.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use droid_devices::SAMPLE_RATE;
use droid_model::{Sent, Size};
use opus::{Application, Bitrate, Channels, Encoder};
use serde_json::json;

use super::records::Pieces;
use crate::mp4::{Mp4, PACKET};
use crate::timeline::Timeline;

/// A film ends at the first keyframe after this long, or this many bytes.
const LENGTH: Duration = Duration::from_mins(1);
const BYTES: usize = 16 * 1024 * 1024;
/// What waits for the thread at most.
const QUEUE: usize = 8 * 1024 * 1024;
/// Sound that comes later than this has a gap before it, which is filled with silence, and sound that
/// is further ahead of the pictures than that is left out.
const LATE: usize = SAMPLE_RATE as usize / 5;
const AHEAD: usize = SAMPLE_RATE as usize;
const BITRATE: i32 = 32_000;
/// The longest packet Opus makes.
const LONGEST: usize = 4000;

/// Is given the sound the model hears.
pub type Heard = Arc<dyn Fn(&[i16]) + Send + Sync>;

enum Item {
    Picture {
        at: Instant,
        unit: Vec<u8>,
        key: bool,
    },
    Sound {
        at: Instant,
        pcm: Vec<i16>,
    },
    /// Write what there is; say when that is done and whether it worked.
    Write(Option<Sender<bool>>),
}

struct Queue {
    items: Sender<Item>,
    /// Bytes in it.
    waiting: AtomicUsize,
}

impl Queue {
    /// Whether there was room.
    fn offer(&self, bytes: usize, item: impl FnOnce() -> Item) -> bool {
        let room = self.waiting.fetch_add(bytes, Ordering::AcqRel) + bytes <= QUEUE;
        if !room || self.items.send(item()).is_err() {
            self.waiting.fetch_sub(bytes, Ordering::AcqRel);
            return false;
        }
        true
    }
}

/// The films of one run.
pub(super) struct Recording {
    queue: Arc<Queue>,
    items: Mutex<Option<Receiver<Item>>>,
}

impl Recording {
    pub(super) fn new() -> Recording {
        let (items, todo) = channel();
        Recording { queue: Arc::new(Queue { items, waiting: AtomicUsize::new(0) }), items: Mutex::new(Some(todo)) }
    }

    /// Starts to make films of `size` pictures and write them with `pieces`.
    pub(super) fn begin(&self, size: Size, trace: Arc<Timeline>, pieces: Pieces) {
        let Some(items) = self.items.lock().unwrap_or_else(PoisonError::into_inner).take() else { return };
        let queue = Arc::clone(&self.queue);
        let camera = move || {
            let mut films = Films { size, trace, pieces, film: None };
            while let Ok(item) = items.recv() {
                match item {
                    Item::Picture { at, unit, key } => {
                        queue.waiting.fetch_sub(unit.len(), Ordering::AcqRel);
                        films.picture(at, &unit, key);
                    }
                    Item::Sound { at, pcm } => {
                        queue.waiting.fetch_sub(size_of_val(pcm.as_slice()), Ordering::AcqRel);
                        films.sound(at, &pcm);
                    }
                    Item::Write(tell) => {
                        let written = films.write();
                        if let Some(tell) = tell {
                            let _ = tell.send(written);
                        }
                    }
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name("droid-recording".into()).spawn(camera) {
            tracing::error!(error = %e, "nothing is recorded: a thread could not be started");
        }
    }

    /// Takes the pictures of a call that is about to be made.
    pub(super) fn pictures(&self) -> Sent {
        let queue = Arc::clone(&self.queue);
        // A picture builds on the one before: after one that is left out, the next can be a keyframe only.
        let mut whole = false;
        Box::new(move |unit, key| {
            whole = (whole || key) && queue.offer(unit.len(), || Item::Picture { at: Instant::now(), unit: unit.to_vec(), key });
        })
    }

    /// Takes the sound.
    pub(super) fn heard(&self) -> Heard {
        let queue = Arc::clone(&self.queue);
        Arc::new(move |pcm| {
            queue.offer(size_of_val(pcm), || Item::Sound { at: Instant::now(), pcm: pcm.to_vec() });
        })
    }

    /// Asks for what there is to be written now; `tell` hears whether that worked.
    pub(super) fn write(&self, tell: Option<Sender<bool>>) {
        let _ = self.queue.items.send(Item::Write(tell));
    }
}

/// The thread's side: the film being made, and those before it, written.
struct Films {
    size: Size,
    trace: Arc<Timeline>,
    pieces: Pieces,
    film: Option<Film>,
}

struct Film {
    began: Instant,
    mp4: Mp4,
    /// `None` when Opus does not work: the film is silent.
    encoder: Option<Encoder>,
    /// Sound that is no whole packet yet.
    pcm: Vec<i16>,
}

impl Films {
    fn picture(&mut self, at: Instant, unit: &[u8], key: bool) {
        if let Some(film) = &mut self.film {
            let full = at.saturating_duration_since(film.began) >= LENGTH || film.mp4.bytes() >= BYTES;
            if !key || (!full && film.mp4.takes(unit)) {
                film.mp4.picture(at.saturating_duration_since(film.began), unit, key);
                return;
            }
            self.write();
        }
        if !key {
            return;
        }
        let side = |n: u32| u16::try_from(n).unwrap_or(u16::MAX);
        if let Some(mp4) = Mp4::begin(side(self.size.width), side(self.size.height), unit) {
            let encoder = encoder().inspect_err(|e| tracing::warn!(error = %e, "a film is made without sound")).ok();
            self.film = Some(Film { began: at, mp4, encoder, pcm: Vec::new() });
        }
    }

    /// Adds sound that ended at `at`.
    fn sound(&mut self, at: Instant, pcm: &[i16]) {
        if let Some(film) = &mut self.film {
            film.sound(at, pcm);
        }
    }

    /// Ends the film and writes it. One that cannot be written is lost: it is too big to keep.
    fn write(&mut self) -> bool {
        let Some(film) = self.film.take() else { return true };
        let length = film.mp4.length();
        let written = self.pieces.write_one(&film.mp4.finish());
        let length = u64::try_from(length.as_millis()).unwrap_or(u64::MAX);
        self.trace.row_at(film.began, "recording", json!({ "piece": written, "length_ms": length }));
        written.is_some()
    }
}

fn encoder() -> Result<Encoder, opus::Error> {
    let mut encoder = Encoder::new(SAMPLE_RATE, Channels::Mono, Application::Voip)?;
    encoder.set_bitrate(Bitrate::Bits(BITRATE))?;
    Ok(encoder)
}

impl Film {
    fn sound(&mut self, at: Instant, pcm: &[i16]) {
        let Some(encoder) = &mut self.encoder else { return };
        let now = at.saturating_duration_since(self.began).as_micros() * u128::from(SAMPLE_RATE) / 1_000_000;
        let begins = usize::try_from(now).unwrap_or(usize::MAX).saturating_sub(pcm.len());
        let has = self.mp4.sound_samples() + self.pcm.len();
        if has > begins + AHEAD {
            return;
        }
        if begins > has + LATE {
            self.pcm.resize(self.pcm.len() + begins - has, 0);
        }
        self.pcm.extend_from_slice(pcm);
        let (packets, rest) = self.pcm.as_chunks::<PACKET>();
        for block in packets {
            match encoder.encode_vec(block, LONGEST) {
                Ok(packet) => self.mp4.sound(&packet),
                Err(e) => {
                    tracing::warn!(error = %e, "the rest of a film is silent");
                    self.encoder = None;
                    return;
                }
            }
        }
        self.pcm = rest.to_vec();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::sync_channel;

    use super::*;

    const KEY: &[u8] = &[0, 0, 0, 1, 0x67, 66, 0, 31, 0, 0, 0, 1, 0x68, 1, 0, 0, 1, 0x65, 9, 9, 9];
    const NEXT: &[u8] = &[0, 0, 0, 1, 0x41, 7, 7];

    type Written = Arc<Mutex<Vec<Vec<u8>>>>;

    fn films() -> (Films, Written, Arc<Timeline>) {
        let (written, trace) = (Written::default(), Arc::new(Timeline::memory()));
        let out = Arc::clone(&written);
        let put = Arc::new(move |_: &str, _: u32, _: &str, bytes: &[u8]| {
            out.lock().unwrap().push(bytes.to_vec());
            Ok(())
        });
        (
            Films { size: Size::new(1024, 576), trace: Arc::clone(&trace), pieces: Pieces::new(put, "recordings", "mp4"), film: None },
            written,
            trace,
        )
    }

    /// Whether `bytes` has a box called `name`.
    fn has(bytes: &[u8], name: [u8; 4]) -> bool {
        bytes.windows(4).any(|w| w == name)
    }

    #[test]
    fn a_film_begins_with_a_keyframe_and_the_next_one_with_the_first_after_a_minute() {
        let (mut films, written, trace) = films();
        let start = trace.epoch();
        films.picture(start, NEXT, false);
        assert!(films.film.is_none(), "nothing can be made of it");
        for second in 0..130 {
            films.picture(start + Duration::from_secs(second), if second % 7 == 0 { KEY } else { NEXT }, second % 7 == 0);
        }
        assert!(films.write());
        let written = written.lock().unwrap();
        assert_eq!(written.len(), 3);
        assert!(written.iter().all(|film| has(film, *b"avcC") && !has(film, *b"Opus")), "no sound came");
        let rows: Vec<_> =
            trace.rows("recording").iter().map(|r| (r["t_ms"].as_u64(), r["piece"].as_u64(), r["length_ms"].as_u64())).collect();
        let row = |t: u64, piece: u64, length: u64| (Some(t * 1000), Some(piece), Some(length * 1000));
        assert_eq!(rows, [row(0, 1, 62), row(63, 2, 62), row(126, 3, 3)], "where each film is in the trace");
    }

    #[test]
    fn sound_stays_where_it_was_heard() {
        let (mut films, _, trace) = films();
        let start = trace.epoch();
        let ms = |n: u64| start + Duration::from_millis(n);
        let block = [500i16; PACKET];
        films.sound(start, &block);
        films.picture(start, KEY, true);
        let length = |films: &Films| films.film.as_ref().unwrap().mp4.sound_samples() / 48;
        for n in 1..=50 {
            films.sound(ms(n * 20 + 90), &block);
        }
        assert_eq!(length(&films), 1000, "a little late is no gap");
        films.sound(ms(5020), &block);
        assert_eq!(length(&films), 5020, "silence until it goes on");
        for _ in 0..100 {
            films.sound(ms(5040), &block);
        }
        assert_eq!(length(&films), 6040, "no more than a second ahead");
    }

    #[test]
    fn a_folder_that_hangs_costs_pictures_and_not_the_call() {
        let (hold, held) = sync_channel::<()>(0);
        let held = Mutex::new(held);
        let put = Arc::new(move |_: &str, _: u32, _: &str, _: &[u8]| {
            let _ = held.lock().unwrap().recv();
            Ok(())
        });
        let recording = Recording::new();
        recording.begin(Size::new(1024, 576), Arc::new(Timeline::memory()), Pieces::new(put, "recordings", "mp4"));
        let (mut pictures, heard) = (recording.pictures(), recording.heard());
        pictures(KEY, true);
        recording.write(None);
        let mut big = NEXT.to_vec();
        big.resize(1024 * 1024, 1);
        let began = Instant::now();
        for _ in 0..100 {
            pictures(&big, false);
            heard(&[0; PACKET]);
        }
        assert!(began.elapsed() < Duration::from_secs(5), "nobody waits");
        assert!(recording.queue.waiting.load(Ordering::Acquire) <= QUEUE);
        drop(hold);
        let (tell, told) = channel();
        recording.write(Some(tell));
        assert_eq!(told.recv_timeout(Duration::from_secs(20)), Ok(true));
        assert_eq!(recording.queue.waiting.load(Ordering::Acquire), 0);
    }
}
