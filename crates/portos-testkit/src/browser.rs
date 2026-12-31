//! Headless Chrome or Edge for tests, driven over the `DevTools` protocol.
//!
//! [`find`] looks for a browser the way the droid's tests need one on a
//! developer's computer and on GitHub's Ubuntu, Windows and macOS runners.
//! [`Browser::launch`] starts it headless with a fake microphone and camera
//! (auto-granted) and a debugging port; [`Browser::page`] attaches to its
//! page as a [`Cdp`] session. Dropping the browser closes it and waits for
//! it to exit.

// A fixture for tests: a browser that cannot start fails the test.
#![allow(clippy::panic)]

use std::ffi::OsString;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::stream::MaybeTlsStream;
use tokio_tungstenite::tungstenite::{self, Message, WebSocket};

/// A probe for a character's canvas in the droid's window: whether a resize
/// leaves it blank for a frame, and what it shows (`canvas_probe.js`).
/// Evaluate it in the page, then call `__canvasProbe.watch(canvas)`.
pub const CANVAS_PROBE: &str = include_str!("canvas_probe.js");

/// How long the browser has to start and open its debugging port.
const START_TIMEOUT: Duration = Duration::from_secs(60);
/// How long one `DevTools` call may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long one request to the `DevTools` HTTP endpoints may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a page that was asked to open has before it is asked again.
const OPEN_AGAIN: Duration = Duration::from_secs(2);
/// How many lines of the browser's log a failure shows.
const LOG_TAIL: usize = 30;
/// How long a closed browser has to exit before it is killed.
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);
/// How often a wait looks again.
const POLL: Duration = Duration::from_millis(50);

