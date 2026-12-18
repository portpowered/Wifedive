//! Deterministic fake backend (computer-use contract §5): a fixture app
//! with a counter button and a text field, plus a second app that tests
//! keep out of the allowlist, and an installed browser ([`BROWSER_APP`],
//! "Google Chrome", the default) that `open` can start. It records side
//! effects and renders its state into the captured image; policy still runs
//! in the plugin.

use std::sync::{Arc, Mutex};

use crate::OPERATIONS;
use crate::backend::{
    AppRef, BackendCapabilities, BackendError, BackendErrorKind, BackendResult, ComputerBackend, Element, Input, NativeObservation, Rect,
    ValidatedAction, WindowRef,
};
use crate::encode::png_rgb;

pub const FIXTURE_APP: &str = "fixture-app";
pub const OTHER_APP: &str = "other-app";
/// Installed, not running: the default browser, named "Google Chrome".
pub const BROWSER_APP: &str = "chrome.exe";
/// What the fake reports as installed: (app ID, name).
const INSTALLED: [(&str, &str); 3] = [(FIXTURE_APP, "Fixture App"), (OTHER_APP, "Other App"), (BROWSER_APP, "Google Chrome")];
const W: u32 = 160;
const H: u32 = 100;
const BUTTON: Rect = Rect { x: 10, y: 10, width: 60, height: 30 };
const FIELD: Rect = Rect { x: 10, y: 50, width: 140, height: 30 };

#[derive(Debug, Default)]
pub struct FakeState {
    pub counter: u32,
    pub text: String,
    pub focused_field: bool,
    pub epoch: u64,
    /// Every injected input, for assertions.
    pub effects: Vec<String>,
    pub pointer: Option<(u32, u32)>,
    /// Total scroll in lines (right and down are positive).
    pub scrolled: (i64, i64),
    /// Operations this backend claims not to support.
    pub unsupported: Vec<String>,
    /// How long each input takes to inject, to expose overlapping input.
    pub act_delay_ms: u64,
    /// Inputs being injected right now, and the most there ever were.
    pub injecting: u32,
    pub most_injecting: u32,
}

/// Cloning shares state, so a test can keep a handle to inspect it.
#[derive(Clone, Default)]
pub struct FakeBackend {
    state: Arc<Mutex<FakeState>>,
}

impl FakeBackend {
    pub fn with_state<T>(&self, f: impl FnOnce(&mut FakeState) -> T) -> T {
        let mut g = match self.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        f(&mut g)
    }

    /// Simulates the window moving: earlier coordinates become stale.
    pub fn move_window(&self) {
        self.with_state(|s| s.epoch += 1);
    }

    fn window(app_id: &str, epoch: u64) -> WindowRef {
        let (id, title) = if app_id == FIXTURE_APP { ("win-1", "Counter") } else { ("win-2", "Other") };
        WindowRef { window_id: id.into(), app_id: app_id.into(), title: title.into(), epoch }
    }

    fn render(s: &FakeState) -> Vec<u8> {
        let mut px = vec![255u8; (W * H * 3) as usize];
        let mut fill = |r: Rect, c: [u8; 3]| {
            for y in r.y..(r.y + r.height).min(H) {
                for x in r.x..(r.x + r.width).min(W) {
                    let i = ((y * W + x) * 3) as usize;
                    px[i..i + 3].copy_from_slice(&c);
                }
            }
        };
        fill(BUTTON, [40, 90, 200]);
        fill(FIELD, if s.focused_field { [200, 200, 120] } else { [210, 210, 210] });
        // State made visible: a bar per click and per typed character.
        fill(Rect { x: 80, y: 10, width: (s.counter * 4).min(70), height: 30 }, [40, 160, 60]);
        let typed = u32::try_from(s.text.chars().count()).unwrap_or(u32::MAX);
        fill(Rect { x: 12, y: 60, width: (typed * 4).min(136), height: 10 }, [20, 20, 20]);
        px
    }
}

fn not_found(what: &str) -> BackendError {
    BackendError::new(BackendErrorKind::NotFound, format!("{what} not found"))
}

impl ComputerBackend for FakeBackend {
    fn capabilities(&self) -> BackendCapabilities {
        let unsupported = self.with_state(|s| s.unsupported.clone());
        BackendCapabilities {
            kind: "fake".into(),
            operations: OPERATIONS.iter().filter(|o| !unsupported.iter().any(|u| u == *o)).map(|o| (*o).to_owned()).collect(),
            screen_capture_permission: true,
            input_control_permission: true,
        }
    }

    async fn applications(&self) -> BackendResult<Vec<AppRef>> {
        Ok(vec![
            AppRef { app_id: FIXTURE_APP.into(), name: "Fixture App".into() },
            AppRef { app_id: OTHER_APP.into(), name: "Other App".into() },
        ])
    }

    async fn windows(&self, app_id: &str) -> BackendResult<Vec<WindowRef>> {
        if app_id != FIXTURE_APP && app_id != OTHER_APP {
            return Err(not_found("application"));
        }
        let epoch = self.with_state(|s| s.epoch);
        Ok(vec![Self::window(app_id, epoch)])
    }

