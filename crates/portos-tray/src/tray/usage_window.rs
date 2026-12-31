//! The tray holds the local connection. The webview sees only the droid's
//! sanitized plan snapshot or the Grok profile's local call counters.
use super::{
    EventLoopWindowTarget, Home, ORIGIN, Tray, User, Value, WebContext, WebView, WebViewBuilder, Window, first_run, page, windows,
};
use std::time::Duration;
use tao::window::WindowId;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::TcpStream;
use tokio::time::timeout;

const SIZE: page::Window = page::Window { size: (420.0, 480.0), min_size: (320.0, 320.0), resizable: true, maximizable: true };

pub(super) struct UsageWindow {
    pub(super) window: Window,
    webview: WebView,
    _context: WebContext,
    generation: u64,
    stream: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for UsageWindow {
    fn drop(&mut self) {
        if let Some(stream) = self.stream.take() {
            stream.abort();
        }
    }
}

impl Tray {
    pub(super) fn open_usage(&mut self, target: &EventLoopWindowTarget<User>) {
        if let Some(open) = &self.usage {
            open.window.set_minimized(false);
            open.window.set_focus();
            return;
        }
        match self.usage_window(target) {
            Ok(open) => self.usage = Some(open),
            Err(()) => self.tooltip(&format!("{} couldn’t open Usage", portos_config::PRODUCT_NAME)),
        }
    }

    fn usage_window(&self, target: &EventLoopWindowTarget<User>) -> Result<UsageWindow, ()> {
        let window = windows::window_builder("Usage", SIZE).build(target).map_err(|_| ())?;
        let id = window.id();
        let proxy = self.proxy.clone();
        let agents = self.agents.clone();
        let mut context = WebContext::new(Some(first_run::webview_data_dir(&self.home)));
        let webview = WebViewBuilder::new_with_web_context(&mut context)
            .with_custom_protocol("portos".into(), move |_, request| windows::serve(&agents, &request))
            .with_url(format!("{ORIGIN}usage.html"))
            .with_ipc_handler(move |request| proxy.send(User::UsageCommand(id, request.into_body())))
            .with_navigation_handler(|to| to == format!("{ORIGIN}usage.html"))
            .build(&window)
            .map_err(|_| ())?;
        Ok(UsageWindow { window, webview, _context: context, generation: 0, stream: None })
    }

    pub(super) fn usage_command(&mut self, id: WindowId, cmd: &str, target: &EventLoopWindowTarget<User>) {
        let Some(open) = self.usage.as_mut().filter(|o| o.window.id() == id) else { return };
        if cmd == "sign-in" {
            self.open_droid(target, "sign-in");
            return;
        }
        if cmd != "load" {
            return;
        }
        if let Some(stream) = open.stream.take() {
            stream.abort();
        }
        open.generation += 1;
        let generation = open.generation;
        let proxy = self.proxy.clone();
        let home = self.home.clone();
        let cli = self.cli.clone();
        open.stream = Some(self.runtime.spawn(async move {
            let send = |state| proxy.send(User::UsageState(id, generation, state));
            let profile = home.clone();
            if let Ok(Some(snapshot)) = tokio::task::spawn_blocking(move || portos_tray::plan_usage::grok_snapshot(&cli, &profile)).await {
                send(snapshot);
                return;
            }
            let _ = listen(&home, &send).await;
            send(Value::Null);
        }));
    }

    pub(super) fn usage_state(&self, id: WindowId, generation: u64, state: &Value) {
        if let Some(open) = self.usage.as_ref().filter(|o| o.window.id() == id && o.generation == generation) {
            let _ = open.webview.evaluate_script(&format!("window.portosUsage?.({state})"));
        }
    }
}

/// Only the worker's numeric loopback address. Bound both the initial
/// response and each line so a stale endpoint can't stall the page.
async fn connect(home: &Home) -> Option<TcpStream> {
    let url = tokio::fs::read_to_string(home.instance_data_dir("agent").join("avatar-url")).await.ok()?;
    let (port, query) = url.trim().strip_prefix("http://127.0.0.1:")?.split_once("/?t=")?;
    if query.len() != 32 || !query.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let addr = (std::net::Ipv4Addr::LOCALHOST, port.parse::<u16>().ok()?);
    let mut stream = TcpStream::connect(addr).await.ok()?;
    let request = format!("POST /v1/usage/events?t={query} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\n\r\n");
    stream.write_all(request.as_bytes()).await.ok()?;
    Some(stream)
}

async fn listen(home: &Home, send: &impl Fn(Value)) -> Option<()> {
    let wait = Duration::from_secs(8);
    let stream = timeout(wait, connect(home)).await.ok()??;
    let mut input = BufReader::new(stream);
    let mut first = true;
    loop {
        let mut line = String::new();
        // A temporary reader can take 20 s to initialize, 4 s to read and
        // 5 s to shut down before the droid serves the first snapshot.
        let within = if first { Duration::from_secs(35) } else { Duration::from_secs(75) };
        let read = timeout(within, (&mut input).take(8192).read_line(&mut line)).await.ok()?.ok()?;
        if read == 0 || read == 8192 {
            return None;
        }
        if let Some(data) = line.strip_prefix("data: ") {
            send(serde_json::from_str(data).ok()?);
            first = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use portos_agent::{
        plugin::{Droid, Paths},
        settings::Settings,
    };
    use portos_testkit::{TestHome, workspace_bin};
    use serde_json::json;

    #[tokio::test]
    async fn the_tray_can_read_the_running_droid_without_the_webview() {
        check_first_snapshot("off").await;
    }

    #[tokio::test]
    async fn the_tray_waits_for_slow_wifedive_reader_initialization() {
        check_first_snapshot("wifedive").await;
    }

    async fn check_first_snapshot(voice: &str) {
        let th = TestHome::new();
        let data = th.home.instance_data_dir("agent");
        let settings = Settings::from_config(&json!({"avatar":"none","wake_engine":"off","voice":voice})).unwrap();
        let paths = Paths {
            codex: workspace_bin("portos-fake-codex"),
            codex_home: data.join("codex"),
            portos: workspace_bin("portos-fake-portos"),
            portos_home: th.path().to_owned(),
            avatar_window: data.join("unused"),
            avatar_data: data.join("webview"),
            character: Ok(None),
            own_codex_home: None,
        };
        std::fs::create_dir_all(&paths.codex_home).unwrap();
        if voice == "wifedive" {
            std::fs::write(paths.codex_home.join("auth.json"), "{}").unwrap();
            // Simulate a cold start longer than both the old 4 s reader
            // deadline and the tray's old 8 s first-response timeout.
            std::fs::write(paths.codex_home.join("fake-initialize-delay-ms"), "10000").unwrap();
        }
        let droid = Droid::start(settings, paths, None).await.unwrap();
        let wait = Duration::from_secs(25);
        timeout(wait, droid.watch().wait_for(|s| s.state == "idle")).await.unwrap().unwrap();
        std::fs::write(data.join("avatar-url"), droid.url().unwrap()).unwrap();
        let (tx, mut rx) = tokio::sync::watch::channel(Value::Null);
        let send = |value| {
            tx.send_replace(value);
        };
        tokio::select! {
            _ = listen(&th.home, &send) => panic!("the tray lost the usage stream"),
            result = timeout(wait, rx.changed()) => result.unwrap().unwrap(),
        }
        assert_eq!(rx.borrow()["primary"]["usedPercent"], 23);
    }
}
