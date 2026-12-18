//! W21's queue and its pace (plan §9.4), with no thread and no clock of its own: the sender asks
//! it, at the times it reads, what to send now and how long it may wait.
//!
//! - At most [`QUEUE`] events wait; one more is dropped.
//! - Nothing goes while a session runs ([`Pace::hold`]).
//! - At most one request per [`Pace::interval`], of at most [`BATCH`] events, all for one
//!   `client_id`: the stored one, or a ping's fresh one (a ping goes alone).
//! - A failed request is tried once more, at the next turn; failed again, it is dropped.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::event::Event;

/// The most events that wait.
pub const QUEUE: usize = 64;
/// The most events in one request (the Measurement Protocol's limit).
pub const BATCH: usize = 25;
/// The least time between two requests.
pub const INTERVAL: Duration = Duration::from_secs(60);
/// How many times a request is sent at most: once, and once more if that failed.
pub const ATTEMPTS: u8 = 2;

/// Who an event is sent for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Client {
    /// The stored `client_id`.
    Stored,
    /// A ping's own: made for it and never stored.
    Fresh(String),
}

/// A request: its events, who for, and how many times it has been sent.
#[derive(Debug, Clone, PartialEq)]
pub struct Batch {
    pub client: Client,
    pub events: Vec<Event>,
    pub attempts: u8,
}

/// The queue and the pace.
#[derive(Debug)]
pub struct Pace {
    queue: VecDeque<(Client, Event)>,
    /// A failed request waiting for its second try.
    retry: Option<Batch>,
    interval: Duration,
    last: Option<Instant>,
    held: bool,
    dropped: u64,
}

impl Pace {
    #[must_use]
    pub fn new(interval: Duration) -> Self {
        Self { queue: VecDeque::new(), retry: None, interval, last: None, held: false, dropped: 0 }
    }

    /// Queues `event` for `client`; false (and dropped) when [`QUEUE`] events already wait.
    pub fn push(&mut self, client: Client, event: Event) -> bool {
        if self.queue.len() >= QUEUE {
            self.dropped += 1;
            return false;
        }
        self.queue.push_back((client, event));
        true
    }

    /// While held (a session runs), nothing is sent.
    pub fn hold(&mut self, held: bool) {
        self.held = held;
    }

    /// Events waiting, the retry included.
    #[must_use]
    pub fn waiting(&self) -> usize {
        self.queue.len() + self.retry.as_ref().map_or(0, |b| b.events.len())
    }

    /// Events dropped because the queue was full.
    #[must_use]
    pub const fn dropped(&self) -> u64 {
        self.dropped
    }

    /// The request to send at `now`, if one is due; the caller says how it went with
    /// [`Self::sent`].
    pub fn due(&mut self, now: Instant) -> Option<Batch> {
        if self.held || self.last.is_some_and(|t| now < t + self.interval) {
            return None;
        }
        self.next_batch()
    }

    /// How long the sender may wait at `now` before something could be due: `None` for as long
    /// as nothing comes in.
    #[must_use]
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        if self.held || self.waiting() == 0 {
            return None;
        }
        Some(self.last.map_or(Duration::ZERO, |t| (t + self.interval).saturating_duration_since(now)))
    }

    /// The one request at exit: due whatever the pace or the hold says. A request given up or
    /// failed goes in it, with what waits for the same `client_id` behind it, up to [`BATCH`].
    /// Anything else still waiting is dropped with the worker: more events than fit, or a ping,
    /// which always goes alone (plan §9.4 allows one request at exit).
    pub fn last_batch(&mut self) -> Option<Batch> {
        let mut batch = self.next_batch()?;
        if batch.client == Client::Stored {
            while batch.events.len() < BATCH && self.queue.front().is_some_and(|(c, _)| *c == Client::Stored) {
                batch.events.extend(self.queue.pop_front().map(|(_, e)| e));
            }
        }
        Some(batch)
    }

    /// How `batch`, sent at `now`, went: a failure is kept for one more try, then dropped.
    pub fn sent(&mut self, now: Instant, mut batch: Batch, ok: bool) {
        self.last = Some(now);
        batch.attempts = batch.attempts.saturating_add(1);
        if !ok && batch.attempts < ATTEMPTS {
            self.retry = Some(batch);
        }
    }

    /// Puts back a request [`Self::due`] gave that was not sent after all: it goes first next.
    pub fn restore(&mut self, batch: Batch) {
        self.retry = Some(batch);
    }

    /// Drops everything waiting (the `client_id` they were for has gone).
    pub fn clear(&mut self) {
        self.queue.clear();
        self.retry = None;
    }

    fn next_batch(&mut self) -> Option<Batch> {
        if let Some(retry) = self.retry.take() {
            return Some(retry);
        }
        let (client, first) = self.queue.pop_front()?;
        let mut events = vec![first];
        if client == Client::Stored {
            while events.len() < BATCH && self.queue.front().is_some_and(|(c, _)| *c == Client::Stored) {
                events.extend(self.queue.pop_front().map(|(_, e)| e));
            }
        }
        Some(Batch { client, events, attempts: 0 })
    }
}
