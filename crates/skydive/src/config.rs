//! What a call needs, built with [`Config::builder`]. Nothing is written to disk unless a
//! [`Store`] is given here.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use portos_skydive_input::coords::{DisplayRect, Mapper};
use portos_skydive_input::edge::InputEpoch;
use portos_skydive_input::executor::{Config as ExecutorConfig, FixedMap};
use portos_skydive_session::edge::input::{InputStart, SinkLane};
use portos_skydive_session::edge::overlay::LabelTap;
use portos_skydive_transport::synthetic::FRAME_RATE;

use crate::audio::Samples;
use crate::call::Stop;
use crate::credentials::Credentials;
use crate::error::Error;
use crate::input::{Button, InputError, InputSink, Key, SinkAdapter};
use crate::store::Store;
use crate::surface::{Size, Surface};

/// The smallest and largest surface side the encoder takes.
const MIN_SIDE: u32 = 64;
const MAX_SIDE: u32 = 4096;
/// The frame rates a call may send at.
const MIN_FPS: u32 = 5;
const MAX_FPS: u32 = 120;

/// Makes the call's input lane: again for each attempt, when a refused history starts the call
/// again (every lane drives the same host sink).
pub(crate) type MakeInput = Box<dyn FnMut(Size) -> Result<Box<dyn InputStart>, Error> + Send>;
/// Sees each access unit sent to the model, and whether it is a keyframe.
pub(crate) type SentTap = Box<dyn FnMut(&[u8], bool) + Send>;

/// A call's configuration.
pub struct Config {
    pub(crate) surface: Surface,
    pub(crate) input: MakeInput,
    pub(crate) instructions: Option<String>,
    pub(crate) credentials: Credentials,
    pub(crate) endpoint: Option<String>,
    pub(crate) address: Option<IpAddr>,
    pub(crate) connect_timeout: Option<Duration>,
    pub(crate) stop: Option<Stop>,
    pub(crate) sent: Option<SentTap>,
    pub(crate) labels: Option<LabelTap>,
    pub(crate) store: Option<Store>,
    pub(crate) audio: Option<Samples>,
    pub(crate) effort: Option<Effort>,
    pub(crate) frame_rate: u32,
}

/// How hard the model thinks before it acts: the server's `reasoning_effort`. Less thinking
/// answers sooner. Without one the call asks for what the recorded app asks for, [`Effort::Xhigh`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effort {
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
}

impl Effort {
    pub const ALL: [Effort; 5] = [Effort::Minimal, Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh];

    /// The name the server is sent.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Effort::Minimal => "minimal",
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::Xhigh => "xhigh",
        }
    }

    /// The effort named `name` (as [`Effort::as_str`] gives it).
    #[must_use]
    pub fn named(name: &str) -> Option<Effort> {
        Effort::ALL.into_iter().find(|e| e.as_str() == name)
    }
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("surface", &self.surface.size())
            .field("instructions", &self.instructions.as_ref().map(String::len))
            .field("credentials", &self.credentials)
            .field("address", &self.address)
            .field("store", &self.store.is_some())
            .field("audio_in", &self.audio.is_some())
            .field("effort", &self.effort)
            .field("frame_rate", &self.frame_rate)
            .finish_non_exhaustive()
    }
}

impl Config {
    #[must_use]
    pub fn builder() -> ConfigBuilder {
        ConfigBuilder::default()
    }
}

/// Builds a [`Config`]. A surface and an input sink are required.
#[derive(Default)]
pub struct ConfigBuilder {
    surface: Option<Surface>,
    input: Option<MakeInput>,
    instructions: Option<String>,
    credentials: Option<Credentials>,
    endpoint: Option<String>,
    address: Option<IpAddr>,
    connect_timeout: Option<Duration>,
    stop: Option<Stop>,
    sent: Option<SentTap>,
    labels: Option<LabelTap>,
    store: Option<Store>,
    audio: Option<Samples>,
    effort: Option<Effort>,
    frame_rate: Option<u32>,
}

impl ConfigBuilder {
    /// Sends the pictures at `fps` frames a second, 5 to 120, in place of 30: for measuring how
    /// the frame rate changes the model's reaction. More frames cost more upload.
    #[must_use]
    pub fn frame_rate(mut self, fps: u32) -> Self {
        self.frame_rate = Some(fps);
        self
    }

