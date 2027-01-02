//! An app on the bench, in a pretended home: clicked step by step, for who writes one and for the last look before
//! one is used.

use std::path::Path;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use droid_apps::App;
use droid_apps::bench::Bench;
use droid_apps::canvas::Canvas;
use droid_apps::files;
use droid_apps::home::{Home, Reply};
use droid_apps::look::Scale;
use droid_devices::portos::wav;

use crate::app::{Answer, Asks, OwnApp, Parts, Question};
use crate::engine::{QUICK, Wall};
use crate::homes::{HOMES, PretendHome};
use crate::page::{HEIGHT, WIDTH};

const PANEL: Scale = Scale { width: 1024, height: 576 };
/// The most time that passes in one step.
const LONGEST_MS: u64 = 3_600_000;

/// A question, whether a picture goes with it, and where its answer goes.
type Waiting = (String, bool, Sender<Answer>);

/// Questions that the trial answers itself.
#[derive(Default)]
struct Asked(Mutex<Vec<Waiting>>);

impl Asks for Asked {
    fn ask(&self, question: Question) -> Reply<Answer> {
        let (tell, hear) = channel();
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push((question.text, question.picture.is_some(), tell));
        hear
    }
}

pub struct Trial {
    bench: Bench<OwnApp>,
    source: String,
    home: Arc<PretendHome>,
    asked: Arc<Asked>,
    saved: Option<String>,
    warnings: Vec<String>,
    log: Vec<String>,
    told: usize,
    questions: usize,
    slowest: Duration,
}

impl Trial {
    /// Opens the app in one of the [`HOMES`].
    ///
    /// # Errors
    /// It does not load, or cannot be drawn.
    pub fn new(source: &str, home: u32) -> Result<Trial, String> {
        Trial::with(source, home, None)
    }

    /// [`Trial::new`] of an app that has `saved` something before.
    ///
    /// # Errors
    /// As [`Trial::new`].
    pub fn with(source: &str, home: u32, saved: Option<String>) -> Result<Trial, String> {
        let home = Arc::new(PretendHome::new(home));
        let asked = Arc::new(Asked::default());
        let app = open(source, saved.clone(), &home, &asked);
        let mut trial = Trial {
            bench: Bench::new(PANEL, app),
            source: source.to_owned(),
            home,
            asked,
            saved,
            warnings: Vec::new(),
            log: Vec::new(),
            told: 0,
            questions: 0,
            slowest: Duration::ZERO,
        };
        trial.pass(1000, "the start")?;
        Ok(trial)
    }

    /// Lets time pass, and looks at what came of it.
    fn pass(&mut self, ms: u64, after: &str) -> Result<(), String> {
        let mut left = ms;
        while left > 0 {
            let now = left.min(1000);
            self.bench.run_ms(now);
            self.look(after)?;
            left -= now;
        }
        Ok(())
    }

    fn look(&mut self, after: &str) -> Result<(), String> {
        let app = &mut self.bench.app;
        self.saved = app.changes().or(self.saved.take());
        let (warnings, slowest) = app.findings();
        if slowest > QUICK && self.slowest <= QUICK {
            self.warnings.push(format!("after {after}: a call took {} ms, and has {}", slowest.as_millis(), QUICK.as_millis()));
        }
        self.slowest = self.slowest.max(slowest);
        for warning in warnings {
            if !self.warnings.iter().any(|w| w.ends_with(&warning)) {
                self.warnings.push(format!("after {after}: {warning}"));
            }
        }
        let secs = self.bench.host.clock.now().as_secs();
        let told = self.home.told();
        self.log.extend(told.iter().skip(self.told).map(|what| format!("{secs} s: told {what}")));
        self.told = told.len();
        let asked = self.asked.0.lock().unwrap_or_else(PoisonError::into_inner);
        let new = asked.iter().skip(self.questions);
        self.log.extend(
            new.map(|(text, picture, _)| format!("{secs} s: asked{} {text}", if *picture { ", with the camera's picture:" } else { ":" })),
        );
        self.questions = asked.len();
        self.bench.app.failed().map_or(Ok(()), |why| Err(format!("after {after}: {why}")))
    }

