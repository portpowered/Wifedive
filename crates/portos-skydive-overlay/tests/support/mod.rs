//! Shared helpers for the overlay tests: owned commands, golden ink commands and PNG snapshots.
#![allow(dead_code, clippy::missing_panics_doc, clippy::panic, clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use portos_skydive_overlay::{Command, Ink, Point, Pt, Rgba};

pub mod wire;

/// An ink command that owns its strings and points.
#[derive(Debug, Clone, Default)]
pub struct OwnedInk {
    pub tool: String,
    pub gesture: Option<String>,
    pub points: Vec<Pt>,
    pub color: Option<String>,
    pub size: Option<f64>,
    pub text: Option<String>,
    pub speed: Option<f64>,
}

#[derive(Debug, Clone)]
pub enum Owned {
    Ink(OwnedInk),
    Angle(Point, f64),
    Clear,
}

impl Owned {
    pub fn as_command(&self) -> Command<'_> {
        match self {
            Self::Ink(i) => Command::Ink(Ink {
                tool: &i.tool,
                gesture: i.gesture.as_deref(),
                points: &i.points,
                color: i.color.as_deref(),
                size: i.size,
                text: i.text.as_deref(),
                speed: i.speed,
            }),
            Self::Angle(at, degrees) => Command::Angle { at: *at, degrees: *degrees },
            Self::Clear => Command::Clear,
        }
    }
}

/// Parses point strings; panics on a bad one (test data).
pub fn pts(list: &[&str]) -> Vec<Pt> {
    list.iter().map(|s| Pt::parse(s).unwrap_or_else(|| panic!("bad point {s}"))).collect()
}

/// An ink command for `tool` through `points`.
pub fn ink(tool: &str, points: &[&str]) -> OwnedInk {
    OwnedInk { tool: tool.into(), points: pts(points), ..OwnedInk::default() }
}

impl OwnedInk {
    pub fn color(mut self, c: &str) -> Self {
        self.color = Some(c.into());
        self
    }
    pub fn size(mut self, s: f64) -> Self {
        self.size = Some(s);
        self
    }
    pub fn gesture(mut self, g: &str) -> Self {
        self.gesture = Some(g.into());
        self
    }
    pub fn text(mut self, t: &str) -> Self {
        self.text = Some(t.into());
        self
    }
    pub fn speed(mut self, s: f64) -> Self {
        self.speed = Some(s);
        self
    }
    pub fn done(self) -> Owned {
        Owned::Ink(self)
    }
}

/// Where the cursor stands in for `computer.angle`, which carries no point on the wire.
pub const ANGLE_AT: Point = Point::new(640.0, 400.0);

#[path = "../../../portos-skydive-core/tests/support/private_goldens.rs"]
pub mod private_goldens;

/// The ink, angle and clear commands of a private golden recording's `ready` updates, in order, or
/// `None` (the calling test skips, with one printed line) when the private goldens are absent. Strict: a
/// field this adapter does not carry, a point that does not parse or a mistyped value fails the
/// test instead of being dropped, so a replay never passes on commands that silently lost ink.
/// A failure names the recording, the command's index and a fixed category of what is wrong, never
/// a key or value from the command, which could hold a credential.
pub fn golden_ink(scenario: &str, recording: &str) -> Option<Vec<Owned>> {
    let text = private_goldens::read(&format!("{scenario}/recordings/{recording}/client-trace.jsonl"))?;
    Some(trace_ink(recording, &text))
}

/// The ink, angle and clear commands of a client trace's `ready` updates, as [`golden_ink`] reads
/// them; `recording` names the trace in a failure.
pub fn trace_ink(recording: &str, text: &str) -> Vec<Owned> {
    let mut out = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line).unwrap_or_else(|_| panic!("{recording}: a line is not JSON"));
        if v["signal"] != "client_in" || v["type"] != "computer.commands" {
            continue;
        }
        for u in v["data"]["updates"].as_array().into_iter().flatten() {
            if u["op"] == "ready" {
                let n = out.len();
                out.extend(owned(&u["command"]).map(|r| r.unwrap_or_else(|e| panic!("{recording} command {n}: {e}"))));
            }
        }
    }
    out
}

/// One wire command through the strict adapter; panics where [`golden_ink`] would, with no value
/// from the command in the message.
pub fn strict_command(c: &serde_json::Value) -> Option<Owned> {
    owned(c).map(|r| r.unwrap_or_else(|e| panic!("{e}")))
}

/// The fields of each command type the adapter carries.
/// `points_count` is the recorder's own count of `points`: checked, not carried.
const INK_KEYS: [&str; 9] = ["type", "tool", "gesture", "points", "points_count", "color", "size", "text", "speed"];
const ANGLE_KEYS: [&str; 2] = ["type", "degrees"];
const CLEAR_KEYS: [&str; 1] = ["type"];