    /// How hard the model thinks before it acts (see [`Effort`]).
    #[must_use]
    pub fn effort(mut self, effort: Effort) -> Self {
        self.effort = Some(effort);
        self
    }

    /// Sees each H.264 access unit sent to the model (Annex B, STIME SEI first) and whether it
    /// is a keyframe: to record what the model saw. Runs on the video lane: return quickly.
    #[must_use]
    pub fn on_sent(mut self, tap: impl FnMut(&[u8], bool) + Send + 'static) -> Self {
        self.sent = Some(Box::new(tap));
        self
    }

    /// Is told the text of each label the model draws on the picture (its `text1` ink), once per
    /// label and not while it is still being written, nor when it lies outside the picture. Nothing
    /// else shows a label: a host can read it out. Runs on a drawing thread: return quickly.
    #[must_use]
    pub fn on_label(mut self, tap: impl FnMut(&str) + Send + 'static) -> Self {
        self.labels = Some(Box::new(tap));
        self
    }

    /// The picture the model sees (see [`crate::surface`]).
    #[must_use]
    pub fn surface(mut self, surface: Surface) -> Self {
        self.surface = Some(surface);
        self
    }

    /// Where the model's input goes.
    #[must_use]
    pub fn input(mut self, sink: impl InputSink) -> Self {
        let sink = Shared(Arc::new(Mutex::new(sink)));
        self.input = Some(Box::new(move |size: Size| {
            let rect = DisplayRect::new(0, 0, size.width, size.height, 96);
            let mapper = Mapper::new(rect).ok_or_else(|| Error::config("the surface cannot be mapped"))?;
            let lane = SinkLane {
                sink: SinkAdapter::new(sink.clone(), size.width, size.height),
                maps: Arc::new(FixedMap(mapper)),
                epoch: InputEpoch::new(),
                config: ExecutorConfig::default(),
            };
            Ok(Box::new(lane) as Box<dyn InputStart>)
        }));
        self
    }

    /// What the model is asked to do: sent as the call's first message.
    #[must_use]
    pub fn instructions(mut self, text: impl Into<String>) -> Self {
        self.instructions = Some(text.into());
        self
    }

    /// Whose account the call runs on (default: Codex's sign-in).
    #[must_use]
    pub fn credentials(mut self, credentials: Credentials) -> Self {
        self.credentials = Some(credentials);
        self
    }

    /// Another server's address, for a test server. Real credentials are refused anywhere but the
    /// real server.
    #[must_use]
    pub fn endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = Some(endpoint.into());
        self
    }

    /// Offer only the loopback address (a test server on this machine).
    #[must_use]
    pub fn loopback(self) -> Self {
        self.address(Ipv4Addr::LOCALHOST.into())
    }

    /// Offer this one of the machine's addresses. Default: the one of the interface with the
    /// default route.
    #[must_use]
    pub fn address(mut self, address: IpAddr) -> Self {
        self.address = Some(address);
        self
    }

    /// Keeps the agent's tasks, notes and conversation in `store` (see [`crate::store`]): the call
    /// continues what the store holds and saves what the agent writes. Default: memory only,
    /// nothing written.
    #[must_use]
    pub fn store(mut self, store: Store) -> Self {
        self.store = Some(store);
        self
    }

    /// How long connecting may take before the call fails.
    #[must_use]
    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = Some(timeout);
        self
    }

    /// Stops waiting for the connection to open as soon as `stop` is set: [`start`](crate::start)
    /// then fails with `Ended` instead of waiting out [`connect_timeout`](Self::connect_timeout).
    /// The offer's request to the server is not cut short; it keeps its own timeout.
    /// [`run`](crate::run) uses its own stop here when none is given.
    #[must_use]
    pub fn stop(mut self, stop: Stop) -> Self {
        self.stop = Some(stop);
        self
    }

    /// What the model hears: the samples the host pushes into the [`AudioIn`](crate::AudioIn)
    /// paired with `samples` ([`audio_in`](crate::audio_in)). Without it the model hears nothing.
    /// The model has no voice either way.
    #[must_use]
    pub fn audio_in(mut self, samples: Samples) -> Self {
        self.audio = Some(samples);
        self
    }

    /// The configuration.
    ///
    /// # Errors
    /// `InvalidConfig` without a surface or an input sink, or with a surface the encoder cannot
    /// take (each side even, 64 to 4096).
    pub fn build(self) -> Result<Config, Error> {
        let surface = self.surface.ok_or_else(|| Error::config("a call needs a surface"))?;
        let input = self.input.ok_or_else(|| Error::config("a call needs an input sink"))?;
        let Size { width, height } = surface.size();
        for side in [width, height] {
            if !(MIN_SIDE..=MAX_SIDE).contains(&side) || side % 2 != 0 {
                return Err(Error::config(format!("a surface side must be even and {MIN_SIDE} to {MAX_SIDE} pixels, not {side}")));
            }
        }
        let frame_rate = self.frame_rate.unwrap_or(FRAME_RATE);
        if !(MIN_FPS..=MAX_FPS).contains(&frame_rate) {
            return Err(Error::config(format!("a frame rate must be {MIN_FPS} to {MAX_FPS} frames a second, not {frame_rate}")));
        }
        Ok(Config {
            surface,
            input,
            instructions: self.instructions,
            credentials: self.credentials.unwrap_or(Credentials::Codex),
            endpoint: self.endpoint,
            address: self.address,
            connect_timeout: self.connect_timeout,
            stop: self.stop,
            sent: self.sent,
            labels: self.labels,
            store: self.store,
            audio: self.audio,
            effort: self.effort,
            frame_rate,
        })
    }
}

