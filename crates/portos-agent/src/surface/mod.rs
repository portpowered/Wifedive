//! The droid's `generative-ui` surface: an A2UI 1.0 UI that Port OS callers
//! and the droid's own brain show in its window, beside or over the face.
//!
//! [`Surfaces`] holds the one surface the droid shows at a time. Every
//! change is checked whole against the catalog ([`catalog`]) before it is
//! applied, so the page only ever gets a valid surface. The page gets each
//! new state on `GET /v1/surface/events` (the avatar server) and draws it
//! with DOM nodes and text only (`assets/a2ui.js`). A click on a `Button`
//! comes back as `POST /v1/surface/action` naming the surface and the
//! button; the action itself (its event name and context) is read from the
//! surface held here, never from the page, and becomes a brain turn
//! ([`Surfaces::action`]), as Echo's screen actions do.

pub mod catalog;
pub mod pointer;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use portos_domain::CAPABILITY_PREFIX;
use portos_jsonrpc::{RpcError, error_codes};
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use crate::settings::typed;
pub use catalog::{A2UI_INVALID, UNSUPPORTED_COMPONENT};

/// The interface's name.
pub const INTERFACE: &str = "generative-ui";
/// The most A2UI bytes one call may carry.
pub const MAX_PAYLOAD: usize = 512 * 1024;
/// The most A2UI bytes a surface may take in all, from its `show-surface`.
pub const MAX_LOG: usize = 1024 * 1024;
/// The most components a surface may have.
pub const MAX_COMPONENTS: usize = 1000;
/// The deepest the component tree may nest.
pub const MAX_DEPTH: usize = 32;
/// The longest turn text a click makes (Echo's limit).
pub const MAX_ACTION_TEXT: usize = 2000;

/// The call names a surface the droid does not hold.
pub const SURFACE_NOT_HELD: &str = "SURFACE_NOT_HELD";
/// The surface's A2UI would pass [`MAX_LOG`]: send a fresh `show-surface`.
pub const SURFACE_TOO_LARGE: &str = "SURFACE_TOO_LARGE";
/// One call carries more than [`MAX_PAYLOAD`].
pub const A2UI_TOO_LARGE: &str = "A2UI_TOO_LARGE";

/// The interface's full namespace.
#[must_use]
pub fn namespace() -> String {
    format!("{CAPABILITY_PREFIX}{INTERFACE}")
}

/// The window the surface is drawn in: the droid's default window, in CSS
/// pixels. The interface has only the `TEN_FOOT` viewing distance (a TV);
/// the droid is a desktop window, but reports the one value it allows.
#[must_use]
pub fn display() -> Value {
    json!({
        "widthPx": 360,
        "heightPx": 480,
        "widthDp": 360,
        "heightDp": 480,
        "density": 1.0,
        "safeAreaInsetDp": 12,
        "viewingDistance": "TEN_FOOT",
    })
}

/// The interface's configuration for the droid's route (`routes/enumerate`).
#[must_use]
pub fn configuration() -> Map<String, Value> {
    let Value::Object(m) = json!({
        "catalogVersion": catalog::CATALOG_VERSION,
        "catalogIds": catalog::CATALOG_IDS,
        "maxPayloadBytes": MAX_PAYLOAD,
        "display": display(),
        "supportedComponents": catalog::names(),
    }) else {
        unreachable!("an object literal")
    };
    m
}

/// The `get-components` response body.
#[must_use]
pub fn components() -> Value {
    json!({
        "catalogVersion": catalog::CATALOG_VERSION,
        "catalogIds": catalog::CATALOG_IDS,
        "maxPayloadBytes": MAX_PAYLOAD,
        "display": display(),
        "components": catalog::descriptors(),
    })
}

/// The surface the droid holds.
#[derive(Debug, Clone)]
struct Surface {
    /// External updates taint the whole card, including @path data bindings.
    external: bool,
    id: String,
    catalog: String,
    /// Component ids, in the order they first came.
    order: Vec<String>,
    components: HashMap<String, Value>,
    data: Value,
    sequence: u64,
    /// False once the user put the surface away on the page.
    visible: bool,
    /// The A2UI bytes taken so far.
    log: usize,
}

impl Surface {
    fn put(&mut self, id: String, component: Value) {
        if self.components.insert(id.clone(), component).is_none() {
            self.order.push(id);
        }
    }

    fn components(&self) -> Vec<Value> {
        self.order.iter().filter_map(|id| self.components.get(id).cloned()).collect()
    }

