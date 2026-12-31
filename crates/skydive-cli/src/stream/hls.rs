//! Cuts a camera's live H.264 into HLS segments, and keeps the last few in memory.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::Arc;

use super::ts::Writer;

/// Ticks a second of a picture's time (RTP's clock for video).
const SCALE: u64 = 90_000;
/// A segment ends at the first keyframe from here on ...
const SHORT: u64 = SCALE * 3 / 2;
/// ... or here, keyframe or not. What the playlist promises as the longest a segment gets.
const LONG_SECS: u64 = 4;
/// Segments in the playlist, and how many more stay for a player that is behind.
const LISTED: usize = 5;
const KEPT: usize = LISTED + 5;
/// A step in time longer than this is a stream that began anew.
const JUMP: i64 = 10 * 90_000;
/// What a segment may hold. A picture that goes past it ends the segment.
const MAX_BYTES: usize = 16 * 1024 * 1024;

const IDR: u8 = 5;
const SPS: u8 = 7;
const PPS: u8 = 8;
const DELIMITER: u8 = 9;

struct Segment {
    number: u64,
    ticks: u64,
    /// The stream began anew here.
    broken: bool,
    data: Arc<Vec<u8>>,
}

struct Open {
    start: u64,
    broken: bool,
    data: Vec<u8>,
}

/// The live stream: pictures go in, a playlist and its segments come out.
#[derive(Default)]
pub struct Hls {
    writer: Writer,
    sps: Vec<u8>,
    pps: Vec<u8>,
    /// The last picture's RTP time, and its time since the stream began.
    last: Option<(u32, u64)>,
    open: Option<Open>,
    done: VecDeque<Segment>,
    next: u64,
    /// How many beginnings have left the list, which a player counts.
    broken_gone: u64,
}

impl Hls {
    /// The next picture, an Annex B access unit. Nothing is kept before the first keyframe.
    pub fn picture(&mut self, rtp_time: u32, unit: &[u8]) {
        let mut key = false;
        let mut sets = false;
        for nal in nals(unit) {
            match nal.first().map_or(0, |b| b & 0x1F) {
                SPS => (self.sps, sets) = (nal.to_vec(), true),
                PPS => self.pps = nal.to_vec(),
                IDR => key = true,
                _ => {}
            }
        }
        if (self.open.is_none() && !key) || self.sps.is_empty() || self.pps.is_empty() {
            return;
        }
        let (time, broken) = match self.last {
            None => (0, false),
            Some((last, time)) => {
                let step = i64::from(rtp_time.wrapping_sub(last).cast_signed());
                // A picture never goes back in time.
                (time + u64::try_from(step).ok().filter(|_| step <= JUMP).unwrap_or(0).max(1), step.abs() > JUMP)
            }
        };
        self.last = Some((rtp_time, time));
        if let Some(open) = &self.open {
            let length = time - open.start;
            if broken || (key && length >= SHORT) || length >= LONG_SECS * SCALE || open.data.len() > MAX_BYTES {
                self.cut(time);
            }
        }
        if self.open.is_none() {
            let mut data = Vec::new();
            self.writer.tables(&mut data);
            self.open = Some(Open { start: time, broken, data });
        }
        // A player that joins at a keyframe needs to be told there how the pictures are coded.
        let mut whole = Vec::with_capacity(unit.len() + 64);
        if key && !sets {
            for nal in [&self.sps, &self.pps] {
                whole.extend([0, 0, 0, 1]);
                whole.extend(nal);
            }
        }
        for nal in nals(unit).filter(|nal| nal[0] & 0x1F != DELIMITER) {
            whole.extend([0, 0, 0, 1]);
            whole.extend(nal);
        }
        if let Some(open) = &mut self.open {
            self.writer.picture(&mut open.data, time, key, &whole);
        }
    }

    fn cut(&mut self, end: u64) {
        let Some(open) = self.open.take() else { return };
        self.done.push_back(Segment { number: self.next, ticks: end - open.start, broken: open.broken, data: Arc::new(open.data) });
        self.next += 1;
        while self.done.len() > KEPT {
            self.done.pop_front();
        }
        // The one that just left the playlist.
        if self.done.len() > LISTED && self.done[self.done.len() - LISTED - 1].broken {
            self.broken_gone += 1;
        }
    }

    /// Segments cut so far.
    pub fn segments(&self) -> u64 {
        self.next
    }

