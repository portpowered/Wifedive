//! Performs a checked list of actions, and everything that can end it early:
//! `stop-actions`, the end of the session, the person's own mouse or
//! keyboard, a window that moved, and a backend that refuses or fails.
//!
//! A backend performs one [`Input`] at once. Timing lives here: between two
//! inputs, and during every hold, move and pause, the list looks for a reason
//! to stop. Whatever ends it, what it holds down is let go, unless the list
//! ran to its end and asked to keep it (`keepHeldMs`).

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use portos_jsonrpc::{RpcError, error_codes};
use serde_json::{Value, json};
use tokio::sync::{OwnedMutexGuard, oneshot, watch};

use crate::actions::{self, Action, Key, Modifier, MouseButton, PRESS_GAP_MS};
use crate::backend::{BackendErrorKind, BackendResult, ComputerBackend, Input, NativeObservation, Point, ValidatedAction, WindowRef};
use crate::{
    Binding, Core, DEFAULT_SETTLE_MS, Entry, MAX_OBSERVATIONS_PER_SESSION, MAX_SETTLE_MS, SETTLE_STEP, Session, Signal, Takeover,
    backend_error, encode, fail, lock, stale, str_field, window_json,
};

/// How often a pause looks for the person's input. A stop wakes it at once.
const LOOK: Duration = Duration::from_millis(40);
/// The time between two steps of a timed move.
const MOVE_STEP: Duration = Duration::from_millis(15);
/// How long a list waits for the person to be still before it starts.
const WAIT_FOR_PERSON: Duration = Duration::from_secs(3);
/// What a list may take beyond its own durations, for the backend's work.
const OVERHEAD: Duration = Duration::from_secs(5);
/// Text goes in this many characters at a time, so a stop is quick.
const TEXT_CHUNK: usize = 8;
/// Repeated key presses likewise.
const PRESS_CHUNK: usize = 5;

/// Keys and buttons down between and during lists.
#[derive(Debug, Default)]
pub(crate) struct Held {
    session: String,
    buttons: Vec<MouseButton>,
    keys: Vec<Key>,
    /// A failed or interrupted release cannot be continued as a deliberate hold.
    release_pending: bool,
    /// Counts the lists that started, so that a timer lets go only of what
    /// its own list left down.
    lists: u64,
}

impl Held {
    fn is_empty(&self) -> bool {
        self.buttons.is_empty() && self.keys.is_empty() && !self.release_pending
    }
}

/// Why a list ended before its last action was done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Halt {
    Stale,
    UserActive,
    StopRequested,
    SessionEnded,
    PermissionDenied,
    Failed,
}

impl Halt {
    const fn name(self) -> &'static str {
        match self {
            Self::Stale => "STALE_OBSERVATION",
            Self::UserActive => "USER_ACTIVE",
            Self::StopRequested => "STOP_REQUESTED",
            Self::SessionEnded => "SESSION_ENDED",
            Self::PermissionDenied => "PERMISSION_DENIED",
            Self::Failed => "FAILED",
        }
    }
}

/// `observeAfter` and `responseFormat`, checked before any input.
struct After {
    settle: Option<Duration>,
    format: Option<String>,
}

/// One validated request, ready for the desktop writer.
struct Batch {
    id: String,
    entry: Arc<Entry>,
    list: Vec<Action>,
    keep: u64,
    after: After,
}

impl After {
    fn from_body(body: &Value) -> Result<Self, RpcError> {
        let format = response_format(body)?;
        let settle = match body.get("observeAfter") {
            None | Some(Value::Null) => None,
            Some(Value::Object(o)) => {
                if let Some(key) = o.keys().find(|k| *k != "settleMs") {
                    return Err(invalid_observe(format!("unknown observeAfter option {key:?}")));
                }
                let ms = o.get("settleMs").map_or(Some(DEFAULT_SETTLE_MS), Value::as_u64).filter(|ms| *ms <= MAX_SETTLE_MS);
                let ms = ms.ok_or_else(|| invalid_observe(format!("observeAfter.settleMs must be 0-{MAX_SETTLE_MS}")))?;
                Some(Duration::from_millis(ms))
            }
            Some(_) => return Err(invalid_observe("observeAfter must be an object, such as {}")),
        };
        Ok(Self { settle, format })
    }
}

