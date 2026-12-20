//! The Call timings window: a standard Port OS window like Usage. The tray lists the recordings and
//! runs `portos wifedive timeline --json` for each, off the event loop, newest first and the one the
//! page selected before the rest ([`portos_tray::timings`]); the page gets the recordings' names and
//! the numbers, never a path or a recording's contents. The pages and answers are kept in the
//! tray's cache folder, never beside the recording.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use portos_tray::timings::{self, Command};
use tao::window::WindowId;

use super::{EventLoopWindowTarget, ORIGIN, Tray, User, Value, WebContext, WebView, WebViewBuilder, Window, first_run, page, windows};

/// The wall clock, to age a recording by its file time. Not a deadline.
#[rustfmt::skip]
fn wall_now() -> SystemTime { SystemTime::now() }

const SIZE: page::Window = page::Window { size: (760.0, 680.0), min_size: (420.0, 420.0), resizable: true, maximizable: true };

pub(super) struct TimingsWindow {
    pub(super) window: Window,
    webview: WebView,
    _context: WebContext,
    generation: u64,
    /// Stops the running pass over the recordings.
    stop: Arc<AtomicBool>,
}

impl Drop for TimingsWindow {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Tray {
    pub(super) fn open_timings(&mut self, target: &EventLoopWindowTarget<User>) {
        if let Some(open) = &self.timings {
            open.window.set_minimized(false);
            open.window.set_focus();
            let _ = open.webview.evaluate_script("window.portosTimingsReload?.()");
            return;
        }
        match self.timings_window(target) {
            Ok(open) => self.timings = Some(open),
            Err(()) => self.tooltip(&format!("{} couldn’t open Call timings", portos_config::PRODUCT_NAME)),
        }
    }

    fn timings_window(&self, target: &EventLoopWindowTarget<User>) -> Result<TimingsWindow, ()> {
        let window = windows::window_builder("Call timings", SIZE).build(target).map_err(|_| ())?;
        let id = window.id();
        let proxy = self.proxy.clone();
        let agents = self.agents.clone();
        let mut context = WebContext::new(Some(first_run::webview_data_dir(&self.home)));
        let webview = WebViewBuilder::new_with_web_context(&mut context)
            .with_custom_protocol("portos".into(), move |_, request| windows::serve(&agents, &request))
            .with_url(format!("{ORIGIN}timings.html"))
            .with_ipc_handler(move |request| proxy.send(User::TimingsCommand(id, request.into_body())))
            .with_navigation_handler(|to| to == format!("{ORIGIN}timings.html"))
            .build(&window)
            .map_err(|_| ())?;
        Ok(TimingsWindow { window, webview, _context: context, generation: 0, stop: Arc::new(AtomicBool::new(false)) })
    }

    /// `load`: list the recordings, then work out each one's timings, newest first. `select`: that
    /// recording's timings first. `open`: its full timeline page, in the browser.
    pub(super) fn timings_command(&mut self, id: WindowId, body: &str) {
        let Some(open) = self.timings.as_mut().filter(|o| o.window.id() == id) else { return };
        let dir = timings::dir(&self.home);
        let (proxy, cli, cache) = (self.proxy.clone(), self.cli.clone(), self.timings_cache.clone());
        match Command::parse(body) {
            Some(Command::Load) => {
                open.stop.store(true, Ordering::Relaxed);
                open.stop = Arc::new(AtomicBool::new(false));
                open.generation += 1;
                let (generation, stop) = (open.generation, open.stop.clone());
                self.runtime.spawn_blocking(move || {
                    let recordings = timings::list(&dir, wall_now());
                    let list: Vec<Value> = recordings.iter().map(timings::Recording::state).collect();
                    proxy.send(User::TimingsState(id, generation, serde_json::json!({"recordings": list})));
                    cache.prune(&recordings);
                    for r in &recordings {
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        proxy.send(User::TimingsState(id, generation, serde_json::json!({"call": cache.call(&cli, &dir, r)})));
                    }
                });
            }
            Some(Command::Select(name)) => {
                let generation = open.generation;
                self.runtime.spawn_blocking(move || {
                    let Some(r) = timings::find(&dir, &name, wall_now()) else { return };
                    proxy.send(User::TimingsState(id, generation, serde_json::json!({"call": cache.call(&cli, &dir, &r)})));
                });
            }
            Some(Command::Open(name)) => {
                // Finding it reads the folder and the audio headers: off the event loop too.
                self.runtime.spawn_blocking(move || {
                    if let Some(path) = cache.page(&dir, &name, wall_now()) {
                        windows::open_file(&path);
                    }
                });
            }
            None => {}
        }
    }

    pub(super) fn timings_state(&self, id: WindowId, generation: u64, state: &Value) {
        if let Some(open) = self.timings.as_ref().filter(|o| o.window.id() == id && o.generation == generation) {
            let _ = open.webview.evaluate_script(&format!("window.portosTimings?.({state})"));
        }
    }
}
