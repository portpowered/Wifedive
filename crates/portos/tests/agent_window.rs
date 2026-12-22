//! The droid's page at any window size, end to end with fakes: a daemon runs
//! the droid (no window) on `portos-fake-codex` with the tests' fake
//! character pack, and its avatar page runs in headless Chrome or Edge with
//! the window's frame and grips (`window.js`, `resize.js`) added as
//! `portos-avatar` adds them, and a `window.ipc` that records what the page
//! asks of the window. The test plays the window: it sets the viewport to
//! the size the page asked for.
//!
//! - The page tells the window the character's shapes (its framing).
//! - Short, default and tall windows at the same width: the character's
//!   scale and top stay, and the window shows more of it as it grows.
//! - A corner drag keeps the window's shape and the character's framing,
//!   scaled; the bottom edge changes only the height and the framing.
//!   Ctrl+= asks for a larger window.
//! - At the smallest, default, widest and tallest sizes nothing overflows
//!   (no scrollbars), there is no status pill or dot, the window's buttons
//!   and grips are inside the window, a long subtitle refits beside the call
//!   button (left of it, on its row, never over it), a Japanese one with its
//!   readings as ruby, and a surface with more than fits scrolls inside its
//!   panel.
//! - A VRM character (a generated model: a red head, a blue torso) is never
//!   blank while the bottom edge, the corner grips (real mouse drags) and
//!   the zoom keys resize the window, keeps its size as the bottom edge
//!   moves, and at the shortest window shows its head down to the chin and
//!   none of its torso.
//!
//! With no browser, the test fails in CI (`CI` set) and is skipped
//! elsewhere. Needs `cargo build --workspace` first.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use portos_agent::window_size::{self, Bounds, DEFAULT, Request, Size};
use portos_testkit::browser::{self, Browser, Cdp};
use portos_testkit::{TestHome, workspace_bin};
use serde_json::{Value, json};

const PORTOS: &str = env!("CARGO_BIN_EXE_portos");
const FRAME: &str = include_str!("../../portos-agent/assets/window.js");
const RESIZE: &str = include_str!("../../portos-agent/assets/resize.js");
const BASIC: &str = "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json";

/// Before the page's own scripts: the window's `ipc`, recording.
const IPC: &str = "window.__sent = []; window.ipc = { postMessage: (m) => window.__sent.push(m) };";

fn portos(home: &Path) -> Command {
    let mut c = Command::new(PORTOS);
    c.arg("--home").arg(home).env("PORTOS_LOG", "warn");
    c
}

