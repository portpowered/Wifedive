//! Offline playback of a local call recording. Events use the recorded session clock and can be
//! routed to either peer from the same schedule. Media is read by offset as playback advances.

pub mod e2e;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead as _, BufReader, Read as _, Seek as _, SeekFrom};
use std::path::Path;
use std::time::Duration;

use portos_skydive_core::ids::Revision;
use portos_skydive_core::wire::history::encode_frames;
use portos_skydive_transport::transport::VideoMark;
use serde_json::{Value, json};

/// The receiving side of a recorded packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    Client,
    Server,
}

/// The replayable application payload. PCM is little-endian signed 16-bit mono at 48 kHz.
pub enum Packet {
    Text(Value),
    History(Vec<u8>),
    Video { annex_b: Vec<u8>, mark: VideoMark },
    Audio { opus: Vec<u8>, pcm: Vec<u8> },
    ChannelOpen,
}

/// One packet and its original session-relative send or receive time.
pub struct Event {
    pub at: Duration,
    pub destination: Destination,
    pub rtp_time: Option<u64>,
    pub packet: Packet,
}

/// A local recording's sorted index and media files.
pub struct Recording {
    rows: Vec<Row>,
    history: BTreeMap<u64, Vec<Vec<u8>>>,
    memory: BTreeMap<u64, Vec<Value>>,
    video: File,
    opus: File,
    wav: File,
}

struct Row {
    at: Duration,
    seq: u64,
    value: Value,
}

impl Recording {
    /// Opens an index written by the recorder and prepares its bounded history pages.
    pub fn open(path: &Path) -> io::Result<Self> {
        let rows = read_rows(File::open(path.join("index.jsonl"))?)?;
        let (mut history, mut memory) = (BTreeMap::new(), BTreeMap::new());
        for Row { value, .. } in &rows {
            let data = &value["data"];
            if value["type"] == "data.binary"
                && let Some(page) = data.get("page")
            {
                let frames =
                    encode_frames(Revision(number(data, "origin_revision")?), number(data, "page_index")?, &serde_json::to_vec(page)?)
                        .map_err(|_| invalid())?;
                history.insert(number(data, "assembly_seq")?, frames);
            }
            if let Some(chunks) = value.get("memory_chunks") {
                memory.insert(number(value, "assembly_seq")?, chunks.as_array().ok_or_else(invalid)?.clone());
            }
        }
        Ok(Self {
            rows,
            history,
            memory,
            video: File::open(path.join("screen.h264"))?,
            opus: File::open(path.join("audio.opus"))?,
            wav: File::open(path.join("mic.wav"))?,
        })
    }

    /// Index rows in playback order, including metadata that has no replayable payload.
    pub fn rows(&self) -> impl Iterator<Item = &Value> {
        self.rows.iter().map(|row| &row.value)
    }

    /// Schedules both directions on the original clock. Opaque or incomplete assemblies are
    /// omitted. If redaction changes the frame count, distribute the rebuilt frames across the
    /// original frame times, finishing at the original final chunk.
    pub fn play(&mut self, mut emit: impl FnMut(Event) -> io::Result<()>) -> io::Result<()> {
        for Row { at, value, .. } in &self.rows {
            let Some(destination) = destination(value) else { continue };
            let rtp_time = value["data"]["rtp_time"].as_u64();
            let mut send = |packet| emit(Event { at: *at, destination, rtp_time, packet });
            match value["type"].as_str() {
                Some("data.binary") => play_history(value, &self.history, send)?,
                Some("memory.update") if value["data"].get("chunk").is_some() => play_update(value, &self.memory, send)?,
                Some("memory.attachment.chunk") | None => {}
                Some("video.h264") => send(read_video(&mut self.video, &value["data"])?)?,
                Some("audio.opus") => send(Packet::Audio {
                    opus: read_media(&mut self.opus, &value["data"], "offset", "bytes")?,
                    pcm: read_media(&mut self.wav, &value["data"], "wav_offset", "wav_bytes")?,
                })?,
                Some("data.channel.open") => send(Packet::ChannelOpen)?,
                Some(_) => send(Packet::Text(message(value)?))?,
            }
        }
        Ok(())
    }
}

