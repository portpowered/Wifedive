//! A small MP4 writer: one H.264 track and one Opus track, whole in memory, as most players take it.
//!
//! Only what the droid's recordings need ([`crate::serve::recording`]): every picture is shown until the
//! next one, and every packet of sound lasts 20 ms and follows the one before.

use std::time::Duration;

use droid_devices::SAMPLE_RATE;

/// Ticks a second of the pictures' track.
const VIDEO_SCALE: u32 = 90_000;
/// How long a picture lasts that no other follows.
const LAST_PICTURE: u32 = VIDEO_SCALE / 30;
/// Ticks a second of the whole.
const MOVIE_SCALE: u32 = 1000;
/// Samples in a packet of sound: 20 ms.
pub const PACKET: usize = 960;
/// What a box of its own takes per picture or packet, at most: its place, its length and its time.
const ENTRY: usize = 24;

/// The NAL units that are kept out of the pictures: they are in the header (SPS, PPS), or say nothing
/// about the picture (SEI, which holds a time stamp here, and the delimiter).
const SPS: u8 = 7;
const PPS: u8 = 8;
const LEFT_OUT: [u8; 4] = [6, SPS, PPS, 9];

/// Where a picture or a packet lies in the file, and how long it is.
struct Sample {
    offset: u32,
    size: u32,
}

/// One recording as it grows.
pub struct Mp4 {
    width: u16,
    height: u16,
    sps: Vec<u8>,
    pps: Vec<u8>,
    /// The file's first box and the head of the second, then the pictures and the sound.
    data: Vec<u8>,
    pictures: Vec<Sample>,
    /// When each picture was shown, in ticks.
    shown: Vec<u32>,
    /// The pictures (from 1) that need none before them.
    keys: Vec<u32>,
    packets: Vec<Sample>,
}

/// Where the head of `mdat` is, whose length is known last.
const MDAT: usize = 24;