fn run(home: &Path, args: &[&str]) -> Output {
    portos(home).args(args).stdin(Stdio::null()).output().unwrap()
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

struct Kill(Child);

impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for<T>(within: Duration, what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + within;
    loop {
        if let Some(v) = check() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The tests' fake character pack (`portos-agent/tests/fixtures/character`):
/// a 300 x 400 frame, its crop 200 wide from 20 down, its chin at a
/// quarter of the way down and its figure to the bottom.
fn fixture_pack() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-agent/tests/fixtures/character")
}

/// A home with the droid on the fake Codex and the fake character: no
/// window, no voice, no wake word.
fn home_with_droid() -> TestHome {
    let th = TestHome::new();
    let pack = th.home.instance_data_dir("agent").join(portos_agent::character::DATA_DIR);
    std::fs::create_dir_all(pack.parent().unwrap()).unwrap();
    portos_agent::character::install(&portos_agent::character::check(&fixture_pack()).unwrap(), &pack).unwrap();
    install_droid(&th, &format!("character = {}\n", toml::Value::String(pack.display().to_string())));
    th
}

/// A home with the droid on the fake Codex and `model` as its VRM character.
fn home_with_vrm(model: &[u8]) -> TestHome {
    let th = TestHome::new();
    let file = th.path().join("figure.vrm");
    std::fs::write(&file, model).unwrap();
    install_droid(&th, &format!("vrm = {}\n", toml::Value::String(file.display().to_string())));
    th
}

/// Installs the droid in `th`, with `character` (its character's line of
/// config).
fn install_droid(th: &TestHome, character: &str) {
    let rel = th.path().join("agent-release");
    std::fs::create_dir_all(rel.join("bin")).unwrap();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-agent/plugin");
    for f in ["plugin.toml", "config.schema.json"] {
        std::fs::copy(src.join(f), rel.join(f)).unwrap();
    }
    let exe = format!("portos-agent-worker{}", std::env::consts::EXE_SUFFIX);
    std::fs::copy(workspace_bin("portos-agent-worker"), rel.join("bin").join(exe)).unwrap();
    let o = run(th.path(), &["plugin", "install", "--from", rel.to_str().unwrap()]);
    assert!(o.status.success(), "{}", text(&o));
    let q = |p: &Path| toml::Value::String(p.display().to_string()).to_string();
    let body = format!(
        "schema_version = 1\n[instance]\nid = \"agent\"\nplugin = \"agent\"\nversion = \"0.1.0\"\n[config]\navatar = \"none\"\n\
         voice = \"off\"\nwake_engine = \"off\"\ncodex_path = {}\nportos_path = {}\n{character}",
        q(&workspace_bin("portos-fake-codex")),
        q(Path::new(PORTOS)),
    );
    std::fs::write(th.home.instances_dir().join("agent.toml"), body).unwrap();
}

fn start_daemon(home: &Path) -> Kill {
    let log = std::fs::File::create(home.join("daemon.log")).unwrap();
    let child =
        portos(home).arg("daemon").env("PORTOS_LOG", "info").stdin(Stdio::null()).stdout(Stdio::null()).stderr(log).spawn().unwrap();
    let d = Kill(child);
    wait_for(Duration::from_secs(60), "the daemon", || {
        let o = run(home, &["--no-ephemeral", "--json", "status"]);
        let v: Value = serde_json::from_slice(&o.stdout).ok()?;
        (v["starting"] == false && v["instances"]["ready"] == v["instances"]["configured"]).then_some(())
    });
    d
}

fn sent(page: &mut Cdp) -> Vec<String> {
    let v = page.eval("window.__sent.splice(0)").unwrap();
    v.as_array().unwrap().iter().filter_map(|m| m.as_str().map(str::to_owned)).collect()
}

/// The window resized to `w` x `h`; returns the character's framing once
/// the page has told it the new size: `scale`, `x`, `y` and `shows`.
/// The stage is the window, unless a surface sits beside the character.
fn resize(page: &mut Cdp, w: u32, h: u32) -> Value {
    let before = page.eval("window.fakeCharacter.resized").unwrap();
    page.call("Emulation.setDeviceMetricsOverride", json!({"width": w, "height": h, "deviceScaleFactor": 1, "mobile": false})).unwrap();
    wait_for(Duration::from_secs(10), &format!("the character at {w} x {h}"), || {
        let c = page.eval("({ c: window.fakeCharacter, w: innerWidth, h: innerHeight })").ok()?;
        (c["w"] == w && c["h"] == h && c["c"]["resized"] != before && c["c"]["size"][1] == h).then(|| c["c"]["fit"].clone())
    })
}

/// What must hold at any size: no scrollbars, no status pill or dot, the
/// window's buttons and grips inside the window, the call button in the
/// bottom-right corner and off the grips, and a subtitle that fits, on the
/// call button's row to its left, never over it.
const LAYOUT: &str = r##"
(() => {
  const problems = [];
  const W = innerWidth, H = innerHeight;
  for (const el of [document.documentElement, document.body]) {
    if (el.scrollWidth > el.clientWidth || el.scrollHeight > el.clientHeight) {
      problems.push(`${el.tagName} overflows: ${el.scrollWidth} x ${el.scrollHeight} in ${el.clientWidth} x ${el.clientHeight}`);
    }
  }
  const inside = (name, el) => {
    if (!el) return problems.push(`${name}: missing`);
    const r = el.getBoundingClientRect();
    if (r.left < 0 || r.top < 0 || r.right > W || r.bottom > H) problems.push(`${name} is outside the window: ${JSON.stringify(r)}`);
  };
  // No status pill, badge or dot: the call button says where the call is.
  if (document.getElementById("status")) problems.push("a status pill is on the page");
  for (const el of document.querySelectorAll("body *")) {
    const before = getComputedStyle(el, "::before");
    const r = el.getBoundingClientRect();
    const dot = (w, h, radius) => w > 0 && w <= 12 && Math.abs(w - h) < 1 && radius !== "0px";
    if (before.content !== "none" && before.content !== "normal" && dot(parseFloat(before.width), parseFloat(before.height), before.borderRadius) && before.display !== "none") {
      problems.push(`a status dot: ${el.tagName}#${el.id}.${el.className}::before`);
    }
    if (el.matches(".dot, .badge, [class*='status-dot']") && r.width > 0) problems.push(`a status badge: ${el.tagName}.${el.className}`);
  }
  inside("the close button", document.querySelector("#droid-frame button.close"));
  inside("the minimize button", document.querySelector("#droid-frame button.minimize"));
  for (const g of document.querySelectorAll(".droid-grip")) inside(`the ${g.dataset.dir} grip`, g);
  const call = document.querySelector("#call, .call-button, [data-call]");
  if (call) {
    inside("the call button", call);
    // In the bottom-right corner (off the character's face), clear of the
    // corner's resize grip.
    const r = call.getBoundingClientRect();
    if (Math.abs(W - r.right - 16) > 1 || Math.abs(H - r.bottom - 16) > 1) {
      problems.push(`the call button is not in the bottom-right corner: ${JSON.stringify(r)} in ${W} x ${H}`);
    }
    for (const g of document.querySelectorAll(".droid-grip")) {
      const q = g.getBoundingClientRect();
      if (r.left < q.right && q.left < r.right && r.top < q.bottom && q.top < r.bottom) problems.push(`the call button covers the ${g.dataset.dir} grip`);
    }
  }
  const sub = document.getElementById("subtitle");
  inside("the subtitle", sub);
  // On the call button's row, to its left: not above it, never over it,
  // and centred on its middle while it is no taller than the button's row.
  if (call && sub.textContent) {
    const c = call.getBoundingClientRect(), s = sub.getBoundingClientRect();
    if (s.right > c.left - 4) problems.push(`the subtitle is not left of the call button: ${JSON.stringify(s)} and ${JSON.stringify(c)}`);
    if (s.bottom <= c.top || s.top >= c.bottom) problems.push(`the subtitle is not on the call button's row: ${JSON.stringify(s)} and ${JSON.stringify(c)}`);
    if (s.left < c.right && c.left < s.right && s.top < c.bottom && c.top < s.bottom) problems.push("the subtitle overlaps the call button");
    const middle = (r) => (r.top + r.bottom) / 2;
    if (s.height <= 64 && Math.abs(middle(s) - middle(c)) > 1) problems.push(`the subtitle is not centred on the call button: ${middle(s)} vs ${middle(c)}`);
    if (s.height > 64 && Math.abs(H - s.bottom - 8) > 1) problems.push(`a tall subtitle does not grow up from 8px above the bottom: ${JSON.stringify(s)}`);
  }
  const size = parseFloat(getComputedStyle(sub).fontSize);
  // Between the title's size and 1.5 times it; down to the body's only
  // where the line would not fit the window otherwise.
  if (!(size >= 14 && size <= 30)) problems.push(`the subtitle's type is ${size}px`);
  const row = size * (sub.classList.contains("ruby") ? 1.9 : 1.3);
  if (size < 20 && sub.getBoundingClientRect().top > 8 + 2 * row) problems.push(`the subtitle's type is ${size}px with room above it`);
  const fits = (sub.clientHeight - 16) / row;
  if (size > 20 && fits > 2.3) problems.push(`the subtitle takes ${fits.toFixed(1)} rows at ${size}px`);
  return problems;
})()
"##;

fn check_layout(page: &mut Cdp, w: u32, h: u32) {
    let problems = page.eval(LAYOUT).unwrap();
    let problems: Vec<&str> = problems.as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(problems.is_empty(), "at {w} x {h}:\n{}", problems.join("\n"));
}

/// Fails unless every piece of text the page shows is at a level of the
/// desktop's type scale (`assets/brand/type.css`), 12px or more, in the UI
/// face. The subtitle fits its own size between the title's and 1.5 times
/// it, or down to the body's in a window too small for it (`LAYOUT` checks
/// it).
fn keeps_to_the_type_scale(page: &mut Cdp, at: &str) {
    let problems = browser::type_scale_problems(page, "#subtitle");
    assert!(problems.is_empty(), "{at}:\n{}", problems.join("\n"));
}

fn num(v: &Value, key: &str) -> f64 {
    v[key].as_f64().unwrap_or_else(|| panic!("{key} in {v}"))
}

/// The page's size request `size:<dir>:...` as numbers.
fn asked(messages: &[String], dir: &str) -> Vec<f64> {
    let m = messages.iter().find(|m| m.starts_with(&format!("size:{dir}:"))).unwrap_or_else(|| panic!("no size:{dir} in {messages:?}"));
    m.split(':').skip(2).map(|p| p.parse().unwrap()).collect()
}

fn drag(page: &mut Cdp, dir: &str, dx: f64, dy: f64) -> Vec<String> {
    sent(page);
    let js = format!(
        r#"(async () => {{
          const g = document.querySelector('.droid-grip.{dir}');
          const at = (type, x, y) => g.dispatchEvent(new PointerEvent(type, {{ bubbles: true, cancelable: true, pointerId: 3, button: 0, buttons: 1, screenX: x, screenY: y }}));
          at("pointerdown", 500, 500);
          at("pointermove", 500 + {dx}, 500 + {dy});
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          at("pointerup", 500 + {dx}, 500 + {dy});
          return true;
        }})()"#
    );
    page.eval(&js).unwrap();
    sent(page)
}

