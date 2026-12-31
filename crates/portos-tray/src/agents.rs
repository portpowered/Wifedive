//! The agents the setup page offers: a character (a VRM model, a
//! character pack, or the droid's own face) with a voice and a few sample
//! lines in it.
//!
//! The list is `assets/agents/agents.json` (`portos_agent::agents`),
//! built in, with each line's recording (`assets/agents/<id>/line-<n>.webm`,
//! made by `scripts/voice_samples.mjs`). The characters are too large to
//! build in: the installers put them in the `agents` folder beside `portos`
//! (`agents/<id>/model.vrm`, or a pack's `agents/<id>/character.json` and
//! its files; `../lib/portos/agents` also counts), and the page loads them
//! from there. A development build has none, so only the droid's own face
//! can be chosen there.
//!
//! Choosing an agent sets the droid's `vrm` (a model's path) or `character`
//! (a pack's folder), removes the other (none for the droid's face), and
//! sets `voice_name` unless Grok is active, keeping the rest of its `[config]`.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use portos_config::Home;
use serde::Deserialize;
use serde_json::{Map, Value, json};

// The list and its types, shared with `portos agent setup` (which picks the
// first agent): the same source file as `portos_agent::agents`, compiled
// here too so the tray does not link the droid's crate (its audio, webview
// and Codex client) for a JSON file.
#[path = "../../portos-agent/src/agents.rs"]
mod catalog;
use catalog::config_value;
pub use catalog::{Agent, CATALOG, DIR, Format, Model, catalog, installed_dir};

// The droid's built-in gestures, which the page's VRM runtime fetches by
// name to play an agent's emote: the same source file as
// `portos_agent::gestures`, for the same reason.
#[path = "../../portos-agent/src/gestures.rs"]
#[allow(dead_code)]
mod gestures;

use crate::first_run::{droid_config, update_droid};
use crate::portos::Problem;

/// Every line's recording, by its path under `agents/`.
const CLIPS: &[(&str, &[u8])] = &[
    ("claudia/line-1.webm", include_bytes!("../../../assets/agents/claudia/line-1.webm")),
    ("claudia/line-2.webm", include_bytes!("../../../assets/agents/claudia/line-2.webm")),
    ("claudia/line-3.webm", include_bytes!("../../../assets/agents/claudia/line-3.webm")),
    ("vita/line-1.webm", include_bytes!("../../../assets/agents/vita/line-1.webm")),
    ("vita/line-2.webm", include_bytes!("../../../assets/agents/vita/line-2.webm")),
    ("vita/line-3.webm", include_bytes!("../../../assets/agents/vita/line-3.webm")),
    ("shibu/line-1.webm", include_bytes!("../../../assets/agents/shibu/line-1.webm")),
    ("shibu/line-2.webm", include_bytes!("../../../assets/agents/shibu/line-2.webm")),
    ("shibu/line-3.webm", include_bytes!("../../../assets/agents/shibu/line-3.webm")),
    ("shino/line-1.webm", include_bytes!("../../../assets/agents/shino/line-1.webm")),
    ("shino/line-2.webm", include_bytes!("../../../assets/agents/shino/line-2.webm")),
    ("shino/line-3.webm", include_bytes!("../../../assets/agents/shino/line-3.webm")),
    ("droid/line-1.webm", include_bytes!("../../../assets/agents/droid/line-1.webm")),
    ("droid/line-2.webm", include_bytes!("../../../assets/agents/droid/line-2.webm")),
    ("droid/line-3.webm", include_bytes!("../../../assets/agents/droid/line-3.webm")),
];

/// Agents whose lines have no recording yet: `scripts/voice_samples.mjs`
/// records them through a Codex signed in to `ChatGPT`, which a build cannot
/// do. The page shows their lines without a play button.
pub const UNRECORDED: &[&str] = &[];

/// The recording of `path` (`<id>/line-<n>.webm`).
#[must_use]
pub fn clip(path: &str) -> Option<&'static [u8]> {
    CLIPS.iter().find(|(p, _)| *p == path).map(|(_, b)| *b)
}

/// The agents, and where their models are.
#[derive(Debug, Clone)]
pub struct Agents {
    pub list: Vec<Agent>,
    /// The installation's agents folder, if it has one.
    pub dir: Option<PathBuf>,
}

