//! The voices the droid can speak in, as its Codex lists them.
//!
//! The droid asks its Codex `thread/realtime/listVoices` when Codex starts,
//! and again when Port OS Desktop's `list-voices` message asks (the Droid
//! settings window, through `portos agent settings`, when the list it has is
//! [stale](Catalogue::stale)). Codex answers `{voices: {v1, v2, v3,
//! defaultV1, defaultV2}}`: `v3` is GPT-Live's (`voice = "live"`), `v2` the
//! Realtime API's (`voice = "realtime"`). The list is kept in the instance's
//! data directory ([`FILE`]), where `portos agent settings` reads it.
//!
//! The Echo does the same (`echo-codex-embed`'s voice catalogue); it has since
//! moved to the `ChatGPT` account's voice (`account/voiceSettings`), which
//! Codex 0.171 does not have and which would change the voice in every
//! `ChatGPT` client: see `docs/guides/agent-avatar.md#5-settings`.
//!
//! When Codex cannot be asked (not started, offline, or too old for
//! `listVoices`), the lists in [`crate::editable`] stand in
//! ([`Catalogue::fallback`]).

use std::path::Path;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::editable::{self, FALLBACK_LIVE_VOICES, FALLBACK_REALTIME_VOICES};

/// The file in the instance's data directory that holds the last list.
pub const FILE: &str = "voices.json";

/// The Codex method that lists the voices.
pub const METHOD: &str = "thread/realtime/listVoices";

/// A list older than this is asked for again when the settings window opens.
pub const STALE_AFTER: Duration = Duration::from_mins(10);

/// Where a list came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// Codex's `thread/realtime/listVoices`.
    Codex,
    /// The built-in lists, when Codex could not be asked.
    Fallback,
}

/// The voices for each `voice` setting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalogue {
    /// GPT-Live's voices (`voice = "live"`): Codex's `v3`.
    pub live: Vec<String>,
    /// The Realtime API's voices (`voice = "realtime"`): Codex's `v2`.
    pub realtime: Vec<String>,
    pub source: Source,
    /// When Codex was asked, in seconds since 1970; 0 for the fallback.
    #[serde(default)]
    pub fetched_at: u64,
}

/// The wall clock, in seconds since 1970: the time stamped on a list, which
/// other processes read, so not a monotonic deadline. A clock that moves only
/// makes a list be asked for again sooner or later.
fn now_secs() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `list`'s voice names, in Codex's order, without one that is not a voice
/// name ([`editable::is_voice_name`]) or is listed twice.
fn names(list: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in list.as_array().into_iter().flatten().filter_map(Value::as_str) {
        if editable::is_voice_name(name) && !out.iter().any(|n| n == name) {
            out.push(name.to_owned());
        }
    }
    out
}

impl Catalogue {
    /// The built-in lists ([`FALLBACK_LIVE_VOICES`],
    /// [`FALLBACK_REALTIME_VOICES`]).
    #[must_use]
    pub fn fallback() -> Self {
        let own = |list: &[&str]| list.iter().map(|v| (*v).to_owned()).collect();
        Catalogue { live: own(FALLBACK_LIVE_VOICES), realtime: own(FALLBACK_REALTIME_VOICES), source: Source::Fallback, fetched_at: 0 }
    }

    /// The catalogue in Codex's `thread/realtime/listVoices` result, asked
    /// now; `None` when it lists no voices for either.
    #[must_use]
    pub fn from_codex(result: &Value) -> Option<Self> {
        let voices = result.get("voices")?;
        let (live, realtime) = (names(&voices["v3"]), names(&voices["v2"]));
        if live.is_empty() && realtime.is_empty() {
            return None;
        }
        Some(Catalogue { live, realtime, source: Source::Codex, fetched_at: now_secs() })
    }

    /// Whether this list should be asked for again: the fallback always,
    /// Codex's after [`STALE_AFTER`].
    #[must_use]
    pub fn stale(&self) -> bool {
        self.source == Source::Fallback || now_secs().saturating_sub(self.fetched_at) >= STALE_AFTER.as_secs()
    }

    /// Whether `name` is one of the voices for `voice = "realtime"`.
    #[must_use]
    pub fn realtime_has(&self, name: &str) -> bool {
        self.realtime.iter().any(|v| v == name)
    }

    /// Whether `name` is one of the voices for `voice = "live"`.
    #[must_use]
    pub fn live_has(&self, name: &str) -> bool {
        self.live.iter().any(|v| v == name)
    }