#[test]
#[allow(clippy::too_many_lines)] // one story, read top to bottom
fn the_page_frames_the_character_at_any_size() {
    let Some(exe) = browser::find_or_skip("the_page_frames_the_character_at_any_size") else { return };
    let th = home_with_droid();
    let h = th.path();
    let _daemon = start_daemon(h);
    let url = std::fs::read_to_string(th.home.instance_data_dir("agent").join("avatar-url")).unwrap();
    let browser = Browser::launch(&exe, &h.join("browser-profile"), &h.join("browser.log"), &[]);
    let mut page = browser.page();
    page.call("Emulation.setDeviceMetricsOverride", json!({"width": 360, "height": 480, "deviceScaleFactor": 1, "mobile": false})).unwrap();
    page.open_with(&[IPC, FRAME, RESIZE].join("\n"), url.trim()).unwrap();
    wait_for(Duration::from_secs(30), "the character", || {
        page.eval("document.body && document.body.dataset.character === 'ready'").ok()?.as_bool()?.then_some(())
    });

    // The window learns the character's shapes: from its chin (100 px of
    // art down, less the crop's 20, over the crop's 200 wide) to its end.
    let messages = wait_for(Duration::from_secs(10), "the character's shapes", || {
        let m = page.eval("window.__sent.slice()").ok()?;
        m.as_array()?.iter().any(|m| m.as_str().is_some_and(|m| m.starts_with("aspect:"))).then_some(m)
    });
    assert!(messages.as_array().unwrap().iter().any(|m| m == "aspect:0.4000:1.9000"), "{messages}");
    sent(&mut page);

    // Short, default and tall at the same width: the same scale and top,
    // and more of the character as the window grows.
    let short = resize(&mut page, 360, 300);
    let default = resize(&mut page, 360, 480);
    let tall = resize(&mut page, 360, 684);
    let resized = page.eval("window.fakeCharacter.resized").unwrap().as_u64().unwrap();
    assert!(resized >= 3, "the character's resize() ran: {resized}");
    for f in [&short, &default, &tall] {
        assert!((num(f, "scale") - 1.8).abs() < 1e-9, "the width sets the scale: {f}");
        assert!((num(f, "y") + 36.0).abs() < 1e-9, "the crop's top stays at the window's top: {f}");
        assert!((num(f, "x") + 90.0).abs() < 1e-9, "the crop centred across: {f}");
    }
    let shows: Vec<f64> = [&short, &default, &tall].iter().map(|f| num(f, "shows")).collect();
    assert!(shows[0] < shows[1] && shows[1] < shows[2], "taller shows more: {shows:?}");
    assert!((shows[2] - 1.0).abs() < 1e-9, "the tallest shows down to the figure's end: {shows:?}");
    // Shorter than the face: the character scales down to keep it.
    let squat = resize(&mut page, 360, 100);
    assert!((num(&squat, "scale") - 100.0 / 80.0).abs() < 1e-9, "the face stays in view: {squat}");

    // A corner drag keeps the shape, so the framing; the bottom edge keeps
    // the width (the scale) and changes the framing.
    resize(&mut page, 360, 480);
    let m = drag(&mut page, "se", 36.0, 48.0);
    let want = asked(&m, "se");
    assert!((want[1] / want[0] - 480.0 / 360.0).abs() < 0.01, "the same shape: {m:?}");
    assert_eq!(m.last().map(String::as_str), Some("size:end"), "{m:?}");
    assert!((want[0] - 396.0).abs() < 0.5 && (want[1] - 528.0).abs() < 0.5, "36 x 48 px along the diagonal is 10% larger: {m:?}");
    let scaled = resize(&mut page, 396, 528);
    assert!((num(&scaled, "shows") - num(&default, "shows")).abs() < 0.01, "the same framing: {scaled} {default}");
    assert!(num(&scaled, "scale") > num(&default, "scale"), "larger: {scaled}");
    let m = drag(&mut page, "sw", 36.0, -48.0);
    let want = asked(&m, "sw");
    assert!(want[0] < 396.0 && (want[1] / want[0] - 480.0 / 360.0).abs() < 0.01, "the bottom-left grip dragged right shrinks it: {m:?}");
    resize(&mut page, 360, 480);
    let m = drag(&mut page, "s", 0.0, 120.0);
    let want = asked(&m, "s");
    assert_eq!(want, [600.0], "{m:?}");
    let framed = resize(&mut page, 360, 600);
    assert!((num(&framed, "scale") - num(&default, "scale")).abs() < 1e-9, "the same scale: {framed}");
    assert!(num(&framed, "shows") > num(&default, "shows"), "more of the body: {framed}");
    assert!(!m.iter().any(|m| m == "drag"), "no window drag: {m:?}");
    page.eval("document.body.dispatchEvent(new KeyboardEvent('keydown', { key: '=', ctrlKey: true, bubbles: true, cancelable: true }))")
        .unwrap();
    assert_eq!(sent(&mut page), ["zoom:in"]);

    // The longest subtitle captions.js shows (84 characters: two rows of
    // 42), and a surface with more than fits.
    let line = "The kitchen light is off, the hall light is at forty percent; the porch is on later.";
    assert_eq!(line.chars().count(), 84);
    page.eval(&format!("const s = document.getElementById('subtitle'); s.textContent = {}; s.classList.add('shown'); true", json!(line)))
        .unwrap();
    let rows: Vec<Value> = (0..14).map(|i| json!({"id": format!("t{i}"), "component": "Text", "text": format!("Line {i}")})).collect();
    let mut components =
        vec![json!({"id": "root", "component": "Column", "children": (0..14).map(|i| format!("t{i}")).collect::<Vec<_>>()})];
    components.extend(rows);
    let card = json!({"surfaceId": "long", "a2ui": [
        {"version": "1.0", "createSurface": {"surfaceId": "long", "catalogId": BASIC}},
        {"version": "1.0", "updateComponents": {"surfaceId": "long", "components": components}},
    ]});
    let o = run(
        h,
        &[
            "--no-ephemeral",
            "--json",
            "devices",
            "control",
            "agent/assistant",
            "generative-ui",
            "show-surface",
            "--body",
            &card.to_string(),
        ],
    );
    assert!(o.status.success(), "{}", text(&o));
    wait_for(Duration::from_secs(20), "the surface", || {
        page.eval("!!document.querySelector('#a2ui:not([hidden]) [data-a2ui-id=\"t13\"]')").ok()?.as_bool()?.then_some(())
    });

    // The smallest, the default, the widest (short and tall) and the tallest.
    for (w, h) in [(240, 200), (360, 480), (900, 450), (900, 1600), (240, 600)] {
        resize(&mut page, w, h);
        check_layout(&mut page, w, h);
        keeps_to_the_type_scale(&mut page, &format!("at {w} x {h}"));
        let panel = page
            .eval(
                "(() => { const p = document.getElementById('a2ui').getBoundingClientRect(); const b = document.querySelector('.a2ui-body'); \
                 return { bottom: p.bottom, right: p.right, scrolls: b.scrollHeight > b.clientHeight, overflow: getComputedStyle(b).overflowY }; })()",
            )
            .unwrap();
        assert!(num(&panel, "bottom") <= f64::from(h) && num(&panel, "right") <= f64::from(w), "the surface fits at {w} x {h}: {panel}");
        if h <= 480 {
            assert_eq!(
                (&panel["scrolls"], &panel["overflow"]),
                (&json!(true), &json!("auto")),
                "the surface scrolls at {w} x {h}: {panel}"
            );
        }
    }
    // The window's ⋯ menu, open, keeps to it too.
    page.eval("document.querySelector('#droid-frame button.menu').click()").unwrap();
    wait_for(Duration::from_secs(5), "the menu", || {
        page.eval("!document.getElementById('droid-menu').hidden").ok()?.as_bool()?.then_some(())
    });
    keeps_to_the_type_scale(&mut page, "with the menu open");
    page.eval("document.querySelector('#droid-frame button.menu').click()").unwrap();

    // A click the droid does not take: the error card says why and what to
    // do in one paragraph, its code small at the bottom left, Try again at
    // its bottom right and an x to dismiss it at its top right, at any size.
    page.eval(WAKE_REFUSED).unwrap();
    page.eval("window.__wake = { status: 409, body: \"Codex isn't ready\" }; document.getElementById('call').click(); true").unwrap();
    let card = wait_for(Duration::from_secs(10), "the error card", || {
        let card = browser::error_card(&mut page, "#problem");
        (card["hidden"] == false).then_some(card)
    });
    assert_eq!(card["role"], "alert", "{card}");
    assert_eq!(card["heading"], "H2", "{card}");
    assert_eq!(card["title"], "The droid isn't ready", "{card}");
    assert_eq!(card["code"], "AGENT_NOT_READY", "{card}");
    assert_eq!(card["what"], "Codex, which the droid thinks with, isn't running.", "{card}");
    assert_eq!(card["fix"], "Try again. If it keeps failing, run portos agent doctor to see why.", "{card}");
    assert_eq!(card["detail"], "Codex isn't ready", "{card}");
    assert_eq!(card["paragraphs"], 1, "{card}");
    assert_eq!((&card["code_size"], &card["code_below"]), (&json!(12), &json!(true)), "the code, small, at the bottom left: {card}");
    assert_eq!(card["actions"], json!(["Try again"]), "{card}");
    assert_eq!((&card["last"], &card["right_gap"]), (&json!(true), &json!(0)), "Try again, at the bottom right: {card}");
    assert_dismiss_at_top_right(&card);
    for (w, h) in [(240, 200), (360, 480), (900, 450)] {
        resize(&mut page, w, h);
        check_layout(&mut page, w, h);
        keeps_to_the_type_scale(&mut page, &format!("the error card at {w} x {h}"));
        let card = browser::error_card(&mut page, "#problem");
        assert_eq!(card["right_gap"], 0, "Try again, at the bottom right at {w} x {h}: {card}");
        assert_dismiss_at_top_right(&card);
    }
    // Try again asks again; the droid not answering is another card.
    page.eval("window.__wake = { status: 500, body: '' }; document.getElementById('problem-retry').click(); true").unwrap();
    let card = wait_for(Duration::from_secs(10), "the second card", || {
        let card = browser::error_card(&mut page, "#problem");
        (card["code"] == "DROID_UNREACHABLE").then_some(card)
    });
    assert_eq!(page.eval("window.__wakes").unwrap(), 2, "Try again is a wake");
    assert_eq!(card["title"], "Couldn't reach the droid", "{card}");
    assert_eq!(card["detail"], "the droid's page server answered 500", "{card}");
    the_choose_a_screen_card_asks_the_tray(&mut page);
    // The surface put away, the card on its own, as the user sees it.
    page.eval("document.querySelector('.a2ui-dismiss').click(); true").unwrap();
    for (w, h) in [(360, 480), (240, 200)] {
        resize(&mut page, w, h);
        browser::screenshot(&mut page, &format!("error-card-droid-{w}x{h}"), None);
    }
    page.eval("document.getElementById('problem').scrollTop = 1e6; true").unwrap();
    browser::screenshot(&mut page, "error-card-droid-240x200-scrolled", None);
    // The x is a button the keyboard reaches; Escape dismisses the card,
    // and the call button has the focus.
    page.eval("document.getElementById('problem-dismiss').focus(); true").unwrap();
    assert_eq!(page.eval("document.activeElement.getAttribute('aria-label')").unwrap(), "Dismiss");
    escape(&mut page);
    assert_eq!(browser::error_card(&mut page, "#problem")["hidden"], true, "Escape dismisses the card");
    assert_eq!(page.eval("document.activeElement.id").unwrap(), "call");
    // The x, clicked, dismisses it too.
    page.eval("document.getElementById('call').click(); true").unwrap();
    wait_for(Duration::from_secs(10), "the card again", || (browser::error_card(&mut page, "#problem")["hidden"] == false).then_some(()));
    page.eval("document.getElementById('problem-dismiss').click(); true").unwrap();
    assert_eq!(browser::error_card(&mut page, "#problem")["hidden"], true, "the x dismisses the card");
    assert_eq!(page.eval("document.activeElement.id").unwrap(), "call");

    // A Japanese subtitle with the readings the worker finds for it (`POST
    // /v1/readings`), drawn as the page draws it (captions.js): furigana as
    // ruby above the kanji, none over the kana or digits, beside the call
    // button at any size.
    let draw = |page: &mut Cdp, line: &str| {
        page.eval(&format!(
            r#"(async () => {{
              const text = {};
              const t = new URLSearchParams(location.search).get("t");
              const r = await fetch(`/v1/readings?t=${{t}}`, {{ method: "POST", body: text }});
              const s = document.getElementById("subtitle");
              DroidCaptions.renderLine(s, text, await r.json());
              s.classList.add("shown");
              dispatchEvent(new Event("resize"));
              return {{ lang: s.lang, rt: Array.from(s.querySelectorAll("rt"), (rt) => rt.textContent) }};
            }})()"#,
            json!(line)
        ))
        .unwrap()
    };
    page.eval("document.activeElement.blur(); true").unwrap();
    let drawn = draw(&mut page, "今日は家で寿司を食べます。東京タワーは333メートルです。");
    assert_eq!(drawn, json!({"lang": "ja", "rt": ["きょう", "いえ", "すし", "た", "とうきょう"]}));
    for (w, h) in [(360, 480), (240, 200), (900, 450), (240, 600)] {
        resize(&mut page, w, h);
        check_layout(&mut page, w, h);
    }
    browser::screenshot(&mut page, "subtitle-ruby-360x480", Some((360, 480)));
    // A short one, one row centred on the call button.
    assert_eq!(draw(&mut page, "今日は寿司です。")["rt"], json!(["きょう", "すし"]));
    for (w, h) in [(360, 480), (240, 200)] {
        resize(&mut page, w, h);
        check_layout(&mut page, w, h);
    }
    resize(&mut page, 640, 480);
    check_layout(&mut page, 640, 480);
    browser::screenshot(&mut page, "subtitle-ruby-short-640x480", None);
}