impl Agents {
    /// The built-in list, with the models in `dir`.
    #[must_use]
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self { list: catalog(), dir }
    }

    /// The built-in list, with the models of the installation `portos` is in.
    #[must_use]
    pub fn beside(portos: &Path) -> Self {
        Self::new(portos.parent().and_then(installed_dir))
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Agent> {
        self.list.iter().find(|a| a.id == id)
    }

    /// The model file of `agent` (a pack's manifest), if it has one and it
    /// is installed.
    #[must_use]
    pub fn model_path(&self, agent: &Agent) -> Option<PathBuf> {
        catalog::model_file(self.dir.as_ref()?, agent)
    }

    /// The agent the droid is now: the one whose pack its `character`
    /// names, else whose model its `vrm` names; the droid's face when it has
    /// neither; `None` for a character of the user's own (`portos agent
    /// avatar`).
    #[must_use]
    pub fn current(&self, config: &Map<String, Value>) -> Option<&Agent> {
        let set = |key: &str| config.get(key).and_then(Value::as_str).filter(|v| !v.is_empty()).map(Path::new);
        let named = |key: &str, path: &Path| {
            self.list.iter().find(|a| {
                let dir = self.dir.as_deref();
                dir.and_then(|d| config_value(d, a)).is_some_and(|(k, p)| k == key && same_file(&p, path))
            })
        };
        match (set("character"), set("vrm")) {
            (Some(pack), _) => named("character", pack),
            (None, Some(vrm)) => named("vrm", vrm),
            (None, None) => self.list.iter().find(|a| a.model.is_none()),
        }
    }

    /// What the page shows: `{list, current}`. A line without a recording
    /// yet has no `clip`.
    #[must_use]
    pub fn page_state(&self, home: &Home) -> Value {
        let list: Vec<Value> = self
            .list
            .iter()
            .map(|a| {
                let lines: Vec<Value> = a
                    .lines
                    .iter()
                    .enumerate()
                    .map(|(i, text)| {
                        let path = format!("{}/line-{}.webm", a.id, i + 1);
                        json!({"text": text, "clip": clip(&path).map(|_| format!("{DIR}/{path}"))})
                    })
                    .collect();
                json!({
                    "id": a.id,
                    "name": a.name,
                    "about": a.about,
                    "voice": a.voice,
                    "lines": lines,
                    "model": a.model.as_ref().map(|m| format!("{DIR}/{}/{}", a.id, m.file)),
                    "format": a.model.as_ref().map(catalog::Model::key),
                    "installed": a.model.is_none() || self.model_path(a).is_some(),
                })
            })
            .collect();
        let current = droid_config(home).and_then(|c| self.current(&c).map(|a| a.id.clone()));
        json!({"list": list, "current": current})
    }

    /// Makes `id` the droid: its model or pack (or neither) and its voice.
    ///
    /// # Errors
    /// `AGENT_UNKNOWN` (not in the list), `AGENT_NOT_INSTALLED` (its model
    /// is not in this installation), or the droid's config could not be
    /// changed (`DROID_SETUP_FAILED`, `AGENT_NOT_SAVED`).
    pub fn choose(&self, portos: &dyn crate::portos::Portos, home: &Home, id: &str) -> Result<&Agent, Problem> {
        let agent = self.get(id).ok_or_else(|| Problem::new("INVALID_PARAMS", "AGENT_UNKNOWN", format!("there is no agent {id:?}")))?;
        let character = match &agent.model {
            None => None,
            Some(_) => Some(self.dir.as_deref().and_then(|d| config_value(d, agent)).ok_or_else(|| {
                Problem::new(
                    "UNAVAILABLE",
                    "AGENT_NOT_INSTALLED",
                    format!("{}'s character is not installed with this copy of Port OS Wifedive", agent.name),
                )
            })?),
        };
        // Grok voices are chosen separately. A character change there must
        // also leave the previous GPT voice intact for switching back.
        let grok = droid_config(home).is_some_and(|c| c.get("voice").and_then(Value::as_str) == Some("grok"));
        let mut set = if grok { json!({}) } else { json!({"voice_name": agent.voice}) };
        let mut remove = vec!["vrm", "character"];
        if let Some((key, path)) = &character {
            set[*key] = json!(path.display().to_string());
            remove.retain(|candidate| candidate != key);
        }
        update_droid(portos, home, "AGENT_NOT_SAVED", &set, &remove)?;
        Ok(agent)
    }

    /// A file under `agents/` for the page: a line's recording (built in),
    /// a built-in gesture's emote definition (`emotes/<name>`, for a VRM
    /// agent's emote when its character is clicked), an installed model, or
    /// a file an installed pack lists (read from disk). `None` for anything
    /// else.
    #[must_use]
    pub fn serve(&self, path: &str) -> Option<(&'static str, Cow<'static, [u8]>)> {
        if let Some(bytes) = clip(path) {
            return Some(("audio/webm", Cow::Borrowed(bytes)));
        }
        if let Some(name) = path.strip_prefix("emotes/") {
            let gesture = gestures::find(None, name)?;
            return Some(("application/json", Cow::Owned(gesture.definition.into_bytes())));
        }
        let (id, file) = path.split_once('/')?;
        let agent = self.get(id)?;
        let model = agent.model.as_ref()?;
        let installed = self.model_path(agent)?;
        let listed = match model.format {
            Format::Vrm => file == model.file,
            Format::Character => {
                file == model.file || {
                    let manifest: PackFiles = serde_json::from_slice(&std::fs::read(&installed).ok()?).ok()?;
                    plain_path(file) && manifest.assets.iter().any(|a| a.path == file)
                }
            }
        };
        if !listed {
            return None;
        }
        let bytes = std::fs::read(installed.parent()?.join(file)).ok()?;
        Some((content_type(file), Cow::Owned(bytes)))
    }
}

