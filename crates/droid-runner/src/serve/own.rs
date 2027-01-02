//! The apps that the agent had made for itself, in its folder:
//!
//! ```text
//! apps/own/0001-guitar/0003.json    a version: its name, what was asked for, the script, when; the highest number counts
//! apps/own/0001-guitar/data.json    what the app saved
//! apps/own/uses.json                how many apps were made today, and how many questions they asked this hour
//! ```
//!
//! A version is never changed: a new one has the next number, Undo deletes the last, and the five last ones are kept.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use droid_apps::files;
use droid_apps::midi::Unread;
use droid_own::{Change, Kept, MOST_VERSIONS, Shelf, Version};

const OWN: &str = "apps/own";
const DATA: &str = "data.json";
const USES: &str = "uses.json";
/// The longest file that is read. No version or data of ours is near it.
const LONGEST: u64 = 2 << 20;

/// The text of a file, or `None` when there is none.
fn text(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut text = Vec::new();
    file.take(LONGEST).read_to_end(&mut text)?;
    Ok(Some(text))
}

/// The names in a folder; none when there is no folder.
fn names(folder: &Path) -> io::Result<Vec<String>> {
    match fs::read_dir(folder) {
        Ok(entries) => entries.map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned())).collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// The number of a version's file.
fn number(name: &str) -> Option<u32> {
    let digits = name.strip_suffix(".json").filter(|n| n.len() == 4 && n.bytes().all(|b| b.is_ascii_digit()))?;
    digits.parse().ok()
}

fn version_file(folder: &Path, number: u32) -> PathBuf {
    folder.join(format!("{number:04}.json"))
}

/// Reads all there is in the agent's folder `root`. A damaged version is set aside by `run`, and the one before it
/// counts. An app with a version from a newer runner is left alone and not shown.
///
/// # Errors
/// The folder cannot be read. Nothing is to be written then.
pub fn read(root: &Path, run: u64) -> io::Result<Shelf> {
    let own = root.join(OWN);
    let folders: Vec<(u32, String)> = names(&own)?.into_iter().filter_map(|name| Some((Kept::number(&name)?, name))).collect();
    let last = folders.iter().map(|(number, _)| *number).max().unwrap_or_default();
    // Each file is a question to the bucket, so the apps are read side by side.
    let apps: io::Result<Vec<Option<Kept>>> = std::thread::scope(|scope| {
        let readers: Vec<_> = folders.iter().map(|(_, name)| scope.spawn(|| app(&own, name, run))).collect();
        readers.into_iter().map(|r| r.join().unwrap_or_else(|_| Err(io::Error::other("the reader hit a bug")))).collect()
    });
    let uses = text(&own.join(USES))?.and_then(|text| serde_json::from_slice(&text).ok()).unwrap_or_default();
    Ok(Shelf { apps: apps?.into_iter().flatten().collect(), uses, last })
}

fn app(own: &Path, name: &str, run: u64) -> io::Result<Option<Kept>> {
    let folder = own.join(name);
    let mut versions = BTreeMap::new();
    for number in names(&folder)?.iter().filter_map(|name| number(name)) {
        let file = version_file(&folder, number);
        let Some(text) = text(&file)? else { continue };
        match Version::read(&text) {
            Ok(version) => _ = versions.insert(number, version),
            Err(Unread::Newer) => {
                tracing::warn!(app = name, "a newer version wrote an app: it is not shown");
                return Ok(None);
            }
            Err(Unread::Damaged) => {
                tracing::warn!(app = name, number, "a version of an app was damaged: it was set aside");
                fs::rename(&file, folder.join(format!("damaged-{run:08}-{number:04}.json")))?;
            }
        }
    }
    let data = text(&folder.join(DATA))?.and_then(|text| String::from_utf8(text).ok());
    Ok((!versions.is_empty()).then(|| Kept { folder: name.to_owned(), versions, data }))
}

/// Writes one change.
///
/// # Errors
/// It could not be written, or not wholly. Doing it again does no harm.
pub fn write(root: &Path, change: &Change) -> io::Result<()> {
    let own = root.join(OWN);
    match change {
        Change::Version { folder, number, version } => {
            let folder = own.join(folder);
            fs::create_dir_all(&folder)?;
            files::write(&version_file(&folder, *number), &serde_json::to_vec(version)?)?;
            let mut old: Vec<u32> = names(&folder)?.iter().filter_map(|name| self::number(name)).filter(|n| n < number).collect();
            old.sort_unstable();
            old.iter().rev().skip(MOST_VERSIONS - 1).try_for_each(|number| gone(fs::remove_file(version_file(&folder, *number))))
        }
        Change::Undo { folder, number } => gone(fs::remove_file(version_file(&own.join(folder), *number))),
        Change::Data { folder, text } => files::write(&own.join(folder).join(DATA), text.as_bytes()),
        Change::Delete { folder } => gone(fs::remove_dir_all(own.join(folder))),
        Change::Uses(uses) => {
            fs::create_dir_all(&own)?;
            files::write(&own.join(USES), &serde_json::to_vec(uses)?)
        }
    }
}

/// What was deleted already is deleted.
fn gone(result: io::Result<()>) -> io::Result<()> {
    result.or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(name: &str) -> Version {
        let text = serde_json::json!({ "formatVersion": 1, "name": name, "request": "r", "source": "s", "madeAt": "" }).to_string();
        Version::read(text.as_bytes()).unwrap()
    }

    fn add(root: &Path, number: u32) {
        write(root, &Change::Version { folder: "0001-guitar".into(), number, version: version(&format!("v{number}")) }).unwrap();
    }

    fn kept(shelf: &Shelf) -> Vec<(u32, &str)> {
        shelf.apps.iter().flat_map(|app| app.versions.iter().map(|(n, v)| (*n, v.name.as_str()))).collect()
    }

    #[test]
    fn what_is_written_is_found_again_and_the_last_five_versions_stay() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(read(root, 1).unwrap(), Shelf::default());
        (1..=7).for_each(|number| add(root, number));
        write(root, &Change::Data { folder: "0001-guitar".into(), text: "3".into() }).unwrap();
        write(root, &Change::Undo { folder: "0001-guitar".into(), number: 7 }).unwrap();
        write(root, &Change::Undo { folder: "0001-guitar".into(), number: 7 }).unwrap();
        let shelf = read(root, 1).unwrap();
        assert_eq!(kept(&shelf), [(3, "v3"), (4, "v4"), (5, "v5"), (6, "v6")]);
        assert_eq!((shelf.apps[0].data.as_deref(), shelf.last), (Some("3"), 1));
        write(root, &Change::Delete { folder: "0001-guitar".into() }).unwrap();
        assert_eq!(read(root, 1).unwrap(), Shelf::default());
    }

    #[test]
    fn a_damaged_version_is_set_aside_and_a_newer_one_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let (root, own) = (dir.path(), dir.path().join(OWN));
        add(root, 1);
        fs::write(own.join("0001-guitar/0002.json"), "{ dam").unwrap();
        fs::create_dir(own.join("0009-new")).unwrap();
        fs::write(own.join("0009-new/0001.json"), r#"{ "formatVersion": 2, "other": 1 }"#).unwrap();
        fs::create_dir(own.join("something else")).unwrap();
        let shelf = read(root, 31).unwrap();
        assert_eq!((kept(&shelf), shelf.last), (vec![(1, "v1")], 9));
        assert!(own.join("0001-guitar/damaged-00000031-0002.json").exists() && own.join("0009-new/0001.json").exists());
        assert_eq!(read(root, 32).unwrap(), shelf);
    }
}
