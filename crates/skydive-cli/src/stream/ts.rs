//! A small MPEG-TS writer: one H.264 track, as HLS segments need it.

const PACKET: usize = 188;
const PMT_PID: u16 = 0x1000;
const VIDEO_PID: u16 = 0x0100;
/// The program map says H.264 by this number.
const H264: u8 = 0x1B;
/// Timestamps wrap at 33 bits.
const WRAP: u64 = (1 << 33) - 1;
/// How far a picture's time is ahead of the clock it is sent by: 0.1 s, which gives a player time to decode it.
const AHEAD: u64 = 9_000;

/// The writer's packet counters, which run on from one segment to the next.
#[derive(Debug, Default)]
pub struct Writer {
    pat: u8,
    pmt: u8,
    video: u8,
}

impl Writer {
    /// The tables every segment starts with.
    pub fn tables(&mut self, out: &mut Vec<u8>) {
        let program = PMT_PID.to_be_bytes();
        let pat = [0x00, 0xB0, 13, 0, 1, 0xC1, 0, 0, 0, 1, 0xE0 | program[0], program[1]];
        let video = VIDEO_PID.to_be_bytes();
        let pmt = [0x02, 0xB0, 18, 0, 1, 0xC1, 0, 0, 0xE0 | video[0], video[1], 0xF0, 0, H264, 0xE0 | video[0], video[1], 0xF0, 0];
        table(out, 0, &mut self.pat, &pat);
        table(out, PMT_PID, &mut self.pmt, &pmt);
    }

    /// One picture (an Annex B access unit) shown at `time`, in ticks of 90 kHz.
    pub fn picture(&mut self, out: &mut Vec<u8>, time: u64, key: bool, unit: &[u8]) {
        let shown = (time + AHEAD) & WRAP;
        // A PES packet of unknown length, with the time it is shown, then the access unit delimiter TS asks for.
        let mut pes = vec![0, 0, 1, 0xE0, 0, 0, 0x80, 0x80, 5];
        pes.extend([0x21 | bits(shown, 30, 0x07) << 1, bits(shown, 22, 0xFF), 1 | bits(shown, 15, 0x7F) << 1]);
        pes.extend([bits(shown, 7, 0xFF), 1 | bits(shown, 0, 0x7F) << 1]);
        pes.extend([0, 0, 0, 1, 9, 0xF0]);
        pes.extend_from_slice(unit);

        let mut rest = pes.as_slice();
        let mut first = true;
        while !rest.is_empty() {
            // The first packet carries the clock; the last one is filled up with stuffing.
            let mut field: Vec<u8> = Vec::new();
            if first {
                let clock = time & WRAP;
                field.push(if key { 0x50 } else { 0x10 });
                field.extend([bits(clock, 25, 0xFF), bits(clock, 17, 0xFF), bits(clock, 9, 0xFF), bits(clock, 1, 0xFF)]);
                field.extend([bits(clock, 0, 1) << 7 | 0x7E, 0]);
            }
            let room = PACKET - 4;
            let mut head = if first { 1 + field.len() } else { 0 };
            if rest.len() < room - head {
                let fill = room - rest.len();
                // A field of one byte is its length alone, 0.
                if field.is_empty() && fill > 1 {
                    field.push(0);
                }
                field.resize(fill - 1, 0xFF);
                head = fill;
            }
            let (now, later) = rest.split_at(room - head);
            packet_head(out, VIDEO_PID, first, head > 0, &mut self.video);
            if head > 0 {
                out.push(u8::try_from(field.len()).unwrap_or(0));
                out.extend(&field);
            }
            out.extend(now);
            rest = later;
            first = false;
        }
    }
}

fn bits(value: u64, shift: u32, mask: u8) -> u8 {
    (value >> shift).to_le_bytes()[0] & mask
}

fn packet_head(out: &mut Vec<u8>, pid: u16, starts: bool, field: bool, counter: &mut u8) {
    let [high, low] = pid.to_be_bytes();
    out.extend([0x47, u8::from(starts) << 6 | high, low, u8::from(field) << 5 | 0x10 | *counter]);
    *counter = (*counter + 1) & 0x0F;
}

fn table(out: &mut Vec<u8>, pid: u16, counter: &mut u8, section: &[u8]) {
    let end = out.len() + PACKET;
    packet_head(out, pid, true, false, counter);
    out.push(0);
    out.extend(section);
    out.extend(crc(section).to_be_bytes());
    out.resize(end, 0xFF);
}

/// CRC-32/MPEG-2.
fn crc(data: &[u8]) -> u32 {
    data.iter().fold(u32::MAX, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte) << 24, |crc, _| if crc >> 31 == 1 { crc << 1 ^ 0x04C1_1DB7 } else { crc << 1 })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_checksum_is_the_one_mpeg_uses() {
        assert_eq!(crc(b"123456789"), 0x0376_E6E7);
    }

    /// Every size of picture around the packet's edges comes back whole, in packets of 188 bytes.
    #[test]
    fn a_picture_of_any_size_fills_whole_packets() {
        for size in 1..600 {
            let unit: Vec<u8> = (0..size).map(|i| u8::try_from(i % 251).unwrap()).collect();
            let mut writer = Writer::default();
            let mut out = Vec::new();
            writer.picture(&mut out, 1234, true, &unit);
            assert_eq!(out.len() % PACKET, 0, "{size}");
            let mut payload: Vec<u8> = Vec::new();
            for (i, packet) in out.chunks(PACKET).enumerate() {
                assert_eq!((packet[0], usize::from(packet[3] & 0x0F)), (0x47, i % 16), "{size}");
                let skip = if packet[3] & 0x20 == 0 { 0 } else { 1 + usize::from(packet[4]) };
                payload.extend(&packet[4 + skip..]);
            }
            assert_eq!(&payload[14 + 6..], unit, "{size}");
        }
    }
}
