//! Persistent text definitions. Compile and validate a complete invocation before dispatch.
use super::{DIRECTIONS, Failure, Memory, io_failure};
use serde::{Deserialize, Serialize};
use skydive_roborock::{
    macros::{MAX_DEPTH, MAX_MACROS, MAX_PINS},
    sounds,
};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    path::PathBuf,
};

const BUILTIN: &[(&str, &str)] = &[
    ("nod", "up,pause,down"),
    ("shake", "left,right,right,left"),
    ("happy", "|pet happy"),
    ("sad", "|pet sad"),
    ("hello", "chirp,up,down"),
    ("chirp", "|chirp"),
    ("pop", "|pop"),
    ("yes", "U0.2 D0.2|pop"),
    ("no-shake", "L0.3 R0.6 L0.3|sad"),
    ("curious", "|pet curious"),
    ("alarm", "|droid alarm 1 #1"),
    ("excited", "U0.2 D0.2 U0.2 D0.2|happy"),
    ("thinking", "U0.2 W0.5 D0.2"),
    ("confused", "L0.3 R0.6 L0.3|curious|150"),
    ("look-around", "L0.4 R0.8 L0.4"),
    ("ok", "pop,nod"),
    ("tilt", "up,right"),
    ("scan", "left,pause,right,right,pause,left"),
    ("look-up", "up"),
    ("look-down", "down"),
    ("greet", "U0.2 D0.2|happy"),
    ("ack", "D0.2 U0.2|chirp"),
    ("initiate", "|chirp"),
    ("die", "|pop"),
];

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Library {
    version: u8,
    pub items: BTreeMap<String, String>,
    pub pinned: Vec<String>,
    pub cues: [Option<String>; 2],
    pub muted: [bool; 2],
    #[serde(skip)]
    path: Option<PathBuf>,
    #[serde(skip)]
    original: Option<Vec<u8>>,
}
impl Library {
    pub fn open(m: &Memory, id: Option<&str>) -> Result<Self, Failure> {
        let key = if let Some(id) = id {
            let full =
                skydive_roborock::portos::full_id(id, skydive_roborock::portos::IdKind::Endpoint, Some("me")).map_err(Failure::usage)?;
            uuid::Uuid::parse_str(full.rsplit('/').next().unwrap_or_default())
                .map_err(|_| Failure::usage("invalid Ring endpoint"))?
                .to_string()
        } else {
            "simulation".into()
        };
        let root = m.dir.parent().and_then(std::path::Path::parent).ok_or_else(|| Failure::usage("missing session root"))?.join(".ring");
        fs::create_dir_all(&root).map_err(io_failure)?;
        let path = root.join(format!("{key}.json"));
        let mut lib = match fs::read(&path) {
            Ok(data) => {
                let mut lib: Self =
                    serde_json::from_slice(&data).map_err(|_| Failure::failed("Ring library damaged, original file preserved"))?;
                if lib.version != 1 {
                    return Err(Failure::failed("unknown Ring library version"));
                }
                lib.original = Some(data);
                lib
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(io_failure(e)),
        };
        lib.path = Some(path);
        Ok(lib)
    }
    pub fn save(&mut self) -> Result<(), Failure> {
        let Some(path) = &self.path else { return Ok(()) };
        let lock = fs::File::options().create(true).truncate(false).write(true).open(path.with_extension("lock")).map_err(io_failure)?;
        lock.try_lock().map_err(|_| Failure::failed("Ring library busy"))?;
        let current = match fs::read(path) {
            Ok(data) => Some(data),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(io_failure(e)),
        };
        if current != self.original {
            return Err(Failure::failed("Ring library changed in another run. Reopen before saving"));
        }
        self.version = 1;
        let data = serde_json::to_vec(self).map_err(|e| Failure::failed(e.to_string()))?;
        super::super::memory::write(path, &data).map_err(io_failure)?;
        self.original = Some(data);
        Ok(())
    }
    pub fn cue(&self, i: usize) -> &str {
        self.cues[i].as_deref().unwrap_or(["initiate", "die"][i])
    }
}

#[derive(Debug, Clone)]
pub struct Audio {
    pub name: String,
    pub samples: Vec<i16>,
    pub delay: u32,
    pub parallel: bool,
}
impl Audio {
    pub fn ms(&self) -> u32 {
        u32::try_from(self.samples.len() / 48).unwrap_or(u32::MAX) + self.delay
    }
}
#[derive(Debug, Clone)]
pub enum Step {
    Turn(usize, Option<u32>),
    Wait(u32),
    Cue(Audio),
    Home,
    Stop,
}
pub type Program = VecDeque<Step>;
pub fn duration(p: &Program) -> u32 {
    timeline(p, |_, _| {})
}
pub fn timeline(p: &Program, mut visit: impl FnMut(u32, &Audio)) -> u32 {
    let (mut now, mut end) = (0, 0);
    for step in p {
        if let Step::Cue(a) = step {
            visit(now + a.delay, a);
        }
        match step {
            Step::Turn(_, ms) => now += ms.unwrap_or(700),
            Step::Wait(ms) => now += ms,
            Step::Cue(a) if a.parallel => end = end.max(now + a.ms()),
            Step::Cue(a) => now += a.ms(),
            Step::Home => now += 1000,
            Step::Stop => break,
        }
    }
    now.max(end)
}
pub fn preview(p: &Program) -> Vec<i16> {
    let mut audio = vec![];
    timeline(p, |at, a| {
        let start = at as usize * 48;
        audio.resize(audio.len().max(start + a.samples.len()), 0);
        sounds::mix_into(&mut audio[start..], &a.samples);
    });
    audio
}
pub fn builtin(name: &str) -> Option<&'static str> {
    BUILTIN.iter().find(|(k, _)| *k == name).map(|(_, s)| *s)
}
pub fn lookup<'a>(m: &'a Memory, name: &str) -> Option<&'a str> {
    m.board.macros.get(name).or_else(|| m.library.items.get(name)).map(String::as_str).or_else(|| builtin(name))
}

