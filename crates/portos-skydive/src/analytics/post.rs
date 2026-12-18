//! Where a request goes and how: the Measurement Protocol's `POST …/mp/collect`, one JSON body
//! per request, `non_personalized_ads` on every one (plan §9.4). Google's address and the ids are
//! compiled in only with `cfg(wifedive_ga)` (`build.rs`); a test build sends only to a loopback
//! `analytics_endpoint` (the fake in `portos-testkit`), with made-up ids.

use std::time::Instant;

use serde_json::{Value, json};
use tokio::sync::Notify;

/// How a request went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Taken: a 2xx answer.
    Taken,
    /// Refused, unreachable, not done by its deadline (nothing goes once the deadline has passed,
    /// the HTTP client's making included), or given up under way because [`Stop`] said so (a call
    /// was asked for, statistics were turned off, or the worker is stopping; its connection is
    /// closed at once). It may have reached the server, so it counts as a try, and toward the
    /// minute between requests.
    Failed,
    /// Not sent: [`Stop`] said so before the request went. Nothing reached the server.
    NotSent,
}

/// What makes a request under way give up: `stopped`, looked at when `notify` wakes (and before the
/// request starts).
pub struct Stop<'a> {
    notify: &'a Notify,
    stopped: &'a (dyn Fn() -> bool + Sync),
}

impl<'a> Stop<'a> {
    #[must_use]
    pub fn new(notify: &'a Notify, stopped: &'a (dyn Fn() -> bool + Sync)) -> Self {
        Self { notify, stopped }
    }

    #[must_use]
    pub fn stopped(&self) -> bool {
        (self.stopped)()
    }

    /// Resolves once [`Self::stopped`] is true.
    async fn wait(&self) {
        loop {
            let woken = self.notify.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            if self.stopped() {
                return;
            }
            woken.await;
        }
    }
}

/// Sends one request, done by `deadline` or given up when `stop` says so.
pub trait Post: Send {
    fn post(&mut self, client_id: &str, events: &[Value], deadline: Instant, stop: &Stop<'_>) -> Outcome;
}

/// The address of the Measurement Protocol, with its ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    base: String,
    measurement_id: &'static str,
    api_secret: &'static str,
    /// A test endpoint: never through a proxy.
    test: bool,
}

/// The ids a test endpoint is sent: made up, never a real property's.
const TEST_MEASUREMENT_ID: &str = "G-TEST000000";
const TEST_API_SECRET: &str = "test-secret";

impl Destination {
    /// A test endpoint (the config has checked it names this computer), reached with no proxy.
    #[must_use]
    pub fn test(base: &str) -> Self {
        let base = base.trim_end_matches('/').to_owned();
        Self { base, measurement_id: TEST_MEASUREMENT_ID, api_secret: TEST_API_SECRET, test: true }
    }

    /// Google's, with the ids the release pipeline built in. Never in a test build (`test-util`),
    /// even with the ids set: tests never reach Google.
    #[cfg(all(wifedive_ga, not(feature = "test-util")))]
    #[must_use]
    pub fn google() -> Self {
        Self {
            base: "https://www.google-analytics.com".to_owned(),
            measurement_id: env!("WIFEDIVE_GA_MEASUREMENT_ID"),
            api_secret: env!("WIFEDIVE_GA_API_SECRET"),
            test: false,
        }
    }

    /// Whether it is a test's endpoint, on this computer, which is reached with no proxy.
    #[must_use]
    pub const fn is_test(&self) -> bool {
        self.test
    }

    /// `…/mp/collect?measurement_id=…&api_secret=…` (never logged: it holds the secret).
    fn url(&self) -> String {
        format!("{}/mp/collect?measurement_id={}&api_secret={}", self.base, self.measurement_id, self.api_secret)
    }
}

/// The request body.
#[must_use]
pub fn body(client_id: &str, events: &[Value]) -> Value {
    json!({"client_id": client_id, "non_personalized_ads": true, "events": events})
}

/// The HTTP client and its runtime, made at the first request.
pub type Made = (reqwest::Client, tokio::runtime::Runtime);
/// How [`Http`] makes them: [`client_for`] unless a test says otherwise.
pub type Init = Box<dyn FnMut() -> std::io::Result<Made> + Send>;

