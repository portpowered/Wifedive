//! Only local application data lives here. Never manufacture server memory updates.
use super::{H, Point, W};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs::{self, File};
use std::io::{self, BufReader, Write};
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
    // Keep the current page in the original top-level fields so older boards still open.
    #[serde(flatten)]
    pub page: Page,
    #[serde(default)]
    pub other_pages: Vec<Page>,
    #[serde(default)]
    pub page_index: usize,
    pub pictures: Vec<String>,
    pub clips: Vec<String>,
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Page {
    pub text: String,
    pub lines: Vec<Vec<Point>>,
    pub pins: Vec<(usize, Point)>,
}

impl Board {
    pub fn go_to(&mut self, index: usize) {
        if index != self.page_index && index <= self.other_pages.len() {
            self.other_pages.insert(self.page_index, std::mem::take(&mut self.page));
            self.page = self.other_pages.remove(index);
            self.page_index = index;
        }
    }
    pub fn insert_page(&mut self, index: usize, page: Page) {
        self.other_pages.insert(self.page_index, std::mem::replace(&mut self.page, page));
        self.page_index = index;
    }
}

pub(super) fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut f = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    f.write_all(bytes)?;
    f.as_file().sync_all()?;
    f.persist(path)?;
    Ok(())
}

pub struct Memory {
    pub dir: PathBuf,
    pub board: Board,
    pub library: super::ring::book::Library,
    pub voice: Option<super::voice::Voice>,
    pub clip: Option<Clip>,
    pub selected: usize,
    pub thumbnails: std::collections::HashMap<usize, Vec<u8>>,
}

fn png(path: &Path, pixels: &[u8]) -> io::Result<()> {
    let mut data = Vec::new();
    let mut encoder = png::Encoder::new(&mut data, W, H);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_compression(png::Compression::Fast);
    encoder.write_header()?.write_image_data(pixels)?;
    write(path, &data)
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
        if board.page_index > board.other_pages.len() {
            return Err(io::Error::other("invalid Notes page index"));
        }
        let selected = board.pictures.len().saturating_sub(1);
        let mut m = Self {
            dir,
            board,
            library: super::ring::book::Library::default(),
            voice: None,
            clip: None,
            selected,
            thumbnails: std::collections::HashMap::default(),
        };
        m.load_images()?;
        Ok(m)
    }
    pub fn save(&self) -> io::Result<()> {
        write(&self.dir.join("board.json"), &serde_json::to_vec(&self.board)?)
    }
    pub fn load_images(&mut self) -> io::Result<()> {
        self.thumbnails.retain(|i, _| *i == self.selected || self.board.page.pins.iter().any(|(id, _)| id == i));
        for i in self.board.page.pins.iter().map(|p| p.0).chain(std::iter::once(self.selected)) {
            if self.thumbnails.contains_key(&i) {
                continue;
            }
            let Some(name) = self.board.pictures.get(i) else { continue };
            if Path::new(name).extension() != Some("png".as_ref()) || Path::new(name).file_name() != Some(name.as_ref()) {
                return Err(io::Error::other("invalid picture name"));
            }
            let mut reader = png::Decoder::new(BufReader::new(File::open(self.dir.join(name))?)).read_info()?;
            let mut buf = vec![0; (W * H * 4) as usize];
            let info = reader.next_frame(&mut buf)?;
            if (info.width, info.height, info.color_type) != (W, H, png::ColorType::Rgba) {
                return Err(io::Error::other("invalid picture"));
            }
            self.thumbnails.insert(i, buf);
        }
        Ok(())
    }
    pub fn snap(&mut self, pixels: &[u8]) -> io::Result<()> {
        let name = format!("{}.png", uuid::Uuid::new_v4());
        png(&self.dir.join(&name), pixels)?;
        self.selected = self.board.pictures.len();
        self.board.pictures.push(name);
        self.save()?;
        self.load_images()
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
        png(&self.path.join(&name), pixels)?;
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