    /// What `portos agent settings --json` shows: the Live and Realtime
    /// lists with their source (`voicesFrom`), plus Grok's static catalogue.
    #[must_use]
    pub fn view(&self) -> (Value, Value) {
        (json!({"live": self.live, "realtime": self.realtime, "grok": portos_voice::grok::VOICES}), json!(self.source))
    }
}

/// The list kept in `data` (the instance's data directory), if there is one
/// from Codex.
#[must_use]
pub fn read(data: &Path) -> Option<Catalogue> {
    let text = std::fs::read_to_string(data.join(FILE)).ok()?;
    serde_json::from_str::<Catalogue>(&text).ok().filter(|c| c.source == Source::Codex && !(c.live.is_empty() && c.realtime.is_empty()))
}

/// Keeps `catalogue` in `data`, replacing the file whole so a reader never
/// sees half of it.
///
/// # Errors
/// The file could not be written.
pub fn write(data: &Path, catalogue: &Catalogue) -> std::io::Result<()> {
    std::fs::create_dir_all(data)?;
    let tmp = data.join(format!("{FILE}.tmp"));
    std::fs::write(&tmp, serde_json::to_vec_pretty(catalogue).unwrap_or_default())?;
    std::fs::rename(&tmp, data.join(FILE))
}

/// The list kept in `data`, or the built-in one.
#[must_use]
pub fn current(data: &Path) -> Catalogue {
    read(data).unwrap_or_else(Catalogue::fallback)
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// What Codex 0.171 answers (`codex app-server`,
    /// `thread/realtime/listVoices`), as read from it.
    pub(crate) fn codex_0_171() -> Value {
        json!({"voices": {
            "v1": ["juniper", "maple", "spruce", "ember", "vale", "breeze", "arbor", "sol", "cove"],
            "v2": ["alloy", "ash", "ballad", "coral", "echo", "sage", "shimmer", "verse", "marin", "cedar"],
            "v3": ["juniper", "maple", "spruce", "ember", "vale", "breeze", "arbor", "sol", "cove", "marin", "aube", "bubbie",
                   "haetsal", "hanul", "himari", "leher", "miko", "neer", "porto", "rindo", "rio", "rivage", "selva", "sonna",
                   "tinta", "viola"],
            "defaultV1": "cove", "defaultV2": "marin"}})
    }

    #[test]
    fn codex_lists_gpt_lives_voices_as_v3_and_the_realtime_apis_as_v2() {
        let c = Catalogue::from_codex(&codex_0_171()).unwrap();
        assert_eq!(c.source, Source::Codex);
        assert_eq!(c.live.len(), 26);
        for voice in ["himari", "miko", "hanul", "haetsal", "leher", "juniper", "marin"] {
            assert!(c.live_has(voice), "{voice}");
        }
        assert!(!c.live_has("alloy"), "a Realtime API voice");
        assert!(c.realtime_has("cedar") && !c.realtime_has("himari"));
        assert!(!c.stale(), "just asked");
        // Every voice Codex lists is a voice name the settings take.
        for v in c.live.iter().chain(&c.realtime) {
            assert!(editable::check("voice_name", &json!(v)).is_ok(), "{v}");
        }
    }

    #[test]
    fn a_list_without_voices_or_with_odd_names_is_not_taken_whole() {
        assert_eq!(Catalogue::from_codex(&json!({})), None);
        assert_eq!(Catalogue::from_codex(&json!({"voices": {"v1": [], "v2": []}})), None, "an older Codex without v3, and nothing else");
        let odd = Catalogue::from_codex(&json!({"voices": {"v3": ["miko", "Miko", "miko", "", 7, "ünï"], "v2": []}})).unwrap();
        assert_eq!(odd.live, ["miko"]);
    }

    #[test]
    fn the_list_is_kept_and_read_back_and_the_fallback_stands_in() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(current(dir.path()), Catalogue::fallback());
        assert!(Catalogue::fallback().stale(), "the fallback is always asked for again");
        let c = Catalogue::from_codex(&codex_0_171()).unwrap();
        write(dir.path(), &c).unwrap();
        assert_eq!(read(dir.path()), Some(c.clone()));
        let old = Catalogue { fetched_at: c.fetched_at - STALE_AFTER.as_secs(), ..c };
        assert!(old.stale());
        std::fs::write(dir.path().join(FILE), "not json").unwrap();
        assert_eq!(current(dir.path()).source, Source::Fallback);
    }
}