/// [`Post`] over HTTP: `reqwest` on a current-thread runtime of the sender's own thread, both made
/// at the first request (there, not where the worker starts: making the client loads the system's
/// certificates). Each request is done by its deadline, which also bounds the client's making: a
/// request whose deadline passed while it was made is not sent. Redirects are never followed, and
/// a test endpoint is reached without any proxy, so a test's statistics cannot leave the computer.
/// Dropping it waits for nothing (a DNS lookup still running is left to finish on its own), so it
/// may be dropped anywhere, an async task included.
pub struct Http {
    url: String,
    init: Init,
    made: Option<Made>,
    /// A test's hook between making a request and sending it.
    #[cfg(feature = "test-util")]
    before_send: Option<Box<dyn FnMut(Instant) + Send>>,
}

/// The client for `to`: no redirects; no proxy for a test endpoint, whatever its address.
///
/// # Errors
/// The runtime or the client could not be made.
pub fn client_for(to: &Destination) -> std::io::Result<Made> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let mut builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
    if to.is_test() {
        builder = builder.no_proxy();
    }
    Ok((builder.build().map_err(std::io::Error::other)?, runtime))
}

impl Http {
    /// # Errors
    /// None yet: the client and its runtime are made at the first request (which fails, and
    /// is logged, when they cannot be).
    pub fn new(to: &Destination) -> std::io::Result<Self> {
        let at = to.clone();
        Ok(Self::with_init(to, Box::new(move || client_for(&at))))
    }

    /// As [`Self::new`], making the client with `init` (a test's: one that stalls, say).
    #[must_use]
    pub fn with_init(to: &Destination, init: Init) -> Self {
        Self {
            url: to.url(),
            init,
            made: None,
            #[cfg(feature = "test-util")]
            before_send: None,
        }
    }

    /// Runs `hook` after each request is made and before it is sent (a test stalls there).
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn before_send(mut self, hook: Box<dyn FnMut(Instant) + Send>) -> Self {
        self.before_send = Some(hook);
        self
    }

    fn made(&mut self) -> Option<&Made> {
        if self.made.is_none() {
            match (self.init)() {
                Ok(made) => self.made = Some(made),
                Err(e) => tracing::debug!("usage statistics: no HTTP client: {e}"),
            }
        }
        self.made.as_ref()
    }
}

impl Drop for Http {
    fn drop(&mut self) {
        if let Some((_, runtime)) = self.made.take() {
            runtime.shutdown_background();
        }
    }
}

impl Post for Http {
    fn post(&mut self, client_id: &str, events: &[Value], deadline: Instant, stop: &Stop<'_>) -> Outcome {
        // Test workers use loopback only. Put the same absolute deadline on a clock the
        // fake server in the CLI test can read across processes.
        #[cfg(feature = "test-util")]
        let deadline_ms = {
            use std::time::SystemTime;
            let wall = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
            (wall + deadline.saturating_duration_since(Instant::now())).as_millis().to_string()
        };
        let url = self.url.clone();
        let Some((client, _)) = self.made() else { return Outcome::Failed };
        if stop.stopped() {
            return Outcome::NotSent;
        }
        let request = client.post(url).header("content-type", "application/json").body(body(client_id, events).to_string());
        #[cfg(feature = "test-util")]
        let request = request.header("x-portos-test-deadline-ms", deadline_ms);
        #[cfg(feature = "test-util")]
        if let Some(hook) = &mut self.before_send {
            hook(deadline);
        }
        let Some((_, runtime)) = &self.made else { return Outcome::Failed };
        let at = tokio::time::Instant::from_std(deadline);
        // The deadline holds the whole request, the client's making, a slow DNS lookup and a server
        // that never answers included; it is looked at last just before the request is sent. A
        // stop drops the request (and closes its connection) at once.
        let (outcome, cut) = runtime.block_on(async move {
            if Instant::now() >= deadline {
                return (Outcome::Failed, false);
            }
            tokio::select! {
                sent = tokio::time::timeout_at(at, request.send()) => match sent {
                    Ok(Ok(answer)) => (if answer.status().is_success() { Outcome::Taken } else { Outcome::Failed }, false),
                    Ok(Err(_)) => (Outcome::Failed, false),
                    Err(_) => (Outcome::Failed, true),
                },
                () = stop.wait() => (Outcome::Failed, true),
            }
        });
        if cut {
            // Its connection's task lives on the runtime, which nothing drives between requests:
            // the runtime goes, and the connection is closed now, not at the next request.
            if let Some((_, runtime)) = self.made.take() {
                runtime.shutdown_background();
            }
        }
        outcome
    }
}
