//! The droid's gestures: short movements of its character (a wave, a nod),
//! as emote definitions the page's VRM runtime plays (`vrm.js`, Echo's
//! emote format: `docs/emotes.md` in portos-echo). The brain shows one with
//! its `gesture` tool; the avatar server serves each definition at
//! `/v1/emotes/<name>` and tells the page to play it (an `event: gesture`).
//! Without a VRM model, the page's eyes play a CSS animation of the same
//! name instead.
//!
//! The built-in gestures are Echo's built-in definitions (portos-echo
//! `crates/echo-screen-server/src/emotes/builtin.rs`, Apache-2.0, the same
//! authors). A `<name>.json` file in the `emotes` folder beside the
//! configured VRM adds a gesture, or replaces the built-in of that name.

use std::path::Path;

/// The droid's reaction to an elevated desktop target (Wifedive CX C4).
pub(crate) const SHAKE_HEAD: &str = "shake_head";

/// A gesture name: as Echo's emote names, and as the page accepts.
#[must_use]
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 32
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The largest custom definition read from the `emotes` folder.
const MAX_DEFINITION: u64 = 16 * 1024;
/// A pass's shortest and longest length, as Echo's format allows.
const DURATION_MS: std::ops::RangeInclusive<u64> = 300..=8000;
/// How many keyframes a definition may have.
const KEYFRAMES: std::ops::RangeInclusive<usize> = 2..=32;

/// One gesture the droid can show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gesture {
    pub name: String,
    /// What it looks like and when to use it: the brain reads it.
    pub description: String,
    /// The length of one pass; the page shows it this long.
    pub duration_ms: u64,
    /// The definition the page's VRM runtime plays (JSON).
    pub definition: String,
}

impl Gesture {
    /// Reads a definition, checking what the page relies on: Echo's format
    /// 1, the name, the length, and keyframes in time order from 0 to the
    /// length. Bones, expressions and hands the runtime does not know it
    /// drops itself.
    fn parse(text: &str) -> Result<Gesture, String> {
        let v: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
        if v.get("format").and_then(serde_json::Value::as_u64) != Some(1) {
            return Err("format is not 1".into());
        }
        let name = v.get("name").and_then(serde_json::Value::as_str).filter(|n| valid_name(n)).ok_or("no valid name")?;
        let duration_ms = v
            .get("duration_ms")
            .and_then(serde_json::Value::as_u64)
            .filter(|d| DURATION_MS.contains(d))
            .ok_or("duration_ms is not 300 to 8000")?;
        let keys = v.get("keyframes").and_then(serde_json::Value::as_array).ok_or("no keyframes")?;
        if !KEYFRAMES.contains(&keys.len()) {
            return Err("not 2 to 32 keyframes".into());
        }
        let times: Vec<u64> = keys
            .iter()
            .map(|k| k.get("t_ms").and_then(serde_json::Value::as_u64))
            .collect::<Option<_>>()
            .ok_or("a keyframe has no t_ms")?;
        if times.first() != Some(&0) || times.last() != Some(&duration_ms) || times.windows(2).any(|w| w[0] >= w[1]) {
            return Err("keyframe times must rise from 0 to duration_ms".into());
        }
        let description = v.get("description").and_then(serde_json::Value::as_str).unwrap_or_default().chars().take(200).collect();
        Ok(Gesture { name: name.to_owned(), description, duration_ms, definition: text.to_owned() })
    }
}

/// The built-in gestures, in the order the brain's tool lists them.
#[must_use]
pub fn builtins() -> Vec<Gesture> {
    BUILTIN.iter().filter_map(|text| Gesture::parse(text).ok()).collect()
}

/// The gesture `name`: `<name>.json` in `emotes` (when it is a valid
/// definition of that name), else the built-in. `None` for any other name.
#[must_use]
pub fn find(emotes: Option<&Path>, name: &str) -> Option<Gesture> {
    if !valid_name(name) {
        return None;
    }
    emotes.and_then(|dir| custom(&dir.join(format!("{name}.json")), name)).or_else(|| builtins().into_iter().find(|g| g.name == name))
}