pub fn is_device(m: &Memory, key: &str) -> bool {
    m.library.items.contains_key(key) && !m.board.macros.contains_key(key)
}
fn scoped<'a>(m: &'a Memory, name: &str, device: bool) -> Option<&'a str> {
    if device { m.library.items.get(name).map(String::as_str).or_else(|| builtin(name)) } else { lookup(m, name) }
}
pub fn names(m: &Memory) -> Vec<String> {
    let mut items: Vec<_> = m
        .board
        .macros
        .keys()
        .chain(m.library.items.keys())
        .map(String::as_str)
        .chain(BUILTIN.iter().map(|(n, _)| *n))
        .map(String::from)
        .collect();
    // A legacy session name can coincide with a newly added preset.
    let mut seen = std::collections::HashSet::new();
    items.retain(|n| seen.insert(n.clone()));
    items.sort_by_key(|n| !pinned(m, n));
    items
}
pub fn visible_names(m: &Memory) -> Vec<String> {
    let mut list = names(m);
    list.retain(|k| m.board.macros.contains_key(k) || is_device(m, k) || !m.board.hidden_presets.contains(k));
    list
}
pub fn pinned(m: &Memory, name: &str) -> bool {
    if is_device(m, name) { &m.library.pinned } else { &m.board.macro_pins }.iter().any(|n| n == name)
}

pub fn pcm(text: &str) -> Result<Vec<i16>, Failure> {
    let bytes: &[u8] = match text {
        "pet happy" => include_bytes!("../../../assets/happy.s16le"),
        "pet sad" => include_bytes!("../../../assets/sad.s16le"),
        "pet curious" => include_bytes!("../../../assets/curious.s16le"),
        "pop" => include_bytes!("../../../assets/pop.s16le"),
        "chirp" => include_bytes!("../../../assets/chirp.s16le"),
        _ if text.starts_with("keys ") => return performance(&text[5..]),
        _ => return sounds::saved_notes(text).map_err(Failure::usage),
    };
    Ok(bytes.as_chunks::<2>().0.iter().copied().map(i16::from_le_bytes).collect())
}

