//! Only local application data lives here. Never manufacture server memory updates.
use super::{H, W};
use droid_apps::files;
use droid_apps::me::{Profile, Running};
use droid_apps::notebook::{Album, Notebook};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Default, Serialize, Deserialize)]
pub struct Board {
    #[serde(default)]
    pub macros: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub macro_pins: Vec<String>,
    #[serde(default)]
    pub hidden_presets: Vec<String>,
    pub count: i64,
    #[serde(flatten)]
    pub notebook: Notebook,
    pub clips: Vec<String>,
}

pub struct Memory {
    pub dir: PathBuf,
    pub board: Board,
    /// What the agent is told from the next start on.
    pub profile: Profile,
    /// What it is told in this run.
    pub running: Running,
    pub library: super::ring::book::Library,
    pub voice: Option<super::voice::Voice>,
    pub clip: Option<Clip>,
    pub album: Album,
}

impl Memory {
    pub fn open(root: &Path) -> io::Result<Self> {
        let dir = root.join("memories");
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(&dir)?;
        let board: Board = match fs::read(dir.join("board.json")) {
            Ok(data) => serde_json::from_slice(&data)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Board::default(),
            Err(e) => return Err(e),
        };
        let album = Album::open(&dir, &board.notebook)?;
        let profile = super::me::open(&dir)?;
        let running = super::me::running(profile.clone());
        Ok(Self { dir, board, profile, running, library: super::ring::book::Library::default(), voice: None, clip: None, album })
    }
    pub fn save(&self) -> io::Result<()> {
        files::write(&self.dir.join("board.json"), &serde_json::to_vec(&self.board)?)
    }
    pub fn snap(&mut self, pixels: &[u8]) -> io::Result<()> {
        self.album.add(&mut self.board.notebook, pixels, (W, H))?;
        self.save()?;
        self.album.load(&self.board.notebook)
    }
    pub fn finish(&mut self, previous: usize) -> io::Result<Option<PathBuf>> {
        if self.clip.is_some() {
            self.record()?;
        }
        self.save()?;
        Ok(self.board.clips.get(previous..).and_then(|clips| clips.last()).map(|clip| self.dir.join(clip)))
    }
    pub fn record(&mut self) -> io::Result<()> {
        if let Some(clip) = self.clip.take() {
            return clip.end();
        }
        let name = format!("clip-{}", uuid::Uuid::new_v4());
        let path = self.dir.join(&name);
        fs::create_dir(&path)?;
        self.clip = Some(Clip {
            index: File::create(path.join("timeline.jsonl"))?,
            audio: File::create(path.join("audio.s16le"))?,
            path,
            start: Instant::now(),
            last: None,
            count: 0,
        });
        self.board.clips.push(name);
        self.save()
    }
}
pub struct Clip {
    path: PathBuf,
    start: Instant,
    last: Option<Instant>,
    index: File,
    audio: File,
    count: u64,
}
impl Clip {
    pub fn frame(&mut self, pixels: &[u8]) -> io::Result<()> {
        if self.last.is_some_and(|t| t.elapsed() < Duration::from_millis(200)) {
            return Ok(());
        }
        let at = self.start.elapsed().as_millis();
        self.last = Some(Instant::now());
        let name = format!("{:08}.png", self.count);
        files::write_png(&self.path.join(&name), pixels, (W, H))?;
        writeln!(self.index, "{}", json!({"ms":at,"image":name}))?;
        self.count += 1;
        Ok(())
    }
    pub fn audio(&mut self, pcm: &[i16], received: Instant) -> io::Result<()> {
        if received < self.start {
            return Ok(());
        }
        let bytes: Vec<_> = pcm.iter().flat_map(|x| x.to_le_bytes()).collect();
        self.audio.write_all(&bytes)?;
        writeln!(self.index, "{}", json!({"ms":received.duration_since(self.start).as_millis(),"samples":pcm.len()}))
    }
    fn end(mut self) -> io::Result<()> {
        writeln!(self.index, "{}", json!({"end_ms":self.start.elapsed().as_millis()}))?;
        self.audio.sync_all()?;
        self.index.sync_all()
    }
}
