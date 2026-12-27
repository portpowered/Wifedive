//! Plays a script on one app and writes what came of it: the tab as it looks at the end (`panel.png`),
//! all that sounded (`sound.wav`), and the moves it asked for, each with when (`moves.txt`).
//!
//! ```sh
//! cargo run -p droid-apps --example bench -- --app notes --script file --out dir
//! ```
//!
//! The apps are `macros`, `notes`, `me` and `midi`. A script has one of these on each line; `#` begins a
//! comment, and a button goes by the words on it (`click Save picture`, `click macro nod`):
//!
//! ```text
//! click BUTTON     press BUTTON     release
//! press X Y        drag X Y         (in pixels of the 1024x576 panel)
//! type TEXT        (\n is Enter)
//! wait MS
//! sing             (eight recorded words, on `midi` while SING is on and a pattern with keys plays)
//! ```

use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use droid_apps::bench::{Bench, Drawer};
use droid_apps::canvas::Point;
use droid_apps::look::Scale;
use droid_apps::macros::Macros;
use droid_apps::me::{MeApp, Profile, Running};
use droid_apps::midi::{Midi, State};
use droid_apps::notebook::Notebook;
use droid_apps::notes::NotesApp;
use droid_apps::{App, Input, files};
use droid_devices::{Bounds, portos::wav};
use droid_moves::line::Limits;
use droid_moves::{builtins, macros::Book};
use droid_sound::sing::Word;

const PANEL: Scale = Scale { width: 1024, height: 576 };
const USAGE: &str = "usage: bench --app macros|notes|me|midi --script FILE --out DIR";

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).ok_or(USAGE);
    let script = std::fs::read_to_string(arg("--script")?)?;
    let out = PathBuf::from(arg("--out")?);
    std::fs::create_dir_all(&out)?;
    match arg("--app")?.as_str() {
        "macros" => run(Macros::new(PANEL, true, book()), silent, &script, &out),
        "midi" => run(Midi::new(PANEL, book(), Ok(State::default())).with_voice(true), sing, &script, &out),
        // Its pictures are kept in the folder too.
        "notes" => run(NotesApp::new(PANEL, (Ok(Notebook::default()), out.clone())), silent, &script, &out),
        "me" => {
            let profile = Profile { name: "Rover".into(), instructions: "Be kind to the cat.".into(), ..Profile::default() };
            let running = Running { profile: profile.clone(), ..Running::default() };
            run(MeApp::new(running, Arc::new(Drawer(Mutex::new(profile)))), silent, &script, &out)
        }
        _ => Err(USAGE.into()),
    }
}

/// The macros of a camera.
fn book() -> Arc<Mutex<Book>> {
    let limits = Limits::from(&Bounds::default());
    let mut book = Book::new(builtins(&limits, true));
    book.set_limits(limits);
    book.set_pan_tilts(true);
    Arc::new(Mutex::new(book))
}

/// Whether the app sings now.
type Sing<A> = fn(&mut A) -> bool;

fn silent<A>(_: &mut A) -> bool {
    false
}

fn sing(midi: &mut Midi) -> bool {
    let file = include_bytes!("../../droid-sound/testdata/words.wav");
    let said: Vec<i16> = file[44..].as_chunks().0.iter().map(|two| i16::from_le_bytes(*two)).collect();
    // Each takes 450 ms, at half the rate of the speaker.
    let words = said.chunks(10_800).map(|word| Word::new(&word.iter().flat_map(|x| [*x; 2]).collect::<Vec<_>>()));
    let begun = midi.begin_song();
    midi.sing(words.collect());
    begun
}

fn run<A: App>(app: A, sing: Sing<A>, script: &str, out: &Path) -> Result<(), Box<dyn Error>> {
    let mut bench = Bench::new(PANEL, app);
    for (i, line) in script.lines().map(str::trim).enumerate() {
        step(&mut bench, sing, line).map_err(|why| format!("line {}: {line}: {why}", i + 1))?;
    }
    files::write_png(&out.join("panel.png"), &bench.picture(), (PANEL.width, PANEL.height))?;
    files::write(&out.join("sound.wav"), &wav(&bench.sound()))?;
    let moves: Vec<_> = bench.timed_moves().iter().map(|(at, what)| format!("{:.2} s  {what}\n", at.as_secs_f64())).collect();
    files::write(&out.join("moves.txt"), moves.concat().as_bytes())?;
    Ok(())
}

fn step<A: App>(bench: &mut Bench<A>, sing: Sing<A>, line: &str) -> Result<(), String> {
    let (what, rest) = line.split_once(' ').unwrap_or((line, ""));
    match what {
        "" => {}
        _ if what.starts_with('#') => {}
        "click" | "press" if bench.place(rest).is_some() => bench.press(rest),
        "press" => bench.input(Input::Down(point(rest).ok_or_else(|| missing(bench))?)),
        "click" => return Err(missing(bench)),
        "drag" => bench.input(Input::Drag(point(rest).ok_or("where to? X Y")?)),
        "release" => {}
        "type" => bench.text(&rest.replace("\\n", "\n")),
        "wait" => bench.run_ms(rest.parse().map_err(|_| "how many milliseconds?")?),
        "sing" if sing(&mut bench.app) => {}
        "sing" => return Err("SING is off, or no pattern with keys plays".into()),
        _ => return Err("not a step".into()),
    }
    if matches!(what, "click" | "release") {
        bench.release();
    }
    Ok(())
}

fn point(text: &str) -> Option<Point> {
    let (x, y) = text.split_once(' ')?;
    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}

fn missing<A: App>(bench: &Bench<A>) -> String {
    format!("no such button. There are: {}", bench.names().join(", "))
}