/// The card's x, named Dismiss, sits at its top right, level with the
/// title's first line.
/// No screen granted (Wifedive CX B6): the refusal's typed reason picks the card, whose Screen...
/// asks the tray for Droid settings at the screen; a tray that is not running says so.
fn the_choose_a_screen_card_asks_the_tray(page: &mut Cdp) {
    page.eval(TRAY_ANSWERS).unwrap();
    page.eval("window.__wake = { status: 409, body: '[DISPLAY_GRANT_REQUIRED] no screen is granted' }; document.getElementById('problem-retry').click(); true")
        .unwrap();
    let card = wait_for(Duration::from_secs(10), "the Choose a screen card", || {
        let card = browser::error_card(page, "#problem");
        (card["code"] == "DISPLAY_GRANT_REQUIRED").then_some(card)
    });
    assert_eq!(card["title"], "Choose a screen", "{card}");
    assert_eq!(card["detail"], "no screen is granted", "{card}");
    assert_eq!(card["actions"], json!(["Screen…", "Try again"]), "{card}");
    page.eval("document.getElementById('problem-screen').click(); true").unwrap();
    wait_for(Duration::from_secs(5), "Screen... to ask the tray", || {
        (page.eval("JSON.stringify(window.__tray)").ok()? == json!("[\"screen\"]")).then_some(())
    });
    wait_for(Duration::from_secs(5), "Screen... to say why", || {
        (page.eval("document.getElementById('problem-screen').title").ok()? == json!("the Port OS tray is not running")).then_some(())
    });
    page.eval("window.__wake = { status: 409, body: \"Codex isn't ready\" }; document.getElementById('problem-retry').click(); true")
        .unwrap();
    wait_for(Duration::from_secs(10), "the next card", || {
        (browser::error_card(page, "#problem")["code"] == "AGENT_NOT_READY").then_some(())
    });
    assert_eq!(page.eval("document.getElementById('problem-screen').hidden").unwrap(), true, "Screen... is for B6 only");
}