fn performance(text: &str) -> Result<Vec<i16>, Failure> {
    let mut mix = vec![];
    let mut count = 0;
    for event in text.split_whitespace() {
        count += 1;
        let (at, key) = event.split_once(':').ok_or_else(|| Failure::usage("use keys milliseconds:key"))?;
        let at = number(at, 0, 9750)? as usize * 48;
        let (key, duration) = key.split_once(':').unwrap_or((key, "250"));
        let duration = number(duration, 120, 4000)?;
        if count > 64 || !super::super::panel::NOTES.contains(&key) {
            return Err(Failure::usage("use up to 64 piano keys"));
        }
        let voice = sounds::saved_notes(&format!("{key}:{}", f64::from(duration) / 250.)).map_err(Failure::usage)?;
        mix.resize(mix.len().max(at + voice.len()), 0);
        for (dst, value) in mix[at..].iter_mut().zip(voice) {
            *dst += i32::from(value);
        }
    }
    if mix.is_empty() {
        return Err(Failure::usage("empty performance"));
    }
    let peak = mix.iter().copied().map(i32::abs).max().unwrap_or_default().max(26_000);
    Ok(mix.into_iter().map(|v| i16::try_from(i64::from(v) * 26_000 / i64::from(peak)).unwrap_or_default()).collect())
}

fn number(s: &str, min: u32, max: u32) -> Result<u32, Failure> {
    s.parse().ok().filter(|n| (min..=max).contains(n)).ok_or_else(|| Failure::usage(format!("expected {min} to {max}")))
}

pub fn sound(m: &Memory, text: &str, mut device: bool) -> Result<Audio, Failure> {
    let mut line = text.trim().to_owned();
    let mut delay = 0;
    let mut gain = 100;
    for _ in 0..=MAX_DEPTH {
        let mut parts = line.split('|');
        let s = parts.next().unwrap_or_default().trim();
        delay += number(parts.next().unwrap_or("0"), 0, 10000)?;
        gain = gain * number(parts.next().unwrap_or("100"), 1, 100)? / 100;
        if parts.next().is_some() || gain == 0 {
            return Err(Failure::usage("use sound | delay ms | gain 1-100"));
        }
        let name = s.strip_prefix('@').unwrap_or(s);
        if !matches!(name, "pop" | "chirp")
            && !name.contains(' ')
            && let Some(body) = scoped(m, name, device)
        {
            device |= is_device(m, name);
            line = body.strip_prefix('|').ok_or_else(|| Failure::usage("choose a sound-only macro"))?.into();
            continue;
        }
        if s.starts_with('@') && !matches!(name, "pop" | "chirp") {
            return Err(Failure::usage("unknown sound reference"));
        }
        let mut samples = pcm(name)?;
        if samples.is_empty() || samples.len() > 480_000 || delay > 10000 {
            return Err(Failure::usage("sound or delay exceeds 10 s"));
        }
        for x in &mut samples {
            *x = i16::try_from(i32::from(*x) * i32::try_from(gain).unwrap_or_default() / 100).unwrap_or_default();
        }
        return Ok(Audio { name: text.split('|').next().unwrap_or_default().trim().to_owned(), samples, delay, parallel: false });
    }
    Err(Failure::usage("cyclic or deep sound reference"))
}

fn timed(token: &str) -> Result<Step, Failure> {
    let err = || Failure::usage("use UP LEFT R0.3 W0.5 HOME STOP or @name");
    let (key, seconds) = token.split_at_checked(1).ok_or_else(err)?;
    let (s, f) = seconds.split_once('.').unwrap_or((seconds, ""));
    if f.len() > 3 || !seconds.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return Err(err());
    }
    let ms = number(s, 0, 10)? * 1000 + number(&format!("{f:0<3}"), 0, 999)?;
    match key {
        "w" if (1..=10000).contains(&ms) => Ok(Step::Wait(ms)),
        _ if (100..=2000).contains(&ms) => Ok(Step::Turn("udlr".find(key).ok_or_else(err)?, Some(ms))),
        _ => Err(Failure::usage("turn 0.1-2 s, wait 0.001-10 s")),
    }
}
fn expand(m: &Memory, body: &str, stack: &mut Vec<String>, out: &mut Program, device: bool) -> Result<(), Failure> {
    let (moves, audio) = body.split_once('|').map_or((body, None), |(a, b)| (a, Some(b)));
    if body.len() > 1800 || body.is_empty() || stack.len() > MAX_DEPTH {
        return Err(Failure::usage("empty or oversized definition"));
    }
    if let Some(s) = audio {
        let mut a = sound(m, s, device)?;
        a.parallel = !moves.is_empty();
        out.push_back(Step::Cue(a));
    }
    if moves.is_empty() {
        return Ok(());
    }
    for group in moves.split(',') {
        if group.trim().is_empty() {
            return Err(Failure::usage("empty command"));
        }
        for token in group.split_whitespace() {
            if out.len() >= 16 {
                return Err(Failure::usage("macro exceeds 16 steps"));
            }
            let token = token.to_ascii_lowercase();
            if let Some(i) = DIRECTIONS.iter().position(|s| s.eq_ignore_ascii_case(&token)) {
                out.push_back(Step::Turn(i, None));
            } else if token == "home" {
                out.push_back(Step::Home);
            } else if token == "stop" {
                out.push_back(Step::Stop);
            } else if token == "pause" {
                out.push_back(Step::Wait(520));
            } else if token.starts_with('@') || builtin(&token).is_some() {
                let name = token.strip_prefix('@').unwrap_or(&token);
                if stack.iter().any(|k| k == name) {
                    return Err(Failure::usage("cyclic macro reference"));
                }
                let nested = scoped(m, name, device).ok_or_else(|| Failure::usage("unknown macro reference"))?;
                stack.push(name.into());
                expand(m, nested, stack, out, device || is_device(m, name))?;
                stack.pop();
            } else {
                out.push_back(timed(&token)?);
            }
        }
    }
    Ok(())
}
pub fn compile(m: &Memory, body: &str, device: bool) -> Result<Program, Failure> {
    let mut out = Program::new();
    expand(m, body, &mut vec![], &mut out, device)?;
    if out.is_empty() || out.len() > 16 || duration(&out) > 30000 {
        return Err(Failure::usage("use 1-16 actions within 30 s"));
    }
    Ok(out)
}