fn play_history(row: &Value, pages: &BTreeMap<u64, Vec<Vec<u8>>>, mut send: impl FnMut(Packet) -> io::Result<()>) -> io::Result<()> {
    let data = &row["data"];
    if let Some(frames) = data["assembly_seq"].as_u64().and_then(|start| pages.get(&start)) {
        for i in parts(data, "chunk_index", "chunk_count", frames.len())? {
            send(Packet::History(frames[i].clone()))?;
        }
    }
    Ok(())
}

fn play_update(row: &Value, updates: &BTreeMap<u64, Vec<Value>>, mut send: impl FnMut(Packet) -> io::Result<()>) -> io::Result<()> {
    if let Some(chunks) = row["assembly_seq"].as_u64().and_then(|start| updates.get(&start)) {
        for i in parts(&row["data"]["chunk"], "index", "count", chunks.len())? {
            let mut msg = message(row)?;
            let data = &mut msg["chunk"];
            data.as_object_mut().ok_or_else(invalid)?.remove("encoded_bytes");
            data["index"] = json!(i);
            data["count"] = json!(chunks.len());
            data["data"] = chunks[i].clone();
            send(Packet::Text(msg))?;
        }
    }
    Ok(())
}

fn parts(data: &Value, index: &str, count: &str, new: usize) -> io::Result<std::ops::Range<usize>> {
    let i = usize::try_from(number(data, index)?).map_err(|_| invalid())?;
    let count = usize::try_from(number(data, count)?).map_err(|_| invalid())?;
    if i >= count {
        return Err(invalid());
    }
    let part = |i: usize| i.checked_mul(new).map(|n| n / count).ok_or_else(invalid);
    Ok(part(i)?..part(i + 1)?)
}

fn read_rows(file: File) -> io::Result<Vec<Row>> {
    let mut rows = Vec::new();
    for line in BufReader::new(file).lines() {
        let value: Value = serde_json::from_str(&line?)?;
        rows.push(Row { at: Duration::from_nanos(number(&value, "dt_ns")?), seq: number(&value, "seq")?, value });
    }
    rows.sort_unstable_by_key(|row| (row.at, row.seq));
    Ok(rows)
}

fn read_video(file: &mut File, data: &Value) -> io::Result<Packet> {
    let mark = &data["capture_mark"];
    Ok(Packet::Video {
        annex_b: read_media(file, data, "offset", "bytes")?,
        mark: VideoMark {
            seq: number(mark, "seq")?,
            epoch: number(mark, "epoch")?.try_into().map_err(|_| invalid())?,
            ntp_ms: number(mark, "ntp_ms")?,
            mono_ns: number(mark, "mono_ns")?,
            inspect: mark["inspect"].as_bool().ok_or_else(invalid)?,
            display: serde_json::from_value(mark["display"].clone()).map_err(|_| invalid())?,
        },
    })
}

fn read_media(file: &mut File, data: &Value, offset: &str, len: &str) -> io::Result<Vec<u8>> {
    let len = number(data, len)?;
    if len == 0 {
        return Ok(Vec::new());
    }
    let offset = number(data, offset)?;
    if offset.checked_add(len).is_none_or(|end| end > file.metadata().map_or(0, |m| m.len())) {
        return Err(invalid());
    }
    let mut bytes = vec![0; usize::try_from(len).map_err(|_| invalid())?];
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn destination(row: &Value) -> Option<Destination> {
    match row["signal"].as_str()? {
        "client_in" | "client_media_in" => Some(Destination::Client),
        "client_out" | "client_media_out" => Some(Destination::Server),
        "client_log" if row["type"] == "data.channel.open" => Some(Destination::Client),
        _ => None,
    }
}

fn message(row: &Value) -> io::Result<Value> {
    let mut data = row["data"].as_object().ok_or_else(invalid)?.clone();
    data.insert("type".into(), row["type"].clone());
    Ok(Value::Object(data))
}

fn number(row: &Value, key: &str) -> io::Result<u64> {
    row[key].as_u64().ok_or_else(invalid)
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
