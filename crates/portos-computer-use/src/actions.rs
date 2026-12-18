//! Observation-bound actions and their validation.
use super::{
    Binding, ComputerBackend, DEFAULT_SETTLE_MS, Duration, Element, Engine, Instant, MAX_DRAG_POINTS, MAX_OBSERVATIONS_PER_SESSION,
    MAX_SCROLL, MAX_SETTLE_MS, MAX_TEXT, MAX_WAIT_MS, Map, RpcError, SETTLE_STEP, SystemTime, Value, backend_error, encode, error_codes,
    fail, json, stale, str_field,
};
use crate::backend::{BackendResult, Button, Input, NativeObservation, Point, ValidatedAction};

impl<B: ComputerBackend> Engine<B> {
    pub(super) async fn observe(&self, body: &Value) -> Result<Value, RpcError> {
        self.observe_settled(body, None).await
    }

    /// `observe`; with `settle`, of the window once it stops changing,
    /// waiting at most that long ([`Engine::settled`]).
    async fn observe_settled(&self, body: &Value, settle: Option<Duration>) -> Result<Value, RpcError> {
        let (sid, mut s) = self.session(body).await?;
        let (app, window) = Self::target(body, &s)?;
        self.live_window(&app, &window).await?;
        let include: Vec<&str> = body
            .get("include")
            .and_then(Value::as_array)
            .map_or_else(|| vec!["image", "accessibility-tree"], |a| a.iter().filter_map(Value::as_str).collect());
        let obs = match settle {
            None => self.backend.observe(&window).await,
            Some(within) => self.settled(&window, within).await,
        }
        .map_err(backend_error)?;
        let bound = obs.window.clone().ok_or_else(|| RpcError::internal("backend returned no window for a window observation"))?;
        s.taken += 1;
        let observation_id = format!("o{}", s.taken);
        let mut out = json!({
            "sessionId": sid,
            "observationId": observation_id,
            "target": {"appId": app, "windowId": window},
            "title": bound.title,
            "timeOfSample": encode::rfc3339(SystemTime::now()),
            "geometry": {"pixelWidth": obs.width, "pixelHeight": obs.height, "coordinateSpace": "capture-pixels"},
            "expiresInSeconds": self.settings.observation_ttl.as_secs(),
        });
        if include.contains(&"accessibility-tree") {
            out["elements"] = json!(
                obs.elements
                    .iter()
                    .map(|e| json!({
                        "elementId": e.element_id, "role": e.role, "name": e.name, "actions": e.actions,
                        "bounds": {"x": e.bounds.x, "y": e.bounds.y, "width": e.bounds.width, "height": e.bounds.height},
                    }))
                    .collect::<Vec<_>>()
            );
        }
        if include.contains(&"image") {
            out["image"] = self.media(&obs.image, body.get("responseFormat").and_then(Value::as_str)).await?;
        }
        s.observations.insert(
            observation_id.clone(),
            Binding { window: bound, width: obs.width, height: obs.height, elements: obs.elements, taken: Instant::now() },
        );
        s.order.push_back(observation_id);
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

    /// A bounded pause. The session is not held while waiting, so other
    /// operations and `end-session` go ahead; a session that ended or
    /// expired meanwhile is reported.
    pub(super) async fn wait(&self, body: &Value) -> Result<Value, RpcError> {
        let ms = body.get("durationMs").and_then(Value::as_u64).filter(|ms| (1..=MAX_WAIT_MS).contains(ms));
        let ms = ms.ok_or_else(|| RpcError::invalid_params(format!("durationMs must be 1-{MAX_WAIT_MS}")))?;
        let (sid, s) = self.session(body).await?;
        let waited = Duration::from_millis(ms).min(s.expires.saturating_duration_since(Instant::now()));
        drop(s);
        tokio::time::sleep(waited).await;
        self.session(body).await?;
        Ok(json!({"sessionId": sid, "waitedMs": u64::try_from(waited.as_millis()).unwrap_or(u64::MAX)}))
    }

    /// An input message; with its `observe` option, the result also has
    /// the window after the input, once it settles, as `observation` (an
    /// `observe` result), or `observationError` when that capture failed:
    /// the input was applied either way.
    pub(super) async fn act(&self, name: &str, body: &Value) -> Result<Value, RpcError> {
        let body = &self.with_target(body).await?;
        let after = observe_after(body)?;
        let mut out = self.act_now(name, body).await?;
        if let Some((observe, within)) = after {
            match self.observe_settled(&observe, Some(within)).await {
                Ok(observation) => out["observation"] = observation,
                Err(e) => out["observationError"] = serde_json::to_value(&e).unwrap_or(Value::Null),
            }
        }
        Ok(out)
    }

    /// `focus-window`: brings the target's window to the front, or, when the
    /// target names only `appId`, the application's first window. With
    /// `observe`, the result has the window once it has stopped changing, as
    /// an input's does ([`observe_after`]): an agent starts work in one step.
    pub(super) async fn focus(&self, body: &Value) -> Result<Value, RpcError> {
        let after = observe_after(body)?;
        let (sid, app, window) = {
            let (sid, s) = self.session(body).await?;
            let t = body.get("target").ok_or_else(|| RpcError::invalid_params("target is required"))?;
            let app = str_field(t, "appId")?.to_owned();
            if !s.permits(&app) {
                return Err(fail(error_codes::DENIED, "TARGET_NOT_ALLOWED", format!("{app} is not allowed in this session")));
            }
            let window = if let Some(w) = t.get("windowId").and_then(Value::as_str) {
                w.to_owned()
            } else {
                let windows = self.backend.windows(&app).await.map_err(backend_error)?;
                windows.into_iter().next().map(|w| w.window_id).ok_or_else(|| stale(&format!("{app} has no window open")))?
            };
            let _writer = self.input.lock().await;
            let live = self.live_window(&app, &window).await?;
            self.backend.focus(&live.window_id).await.map_err(backend_error)?;
            (sid, app, window)
        };
        let target = json!({"appId": app, "windowId": window});
        let mut out = json!({"sessionId": sid, "target": target, "status": "executed"});
        if let Some((mut observe, within)) = after {
            observe["target"] = target;
            match self.observe_settled(&observe, Some(within)).await {
                Ok(observation) => out["observation"] = observation,
                Err(e) => out["observationError"] = serde_json::to_value(&e).unwrap_or(Value::Null),
            }
        }
        Ok(out)
    }

    /// `observe`'s body with its `target`: the one it names, or else the
    /// allowed window in front, so that "what is on my screen?" is one call.
    /// No allowed window is [`STALE_OBSERVATION`](stale): nothing to observe.
    pub(super) async fn in_front(&self, body: &Value) -> Result<Value, RpcError> {
        if body.get("target").is_some() {
            return Ok(body.clone());
        }
        let front = {
            let (_, s) = self.session(body).await?;
            let all = self.backend.all_windows().await.map_err(backend_error)?;
            all.into_iter().find(|w| s.permits(&w.app_id)).ok_or_else(|| stale("no allowed window is open"))?
        };
        let mut body = body.clone();
        body["target"] = json!({"appId": front.app_id, "windowId": front.window_id});
        Ok(body)
    }

    /// An input's body with its `target`: the one it names, or else its
    /// observation's window, which is the only one it may act on.
    async fn with_target(&self, body: &Value) -> Result<Value, RpcError> {
        if body.get("target").is_some() || body.get("observationId").is_none() {
            return Ok(body.clone());
        }
        let (_, s) = self.session(body).await?;
        let b = s.observations.get(str_field(body, "observationId")?).ok_or_else(|| stale("unknown observation"))?;
        let mut body = body.clone();
        body["target"] = json!({"appId": b.window.app_id, "windowId": b.window.window_id});
        Ok(body)
    }

    async fn act_now(&self, name: &str, body: &Value) -> Result<Value, RpcError> {
        let (sid, s) = self.session(body).await?;
        let (app, window) = Self::target(body, &s)?;
        let obs_id = str_field(body, "observationId")?;
        let b = s.observations.get(obs_id).ok_or_else(|| stale("unknown observation"))?;
        if b.taken.elapsed() > self.settings.observation_ttl {
            return Err(stale("the observation expired"));
        }
        if b.window.window_id != window || b.window.app_id != app {
            return Err(RpcError::invalid_params("the observation is for a different target"));
        }
        let input = parse(name, body, b)?;
        let _writer = self.input.lock().await;
        // Revalidate against the live window immediately before acting.
        let live = self.live_window(&app, &window).await?;
        if live.epoch != b.window.epoch {
            return Err(stale("the window moved or changed since the observation"));
        }
        if let Err(e) = self.backend.act(ValidatedAction { window: live, input }).await {
            let _ = self.backend.release_input().await;
            return Err(backend_error(e));
        }
        Ok(json!({"sessionId": sid, "observationId": obs_id, "status": "executed"}))
    }
}

/// An input message's `observe` option, checked before any input: `true`,
/// or `{include?, responseFormat?, settleMs?}`. The `observe` message it
/// asks for after the input, and how long to let the window settle.
fn observe_after(body: &Value) -> Result<Option<(Value, Duration)>, RpcError> {
    let options = match body.get("observe") {
        None | Some(Value::Null | Value::Bool(false)) => return Ok(None),
        Some(Value::Bool(true)) => Map::new(),
        Some(Value::Object(o)) => o.clone(),
        Some(_) => return Err(invalid_observe("observe must be true or {include?, responseFormat?, settleMs?}")),
    };
    if let Some(key) = options.keys().find(|k| !["include", "responseFormat", "settleMs"].contains(&k.as_str())) {
        return Err(invalid_observe(format!("unknown observe option {key:?}")));
    }
    if let Some(include) = options.get("include")
        && !include.as_array().is_some_and(|items| items.iter().all(|v| matches!(v.as_str(), Some("image" | "accessibility-tree"))))
    {
        return Err(invalid_observe("observe.include must list image or accessibility-tree"));
    }
    let settle = match options.get("settleMs") {
        None => DEFAULT_SETTLE_MS,
        Some(v) => v
            .as_u64()
            .filter(|ms| *ms <= MAX_SETTLE_MS)
            .ok_or_else(|| invalid_observe(format!("observe.settleMs must be 0-{MAX_SETTLE_MS}")))?,
    };
    if let Some(format) = options.get("responseFormat")
        && !matches!(format.as_str(), Some("BASE64" | "URL"))
    {
        return Err(invalid_observe(format!("unknown responseFormat {format}")));
    }
    let mut observe = json!({"sessionId": body.get("sessionId"), "target": body.get("target")});
    for key in ["include", "responseFormat"] {
        if let Some(v) = options.get(key) {
            observe[key] = v.clone();
        }
    }
    Ok(Some((observe, Duration::from_millis(settle))))
}

fn invalid_observe(message: impl Into<String>) -> RpcError {
    fail(error_codes::INVALID_PARAMS, "OBSERVE_INVALID", message).with_data("type", json!("INVALID_PARAMS"))
}

fn parse(name: &str, body: &Value, b: &Binding) -> Result<Input, RpcError> {
    Ok(match name {
        "click" => click_input(body, b)?,
        "move-pointer" => {
            let Point { x, y } = point(body.get("position"), b)?;
            Input::MovePointer { x, y }
        }
        "drag" => drag_input(body, b)?,
        "scroll" => scroll_input(body, b)?,
        "perform-element-action" => {
            let el = element(body, b)?;
            let action = str_field(body, "action")?;
            if action == "set-value" {
                return Err(RpcError::invalid_params("use computer-use/set-element-value to set a value"));
            }
            if !el.actions.iter().any(|a| a == action) {
                return Err(RpcError::invalid_params(format!(
                    "element {} does not offer {action:?}; it offers {:?}",
                    el.element_id, el.actions
                )));
            }
            Input::ElementAction { element_id: el.element_id.clone(), action: action.to_owned() }
        }
        "set-element-value" => {
            let el = element(body, b)?;
            if !el.actions.iter().any(|a| a == "set-value") {
                return Err(RpcError::invalid_params(format!("element {} is not editable", el.element_id)));
            }
            let value = str_field(body, "value")?;
            if value.chars().count() > MAX_TEXT {
                return Err(RpcError::invalid_params(format!("value is longer than {MAX_TEXT} characters")));
            }
            Input::SetElementValue { element_id: el.element_id.clone(), value: value.to_owned() }
        }
        "type-text" => {
            let text = str_field(body, "text")?;
            if text.chars().count() > MAX_TEXT {
                return Err(RpcError::invalid_params(format!("text is longer than {MAX_TEXT} characters")));
            }
            Input::TypeText(text.to_owned())
        }
        _ => {
            let keys: Vec<String> = body
                .get("keys")
                .and_then(Value::as_array)
                .map_or_default(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect());
            let ok = |k: &String| !k.is_empty() && k.len() <= 24 && k.chars().all(|c| c.is_ascii_alphanumeric() || "+-_".contains(c));
            if keys.is_empty() || keys.len() > 8 || !keys.iter().all(ok) {
                return Err(RpcError::invalid_params("keys must be 1-8 key names, e.g. [\"ctrl+a\"] or [\"Backspace\"]"));
            }
            Input::PressKeys(keys)
        }
    })
}

fn button(body: &Value) -> Result<Button, RpcError> {
    match body.get("button").and_then(Value::as_str).unwrap_or("left") {
        "left" => Ok(Button::Left),
        "right" => Ok(Button::Right),
        "middle" => Ok(Button::Middle),
        other => Err(RpcError::invalid_params(format!("unknown button {other:?}"))),
    }
}

/// The element `elementId` names, which must be in the observation.
fn element<'a>(body: &Value, b: &'a Binding) -> Result<&'a Element, RpcError> {
    let id = str_field(body, "elementId")?;
    b.elements.iter().find(|e| e.element_id == id).ok_or_else(|| stale("the element is not in this observation"))
}

