//! Who makes the agent's own apps: Codex, `OpenAI`'s coding agent, on the ChatGPT account that the agent itself runs on.
//!
//! Its program (`codex-app-server`) runs beside the droid from the first order or question on, and ends when it has had
//! nothing to do for some minutes. It gets no variable of the droid's and a folder that is emptied, and has two tools,
//! both ours: [a terminal](terminal) whose commands run walled off, and a look at a picture that a command left. What it
//! makes counts only once [`droid_own::try_out`] has passed it.
//!
//! All of it is on a thread of its own, and nothing here can hold up the droid.

mod desk;
pub mod terminal;

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use droid_apps::home::Reply;
use droid_own::{Answer, Asks, Maker, Order, Question, Site};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use self::terminal::Walls;

/// How long the builder has to come to an end with the droid.
const CLOSE: Duration = Duration::from_secs(3);

/// What the builder is made of.
#[derive(Clone)]
pub struct Workshop {
    /// The `codex-app-server` program.
    pub program: PathBuf,
    /// What keeps its commands in.
    pub walls: Walls,
    /// The system of programs that they find.
    pub root: PathBuf,
    /// An empty folder on the container's own disk, which is made and removed.
    pub work: PathBuf,
    /// The agent's ChatGPT sign-in.
    pub token: String,
    pub account: String,
    /// More settings for the program, for a test.
    pub settings: Vec<(String, String)>,
    pub limits: Limits,
}

/// How long things may take.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub build: Duration,
    pub command: Duration,
    pub question: Duration,
    /// After how long without anything to do the program ends.
    pub idle: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            build: Duration::from_mins(10),
            command: Duration::from_mins(1),
            question: Duration::from_secs(55),
            idle: Duration::from_mins(5),
        }
    }
}

enum Work {
    Make(Order, Site),
    Ask(Question, Sender<Answer>),
}

/// The builder. Its thread begins with the first thing to do.
pub struct Builder {
    workshop: Workshop,
    thread: Mutex<Option<(UnboundedSender<Work>, Receiver<()>)>>,
}

impl Builder {
    #[must_use]
    pub fn new(workshop: Workshop) -> Builder {
        Builder { workshop, thread: Mutex::new(None) }
    }

    fn give(&self, work: Work) {
        let mut thread = self.thread.lock().unwrap_or_else(PoisonError::into_inner);
        if thread.is_none() {
            let (give, todo) = unbounded_channel();
            let (ended, end) = channel();
            let workshop = self.workshop.clone();
            let run = move || {
                // It is gone when the thread is, however that ends.
                let _ended = ended;
                behind_the_droid();
                match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                    Ok(runtime) => runtime.block_on(desk::work(&workshop, todo)),
                    Err(e) => tracing::error!(error = %e, "the builder could not be started"),
                }
            };
            match std::thread::Builder::new().name("droid-builder".into()).spawn(run) {
                Ok(_) => *thread = Some((give, end)),
                Err(e) => tracing::error!(error = %e, "the builder's thread could not be started"),
            }
        }
        if let Some((give, _)) = &*thread {
            // Of work that is not taken the other end hears that it is broken off.
            let _ = give.send(work);
        }
    }
}

impl Drop for Builder {
    fn drop(&mut self) {
        if let Some((give, end)) = self.thread.get_mut().unwrap_or_else(PoisonError::into_inner).take() {
            drop(give);
            let _ = end.recv_timeout(CLOSE);
        }
    }
}

impl Asks for Builder {
    fn ask(&self, question: Question) -> Reply<Answer> {
        let (tell, hear) = channel();
        self.give(Work::Ask(question, tell));
        hear
    }
}

impl Maker for Builder {
    fn make(&self, order: Order, site: Site) {
        self.give(Work::Make(order, site));
    }
}

/// In place of the builder where there is none: the apps that are there still run.
pub struct NoBuilder;

const NONE_HERE: &str = "nothing can be built here";

impl Asks for NoBuilder {
    fn ask(&self, _: Question) -> Reply<Answer> {
        let (tell, hear) = channel();
        let _ = tell.send(Err(NONE_HERE.into()));
        hear
    }
}

impl Maker for NoBuilder {
    fn make(&self, _: Order, site: Site) {
        site.done(Err(NONE_HERE.into()));
    }
}

/// Lets the picture, the controls and the voice go first on a busy CPU. What this thread starts has its priority.
#[cfg(target_os = "linux")]
fn behind_the_droid() {
    if let Err(e) = rustix::process::setpriority_process(None, 10) {
        tracing::debug!(error = %e, "the builder runs at the droid's own priority");
    }
}

#[cfg(not(target_os = "linux"))]
fn behind_the_droid() {}