/// Every gesture: the built-ins (each replaced by a custom one of its
/// name), then the custom ones, by name.
#[must_use]
pub fn all(emotes: Option<&Path>) -> Vec<Gesture> {
    let mut extra: Vec<Gesture> = Vec::new();
    if let Some(entries) = emotes.and_then(|dir| std::fs::read_dir(dir).ok()) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()).filter(|_| path.extension().is_some_and(|e| e == "json")) else {
                continue;
            };
            if let Some(g) = custom(&path, stem) {
                extra.push(g);
            }
        }
    }
    extra.sort_by(|a, b| a.name.cmp(&b.name));
    let mut out: Vec<Gesture> = builtins()
        .into_iter()
        .map(|b| match extra.iter().position(|g| g.name == b.name) {
            Some(i) => extra.remove(i),
            None => b,
        })
        .collect();
    out.extend(extra);
    out
}

/// A custom definition file, when it is a valid one named `name`.
fn custom(path: &Path, name: &str) -> Option<Gesture> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_DEFINITION {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    match Gesture::parse(&text) {
        Ok(g) if g.name == name => Some(g),
        Ok(_) => {
            eprintln!("agent: gesture {}: its name is not its file's", path.display());
            None
        }
        Err(why) => {
            eprintln!("agent: gesture {}: {why}", path.display());
            None
        }
    }
}