fn assert_dismiss_at_top_right(card: &Value) {
    let x = &card["dismiss"];
    assert_eq!((&x["label"], &x["top_gap"]), (&json!("Dismiss"), &json!(0)), "the x, level with the title: {card}");
    let right = x["right_gap"].as_i64().unwrap_or_else(|| panic!("the x: {card}"));
    assert!((-6..=0).contains(&right), "the x, at the right edge: {card}");
}

/// Presses Escape in the page, as the keyboard does.
fn escape(page: &mut Cdp) {
    for kind in ["keyDown", "keyUp"] {
        page.call("Input.dispatchKeyEvent", json!({"type": kind, "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27})).unwrap();
    }
}

/// Answers the page's `POST /v1/wake` as `window.__wake` says (`{status,
/// body}`), counting them in `window.__wakes`.
const WAKE_REFUSED: &str = r"
window.__wakes = 0;
const realFetch = window.fetch;
window.fetch = (url, options) => {
  if (window.__wake && String(url).includes('/v1/wake')) {
    window.__wakes += 1;
    return Promise.resolve(new Response(window.__wake.body, { status: window.__wake.status }));
  }
  return realFetch(url, options);
};
true
";

/// Answers the page's `POST /v1/tray` with 409 (no tray running), keeping the bodies in
/// `window.__tray`.
const TRAY_ANSWERS: &str = r"
window.__tray = [];
const wakeFetch = window.fetch;
window.fetch = (url, options) => {
  if (String(url).includes('/v1/tray')) {
    window.__tray.push(options.body);
    return Promise.resolve(new Response('the Port OS tray is not running', { status: 409 }));
  }
  return wakeFetch(url, options);
};
true
";

// ---- A VRM character, dragged -------------------------------------------------

/// The tests' VRM figure: its head bone is this far above its hips (one
/// torso, the VRM runtime's unit for framing).
const TORSO: f64 = 0.55;
/// Its chin, in torso lengths under the head bone, as on the agents' `VRoid`
/// models (Vita's is 0.06).
const CHIN: f64 = 0.06;

/// A VRM 1.0 figure for the tests: a humanoid's bones in their rest pose, a
/// red box for the head (from the chin to 0.45 torso lengths over the head
/// bone, about where a `VRoid` head's hair ends) and a blue one for the torso
/// (the hips to under the neck), unlit so the colours come out as they are.
fn figure_vrm() -> Vec<u8> {
    // A unit cube: 8 corners, 12 triangles.
    let mut bin = Vec::new();
    for i in 0..8u8 {
        for axis in 0..3 {
            let v: f32 = if i >> axis & 1 == 1 { 0.5 } else { -0.5 };
            bin.extend_from_slice(&v.to_le_bytes());
        }
    }
    let faces: [[u16; 4]; 6] = [[0, 1, 3, 2], [4, 6, 7, 5], [0, 4, 5, 1], [2, 3, 7, 6], [0, 2, 6, 4], [1, 5, 7, 3]];
    for [a, b, c, d] in faces {
        for i in [a, b, c, a, c, d] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
    }
    let head = 0.9 + TORSO;
    let (chin, crown) = (head - CHIN * TORSO, head + 0.45 * TORSO);
    let (hips, shoulders) = (0.9, head - 0.12);
    let bone = |name: &str, at: [f64; 3], children: &[usize]| json!({"name": name, "translation": at, "children": children});
    let nodes = json!([
        bone("hips", [0.0, hips, 0.0], &[1, 5, 8, 18]),
        bone("spine", [0.0, 0.1, 0.0], &[2]),
        bone("chest", [0.0, 0.15, 0.0], &[3, 11, 14]),
        bone("neck", [0.0, TORSO - 0.35, 0.0], &[4]),
        bone("head", [0.0, 0.1, 0.0], &[17]),
        bone("leftUpperLeg", [0.1, -0.05, 0.0], &[6]),
        bone("leftLowerLeg", [0.0, -0.4, 0.0], &[7]),
        bone("leftFoot", [0.0, -0.4, 0.0], &[]),
        bone("rightUpperLeg", [-0.1, -0.05, 0.0], &[9]),
        bone("rightLowerLeg", [0.0, -0.4, 0.0], &[10]),
        bone("rightFoot", [0.0, -0.4, 0.0], &[]),
        bone("leftUpperArm", [0.18, 0.15, 0.0], &[12]),
        bone("leftLowerArm", [0.25, 0.0, 0.0], &[13]),
        bone("leftHand", [0.25, 0.0, 0.0], &[]),
        bone("rightUpperArm", [-0.18, 0.15, 0.0], &[15]),
        bone("rightLowerArm", [-0.25, 0.0, 0.0], &[16]),
        bone("rightHand", [-0.25, 0.0, 0.0], &[]),
        {"name": "Head", "mesh": 0, "translation": [0.0, f64::midpoint(chin, crown) - head, 0.0], "scale": [0.24, crown - chin, 0.2]},
        {"name": "Body", "mesh": 1, "translation": [0.0, (shoulders - hips) / 2.0, 0.0], "scale": [0.36, shoulders - hips, 0.2]},
    ]);
    let names = [
        "hips",
        "spine",
        "chest",
        "neck",
        "head",
        "leftUpperLeg",
        "leftLowerLeg",
        "leftFoot",
        "rightUpperLeg",
        "rightLowerLeg",
        "rightFoot",
        "leftUpperArm",
        "leftLowerArm",
        "leftHand",
        "rightUpperArm",
        "rightLowerArm",
        "rightHand",
    ];
    let bones: serde_json::Map<String, Value> = names.iter().enumerate().map(|(i, n)| ((*n).to_owned(), json!({"node": i}))).collect();
    let unlit = |colour: [f64; 4]| json!({"pbrMetallicRoughness": {"baseColorFactor": colour}, "doubleSided": true, "extensions": {"KHR_materials_unlit": {}}});
    let mesh = |material: usize| json!({"primitives": [{"attributes": {"POSITION": 0}, "indices": 1, "material": material}]});
    let gltf = json!({
        "asset": {"version": "2.0"},
        "extensionsUsed": ["VRMC_vrm", "KHR_materials_unlit"],
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": nodes,
        "meshes": [mesh(0), mesh(1)],
        "materials": [unlit([1.0, 0.0, 0.0, 1.0]), unlit([0.0, 0.0, 1.0, 1.0])],
        "buffers": [{"byteLength": bin.len()}],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": 96, "target": 34962},
            {"buffer": 0, "byteOffset": 96, "byteLength": 72, "target": 34963},
        ],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 8, "type": "VEC3", "min": [-0.5, -0.5, -0.5], "max": [0.5, 0.5, 0.5]},
            {"bufferView": 1, "componentType": 5123, "count": 36, "type": "SCALAR"},
        ],
        "extensions": {"VRMC_vrm": {
            "specVersion": "1.0",
            "meta": {"name": "Test figure", "version": "1", "authors": ["Port OS tests"], "licenseUrl": "https://vrm.dev/licenses/1.0/"},
            "humanoid": {"humanBones": bones},
        }},
    });
    let mut json = gltf.to_string().into_bytes();
    while !json.len().is_multiple_of(4) {
        json.push(b' ');
    }
    let chunk = |out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]| {
        out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
    };
    let mut glb = Vec::new();
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&u32::try_from(12 + 8 + json.len() + 8 + bin.len()).unwrap().to_le_bytes());
    chunk(&mut glb, b"JSON", &json);
    chunk(&mut glb, b"BIN\0", &bin);
    glb
}

