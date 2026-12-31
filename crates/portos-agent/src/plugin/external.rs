//! Bridge text-only and GPT Live calls to the same delegate Grok Voice uses.
//! The actor owns this conversation for exactly one session.
use super::{AbortOnDrop, Actor, Arc, Context, Done, Origin, Paths, Settings, Voice, mpsc, stream};
use crate::codex::{AgentAnswer, Respond};
use crate::delegate::Grok;
use crate::plugin::stream::delegation::Presentation;
use portos_voice::Error;
use std::path::PathBuf;
use tokio::sync::Mutex;

pub(super) type Factory = Arc<dyn Fn(Option<Presentation>) -> Respond + Send + Sync>;

pub(super) fn factory(settings: &Settings, paths: &Paths, ctx: Option<Context>, private: Option<PathBuf>) -> Option<Factory> {
    if !settings.grok_agent() {
        return None;
    }
    let (portos, home, settings) = (paths.portos.clone(), paths.portos_home.clone(), settings.clone());
    Some(Arc::new(move |avatar| {
        let mut settings = settings.clone();
        // Text from another agent never authorizes an action on this computer.
        if avatar.is_none() {
            settings.grok_local_tools = false;
            settings.grok_web_search = false;
            settings.grok_x_search = false;
        }
        let (portos, home, ctx, private) = (portos.clone(), home.clone(), ctx.clone(), private.clone());
        let open = Arc::new(tokio::sync::OnceCell::new());
        let start = Arc::new(move || {
            let (settings, portos, home) = (settings.clone(), portos.clone(), home.clone());
            let (ctx, private, avatar) = (ctx.clone(), private.clone(), avatar.clone());
            async move {
                let source = stream::source(&settings, ctx.as_ref(), private).await?;
                let mut agent = Grok::new(source, &settings, portos, home)?;
                if let Some(view) = avatar {
                    agent = agent.with_avatar(view.camera, view.gestures, view.surfaces);
                    if settings.voice == Voice::Live {
                        agent.enable_hangup();
                    }
                }
                Ok::<_, Error>(Mutex::new(agent))
            }
        });
        Arc::new(move |task, requested| {
            let (open, start) = (open.clone(), start.clone());
            Box::pin(async move {
                let agent = open.get_or_try_init(|| start()).await.map_err(stream::failure)?;
                let mut agent = agent.lock().await;
                let text = agent.task_requested(task, requested).await.map_err(stream::failure)?;
                Ok(AgentAnswer { text, hang_up: agent.take_hangup() })
            })
        })
    }))
}

impl Actor {
    pub(super) fn presentation(&self) -> Option<Presentation> {
        matches!(self.machine.origin(), Some(Origin::User | Origin::Wake)).then(|| Presentation {
            camera: self.settings.sees().then(|| self.avatar.camera()),
            gestures: self.avatar.gestures(),
            surfaces: self.avatar.surfaces(),
            brain: self.brain.clone(),
        })
    }

    pub(super) fn delegate(&mut self) -> Option<Respond> {
        let make = self.external.as_ref()?;
        if self.conversation.is_none() {
            let mut view = self.presentation();
            // Grok Voice owns its own delegate inside the stream. A
            // separate text conversation never has a camera feed.
            if self.stream.is_some()
                && let Some(view) = &mut view
            {
                view.camera = None;
            }
            self.conversation = Some(make(view));
        }
        self.conversation.clone()
    }

    pub(super) fn external_turn(&mut self, agent: Respond, session: String, text: String, done: mpsc::Sender<Done>) {
        let requested = std::time::Instant::now();
        self.external_job = Some(AbortOnDrop(tokio::spawn(async move {
            let result = agent(text, requested).await.map(|answer| answer.text);
            let _ = done.send(Done::Turn { session, result }).await;
        })));
    }
}