// Echo's built-in definitions (see the module documentation). Rotations are
// in degrees on three-vrm's normalized humanoid bones; arms at her sides are
// `leftUpperArm` z -70 and `rightUpperArm` z +70.
const BUILTIN: [&str; 8] = [
    r#"{"format":1,"name":"wave","description":"A friendly wave by her face, hand open: hello, goodbye.","duration_ms":1900,"loop":false,"keyframes":[
        {"t_ms":0},
        {"t_ms":300,"ease":"out","bones":{"rightUpperArm":[0,56,39],"rightLowerArm":[-67,152,0],"rightHand":[88,4,20],"head":[-3,0,-6]},"hands":{"right":"open"},"expressions":{"happy":0.8}},
        {"t_ms":400,"bones":{"rightUpperArm":[0,56,39],"rightLowerArm":[-61,152,0],"rightHand":[88,4,38]}},
        {"t_ms":600,"bones":{"rightUpperArm":[0,56,39],"rightLowerArm":[-73,152,0],"rightHand":[88,4,2]}},
        {"t_ms":800,"bones":{"rightUpperArm":[0,56,39],"rightLowerArm":[-61,152,0],"rightHand":[88,4,38]}},
        {"t_ms":1000,"bones":{"rightUpperArm":[0,56,39],"rightLowerArm":[-73,152,0],"rightHand":[88,4,2]}},
        {"t_ms":1200,"bones":{"rightUpperArm":[0,56,39],"rightLowerArm":[-61,152,0],"rightHand":[88,4,38]}},
        {"t_ms":1400,"bones":{"rightUpperArm":[0,56,39],"rightLowerArm":[-73,152,0],"rightHand":[88,4,2]}},
        {"t_ms":1600,"bones":{"rightUpperArm":[0,56,39],"rightLowerArm":[-61,152,0],"rightHand":[88,4,38]}},
        {"t_ms":1900,"bones":{"rightUpperArm":[0,56,39],"rightLowerArm":[-67,152,0],"rightHand":[88,4,20],"head":[-2,0,-4]}}]}"#,
    r#"{"format":1,"name":"nod","description":"Two nods: yes, agreed, got it.","duration_ms":1100,"loop":false,"keyframes":[
        {"t_ms":0},
        {"t_ms":220,"bones":{"head":[14,0,0]}},
        {"t_ms":450,"bones":{"head":[0,0,0]}},
        {"t_ms":680,"bones":{"head":[12,0,0]}},
        {"t_ms":1100,"bones":{"head":[2,0,0]}}]}"#,
    r#"{"format":1,"name":"shake_head","description":"A shake of the head side to side: no, not quite.","duration_ms":1300,"loop":false,"keyframes":[
        {"t_ms":0},
        {"t_ms":220,"bones":{"head":[2,16,0]}},
        {"t_ms":520,"bones":{"head":[2,-16,0]}},
        {"t_ms":820,"bones":{"head":[2,12,0]}},
        {"t_ms":1300,"bones":{"head":[0,0,0]}}]}"#,
    r#"{"format":1,"name":"thumbs_up","description":"A thumbs up by her shoulder with a smile: nice, well done, sounds good.","duration_ms":1400,"loop":false,"keyframes":[
        {"t_ms":0},
        {"t_ms":350,"ease":"out","bones":{"rightUpperArm":[0,50,67],"rightLowerArm":[-60,152,0],"rightHand":[4,-20,8],"head":[-4,0,-5]},"hands":{"right":"thumbs_up"},"expressions":{"happy":0.8}},
        {"t_ms":1400,"bones":{"rightUpperArm":[0,50,69],"rightLowerArm":[-60,150,0],"rightHand":[4,-20,8],"head":[-2,0,-4]}}]}"#,
    r#"{"format":1,"name":"happy","description":"A bright smile, chin up and a small bounce: glad, pleased.","duration_ms":1200,"loop":false,"keyframes":[
        {"t_ms":0},
        {"t_ms":350,"ease":"out","bones":{"head":[-6,0,-6],"spine":[-4,0,0]},"expressions":{"happy":0.9}},
        {"t_ms":700,"bones":{"head":[-2,0,-3],"spine":[-1,0,0]}},
        {"t_ms":1200,"bones":{"head":[-4,0,-5],"spine":[-2,0,0]},"expressions":{"happy":0.8}}]}"#,
    r#"{"format":1,"name":"sad","description":"Head and shoulders drop, eyes down: sorry, disappointed.","duration_ms":1600,"loop":false,"keyframes":[
        {"t_ms":0},
        {"t_ms":700,"bones":{"head":[16,0,6],"neck":[6,0,0],"chest":[6,0,0],"leftUpperArm":[0,0,-78],"rightUpperArm":[0,0,78],"leftLowerArm":[0,0,0],"rightLowerArm":[0,0,0]},"expressions":{"sad":0.9},"look":{"yaw":0,"pitch":-10}},
        {"t_ms":1600,"bones":{"head":[18,0,7],"neck":[6,0,0],"chest":[7,0,0],"leftUpperArm":[0,0,-78],"rightUpperArm":[0,0,78],"leftLowerArm":[0,0,0],"rightLowerArm":[0,0,0]},"expressions":{"sad":0.85},"look":{"yaw":0,"pitch":-12}}]}"#,
    r#"{"format":1,"name":"surprised","description":"A quick lean back, hands up and open, eyes wide: oh!","duration_ms":900,"loop":false,"keyframes":[
        {"t_ms":0},
        {"t_ms":200,"ease":"out","bones":{"head":[-10,0,0],"spine":[-6,0,0],"leftUpperArm":[0,-56,-39],"rightUpperArm":[0,56,39],"leftLowerArm":[-67,-152,0],"rightLowerArm":[-67,152,0],"leftHand":[88,-4,-20],"rightHand":[88,4,20]},"expressions":{"surprised":1},"hands":{"left":"open","right":"open"},"look":{"yaw":0,"pitch":4}},
        {"t_ms":900,"bones":{"head":[-6,0,0],"spine":[-3,0,0],"leftUpperArm":[0,-56,-39],"rightUpperArm":[0,56,39],"leftLowerArm":[-67,-152,0],"rightLowerArm":[-67,152,0],"leftHand":[88,-4,-20],"rightHand":[88,4,20]},"expressions":{"surprised":0.8}}]}"#,
    r#"{"format":1,"name":"thinking","description":"Eyes up and aside, a hand at the collar: let me think.","duration_ms":2400,"loop":false,"keyframes":[
        {"t_ms":0},
        {"t_ms":700,"bones":{"head":[-8,-12,-8],"rightUpperArm":[0,35,50],"rightLowerArm":[0,150,0]},"hands":{"right":"relaxed"},"look":{"yaw":-15,"pitch":12}},
        {"t_ms":2400,"bones":{"head":[-6,-14,-10],"rightUpperArm":[0,35,50],"rightLowerArm":[0,150,0]},"look":{"yaw":-12,"pitch":14}}]}"#,
];