    async fn observe(&self, window_id: &str) -> BackendResult<NativeObservation> {
        let app = match window_id {
            "win-1" => FIXTURE_APP,
            "win-2" => OTHER_APP,
            _ => return Err(not_found("window")),
        };
        Ok(self.with_state(|s| NativeObservation {
            window: Some(Self::window(app, s.epoch)),
            width: W,
            height: H,
            image: png_rgb(W, H, &Self::render(s)),
            elements: vec![
                Element {
                    element_id: format!("e{}-increment", s.epoch),
                    role: "button".into(),
                    name: "Increment".into(),
                    actions: vec!["press".into()],
                    bounds: BUTTON,
                },
                Element {
                    element_id: format!("e{}-name", s.epoch),
                    role: "text-field".into(),
                    name: format!("Name: {}", s.text),
                    actions: vec!["focus".into(), "set-value".into()],
                    bounds: FIELD,
                },
            ],
        }))
    }

    async fn capture_display(&self) -> BackendResult<NativeObservation> {
        Ok(self.with_state(|s| NativeObservation {
            window: None,
            width: W,
            height: H,
            image: png_rgb(W, H, &Self::render(s)),
            elements: vec![],
        }))
    }

    async fn act(&self, action: ValidatedAction) -> BackendResult<()> {
        let delay = self.with_state(|s| {
            s.injecting += 1;
            s.most_injecting = s.most_injecting.max(s.injecting);
            s.act_delay_ms
        });
        if delay > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        }
        self.with_state(|s| {
            s.injecting -= 1;
            if action.window.epoch != s.epoch {
                return Err(BackendError::new(BackendErrorKind::Failed, "window changed before input was applied"));
            }
            s.effects.push(format!("{:?}", action.input));
            match action.input {
                Input::Click { x, y, count, .. } => {
                    if BUTTON.contains(x, y) {
                        s.counter += u32::from(count);
                        s.focused_field = false;
                    } else {
                        s.focused_field = FIELD.contains(x, y);
                    }
                }
                Input::MovePointer { x, y } => s.pointer = Some((x, y)),
                Input::Drag { path, .. } => s.pointer = path.last().map(|p| (p.x, p.y)),
                Input::Scroll { x, y, dx, dy } => {
                    s.pointer = Some((x, y));
                    s.scrolled = (s.scrolled.0 + i64::from(dx), s.scrolled.1 + i64::from(dy));
                }
                Input::SetElementValue { element_id, value } => {
                    if !element_id.ends_with("-name") {
                        return Err(BackendError::new(BackendErrorKind::Unsupported, format!("set-value on {element_id}")));
                    }
                    s.text = value;
                }
                Input::ElementAction { element_id, action } => match (element_id.ends_with("-increment"), action.as_str()) {
                    (true, "press") => s.counter += 1,
                    (false, "focus") if element_id.ends_with("-name") => s.focused_field = true,
                    _ => return Err(BackendError::new(BackendErrorKind::Unsupported, format!("{action} on {element_id}"))),
                },
                Input::TypeText(t) => {
                    if s.focused_field {
                        s.text.push_str(&t);
                    }
                }
                Input::PressKeys(keys) => {
                    if s.focused_field && keys.iter().any(|k| k.eq_ignore_ascii_case("backspace")) {
                        s.text.pop();
                    }
                }
            }
            Ok(())
        })
    }

    async fn launch(&self, app_id: &str) -> BackendResult<()> {
        if app_id != FIXTURE_APP && app_id != OTHER_APP {
            return Err(not_found("application"));
        }
        self.with_state(|s| s.effects.push(format!("Launch({app_id})")));
        Ok(())
    }

    /// Matches the app ID, the app ID without `.exe`, or the name, in any case.
    async fn resolve_application(&self, name: &str) -> BackendResult<AppRef> {
        let wanted = name.trim().to_lowercase();
        INSTALLED
            .iter()
            .find(|(id, n)| *id == wanted || id.strip_suffix(".exe") == Some(wanted.as_str()) || n.to_lowercase() == wanted)
            .map(|(id, n)| AppRef { app_id: (*id).into(), name: (*n).into() })
            .ok_or_else(|| BackendError::new(BackendErrorKind::NotFound, format!("no installed application is called {name:?}")))
    }

    async fn default_browser(&self) -> BackendResult<AppRef> {
        Ok(AppRef { app_id: BROWSER_APP.into(), name: "Google Chrome".into() })
    }

    async fn open(&self, app_id: &str, url: Option<&str>) -> BackendResult<()> {
        if !INSTALLED.iter().any(|(id, _)| *id == app_id) {
            return Err(not_found("application"));
        }
        self.with_state(|s| s.effects.push(format!("Open({app_id}, {url:?})")));
        Ok(())
    }

    async fn focus(&self, window_id: &str) -> BackendResult<()> {
        if window_id != "win-1" && window_id != "win-2" {
            return Err(not_found("window"));
        }
        self.with_state(|s| s.effects.push(format!("Focus({window_id})")));
        Ok(())
    }

    async fn release_input(&self) -> BackendResult<()> {
        self.with_state(|s| s.effects.push("release".into()));
        Ok(())
    }
}