    /// What the page draws.
    fn snapshot(&self) -> Value {
        json!({
            "surfaceId": self.id,
            "catalogId": self.catalog,
            "sequence": self.sequence,
            "visible": self.visible,
            "components": self.components(),
            "dataModel": self.data,
        })
    }

    /// Checks the tree from `root`: every child exists, each component has
    /// one parent, no cycles, no button inside a button, not too deep.
    fn check_tree(&self) -> Result<(), RpcError> {
        if self.components.len() > MAX_COMPONENTS {
            return Err(invalid(A2UI_INVALID, format!("a surface may have at most {MAX_COMPONENTS} components"), None, None));
        }
        if !self.components.contains_key("root") {
            return Err(invalid(A2UI_INVALID, "the surface needs a component with the id root", None, None));
        }
        let mut seen = HashSet::from(["root"]);
        let mut stack = vec![("root", 0usize, false)];
        while let Some((id, depth, in_button)) = stack.pop() {
            let Some(component) = self.components.get(id) else { continue };
            let button = component.get("component").and_then(Value::as_str) == Some("Button");
            if button && in_button {
                return Err(invalid(A2UI_INVALID, format!("component {id}: a Button cannot be inside another Button"), Some(id), None));
            }
            for child in catalog::children(component) {
                if !self.components.contains_key(child) {
                    return Err(invalid(
                        A2UI_INVALID,
                        format!("component {id} names the child {child}, which the surface does not have"),
                        Some(id),
                        None,
                    ));
                }
                if !seen.insert(child) {
                    return Err(invalid(
                        A2UI_INVALID,
                        format!(
                            "component {child} has more than one parent, or is its own ancestor: each component appears once in the tree"
                        ),
                        Some(child),
                        None,
                    ));
                }
                if depth + 1 >= MAX_DEPTH {
                    return Err(invalid(A2UI_INVALID, format!("the tree nests deeper than {MAX_DEPTH} at {child}"), Some(child), None));
                }
                stack.push((child, depth + 1, in_button || button));
            }
        }
        Ok(())
    }
}

/// An `INVALID_PARAMS` error with its reason and, when known, the component
/// and property it is about. Never a value.
fn invalid(reason: &str, message: impl Into<String>, component: Option<&str>, property: Option<&str>) -> RpcError {
    let mut e = typed(error_codes::INVALID_PARAMS, reason, message).with_data("type", json!("INVALID_PARAMS"));
    if let Some(c) = component {
        e = e.with_data("component", json!(c));
    }
    if let Some(p) = property {
        e = e.with_data("property", json!(p));
    }
    e
}

fn not_held(id: &str) -> RpcError {
    typed(error_codes::CONFLICT, SURFACE_NOT_HELD, format!("the droid does not hold the surface {id}: send show-surface"))
}

/// The object `value`, with no keys but `allowed`.
fn object<'a>(value: &'a Value, what: &str, allowed: &[&str]) -> Result<&'a Map<String, Value>, RpcError> {
    let o = value.as_object().ok_or_else(|| invalid(A2UI_INVALID, format!("{what} must be an object"), None, None))?;
    if let Some(key) = o.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(invalid(A2UI_INVALID, format!("{what} has no property {key}"), None, Some(key)));
    }
    Ok(o)
}

/// A valid `surfaceId`: 1 to 128 of `A-Za-z0-9._:-`, starting with a letter or digit.
fn surface_id(value: Option<&Value>) -> Result<&str, RpcError> {
    let ok = |id: &str| {
        let mut chars = id.chars();
        id.len() <= 128
            && chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
            && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
    };
    match value.and_then(Value::as_str) {
        Some(id) if ok(id) => Ok(id),
        _ => Err(invalid(
            A2UI_INVALID,
            "surfaceId must be 1 to 128 of A-Z, a-z, 0-9, '.', '_', ':' and '-', starting with a letter or digit",
            None,
            Some("surfaceId"),
        )),
    }
}

/// A call's `surfaceId` and `a2ui` list, and the list's size in bytes.
fn call(body: &Value) -> Result<(&str, &Vec<Value>, usize), RpcError> {
    let o = object(body, "the body", &["surfaceId", "a2ui"])?;
    let id = surface_id(o.get("surfaceId"))?;
    let messages = match o.get("a2ui") {
        Some(Value::Array(m)) if !m.is_empty() => m,
        _ => return Err(invalid(A2UI_INVALID, "a2ui must be a list of A2UI messages", None, Some("a2ui"))),
    };
    let size = serde_json::to_vec(messages).map_or(usize::MAX, |b| b.len());
    if size > MAX_PAYLOAD {
        return Err(invalid(A2UI_TOO_LARGE, format!("a2ui is {size} bytes; one call may carry at most {MAX_PAYLOAD}"), None, Some("a2ui")));
    }
    Ok((id, messages, size))
}