/// The files a character pack's manifest lists (`portos_agent::character`
/// checks the rest; the packages check the files' hashes).
#[derive(Deserialize)]
struct PackFiles {
    assets: Vec<PackFile>,
}

#[derive(Deserialize)]
struct PackFile {
    path: String,
}

/// A pack's file name as `portos_agent::character::plain_path` allows:
/// `/`-separated parts of letters, digits, `-`, `_` and `.`, none empty or
/// starting with a dot.
fn plain_path(path: &str) -> bool {
    path.len() <= 128
        && path.split('/').all(|part| {
            !part.is_empty() && !part.starts_with('.') && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
}

/// The content type of a model or pack file, by its extension.
fn content_type(file: &str) -> &'static str {
    match Path::new(file).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("vrm" | "glb") => "model/gltf-binary",
        Some("js") => "text/javascript; charset=utf-8",
        Some("json") => "application/json",
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("jpg" | "jpeg") => "image/jpeg",
        _ => "application/octet-stream",
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::portos::{Output, Portos};

    #[test]
    fn the_list_is_complete() {
        let list = catalog();
        assert!(list.len() >= 2);
        assert_eq!(list.iter().filter(|a| a.model.is_none()).count(), 1, "one droid face");
        let mut clips = 0;
        for a in &list {
            assert!(!a.id.is_empty() && a.id.bytes().all(|b| b.is_ascii_lowercase()), "{}", a.id);
            assert!(!a.voice.is_empty() && a.voice.bytes().all(|b| b.is_ascii_lowercase()), "{}: a voice_name", a.id);
            assert!((2..=3).contains(&a.lines.len()), "{}: two or three lines", a.id);
            for n in 1..=a.lines.len() {
                let recording = clip(&format!("{}/line-{n}.webm", a.id));
                if UNRECORDED.contains(&a.id.as_str()) {
                    assert!(recording.is_none(), "{}: recorded now; take it off UNRECORDED", a.id);
                    continue;
                }
                assert!(recording.is_some_and(|c| c.starts_with(&[0x1a, 0x45, 0xdf, 0xa3])), "{} {n}", a.id);
                clips += 1;
            }
            if let Some(m) = &a.model {
                assert_eq!(m.sha256.len(), 64);
                assert!(m.bytes > 0 && m.bytes <= 48 * 1024 * 1024, "the droid takes models of at most 48 MiB");
                let expected = match m.format {
                    Format::Vrm => "model.vrm",
                    Format::Character => "character.json",
                };
                assert_eq!(m.file, expected, "{}", a.id);
            }
        }
        assert_eq!(clips, CLIPS.len(), "every recording is a line of the list");
        assert!(UNRECORDED.iter().all(|id| list.iter().any(|a| a.id == *id)));
    }

    /// A character pack's manifest is in Git (its art is in LFS): the list
    /// names its size and hash, and the pack's voice and lines are the
    /// list's.
    #[test]
    fn the_list_matches_its_character_packs() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/agents");
        let packs: Vec<_> = catalog().into_iter().filter(|a| a.model.as_ref().is_some_and(|m| m.format == Format::Character)).collect();
        assert_eq!(packs.first().map(|a| a.id.as_str()), Some("claudia"));
        assert_eq!(catalog()[0].id, "claudia", "Claudia is the default: first in the list");
        for a in packs {
            let m = a.model.as_ref().unwrap();
            let bytes = std::fs::read(root.join(&a.id).join(&m.file)).unwrap();
            assert_eq!(bytes.len() as u64, m.bytes, "{}: agents.json names character.json's size", a.id);
            let manifest: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(manifest["voice"], json!(a.voice), "{}", a.id);
            assert_eq!(manifest["lines"], json!(a.lines), "{}", a.id);
            assert_eq!(manifest["name"], json!(a.name), "{}", a.id);
        }
    }

    struct Recorder(RefCell<Vec<Vec<String>>>);

    impl Portos for Recorder {
        fn run(&self, args: &[&str]) -> std::io::Result<Output> {
            self.0.borrow_mut().push(args.iter().map(|a| (*a).to_owned()).collect());
            Ok(Output::default())
        }
        fn start_daemon(&self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn installed() -> (tempfile::TempDir, Home, Agents) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        let agents_dir = dir.path().join("PortOS").join(DIR);
        let agents = Agents::new(Some(agents_dir.clone()));
        // One VRM agent and the first pack, installed; the rest not.
        let vrm = agents.list.iter().find(|a| a.model.as_ref().is_some_and(|m| m.format == Format::Vrm)).unwrap();
        std::fs::create_dir_all(agents_dir.join(&vrm.id)).unwrap();
        std::fs::write(agents_dir.join(&vrm.id).join("model.vrm"), b"glTF").unwrap();
        let pack = agents.list.iter().find(|a| a.model.as_ref().is_some_and(|m| m.format == Format::Character)).unwrap();
        let pack_dir = agents_dir.join(&pack.id);
        std::fs::create_dir_all(pack_dir.join("art")).unwrap();
        let manifest = json!({"assets": [{"path": "character.js"}, {"path": "art/face.png"}]});
        std::fs::write(pack_dir.join("character.json"), manifest.to_string()).unwrap();
        std::fs::write(pack_dir.join("character.js"), b"// a pack").unwrap();
        std::fs::write(pack_dir.join("art").join("face.png"), b"\x89PNG").unwrap();
        std::fs::write(pack_dir.join("unlisted.js"), b"// not the pack's").unwrap();
        std::fs::create_dir_all(home.instances_dir()).unwrap();
        std::fs::write(home.instances_dir().join("agent.toml"), "[instance]\nid = \"agent\"\n\n[config]\nvoice = \"off\"\n").unwrap();
        (dir, home, agents)
    }

    #[test]
    fn changing_a_grok_character_leaves_both_voice_choices_alone() {
        let (_dir, home, agents) = installed();
        let file = "[instance]\nid = \"agent\"\n[config]\nvoice = \"grok\"\ngrok_voice = \"ara\"\nvoice_name = \"juniper\"\n";
        std::fs::write(home.instances_dir().join("agent.toml"), file).unwrap();
        let portos = Recorder(RefCell::new(vec![]));
        let model = agents.list.iter().find(|a| agents.model_path(a).is_some() && a.model.as_ref().unwrap().format == Format::Vrm).unwrap();
        let face = agents.list.iter().find(|a| a.model.is_none()).unwrap();
        agents.choose(&portos, &home, &model.id).unwrap();
        agents.choose(&portos, &home, &face.id).unwrap();
        let edits = portos.0.borrow();
        assert_eq!(serde_json::from_str::<Value>(&edits[0][5]).unwrap(), json!({"vrm": agents.model_path(model).unwrap()}));
        assert_eq!(serde_json::from_str::<Value>(&edits[1][5]).unwrap(), json!({}));
        assert_eq!(edits[1][6..], ["--remove", "vrm", "--remove", "character"]);
    }

    #[test]
    fn choosing_an_agent_sets_its_model_and_voice() {
        let (_dir, home, agents) = installed();
        let with_model =
            agents.list.iter().find(|a| agents.model_path(a).is_some() && a.model.as_ref().unwrap().format == Format::Vrm).unwrap().clone();
        let pack =
            agents.list.iter().find(|a| agents.model_path(a).is_some() && a.model.as_ref().unwrap().format == Format::Character).unwrap();
        let missing = agents.list.iter().find(|a| a.model.is_some() && agents.model_path(a).is_none()).unwrap();
        let face = agents.list.iter().find(|a| a.model.is_none()).unwrap();
        let portos = Recorder(RefCell::new(vec![]));

        assert_eq!(agents.current(&droid_config(&home).unwrap()).map(|a| &a.id), Some(&face.id), "no model: the droid's face");
        agents.choose(&portos, &home, &with_model.id).unwrap();
        let config: Value = serde_json::from_str(&portos.0.borrow()[0][5]).unwrap();
        let path = agents.model_path(&with_model).unwrap();
        assert_eq!(config, json!({"vrm": path.display().to_string(), "voice_name": with_model.voice}));
        assert_eq!(portos.0.borrow()[0][6..], ["--remove", "character"]);

        let file = format!("[instance]\nid = \"agent\"\n\n[config]\nvrm = {}\n", toml::Value::String(path.display().to_string()));
        std::fs::write(home.instances_dir().join("agent.toml"), file).unwrap();
        assert_eq!(agents.current(&droid_config(&home).unwrap()).map(|a| &a.id), Some(&with_model.id));
        assert_eq!(agents.page_state(&home)["current"], json!(with_model.id));

        agents.choose(&portos, &home, &face.id).unwrap();
        let config: Value = serde_json::from_str(&portos.0.borrow()[1][5]).unwrap();
        assert_eq!(config, json!({"voice_name": face.voice}), "the droid's face has no model");
        assert_eq!(portos.0.borrow()[1][6..], ["--remove", "vrm", "--remove", "character"]);

        // A pack: its folder is the droid's `character`, and the VRM goes.
        let file = format!("[instance]\nid = \"agent\"\n\n[config]\nvrm = {}\n", toml::Value::String(path.display().to_string()));
        std::fs::write(home.instances_dir().join("agent.toml"), file).unwrap();
        agents.choose(&portos, &home, &pack.id).unwrap();
        let config: Value = serde_json::from_str(&portos.0.borrow()[2][5]).unwrap();
        let pack_dir = agents.model_path(pack).unwrap().parent().unwrap().to_owned();
        assert_eq!(config, json!({"character": pack_dir.display().to_string(), "voice_name": pack.voice}));
        assert_eq!(portos.0.borrow()[2][6..], ["--remove", "vrm"]);
        let file = format!(
            "[instance]\nid = \"agent\"\n\n[config]\ncharacter = {}\nvrm = {}\n",
            toml::Value::String(pack_dir.display().to_string()),
            toml::Value::String(path.display().to_string())
        );
        std::fs::write(home.instances_dir().join("agent.toml"), file).unwrap();
        assert_eq!(agents.current(&droid_config(&home).unwrap()).map(|a| &a.id), Some(&pack.id), "the pack comes before the VRM");

        assert_eq!(agents.choose(&portos, &home, &missing.id).unwrap_err().reason, "AGENT_NOT_INSTALLED");
        assert_eq!(agents.choose(&portos, &home, "nobody").unwrap_err().reason, "AGENT_UNKNOWN");
        assert_eq!(portos.0.borrow().len(), 3, "nothing was written for those");
    }

    #[test]
    fn the_page_gets_recordings_and_installed_models_only() {
        let (_dir, home, agents) = installed();
        let state = agents.page_state(&home);
        let list = state["list"].as_array().unwrap();
        assert_eq!(list.len(), agents.list.len());
        for entry in list {
            for line in entry["lines"].as_array().unwrap() {
                let Some(clip) = line["clip"].as_str() else {
                    assert!(UNRECORDED.contains(&entry["id"].as_str().unwrap()), "{entry}");
                    continue;
                };
                assert_eq!(agents.serve(clip.strip_prefix("agents/").unwrap()).unwrap().0, "audio/webm");
            }
            let installed = entry["installed"] == true;
            match entry["model"].as_str() {
                Some(model) => assert_eq!(agents.serve(model.strip_prefix("agents/").unwrap()).is_some(), installed, "{entry}"),
                None => assert!(installed),
            }
        }
        // A pack's files: those its manifest lists, nothing else.
        let pack = agents.list.iter().find(|a| a.model.as_ref().is_some_and(|m| m.format == Format::Character)).unwrap();
        let id = &pack.id;
        assert_eq!(agents.serve(&format!("{id}/character.json")).unwrap().0, "application/json");
        assert_eq!(agents.serve(&format!("{id}/character.js")).unwrap().0, "text/javascript; charset=utf-8");
        assert_eq!(agents.serve(&format!("{id}/art/face.png")).unwrap().0, "image/png");
        assert!(agents.serve(&format!("{id}/unlisted.js")).is_none());
        assert!(agents.serve(&format!("{id}/../{id}/character.js")).is_none());
        let claudia = list.iter().find(|e| e["id"] == json!(id)).unwrap();
        assert_eq!(claudia["format"], "character");
        assert!(agents.serve("vita/../../secret").is_none());
        assert!(agents.serve("droid/model.vrm").is_none());
        assert!(agents.serve("nobody/line-1.webm").is_none());
        // The emotes the page plays when a VRM agent is clicked.
        for name in ["wave", "happy", "nod"] {
            let (kind, body) = agents.serve(&format!("emotes/{name}")).unwrap();
            assert_eq!(kind, "application/json");
            assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["name"], name);
        }
        assert!(agents.serve("emotes/nope").is_none());
        assert!(agents.serve("emotes/../wave").is_none());
    }
}
