//! What a droid's own apps leave for its next session: each app with its last versions and what it keeps, and how much
//! was asked of its owner's account lately. Where that is written is for the program to say.

use std::collections::BTreeMap;

use droid_apps::home::Reply;
use droid_apps::midi::Unread;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// How many apps there can be, and how many versions of one are kept.
pub const MOST_APPS: usize = 30;
pub const MOST_VERSIONS: usize = 5;
/// The longest script.
pub const LONGEST_SOURCE: usize = 200_000;
/// The format that this version writes and reads.
const FORMAT: u32 = 1;
const BUILDS_A_DAY: u32 = 30;
const QUESTIONS_AN_HOUR: u32 = 60;
const NAME_MAX: usize = 24;

/// One version of an app, as its file has it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    #[serde(rename = "formatVersion")]
    format: u32,
    pub name: String,
    /// What the droid wrote that it is to do, or what was to change.
    pub request: String,
    pub source: String,
    pub made_at: String,
}

impl Version {
    #[must_use]
    pub fn new(name: &str, request: String, source: String, now: OffsetDateTime) -> Version {
        let made_at = now.replace_nanosecond(0).ok().and_then(|t| t.format(&Rfc3339).ok()).unwrap_or_default();
        Version { format: FORMAT, name: named(name), request, source, made_at }
    }

    /// The version in a file's text.
    ///
    /// # Errors
    /// Why it cannot be used.
    pub fn read(text: &[u8]) -> Result<Version, Unread> {
        #[derive(Deserialize)]
        struct Format {
            #[serde(rename = "formatVersion")]
            version: u32,
        }
        // First, for what else a newer one has is not known.
        let format: Format = serde_json::from_slice(text).map_err(|_| Unread::Damaged)?;
        if format.version > FORMAT {
            return Err(Unread::Newer);
        }
        let mut version: Version = serde_json::from_slice(text).map_err(|_| Unread::Damaged)?;
        version.name = named(&version.name);
        Ok(version)
    }
}

/// `name` as the panel can show it. It is only a label.
fn named(name: &str) -> String {
    let plain: String = name.chars().filter(|c| c.is_ascii_graphic() || *c == ' ').take(NAME_MAX).collect();
    let plain = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    if plain.is_empty() { "App".into() } else { plain }
}

/// An app that is kept.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    /// The name of its folder, which begins with its number. We make it, no model does.
    pub folder: String,
    /// By number. The last one counts.
    pub versions: BTreeMap<u32, Version>,
    /// What the app saved.
    pub data: Option<String>,
}

impl Kept {
    /// The name of the folder of app `number`.
    pub(crate) fn folder(number: u32, name: &str) -> String {
        let plain: String = name.to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        let words: Vec<&str> = plain.split('-').filter(|w| !w.is_empty()).collect();
        format!("{number:04}-{}", words.join("-"))
    }

    /// The number that the name of an app's folder begins with, or `None` when it is no such folder.
    #[must_use]
    pub fn number(folder: &str) -> Option<u32> {
        let (number, name) = folder.split_once('-')?;
        let fine = number.len() == 4
            && number.bytes().all(|b| b.is_ascii_digit())
            && !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        number.parse().ok().filter(|_| fine)
    }

    pub(crate) fn newest(&self) -> Option<(u32, &Version)> {
        self.versions.last_key_value().map(|(number, version)| (*number, version))
    }
}

/// How much was asked of the owner's account: how many apps were ordered on a day and how much apps asked in an hour,
/// both in world time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Uses {
    day: i64,
    builds: u32,
    hour: i64,
    questions: u32,
}

impl Uses {
    /// Counts an order.
    pub(crate) fn build(&mut self, now: OffsetDateTime) -> Result<(), String> {
        let hour = now.unix_timestamp().div_euclid(3600);
        if self.day != hour.div_euclid(24) {
            (self.day, self.builds) = (hour.div_euclid(24), 0);
        }
        if self.builds >= BUILDS_A_DAY {
            return Err(format!("{BUILDS_A_DAY} apps were built today, which is the most. Ask again in {} h", 24 - hour.rem_euclid(24)));
        }
        self.builds += 1;
        Ok(())
    }

    /// Counts a question.
    pub(crate) fn question(&mut self, now: OffsetDateTime) -> Result<(), String> {
        let minute = now.unix_timestamp().div_euclid(60);
        if self.hour != minute.div_euclid(60) {
            (self.hour, self.questions) = (minute.div_euclid(60), 0);
        }
        if self.questions >= QUESTIONS_AN_HOUR {
            let left = 60 - minute.rem_euclid(60);
            return Err(format!("{QUESTIONS_AN_HOUR} questions were asked this hour, which is the most. Ask again in {left} min"));
        }
        self.questions += 1;
        Ok(())
    }
}

/// All that is kept.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shelf {
    pub apps: Vec<Kept>,
    pub uses: Uses,
    /// The highest number that an app's folder has, also of one that could not be read.
    pub last: u32,
}

/// What there is, once it has been read, or why it could not be: then nothing is made or written.
pub type Found = Reply<Result<Shelf, String>>;

/// Something that is to be written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// A new version. Of those before it, the last [`MOST_VERSIONS`] stay with it.
    Version {
        folder: String,
        number: u32,
        version: Version,
    },
    /// A version is taken back.
    Undo {
        folder: String,
        number: u32,
    },
    Data {
        folder: String,
        text: String,
    },
    Delete {
        folder: String,
    },
    Uses(Uses),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_31st_order_of_a_day_and_the_61st_question_of_an_hour_are_refused() {
        let start = OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap().replace_time(time::Time::MIDNIGHT);
        let at = |minutes| start + time::Duration::minutes(minutes);
        let mut uses = Uses::default();
        for i in 0..30 {
            uses.build(at(i * 40)).unwrap();
        }
        assert!(uses.build(at(20 * 60)).unwrap_err().ends_with("in 4 h"));
        uses.build(at(24 * 60)).unwrap();
        for i in 0..60 {
            uses.question(at(i)).unwrap();
        }
        assert!(uses.question(at(59)).unwrap_err().ends_with("in 1 min"));
        uses.question(at(60)).unwrap();
    }

    #[test]
    fn a_folder_is_named_by_us_and_known_again() {
        assert_eq!(Kept::folder(7, "../My  Guitar!"), "0007-my-guitar");
        assert_eq!(Kept::number("0007-my-guitar"), Some(7));
        for other in ["7-guitar", "0007-", "0007-..", "0007-a/b", "uses.json", "+007-a"] {
            assert_eq!(Kept::number(other), None, "{other}");
        }
    }

    #[test]
    fn a_version_is_read_back_and_a_damaged_or_newer_one_refused() {
        let version = Version::new("  Guitar \u{1f3b8}  for\nme ", "a guitar".into(), "app = 1".into(), OffsetDateTime::UNIX_EPOCH);
        assert_eq!((version.name.as_str(), version.made_at.as_str()), ("Guitar forme", "1970-01-01T00:00:00Z"));
        let text = serde_json::to_vec(&version).unwrap();
        assert_eq!(Version::read(&text), Ok(version));
        assert_eq!(Version::read(&text[..40]), Err(Unread::Damaged));
        assert_eq!(Version::read(br#"{ "formatVersion": 2 }"#), Err(Unread::Newer));
    }
}