fn short(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn ticks(at: Duration) -> u32 {
    u32::try_from(at.as_micros() * u128::from(VIDEO_SCALE) / 1_000_000).unwrap_or(u32::MAX)
}

/// The NAL units of an access unit in Annex B form.
fn units(unit: &[u8]) -> impl Iterator<Item = &[u8]> {
    // A start code is 00 00 01, and a zero before it belongs to it.
    let mut starts = unit.windows(3).enumerate().filter(|(_, w)| w == &[0, 0, 1]).map(|(i, _)| i).peekable();
    std::iter::from_fn(move || {
        let start = starts.next()? + 3;
        let end = starts.peek().copied().unwrap_or(unit.len());
        let mut nal = unit.get(start..end)?;
        while let Some((0, rest)) = nal.split_last() {
            nal = rest;
        }
        Some(nal)
    })
    .filter(|nal| !nal.is_empty())
}

fn kind(nal: &[u8]) -> u8 {
    nal.first().map_or(0, |b| b & 0x1F)
}

impl Mp4 {
    /// A recording of `width` by `height` pictures that begins with the keyframe `unit` (Annex B); `None`
    /// when `unit` does not say how the pictures are coded.
    #[must_use]
    pub fn begin(width: u16, height: u16, unit: &[u8]) -> Option<Mp4> {
        let of = |wanted: u8| units(unit).find(|nal| kind(nal) == wanted).map(<[u8]>::to_vec);
        let (sps, pps) = (of(SPS).filter(|sps| sps.len() >= 4)?, of(PPS)?);
        let mut data = Vec::new();
        put(&mut data, *b"ftyp", |b| {
            b.extend(b"isom");
            b.extend(0u32.to_be_bytes());
            b.extend(b"isommp41");
        });
        debug_assert_eq!(data.len(), MDAT, "the first box's length");
        data.extend(0u32.to_be_bytes());
        data.extend(b"mdat");
        let mut mp4 = Mp4 { width, height, sps, pps, data, pictures: vec![], shown: vec![], keys: vec![], packets: vec![] };
        mp4.picture(Duration::ZERO, unit, true);
        Some(mp4)
    }

    /// Whether `unit`, a keyframe, is coded as this recording is.
    #[must_use]
    pub fn takes(&self, unit: &[u8]) -> bool {
        units(unit).all(|nal| match kind(nal) {
            SPS => nal == self.sps,
            PPS => nal == self.pps,
            _ => true,
        })
    }

    /// Adds a picture shown from `at` on, which is not before the last one's.
    pub fn picture(&mut self, at: Duration, unit: &[u8], key: bool) {
        let offset = self.data.len();
        for nal in units(unit).filter(|nal| !LEFT_OUT.contains(&kind(nal))) {
            self.data.extend(short(nal.len()).to_be_bytes());
            self.data.extend(nal);
        }
        if self.data.len() == offset {
            return;
        }
        self.pictures.push(Sample { offset: short(offset), size: short(self.data.len() - offset) });
        let after = self.shown.last().map_or(0, |last| last + 1);
        self.shown.push(ticks(at).max(after));
        if key {
            self.keys.push(short(self.pictures.len()));
        }
    }

    /// Adds the next [`PACKET`] samples of sound, as an Opus packet.
    pub fn sound(&mut self, packet: &[u8]) {
        self.packets.push(Sample { offset: short(self.data.len()), size: short(packet.len()) });
        self.data.extend(packet);
    }

    /// How long the sound is that it has.
    #[must_use]
    pub fn sound_samples(&self) -> usize {
        self.packets.len() * PACKET
    }

    /// When its last picture is shown.
    #[must_use]
    pub fn length(&self) -> Duration {
        Duration::from_secs_f64(f64::from(self.shown.last().copied().unwrap_or(0)) / f64::from(VIDEO_SCALE))
    }

    /// How many bytes the file has, or a little fewer.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.data.len() + (self.pictures.len() + self.packets.len()) * ENTRY
    }

    /// The whole file.
    #[must_use]
    pub fn finish(mut self) -> Vec<u8> {
        let length = short(self.data.len() - MDAT).to_be_bytes();
        if let Some(head) = self.data.get_mut(MDAT..MDAT + 4) {
            head.copy_from_slice(&length);
        }
        let mut data = std::mem::take(&mut self.data);
        let pictures = self.shown.last().map_or(0, |last| last + LAST_PICTURE);
        let sound = short(self.sound_samples());
        let movie =
            |ticks: u32, scale: u32| u32::try_from(u64::from(ticks) * u64::from(MOVIE_SCALE) / u64::from(scale)).unwrap_or(u32::MAX);
        let (pictures_ms, sound_ms) = (movie(pictures, VIDEO_SCALE), movie(sound, SAMPLE_RATE));
        put(&mut data, *b"moov", |b| {
            put(b, *b"mvhd", |b| {
                words(b, &[0, 0, 0, MOVIE_SCALE, pictures_ms.max(sound_ms), 0x0001_0000]); // its speed: 1
                b.extend(0x0100u16.to_be_bytes()); // its volume: 1
                b.extend([0; 10]);
                matrix(b);
                words(b, &[0, 0, 0, 0, 0, 0, 3]); // the next track's number
            });
            put(b, *b"trak", |b| self.pictures_track(b, pictures_ms, pictures));
            if !self.packets.is_empty() {
                put(b, *b"trak", |b| self.sound_track(b, sound_ms, sound));
            }
        });
        data
    }

    fn pictures_track(&self, b: &mut Vec<u8>, ms: u32, ticks: u32) {
        track_head(b, 1, ms, 0, (self.width, self.height));
        put(b, *b"mdia", |b| {
            media_head(b, VIDEO_SCALE, ticks, *b"vide");
            put(b, *b"minf", |b| {
                put(b, *b"vmhd", |b| words(b, &[1, 0, 0]));
                in_this_file(b);
                put(b, *b"stbl", |b| {
                    put(b, *b"stsd", |b| {
                        words(b, &[0, 1]);
                        put(b, *b"avc1", |b| self.avc1(b));
                    });
                    let next = self.shown.iter().skip(1).copied().chain([ticks]);
                    times(b, self.shown.iter().zip(next).map(|(from, to)| to - from));
                    put(b, *b"stss", |b| {
                        words(b, &[0, short(self.keys.len())]);
                        words(b, &self.keys);
                    });
                    places(b, &self.pictures);
                });
            });
        });
    }

    fn avc1(&self, b: &mut Vec<u8>) {
        b.extend([0, 0, 0, 0, 0, 0, 0, 1]);
        b.extend([0; 16]);
        b.extend(self.width.to_be_bytes());
        b.extend(self.height.to_be_bytes());
        words(b, &[0x0048_0000, 0x0048_0000, 0]); // 72 dots an inch
        b.extend(1u16.to_be_bytes()); // pictures in a sample
        b.extend([0; 32]);
        b.extend([0, 24, 0xFF, 0xFF]);
        put(b, *b"avcC", |b| {
            b.push(1);
            b.extend(self.sps.get(1..4).unwrap_or(&[66, 0, 31]));
            b.push(0xFF); // lengths have 4 bytes
            for (count, nal) in [(0xE1, &self.sps), (1, &self.pps)] {
                b.push(count);
                b.extend(u16::try_from(nal.len()).unwrap_or(u16::MAX).to_be_bytes());
                b.extend(nal);
            }
        });
    }

    fn sound_track(&self, b: &mut Vec<u8>, ms: u32, samples: u32) {
        track_head(b, 2, ms, 0x0100, (0, 0));
        put(b, *b"mdia", |b| {
            media_head(b, SAMPLE_RATE, samples, *b"soun");
            put(b, *b"minf", |b| {
                put(b, *b"smhd", |b| words(b, &[0, 0]));
                in_this_file(b);
                put(b, *b"stbl", |b| {
                    put(b, *b"stsd", |b| {
                        words(b, &[0, 1]);
                        put(b, *b"Opus", |b| {
                            b.extend([0, 0, 0, 0, 0, 0, 0, 1]);
                            b.extend([0; 8]);
                            b.extend([0, 1, 0, 16, 0, 0, 0, 0]); // one channel, 16 bits
                            words(b, &[SAMPLE_RATE << 16]);
                            put(b, *b"dOps", |b| {
                                b.extend([0, 1, 0, 0]); // one channel, nothing to skip
                                words(b, &[SAMPLE_RATE]);
                                b.extend([0, 0, 0]);
                            });
                        });
                    });
                    times(b, self.packets.iter().map(|_| short(PACKET)));
                    places(b, &self.packets);
                });
            });
        });
    }
}