/// The host's sink, shared by the input lanes of a call's attempts (one at a time).
struct Shared<S>(Arc<Mutex<S>>);

impl<S> Clone for Shared<S> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<S> Shared<S> {
    fn with<T>(&self, f: impl FnOnce(&mut S) -> T) -> T {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl<S: InputSink> InputSink for Shared<S> {
    fn pointer(&mut self, x: u32, y: u32) -> Result<(), InputError> {
        self.with(|s| s.pointer(x, y))
    }
    fn button(&mut self, button: Button, down: bool) -> Result<(), InputError> {
        self.with(|s| s.button(button, down))
    }
    fn wheel(&mut self, dx: i32, dy: i32) -> Result<(), InputError> {
        self.with(|s| s.wheel(dx, dy))
    }
    fn key(&mut self, key: Key, down: bool) -> Result<(), InputError> {
        self.with(|s| s.key(key, down))
    }
    fn text(&mut self, text: &str) -> Result<(), InputError> {
        self.with(|s| s.text(text))
    }
    fn acknowledged(&self) -> u64 {
        self.with(|s| s.acknowledged())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;
    use crate::input::{Button, InputError, Key};
    use crate::surface::surface;

    struct Nothing;
    impl InputSink for Nothing {
        fn pointer(&mut self, _: u32, _: u32) -> Result<(), InputError> {
            Ok(())
        }
        fn button(&mut self, _: Button, _: bool) -> Result<(), InputError> {
            Ok(())
        }
        fn wheel(&mut self, _: i32, _: i32) -> Result<(), InputError> {
            Ok(())
        }
        fn key(&mut self, _: Key, _: bool) -> Result<(), InputError> {
            Ok(())
        }
        fn text(&mut self, _: &str) -> Result<(), InputError> {
            Ok(())
        }
    }

    #[test]
    fn a_surface_and_an_input_are_required() {
        assert_eq!(Config::builder().build().map(drop).map_err(|e| e.kind), Err(ErrorKind::InvalidConfig));
        let (s, _) = surface(Size::new(640, 360));
        assert_eq!(Config::builder().surface(s).build().map(drop).map_err(|e| e.kind), Err(ErrorKind::InvalidConfig));
    }

    #[test]
    fn an_odd_or_tiny_surface_is_refused() {
        for size in [Size::new(641, 360), Size::new(32, 32), Size::new(8192, 64)] {
            let (s, _) = surface(size);
            let e = Config::builder().surface(s).input(Nothing).build().map(drop).map_err(|e| e.kind);
            assert_eq!(e, Err(ErrorKind::InvalidConfig), "{size:?}");
        }
        let (s, _) = surface(Size::new(640, 360));
        assert!(Config::builder().surface(s).input(Nothing).build().is_ok());
    }
}