fn response_format(body: &Value) -> Result<Option<String>, RpcError> {
    match body.get("responseFormat") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(f)) if f == "BASE64" || f == "URL" => Ok(Some(f.clone())),
        Some(other) => Err(RpcError::invalid_params(format!("unknown responseFormat {other}"))),
    }
}

fn invalid_observe(message: impl Into<String>) -> RpcError {
    fail(error_codes::INVALID_PARAMS, "OBSERVE_INVALID", message).with_data("type", json!("INVALID_PARAMS"))
}

impl<B: ComputerBackend> Core<B> {
    /// `observe`: the window it names, or else the allowed window in front,
    /// so that "what is on my screen?" is one call.
    pub(super) async fn observe(self: &Arc<Self>, body: &Value) -> Result<Value, RpcError> {
        let format = response_format(body)?;
        let (entry, mut s) = self.session(body).await?;
        let window = if body.get("windowId").is_some() {
            self.window(str_field(body, "windowId")?, &s).await?
        } else {
            let all = self.backend.all_windows().await.map_err(backend_error)?;
            all.into_iter().find(|w| s.permits(&w.app_id)).ok_or_else(|| stale("no allowed window is open"))?
        };
        entry.require_active(&s)?;
        let seen = self.backend.observe(&window.window_id).await.map_err(backend_error)?;
        entry.require_active(&s)?;
        let observation = self.bind(&mut s, seen, format.as_deref()).await?;
        entry.require_active(&s)?;
        Ok(json!({"observation": observation}))
    }

    /// Remembers what was captured, so that actions can name it.
    async fn bind(&self, s: &mut Session, seen: NativeObservation, format: Option<&str>) -> Result<Value, RpcError> {
        let window = seen.window.ok_or_else(|| RpcError::internal("backend returned no window for a window observation"))?;
        if !s.permits(&window.app_id) {
            return Err(stale("the observed window no longer belongs to an allowed app"));
        }
        let image = self.media(&seen.image, format).await?;
        s.taken += 1;
        let id = format!("o{}", s.taken);
        let ttl = self.settings.observation_ttl;
        let out = json!({
            "observationId": id,
            "window": window_json(&window),
            "image": image,
            "pixelWidth": seen.width,
            "pixelHeight": seen.height,
            "timeOfSample": encode::rfc3339(SystemTime::now()),
            "expiresAt": encode::rfc3339(SystemTime::now() + ttl),
        });
        s.observations.insert(id.clone(), Binding { window, width: seen.width, height: seen.height, taken: Instant::now() });
        s.order.push_back(id);
        while s.order.len() > MAX_OBSERVATIONS_PER_SESSION {
            if let Some(old) = s.order.pop_front() {
                s.observations.remove(&old);
            }
        }
        Ok(out)
    }