/// One wire command as an overlay command: `None` for a command outside the ink family, `Err` for
/// one the adapter would have to drop part of.
fn owned(c: &serde_json::Value) -> Option<Result<Owned, String>> {
    let kind = c["type"].as_str()?;
    let keys: &[&str] = match kind {
        "computer.ink" => &INK_KEYS,
        "computer.angle" => &ANGLE_KEYS,
        "computer.annotations.clear" => &CLEAR_KEYS,
        _ => return None,
    };
    Some(strict(c, kind, keys))
}

fn strict(c: &serde_json::Value, kind: &str, keys: &[&str]) -> Result<Owned, String> {
    let obj = c.as_object().ok_or("not an object")?;
    if obj.keys().any(|k| !keys.contains(&k.as_str())) {
        return Err("unknown field, which would be dropped".to_owned());
    }
    let s = |k: &str| match c.get(k) {
        None => Ok(None),
        Some(v) => v.as_str().map(|s| Some(s.to_owned())).ok_or(format!("`{k}` is not a string")),
    };
    let n = |k: &str| match c.get(k) {
        None => Ok(None),
        Some(v) => v.as_f64().map(Some).ok_or(format!("`{k}` is not a number")),
    };
    match kind {
        "computer.ink" => {
            let mut points = Vec::new();
            for (i, p) in c.get("points").map_or(Ok(&Vec::new()), |p| p.as_array().ok_or("`points` is not a list"))?.iter().enumerate() {
                points.push(p.as_str().and_then(Pt::parse).ok_or(format!("malformed point {i}"))?);
            }
            if let Some(v) = c.get("points_count")
                && v.as_u64().and_then(|n| usize::try_from(n).ok()) != Some(points.len())
            {
                return Err(format!("`points_count` does not match the {} points", points.len()));
            }
            let tool = s("tool")?.ok_or("no `tool`")?;
            Ok(Owned::Ink(OwnedInk {
                tool,
                gesture: s("gesture")?,
                points,
                color: s("color")?,
                size: n("size")?,
                text: s("text")?,
                speed: n("speed")?,
            }))
        }
        "computer.angle" => Ok(Owned::Angle(ANGLE_AT, n("degrees")?.ok_or("no `degrees`")?)),
        _ => Ok(Owned::Clear),
    }
}

/// Compares `img` with `tests/snapshots/<name>.png` (straight alpha), within 2 per channel.
/// `PORTOS_UPDATE_SNAPSHOTS=1` writes the snapshot instead. A mismatch writes the actual image to
/// a directory of the run's own ([`run_dir`]) under the test target's temporary directory.
pub fn snapshot(name: &str, img: &Rgba) {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots").join(format!("{name}.png"));
    let actual = img.to_straight();
    if std::env::var_os("PORTOS_UPDATE_SNAPSHOTS").is_some_and(|v| v == "1") {
        write_png(&file, img.width(), img.height(), &actual);
        return;
    }
    let (w, h, expected) = read_png(&file);
    let same = (w, h) == (img.width(), img.height()) && expected.iter().zip(&actual).all(|(a, b)| a.abs_diff(*b) <= 2);
    if !same {
        let dir = run_dir();
        let out = dir.join(format!("{name}.actual.png"));
        write_png(&out, img.width(), img.height(), &actual);
        panic!("{name}: render differs from {} (actual: {})", file.display(), out.display());
    }
}

/// A directory of this test process's own under the target's temporary directory, made fresh once
/// a process, so no run writes into another's (within a process, each snapshot name is written once).
fn run_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    let stem = format!("overlay-snapshots-{}", std::process::id());
    DIR.get_or_init(|| fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")), &stem)).clone()
}

/// A new directory `<base>/<stem>-<n>`, for the first `n` not already there. Each candidate is
/// created with `create_dir`, which fails when it exists, so the one returned was made by this call.
pub fn fresh_dir(base: &Path, stem: &str) -> PathBuf {
    std::fs::create_dir_all(base).unwrap_or_else(|e| panic!("{}: {e}", base.display()));
    for n in 0..u32::MAX {
        let dir = base.join(format!("{stem}-{n}"));
        match std::fs::create_dir(&dir) {
            Ok(()) => return dir,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => panic!("{}: {e}", dir.display()),
        }
    }
    panic!("{}: no free {stem}-<n>", base.display());
}

fn write_png(path: &Path, w: u32, h: u32, rgba: &[u8]) {
    let f = std::fs::File::create(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(rgba).unwrap();
}

fn read_png(path: &Path) -> (u32, u32, Vec<u8>) {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e} (run with PORTOS_UPDATE_SNAPSHOTS=1 once)", path.display()));
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes)).read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgba, "{}", path.display());
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}