/// Puts a box into `out`: its length, its name and what `fill` writes.
fn put(out: &mut Vec<u8>, name: [u8; 4], fill: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    out.extend([0; 4]);
    out.extend(name);
    fill(out);
    let length = short(out.len() - start).to_be_bytes();
    if let Some(head) = out.get_mut(start..start + 4) {
        head.copy_from_slice(&length);
    }
}

fn words(out: &mut Vec<u8>, words: &[u32]) {
    out.extend(words.iter().flat_map(|w| w.to_be_bytes()));
}

/// Neither turned nor scaled.
fn matrix(out: &mut Vec<u8>) {
    words(out, &[0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000]);
}

fn track_head(out: &mut Vec<u8>, number: u32, ms: u32, volume: u16, (width, height): (u16, u16)) {
    put(out, *b"tkhd", |b| {
        words(b, &[3, 0, 0, number, 0, ms, 0, 0, 0]); // on, and part of the movie
        b.extend(volume.to_be_bytes());
        b.extend([0, 0]);
        matrix(b);
        words(b, &[u32::from(width) << 16, u32::from(height) << 16]);
    });
}

fn media_head(out: &mut Vec<u8>, scale: u32, ticks: u32, what: [u8; 4]) {
    put(out, *b"mdhd", |b| {
        words(b, &[0, 0, 0, scale, ticks]);
        b.extend([0x55, 0xC4, 0, 0]); // no language
    });
    put(out, *b"hdlr", |b| {
        words(b, &[0, 0]);
        b.extend(what);
        b.extend([0; 13]);
    });
}

/// The samples are in the same file.
fn in_this_file(out: &mut Vec<u8>) {
    put(out, *b"dinf", |b| {
        put(b, *b"dref", |b| {
            words(b, &[0, 1]);
            put(b, *b"url ", |b| words(b, &[1]));
        });
    });
}

/// How long each sample lasts: runs of the same length take one entry.
fn times(out: &mut Vec<u8>, lasts: impl Iterator<Item = u32>) {
    let mut runs: Vec<[u32; 2]> = Vec::new();
    for ticks in lasts {
        match runs.last_mut() {
            Some([count, same]) if *same == ticks => *count += 1,
            _ => runs.push([1, ticks]),
        }
    }
    put(out, *b"stts", |b| {
        words(b, &[0, short(runs.len())]);
        words(b, runs.as_flattened());
    });
}

/// Where each sample is: each is a chunk of its own.
fn places(out: &mut Vec<u8>, samples: &[Sample]) {
    put(out, *b"stsc", |b| words(b, &[0, 1, 1, 1, 1]));
    put(out, *b"stsz", |b| {
        words(b, &[0, 0, short(samples.len())]);
        for s in samples {
            words(b, &[s.size]);
        }
    });
    put(out, *b"stco", |b| {
        words(b, &[0, short(samples.len())]);
        for s in samples {
            words(b, &[s.offset]);
        }
    });
}