    /// The playlist, once a segment is in it.
    pub fn playlist(&self) -> Option<String> {
        let listed = self.done.range(self.done.len().saturating_sub(LISTED)..);
        let first = listed.clone().next()?.number;
        let mut text = format!(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{LONG_SECS}\n#EXT-X-MEDIA-SEQUENCE:{first}\n#EXT-X-DISCONTINUITY-SEQUENCE:{}\n",
            self.broken_gone
        );
        for segment in listed {
            if segment.broken {
                text.push_str("#EXT-X-DISCONTINUITY\n");
            }
            let millis = segment.ticks * 1000 / SCALE;
            let _ = writeln!(text, "#EXTINF:{}.{:03},\n{}.ts", millis / 1000, millis % 1000, segment.number);
        }
        Some(text)
    }

    /// Segment `number`, while it is kept.
    pub fn segment(&self, number: u64) -> Option<Arc<Vec<u8>>> {
        self.done.iter().find(|s| s.number == number).map(|s| Arc::clone(&s.data))
    }
}

/// The NAL units of an Annex B access unit.
fn nals(unit: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut starts = unit.windows(3).enumerate().filter(|(_, w)| w == &[0, 0, 1]).map(|(i, _)| i + 3).peekable();
    std::iter::from_fn(move || {
        let start = starts.next()?;
        let end = starts.peek().map_or(unit.len(), |next| next - 3);
        let mut nal = unit.get(start..end)?;
        while let Some((0, rest)) = nal.split_last() {
            nal = rest;
        }
        Some(nal)
    })
    .filter(|nal| !nal.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &[u8] = &[0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 9, 9];
    const BARE_KEY: &[u8] = &[0, 0, 1, 0x65, 9, 9];
    const OTHER: &[u8] = &[0, 0, 1, 0x41, 7];

    /// `secs` of 10 pictures a second from RTP time `from`, with a keyframe every `every` pictures.
    fn feed(hls: &mut Hls, from: u32, secs: u32, every: u32) -> u32 {
        for i in 0..secs * 10 {
            hls.picture(from.wrapping_add(i * 9000), if i % every == 0 { KEY } else { OTHER });
        }
        from.wrapping_add(secs * 90_000)
    }

    #[test]
    fn segments_begin_at_keyframes_and_the_list_moves_on() {
        let mut hls = Hls::default();
        hls.picture(0, OTHER);
        hls.picture(0, BARE_KEY);
        assert!(hls.playlist().is_none() && hls.open.is_none(), "nothing before a keyframe that says how it is coded");
        // Across the RTP clock's wrap.
        feed(&mut hls, u32::MAX - 90_000, 41, 20);
        assert_eq!(hls.segments(), 20);
        let list = hls.playlist().unwrap();
        assert!(list.contains("#EXT-X-MEDIA-SEQUENCE:15\n") && list.ends_with("#EXTINF:2.000,\n19.ts\n"), "{list}");
        assert!(!list.contains("DISCONTINUITY\n"), "{list}");
        assert!(hls.segment(9).is_none() && hls.segment(10).is_some() && hls.segment(20).is_none());
    }

    #[test]
    fn a_camera_that_sends_no_keyframes_is_cut_all_the_same() {
        let mut hls = Hls::default();
        feed(&mut hls, 0, 13, 1000);
        assert_eq!(hls.playlist().unwrap().matches("#EXTINF:4.000,").count(), 3);
    }

    #[test]
    fn a_stream_that_begins_anew_is_said_to() {
        let mut hls = Hls::default();
        feed(&mut hls, 0, 5, 20);
        feed(&mut hls, 3_000_000_000, 5, 20);
        assert_eq!(hls.playlist().unwrap().matches("#EXT-X-DISCONTINUITY\n").count(), 1);
        feed(&mut hls, 3_000_450_000, 20, 20);
        let list = hls.playlist().unwrap();
        assert!(list.contains("#EXT-X-DISCONTINUITY-SEQUENCE:1\n") && !list.contains("#EXT-X-DISCONTINUITY\n"), "{list}");
    }

    #[test]
    fn a_keyframe_carries_how_it_is_coded() {
        let mut hls = Hls::default();
        hls.picture(0, KEY);
        hls.picture(180_000, BARE_KEY);
        let open = &hls.open.as_ref().unwrap().data;
        assert!(open.windows(5).any(|w| w == [0, 0, 0, 1, 0x67]));
    }
}