/// Applies the A2UI message at `index` to `draft`.
fn apply(draft: &mut Surface, message: &Value, index: usize, show: bool) -> Result<(), RpcError> {
    let at = |e: RpcError| RpcError { message: format!("a2ui[{index}]: {}", e.message), ..e };
    let o = object(message, "an A2UI message", &["version", "createSurface", "updateComponents", "updateDataModel", "deleteSurface"])
        .map_err(at)?;
    if o.get("version").and_then(Value::as_str) != Some("1.0") {
        return Err(at(invalid(A2UI_INVALID, "version must be \"1.0\"", None, Some("version"))));
    }
    let kinds: Vec<&str> = o.keys().map(String::as_str).filter(|k| *k != "version").collect();
    let [kind] = kinds[..] else {
        return Err(at(invalid(
            A2UI_INVALID,
            "an A2UI message holds exactly one of createSurface, updateComponents or updateDataModel",
            None,
            None,
        )));
    };
    let body = &o[kind];
    match kind {
        "deleteSurface" => Err(at(invalid(A2UI_INVALID, "deleteSurface is not accepted: send close-surface", None, Some(kind)))),
        "createSurface" if !(show && index == 0) => {
            Err(at(invalid(A2UI_INVALID, "createSurface may only be the first message of show-surface", None, Some(kind))))
        }
        _ if show && index == 0 && kind != "createSurface" => {
            Err(at(invalid(A2UI_INVALID, "show-surface starts with createSurface", None, Some(kind))))
        }
        "createSurface" => {
            let m = object(body, kind, &["surfaceId", "catalogId", "components", "dataModel"]).map_err(at)?;
            target(m, &draft.id).map_err(at)?;
            match m.get("catalogId").and_then(Value::as_str) {
                Some(c) if catalog::CATALOG_IDS.contains(&c) => c.clone_into(&mut draft.catalog),
                _ => {
                    let ids = catalog::CATALOG_IDS.join(" or ");
                    return Err(at(invalid(A2UI_INVALID, format!("catalogId must be {ids}"), None, Some("catalogId"))));
                }
            }
            match m.get("dataModel") {
                None => {}
                Some(Value::Object(d)) => draft.data = Value::Object(d.clone()),
                Some(_) => return Err(at(invalid(A2UI_INVALID, "dataModel must be an object", None, Some("dataModel")))),
            }
            match m.get("components") {
                None => Ok(()),
                Some(list) => put_components(draft, list).map_err(at),
            }
        }
        "updateComponents" => {
            let m = object(body, kind, &["surfaceId", "components"]).map_err(at)?;
            target(m, &draft.id).map_err(at)?;
            match m.get("components") {
                Some(list) => put_components(draft, list).map_err(at),
                None => Err(at(invalid(A2UI_INVALID, "updateComponents needs components", None, Some("components")))),
            }
        }
        _ => {
            let m = object(body, kind, &["surfaceId", "path", "value"]).map_err(at)?;
            target(m, &draft.id).map_err(at)?;
            let path = match m.get("path") {
                None => "",
                Some(Value::String(p)) if pointer::valid(p) => p,
                Some(_) => return Err(at(invalid(A2UI_INVALID, "path must be a JSON Pointer such as /light/status", None, Some("path")))),
            };
            let Some(value) = m.get("value") else {
                return Err(at(invalid(A2UI_INVALID, "updateDataModel needs a value (null deletes)", None, Some("value"))));
            };
            pointer::set(&mut draft.data, path, value.clone())
                .map_err(|why| at(invalid(A2UI_INVALID, format!("updateDataModel path {why}"), None, Some("path"))))
        }
    }
}

/// The message targets the call's surface.
fn target(m: &Map<String, Value>, id: &str) -> Result<(), RpcError> {
    if m.get("surfaceId").and_then(Value::as_str) == Some(id) {
        Ok(())
    } else {
        Err(invalid(A2UI_INVALID, format!("every message must target the surface {id}"), None, Some("surfaceId")))
    }
}