/// A position inside the observation's capture.
fn point(p: Option<&Value>, b: &Binding) -> Result<Point, RpcError> {
    let p = p.ok_or_else(|| RpcError::invalid_params("position is required"))?;
    if p.get("space").and_then(Value::as_str).is_some_and(|s| s != "capture-pixels") {
        return Err(RpcError::invalid_params("position.space must be \"capture-pixels\""));
    }
    let coord = |k: &str| p.get(k).and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok());
    match (coord("x"), coord("y")) {
        (Some(x), Some(y)) if x < b.width && y < b.height => Ok(Point { x, y }),
        _ => Err(RpcError::invalid_params(format!("position must be inside the {}x{} capture", b.width, b.height))),
    }
}

fn click_input(body: &Value, b: &Binding) -> Result<Input, RpcError> {
    let button = button(body)?;
    let count = u8::try_from(body.get("clickCount").and_then(Value::as_u64).unwrap_or(1)).ok().filter(|c| (1..=3).contains(c));
    let count = count.ok_or_else(|| RpcError::invalid_params("clickCount must be 1, 2 or 3"))?;
    if body.get("elementId").is_some() {
        let el = element(body, b)?;
        // Prefer semantic invocation when the element supports it.
        if button == Button::Left && count == 1 && el.actions.iter().any(|a| a == "press") {
            return Ok(Input::ElementAction { element_id: el.element_id.clone(), action: "press".into() });
        }
        let r = el.bounds;
        return Ok(Input::Click { x: r.x + r.width / 2, y: r.y + r.height / 2, button, count });
    }
    let p = body.get("position").ok_or_else(|| RpcError::invalid_params("elementId or position is required"))?;
    let Point { x, y } = point(Some(p), b)?;
    Ok(Input::Click { x, y, button, count })
}