#[cfg(test)]
mod tests {
    use super::*;

    /// The names the page's eyes have an animation for (avatar.css).
    pub const NAMES: [&str; 8] = ["wave", "nod", SHAKE_HEAD, "thumbs_up", "happy", "sad", "surprised", "thinking"];

    #[test]
    fn every_builtin_parses_with_its_name_and_a_description() {
        let all = builtins();
        assert_eq!(all.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), NAMES);
        for g in &all {
            assert!(!g.description.is_empty() && DURATION_MS.contains(&g.duration_ms), "{g:?}");
            let v: serde_json::Value = serde_json::from_str(&g.definition).unwrap();
            assert_eq!(v["loop"], false, "{}", g.name);
        }
    }

    #[test]
    fn names_are_echos() {
        for ok in ["wave", "a", "shake_head", "x1", &"a".repeat(32)] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", "Wave", "1a", "_a", "a-b", "a.json", "a b", "../a", &"a".repeat(33), "é"] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn a_custom_definition_adds_or_replaces_and_a_bad_one_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let def = |name: &str, ms: u64| {
            format!(
                r#"{{"format":1,"name":"{name}","description":"mine","duration_ms":{ms},"keyframes":[{{"t_ms":0}},{{"t_ms":{ms},"bones":{{"head":[5,0,0]}}}}]}}"#
            )
        };
        std::fs::write(dir.path().join("bow.json"), def("bow", 900)).unwrap();
        std::fs::write(dir.path().join("nod.json"), def("nod", 500)).unwrap();
        // The wrong name, a bad length, not JSON, and not a .json file.
        std::fs::write(dir.path().join("dab.json"), def("other", 900)).unwrap();
        std::fs::write(dir.path().join("spin.json"), def("spin", 10)).unwrap();
        std::fs::write(dir.path().join("hop.json"), "{").unwrap();
        std::fs::write(dir.path().join("clap.vrma"), def("clap", 900)).unwrap();
        let dir = Some(dir.path());

        assert_eq!(find(dir, "bow").unwrap().duration_ms, 900);
        assert_eq!(find(dir, "nod").unwrap().description, "mine");
        assert_eq!(find(dir, "wave").unwrap().duration_ms, 1900);
        for missing in ["dab", "other", "spin", "hop", "clap", "moonwalk", "../nod", "Nod"] {
            assert_eq!(find(dir, missing), None, "{missing}");
        }
        let names: Vec<String> = all(dir).into_iter().map(|g| g.name).collect();
        let mut want: Vec<&str> = NAMES.to_vec();
        want.push("bow");
        assert_eq!(names, want);
        assert_eq!(all(dir).iter().find(|g| g.name == "nod").unwrap().duration_ms, 500);
        // No folder: the built-ins.
        assert_eq!(all(None).len(), NAMES.len());
    }

    #[test]
    fn keyframes_must_run_from_zero_to_the_length() {
        let bad = [
            r#"{"format":1,"name":"a","duration_ms":500,"keyframes":[{"t_ms":0}]}"#,
            r#"{"format":1,"name":"a","duration_ms":500,"keyframes":[{"t_ms":10},{"t_ms":500}]}"#,
            r#"{"format":1,"name":"a","duration_ms":500,"keyframes":[{"t_ms":0},{"t_ms":400}]}"#,
            r#"{"format":1,"name":"a","duration_ms":500,"keyframes":[{"t_ms":0},{"t_ms":300},{"t_ms":300},{"t_ms":500}]}"#,
            r#"{"format":2,"name":"a","duration_ms":500,"keyframes":[{"t_ms":0},{"t_ms":500}]}"#,
            r#"{"format":1,"name":"a","duration_ms":9000,"keyframes":[{"t_ms":0},{"t_ms":9000}]}"#,
        ];
        for text in bad {
            assert!(Gesture::parse(text).is_err(), "{text}");
        }
        assert!(Gesture::parse(r#"{"format":1,"name":"a","duration_ms":500,"keyframes":[{"t_ms":0},{"t_ms":500}]}"#).is_ok());
    }
}