fn put_components(draft: &mut Surface, list: &Value) -> Result<(), RpcError> {
    let Some(list) = list.as_array().filter(|l| !l.is_empty()) else {
        return Err(invalid(A2UI_INVALID, "components must be a list of components", None, Some("components")));
    };
    let mut ids = HashSet::new();
    for component in list {
        let id = catalog::check(component, &draft.catalog)
            .map_err(|r| invalid(r.reason, r.message, r.component.as_deref(), r.property.as_deref()))?;
        if !ids.insert(id.clone()) {
            return Err(invalid(A2UI_INVALID, format!("component {id} is listed twice in one message"), Some(&id), Some("id")));
        }
        draft.put(id, component.clone());
    }
    Ok(())
}

/// Why a click on the page was not taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stale {
    /// The page shows a surface the droid no longer holds.
    Surface,
    /// No button with that id on the surface.
    Button,
}

/// The droid's surface, shared by the route, the brain's tools and the page.
#[derive(Clone)]
pub struct Surfaces {
    external_writer: bool,
    inner: Arc<Inner>,
}

struct Inner {
    held: Mutex<Option<Surface>>,
    /// What the page draws: the surface, or `null`.
    page: watch::Sender<Value>,
}

impl Default for Surfaces {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Surfaces {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Surfaces")
    }
}

impl Surfaces {
    #[must_use]
    pub fn new() -> Self {
        Self { external_writer: false, inner: Arc::new(Inner { held: Mutex::new(None), page: watch::channel(Value::Null).0 }) }
    }

    /// An externally authored card cannot grant the sender the local
    /// privileges of a person clicking a button.
    pub(crate) fn external_writer(&self) -> Self {
        Self { external_writer: true, inner: Arc::clone(&self.inner) }
    }

    fn held(&self) -> MutexGuard<'_, Option<Surface>> {
        self.inner.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Hands the held surface to the page. Called with the lock held, so
    /// the page sees the changes in the order they were made.
    fn publish(&self, held: Option<&Surface>) {
        self.inner.page.send_replace(held.map_or(Value::Null, Surface::snapshot));
    }

    /// What the page draws, now and on every change.
    #[must_use]
    pub fn watch(&self) -> watch::Receiver<Value> {
        self.inner.page.subscribe()
    }

    /// `show-surface`: replaces any surface; returns its sequence (1).
    ///
    /// # Errors
    /// `INVALID_PARAMS` ([`A2UI_INVALID`], [`UNSUPPORTED_COMPONENT`],
    /// [`A2UI_TOO_LARGE`]) naming the message, component and property.
    pub fn show(&self, body: &Value) -> Result<u64, RpcError> {
        let (id, messages, size) = call(body)?;
        let mut draft = Surface {
            external: self.external_writer,
            id: id.to_owned(),
            catalog: catalog::BASIC_CATALOG.to_owned(),
            order: Vec::new(),
            components: HashMap::new(),
            data: Value::Object(Map::new()),
            sequence: 1,
            visible: true,
            log: size,
        };
        for (i, m) in messages.iter().enumerate() {
            apply(&mut draft, m, i, true)?;
        }
        draft.check_tree()?;
        let mut held = self.held();
        *held = Some(draft);
        self.publish(held.as_ref());
        Ok(1)
    }

    /// `update-surface`: changes the held surface in place; returns its new
    /// sequence.
    ///
    /// # Errors
    /// As [`Surfaces::show`]; `CONFLICT` [`SURFACE_NOT_HELD`] or
    /// [`SURFACE_TOO_LARGE`].
    pub fn update(&self, body: &Value) -> Result<u64, RpcError> {
        let (id, messages, size) = call(body)?;
        let mut held = self.held();
        let Some(surface) = held.as_ref().filter(|s| s.id == id) else { return Err(not_held(id)) };
        if surface.log + size > MAX_LOG {
            return Err(typed(
                error_codes::CONFLICT,
                SURFACE_TOO_LARGE,
                format!("the surface {id} would pass {MAX_LOG} bytes of A2UI: send a fresh show-surface"),
            ));
        }
        let mut draft = surface.clone();
        draft.external |= self.external_writer;
        for (i, m) in messages.iter().enumerate() {
            apply(&mut draft, m, i, false)?;
        }
        draft.check_tree()?;
        draft.sequence += 1;
        draft.log += size;
        let sequence = draft.sequence;
        *held = Some(draft);
        self.publish(held.as_ref());
        Ok(sequence)
    }

