//! Manage the droid's Codex sign-in and startup lifecycle.

use crate::avatar::{Camera, Gestures};

use super::{
    AbortOnDrop, Actor, Arc, BrainEvent, CODEX_EXITED, CodexBrain, Deadlines, Done, Event, Login, Path, Paths, RpcError, State, Surfaces,
    Voice, code, list_voices, may_start_later, mpsc,
};

#[derive(PartialEq, Eq)]
pub(super) enum LoginCheck {
    Automatic,
    /// Check saved credentials even for a Wifedive droid that skipped setup.
    Requested,
    /// The completion notification raced ahead of the device-code reply.
    CompletedEarly,
}

impl Actor {
    /// Why the droid is degraded: Codex failing to start (while it is tried
    /// again), then the other problems.
    pub(super) fn problem(&self) -> Option<String> {
        let starting =
            self.starting.as_ref().and_then(|(attempt, why)| Some(format!("Codex is starting (attempt {attempt}): {}", why.as_ref()?)));
        let all: Vec<&str> = starting.as_deref().into_iter().chain(self.problems.iter().map(String::as_str)).collect();
        (!all.is_empty()).then(|| all.join("; "))
    }

    pub(super) fn sign_in_done(&mut self) {
        self.login_check = LoginCheck::Automatic;
        if let Some(brain) = self.brain.clone() {
            let usage = self.avatar.usage();
            let retire = self.link.is_some();
            if retire {
                self.brain = None;
            }
            self.usage_task = Some(AbortOnDrop(tokio::spawn(async move {
                usage.after_login(&brain, retire).await;
            })));
        }
        self.handle(Event::SetupDone);
    }

    fn start_usage(&mut self) {
        let usage = self.avatar.usage();
        self.usage_task = Some(AbortOnDrop(tokio::spawn(async move {
            let _ = usage.refresh().await;
        })));
    }

    pub(super) fn request_sign_in(&mut self, done: &mpsc::Sender<Done>) {
        if self.login.is_some() || self.codex_starting() || self.login_check != LoginCheck::Automatic {
            return;
        }
        self.login_check = LoginCheck::Requested;
        self.avatar.usage().signing_in();
        if self.brain.is_some() {
            self.ask_login(done);
        } else if let Some(start) = &self.start_codex {
            self.starting = Some((1, None));
            self.starter = Some(start());
            self.handle(Event::SetupNeeded("Checking ChatGPT sign-in".into()));
        }
    }

    /// Checks the account; signs in with a device code when signed out.
    pub(super) fn ask_login(&self, done: &mpsc::Sender<Done>) {
        let Some(brain) = self.brain.clone() else { return };
        let done = done.clone();
        let first_setup = self.link.is_some() && self.login_check == LoginCheck::Automatic;
        let rejected = self.login_check == LoginCheck::Requested && self.avatar.usage().rejected();
        tokio::spawn(async move {
            let r = match if first_setup { Ok(false) } else { brain.signed_in().await } {
                Ok(true) if !rejected => Ok(None),
                Err(e) => Err(e),
                _ => brain.login().await.map(Some),
            };
            let _ = done.send(Done::Signed(r)).await;
        });
    }

    /// Codex is starting, or the droid is reading whether it is signed in:
    /// a click waits for it rather than being refused.
    pub(super) fn codex_starting(&self) -> bool {
        self.starting.is_some() || (self.brain.is_some() && self.login.is_none() && matches!(self.machine.state(), State::Setup(_)))
    }

    pub(super) fn start_codex(&mut self, paths: Paths, deadlines: Deadlines, events: mpsc::Sender<BrainEvent>, done: &mpsc::Sender<Done>) {
        self.realtime_evidence = paths.codex_home.parent().map(|data| (paths.codex.clone(), data.to_owned()));
        self.data = paths.codex_home.parent().map(Path::to_owned);
        self.tray = Some(crate::tray::Tray::beside(&paths.portos, &paths.portos_home));
        if self.link.is_some() {
            self.avatar.usage().on_demand(&paths.codex, paths.sign_in_home(), deadlines);
        }
        let launch = CodexLaunch {
            paths,
            events,
            done: done.clone(),
            camera: (self.settings.sees() && !self.settings.grok_agent()).then(|| self.avatar.camera()),
            gestures: (!self.settings.grok_agent()).then(|| self.avatar.gestures()),
            surfaces: (!self.settings.grok_agent()).then(|| self.avatar.surfaces()),
            voice: self.settings.voice,
            deadlines,
            live_instructions: self.settings.live_instructions.clone(),
            direct: self.settings.direct(),
            direct_screen: self.settings.direct() && !self.settings.grok_agent() && self.settings.direct_screen,
        };
        let start = move || AbortOnDrop(tokio::spawn(launch.clone().run()));
        if self.starting.is_some() {
            self.avatar.usage().signing_in();
            self.starter = Some(start());
        } else {
            self.start_usage();
        }
        self.start_codex = Some(Box::new(start));
    }

    pub(super) fn login_completed(&mut self, success: bool, done: &mpsc::Sender<Done>) {
        let early = self.login.take().is_none();
        if success {
            // A temporary login child can send account/updated before the
            // usage handler is attached. Completion also confirms replacement.
            self.avatar.usage().account_changed();
            self.sign_in_done();
            if early {
                self.login_check = LoginCheck::CompletedEarly;
            }
        } else {
            self.ask_login(done);
        }
    }