/// Chrome or Edge: `PORTOS_TEST_BROWSER` (or the older `PORTOS_L3_BROWSER`),
/// else the usual install locations.
#[must_use]
pub fn find() -> Option<PathBuf> {
    for var in ["PORTOS_TEST_BROWSER", "PORTOS_L3_BROWSER"] {
        if let Some(p) = std::env::var_os(var).filter(|p| !p.is_empty()) {
            return Some(PathBuf::from(p));
        }
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(dir) = std::env::var_os(var) {
                let dir = PathBuf::from(dir);
                candidates.push(dir.join(r"Google\Chrome\Application\chrome.exe"));
                candidates.push(dir.join(r"Microsoft\Edge\Application\msedge.exe"));
            }
        }
    } else if cfg!(target_os = "macos") {
        candidates.push("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into());
        candidates.push("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge".into());
    } else {
        for name in ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "microsoft-edge"] {
            candidates.push(Path::new("/usr/bin").join(name));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// The browser for a test that needs one. With none: in CI (`CI` set) the
/// test fails; elsewhere it is skipped with a note, and this returns `None`.
///
/// # Panics
///
/// In CI, when no browser is found.
#[must_use]
pub fn find_or_skip(test: &str) -> Option<PathBuf> {
    let found = find();
    if found.is_none() {
        assert!(std::env::var_os("CI").is_none(), "{test}: no Chrome or Edge found in CI; set PORTOS_TEST_BROWSER");
        eprintln!("skipped {test}: no Chrome or Edge found; install one or set PORTOS_TEST_BROWSER");
    }
    found
}

/// A headless browser; dropping it closes it.
pub struct Browser {
    child: Option<Child>,
    port: u16,
    log: PathBuf,
}

impl Browser {
    /// Starts `exe` headless on `about:blank`, with its profile in `profile`
    /// and its log in `log`, a fake microphone and camera granted without
    /// asking, and `extra` arguments (such as
    /// `--use-file-for-fake-audio-capture=<wav>`).
    ///
    /// # Panics
    ///
    /// When the browser does not start or open its debugging port in time.
    #[must_use]
    pub fn launch(exe: &Path, profile: &Path, log: &Path, extra: &[OsString]) -> Browser {
        std::fs::create_dir_all(profile).unwrap_or_else(|e| panic!("{}: {e}", profile.display()));
        let mut command = Command::new(exe);
        command
            .args([
                "--headless=new",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-background-networking",
                "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE localhost, EXCLUDE 127.0.0.1, EXCLUDE [::1]",
                "--disable-extensions",
                "--use-fake-ui-for-media-stream",
                "--use-fake-device-for-media-stream",
                "--autoplay-policy=no-user-gesture-required",
                // Nothing a test plays reaches the computer's speakers: pages still play and
                // analyse their audio, but the output is silent.
                "--mute-audio",
                // WebRTC to a peer on loopback (the fake realtime peer).
                "--allow-loopback-in-peer-connection",
                "--remote-debugging-port=0",
                "--enable-logging=stderr",
                "--v=0",
            ])
            .arg(format!("--user-data-dir={}", profile.display()))
            .args(extra);
        if cfg!(target_os = "linux") {
            // CI containers and Ubuntu 24.04's AppArmor rules leave no user
            // namespaces for Chrome's sandbox.
            command.arg("--no-sandbox");
        }
        let stderr = std::fs::File::create(log).unwrap_or_else(|e| panic!("{}: {e}", log.display()));
        let child = command
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr)
            .spawn()
            .unwrap_or_else(|e| panic!("cannot start {}: {e}", exe.display()));
        let mut browser = Browser { child: Some(child), port: 0, log: log.to_owned() };
        let active = profile.join("DevToolsActivePort");
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            if let Some(port) = std::fs::read_to_string(&active).ok().and_then(|t| t.lines().next()?.trim().parse().ok()) {
                browser.port = port;
                break;
            }
            if let Some(child) = browser.child.as_mut()
                && let Ok(Some(status)) = child.try_wait()
            {
                panic!("the browser exited at start ({status}); {}", browser.log_tail());
            }
            assert!(Instant::now() < deadline, "the browser did not open its debugging port in time; {}", browser.log_tail());
            std::thread::sleep(POLL);
        }
        browser
    }

    /// A `DevTools` session on the browser itself.
    fn root(&self) -> Result<Cdp, String> {
        let version = http(self.port, "GET", "/json/version")?;
        let url = version.get("webSocketDebuggerUrl").and_then(Value::as_str).ok_or("no browser debugger URL")?;
        Cdp::connect(url)
    }

    /// The browser's targets, as `/json/list` lists them.
    ///
    /// # Errors
    ///
    /// When the browser does not answer in time or answers what is not JSON.
    pub fn targets(&self) -> Result<Value, String> {
        http(self.port, "GET", "/json/list")
    }

    /// A `DevTools` session on the browser's page. A page that refuses the
    /// session or does not answer it (one closing, still listed) is passed
    /// over; a browser with no page that takes one is asked to open one,
    /// rather than waited on.
    ///
    /// # Panics
    ///
    /// When the browser has no page that takes a session and cannot open one
    /// in time. The message says what `/json/list` last answered, what
    /// attaching and opening a page answered, and how the browser's log ends.
    #[must_use]
    pub fn page(&self) -> Cdp {
        let started = Instant::now();
        let deadline = started + START_TIMEOUT;
        let mut attached = String::from("not tried");
        let mut opened = String::from("not tried");
        let mut last_open: Option<Instant> = None;
        loop {
            let listed = match self.targets() {
                Ok(list) => {
                    let pages = list.as_array().into_iter().flatten().filter(|t| t["type"] == "page");
                    for url in pages.filter_map(|t| t["webSocketDebuggerUrl"].as_str()) {
                        match Cdp::attach(url) {
                            Ok(cdp) => return cdp,
                            Err(e) => attached = e,
                        }
                    }
                    if last_open.is_none_or(|at| at.elapsed() >= OPEN_AGAIN) {
                        last_open = Some(Instant::now());
                        match self.open_page().and_then(|url| Cdp::attach(&url)) {
                            Ok(cdp) => return cdp,
                            Err(e) => opened = e,
                        }
                    }
                    targets(&list)
                }
                Err(e) => e,
            };
            assert!(
                Instant::now() < deadline,
                "the browser has no page after {:.1} s: /json/list answered {}; attaching to a page answered {attached}; opening one answered {opened}; {}",
                started.elapsed().as_secs_f64(),
                clip(&listed),
                self.log_tail()
            );
            std::thread::sleep(POLL);
        }
    }

    /// Opens a blank page and returns its debugger URL: `PUT /json/new`, else
    /// `Target.createTarget` on the browser's own session.
    fn open_page(&self) -> Result<String, String> {
        let by_http = match http(self.port, "PUT", "/json/new?about:blank") {
            Ok(target) => match target["webSocketDebuggerUrl"].as_str() {
                Some(url) => return Ok(url.to_owned()),
                None => format!("no debugger URL in {}", clip(&target.to_string())),
            },
            Err(e) => e,
        };
        let by_cdp = self.root().and_then(|mut root| root.call("Target.createTarget", json!({"url": "about:blank"})));
        match by_cdp {
            Ok(result) => match result["targetId"].as_str() {
                Some(id) => Ok(format!("ws://127.0.0.1:{}/devtools/page/{id}", self.port)),
                None => Err(format!("{by_http}; Target.createTarget answered {result}")),
            },
            Err(e) => Err(format!("{by_http}; {e}")),
        }
    }

    /// The last lines of the browser's log, for a failure message.
    fn log_tail(&self) -> String {
        let text = std::fs::read(&self.log).map_or_else(|_| String::new(), |b| String::from_utf8_lossy(&b).into_owned());
        let lines: Vec<&str> = text.lines().collect();
        let tail = lines[lines.len().saturating_sub(LOG_TAIL)..].join("\n");
        format!("its log ({}) ends:\n{tail}", self.log.display())
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else { return };
        if let Ok(mut root) = self.root() {
            let _ = root.call("Browser.close", json!({}));
        }
        let deadline = Instant::now() + EXIT_TIMEOUT;
        while Instant::now() < deadline {
            if !matches!(child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(POLL);
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// The targets of a `/json/list` answer as `type url` pairs, for a failure
/// message.
fn targets(list: &Value) -> String {
    match list.as_array() {
        Some(targets) => {
            let shown: Vec<String> =
                targets.iter().map(|t| format!("{} {}", t["type"].as_str().unwrap_or("?"), t["url"].as_str().unwrap_or("?"))).collect();
            format!("[{}]", shown.join(", "))
        }
        None => clip(&list.to_string()),
    }
}

/// At most 2000 characters of `text`, for a failure message.
fn clip(text: &str) -> String {
    match text.char_indices().nth(2000) {
        Some((at, _)) => format!("{}...", &text[..at]),
        None => text.to_owned(),
    }
}

/// A plain HTTP request for a `DevTools` JSON endpoint on loopback. A browser
/// that does not answer in [`REQUEST_TIMEOUT`] is an error, so a wait asks
/// again rather than spending its whole time on one request.
fn http(port: u16, method: &str, path: &str) -> Result<Value, String> {
    use std::io::{Read, Write};
    let mut stream = TcpStream::connect(("127.0.0.1", port)).map_err(|e| format!("{method} {path}: {e}"))?;
    stream.set_read_timeout(Some(REQUEST_TIMEOUT)).map_err(|e| e.to_string())?;
    write!(stream, "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .map_err(|e| format!("{method} {path}: {e}"))?;
    let parse = |head: &str, body: &str| {
        serde_json::from_str(body).map_err(|e| format!("{method} {path}: {} {e}: {}", head.lines().next().unwrap_or(""), clip(body)))
    };
    // Chrome keeps the connection open: read up to the body's length.
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let text = String::from_utf8_lossy(&bytes);
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length: Option<usize> = head
                .lines()
                .filter_map(|l| l.split_once(':'))
                .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, v)| v.trim().parse().ok());
            if length.is_some_and(|n| body.len() >= n) {
                return parse(head, body);
            }
        }
        let n = stream.read(&mut chunk).map_err(|e| format!("{method} {path}: {e}"))?;
        if n == 0 {
            let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
            return parse(head, body);
        }
        drop(text);
        bytes.extend_from_slice(&chunk[..n]);
    }
}

/// One `DevTools` protocol session (a browser or a page).
pub struct Cdp {
    ws: WebSocket<MaybeTlsStream<TcpStream>>,
    next: u64,
}

impl Cdp {
    fn connect(url: &str) -> Result<Cdp, String> {
        let (ws, _) = tungstenite::connect(url).map_err(|e| format!("{url}: {e}"))?;
        let mut cdp = Cdp { ws, next: 0 };
        cdp.set_timeout(CALL_TIMEOUT)?;
        Ok(cdp)
    }

    /// A session on a page that answers it: one closing can still be listed
    /// and take the connection, then refuse or drop the first call.
    fn attach(url: &str) -> Result<Cdp, String> {
        let mut cdp = Cdp::connect(url)?;
        cdp.set_timeout(REQUEST_TIMEOUT)?;
        cdp.call("Runtime.evaluate", json!({"expression": "1"})).map_err(|e| format!("{url}: {e}"))?;
        cdp.set_timeout(CALL_TIMEOUT)?;
        Ok(cdp)
    }

    fn set_timeout(&mut self, timeout: Duration) -> Result<(), String> {
        if let MaybeTlsStream::Plain(stream) = self.ws.get_ref() {
            stream.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Calls `method` and returns its result; events that arrive meanwhile
    /// are skipped.
    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next += 1;
        let id = self.next;
        let request = json!({"id": id, "method": method, "params": params}).to_string();
        self.ws.send(Message::text(request)).map_err(|e| format!("{method}: {e}"))?;
        let deadline = Instant::now() + CALL_TIMEOUT;
        while Instant::now() < deadline {
            let message = self.ws.read().map_err(|e| format!("{method}: {e}"))?;
            let Message::Text(text) = message else { continue };
            let Ok(reply) = serde_json::from_str::<Value>(text.as_str()) else { continue };
            if reply["id"] != id {
                continue;
            }
            if let Some(error) = reply.get("error") {
                return Err(format!("{method}: {error}"));
            }
            return Ok(reply["result"].clone());
        }
        Err(format!("{method}: no reply in time"))
    }

    /// Evaluates `expression` in the page (awaiting a promise) and returns
    /// its value as JSON.
    pub fn eval(&mut self, expression: &str) -> Result<Value, String> {
        let result = self.call("Runtime.evaluate", json!({"expression": expression, "returnByValue": true, "awaitPromise": true}))?;
        if let Some(exception) = result.get("exceptionDetails") {
            return Err(format!("{expression}: {exception}"));
        }
        Ok(result["result"]["value"].clone())
    }

    /// Runs `script` in every document the page loads from now on, before
    /// the document's own scripts, then loads `url`.
    pub fn open_with(&mut self, script: &str, url: &str) -> Result<(), String> {
        self.call("Page.enable", json!({}))?;
        self.call("Page.addScriptToEvaluateOnNewDocument", json!({"source": script}))?;
        let navigation = self.call("Page.navigate", json!({"url": url}))?;
        if let Some(reason) = navigation["errorText"].as_str().filter(|s| !s.is_empty()) {
            return Err(format!("Page.navigate: {reason}"));
        }
        Ok(())
    }
}

/// What breaks the Port OS desktop's type scale (`assets/brand/type.css`)
/// in the page: each visible piece of text whose size is not one of the
/// scale's levels (`--type-<level>-size`), is below 12px, or is not in the
/// UI or code face. Text inside `skip` (a selector), text that only a screen
/// reader reads or that is hidden from it, and icon glyphs (no letter or
/// digit) are left out. Empty when the page keeps to the scale.
///
/// # Panics
/// When the page cannot be read.
pub fn type_scale_problems(page: &mut Cdp, skip: &str) -> Vec<String> {
    let script = r##"((skip) => {
  const root = getComputedStyle(document.documentElement);
  const levels = {};
  for (const level of ["display", "title", "heading", "body", "label", "caption"]) {
    const size = parseFloat(root.getPropertyValue(`--type-${level}-size`));
    if (Number.isFinite(size)) levels[size] = level;
  }
  const faces = [root.getPropertyValue("--type-family"), root.getPropertyValue("--font-mono")]
    .map((f) => f.split(",")[0].trim().replace(/['"]/g, "").toLowerCase())
    .filter(Boolean);
  const problems = [];
  if (!Object.keys(levels).length) problems.push("the page has no type scale (type.css)");
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  const seen = new Set();
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const text = node.textContent.trim();
    const el = node.parentElement;
    if (!text || !/[\p{L}\p{N}]/u.test(text) || !el || seen.has(el)) continue;
    if (el.closest("script, style, [aria-hidden='true']") || (skip && el.closest(skip))) continue;
    const rects = [...el.getClientRects()];
    if (!rects.length || rects.every((r) => r.width <= 1 || r.height <= 1)) continue;
    const cs = getComputedStyle(el);
    if (cs.visibility !== "visible" || el.closest("[hidden]")) continue;
    seen.add(el);
    const size = parseFloat(cs.fontSize);
    const face = cs.fontFamily.split(",")[0].trim().replace(/['"]/g, "").toLowerCase();
    const what = `${el.tagName.toLowerCase()}${el.id ? "#" + el.id : ""}${el.className && typeof el.className === "string" ? "." + el.className.trim().split(/\s+/).join(".") : ""} "${text.slice(0, 40)}"`;
    if (!(size in levels)) problems.push(`${what} is ${size}px, not a level of the scale (${Object.keys(levels).join(", ")})`);
    if (size < 12) problems.push(`${what} is ${size}px, below 12px`);
    if (!faces.includes(face)) problems.push(`${what} is in ${cs.fontFamily}, not ${faces.join(" or ")}`);
  }
  return problems;
})"##;
    let value = page.eval(&format!("{script}({})", json!(skip))).unwrap_or_else(|e| panic!("the type scale: {e}"));
    value.as_array().unwrap_or_else(|| panic!("the type scale: {value}")).iter().filter_map(|p| p.as_str().map(str::to_owned)).collect()
}

/// What the error card (`assets/brand/error-card.css`, `errors.js`) at
/// `selector` shows, as JSON:
///
/// - `hidden`, `role`, `heading` (the title's element) and `title`;
/// - `code` (or `null`), `code_size` (its font size, px) and `code_below`
///   (whether it sits below the paragraph, at the card's left edge, not
///   under the title);
/// - `what` and `fix`, and `paragraphs`, how many paragraphs say them;
/// - `detail`, the raw message behind Details (`null` without one), and
///   `details_open`;
/// - `actions`, the buttons shown at the bottom (in order), `last`, whether
///   they are in the card's last part, and `right_gap`, how far the last
///   one's right edge is from the card's right padding (0 when it is
///   right-aligned);
/// - `dismiss`: `null`, or the x's `label`, `top_gap` (from the title's
///   top) and `right_gap` (from the card's right padding).
///
/// # Panics
/// When the page cannot be read.
pub fn error_card(page: &mut Cdp, selector: &str) -> Value {
    let script = r#"((selector) => {
  const card = document.querySelector(selector);
  if (!card) return null;
  const part = (cls) => card.querySelector(`.${cls}`);
  const shown = (e) => !!e && !e.hidden && e.getClientRects().length > 0;
  const say = (cls) => (shown(part(cls)) ? part(cls).textContent.trim() : null);
  const buttons = [...card.querySelectorAll(".error-card-actions button")].filter(shown);
  const cs = getComputedStyle(card);
  const box = card.getBoundingClientRect();
  const last = buttons[buttons.length - 1];
  // The padding's inner edges, inside a scrollbar when the card scrolls.
  const left = box.left + card.clientLeft + parseFloat(cs.paddingLeft);
  const inner = box.left + card.clientLeft + card.clientWidth - parseFloat(cs.paddingRight);
  const parts = [...card.children].filter(shown);
  const title = part("error-card-title");
  const code = part("error-card-code");
  const text = part("error-card-text");
  const x = part("error-card-close");
  const more = part("error-card-more");
  const r = (e) => e.getBoundingClientRect();
  return {
    hidden: card.hidden || !card.getClientRects().length,
    role: card.getAttribute("role"),
    heading: title ? title.tagName : null,
    title: say("error-card-title"),
    code: shown(code) ? code.querySelector("code").textContent : null,
    code_size: shown(code) ? parseFloat(getComputedStyle(code.querySelector("code")).fontSize) : null,
    code_below: shown(code) && shown(text) ? r(code).top >= r(text).bottom && Math.round(r(code).left - left) === 0 : null,
    what: say("error-card-what"),
    fix: say("error-card-fix"),
    paragraphs: [...card.querySelectorAll("p")].filter((p) => shown(p) && !p.classList.contains("error-card-raw")).length,
    detail: part("error-card-raw") && shown(more) ? part("error-card-raw").textContent : null,
    details_open: shown(more) ? more.getAttribute("aria-expanded") === "true" && shown(part("error-card-raw")) : null,
    actions: buttons.map((b) => b.textContent.trim()),
    last: parts.length > 0 && !!parts[parts.length - 1].querySelector(".error-card-actions"),
    right_gap: last ? Math.round(inner - r(last).right) : null,
    dismiss: shown(x)
      ? { label: x.getAttribute("aria-label"), top_gap: Math.round(r(x).top - r(title).top), right_gap: Math.round(inner - r(x).right) }
      : null,
  };
})"#;
    page.eval(&format!("{script}({})", json!(selector))).unwrap_or_else(|e| panic!("the error card {selector}: {e}"))
}

/// Saves the page as `<name>.png` in the folder `PORTOS_SCREENSHOTS` names,
/// if it is set (to look at a window by eye; tests check what they need).
/// With `size`, the page is that size for the shot and its own size again
/// after it.
///
/// # Panics
/// When the page cannot be captured or the file cannot be written.
pub fn screenshot(page: &mut Cdp, name: &str, size: Option<(u32, u32)>) {
    use base64::Engine as _;
    let Some(dir) = std::env::var_os("PORTOS_SCREENSHOTS") else { return };
    if let Some((width, height)) = size {
        page.call("Emulation.setDeviceMetricsOverride", json!({"width": width, "height": height, "deviceScaleFactor": 1, "mobile": false}))
            .unwrap_or_else(|e| panic!("the screenshot {name}: {e}"));
        // Laid out at that size before the shot.
        page.eval("new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))")
            .unwrap_or_else(|e| panic!("the screenshot {name}: {e}"));
    }
    let shot = page.call("Page.captureScreenshot", json!({"format": "png"})).unwrap_or_else(|e| panic!("the screenshot {name}: {e}"));
    if size.is_some() {
        page.call("Emulation.clearDeviceMetricsOverride", json!({})).unwrap_or_else(|e| panic!("the screenshot {name}: {e}"));
    }
    let png = base64::engine::general_purpose::STANDARD
        .decode(shot["data"].as_str().unwrap_or_default())
        .unwrap_or_else(|e| panic!("the screenshot {name}: {e}"));
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{}: {e}", Path::new(&dir).display()));
    std::fs::write(Path::new(&dir).join(format!("{name}.png")), png).unwrap_or_else(|e| panic!("the screenshot {name}: {e}"));
}