    /// `close-surface`: the face comes back.
    ///
    /// # Errors
    /// `INVALID_PARAMS`, or `CONFLICT` [`SURFACE_NOT_HELD`].
    pub fn close(&self, body: &Value) -> Result<(), RpcError> {
        let o = object(body, "the body", &["surfaceId"])?;
        let id = surface_id(o.get("surfaceId"))?;
        let mut held = self.held();
        if held.as_ref().is_none_or(|s| s.id != id) {
            return Err(not_held(id));
        }
        *held = None;
        self.publish(held.as_ref());
        Ok(())
    }

    /// `get-surface`: the held surface (the named one, when `surfaceId` is
    /// given), or none.
    ///
    /// # Errors
    /// `INVALID_PARAMS` for a malformed body.
    pub fn get(&self, body: &Value) -> Result<Value, RpcError> {
        let o = if body.is_null() { &Map::new() } else { object(body, "the body", &["surfaceId"])? };
        let wanted = match o.get("surfaceId") {
            None => None,
            Some(Value::String(id)) if !id.is_empty() && id.len() <= 128 => Some(id.as_str()),
            Some(_) => return Err(invalid(A2UI_INVALID, "surfaceId must be 1 to 128 characters", None, Some("surfaceId"))),
        };
        let held = self.held();
        Ok(match held.as_ref().filter(|s| wanted.is_none_or(|w| w == s.id)) {
            Some(s) => json!({
                "surfaceId": s.id,
                "visible": s.visible,
                "sequence": s.sequence,
                "components": s.components(),
                "dataModel": s.data,
                "display": display(),
            }),
            None => json!({"surfaceId": null, "visible": false, "sequence": 0, "components": [], "dataModel": {}, "display": display()}),
        })
    }

    /// The user put the surface away on the page: it stays held, not visible.
    ///
    /// # Errors
    /// [`Stale::Surface`] when the droid holds another surface.
    pub fn hide(&self, id: &str) -> Result<(), Stale> {
        let mut held = self.held();
        let surface = held.as_mut().filter(|s| s.id == id).ok_or(Stale::Surface)?;
        if surface.visible {
            surface.visible = false;
            self.publish(held.as_ref());
        }
        Ok(())
    }

    /// A click on button `component` of surface `id`: the brain turn it
    /// makes. The action is the held surface's, with `@path` values read
    /// from the data model now.
    ///
    /// # Errors
    /// [`Stale`] when the page is behind the droid.
    pub fn action(&self, id: &str, component: &str) -> Result<String, Stale> {
        self.scoped_action(id, component).map(|(text, _)| text)
    }

    pub(crate) fn scoped_action(&self, id: &str, component: &str) -> Result<(String, bool), Stale> {
        let held = self.held();
        let surface = held.as_ref().filter(|s| s.id == id).ok_or(Stale::Surface)?;
        let button = surface
            .components
            .get(component)
            .filter(|c| c.get("component").and_then(Value::as_str) == Some("Button"))
            .ok_or(Stale::Button)?;
        let event = &button["action"]["event"];
        let name = event["name"].as_str().unwrap_or_default();
        let read = |v: &Value| match v.get("@path").and_then(Value::as_str) {
            Some(path) if v.as_object().is_some_and(|o| o.len() == 1) => pointer::get(&surface.data, path).cloned().unwrap_or(Value::Null),
            _ => v.clone(),
        };
        let context: Map<String, Value> = event
            .get("context")
            .and_then(Value::as_object)
            .map_or_else(Map::new, |c| c.iter().map(|(k, v)| (k.clone(), read(v))).collect());
        let said = event.get("userMessage").map(read).and_then(|v| v.as_str().map(str::to_owned)).filter(|s| !s.trim().is_empty());
        Ok((action_text(name, id, said.as_deref(), &context, &surface.data), surface.external))
    }
}

/// The turn a click makes: the action, its surface, its context and the
/// surface's data model (Echo's form). A model too large for one turn's
/// text is left out.
fn action_text(name: &str, surface: &str, said: Option<&str>, context: &Map<String, Value>, data: &Value) -> String {
    let mut head = format!("Screen action {name} on surface {surface}.");
    if let Some(said) = said {
        let said: String = said.chars().take(MAX_ACTION_TEXT / 2).collect();
        head = format!("{head} The user said: {said}.");
    }
    let context = Value::Object(context.clone()).to_string();
    let full = format!("{head} Context: {context}. Screen data: {data}");
    if full.chars().count() <= MAX_ACTION_TEXT {
        return full;
    }
    let short = format!("{head} Context: {context}. Screen data: too large to include.");
    if short.chars().count() <= MAX_ACTION_TEXT {
        return short;
    }
    format!("{head} Context and screen data: too large to include.")
}

#[cfg(test)]
mod tests;