fn drag_input(body: &Value, b: &Binding) -> Result<Input, RpcError> {
    let path = body.get("path").and_then(Value::as_array).filter(|p| (2..=MAX_DRAG_POINTS).contains(&p.len()));
    let path = path.ok_or_else(|| RpcError::invalid_params(format!("path must be 2-{MAX_DRAG_POINTS} positions")))?;
    let path = path.iter().map(|p| point(Some(p), b)).collect::<Result<Vec<_>, _>>()?;
    Ok(Input::Drag { path, button: button(body)? })
}

fn scroll_input(body: &Value, b: &Binding) -> Result<Input, RpcError> {
    let Point { x, y } = point(body.get("position"), b)?;
    let delta = |k: &str| match body.get(k) {
        None => Ok(0),
        Some(v) => v
            .as_i64()
            .and_then(|d| i32::try_from(d).ok())
            .filter(|d| d.abs() <= MAX_SCROLL)
            .ok_or_else(|| RpcError::invalid_params(format!("{k} must be a whole number of lines from -{MAX_SCROLL} to {MAX_SCROLL}"))),
    };
    let (dx, dy) = (delta("deltaX")?, delta("deltaY")?);
    if dx == 0 && dy == 0 {
        return Err(RpcError::invalid_params("deltaX or deltaY is required"));
    }
    Ok(Input::Scroll { x, y, dx, dy })
}