    /// Does one step, and answers with what it is to say.
    ///
    /// # Errors
    /// The app failed, or there is no such step or button.
    pub fn step(&mut self, step: &str) -> Result<Option<String>, String> {
        let (what, with) = step.split_once(':').unwrap_or((step, ""));
        let text = || with.replace("\\n", "\n").replace("\\b", "\u{8}");
        match what {
            "click" => {
                if self.bench.place(with).is_none() {
                    return Err(format!("there is no button {with:?}, only {:?}", self.bench.names()));
                }
                self.bench.click(with);
            }
            "type" => {
                for c in text().chars() {
                    self.bench.text(c.encode_utf8(&mut [0; 4]));
                }
            }
            "wait" => {
                let ms: u64 = with.parse().ok().filter(|ms| *ms <= LONGEST_MS).ok_or("wait takes milliseconds, an hour at most")?;
                return self.pass(ms, step).map(|()| None);
            }
            "answer" if self.bench.app.asking() => self.answer(Ok(text())),
            "noanswer" if self.bench.app.asking() => self.answer(Err("this is a trial".into())),
            "answer" | "noanswer" => return Err("no question was asked".into()),
            "stop" => self.bench.input(droid_apps::Input::Stop),
            "reload" => {
                self.bench.input(droid_apps::Input::Close);
                self.bench.app = open(&self.source, self.saved.clone(), &self.home, &self.asked);
                self.bench.input(droid_apps::Input::Open);
                return self.pass(1000, step).map(|()| None);
            }
            "picture" => self.picture(with.as_ref()).map_err(|e| format!("{with}: {e}"))?,
            "sound" => files::write(with.as_ref(), &wav(&self.bench.sound())).map_err(|e| format!("{with}: {e}"))?,
            "buttons" => return Ok(Some(format!("buttons: {:?}", self.bench.names()))),
            _ => return Err(format!("there is no step {step:?}")),
        }
        self.pass(100, step)?;
        Ok(None)
    }

    fn answer(&self, answer: Answer) {
        if let Some((_, _, tell)) = self.asked.0.lock().unwrap_or_else(PoisonError::into_inner).last() {
            // It waits for no answer any more when it has been reloaded.
            let _ = tell.send(answer);
        }
    }

    /// Clicks every button that is there now once, and answers what is asked.
    ///
    /// # Errors
    /// The app failed.
    pub fn click_all(&mut self) -> Result<(), String> {
        for name in self.names() {
            // It may be gone by now.
            if self.bench.place(&name).is_some() {
                self.step(&format!("click:{name}"))?;
            }
            if self.bench.app.asking() {
                self.step("answer:A short test answer.")?;
            }
        }
        self.pass(3000, "all buttons")
    }

    /// Writes the page as a PNG file.
    ///
    /// # Errors
    /// The file cannot be written.
    pub fn picture(&self, to: &Path) -> std::io::Result<()> {
        let row = PANEL.width as usize * 4;
        let page: Vec<u8> = self.bench.picture().chunks(row).take(HEIGHT as usize).flat_map(|r| r[..WIDTH as usize * 4].to_vec()).collect();
        files::write_png(to, &page, (WIDTH, HEIGHT))
    }

    /// The names of the buttons.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.bench.app.draw(&mut Canvas::new(&mut [], 0)).into_iter().map(|(_, name)| name).collect()
    }

    /// The home that it is tried in.
    #[must_use]
    pub fn home(&self) -> &PretendHome {
        &self.home
    }

    /// What it sounded so far, 48 kHz mono.
    #[must_use]
    pub fn sound(&self) -> Vec<i16> {
        self.bench.sound()
    }

    /// What it keeps for the next time.
    #[must_use]
    pub fn saved(&self) -> Option<&str> {
        self.saved.as_deref()
    }

    /// What looks wrong so far, each once.
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// What devices were told and what was asked, each with when.
    #[must_use]
    pub fn log(&self) -> &[String] {
        &self.log
    }

    /// How long its slowest call took.
    #[must_use]
    pub fn slowest(&self) -> Duration {
        self.slowest
    }
}

fn open(source: &str, saved: Option<String>, home: &Arc<PretendHome>, asked: &Arc<Asked>) -> OwnApp {
    let parts = Parts {
        name: "the app".into(),
        source: source.to_owned(),
        saved,
        home: Arc::clone(home) as Arc<dyn Home>,
        asks: Arc::clone(asked) as _,
        wall: Arc::new(|| Wall { year: 2027, month: 1, day: 2, weekday: 6, hour: 17, minute: 45, second: 0 }),
    };
    OwnApp::new(PANEL, parts).patient()
}

/// The last look before an app is used: in every home each button is clicked, and it is opened again with what it
/// kept. An app that is changed also has to open with what it has `saved` so far. Answers with what looks wrong, which does not keep it from being used.
///
/// # Errors
/// Why it cannot be used.
pub fn try_out(source: &str, saved: Option<&str>) -> Result<Vec<String>, String> {
    let mut warnings = Vec::new();
    if let Some(saved) = saved {
        Trial::with(source, HOMES[0], Some(saved.to_owned())).map_err(|why| format!("with what the app before it saved, {why}"))?;
    }
    for home in HOMES {
        let run = || {
            let mut trial = Trial::new(source, home)?;
            trial.click_all()?;
            trial.step("stop")?;
            trial.step("reload")?;
            Ok(trial.warnings)
        };
        let found: Vec<String> = run().map_err(|why: String| format!("in home {home}, {why}"))?;
        warnings.extend(found.into_iter().map(|w| format!("in home {home}, {w}")));
    }
    Ok(warnings)
}