/// The test playing `portos-avatar`: what the page asks of the window
/// becomes the viewport's size, as the window applies it
/// (`portos_agent::window_size`).
struct Window {
    size: Size,
    ratios: Option<(f64, f64)>,
}

impl Window {
    fn take(&mut self, page: &mut Cdp, messages: &[String]) {
        for m in messages {
            let Some(request) = Request::parse(m) else { continue };
            if let Request::Ratios(r) = request {
                self.ratios = r;
            }
            let bounds = Bounds::new(None).with_ratios(self.ratios);
            if let Some((new, _)) = window_size::apply(request, self.size, &bounds)
                && new != self.size
            {
                viewport(page, new);
                self.size = new;
            }
        }
    }

    /// A real mouse on the grip at `from`, moved by `by` in `steps`, the
    /// window following each move, then let go.
    fn drag(&mut self, page: &mut Cdp, from: (f64, f64), by: (f64, f64), steps: u32) {
        sent(page);
        mouse(page, "mouseMoved", from, 0);
        mouse(page, "mousePressed", from, 1);
        for i in 1..=steps {
            let k = f64::from(i) / f64::from(steps);
            mouse(page, "mouseMoved", (from.0 + by.0 * k, from.1 + by.1 * k), 1);
            let m = wait_for(Duration::from_secs(10), "the grip's size", || Some(sent(page)).filter(|m| !m.is_empty()));
            self.take(page, &m);
        }
        mouse(page, "mouseReleased", (from.0 + by.0, from.1 + by.1), 0);
        let m = sent(page);
        assert_eq!(m.last().map(String::as_str), Some("size:end"), "{m:?}");
        self.take(page, &m);
    }