    /// The window once it has stopped changing: captured [`SETTLE_STEP`]
    /// after the input and again every step until two captures in a row
    /// are the same, or `within` has passed (then the last capture).
    async fn settled(&self, window: &str, within: Duration) -> BackendResult<NativeObservation> {
        let deadline = Instant::now() + within;
        tokio::time::sleep(SETTLE_STEP.min(within)).await;
        let mut last = self.backend.observe(window).await?;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(last);
            }
            tokio::time::sleep(SETTLE_STEP.min(left)).await;
            let next = self.backend.observe(window).await?;
            if (next.width, next.height) == (last.width, last.height) && next.image == last.image {
                return Ok(next);
            }
            last = next;
        }
    }

    /// `stop-actions`: ends the session's running list, and any that waits
    /// its turn, and answers once nothing of theirs is held.
    pub(super) async fn stop_actions(self: &Arc<Self>, body: &Value) -> Result<Value, RpcError> {
        let (id, entry) = self.entry(body)?;
        entry.signal.send_modify(|_| ());
        let _own = self.locked(&id, &entry).await?;
        self.let_go_of(&id).await?;
        Ok(json!({}))
    }

    /// With the writer locked, only a deliberate hold in this session may carry over.
    pub(super) async fn prepare_input(&self, session: &str) -> Result<(), RpcError> {
        let release = {
            let held = lock(&self.held);
            held.release_pending || held.session != session
        };
        if release {
            self.let_go().await?;
        }
        Ok(())
    }

    /// Lets go of what a session holds. Another session's list may be
    /// running; it let go of this one's when it started.
    pub(super) async fn let_go_of(self: &Arc<Self>, session: &str) -> Result<(), RpcError> {
        let holds = |h: &Held| h.session == session && !h.is_empty();
        if holds(&lock(&self.held)) {
            let writer = self.input.clone().lock_owned().await;
            if holds(&lock(&self.held)) {
                // A timeout can drop the caller, even for an explicit stop.
                // The OS release must finish before the next writer takes over.
                let core = self.clone();
                tokio::spawn(async move {
                    let _writer = writer;
                    core.let_go().await
                })
                .await
                .map_err(|_| fail(error_codes::OUTCOME_UNKNOWN, "OUTCOME_UNKNOWN", "input release did not report its outcome"))??;
            }
        }
        Ok(())
    }

    /// Lets go of everything held, with `input` locked. What a backend could
    /// not release stays on record, for the next try and for the answer.
    pub(super) async fn let_go(&self) -> Result<(), RpcError> {
        if lock(&self.held).is_empty() {
            return Ok(());
        }
        lock(&self.held).release_pending = true;
        // Even a permission refusal here can leave earlier input down.
        self.backend.release_input().await.map_err(|_| {
            fail(error_codes::OUTCOME_UNKNOWN, "OUTCOME_UNKNOWN", "could not confirm release of held keys or mouse buttons")
        })?;
        let mut held = lock(&self.held);
        held.buttons.clear();
        held.keys.clear();
        held.release_pending = false;
        Ok(())
    }

    /// Lets go, after `keep`, of what this list left down, unless another
    /// list started meanwhile.
    fn let_go_after(self: &Arc<Self>, keep: Duration) {
        let (core, list) = (Arc::downgrade(self), lock(&self.held).lists);
        tokio::spawn(async move {
            tokio::time::sleep(keep).await;
            let Some(core) = core.upgrade() else { return };
            let _writer = core.input.lock().await;
            let current = lock(&core.held).lists == list;
            if current && let Err(error) = core.let_go().await {
                eprintln!("computer use: {}", error.message);
            }
        });
    }

    /// `perform-actions`. Anything wrong with the request, or with the
    /// observation it names, is an error and nothing was sent. Once the list
    /// starts, the answer says how far it got.
    pub(super) async fn perform_actions(self: &Arc<Self>, body: &Value) -> Result<Value, RpcError> {
        let (id, entry) = self.entry(body)?;
        // From here on a stop reaches this list, also while it waits its turn.
        let stop = entry.signal.subscribe();
        let mut s = self.locked(&id, &entry).await?;
        let observation = str_field(body, "observationId")?;
        let b = s.observations.get(observation).ok_or_else(|| stale("unknown observation"))?;
        if b.taken.elapsed() > self.settings.observation_ttl {
            return Err(stale("the observation expired"));
        }
        let list = actions::parse(body, (b.width, b.height))?;
        let keep = actions::keep_held(body)?;
        let after = After::from_body(body)?;
        let window = b.window.clone();

        // Subscribe to stop and take both locks in the request's original
        // order. Until now, dropping the request cannot strand any input.
        let writer = self.input.clone().lock_owned().await;
        let batch = Batch { id, entry, list, keep, after };
        let core = self.clone();
        let (caller, cancelled) = watch::channel(());
        let (answer, response) = oneshot::channel();
        // A JSON-RPC cancellation drops the request future. Only this task
        // owns the running list, so an in-flight native operation finishes
        // before cleanup, and before another request can take its place.
        tokio::spawn(async move {
            if answer.is_closed() {
                return;
            }
            let mut run = Run {
                core: &core,
                window,
                stop,
                cancelled,
                takeover: Takeover::default(),
                session_ends: s.expires,
                deadline: Instant::now() + WAIT_FOR_PERSON + Duration::from_millis(actions::MAX_DURATION_MS) + OVERHEAD,
                pointer: None,
                sent: false,
                unknown: false,
            };
            let result = core.execute(&batch, &mut s, writer, &mut run).await;
            let holding = keep > 0 && {
                let held = lock(&core.held);
                held.session == batch.id && !held.is_empty() && !held.release_pending
            };
            let _ = answer.send(result);
            // Only hand a deliberate hold to the next list if the request
            // received its result. A stop or the hold timer can always take
            // over cleanup even when the caller isn't polling its reply.
            if holding
                && !run.claimed(keep).await
                && let Err(error) = core.let_go_of(&batch.id).await
            {
                eprintln!("computer use: {}", error.message);
            }
        });
        let result = response.await.map_err(|_| fail(error_codes::OUTCOME_UNKNOWN, "OUTCOME_UNKNOWN", "computer input was interrupted"))?;
        let _ = caller.send(());
        result
    }

    async fn execute(
        self: &Arc<Self>,
        batch: &Batch,
        s: &mut Session,
        writer: OwnedMutexGuard<()>,
        run: &mut Run<'_, B>,
    ) -> Result<Value, RpcError> {
        let Batch { id, entry, list, keep, after } = batch;
        self.prepare_input(id).await?;
        {
            let mut held = lock(&self.held);
            held.session.clone_from(id);
            held.lists += 1;
        }
        let (completed, mut halt) = run.all(list).await;
        let mut unknown = halt.is_some() && (run.sent || run.unknown);
        if halt.is_some() || *keep == 0 || run.cancelled.has_changed().is_err() {
            // A failed composite action (such as a click) can leave input
            // held only in the backend. Preserve both the prefix and the
            // original reason for a stop if cleanup also fails.
            if run.unknown {
                lock(&self.held).release_pending = true;
            }
            if self.let_go().await.is_err() {
                unknown = true;
                halt.get_or_insert(Halt::Failed);
            }
        } else if !lock(&self.held).is_empty() {
            self.let_go_after(Duration::from_millis(*keep));
        }
        drop(writer);

        let mut out = json!({
            "outcome": match halt {
                None => "COMPLETED",
                Some(_) if unknown => "UNKNOWN",
                Some(_) => "STOPPED",
            },
            "completedActions": completed,
        });
        {
            let held = lock(&self.held);
            // Another session's list may have started since.
            let own = &held.session == id;
            out["heldButtons"] = json!(if own { held.buttons.clone() } else { vec![] });
            out["heldKeys"] = json!(held.keys.iter().filter(|_| own).map(|k| &k.value).collect::<Vec<_>>());
        }
        if let Some(halt) = halt {
            out["stopReason"] = json!(halt.name());
        }
        if let Some(settle) = after.settle.filter(|_| halt != Some(Halt::SessionEnded)) {
            // Without a picture the answer still says what was done: a
            // failed capture (the window closed) must not hide that.
            if entry.require_active(s).is_ok() {
                let mut stop = run.stop.clone();
                let expires = s.expires;
                let capture = async {
                    let seen = self.settled(&run.window.window_id, settle).await.ok()?;
                    entry.require_active(s).ok()?;
                    let observation = self.bind(s, seen, after.format.as_deref()).await.ok()?;
                    entry.require_active(s).ok()?;
                    Some(observation)
                };
                let observation = tokio::select! {
                    biased;
                    _ = run.cancelled.changed() => None,
                    _ = stop.changed() => None,
                    () = tokio::time::sleep_until(expires.into()) => None,
                    observation = capture => observation,
                };
                if let Some(observation) = observation {
                    out["observation"] = observation;
                }
            }
        }
        Ok(out)
    }
}

