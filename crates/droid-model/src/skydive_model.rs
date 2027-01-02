//! Skydive behind the [`Model`] trait.

use std::io;
use std::net::IpAddr;
use std::path::Path;

use skydive::{Button, Config, Credentials, Error, ErrorKind, InputError, InputSink, Key, Store};

use crate::{CallSetup, CallState, EndKind, Ended, Model, ModelCall, ModelError};

/// How to reach Skydive.
pub enum SkydiveAccess {
    /// The real service, with a sign-in the host holds. An `endpoint` anywhere but on the real
    /// service's own host is refused when a call starts: the sign-in goes nowhere else.
    ChatGpt { credentials: Credentials, endpoint: Option<String> },
    /// A test server on this machine's loopback address, with made-up credentials. The call's media
    /// goes from `address`, one of this machine's.
    Loopback { endpoint: String, address: IpAddr },
}

/// Skydive.
pub struct SkydiveModel {
    access: SkydiveAccess,
}

impl SkydiveModel {
    #[must_use]
    pub fn new(access: SkydiveAccess) -> SkydiveModel {
        SkydiveModel { access }
    }
}

/// A boxed sink as a sink.
struct Boxed(Box<dyn InputSink>);

impl InputSink for Boxed {
    fn pointer(&mut self, x: u32, y: u32) -> Result<(), InputError> {
        self.0.pointer(x, y)
    }
    fn button(&mut self, button: Button, down: bool) -> Result<(), InputError> {
        self.0.button(button, down)
    }
    fn wheel(&mut self, dx: i32, dy: i32) -> Result<(), InputError> {
        self.0.wheel(dx, dy)
    }
    fn key(&mut self, key: Key, down: bool) -> Result<(), InputError> {
        self.0.key(key, down)
    }
    fn text(&mut self, text: &str) -> Result<(), InputError> {
        self.0.text(text)
    }
    fn acknowledged(&self) -> u64 {
        self.0.acknowledged()
    }
}

impl Model for SkydiveModel {
    fn runtime(&self) -> &'static str {
        portos_inference::runtime::SKYDIVE.id
    }

    fn start(&self, setup: CallSetup) -> Result<Box<dyn ModelCall>, ModelError> {
        let CallSetup { surface, hears, input, writes, sent, instructions, effort, memory, stop, .. } = setup;
        let stopped = stop.clone();
        let mut builder = Config::builder().surface(surface).input(Boxed(input)).instructions(instructions).stop(stop);
        builder = match &self.access {
            SkydiveAccess::ChatGpt { credentials, endpoint } => {
                let builder = builder.credentials(credentials.clone());
                match endpoint {
                    Some(url) => builder.endpoint(url),
                    None => builder,
                }
            }
            SkydiveAccess::Loopback { endpoint, address } => builder.credentials(Credentials::Fake).endpoint(endpoint).address(*address),
        };
        if let Some(effort) = effort {
            builder = builder.effort(effort);
        }
        if let Some(samples) = hears {
            builder = builder.audio_in(samples);
        }
        if let Some(writes) = writes {
            builder = builder.on_label(writes);
        }
        if let Some(sent) = sent {
            builder = builder.on_sent(sent);
        }
        if let Some(memory) = memory {
            builder = builder.store(Store::on(&memory).map_err(|e| model_error(&e))?);
        }
        let call = skydive::start(builder.build().map_err(|e| model_error(&e))?).map_err(|e| match model_error(&e) {
            // The service closed a call that had only just opened: another may last.
            ModelError::Ended if !stopped.is_stopped() => ModelError::Unavailable(e.to_string()),
            other => other,
        })?;
        Ok(Box::new(SkydiveCall(call)))
    }

    fn export(&self, memory: &Path) -> io::Result<Option<Vec<u8>>> {
        skydive::store::export(memory)
    }

    fn import(&self, memory: &Path, saved: &[u8]) -> io::Result<()> {
        skydive::store::import(memory, saved)
    }
}

struct SkydiveCall(skydive::Call);

impl ModelCall for SkydiveCall {
    fn say(&self, text: &str) -> Result<(), ModelError> {
        self.0.say(text).map_err(|e| model_error(&e))
    }

    fn state(&self) -> CallState {
        let status = self.0.status();
        CallState {
            thinking: status.thinking && !status.ended,
            actions: status.actions,
            forgot: self.0.notice().is_some(),
            speech: 0,
            ends_at: None,
            ended: status.ended.then(|| ended(status.reason.unwrap_or_else(|| "closed".into()))),
        }
    }

    fn end(self: Box<Self>) {
        let _ = self.0.end();
    }
}

/// What an end that the library calls `reason` means.
fn ended(reason: String) -> Ended {
    let why = match reason.as_str() {
        "hangup" => EndKind::HungUp,
        "server_policy" | "server" => EndKind::Refused,
        "server_idle_timeout" => EndKind::Idle,
        "server_time_limit" => EndKind::Expired,
        _ => EndKind::Lost,
    };
    Ended { why, reason }
}

fn model_error(e: &Error) -> ModelError {
    let message = e.to_string();
    let reason = e.reason.as_deref().unwrap_or_default();
    match (e.kind, reason) {
        // The server's own code, which the message quotes; without one a 429 is a busy server.
        (_, "SKYDIVE_BUSY") if message.contains("usage_limit") => ModelError::UsageLimit(message),
        // A call that was over as it opened. One that was lost can be made again.
        (ErrorKind::Transport, label) if ended(label.into()).why != EndKind::Lost => ModelError::Closed(ended(label.into())),
        (_, "SKYDIVE_NO_ACCESS" | "SKYDIVE_CLIENT_OUTDATED" | "OFFER_REJECTED" | "ENDPOINT_REFUSED") => ModelError::Refused(message),
        (ErrorKind::NotSignedIn, _) => ModelError::SignInRefused(message),
        (ErrorKind::OutcomeUnknown, _) => ModelError::OutcomeUnknown(message),
        (ErrorKind::Ended, _) | (_, "SKYDIVE_CALL_ENDED") => ModelError::Ended,
        (ErrorKind::InvalidConfig | ErrorKind::StoreInUse | ErrorKind::StoreUnwritable, _) => ModelError::Setup(message),
        (ErrorKind::Unavailable | ErrorKind::Transport | ErrorKind::Internal, _) => ModelError::Unavailable(message),
    }
}