    fn key(&mut self, page: &mut Cdp, key: &str) {
        let js = format!(
            "document.body.dispatchEvent(new KeyboardEvent('keydown', {{ key: {}, ctrlKey: true, bubbles: true, cancelable: true }}))",
            json!(key)
        );
        page.eval(&js).unwrap();
        let m = sent(page);
        self.take(page, &m);
    }
}

fn mouse(page: &mut Cdp, kind: &str, (x, y): (f64, f64), buttons: u32) {
    let button = if kind == "mouseMoved" && buttons == 0 { "none" } else { "left" };
    page.call("Input.dispatchMouseEvent", json!({"type": kind, "x": x, "y": y, "button": button, "buttons": buttons, "clickCount": 1}))
        .unwrap();
}

/// The viewport at `size`, once the page has laid itself out and drawn two
/// frames at it.
fn viewport(page: &mut Cdp, size: Size) {
    page.call(
        "Emulation.setDeviceMetricsOverride",
        json!({"width": size.width, "height": size.height, "deviceScaleFactor": 1, "mobile": false}),
    )
    .unwrap();
    let (w, h) = (size.width, size.height);
    wait_for(Duration::from_secs(10), &format!("the window at {w} x {h}"), || {
        let js = format!(
            "innerWidth === {w} && innerHeight === {h} && new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))"
        );
        page.eval(&js).ok()?.as_bool()?.then_some(())
    });
}