/// One list being performed.
struct Run<'a, B> {
    core: &'a Core<B>,
    /// The window as it was observed.
    window: WindowRef,
    stop: watch::Receiver<Signal>,
    /// Closed when the caller disappears. Scoped to this list alone.
    cancelled: watch::Receiver<()>,
    takeover: Takeover,
    session_ends: Instant,
    deadline: Instant,
    /// Where this list last put the pointer.
    pointer: Option<Point>,
    /// The current action sent a press, a key, text or a scroll. Moves do
    /// not count: a move cut short did nothing to the application.
    sent: bool,
    /// The backend could not say whether an input was applied.
    unknown: bool,
}

impl<B: ComputerBackend> Run<'_, B> {
    /// Only a caller that received the reply may continue a deliberate hold.
    async fn claimed(&mut self, keep: u64) -> bool {
        tokio::select! {
            ack = self.cancelled.changed() => ack.is_ok(),
            _ = self.stop.changed() => false,
            () = tokio::time::sleep(Duration::from_millis(keep)) => false,
        }
    }

    /// How many actions were done for certain, and what ended the list early.
    async fn all(&mut self, list: &[Action]) -> (usize, Option<Halt>) {
        if let Err(halt) = self.wait_for_person().await {
            return (0, Some(halt));
        }
        for (done, action) in list.iter().enumerate() {
            self.sent = false;
            if let Err(halt) = self.one(action).await {
                return (done, Some(halt));
            }
        }
        (list.len(), None)
    }

    async fn one(&mut self, action: &Action) -> Result<(), Halt> {
        self.look().await?;
        if lock(&self.core.held).buttons.is_empty() {
            // With a button down the window may be moving with the pointer.
            let windows = self.core.backend.windows(&self.window.app_id).await.map_err(|_| Halt::Stale)?;
            let live = windows.iter().find(|w| w.window_id == self.window.window_id).ok_or(Halt::Stale)?;
            if live.epoch != self.window.epoch {
                return Err(Halt::Stale);
            }
        }
        match action {
            Action::Move { position, duration_ms } => self.move_to(*position, *duration_ms).await,
            Action::Click { position, button, count, hold_ms, modifiers } => {
                let pressed = self.press_modifiers(modifiers).await?;
                self.click(*position, *button, *count, *hold_ms).await?;
                self.release_keys(&pressed).await
            }
            Action::ButtonDown { button } => self.button_down(*button).await,
            Action::ButtonUp { button } => self.button_up(*button).await,
            Action::Drag { path, button, duration_ms, modifiers } => {
                let pressed = self.press_modifiers(modifiers).await?;
                self.drag(path, *button, duration_ms.unwrap_or_else(|| actions::natural_drag(path))).await?;
                self.release_keys(&pressed).await
            }
            Action::Scroll { position, delta_x, delta_y, modifiers } => {
                let pressed = self.press_modifiers(modifiers).await?;
                self.send(Input::Scroll { at: *position, dx: *delta_x, dy: *delta_y }).await?;
                self.pointer = position.or(self.pointer);
                self.release_keys(&pressed).await
            }
            Action::KeyPress { key, modifiers, count, hold_ms } => self.press_key(key, modifiers, *count, *hold_ms).await,
            Action::KeyDown { key } => self.key_down(key).await,
            Action::KeyUp { key } => self.release_keys(std::slice::from_ref(key)).await,
            Action::TypeText { text } => {
                let text: Vec<char> = text.replace("\r\n", "\n").chars().collect();
                for chunk in text.chunks(TEXT_CHUNK) {
                    self.send(Input::TypeText(chunk.iter().collect())).await?;
                }
                Ok(())
            }
            Action::Wait { duration_ms } => self.pause(Duration::from_millis(*duration_ms)).await,
        }
    }

    // --- What ends a list ---

    /// Whether something ended the list, other than the person.
    fn halted(&self) -> Result<(), Halt> {
        // An error means the session is gone.
        let signalled = self.stop.has_changed().unwrap_or(true);
        if self.stop.borrow().ended || Instant::now() >= self.session_ends {
            return Err(Halt::SessionEnded);
        }
        if signalled || self.cancelled.has_changed().is_err() {
            return Err(Halt::StopRequested);
        }
        if Instant::now() >= self.deadline {
            return Err(Halt::Failed);
        }
        Ok(())
    }

    /// Whether the person has been still long enough.
    async fn person_still(&mut self) -> bool {
        let idle = self.core.backend.person_idle().await;
        let now = Instant::now();
        if let Some(at) = idle.and_then(|ms| now.checked_sub(Duration::from_millis(ms))) {
            self.takeover.physical(at);
        }
        self.takeover.check(now).is_ok()
    }

    async fn look(&mut self) -> Result<(), Halt> {
        self.halted()?;
        // A stop can arrive during a native idle check, including a helper RPC.
        if self.person_still().await { self.halted() } else { Err(Halt::UserActive) }
    }

    /// Lets a person who is typing or moving the mouse finish: the key press
    /// that asked for this list may be only a moment old.
    async fn wait_for_person(&mut self) -> Result<(), Halt> {
        let until = Instant::now() + WAIT_FOR_PERSON;
        loop {
            self.halted()?;
            if self.person_still().await {
                return Ok(());
            }
            if Instant::now() >= until {
                return Err(Halt::UserActive);
            }
            self.sleep(LOOK).await;
        }
    }

    async fn sleep(&mut self, time: Duration) {
        let mut stop = self.stop.clone();
        tokio::select! {
            () = tokio::time::sleep(time) => {}
            _ = self.cancelled.changed() => {}
            _ = stop.changed() => {}
        }
    }

    async fn pause(&mut self, time: Duration) -> Result<(), Halt> {
        let until = Instant::now() + time;
        loop {
            self.look().await?;
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            self.sleep(left.min(LOOK)).await;
        }
    }

    // --- Input ---

    /// Sends one input, after a last look.
    async fn send(&mut self, input: Input) -> Result<(), Halt> {
        self.look().await?;
        let has_effect = !matches!(input, Input::MovePointer { .. });
        self.act(input).await?;
        self.sent |= has_effect;
        Ok(())
    }

    async fn act(&mut self, input: Input) -> Result<(), Halt> {
        let action = ValidatedAction { window: self.window.clone(), input };
        self.core.backend.act(action).await.map_err(|e| match e.kind {
            BackendErrorKind::NotFound => Halt::Stale,
            BackendErrorKind::Permission => Halt::PermissionDenied,
            BackendErrorKind::Unsupported => Halt::Failed,
            BackendErrorKind::Failed => {
                self.unknown = true;
                Halt::Failed
            }
        })
    }

    async fn point_at(&mut self, to: Point) -> Result<(), Halt> {
        let dragging = !lock(&self.core.held).buttons.is_empty();
        self.send(Input::MovePointer { to, dragging }).await?;
        self.pointer = Some(to);
        Ok(())
    }

    async fn move_to(&mut self, to: Point, ms: u64) -> Result<(), Halt> {
        let time = Duration::from_millis(ms);
        let Some(from) = self.pointer.filter(|_| ms > 0) else {
            // Where the pointer comes from is not known: it arrives, and the
            // list keeps the time the move was given.
            self.point_at(to).await?;
            return self.pause(time).await;
        };
        let start = Instant::now();
        loop {
            self.pause(MOVE_STEP.min(time.saturating_sub(start.elapsed()))).await?;
            let part = start.elapsed().as_secs_f64() / time.as_secs_f64();
            if part >= 1.0 {
                return self.point_at(to).await;
            }
            self.point_at(between(from, to, part)).await?;
        }
    }

    async fn click(&mut self, at: Option<Point>, button: MouseButton, count: u8, hold_ms: u64) -> Result<(), Halt> {
        if hold_ms == 0 {
            self.send(Input::Click { at, button: button.into(), count }).await?;
            self.pointer = at.or(self.pointer);
            return Ok(());
        }
        if let Some(at) = at {
            self.point_at(at).await?;
        }
        if count > 1 {
            self.send(Input::Click { at: None, button: button.into(), count: count - 1 }).await?;
        }
        self.button_down(button).await?;
        self.pause(Duration::from_millis(hold_ms)).await?;
        self.button_up(button).await
    }

    async fn drag(&mut self, path: &[Point], button: MouseButton, ms: u64) -> Result<(), Halt> {
        let Some((first, rest)) = path.split_first() else { return Ok(()) };
        self.point_at(*first).await?;
        self.button_down(button).await?;
        let length: f64 = path.windows(2).map(|p| actions::distance(p[0], p[1])).sum();
        let mut from = *first;
        for to in rest {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)] // at most `ms`, 10 s
            let share = if length > 0.0 { (ms as f64 * actions::distance(from, *to) / length) as u64 } else { 0 };
            self.move_to(*to, share).await?;
            from = *to;
        }
        self.button_up(button).await
    }

    async fn button_down(&mut self, button: MouseButton) -> Result<(), Halt> {
        if lock(&self.core.held).buttons.contains(&button) {
            return Ok(());
        }
        // On record first: a press that may have gone in must be let go.
        lock(&self.core.held).buttons.push(button);
        let pressed = self.send(Input::ButtonDown(button.into())).await;
        if pressed.is_err() && !self.unknown {
            lock(&self.core.held).buttons.retain(|b| *b != button);
        }
        pressed
    }

    async fn button_up(&mut self, button: MouseButton) -> Result<(), Halt> {
        if !lock(&self.core.held).buttons.contains(&button) {
            return Ok(());
        }
        self.act(Input::ButtonUp(button.into())).await?;
        self.sent = true;
        lock(&self.core.held).buttons.retain(|b| *b != button);
        Ok(())
    }

    async fn key_down(&mut self, key: &Key) -> Result<(), Halt> {
        if self.holds(key) {
            return Ok(());
        }
        lock(&self.core.held).keys.push(key.clone());
        let pressed = self.send(Input::KeyDown(key.name.clone())).await;
        if pressed.is_err() && !self.unknown {
            lock(&self.core.held).keys.retain(|k| k.name != key.name);
        }
        pressed
    }

    fn holds(&self, key: &Key) -> bool {
        lock(&self.core.held).keys.iter().any(|k| k.name == key.name)
    }

    /// Presses the modifiers that are not down already, and returns them.
    async fn press_modifiers(&mut self, modifiers: &[Modifier]) -> Result<Vec<Key>, Halt> {
        let mut pressed = Vec::new();
        for key in modifiers.iter().map(|m| m.key()) {
            if !self.holds(&key) {
                self.key_down(&key).await?;
                pressed.push(key);
            }
        }
        Ok(pressed)
    }

    /// Lets go of keys this session holds, the last one first.
    async fn release_keys(&mut self, keys: &[Key]) -> Result<(), Halt> {
        for key in keys.iter().rev() {
            if self.holds(key) {
                self.act(Input::KeyUp(key.name.clone())).await?;
                self.sent = true;
                lock(&self.core.held).keys.retain(|k| k.name != key.name);
            }
        }
        Ok(())
    }

    async fn press_key(&mut self, key: &Key, modifiers: &[Modifier], count: u8, hold_ms: u64) -> Result<(), Halt> {
        let mut with: Vec<Modifier> = modifiers.to_vec();
        if key.shift && !with.contains(&Modifier::Shift) {
            with.push(Modifier::Shift);
        }
        if hold_ms == 0 {
            // Modifiers that are down already stay as they are.
            let mut names: Vec<String> = with.iter().map(|m| m.key()).filter(|k| !self.holds(k)).map(|k| k.name).collect();
            names.push(key.name.clone());
            let chords = vec![names.join("+"); usize::from(count)];
            for chunk in chords.chunks(PRESS_CHUNK) {
                self.send(Input::PressKeys(chunk.to_vec())).await?;
            }
            return Ok(());
        }
        let pressed = self.press_modifiers(&with).await?;
        for n in 0..count {
            if n > 0 {
                self.pause(Duration::from_millis(PRESS_GAP_MS)).await?;
            }
            self.key_down(key).await?;
            self.pause(Duration::from_millis(hold_ms)).await?;
            self.release_keys(std::slice::from_ref(key)).await?;
        }
        self.release_keys(&pressed).await
    }
}

/// The point `part` of the way from one point to another.
fn between(from: Point, to: Point, part: f64) -> Point {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // between two u32s
    let mid = |a: u32, b: u32| (f64::from(a) + (f64::from(b) - f64::from(a)) * part).round() as u32;
    Point { x: mid(from.x, to.x), y: mid(from.y, to.y) }
}
