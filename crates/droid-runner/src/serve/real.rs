//! A run against the real things its environment names: Port OS, the device behind an endpoint and
//! the model's service.

use std::net::{IpAddr, SocketAddr, ToSocketAddrs as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use droid_devices::portos::EndpointMessenger;
use droid_devices::{OpenPath, PortOsDriver};
use droid_model::{Credentials, GptLiveModel, Model, SkydiveAccess, SkydiveModel, Stop, VoiceModel};
use portos_cloud::agent_runs::{ControlPlane, Exit, ExitReason, HttpControlPlane, Report, RunStatus};
use portos_cloud::controller::BlockingController;
use portos_config::model::DeviceClientSection;
use portos_voice::grok;
use skydive_rtc::{PacketPath, UdpPath};

use super::env::{GPT_LIVE, GROK_AGENT, GROK_VOICE, GrokAuth, GrokSettings, RunEnv};
use super::journal::Journal;
use super::outside::PortOsHome;
use super::pocket::PocketVoice;
use super::records::Records;
use super::speech::Voice;
use super::talking::ThroughPortOs;
use super::time::RunTime;
use super::{Deps, serve};
use crate::controls::SystemClock;

/// How long a STUN server has to say what this network's public address is.
const STUN_WAIT: Duration = Duration::from_secs(2);

/// What the command line adds to the environment.
#[derive(Clone)]
pub struct Options {
    /// Servers that say what this container's public address is (`host:port`).
    pub stun: Vec<String>,
    /// An empty folder the run may write in while it lasts.
    pub work: PathBuf,
    /// Where the run's log and trace go.
    pub records: Records,
}

/// Runs what `env` describes until something ends it. A run that cannot be set up says so in its
/// only report.
#[must_use]
pub fn run(env: &RunEnv, options: Options, stop: Stop) -> Exit {
    let failed = |message: String| Exit { reason: ExitReason::InternalError, message };
    let control = match HttpControlPlane::new(&env.api_url, &env.run_id, env.report_token.clone()) {
        Ok(control) => Arc::new(control),
        Err(e) => return failed(format!("Port OS cannot be called: {e}")),
    };
    let records = options.records.clone();
    match deps(env, options, stop, Arc::clone(&control) as Arc<dyn ControlPlane>) {
        Ok(deps) => serve(env, deps),
        Err(why) => {
            let exit = failed(why);
            match control.report(&Report { status: RunStatus::Exited, exit: Some(exit.clone()) }) {
                // The run is this container's, and so is the folder.
                Ok(_) => records.begin(super::PANEL),
                Err(e) => tracing::warn!(error = %e, "the only report was not taken"),
            }
            exit
        }
    }
}

fn deps(env: &RunEnv, options: Options, stop: Stop, control: Arc<dyn ControlPlane>) -> Result<Deps, String> {
    let time = RunTime::new(Arc::new(SystemClock::default()));
    let journal = Journal::new(&env.session, env.run_number, time.clone());
    // The token is never refreshed, so the token service is never called.
    let service = DeviceClientSection { api_url: env.api_url.clone(), auth_url: env.api_url.clone(), ..DeviceClientSection::default() };
    let controller = || {
        BlockingController::from_access_token(env.portos_token.clone(), &service)
            .map_err(|e| format!("The device cannot be reached through Port OS: {e}"))
    };
    let home = Arc::new(PortOsHome::new(controller()?, &env.session, &env.endpoint_id));
    let messenger = Arc::new(EndpointMessenger::new(controller()?, env.endpoint_id.clone(), None));
    let driver = PortOsDriver::new(messenger, journal.commands(), media_path(options.stun.clone(), env.loopback));
    let driver = if env.allow_talkback { driver.with_fixed_speaker() } else { driver };
    let driver = if env.grok.is_some() {
        let clock = time.clone();
        let deadline = clock.at(env.session_expires_at.min(env.run_expires_at));
        driver.with_media_lease(move || deadline.saturating_sub(clock.now()))
    } else {
        driver
    };
    let voice = voice(env, &options.work);
    let model = model(env, options.stun, &control)?;
    Ok(Deps { control, model, driver: Arc::new(driver), home, voice, journal, time, stop, work: options.work, records: options.records })
}

/// The droid's voice. One that cannot be used is no reason not to run.
fn voice(env: &RunEnv, work: &Path) -> Option<Arc<dyn Voice>> {
    if matches!(env.model_runtime.as_str(), GPT_LIVE | GROK_VOICE | GROK_AGENT) {
        // It has its own.
        return None;
    }
    match PocketVoice::new(env.voice_folder.clone()?, work) {
        Ok(voice) => Some(Arc::new(voice)),
        Err(why) => {
            tracing::warn!(why, "the droid has no voice in this run");
            None
        }
    }
}

fn model(env: &RunEnv, stun: Vec<String>, control: &Arc<dyn ControlPlane>) -> Result<Arc<dyn Model>, String> {
    if env.model_runtime == GPT_LIVE {
        let place = Arc::new(ThroughPortOs(Arc::clone(control)));
        return Ok(Arc::new(GptLiveModel::new(media_path(stun, env.loopback), place)));
    }
    if matches!(env.model_runtime.as_str(), GROK_VOICE | GROK_AGENT) {
        let settings = env.grok.clone().ok_or("Grok Voice has no credentials")?;
        if settings.agent.is_some() != (env.model_runtime == GROK_AGENT) || env.loopback.is_some() {
            return Err("Inconsistent Grok runtime settings".into());
        }
        return Ok(match settings.auth.clone() {
            GrokAuth::ApiKey(key) => grok_model(settings, move |config| grok::Grok::new(key.clone(), config)),
            GrokAuth::Account(private) => grok_model(settings, move |config| grok::profile::AccountVoice::new(private.clone(), config)),
        });
    }
    let access = if let Some(address) = env.loopback {
        SkydiveAccess::Loopback { endpoint: env.model_url.clone(), address }
    } else {
        SkydiveAccess::ChatGpt {
            credentials: Credentials::tokens(env.chatgpt_token.clone(), env.chatgpt_account.clone()),
            endpoint: Some(env.model_url.clone()),
        }
    };
    let model = SkydiveModel::new(access);
    if env.model_runtime == model.runtime() {
        Ok(Arc::new(model))
    } else {
        Err(format!("This runner does not know the model {}", env.model_runtime))
    }
}

/// Both transports use the same explicit credential. A new Responses conversation per
/// delegation keeps earlier pictures and interrupted tasks out of later requests.
fn grok_model<P: portos_voice::Provider>(
    settings: GrokSettings,
    provider: impl Fn(grok::Config) -> P + Send + Sync + 'static,
) -> Arc<dyn Model> {
    let GrokSettings { auth, config, agent } = settings;
    let runtime = if agent.is_some() { GROK_AGENT } else { GROK_VOICE };
    let voice = VoiceModel::new(runtime, move |instructions, tools| {
        provider(grok::Config { instructions: Some(instructions), tools, ..config.clone() })
    });
    let Some(model) = agent else { return Arc::new(voice) };
    let source = match auth {
        GrokAuth::ApiKey(key) => grok::agent::Source::Key(key),
        GrokAuth::Account(dir) => grok::agent::Source::Account(dir),
    };
    let config = grok::agent::Config { model, instructions: super::agent::INSTRUCTIONS.into(), ..Default::default() };
    Arc::new(voice.with_agent(move |task, mut tools| {
        let (source, config) = (source.clone(), config.clone());
        async move { grok::agent::run(source, config, task, &mut tools).await }
    }))
}

/// The path of the media of a camera, or of a model that talks: straight to its service over UDP, from this
/// network's public address.
fn media_path(stun: Vec<String>, loopback: Option<IpAddr>) -> OpenPath {
    Box::new(move || {
        if let Some(address) = loopback {
            return UdpPath::bind(address).map(|p| Box::new(p) as Box<dyn PacketPath>);
        }
        let host = skydive_rtc::stun::default_route_addr().ok_or_else(|| std::io::Error::other("no network route"))?;
        let servers: Vec<SocketAddr> = stun
            .iter()
            .filter_map(|s| s.to_socket_addrs().inspect_err(|e| tracing::warn!(error = %e, "a STUN server cannot be used")).ok())
            .flatten()
            .filter(SocketAddr::is_ipv4)
            .collect();
        let path = UdpPath::bind_with_stun(host, &servers, STUN_WAIT)?;
        if path.reflexive_addr().is_none() {
            tracing::warn!("no STUN answer; the camera, or the model, may not reach this container");
        }
        Ok(Box::new(path) as Box<dyn PacketPath>)
    })
}