    pub(super) fn codex_exited(&mut self, why: &str) {
        // The device-login child was retired after its last read. Its
        // expected exit must not invalidate that snapshot or restart it.
        if self.link.is_some() && self.brain.is_none() {
            return;
        }
        self.avatar.usage().disconnect();
        self.login_check = LoginCheck::Automatic;
        if self.link.is_some() {
            self.brain = None;
            self.login = None;
            self.fail(Some(CODEX_EXITED.to_owned()), "Codex stopped. Try signing in again.".into());
            return;
        }
        eprintln!("agent: codex stopped ({why}); starting it again");
        self.brain = None;
        self.call_up = false;
        self.call_connected = false;
        // DirectFailed already ended this call. Keep its warning while the
        // machine goes through setup and checks the new worker's account.
        if self.direct_warning.is_none() {
            self.fail(Some(CODEX_EXITED.to_owned()), "Codex stopped".into());
        }
        if let Some(start_codex) = &self.start_codex {
            self.starting = Some((1, Some(format!("Codex stopped: {why}"))));
            self.starter = Some(start_codex());
            self.handle(Event::SetupNeeded("Starting Codex again".into()));
        } else {
            self.problems.push(format!("Codex stopped: {why}"));
        }
    }

    pub(super) fn starting_codex(&mut self, attempt: u32, why: String) {
        if self.link.is_some() && self.starting.is_none() {
            return;
        }
        self.starting = Some((attempt, Some(why)));
        self.handle(Event::SetupNeeded(format!("Codex is starting (attempt {attempt})")));
    }

    pub(super) fn brain_started(&mut self, brain: Result<Box<CodexBrain>, RpcError>, done: &mpsc::Sender<Done>) {
        self.starting = None;
        match brain {
            Ok(brain) => {
                let brain: Arc<CodexBrain> = Arc::from(brain);
                self.brain = Some(Arc::clone(&brain));
                self.ask_login(done);
                if self.link.is_some() {
                    return;
                }
                // The voices the settings window offers, as this Codex
                // lists them; the built-in ones stand in when it cannot.
                let data = self.data.clone();
                tokio::spawn(async move {
                    if let Err(e) = list_voices(&brain, data).await {
                        eprintln!("agent: codex did not list its voices ({}); the settings offer the built-in ones", e.message);
                    }
                });
            }
            Err(e) => {
                self.login_check = LoginCheck::Automatic;
                self.avatar.usage().sign_in_failed(None);
                self.problems.push(e.message.clone());
                self.fail(code(&e), format!("Codex is not available: {}", e.message));
            }
        }
    }

    pub(super) fn sign_in_result(&mut self, result: Result<Option<Login>, RpcError>) {
        match result {
            Ok(None) => {
                self.login = None;
                self.sign_in_done();
            }
            Ok(Some(_)) if self.login_check == LoginCheck::CompletedEarly => {
                self.login_check = LoginCheck::Automatic;
            }
            Ok(Some(login)) => {
                self.login = Some(login);
                self.handle(Event::SetupNeeded("Sign in to ChatGPT".into()));
            }
            Err(e) => {
                self.login_check = LoginCheck::Automatic;
                if self.link.is_some() {
                    self.brain = None;
                }
                self.avatar.usage().sign_in_failed(self.brain.as_ref());
                self.problems.push(e.message.clone());
                self.fail(code(&e), format!("Codex sign-in failed: {}", e.message));
            }
        }
    }
}

#[derive(Clone)]
struct CodexLaunch {
    paths: Paths,
    events: mpsc::Sender<BrainEvent>,
    done: mpsc::Sender<Done>,
    camera: Option<Camera>,
    gestures: Option<Gestures>,
    surfaces: Option<Surfaces>,
    voice: Voice,
    deadlines: Deadlines,
    live_instructions: Option<String>,
    direct: bool,
    direct_screen: bool,
}

impl CodexLaunch {
    async fn run(self) {
        let mut attempt = 1;
        loop {
            eprintln!("agent: starting codex (attempt {attempt})");
            let brain = CodexBrain::start_attempt(
                &self.paths.codex,
                self.paths.sign_in_home(),
                self.events.clone(),
                self.camera.clone(),
                self.gestures.clone(),
                self.surfaces.clone(),
                self.voice.codex_call(),
                self.deadlines,
                attempt,
            )
            .await;
            match brain {
                Err(e) if may_start_later(&e) => {
                    let wait = self.deadlines.start_backoff(attempt);
                    eprintln!("agent: codex did not start (attempt {attempt}): {}; trying again in {} ms", e.message, wait.as_millis());
                    attempt += 1;
                    if self.done.send(Done::Starting { attempt, why: e.message }).await.is_err() {
                        return;
                    }
                    tokio::time::sleep(wait).await;
                }
                brain => {
                    if let Ok(brain) = &brain {
                        eprintln!("agent: codex started (attempt {attempt})");
                        brain.set_live_instructions(self.live_instructions).await;
                        brain.set_direct(self.direct, self.direct_screen).await;
                    }
                    let _ = self.done.send(Done::Brain(brain.map(Box::new))).await;
                    return;
                }
            }
        }
    }
}