/// A drag of any grip or a zoom never leaves the VRM character blank for a
/// frame: each time its canvas is resized (which clears it), it is drawn
/// again before the frame is shown. The bottom edge frames it without
/// moving or scaling its head, and takes the window up to its chin: the
/// shortest window shows the head, not the torso.
#[test]
#[allow(clippy::too_many_lines)] // one story, read top to bottom
fn a_vrm_character_is_never_blank_while_resized_and_crops_to_its_head() {
    let Some(exe) = browser::find_or_skip("a_vrm_character_is_never_blank_while_resized_and_crops_to_its_head") else { return };
    let th = home_with_vrm(&figure_vrm());
    let h = th.path();
    let _daemon = start_daemon(h);
    let url = std::fs::read_to_string(th.home.instance_data_dir("agent").join("avatar-url")).unwrap();
    let browser = Browser::launch(&exe, &h.join("browser-profile"), &h.join("browser.log"), &[]);
    let mut page = browser.page();
    let mut window = Window { size: DEFAULT, ratios: None };
    viewport(&mut page, DEFAULT);
    page.open_with(&[IPC, FRAME, RESIZE, browser::CANVAS_PROBE].join("\n"), url.trim()).unwrap();
    wait_for(Duration::from_secs(60), "the VRM character", || {
        page.eval("document.body && document.body.classList.contains('vrm')").ok()?.as_bool()?.then_some(())
    });
    let mut problems = Vec::new();
    // The window learns the character's shapes: from its chin down.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut m = Vec::new();
    while !m.iter().any(|m: &String| m.starts_with("aspect:")) && Instant::now() < deadline {
        m.extend(sent(&mut page));
        std::thread::sleep(Duration::from_millis(50));
    }
    match m.iter().find(|m| m.starts_with("aspect:")) {
        Some(a) if a.starts_with("aspect:0.") => {}
        a => problems.push(format!("the VRM character's shapes, from its chin: {a:?}")),
    }
    window.take(&mut page, &m);
    page.eval("__canvasProbe.watch(document.querySelector('canvas.pack-vrm'))").unwrap();
    let samples = |page: &mut Cdp| -> Vec<Value> { page.eval("__canvasProbe.samples.splice(0)").unwrap().as_array().unwrap().clone() };
    let blank = |what: &str, seen: &[Value], problems: &mut Vec<String>| {
        for s in seen.iter().filter(|s| s["drawn"] == 0) {
            problems.push(format!("{what}: blank after a resize: {s}"));
        }
    };

    // The bottom edge, down then up past the shortest: the head stays where
    // it is, the same size. She breathes, sways and now and then plays an
    // idle gesture (a stretch, a peek) meanwhile, which moves her head more
    // than a resize may, so each resize is compared with the frame just
    // before it, in the same pose, and only what the resizes did is added up.
    window.drag(&mut page, (180.0, 475.0), (0.0, 240.0), 12);
    let bottom = window.size.height - 5.0;
    window.drag(&mut page, (180.0, bottom), (0.0, -600.0), 25);
    let framed = samples(&mut page);
    blank("the bottom edge", &framed, &mut problems);
    let head = |s: &Value| (s["red"]["count"].as_u64() > Some(0)).then(|| (num(&s["red"], "top"), num(&s["red"], "bottom")));
    let steps: Vec<_> = framed.iter().filter_map(|s| Some((head(&s["before"])?, head(s)?))).collect();
    if steps.len() < 5 {
        problems.push(format!("too few resizes by the bottom edge with the head before and after: {} of {}", steps.len(), framed.len()));
    }
    // How far the resizes so far have moved the head's top and changed its
    // height (about 205 px). The top stays put (4 px at most, measured on
    // macOS in every idle gesture). The height changes a little: the camera stands
    // further back from a taller stage, which flattens the perspective of a
    // head that leans (11 px at most, over this drag). A head scaled with
    // the window's height would change by about 100 px.
    let spread = |f: fn(&(f64, f64)) -> f64| {
        let (mut at, mut low, mut high) = (0.0_f64, 0.0_f64, 0.0_f64);
        for (before, after) in &steps {
            at += f(after) - f(before);
            (low, high) = (low.min(at), high.max(at));
        }
        high - low
    };
    let (moved, scaled) = (spread(|h| h.0), spread(|h| h.1 - h.0));
    if moved > 12.0 || scaled > 20.0 {
        problems.push(format!(
            "the bottom edge moved the head by {moved} px or scaled it by {scaled} px ((top, bottom) before and after each resize): {steps:?}"
        ));
    }

    // The shortest window: the head, its chin near the bottom, no torso.
    let short = window.size;
    let seen = page.eval("__canvasProbe.next(document.querySelector('canvas.pack-vrm'))").unwrap();
    let (red, blue) = (&seen["red"], &seen["blue"]);
    if red["count"].as_u64() < Some(100) {
        problems.push(format!("at the shortest, {short:?}, no head: {seen}"));
    } else {
        let chin = num(red, "bottom") / short.height;
        if !(0.85..=1.0).contains(&chin) || num(red, "top") < 0.0 {
            problems
                .push(format!("at the shortest, {short:?}, the chin is {:.0}% down the window, not near its bottom: {seen}", chin * 100.0));
        }
    }
    if blue["count"].as_u64() > Some(0) {
        problems.push(format!("at the shortest, {short:?}, the torso shows: {seen}"));
    }

    // The corners and the keyboard scale it.
    window.drag(&mut page, (window.size.width - 8.0, window.size.height - 8.0), (60.0, 60.0), 6);
    window.drag(&mut page, (8.0, window.size.height - 8.0), (30.0, -30.0), 3);
    for key in ["=", "=", "-", "0"] {
        window.key(&mut page, key);
    }
    let scaled = samples(&mut page);
    blank("a corner or a zoom", &scaled, &mut problems);
    if framed.len() < 5 || scaled.len() < 5 {
        problems.push(format!("too few resizes to tell: {} by the bottom edge, {} by the corners and keys", framed.len(), scaled.len()));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