pub fn change(m: &mut Memory, name: &str, body: Option<&str>, pin: bool, device: bool) -> Result<(), Failure> {
    if name.is_empty()
        || name.len() > 20
        || !name.bytes().all(|b| b.is_ascii_lowercase() || b == b'-' || b.is_ascii_digit())
        || (builtin(name).is_some() && !m.board.macros.contains_key(name))
        || matches!(name, "stop" | "pause" | "home" | "up" | "down" | "left" | "right")
        || timed(name).is_ok()
    {
        return Err(Failure::usage("invalid or reserved macro name"));
    }
    if (device && m.board.macros.contains_key(name)) || (!device && is_device(m, name)) {
        return Err(Failure::usage("name in use in the other scope"));
    }
    let before = (m.board.macros.clone(), m.board.macro_pins.clone(), m.library.clone());
    let (items, pins) = if device { (&mut m.library.items, &mut m.library.pinned) } else { (&mut m.board.macros, &mut m.board.macro_pins) };
    pins.retain(|n| n != name);
    if let Some(body) = body {
        items.insert(name.to_owned(), body.to_owned());
        if pin {
            pins.push(name.to_owned());
        }
    } else {
        items.remove(name);
    }
    let result = (|| {
        if names(m).len() > MAX_MACROS || m.library.pinned.len() + m.board.macro_pins.len() > MAX_PINS {
            return Err(Failure::usage("limit 200 entries, 8 pins"));
        }
        // Revalidate callers too. Removing a dependency or raising its cost must not invalidate another gesture.
        for (items, scope) in [(&m.board.macros, false), (&m.library.items, true)] {
            for (k, v) in items {
                if k == name || v.split([',', ' ', '|']).any(|s| s.trim_start_matches('@') == name) {
                    compile(m, v, scope)
                        .map_err(|err| if body.is_none() { Failure::usage(format!("Edit {k} first. It uses {name}")) } else { err })?;
                }
            }
        }
        for key in m.library.cues.iter().flatten() {
            if key == name && device && body.is_none() {
                return Err(Failure::usage("Choose a different Init or End sound first"));
            }
            validate_cue(m, key)?;
        }
        if device { m.library.save() } else { m.save().map_err(io_failure) }
    })();
    if result.is_err() {
        (m.board.macros, m.board.macro_pins, m.library) = before;
    }
    result
}
pub fn validate_cue(m: &Memory, name: &str) -> Result<Audio, Failure> {
    if !scoped(m, name, true).is_some_and(|s| s.starts_with('|')) {
        return Err(Failure::usage("choose a device sound"));
    }
    let audio = sound(m, name, true)?;
    if audio.ms() > 1000 {
        return Err(Failure::usage("session cue must be 1s or shorter"));
    }
    Ok(audio)
}
