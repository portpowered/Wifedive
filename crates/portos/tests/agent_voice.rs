//! The droid's voice page end to end, with fakes: subtitles, barge-in and
//! the camera. A daemon runs the droid (no window) on `portos-fake-codex`;
//! its avatar page runs in headless Chrome or Edge with a fake microphone
//! and camera (generated WAV and Y4M files). The page calls through the
//! worker and the fake Codex to a fake realtime peer
//! (`portos_testkit::realtime`), which plays a reply of three lines, the
//! user talking over it after the second, and a second reply: in the
//! Realtime API's events with `voice = "realtime"` ([`barge_in_script`]),
//! in GPT-Live's with `voice = "live"` ([`live_script`]). A probe added to
//! the page before its own scripts records the subtitle strip, the speaking
//! flag it posts, the worker's frames and what it asked the camera for.
//!
//! - The subtitles show the reply's lines in order, each when its words are
//!   heard; the cut reply's later lines never show. On a long GPT-Live
//!   reply whose words run ahead of its voice ([`live_long_script`], with a
//!   stand-in for the voice's level), each line after the first shows as
//!   the page hears the voice go on after the pause before it, or, where
//!   the page's frames heard no such pause, a second after its words.
//! - When the server cuts the droid off, the page says at once that the
//!   voice stopped and the worker leaves `speaking` before the next reply.
//!   The user merely starting to speak (a false trigger) cuts nothing.
//! - `camera = true`: the call opens the camera, and the brain's `camera`
//!   tool (which the fake Codex calls once the call starts) gets a JPEG of
//!   at most 640 px and 64 KiB from the page. With no camera on the
//!   computer, the tool gets the typed error `NO_CAMERA`. On a Realtime API
//!   call the peer also gets one JPEG frame (`input_image`) when the user
//!   starts speaking, within the data channel's default 64 KiB message; on
//!   GPT-Live (which takes no image items) none. With `camera = false` no
//!   video is asked for, no frame is sent and the brain has no tool.
//! - A text reply during the call (another agent's `start-session`) shows.
//! - Gestures (the brain's `gesture` tool): each built-in plays on the page,
//!   on the eyes (a running CSS animation of its name) and on the VRM
//!   runtime (a stand-in for `vrm.js` records `emotion(name)` and fetches
//!   the definition from where the runtime does). An unknown name and a
//!   call with no page open get typed errors. A gesture while the droid
//!   speaks (the fake Codex calls the tool mid-reply) plays with the voice:
//!   the subtitles, the speaking flag and the voice's bounce of the eyes go
//!   on as without it.
//! - Gestures the droid says it makes (the worker's word map): on either
//!   voice, a call whose transcript asks for a wave and a nod, and whose
//!   droid answers without refusing, plays both on the page, in order, with
//!   no `gesture` tool call.
//! - The call button: Talk (pressed from the keyboard) wakes the droid as a
//!   click does, and End call hangs up: the worker ends the session, also
//!   while the call still connects (the page never connects it). The
//!   droid's `end_call` tool hangs up too, once its goodbye has played.
//!   The page's sounds play at each step: the wake, the call connecting,
//!   the call ending. With `PORTOS_SCREENSHOTS` set to a folder, the button
//!   tests save `call-button-*.png` there (Claudia, and the eyes).
//! - A reply in Japanese shows with its readings (furigana) as ruby above
//!   the subtitle line.
//!
//! With no browser, the tests fail in CI (`CI` set) and are skipped
//! elsewhere. Needs `cargo build --workspace` first.
//!
//! [`barge_in_script`]: portos_testkit::realtime::barge_in_script
//! [`live_script`]: portos_testkit::realtime::live_script

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::cast_possible_truncation, clippy::cast_precision_loss)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use base64::Engine as _;
use portos_agent::wake::wav;
use portos_testkit::browser::{self, Browser};
use portos_testkit::realtime::{self, script};
use portos_testkit::{TestHome, workspace_bin};
use serde_json::{Value, json};

const PORTOS: &str = env!("CARGO_BIN_EXE_portos");
/// How long a character takes to say, as captions.js places lines.
const SAY_MS_PER_CHAR: f64 = 67.0;
/// How far GPT-Live's words run ahead of its voice, as captions.js takes
/// it until it hears the voice (`LEAD_MS`).
const LIVE_LEAD_MS: f64 = 250.0;
/// How long after its words a GPT-Live line shows when no pause before it
/// is heard, as captions.js shows it (`MAX_LEAD_MS`).
const LIVE_MAX_LEAD_MS: f64 = 1000.0;
/// How long the voice is quiet for the page to hear it go on after a
/// pause, as avatar.js takes it (`VOICE_PAUSE_MS`).
const VOICE_PAUSE_MS: f64 = 120.0;

/// Added to the page before its own scripts: records what the tests check
/// in `window.__probe`, with `performance.now()` times. When it reads the
/// droid's first reply starting, it tells the fake peer
/// ([`realtime::READ_TYPE`]), which times the rest of its script from then:
/// a page held up while it loads reads the same script as a quick one.
///
/// What the page shows on the subtitle strip and posts as its speaking flag
/// is also tagged with the event the page was handling then (`event`, an
/// index into `events`; `null` for a timer or anything else): a check can
/// then tell that the page acted as it handled an event, however long its
/// thread took to get there or to lay the line out. `out` counts the
/// speaking flags the page has sent that the worker has not yet answered.
const PROBE: &str = r#"
(() => {
  const p = (window.__probe = { media: [], speaking: [], events: [], subtitles: [], frames: [], out: 0 });
  const now = () => performance.now();
  const starts = ["output_audio_buffer.started", "output_transcript.added"];
  let read = false;
  // While the page's own `onmessage` runs: the index in `p.events` of the
  // message it handles.
  let handling = null;
  // For a call that times out: the page's warnings, and how its call went.
  const log = (window.__log = []);
  for (const k of ["warn", "error"]) {
    const f = console[k].bind(console);
    console[k] = (...a) => { log.push({ at: now(), k, text: a.map(String).join(" ") }); f(...a); };
  }
  const fetchLog = window.fetch;
  window.fetch = (u, o) => {
    const r = fetchLog(u, o);
    if (/^\/v1\/call(\?|$)/.test(String(u))) {
      log.push({ at: now(), k: "call" });
      r.then((res) => log.push({ at: now(), k: "call answered", text: String(res.status) }), (e) => log.push({ at: now(), k: "call failed", text: String(e) }));
    }
    return r;
  };
  const Pc = window.RTCPeerConnection;
  const setRemote = Pc.prototype.setRemoteDescription;
  Pc.prototype.setRemoteDescription = function (...a) {
    log.push({ at: now(), k: "answer set" });
    this.addEventListener("connectionstatechange", () => log.push({ at: now(), k: "pc", text: this.connectionState }));
    this.addEventListener("iceconnectionstatechange", () => log.push({ at: now(), k: "ice", text: this.iceConnectionState }));
    return setRemote.apply(this, a);
  };
  const md = navigator.mediaDevices;
  const gum = md.getUserMedia.bind(md);
  md.getUserMedia = (c) => { p.media.push(JSON.parse(JSON.stringify(c))); return gum(c); };
  const fetch0 = window.fetch;
  window.fetch = (u, o) => {
    if (!String(u).startsWith("/v1/speaking")) return fetch0(u, o);
    p.speaking.push({ at: now(), on: String(o && o.body) === "1", event: handling });
    p.out++;
    const r = fetch0(u, o);
    r.finally(() => p.out--).catch(() => undefined);
    return r;
  };
  const channel = RTCPeerConnection.prototype.createDataChannel;
  const onmessage = Object.getOwnPropertyDescriptor(RTCDataChannel.prototype, "onmessage");
  RTCPeerConnection.prototype.createDataChannel = function (...args) {
    const dc = channel.apply(this, args);
    dc.addEventListener("open", () => log.push({ at: now(), k: "channel open" }));
    dc.addEventListener("close", () => log.push({ at: now(), k: "channel closed" }));
    // Runs before the page's `onmessage` (set later), for the same message.
    let reading = null;
    dc.addEventListener("message", (e) => {
      reading = null;
      try {
        const type = JSON.parse(e.data).type;
        reading = p.events.push({ at: now(), type }) - 1;
        if (!read && starts.includes(type)) {
          read = true;
          dc.send(JSON.stringify({ type: "probe.read" }));
        }
      } catch {}
    });
    let handler = null;
    Object.defineProperty(dc, "onmessage", {
      configurable: true,
      get: () => handler,
      set(f) {
        handler = f;
        const tagged = function (e) {
          handling = reading;
          try {
            return f.call(this, e);
          } finally {
            handling = null;
          }
        };
        onmessage.set.call(dc, typeof f === "function" ? tagged : f);
      },
    });
    return dc;
  };
  const Source = window.EventSource;
  window.EventSource = function (...args) {
    const s = new Source(...args);
    s.addEventListener("message", (e) => {
      try { p.frames.push({ at: now(), state: JSON.parse(e.data).state }); } catch {}
    });
    s.addEventListener("look", (e) => log.push({ at: now(), k: "look", text: e.data }));
    return s;
  };
  // Each line as the page sets it on the strip: before the page lays it out
  // (a mutation observer reads it only once the page's whole task is done).
  document.addEventListener("DOMContentLoaded", () => {
    const strip = document.getElementById("subtitle");
    const content = Object.getOwnPropertyDescriptor(Node.prototype, "textContent");
    let last = "";
    Object.defineProperty(strip, "textContent", {
      configurable: true,
      get() { return content.get.call(this); },
      set(v) {
        const text = v == null ? "" : String(v);
        if (text !== last) p.subtitles.push({ at: now(), text, event: handling });
        last = text;
        content.set.call(this, v);
      },
    });
  });
})();
"#;

/// Holds the page's thread for 1.6 s when the first `speech_started`
/// arrives, as a slow machine might: the server's cut is then read after
/// the cut reply's third line came due.
const BUSY_AT_SPEECH: &str = r#"
(() => {
  const create = RTCPeerConnection.prototype.createDataChannel;
  let busy = false;
  RTCPeerConnection.prototype.createDataChannel = function (...args) {
    const channel = create.apply(this, args);
    channel.addEventListener("message", (m) => {
      if (busy || !String(m.data).includes("input_audio_buffer.speech_started")) return;
      busy = true;
      const t = performance.now();
      while (performance.now() - t < 1600) {}
    });
    return channel;
  };
})();
"#;

/// Holds the page's thread for 1.4 s as the call's data channel opens, as a
/// slow machine loading the character might: the page reads the droid's
/// first words late, but the script waits for it (CI once read the cut
/// before the second line was due).
const BUSY_AT_OPEN: &str = r#"
(() => {
  const create = RTCPeerConnection.prototype.createDataChannel;
  RTCPeerConnection.prototype.createDataChannel = function (...args) {
    const channel = create.apply(this, args);
    channel.addEventListener("open", () => {
      const t = performance.now();
      while (performance.now() - t < 1400) {}
    });
    return channel;
  };
})();
"#;

/// A computer without a camera: asking for video fails as it does there.
const NO_CAMERA: &str = r#"
(() => {
  const md = navigator.mediaDevices;
  const gum = md.getUserMedia.bind(md);
  md.getUserMedia = (c) => (c && c.video ? Promise.reject(new DOMException("no camera", "NotFoundError")) : gum(c));
})();
"#;

/// Added to the page before its own scripts: records each gesture the page
/// plays in `window.__gestures.played` (its name, the running animations,
/// whether the VRM character shows, the length the page gave it
/// (`--gesture-ms`) and the eyes' gesture keyframes) and, while one plays,
/// a sample of the eyes' movement and the voice's level each frame, with
/// how far the eyes' gesture animation had got (`t`, ms; `pending` until
/// the page's rendering has started it: until then the eyes rest).
const GESTURE_PROBE: &str = r#"
(() => {
  const g = (window.__gestures = { frames: 0, played: [], samples: [], emotions: [], fetched: [], mouths: [], states: [], mounted: false });
  const now = () => performance.now();
  const Source = window.EventSource;
  window.EventSource = function (...args) {
    const s = new Source(...args);
    s.addEventListener("message", () => { g.frames++; });
    return s;
  };
  document.addEventListener("DOMContentLoaded", () => {
    const body = document.body;
    const eyes = document.querySelector(".eyes");
    const stage = document.getElementById("stage");
    // Until a character shows: whether the page said "Loading…" (from
    // its first paint), and whether it ever showed the eyes instead, once
    // its stylesheet is in.
    const loadingEl = document.getElementById("loading");
    g.loadingShown = body.classList.contains("loading") && !!loadingEl;
    g.eyesWhileLoading = false;
    const watchLoading = () => {
      if (body.classList.contains("pack") || body.classList.contains("vrm") || body.dataset.character === "failed") return;
      if (getComputedStyle(stage).position === "fixed") {
        if (loadingEl && getComputedStyle(loadingEl).display !== "none") g.loadingShown = true;
        const shown = getComputedStyle(eyes);
        if (shown.display !== "none" && shown.visibility !== "hidden") g.eyesWhileLoading = true;
      }
      requestAnimationFrame(watchLoading);
    };
    requestAnimationFrame(watchLoading);
    let sampling = false;
    const sample = () => {
      if (!body.dataset.gesture) { sampling = false; return; }
      const cs = getComputedStyle(eyes);
      const a = eyes.getAnimations().find((a) => String(a.animationName).startsWith("gesture-"));
      g.samples.push({ at: now(), name: body.dataset.gesture, translate: cs.translate, rotate: cs.rotate, scale: cs.scale,
        transform: cs.transform, level: Number(stage.style.getPropertyValue("--level") || 0),
        t: a ? a.currentTime : null, pending: a ? a.pending : null });
      requestAnimationFrame(sample);
    };
    new MutationObserver(() => {
      const name = body.dataset.gesture;
      if (!name) {
        const last = g.played[g.played.length - 1];
        if (last && last.ended === undefined) last.ended = now();
        return;
      }
      const animations = document.getAnimations().filter((a) => a.animationName).map((a) => ({ name: a.animationName, state: a.playState }));
      const a = eyes.getAnimations().find((a) => String(a.animationName).startsWith("gesture-"));
      const keyframes = a ? a.effect.getKeyframes().map((k) => ({ offset: k.offset, translate: k.translate, rotate: k.rotate, scale: k.scale })) : [];
      g.played.push({ at: now(), name, count: Number(body.dataset.gestures), animations, vrm: body.classList.contains("vrm"),
        ms: eyes.style.getPropertyValue("--gesture-ms"), keyframes });
      if (!sampling) { sampling = true; requestAnimationFrame(sample); }
    }).observe(body, { attributes: true, attributeFilter: ["data-gesture"] });
  });
})();
"#;

/// The fake realtime peer sends no audio: this gives the page's voice
/// analyser a tone while the droid's audio plays (from the channel's
/// `output_audio_buffer.started` to its `cleared` or `stopped`), so the
/// mouth (the eyes' bounce) moves with the voice as it would.
const VOICE_LEVEL: &str = r#"
(() => {
  let loud = false;
  const channel = RTCPeerConnection.prototype.createDataChannel;
  RTCPeerConnection.prototype.createDataChannel = function (...args) {
    const dc = channel.apply(this, args);
    dc.addEventListener("message", (e) => {
      try {
        const type = JSON.parse(e.data).type;
        if (type === "output_audio_buffer.started") loud = true;
        if (type === "output_audio_buffer.cleared" || type === "output_audio_buffer.stopped") loud = false;
      } catch {}
    });
    return dc;
  };
  const read = AnalyserNode.prototype.getFloatTimeDomainData;
  AnalyserNode.prototype.getFloatTimeDomainData = function (data) {
    read.call(this, data);
    window.__voiceFrames = (window.__voiceFrames || 0) + 1;
    if (loud) for (let i = 0; i < data.length; i++) data[i] = 0.3 * Math.sin(i * 0.2);
  };
})();
"#;

/// A stand-in for Echo's VRM runtime (`vrm.js`), which the page loads when
/// a model is configured: it records what the page asks of the character,
/// and fetches each emote's definition from the URL the page gives it, as
/// the runtime does. The character shows (`ready`) only on
/// `window.__vrmReady()`; until then the eyes, hidden behind Loading…, take
/// the gestures. As three.js does, it
/// announces its scene to `__THREE_DEVTOOLS__` when made; the model's `MToon`
/// materials (`window.__vrmMaterials`: a surface and its outline pass, with
/// a rim) are added to it just before the first frame.
const VRM_STUB: &str = r#"
(() => {
  const g = () => window.__gestures;
  const now = () => performance.now();
  let ready;
  let scene;
  const mtoon = (isOutline) => ({ isMToonMaterial: true, isOutline, visible: true, outlineWidthFactor: 0.004,
    matcapFactor: { r: 1, g: 1, b: 1 }, parametricRimColorFactor: { r: 0.5, g: 0.5, b: 0.5 } });
  window.__vrmMaterials = [mtoon(false), mtoon(true)];
  window.__vrmReady = () => {
    if (!ready) return;
    const model = { material: window.__vrmMaterials, traverse(f) { f(model); } };
    const added = new Event("childadded");
    added.child = model;
    scene.dispatchEvent(added);
    ready();
  };
  Object.defineProperty(window, "echoVrm", { configurable: false, writable: false, value: {
    mount(o) {
      ready = o.ready;
      g().mounted = true;
      scene = new EventTarget();
      scene.isScene = true;
      scene.traverse = (f) => f(scene);
      window.__THREE_DEVTOOLS__?.dispatchEvent(new CustomEvent("observe", { detail: scene }));
      return {
        state(name) { g().states.push(name); },
        mouth(shape) { g().mouths.push({ at: now(), shape: shape === undefined ? null : shape }); },
        emotion(name) {
          g().emotions.push({ at: now(), name: name === undefined ? null : name });
          if (!name) return;
          fetch(o.emote(name), { cache: "no-store" })
            .then((r) => (r.ok ? r.json() : null))
            .then((d) => g().fetched.push({ name, ok: !!d && d.name === name, ms: d ? d.duration_ms : null }))
            .catch(() => g().fetched.push({ name, ok: false, ms: null }));
        },
        dispose() {},
      };
    },
  }});
})();
"#;

/// The stub's materials: the surface's and the outline pass's outline width,
/// whether the outline pass is drawn, and the matcap's and rim colour's red.
const VRM_OUTLINE: &str = "(([surface, pass]) => [surface.outlineWidthFactor, pass.outlineWidthFactor, pass.visible,                            surface.matcapFactor.r, surface.parametricRimColorFactor.r])(window.__vrmMaterials)";

/// The VRM character has no outline and no rim, before and while the pointer
/// is over it (`#stage`): the page holds them at 0 (outline.js) and never
/// shows them.
fn vrm_never_outlined(page: &mut browser::Cdp) {
    let outline = |page: &mut browser::Cdp| page.eval(VRM_OUTLINE).ok().map(|v| v.to_string());
    assert_eq!(outline(page).as_deref(), Some("[0,0,false,0,0]"), "no outline once the character shows");
    page.call("Input.dispatchMouseEvent", json!({"type": "mouseMoved", "x": 100, "y": 100})).unwrap();
    // Longer than outline.js's fade (150 ms): 30 frames.
    page.eval(
        "new Promise((done) => { let n = 30; const f = () => (--n ? requestAnimationFrame(f) : done(true)); requestAnimationFrame(f); })",
    )
    .unwrap();
    assert_eq!(outline(page).as_deref(), Some("[0,0,false,0,0]"), "no outline with the pointer over it");
    page.call("Input.dispatchMouseEvent", json!({"type": "mouseMoved", "x": -1, "y": -1})).unwrap();
    assert_eq!(outline(page).as_deref(), Some("[0,0,false,0,0]"), "no outline after it");
}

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
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The realtime protocol of the call, by the `voice` setting.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Voice {
    /// The Realtime API (Codex realtime `v2`).
    Realtime,
    /// GPT-Live (`v3`).
    Live,
}

impl Voice {
    fn setting(self) -> &'static str {
        match self {
            Voice::Realtime => "realtime",
            Voice::Live => "live",
        }
    }

    /// The last event of its script.
    fn last_event(self) -> &'static str {
        match self {
            Voice::Realtime => "output_audio_buffer.stopped",
            Voice::Live => "session.usage.updated",
        }
    }
}

/// `[config]` line for [`home_with_droid`]: the droid is the fake character
/// pack, installed in its data directory as `portos agent avatar --trust`
/// does.
const FIXTURE_CHARACTER: &str = "character = \"fixture\"\n";

/// `[config]` line for [`home_with_droid`]: the droid is Claudia, the
/// default character pack (`assets/agents/claudia`), installed the same way.
/// Her art is in Git LFS, which CI does not fetch: only screenshots use her.
const CLAUDIA_CHARACTER: &str = "character = \"claudia\"\n";

/// A home with the droid on the fake Codex, no window: `voice` is its
/// setting, and `extra` more `[config]` lines ([`FIXTURE_CHARACTER`] among
/// them, the fake character pack).
fn home_with_droid(voice: &str, camera: bool, extra: &str) -> TestHome {
    let th = TestHome::new();
    let pack = [
        (FIXTURE_CHARACTER, fixture_pack()),
        (CLAUDIA_CHARACTER, Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/agents/claudia")),
    ]
    .into_iter()
    .find(|(line, _)| extra.contains(line));
    let extra = if let Some((line, pack)) = pack {
        let dest = th.home.instance_data_dir("agent").join(portos_agent::character::DATA_DIR);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        portos_agent::character::install(&portos_agent::character::check(&pack).unwrap(), &dest).unwrap();
        extra.replace(line, &format!("character = {}\n", toml::Value::String(dest.display().to_string())))
    } else {
        extra.to_owned()
    };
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
         voice = \"{voice}\"\nwake_engine = \"off\"\ncamera = {camera}\ncodex_path = {}\nportos_path = {}\n{extra}",
        q(&workspace_bin("portos-fake-codex")),
        q(Path::new(PORTOS)),
    );
    std::fs::write(th.home.instances_dir().join("agent.toml"), body).unwrap();
    th
}

/// The tests' fake character pack (`portos-agent/tests/fixtures/character`).
fn fixture_pack() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-agent/tests/fixtures/character")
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

fn state(home: &Path) -> Value {
    let o = run(home, &["--no-ephemeral", "--json", "devices", "show", "agent/assistant"]);
    serde_json::from_slice::<Value>(&o.stdout).map_or(Value::Null, |v| v["attributes"]["state"].clone())
}

fn start_session(home: &Path, body: &Value) {
    let body = body.to_string();
    let o = run(home, &["--no-ephemeral", "devices", "control", "agent/assistant", "assistant-session", "start-session", "--body", &body]);
    assert!(o.status.success(), "{}", text(&o));
}

/// One second of a quiet 440 Hz tone, 48 kHz mono, for the fake microphone.
fn microphone(dir: &Path) -> PathBuf {
    let path = dir.join("microphone.wav");
    let samples: Vec<i16> =
        (0..48_000).map(|i| ((i as f32 * 2.0 * std::f32::consts::PI * 440.0 / 48_000.0).sin() * 2000.0) as i16).collect();
    wav::write(&path, 48_000, &samples).unwrap();
    path
}

/// Two 1280×720 frames of noise (YUV 4:2:0), for the fake camera: larger
/// than a frame for the model, and hard to compress, so the page must both
/// scale a frame down and fit it into one data-channel message.
fn camera_file(dir: &Path) -> PathBuf {
    let path = dir.join("camera.y4m");
    let (w, h) = (1280usize, 720usize);
    let mut out = format!("YUV4MPEG2 W{w} H{h} F10:1 Ip A1:1 C420jpeg\n").into_bytes();
    let mut seed = 0x2545_f491_u32;
    let mut noise = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed >> 24) as u8
    };
    for _ in 0..2 {
        out.extend_from_slice(b"FRAME\n");
        out.extend((0..w * h).map(|_| noise()));
        out.extend((0..2 * (w / 2) * (h / 2)).map(|_| noise()));
    }
    std::fs::write(&path, out).unwrap();
    path
}

/// What the page did during the call.
struct Seen {
    probe: Value,
    /// What the fake realtime peer received from the page, one message a line.
    received: Vec<String>,
    /// How another agent's text reached the call that was up: on GPT-Live,
    /// what the worker appended (the fake Codex's `appended.jsonl`); on the
    /// Realtime API, what the page sent on the call's channel from the text
    /// on.
    text_reply: Option<Vec<Value>>,
    /// What the brain's `camera` tool got (the fake Codex's `camera.jsonl`).
    camera: Vec<Value>,
    /// The tools of each thread the brain started (`threads.log`).
    threads: String,
    /// What the page played (`window.__gestures`).
    gestures: Value,
    /// What the brain's `gesture` tool got (the fake Codex's `gesture.jsonl`).
    gesture_answers: Vec<Value>,
    /// What each call started GPT-Live with (`realtime.jsonl`).
    starts: Vec<Value>,
}

impl Seen {
    fn messages(&self) -> Vec<Value> {
        self.received.iter().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }
}

/// Fails a call that did not end in time, with what each side saw: the
/// page (its states, events and call log), the fake Codex's calls, the
/// fake peer's notes and the daemon log's tail.
fn call_timed_out(probe: &Value, console: Value, home: &Path, codex: &Path) -> ! {
    let tail = |path: PathBuf| {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(40)..].join("\n")
    };
    // The worker's frames come four times a second: their changes only.
    let mut states: Vec<&Value> = Vec::new();
    for f in probe["frames"].as_array().into_iter().flatten() {
        if states.last().is_none_or(|s| s["state"] != f["state"]) {
            states.push(f);
        }
    }
    panic!(
        "timed out waiting for the scripted call to end\nstates: {}\nevents: {}\nspeaking: {}\npage: {console}\ncalls: {}\npeer: {}\n\
         daemon log:\n{}",
        json!(states),
        probe["events"],
        probe["speaking"],
        tail(codex.join("calls.log")),
        tail(codex.join(realtime::PEER_LOG_FILE)),
        tail(home.join("daemon.log"))
    );
}

/// Runs the scripted call against the droid's page, or `None` when there
/// is no browser here (outside CI). With `text_reply`, another agent's text
/// goes into the call once the script ends ([`Seen::text_reply`]).
/// With `camera`, it also waits for the `camera` tool's answer. With
/// `gesture`, the brain shows that gesture while the droid speaks.
fn voice_call(test: &str, voice: Voice, camera: bool, text_reply: bool, extra_js: &str, gesture: Option<&str>) -> Option<Seen> {
    let files: Vec<(&str, &str)> = gesture.map(|name| ("fake-gesture-in-call", name)).into_iter().collect();
    voice_call_with(test, voice, camera, text_reply, extra_js, "", &files)
}

/// [`voice_call`] with more of the droid's `config` (TOML lines) and the
/// fake Codex's `fake-*` files (name, contents).
fn voice_call_with(
    test: &str,
    voice: Voice,
    camera: bool,
    text_reply: bool,
    extra_js: &str,
    config: &str,
    fake_files: &[(&str, &str)],
) -> Option<Seen> {
    let call = Call { voice, camera, text_reply, extra_js, config, fake_files };
    voice_call_from(test, &call, &json!({}))
}

/// What [`voice_call_from`] runs.
struct Call<'a> {
    voice: Voice,
    camera: bool,
    text_reply: bool,
    extra_js: &'a str,
    config: &'a str,
    fake_files: &'a [(&'a str, &'a str)],
}

/// [`voice_call_with`], the droid asleep until `start-session` with `body`
/// (another agent's, with `initialText`, or Talk's, `{}`).
fn voice_call_from(test: &str, call: &Call, body: &Value) -> Option<Seen> {
    let Call { voice, camera, text_reply, extra_js, config, fake_files } = *call;
    let exe = browser::find_or_skip(test)?;
    let th = home_with_droid(voice.setting(), camera, config);
    let h = th.path();
    let _daemon = start_daemon(h);
    wait_for(Duration::from_secs(30), "the droid", || (state(h) == "idle").then_some(()));
    let codex = th.home.instance_data_dir("agent").join("codex");
    std::fs::create_dir_all(&codex).unwrap();
    for (name, contents) in fake_files {
        std::fs::write(codex.join(name), contents).unwrap();
    }

    let url = std::fs::read_to_string(th.home.instance_data_dir("agent").join("avatar-url")).unwrap();
    let extra: Vec<OsString> = vec![
        format!("--use-file-for-fake-audio-capture={}", microphone(h).display()).into(),
        format!("--use-file-for-fake-video-capture={}", camera_file(h).display()).into(),
    ];
    let browser = Browser::launch(&exe, &h.join("browser-profile"), &h.join("browser.log"), &extra);
    let mut page = browser.page();
    page.open_with(&[PROBE, GESTURE_PROBE, extra_js].join("\n"), url.trim()).unwrap();
    // The session starts once the page is up, as when someone wakes the
    // droid with its window open: a session started first idles out
    // (`session_idle_seconds`) if the browser is slow to start, and the
    // page then never calls.
    wait_for(Duration::from_secs(60), "the page", || {
        let p = page.eval("window.__probe || null").ok()?;
        p["frames"].as_array().is_some_and(|f| !f.is_empty()).then_some(())
    });
    start_session(h, body);

    let deadline = Instant::now() + Duration::from_secs(60);
    let probe = loop {
        let p = page.eval("window.__probe || null").unwrap_or(Value::Null);
        if p["events"].as_array().is_some_and(|e| e.iter().any(|e| e["type"] == voice.last_event())) {
            break p;
        }
        if Instant::now() > deadline {
            call_timed_out(&p, page.eval("window.__log || null").unwrap_or(Value::Null), h, &codex);
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    // Back to listening once the droid stops talking: once the worker has
    // every speaking flag the page sent (none `out`), it listens.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut seen = Vec::new();
    loop {
        let out = page.eval("window.__probe.out").unwrap_or(Value::Null);
        let now = state(h);
        if now == "listening" && out == 0 {
            break;
        }
        if seen.last() != Some(&now) {
            seen.push(now);
        }
        if Instant::now() > deadline {
            let p = page.eval("window.__probe || null").unwrap_or(Value::Null);
            let log = page.eval("window.__log || null").unwrap_or(Value::Null);
            panic!(
                "timed out waiting for the droid to listen again: its states {seen:?}; the page's speaking flags {} ({} unanswered); \
                 page log: {log}\ndaemon log:\n{}",
                p["speaking"],
                p["out"],
                std::fs::read_to_string(h.join("daemon.log")).unwrap_or_default()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let probe = page.eval("window.__probe").unwrap_or(probe);

    let opening = body["initialText"].as_str();
    let text_reply = (text_reply || opening.is_some()).then(|| text_in_call(h, &codex, voice, opening));

    let camera_answers = || -> Vec<Value> {
        let text = std::fs::read_to_string(codex.join("camera.jsonl")).unwrap_or_default();
        text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    };
    let camera = if camera {
        wait_for(Duration::from_secs(15), "the camera tool's answer", || Some(camera_answers()).filter(|a| !a.is_empty()))
    } else {
        camera_answers()
    };
    let gesture_answers = if fake_files.iter().any(|(name, _)| *name == "fake-gesture-in-call") {
        wait_for(Duration::from_secs(15), "the gesture tool's answer", || Some(jsonl(&codex, "gesture.jsonl")).filter(|a| !a.is_empty()))
    } else {
        jsonl(&codex, "gesture.jsonl")
    };
    let gestures = page.eval("window.__gestures").unwrap();
    let threads = std::fs::read_to_string(codex.join("threads.log")).unwrap_or_default();
    let starts = std::fs::read_to_string(codex.join("realtime.jsonl")).unwrap_or_default();
    let starts = starts.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let received = std::fs::read_to_string(codex.join(realtime::RECEIVED_FILE)).unwrap_or_default().lines().map(str::to_owned).collect();
    // A call on the Realtime API that Codex answered is what the doctor
    // tells of `voice = "realtime"`; GPT-Live's calls tell nothing.
    let evidence = th.home.instance_data_dir("agent").join(portos_agent::doctor::REALTIME_EVIDENCE);
    let evidence: Option<Value> = std::fs::read_to_string(&evidence).ok().and_then(|t| serde_json::from_str(&t).ok());
    match voice {
        Voice::Realtime => assert_eq!(evidence.as_ref().map(|e| &e["works"]), Some(&Value::Bool(true)), "{evidence:?}"),
        Voice::Live => assert_eq!(evidence, None),
    }
    drop(page);
    drop(browser);
    Some(Seen { probe, received, text_reply, camera, threads, gestures, gesture_answers, starts })
}

/// [`Seen::text_reply`]: another agent's text in the call that is up, sent
/// now unless the session `opening` it already had it.
fn text_in_call(h: &Path, codex: &Path, voice: Voice, opening: Option<&str>) -> Vec<Value> {
    let text = opening.unwrap_or("Your build passed");
    if opening.is_none() {
        start_session(h, &json!({"initialText": text}));
    }
    wait_for(Duration::from_secs(20), "the text in the call", || match voice {
        Voice::Live => Some(jsonl(codex, "appended.jsonl")).filter(|a| a.len() >= 2),
        Voice::Realtime => {
            let received = std::fs::read_to_string(codex.join(realtime::RECEIVED_FILE)).unwrap_or_default();
            let sent: Vec<Value> = received.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
            let from = sent.iter().position(|m| m["item"]["content"][0]["text"] == text)?;
            Some(sent[from..].to_vec()).filter(|s| s.len() >= 2)
        }
    })
}

/// The lines of a JSON-lines file in `dir`, parsed.
fn jsonl(dir: &Path, file: &str) -> Vec<Value> {
    let text = std::fs::read_to_string(dir.join(file)).unwrap_or_default();
    text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// The `n`th event of `kind` the page received: its index in the probe's
/// `events`, as the probe tags what the page did while handling it.
fn event_index(p: &Value, kind: &str, n: usize) -> usize {
    let events = p["events"].as_array().unwrap();
    events.iter().enumerate().filter(|(_, e)| e["type"] == kind).nth(n).map_or_else(|| panic!("no {kind} #{n} in {p}"), |(i, _)| i)
}

/// When the page received the `n`th event of `kind` (ms, page clock).
fn event_at(p: &Value, kind: &str, n: usize) -> f64 {
    p["events"][event_index(p, kind, n)]["at"].as_f64().unwrap()
}

/// The event the probe tagged a record with: the one the page was handling.
fn handled(record: &Value) -> Option<usize> {
    record["event"].as_u64().map(|i| i as usize)
}

/// The speaking flag the page posted: (when, on, the event it was handling).
fn speaking(p: &Value) -> Vec<(f64, bool, Option<usize>)> {
    p["speaking"].as_array().unwrap().iter().map(|s| (s["at"].as_f64().unwrap(), s["on"].as_bool().unwrap(), handled(s))).collect()
}

/// The subtitles and the speaking flag: in order, on time, and the cut
/// reply's later lines never.
fn check_subtitles_and_barge_in(p: &Value, voice: Voice) {
    let shown = lines_shown(p);
    let lines: Vec<&str> = shown.iter().map(|(_, t, _)| *t).collect();

    // When the droid's voice starts, is cut off (and the event that cuts it)
    // and starts again, all on the page's clock as the page read the events;
    // and what makes its first two lines due:
    // - A Realtime API reply's first line is due when the page has both its
    //   audio start and its words: as it handles the later of the two. The
    //   second is due 29 characters (1.94 s) of speech after the voice
    //   started, on the page's own timer.
    // - GPT-Live's words show as they are heard: with no voice from the
    //   fake peer, LIVE_LEAD_MS after they arrive, on the page's timer. The
    //   first line is whole with the second piece, the second line is the
    //   third piece.
    let (started, cut_by, next, first_by, second) = match voice {
        Voice::Realtime => {
            let started = event_at(p, "output_audio_buffer.started", 0);
            let words = event_index(p, "response.output_audio_transcript.delta", 0);
            (
                started,
                event_index(p, "output_audio_buffer.cleared", 0),
                event_at(p, "output_audio_buffer.started", 1),
                event_index(p, "output_audio_buffer.started", 0).max(words),
                started + 29.0 * SAY_MS_PER_CHAR,
            )
        }
        Voice::Live => (
            event_at(p, "output_transcript.added", 0),
            event_index(p, "turn.done", 0),
            event_at(p, "output_transcript.added", 3),
            event_index(p, "output_transcript.added", 1),
            event_at(p, "output_transcript.added", 2) + LIVE_LEAD_MS,
        ),
    };
    let cut = p["events"][cut_by]["at"].as_f64().unwrap();
    // The lines in order; the cut reply's words after the cut never. A line
    // already due when the page reads the cut was heard, so it shows: on
    // the Realtime API the third line is due 48 characters into the reply,
    // 0.6 s after the cut is sent, so it shows only if the page read the
    // cut late (a slow runner). Within 100 ms of that either is right.
    let mut want = vec![script::FIRST, script::SECOND, script::NEXT];
    if voice == Voice::Realtime {
        let third_due = started + 48.0 * SAY_MS_PER_CHAR;
        let heard = if (cut - third_due).abs() < 100.0 { lines.contains(&script::CUT) } else { cut > third_due };
        if heard {
            want.insert(2, script::CUT);
        }
    }
    assert_eq!(lines, want, "subtitles (cut read {:.0} ms into the reply): {p}", cut - started);
    assert!(!lines.contains(&script::AFTER_CUT), "words after the cut showed: {p}");

    // A line shows when it is due, never before. A line an event makes due
    // shows as the page handles that event: the probe tags the line with
    // the event the page was handling as it set it. No time bound: the page
    // may take its time over the event (a loaded Windows runner once took
    // 181 ms from reading the words to the line's layout), but it shows the
    // line in that same task, neither before nor in a later one. A line the page's
    // timer makes due may show late on a busy page, as a timer fires when
    // the page is free.
    let on = |n: usize, by: usize| {
        let (at, text, event) = shown[n];
        assert_eq!(event, Some(by), "{text:?} shown at {at} while the page handled event {event:?}, not {by} ({}): {p}", p["events"][by]);
    };
    // A line the page's timer makes due: never before it, and no bound on
    // how late (a timer fires when the page is free; the order above holds
    // all the same).
    if voice == Voice::Live {
        // Grown word by word: whole once its last word is heard.
        let due = p["events"][first_by]["at"].as_f64().unwrap() + LIVE_LEAD_MS;
        let first = shown[0].0;
        assert!(first >= due - 50.0, "first line whole at {first}, due at {due}");
    } else {
        on(0, first_by);
    }
    let (first, at) = (shown[0].0, shown[1].0);
    assert!(at >= second - 50.0, "second line at {at}, due at {second} (first at {first})");

    // The server's cut: the page says the voice stopped as it handles it.
    let speaking = speaking(p);
    assert!(speaking.iter().any(|(_, on, by)| !on && *by == Some(cut_by)), "no stop as the page handled the cut (event {cut_by}): {p}");
    assert!(speaking.iter().any(|(at, on, _)| *on && *at < cut), "speaking never started: {p}");

    // And the worker leaves `speaking` before the next reply starts.
    let frames: Vec<(f64, &str)> =
        p["frames"].as_array().unwrap().iter().filter_map(|f| Some((f["at"].as_f64()?, f["state"].as_str()?))).collect();
    assert!(frames.iter().any(|(_, s)| *s == "speaking"), "the worker never showed speaking: {p}");
    assert!(frames.iter().any(|(at, s)| *s == "listening" && (cut..next).contains(at)), "still speaking after the cut: {p}");
}

/// The subtitle lines the page showed: (when, text, the event it was
/// handling). A streamed line that grew word by word is one line, as it
/// was when whole, shown when it became whole.
fn lines_shown(p: &Value) -> Vec<(f64, &str, Option<usize>)> {
    let mut shown: Vec<(f64, &str, Option<usize>)> = Vec::new();
    for s in p["subtitles"].as_array().unwrap() {
        let (Some(at), Some(text)) = (s["at"].as_f64(), s["text"].as_str()) else { continue };
        if text.is_empty() {
            continue;
        }
        match shown.last_mut() {
            Some(last) if text.starts_with(last.1) => *last = (at, text, handled(s)),
            _ => shown.push((at, text, handled(s))),
        }
    }
    shown
}

/// A false trigger (`speech_started` with no cut from the server) leaves
/// the droid talking.
fn check_false_trigger(p: &Value) {
    let trigger = event_at(p, "input_audio_buffer.speech_started", 1);
    let end = event_at(p, "output_audio_buffer.stopped", 0);
    let speaking = speaking(p);
    assert!(
        !speaking.iter().any(|(at, on, _)| !on && (trigger - 1.0..end - 1.0).contains(at)),
        "the voice was reported stopped after a false trigger: {p}"
    );
}

/// The `input_image` URLs the page sent.
fn images(messages: &[Value]) -> Vec<String> {
    messages
        .iter()
        .filter(|m| m["type"] == "conversation.item.create")
        .flat_map(|m| m["item"]["content"].as_array().cloned().unwrap_or_default())
        .filter(|c| c["type"] == "input_image")
        .map(|c| c["image_url"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// The tray's camera switch (`portos-tray` first-run page) runs
/// `instances update agent --config <the droid's config with camera>`; the
/// agent plugin's schema takes it.
#[test]
fn the_trays_camera_switch_is_saved() {
    let th = home_with_droid("realtime", false, "");
    let file = th.home.instances_dir().join("agent.toml");
    let table: toml::Table = toml::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let mut config = serde_json::to_value(&table["config"]).unwrap();
    config["camera"] = json!(true);
    let o = run(th.path(), &["--json", "instances", "update", "agent", "--config", &config.to_string()]);
    assert!(o.status.success(), "{}", text(&o));
    let table: toml::Table = toml::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(table["config"]["camera"].as_bool(), Some(true), "{table}");
}

/// The page's `session.context.append` notes. It sends none: GPT-Live's
/// rules come with the call's start ([`camera_rule`], [`gesture_rule`]).
fn notes(messages: &[Value]) -> Vec<String> {
    messages
        .iter()
        .filter(|m| m["type"] == "session.context.append")
        .flat_map(|m| m["content"].as_array().cloned().unwrap_or_default())
        .map(|c| c["text"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// Whether a call started GPT-Live with a developer rule that names `what`.
fn told(start: &Value, what: &str) -> bool {
    let items = start["initialItems"].as_array();
    items.is_some_and(|i| i.iter().any(|i| i["role"] == "developer" && i["text"].as_str().is_some_and(|t| t.contains(what))))
}

/// Every call started GPT-Live with the camera rule and quiet hand-off
/// progress; or, with `on` false, with neither.
fn camera_rule(seen: &Seen, on: bool) {
    assert!(!seen.starts.is_empty(), "no call started");
    for s in &seen.starts {
        let quiet = s["codexResponseHandoffMode"] == "commentary";
        assert!(told(s, "camera tool") == on && quiet == on, "call start: {s}");
    }
}

/// Every call started GPT-Live with the gesture rule, or, with `on`
/// false, without it.
fn gesture_rule(seen: &Seen, on: bool) {
    assert!(!seen.starts.is_empty(), "no call started");
    for s in &seen.starts {
        assert!(told(s, "gesture tool") == on, "call start: {s}");
    }
}

fn no_video(seen: &Seen) {
    camera_rule(seen, false);
    let media = seen.probe["media"].as_array().unwrap();
    assert!(!media.is_empty() && media.iter().all(|c| c.get("video").is_none_or(|v| v == &json!(false))), "video asked for: {media:?}");
    assert!(images(&seen.messages()).is_empty(), "a frame was sent");
    assert!(notes(&seen.messages()).is_empty(), "a note was sent");
    assert!(seen.camera.is_empty(), "the camera tool ran: {:?}", seen.camera);
    assert!(!seen.threads.is_empty() && !seen.threads.contains("camera"), "threads: {}", seen.threads);
}

/// The call asked for the camera and the brain's `camera` tool got a JPEG
/// of at most 640 px within the page's 64 KiB cap.
fn the_tool_saw(seen: &Seen) {
    let media = seen.probe["media"].as_array().unwrap();
    assert!(media.first().is_some_and(|c| c["video"].is_object() && c["audio"].is_object()), "{media:?}");
    assert!(
        seen.threads.lines().all(|l| l.ends_with("tools: show_surface,update_surface,close_surface,camera,gesture,end_call")),
        "threads: {}",
        seen.threads
    );
    let first = &seen.camera[0];
    assert_eq!(first["success"], true, "{first}");
    assert_eq!(first["image"]["mime"], "image/jpeg", "{first}");
    assert_eq!(first["image"]["jpeg"], true, "{first}");
    let bytes = first["image"]["bytes"].as_u64().unwrap();
    assert!(bytes > 0 && bytes <= 64 * 1024, "{bytes} bytes");
    eprintln!("camera tool: a JPEG of {bytes} bytes");
}

#[test]
fn realtime_subtitles_barge_in_and_a_camera_frame() {
    let Some(seen) = voice_call("realtime_subtitles_barge_in_and_a_camera_frame", Voice::Realtime, true, true, "", None) else { return };
    check_subtitles_and_barge_in(&seen.probe, Voice::Realtime);
    // Another agent's text during the call: the page sends it on the call's
    // channel as the user's, and asks for the reply.
    let sent = seen.text_reply.as_ref().unwrap();
    let text = json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Your build passed"}]});
    assert_eq!(sent[..2], [json!({"type": "conversation.item.create", "item": text}), json!({"type": "response.create"})]);
    check_false_trigger(&seen.probe);
    // The camera was asked for, with the microphone, and the tool saw.
    the_tool_saw(&seen);

    // One frame, when the user started speaking: a JPEG of at most 640 px,
    // in one message within the data channel's default limit.
    let limit = realtime::DEFAULT_MESSAGE_MAX as usize;
    assert!(seen.received.iter().all(|m| m.len() <= limit), "a message over {limit} bytes");
    let frames = images(&seen.messages());
    assert_eq!(frames.len(), 1, "frames sent: {}", frames.len());
    assert!(notes(&seen.messages()).is_empty(), "a note was sent on the Realtime API");
    // The Realtime API sees the frames itself: no GPT-Live rules.
    camera_rule(&seen, false);
    gesture_rule(&seen, false);
    let data = frames[0].strip_prefix("data:image/jpeg;base64,").expect("a JPEG data URL");
    let jpeg = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
    assert_eq!(&jpeg[..3], [0xFF, 0xD8, 0xFF], "not a JPEG");
    let (w, h) = jpeg_size(&jpeg).expect("a JPEG frame header");
    assert!(w > 0 && h > 0 && w.max(h) <= 640, "{w}x{h}");
    eprintln!("camera frame: {w}x{h}, {} bytes of JPEG", jpeg.len());
}

/// Another agent's session with the droid asleep on the Realtime API: the
/// page makes the call Talk makes, and once it is up and the droid quiet,
/// sends the text on the call's channel as the user's and asks for the reply.
#[test]
fn realtime_another_agents_session_calls_and_sends_its_text() {
    let call = Call { voice: Voice::Realtime, camera: false, text_reply: false, extra_js: "", config: "", fake_files: &[] };
    let body = json!({"initialText": "Your build passed"});
    let Some(seen) = voice_call_from("realtime_another_agents_session_calls_and_sends_its_text", &call, &body) else { return };
    let sent = seen.text_reply.as_ref().unwrap();
    let text = json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Your build passed"}]});
    assert_eq!(sent[..2], [json!({"type": "conversation.item.create", "item": text}), json!({"type": "response.create"})]);
    assert_eq!(sent.iter().filter(|m| m["type"] == "conversation.item.create" && m["item"] == text).count(), 1, "sent once: {sent:?}");
    assert_eq!(seen.starts.len(), 1, "one call: {:?}", seen.starts);
}

/// Another agent's session with the droid asleep on GPT-Live: the brain
/// answers, then the page makes the call Talk makes, and once it is up the
/// text and the answer go into it for GPT-Live to speak (not in the call's
/// start, where GPT-Live took some 17 seconds to say it).
#[test]
fn live_another_agents_session_calls_with_the_answer() {
    let call = Call { voice: Voice::Live, camera: false, text_reply: false, extra_js: "", config: "", fake_files: &[] };
    let body = json!({"initialText": "Your build passed"});
    let Some(seen) = voice_call_from("live_another_agents_session_calls_with_the_answer", &call, &body) else { return };
    assert_eq!(seen.starts.len(), 1, "one call: {:?}", seen.starts);
    assert!(!seen.starts[0]["initialItems"].to_string().contains("Your build passed"), "{:?}", seen.starts);
    assert_eq!(
        seen.text_reply.unwrap(),
        [
            json!({"method": "thread/realtime/appendText", "thread": "thread-1", "role": "user", "text": "Your build passed"}),
            json!({"method": "thread/realtime/appendSpeech", "thread": "thread-1", "role": null, "text": "You said: Your build passed"}),
        ]
    );
}

/// Also a gesture while the droid speaks: it plays, and the voice goes on.
#[test]
fn realtime_subtitles_and_barge_in_without_the_camera_and_a_gesture() {
    let test = "realtime_subtitles_and_barge_in_without_the_camera_and_a_gesture";
    let Some(seen) = voice_call(test, Voice::Realtime, false, false, VOICE_LEVEL, Some("nod")) else { return };
    check_subtitles_and_barge_in(&seen.probe, Voice::Realtime);
    no_video(&seen);
    check_gesture_while_speaking(&seen, "nod");
}

/// A page that reads the cut late (a busy machine) shows the line that was
/// due by then, and the next reply's first line replaces it at once.
/// A page held up as the call opens reads the droid's first words late; the
/// lines and the cut still come as they would on a quick one.
#[test]
fn realtime_a_page_held_up_as_the_call_opens() {
    let Some(seen) = voice_call("realtime_a_page_held_up_as_the_call_opens", Voice::Realtime, false, false, BUSY_AT_OPEN, None) else {
        return;
    };
    check_subtitles_and_barge_in(&seen.probe, Voice::Realtime);
}

/// The probe's message to the fake peer is the one it waits for.
#[test]
fn the_probe_tells_the_peer_what_it_waits_for() {
    assert!(PROBE.contains(&format!("type: \"{}\"", realtime::READ_TYPE)), "{PROBE}");
}

#[test]
fn realtime_a_cut_read_late() {
    let Some(seen) = voice_call("realtime_a_cut_read_late", Voice::Realtime, false, false, BUSY_AT_SPEECH, None) else { return };
    let p = &seen.probe;
    check_subtitles_and_barge_in(p, Voice::Realtime);
    let subtitles = p["subtitles"].as_array().unwrap();
    assert!(subtitles.iter().any(|s| s["text"] == script::CUT), "the page was busy past the third line, which shows: {p}");
    // The next reply's line is whole with its transcript (`...done`, after
    // its voice started): it replaces the cut reply's line as the page
    // handles that, with no wait for the cut line's reading time.
    let whole = event_index(p, "response.audio_transcript.done", 0);
    let shown = subtitles.iter().find(|s| s["text"] == script::NEXT).unwrap();
    assert_eq!(handled(shown), Some(whole), "the next reply's line {shown} showed apart from its transcript ({}): {p}", p["events"][whole]);
}

/// A call Codex answers later than the session's idle time
/// (`session_idle_seconds`, here 15 s, which leaves a loaded machine's
/// page time to ask; the answer comes 17 s after it does):
/// setting the call up is not the user being quiet, so the session stays
/// open and the call goes ahead. Before, the session closed while the page
/// waited for the answer, and the page hung up. While the page waits, its
/// call button says Codex is slow, until the call is up.
#[test]
fn realtime_a_call_slow_to_answer() {
    let test = "realtime_a_call_slow_to_answer";
    let config = "session_idle_seconds = 15\n";
    // The call button's statuses, kept in the probe the test reads.
    let status = format!("{STATUS_PROBE}\nwindow.__probe.status = window.__status;");
    let Some(seen) = voice_call_with(test, Voice::Realtime, false, false, &status, config, &[("fake-call-delay-ms", "17000")]) else {
        return;
    };
    let states: Vec<&str> = seen.probe["frames"].as_array().unwrap().iter().filter_map(|f| f["state"].as_str()).collect();
    let up = states.iter().position(|s| *s == "listening").expect("the session never listened");
    assert!(!states[up..].contains(&"idle"), "the session closed during the call: {states:?}");
    check_subtitles_and_barge_in(&seen.probe, Voice::Realtime);
    let shown: Vec<&str> = seen.probe["status"]["shown"].as_array().unwrap().iter().filter_map(|s| s["text"].as_str()).collect();
    let slow = shown.iter().position(|s| *s == "Connecting… (Codex is slow)").unwrap_or_else(|| panic!("never slow: {shown:?}"));
    assert_eq!(shown[slow - 1], "Connecting…", "{shown:?}");
    assert!(shown[slow + 1..].iter().any(|s| ["Listening", "Thinking", "Speaking"].contains(s)), "{shown:?}");
}

#[test]
fn live_subtitles_barge_in_the_camera_tool_and_a_text_reply() {
    let Some(seen) = voice_call("live_subtitles_barge_in_the_camera_tool_and_a_text_reply", Voice::Live, true, true, "", None) else {
        return;
    };
    check_subtitles_and_barge_in(&seen.probe, Voice::Live);
    // GPT-Live sees through the brain's tool; it takes no image items.
    the_tool_saw(&seen);
    assert!(images(&seen.messages()).is_empty(), "a frame was sent to GPT-Live");
    // GPT-Live is told, from the call's start, that its backend can look
    // and can move the character; the page sends no note.
    camera_rule(&seen, true);
    gesture_rule(&seen, true);
    assert!(notes(&seen.messages()).is_empty(), "the page sent a note");
    // Another agent's text during the call: the brain answers it, and the
    // text and the answer go into the call, which says the answer. No
    // second call.
    assert_eq!(
        seen.text_reply.unwrap(),
        [
            json!({"method": "thread/realtime/appendText", "thread": "thread-1", "role": "user", "text": "Your build passed"}),
            json!({"method": "thread/realtime/appendSpeech", "thread": "thread-1", "role": null, "text": "You said: Your build passed"}),
        ]
    );
    assert_eq!(seen.starts.len(), 1, "{:?}", seen.starts);
}

/// The speaking flag the page sends as on for the droid's last reply
/// (every on after the first) reaches the worker 3 s late, as from a page
/// held up: the off the page sends as the reply ends (1.5 s later in the
/// fake script; on a loaded runner, within a millisecond) would overtake it
/// if the page did not wait for its answer, and the worker would think the
/// droid still talks. A held flag counts as `out` in [`PROBE`]; the first
/// reply's flags, which the barge-in checks time, go as usual.
const SPEAKING_ON_LATE: &str = r#"
(() => {
  const f = window.fetch;
  let ons = 0;
  window.fetch = (u, o) => {
    if (!String(u).startsWith("/v1/speaking") || String(o && o.body) !== "1" || ons++ === 0) return f(u, o);
    window.__probe.out++;
    return new Promise((resolve) => setTimeout(resolve, 3000)).then(() => {
      window.__probe.out--;
      return f(u, o);
    });
  };
})();
"#;

/// `camera = true` on a computer with no camera: the call goes on with the
/// voice only, and the brain's `camera` tool gets the typed error. The
/// speaking flags reach the worker in the order the page sent them, even
/// when one is late ([`SPEAKING_ON_LATE`]): the droid listens again once the
/// script's last word is said.
#[test]
fn live_the_camera_tool_without_a_camera() {
    let late = [NO_CAMERA, SPEAKING_ON_LATE].join("\n");
    let Some(seen) = voice_call("live_the_camera_tool_without_a_camera", Voice::Live, true, false, &late, None) else { return };
    check_subtitles_and_barge_in(&seen.probe, Voice::Live);
    assert!(
        seen.threads.lines().all(|l| l.ends_with("tools: show_surface,update_surface,close_surface,camera,gesture,end_call")),
        "threads: {}",
        seen.threads
    );
    assert_eq!(seen.camera[0], json!({"success": false, "image": null, "reason": "NO_CAMERA"}));
    assert!(notes(&seen.messages()).is_empty(), "the page sent a note");
    gesture_rule(&seen, true);
    // The setting is on: GPT-Live hands visual questions over, and the
    // brain's tool says there is no camera.
    camera_rule(&seen, true);
}

/// GPT-Live's voice for the fake peer, which sends no audio, as a real
/// call's sounded: each word is heard a while after it arrives
/// (`output_transcript.added`), for as long as its characters take to say
/// ([`realtime::long::MS_PER_CHAR`]), so the voice pauses where the words
/// do. The while grows with each sentence, from 300 ms by 300 ms, as on a
/// real call (0.1 s to 1 s). The page's voice analyser gets a tone while a
/// word is heard. When each word is heard: `__heard` (time, text). Each
/// text the page sets on the subtitle strip, with when the page last told
/// its subtitles the voice became audible again (`audible`) if it was in
/// the same task: `__sets` (time, text, that time or null). Each read of
/// the analyser that got a level other than the read before it (loud or
/// quiet): `__levels` (its frame's time, as the page's analyser loop
/// gets it, the time of the read, loud).
const LIVE_VOICE: &str = r#"
(() => {
  const PER_CHAR = __PER_CHAR__;
  let loud = 0;
  let sentence = 0;
  window.__heard = [];
  const channel = RTCPeerConnection.prototype.createDataChannel;
  RTCPeerConnection.prototype.createDataChannel = function (...args) {
    const dc = channel.apply(this, args);
    dc.addEventListener("message", (e) => {
      let m;
      try { m = JSON.parse(e.data); } catch { return; }
      if (m.type !== "output_transcript.added") return;
      const text = m.item.text;
      const lag = 300 + 300 * sentence;
      if (/[.!?]$/.test(text)) sentence += 1;
      setTimeout(() => {
        loud += 1;
        window.__heard.push([performance.now(), text]);
        setTimeout(() => { loud -= 1; }, Array.from(text).length * PER_CHAR);
      }, lag);
    });
    return dc;
  };
  // The time of the frame being drawn, as requestAnimationFrame passes it.
  let frame = null;
  const raf = window.requestAnimationFrame;
  window.requestAnimationFrame = function (f) {
    return raf.call(window, (t) => { frame = t; return f(t); });
  };
  window.__levels = [];
  const read = AnalyserNode.prototype.getFloatTimeDomainData;
  AnalyserNode.prototype.getFloatTimeDomainData = function (data) {
    read.call(this, data);
    if (loud > 0) for (let i = 0; i < data.length; i++) data[i] = 0.3 * Math.sin(i * 0.2);
    const levels = window.__levels;
    const on = loud > 0;
    if (!levels.length || levels[levels.length - 1][2] !== on) levels.push([frame, performance.now(), on]);
  };
  // The page's subtitles, as captions.js defines them: each `audible`,
  // remembered until the page's task is done.
  let voiced = null;
  window.__sets = [];
  let defined;
  Object.defineProperty(window, "DroidCaptions", {
    configurable: true,
    get: () => defined,
    set(v) {
      const create = v.create;
      defined = Object.assign({}, v, {
        create(...args) {
          const c = create(...args);
          const audible = c.audible.bind(c);
          c.audible = () => {
            voiced = performance.now();
            queueMicrotask(() => { voiced = null; });
            return audible();
          };
          return c;
        },
      });
    },
  });
  // After the probe's own setter (added on the same event, earlier).
  document.addEventListener("DOMContentLoaded", () => {
    const strip = document.getElementById("subtitle");
    const own = Object.getOwnPropertyDescriptor(strip, "textContent");
    Object.defineProperty(strip, "textContent", {
      configurable: true,
      get: own.get,
      set(v) {
        window.__sets.push([performance.now(), v == null ? "" : String(v), voiced]);
        own.set.call(this, v);
      },
    });
  });
  window.__probe.heard = window.__heard;
  window.__probe.sets = window.__sets;
  window.__probe.levels = window.__levels;
})();
"#;

/// GPT-Live's subtitles keep up with its voice. Its words run ahead of its
/// voice, by more as the reply goes on ([`LIVE_VOICE`]). A line used to
/// show only once its last word arrived, 2.3 to 3.3 s after its first was
/// heard here. Now each line after the first shows as the page hears the
/// voice start it, after the pause before it, and grows as its words are
/// heard; nothing is left out and no line is longer than two rows. No
/// bound on the time: the page shows each such line in the same task as it
/// tells its subtitles the voice is audible again, after that line's first
/// word was heard and before the next line's (on a quiet machine, within
/// 20 ms of it). The first line, with no voice heard yet, shows by the
/// default lead (50 ms before its voice here).
///
/// The page hears a pause only in the frames it reads its voice analyser
/// on. A busy machine may read none in a pause, its frames and the
/// stand-in's timers held up together (CI's macOS runner did, once in a
/// while, on the shortest pause here, 250 ms): the page then shows the line a
/// second after its words arrive, as captions.js does when it hears no
/// pause. That is allowed only if the analyser, read as the page reads it,
/// heard the voice go on after no pause of `VOICE_PAUSE_MS` from that
/// line's first word until it showed.
/// Records the readings drawn over the subtitle line (`window.__probe.ruby`):
/// each time the strip changes, its `lang` and each `<ruby>`'s base text
/// and `<rt>`.
const RUBY_PROBE: &str = r#"
document.addEventListener("DOMContentLoaded", () => {
  const strip = document.getElementById("subtitle");
  const p = window.__probe;
  p.ruby = [];
  new MutationObserver(() => {
    const rubies = Array.from(strip.querySelectorAll("ruby"), (r) => [r.firstChild ? r.firstChild.textContent : "", r.querySelector("rt") ? r.querySelector("rt").textContent : ""]);
    if (rubies.length) p.ruby.push({ lang: strip.lang, rubies });
  }).observe(strip, { childList: true, subtree: true, characterData: true, attributes: true });
});
"#;

/// A GPT-Live reply in Japanese: the subtitle shows it with furigana over
/// its kanji, as ruby (`<rt>`) above the line, which the worker read from
/// its compiled-in dictionaries (`POST /v1/readings`); none over its kana.
#[test]
fn live_subtitles_have_readings_over_japanese() {
    let test = "live_subtitles_have_readings_over_japanese";
    let reply = "今日は家で寿司を食べます。";
    let Some(seen) = voice_call_with(test, Voice::Live, false, false, RUBY_PROBE, "", &[("fake-long-reply", reply)]) else { return };
    let p = &seen.probe;
    let lines: Vec<&str> = lines_shown(p).iter().map(|l| l.1).collect();
    assert_eq!(lines, [reply], "{p}");
    let drawn = p["ruby"].as_array().and_then(|r| r.last()).unwrap_or_else(|| panic!("no readings drawn: {p}"));
    assert_eq!(drawn["lang"], "ja", "{drawn}");
    assert_eq!(drawn["rubies"], json!([["今日", "きょう"], ["家", "いえ"], ["寿司", "すし"], ["食", "た"]]), "{drawn}");
}

#[test]
fn live_subtitles_keep_up_with_a_long_reply() {
    let test = "live_subtitles_keep_up_with_a_long_reply";
    let voice = LIVE_VOICE.replace("__PER_CHAR__", &realtime::long::MS_PER_CHAR.to_string());
    let Some(seen) = voice_call_with(test, Voice::Live, false, false, &voice, "", &[("fake-long-reply", "")]) else { return };
    let p = &seen.probe;
    let heard: Vec<(f64, &str)> = p["heard"].as_array().unwrap().iter().map(|h| (h[0].as_f64().unwrap(), h[1].as_str().unwrap())).collect();
    let words: Vec<&str> = realtime::long::WORDS.split(' ').collect();
    assert_eq!(heard.len(), words.len(), "words heard: {heard:?}");
    let lines: Vec<&str> = lines_shown(p).iter().map(|l| l.1).collect();
    assert_eq!(lines.join(" "), realtime::long::WORDS, "lines {lines:?}");
    assert!(lines.iter().all(|l| l.chars().count() <= 84), "lines {lines:?}");
    assert!(lines.len() >= 4, "lines {lines:?}");
    // Each line as it first showed (with its first words): when, and when
    // the page heard the voice go on, if it showed then.
    let sets: Vec<(f64, &str, Option<f64>)> =
        p["sets"].as_array().unwrap().iter().map(|s| (s[0].as_f64().unwrap(), s[1].as_str().unwrap(), s[2].as_f64())).collect();
    let mut starts: Vec<(f64, Option<f64>)> = Vec::new();
    let mut last = "";
    for &(at, text, voiced) in &sets {
        if text.is_empty() {
            continue;
        }
        if last.is_empty() || !text.starts_with(last) {
            starts.push((at, voiced));
        }
        last = text;
    }
    assert_eq!(starts.len(), lines.len(), "{p}");
    // When each line's first word was heard, and the next line's.
    let mut word = 0;
    let mut firsts = Vec::new();
    for line in &lines {
        firsts.push(heard[word].0);
        word += line.split(' ').count();
    }
    firsts.push(f64::INFINITY);
    let timing: Vec<(&str, f64, Option<f64>)> = lines.iter().zip(&starts).zip(&firsts).map(|((l, (at, v)), f)| (*l, at - f, *v)).collect();
    eprintln!("each line against its first word heard (ms): {:?}", timing.iter().map(|t| (t.0, t.1.round())).collect::<Vec<_>>());
    // The call's first line: no voice was heard yet to time it by, so its
    // words' arrival plus the lead to start with.
    let due = event_at(p, "output_transcript.added", 0) + LIVE_LEAD_MS;
    assert!(starts[0].0 >= due - 50.0, "the first line at {}, due at {due}", starts[0].0);
    // When the page's analyser heard the voice go on after a pause.
    let levels: Vec<(f64, f64, bool)> = p["levels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l[0].as_f64().unwrap_or(f64::NAN), l[1].as_f64().unwrap(), l[2].as_bool().unwrap()))
        .collect();
    let onsets = voice_onsets(&levels);
    assert!(!onsets.is_empty(), "the page's analyser never heard the voice: {levels:?}");
    let mut word = 0;
    for (k, (line, late, voiced)) in timing.iter().enumerate() {
        let first = word;
        word += line.split(' ').count();
        if k == 0 {
            continue;
        }
        if let Some(voiced) = voiced {
            assert!((firsts[k]..firsts[k + 1]).contains(voiced), "{line:?} showed on the voice of another line: {timing:?}");
            continue;
        }
        // Shown a second after its words, with no pause heard before it:
        // none from when its first word was heard and the line before it
        // showed whole (the page's next line was this one) until it showed.
        let shown = starts[k].0;
        let whole = sets.iter().find(|s| s.1 == lines[k - 1]).map_or(f64::INFINITY, |s| s.0);
        if let Some(o) = onsets.iter().find(|o| (firsts[k].max(whole)..shown).contains(*o)) {
            panic!(
                "{line:?} showed {late:.0} ms from its first word heard, not as the voice went on ({:.0} ms from it): {timing:?}; the analyser's levels: {levels:?}",
                o - firsts[k]
            );
        }
        // Once the voice was heard at all; before, by the lead.
        let arrived = event_at(p, "output_transcript.added", first);
        let after = if onsets[0] < arrived { LIVE_MAX_LEAD_MS } else { LIVE_LEAD_MS };
        assert!(shown >= arrived + after, "{line:?} showed {:.0} ms after its words, with no pause heard: {timing:?}", shown - arrived);
        eprintln!("{line:?}: the page heard no pause before it (a slow frame); shown {:.0} ms after its words", shown - arrived);
    }
}

/// When the page's voice analyser, read each frame as `levels` tells
/// (`__levels` of [`LIVE_VOICE`]), heard the voice go on after a pause of
/// `VOICE_PAUSE_MS` or more by its frames' times, as avatar.js tells its
/// subtitles (`audible`): the times of those reads.
fn voice_onsets(levels: &[(f64, f64, bool)]) -> Vec<f64> {
    let mut quiet_since = Some(f64::NEG_INFINITY);
    let mut onsets = Vec::new();
    for &(frame, at, loud) in levels {
        if loud {
            if quiet_since.is_some_and(|q| frame - q >= VOICE_PAUSE_MS) {
                onsets.push(at);
            }
            quiet_since = None;
        } else {
            quiet_since.get_or_insert(frame);
        }
    }
    onsets
}

/// The width and height in a JPEG's first start-of-frame segment.
fn jpeg_size(b: &[u8]) -> Option<(u16, u16)> {
    let mut i = 2;
    while i + 9 < b.len() {
        if b[i] != 0xFF {
            return None;
        }
        let marker = b[i + 1];
        let len = usize::from(u16::from_be_bytes([b[i + 2], b[i + 3]]));
        if matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            return Some((u16::from_be_bytes([b[i + 7], b[i + 8]]), u16::from_be_bytes([b[i + 5], b[i + 6]])));
        }
        i += 2 + len;
    }
    None
}

/// The call's transcript the fake Codex passes on: the user asks for a
/// wave, the droid greets them (it never says "wave"), then the user asks
/// for a nod and the droid says it nods.
const ASKED_TO_WAVE_AND_NOD: &str = "user: Can you wave at me?
assistant: Hi there! How are you doing?
user: Nod if you agree.
assistant: Sure, nodding along.
";

/// The droid's words played a wave, then a nod, on the page; the brain's
/// `gesture` tool was never called.
fn check_gestures_said(seen: &Seen) {
    let g = &seen.gestures;
    assert!(seen.gesture_answers.is_empty(), "the gesture tool was called: {:?}", seen.gesture_answers);
    let played: Vec<&str> = g["played"].as_array().unwrap().iter().filter_map(|p| p["name"].as_str()).collect();
    assert_eq!(played, ["wave", "nod"], "{g}");
}

#[test]
fn realtime_gestures_the_droid_says_it_makes() {
    let test = "realtime_gestures_the_droid_says_it_makes";
    let files = [("fake-transcript-in-call", ASKED_TO_WAVE_AND_NOD)];
    let Some(seen) = voice_call_with(test, Voice::Realtime, false, false, "", "", &files) else { return };
    check_gestures_said(&seen);
    check_subtitles_and_barge_in(&seen.probe, Voice::Realtime);
}

#[test]
fn live_gestures_the_droid_says_it_makes() {
    let test = "live_gestures_the_droid_says_it_makes";
    let files = [("fake-transcript-in-call", ASKED_TO_WAVE_AND_NOD)];
    let Some(seen) = voice_call_with(test, Voice::Live, false, false, "", "", &files) else { return };
    check_gestures_said(&seen);
    check_subtitles_and_barge_in(&seen.probe, Voice::Live);
}

/// Whether a gesture's keyframes (`played[].keyframes`) move the eyes: one
/// of the properties a gesture animates differs between them.
fn moves(keyframes: &Value) -> bool {
    let frames = keyframes.as_array().map_or_default(Vec::as_slice);
    ["translate", "rotate", "scale"].iter().any(|p| frames.iter().any(|f| f[p] != frames[0][p]))
}

/// Whether the eyes were out of their rest in a sample (`samples[]`).
fn eyes_moved(sample: &Value) -> bool {
    let off = |p: &str, rest: &[&str]| sample[p].as_str().is_some_and(|v| v != "none" && !rest.contains(&v));
    off("translate", &["0px", "0px 0px"]) || off("rotate", &["0deg"]) || off("scale", &["1"])
}

/// The gesture the brain showed mid-reply played while the droid spoke, on
/// the eyes, with the voice's own movement of them still applied; the
/// subtitles and speaking flag (checked by the caller) went on as usual.
fn check_gesture_while_speaking(seen: &Seen, name: &str) {
    let g = &seen.gestures;
    assert_eq!(seen.gesture_answers, [json!({"name": name, "success": true, "reason": null})]);
    assert!(
        seen.threads.lines().all(|l| l.ends_with("tools: show_surface,update_surface,close_surface,gesture,end_call")),
        "threads: {}",
        seen.threads
    );
    let played = g["played"].as_array().unwrap();
    assert_eq!(played.len(), 1, "{g}");
    let at = played[0]["at"].as_f64().unwrap();
    assert_eq!(played[0]["name"], name, "{g}");
    let animation = format!("gesture-{name}");
    assert!(
        played[0]["animations"].as_array().unwrap().iter().any(|a| a["name"] == animation.as_str() && a["state"] == "running"),
        "no running {animation}: {g}"
    );
    // While the droid's first reply was being said, before the cut.
    let p = &seen.probe;
    let (started, cut) = (event_at(p, "output_audio_buffer.started", 0), event_at(p, "output_audio_buffer.cleared", 0));
    assert!((started..cut).contains(&at), "gesture at {at}, speech from {started} to {cut}");
    assert!(speaking(p).iter().any(|(t, on, _)| *on && *t < at), "not speaking when the gesture started: {p}");
    // It played its own length (a nod is 1.1 s): the page gave the eyes'
    // animation that length, and ended the gesture no sooner. Its end is the
    // page's timer, which fires when the page is free: no bound on how late.
    let ms = portos_agent::gestures::builtins().into_iter().find(|b| b.name == name).unwrap().duration_ms as f64;
    assert_eq!(played[0]["ms"], format!("{ms}ms"), "{g}");
    let ended = played[0]["ended"].as_f64().unwrap_or_else(|| panic!("the gesture never ended: {g}"));
    assert!(ended - at >= ms - 50.0, "played {} ms, not {ms}", ended - at);
    // It moved the eyes: its keyframes do, and so did the eyes once the page
    // had the animation under way. Until the page's rendering starts it
    // (`pending`) the eyes rest; a starved page (a loaded macOS runner drew
    // two frames in a whole nod) may sample none of it under way.
    let samples = g["samples"].as_array().unwrap();
    assert!(moves(&played[0]["keyframes"]), "the gesture's keyframes do not move the eyes: {g}");
    let under_way = |s: &&Value| s["pending"] == false && s["t"].as_f64().is_some_and(|t| t > 0.05 * ms && t < 0.95 * ms);
    if samples.iter().any(|s| under_way(&s)) {
        assert!(samples.iter().filter(under_way).any(eyes_moved), "the eyes did not move: {g}");
    }
    // The voice (VOICE_LEVEL) kept the mouth open all through it (it ended
    // before the cut), and its bounce of the eyes (`transform`, from the
    // level) was not replaced by the gesture's movement.
    let bounced = samples.iter().filter(|s| s["level"].as_f64().unwrap_or(0.0) > 0.0).collect::<Vec<_>>();
    assert!(bounced.len() * 10 >= samples.len() * 9, "the mouth closed during the gesture: {g}");
    assert!(
        bounced.iter().all(|s| s["transform"] != "none" && s["transform"] != "matrix(1, 0, 0, 1, 0, 0)"),
        "the voice's movement was lost during the gesture: {bounced:?}"
    );
    eprintln!(
        "gesture {name}: started {:.0} ms into the reply, played {:.0} ms, {} samples, {} under way, {} with voice",
        at - started,
        ended - at,
        samples.len(),
        samples.iter().filter(under_way).count(),
        bounced.len()
    );
}

/// Each built-in gesture plays on the page; the brain's `gesture` tool
/// gets typed errors for a name that is no gesture and when no page is
/// open. Text turns, `voice = "off"`, a (synthetic) VRM model, whose outline
/// shows only while the pointer is over it.
#[test]
fn each_gesture_plays_on_the_page() {
    let Some(exe) = browser::find_or_skip("each_gesture_plays_on_the_page") else { return };
    let dir = tempfile::tempdir().unwrap();
    let model = dir.path().join("droid.vrm");
    std::fs::write(&model, portos_agent::vrm::sample("VRMC_vrm")).unwrap();
    let vrm = format!("vrm = {}\n", toml::Value::String(model.display().to_string()));
    let th = home_with_droid("off", false, &vrm);
    let h = th.path();
    let _daemon = start_daemon(h);
    wait_for(Duration::from_secs(30), "the droid", || (state(h) == "idle").then_some(()));
    let codex = th.home.instance_data_dir("agent").join("codex");
    let answers = |n: usize| {
        wait_for(Duration::from_secs(20), "the gesture tool's answer", || Some(jsonl(&codex, "gesture.jsonl")).filter(|a| a.len() >= n))
    };

    // No page open: nothing can show it.
    start_session(h, &json!({"initialText": "gesture wave"}));
    assert_eq!(answers(1)[0], json!({"name": "wave", "success": false, "reason": "NO_AVATAR_PAGE"}));

    let url = std::fs::read_to_string(th.home.instance_data_dir("agent").join("avatar-url")).unwrap();
    let browser = Browser::launch(&exe, &h.join("browser-profile"), &h.join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with(&[GESTURE_PROBE, VRM_STUB].join("\n"), url.trim()).unwrap();
    wait_for(Duration::from_secs(30), "the page", || {
        let g = page.eval("window.__gestures || null").ok()?;
        (g["frames"].as_u64()? > 0 && g["mounted"] == true).then_some(())
    });

    let builtins = portos_agent::gestures::builtins();
    let started = Instant::now();
    for (i, gesture) in builtins.iter().enumerate() {
        start_session(h, &json!({"initialText": format!("gesture {}", gesture.name)}));
        let answer = answers(i + 2).pop().unwrap();
        assert_eq!(answer, json!({"name": gesture.name, "success": true, "reason": null}));
        wait_for(Duration::from_secs(10), "the page to play it", || {
            let played = page.eval("window.__gestures.played").ok()?;
            (played.as_array()?.len() > i).then_some(())
        });
    }
    let each = started.elapsed() / u32::try_from(builtins.len()).unwrap();

    // A name that is no gesture: a typed error, and the page plays nothing.
    start_session(h, &json!({"initialText": "gesture moonwalk"}));
    let answer = answers(builtins.len() + 2).pop().unwrap();
    assert_eq!(answer, json!({"name": "moonwalk", "success": false, "reason": "UNKNOWN_GESTURE"}));

    // Once the character shows, it plays them (the eyes are hidden).
    page.eval("window.__vrmReady()").unwrap();
    wait_for(Duration::from_secs(10), "the character", || {
        page.eval("document.body.classList.contains('vrm')").ok()?.as_bool()?.then_some(())
    });
    vrm_never_outlined(&mut page);
    start_session(h, &json!({"initialText": "gesture thumbs_up"}));
    answers(builtins.len() + 3);
    let g = wait_for(Duration::from_secs(10), "the last gesture to end", || {
        let g = page.eval("window.__gestures").ok()?;
        let played = g["played"].as_array()?;
        let done = played.len() > builtins.len() && played.last()?.get("ended").is_some();
        let fetched = g["fetched"].as_array()?.len() > builtins.len();
        let stopped = g["emotions"].as_array()?.last()?["name"].is_null();
        (done && fetched && stopped).then_some(g)
    });

    let played = g["played"].as_array().unwrap();
    let mut want: Vec<&str> = builtins.iter().map(|b| b.name.as_str()).collect();
    want.push("thumbs_up");
    assert_eq!(played.iter().map(|p| p["name"].as_str().unwrap()).collect::<Vec<_>>(), want, "{g}");
    for (i, p) in played.iter().enumerate() {
        // Counted once each: the unknown one never reached the page.
        assert_eq!(p["count"], i + 1, "{g}");
        let name = p["name"].as_str().unwrap();
        if i < builtins.len() {
            // The eyes play the animation of its name.
            let animation = format!("gesture-{name}");
            assert!(
                p["vrm"] == false
                    && p["animations"].as_array().unwrap().iter().any(|a| a["name"] == animation.as_str() && a["state"] == "running"),
                "{name}: no running {animation}: {p}"
            );
        } else {
            assert_eq!(p["vrm"], true, "{p}");
        }
    }
    // The runtime was asked for each, and got each definition from where it
    // looks: `/v1/emotes/<name>`.
    let emotions: Vec<&str> = g["emotions"].as_array().unwrap().iter().filter_map(|e| e["name"].as_str()).collect();
    assert_eq!(emotions, want, "{g}");
    // (Fetched at once, so they may finish in any order.)
    let mut fetched: Vec<String> = g["fetched"].as_array().unwrap().iter().map(Value::to_string).collect();
    let mut expected: Vec<String> = builtins
        .iter()
        .chain(builtins.iter().filter(|b| b.name == "thumbs_up"))
        .map(|b| json!({"name": b.name, "ok": true, "ms": b.duration_ms}).to_string())
        .collect();
    fetched.sort();
    expected.sort();
    assert_eq!(fetched, expected, "{g}");
    // The last played its length, then the character went back to its state:
    // the page gave it its own length and ended it no sooner. Its end is the
    // page's timer, which fires when the page is free (a loaded runner once
    // took 2.2 s over the 1.4 s): no bound on how late.
    let last = played.last().unwrap();
    let ms = builtins.iter().find(|b| b.name == "thumbs_up").unwrap().duration_ms;
    assert_eq!(last["ms"], format!("{ms}ms"), "{g}");
    let length = last["ended"].as_f64().unwrap() - last["at"].as_f64().unwrap();
    assert!(length >= ms as f64 - 50.0, "thumbs_up played {length} ms, not {ms}");
    eprintln!("gestures: {} played, {each:?} each from start-session to the page playing it", played.len());

    // With no session the character sleeps (Echo's "sleeping" pose); the
    // next session wakes it.
    let o = run(h, &["--no-ephemeral", "--json", "devices", "show", "agent/assistant"]);
    let id = serde_json::from_slice::<Value>(&o.stdout).unwrap()["attributes"]["session-id"].as_str().unwrap().to_owned();
    let body = json!({"sessionId": id}).to_string();
    let o = run(h, &["--no-ephemeral", "devices", "control", "agent/assistant", "assistant-session", "end-session", "--body", &body]);
    assert!(o.status.success(), "{}", text(&o));
    let last_pose = |page: &mut browser::Cdp| page.eval("window.__gestures.states.at(-1) || null").ok();
    wait_for(Duration::from_secs(10), "the character to sleep", || (last_pose(&mut page)? == "sleeping").then_some(()));
    start_session(h, &json!({"initialText": "hello"}));
    wait_for(Duration::from_secs(10), "the character to wake", || {
        last_pose(&mut page)?.as_str().is_some_and(|s| s != "sleeping").then_some(())
    });
}

/// Records the call's status, which the call button carries (its
/// `data-status`; there is no status pill or dot), each time it changes,
/// with what screen readers hear (`#call-status`) (`window.__status`), and
/// every `getUserMedia` and `/v1/call`.
const STATUS_PROBE: &str = r#"
(() => {
  const s = (window.__status = { shown: [], media: 0, calls: 0 });
  const md = navigator.mediaDevices;
  const gum = md.getUserMedia.bind(md);
  md.getUserMedia = (c) => { s.media++; return gum(c); };
  const f = window.fetch;
  window.fetch = (u, o) => {
    if (!/^\/v1\/call(\?|$)/.test(String(u))) return f(u, o);
    s.calls++;
    // A call the test has the worker refuse, as the worker would (502).
    if (window.__refuseCall) return Promise.resolve(new Response(window.__refuseCall, { status: 502 }));
    return f(u, o);
  };
  document.addEventListener("DOMContentLoaded", () => {
    // No status pill: the call button carries the status (`data-status`).
    s.pill = !!document.getElementById("status");
    const el = document.getElementById("call");
    if (!el) return;
    let last = null;
    new MutationObserver(() => {
      const text = el.dataset.status || "";
      const heard = document.getElementById("call-status");
      if (text !== last) s.shown.push({ text, kind: el.dataset.kind || "", heard: heard ? heard.textContent : null });
      last = text;
    }).observe(el, { attributes: true });
  });
})();
"#;

/// The lines of the fake Codex's `calls.log`.
fn calls(codex: &Path) -> Vec<String> {
    std::fs::read_to_string(codex.join("calls.log")).unwrap_or_default().lines().map(str::to_owned).collect()
}

/// A GPT-Live call that Codex loses on its side (its realtime connection
/// is reset, as on the user's machine: `thread/realtime/closed` with no
/// hang-up from anyone, and a thread that takes no more calls): the page
/// shows the call ended, and the next click on the character starts a new
/// session and a new call. Before, the clicks after such a drop did
/// nothing. The call button's status shows each step, and a call that fails shows
/// why in the error card.
#[test]
fn live_a_call_codex_drops_then_a_click_calls_again() {
    let Some(exe) = browser::find_or_skip("live_a_call_codex_drops_then_a_click_calls_again") else { return };
    let th = home_with_droid("live", false, "");
    let h = th.path();
    let _daemon = start_daemon(h);
    wait_for(Duration::from_secs(30), "the droid", || (state(h) == "idle").then_some(()));
    let codex = th.home.instance_data_dir("agent").join("codex");
    std::fs::create_dir_all(&codex).unwrap();
    // Long enough for the page to see the call up, even on a busy machine.
    std::fs::write(codex.join("fake-call-drop-ms"), "4000").unwrap();
    std::fs::write(codex.join("fake-call-drop-recovery"), "").unwrap();
    let url = std::fs::read_to_string(th.home.instance_data_dir("agent").join("avatar-url")).unwrap();
    let extra: Vec<OsString> = vec![format!("--use-file-for-fake-audio-capture={}", microphone(h).display()).into()];
    let browser = Browser::launch(&exe, &h.join("browser-profile"), &h.join("browser.log"), &extra);
    let mut page = browser.page();
    page.open_with(&[PROBE, STATUS_PROBE].join("\n"), url.trim()).unwrap();
    wait_for(Duration::from_secs(60), "the page", || {
        let p = page.eval("window.__probe || null").ok()?;
        p["frames"].as_array().is_some_and(|f| !f.is_empty()).then_some(())
    });
    let click = |page: &mut browser::Cdp| page.eval("document.getElementById('stage').click(), true").unwrap();

    for n in 1..=2 {
        click(&mut page);
        wait_for(Duration::from_secs(30), "the call", || (calls(&codex).iter().filter(|l| l.starts_with("v3")).count() == n).then_some(()));
        wait_for(Duration::from_secs(30), "Codex to drop the call", || {
            (calls(&codex).iter().filter(|l| *l == "dropped").count() == n).then_some(())
        });
        wait_for(Duration::from_secs(10), "the session to end", || (state(h) == "idle").then_some(()));
    }
    // A call that fails: the error card says why and what to do, and the
    // call button does not say the call ended.
    page.eval("window.__refuseCall = 'the call was refused', true").unwrap();
    click(&mut page);
    let card = wait_for(Duration::from_secs(30), "the failure shown", || {
        let card = browser::error_card(&mut page, "#problem");
        (card["hidden"] == false).then_some(card)
    });
    assert_eq!(card["title"], "Couldn't connect", "{card}");
    assert_eq!(card["code"], "CALL_FAILED", "{card}");
    assert_eq!(card["what"], "The voice call didn't start.", "{card}");
    assert_eq!(card["detail"], "the call was refused", "{card}");
    assert_eq!((&card["actions"], &card["right_gap"]), (&json!(["Try again"]), &json!(0)), "{card}");
    assert_eq!(card["dismiss"]["label"], "Dismiss", "an x dismisses it: {card}");
    wait_for(Duration::from_secs(10), "the session to end", || (state(h) == "idle").then_some(()));
    assert_eq!(browser::error_card(&mut page, "#problem")["hidden"], false, "the card stays once the session ends");

    // Idle again: once the failure has shown, the call button's status goes away and the
    // droid sleeps, its eyes half closed and breathing.
    wait_for(Duration::from_secs(15), "the status to clear", || {
        let s = page.eval("window.__status").ok()?;
        (s["shown"].as_array()?.last()?["text"] == "").then_some(())
    });
    // (A runner that asks for reduced motion gets still eyes.)
    let eyes = page
        .eval(
            "(() => { const e = getComputedStyle(document.querySelector('.eye'));              const still = matchMedia('(prefers-reduced-motion: reduce)').matches;              return [document.body.classList.contains('asleep'), e.animationName === (still ? 'none' : 'droid-breathe'), e.transform !== 'none']; })()",
        )
        .unwrap();
    assert_eq!(eyes, json!([true, true, true]));

    let status = page.eval("window.__status").unwrap();
    let shown: Vec<&str> = status["shown"].as_array().unwrap().iter().filter_map(|s| s["text"].as_str()).collect();
    // Idle, the call button's status shows nothing: no "Sleeping" or "Waiting".
    assert!(shown.iter().all(|s| !s.starts_with("Sleeping") && !s.starts_with("Waiting")), "{shown:?}");
    assert_eq!(status["calls"], 3, "{status}");
    assert_eq!(status["pill"], false, "no status pill: {status}");
    // Screen readers hear each status, from a live region that is not shown.
    assert!(status["shown"].as_array().unwrap().iter().all(|s| s["heard"] == s["text"]), "{status}");
    assert_eq!(calls(&codex).iter().filter(|l| l.starts_with("v3")).count(), 2);
    assert_eq!(shown.iter().filter(|s| **s == "Connecting…").count(), 3, "{shown:?}");
    assert_eq!(shown.iter().filter(|s| **s == "Call ended").count(), 2, "{shown:?}");
    assert!(shown.contains(&"Listening"), "{shown:?}");
    // The failure is not followed by "Call ended".
    let last = shown.iter().rposition(|s| *s == "Connecting…").unwrap();
    assert!(!shown[last..].contains(&"Call ended"), "{shown:?}");
}

// ---- The call button -----------------------------------------------------------

/// Records the call button's accessible name each time it changes (`""`
/// while hidden), the page's sounds (`droid-earcon`) and what it posts to
/// `/v1/ended`, in `window.__button`.
const BUTTON_PROBE: &str = r#"
(() => {
  const b = (window.__button = { names: [], earcons: [], ended: [] });
  const now = () => performance.now();
  window.addEventListener("droid-earcon", (e) => b.earcons.push({ at: now(), kind: e.detail.kind, played: e.detail.played }));
  const f = window.fetch;
  window.fetch = (u, o) => {
    if (String(u).startsWith("/v1/ended")) b.ended.push({ at: now(), body: String((o && o.body) || "") });
    return f(u, o);
  };
  document.addEventListener("DOMContentLoaded", () => {
    const el = document.getElementById("call");
    if (!el) return;
    let last = null;
    const record = () => {
      const name = el.hidden ? "" : el.getAttribute("aria-label");
      if (name !== last) b.names.push(name);
      last = name;
    };
    new MutationObserver(record).observe(el, { attributes: true });
    record();
  });
})();
"#;

/// The call button's accessible name now.
const BUTTON_NAME: &str = "document.getElementById('call').getAttribute('aria-label')";

/// The droid's page, open on a daemon running it, with the probes: the
/// daemon, the browser, the page and the fake Codex's home. With
/// `PORTOS_SCREENSHOTS` set, the page is the window's size (360 by 480)
/// over a dark desktop.
fn open_droid(th: &TestHome, exe: &Path) -> (Kill, Browser, browser::Cdp, PathBuf) {
    open_droid_ready(th, exe, true)
}

/// [`open_droid`]; with `idle` false, the page opens without waiting for
/// the droid to be ready.
fn open_droid_ready(th: &TestHome, exe: &Path, idle: bool) -> (Kill, Browser, browser::Cdp, PathBuf) {
    let h = th.path();
    let daemon = start_daemon(h);
    if idle {
        wait_for(Duration::from_secs(30), "the droid", || (state(h) == "idle").then_some(()));
    }
    let codex = th.home.instance_data_dir("agent").join("codex");
    std::fs::create_dir_all(&codex).unwrap();
    wait_for(Duration::from_secs(30), "the page's address", || {
        th.home.instance_data_dir("agent").join("avatar-url").is_file().then_some(())
    });
    let url = std::fs::read_to_string(th.home.instance_data_dir("agent").join("avatar-url")).unwrap();
    let extra: Vec<OsString> = vec![format!("--use-file-for-fake-audio-capture={}", microphone(h).display()).into()];
    let browser = Browser::launch(exe, &h.join("browser-profile"), &h.join("browser.log"), &extra);
    let mut page = browser.page();
    if std::env::var_os("PORTOS_SCREENSHOTS").is_some() {
        page.call("Emulation.setDeviceMetricsOverride", json!({"width": 360, "height": 480, "deviceScaleFactor": 2, "mobile": false}))
            .unwrap();
        page.call("Emulation.setDefaultBackgroundColorOverride", json!({"color": {"r": 38, "g": 50, "b": 56, "a": 1}})).unwrap();
    }
    page.open_with(&[PROBE, STATUS_PROBE, BUTTON_PROBE].join("\n"), url.trim()).unwrap();
    wait_for(Duration::from_secs(60), "the page", || {
        let p = page.eval("window.__probe || null").ok()?;
        p["frames"].as_array().is_some_and(|f| !f.is_empty()).then_some(())
    });
    (daemon, browser, page, codex)
}

/// Saves the page as `call-button-<name>.png` in `PORTOS_SCREENSHOTS`, if
/// set.
fn screenshot(page: &mut browser::Cdp, name: &str) {
    let Some(dir) = std::env::var_os("PORTOS_SCREENSHOTS") else { return };
    let shot = page.call("Page.captureScreenshot", json!({"format": "png"})).unwrap();
    let png = base64::engine::general_purpose::STANDARD.decode(shot["data"].as_str().unwrap()).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(Path::new(&dir).join(format!("call-button-{name}.png")), png).unwrap();
}

/// Presses `key` (`Tab`, `Enter` or ` `), as the keyboard does.
fn press(page: &mut browser::Cdp, key: &str) {
    let (code, vk, text) = match key {
        "Tab" => ("Tab", 9, ""),
        "Enter" => ("Enter", 13, "\r"),
        _ => ("Space", 32, " "),
    };
    for kind in ["keyDown", "keyUp"] {
        let mut event = json!({"type": kind, "key": key, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk});
        if kind == "keyDown" && !text.is_empty() {
            event["text"] = json!(text);
        }
        page.call("Input.dispatchKeyEvent", event).unwrap();
    }
}

/// The kinds of the sounds the page played, in order.
fn earcons(page: &mut browser::Cdp) -> Vec<String> {
    let b = page.eval("window.__button").unwrap();
    b["earcons"].as_array().unwrap().iter().map(|e| e["kind"].as_str().unwrap().to_owned()).collect()
}

/// The call's statuses on the call button, in order.
fn shown(page: &mut browser::Cdp) -> Vec<String> {
    let s = page.eval("window.__status").unwrap();
    s["shown"].as_array().unwrap().iter().filter_map(|s| s["text"].as_str().map(str::to_owned)).collect()
}

/// The call button on GPT-Live (with a character pack): a real button below the
/// character, outside it and the window's drag strip, named Talk while the
/// droid sleeps. Pressed from the keyboard it wakes the droid as a click
/// does (the wake sound, then the connect chime once the call is up), and
/// is named End call from then on. End call hangs up: the page tells the
/// worker (`/v1/ended`, `hang-up`), the session ends, the call button's status says the
/// call ended (with the falling sound) and the button is Talk again.
#[test]
fn live_the_call_button_talks_and_ends_the_call() {
    let Some(exe) = browser::find_or_skip("live_the_call_button_talks_and_ends_the_call") else { return };
    let shots = std::env::var_os("PORTOS_SCREENSHOTS").is_some();
    let th = home_with_droid("live", false, if shots { CLAUDIA_CHARACTER } else { FIXTURE_CHARACTER });
    let h = th.path();
    let (_daemon, _browser, mut page, codex) = open_droid(&th, &exe);
    let button = page
        .eval(
            "(() => { const b = document.getElementById('call'); return [b.tagName, b.type, b.getAttribute('aria-label'),              document.getElementById('stage').contains(b), b.closest('#droid-frame') !== null, b.hidden]; })()",
        )
        .unwrap();
    assert_eq!(button, json!(["BUTTON", "button", "Talk", false, false, false]));
    wait_for(Duration::from_secs(30), "the character", || {
        page.eval("document.body.dataset.character === 'ready'").ok()?.as_bool()?.then_some(())
    });
    // The keyboard reaches it (the first stop), and shows where it is.
    press(&mut page, "Tab");
    let ring = page
        .eval("(() => { const b = document.getElementById('call'); return [document.activeElement === b, getComputedStyle(b).outlineStyle]; })()")
        .unwrap();
    assert_eq!(ring, json!([true, "solid"]));
    screenshot(&mut page, "talk-claudia");

    press(&mut page, "Enter");
    assert_eq!(page.eval(BUTTON_NAME).unwrap(), "End call", "End call from the press on");
    wait_for(Duration::from_secs(30), "the call", || calls(&codex).iter().any(|l| l.starts_with("v3")).then_some(()));
    wait_for(Duration::from_secs(30), "the call up", || shown(&mut page).iter().any(|s| s == "Listening").then_some(()));
    wait_for(Duration::from_secs(10), "the connect chime", || (earcons(&mut page).len() == 2).then_some(()));
    assert_ne!(state(h), "idle");
    assert_eq!(page.eval(BUTTON_NAME).unwrap(), "End call");
    page.eval("document.activeElement.blur(), true").unwrap();
    screenshot(&mut page, "end-call-claudia");

    page.eval("document.getElementById('call').click(), true").unwrap();
    assert_eq!(page.eval(BUTTON_NAME).unwrap(), "Talk", "Talk again once hung up");
    wait_for(Duration::from_secs(10), "the session to end", || (state(h) == "idle").then_some(()));
    let b = page.eval("window.__button").unwrap();
    let ended: Vec<&str> = b["ended"].as_array().unwrap().iter().filter_map(|e| e["body"].as_str()).collect();
    assert_eq!(ended, ["hang-up"], "{b}");
    assert_eq!(earcons(&mut page), ["wake", "connect", "end"]);
    assert!(b["earcons"].as_array().unwrap().iter().all(|e| e["played"] == true), "{b}");
    let names: Vec<&str> = b["names"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert_eq!(names, ["Talk", "End call", "Talk"], "{b}");
    let shown = shown(&mut page);
    assert_eq!(shown.iter().filter(|s| *s == "Call ended").count(), 1, "{shown:?}");
    assert!(std::fs::read_to_string(h.join("daemon.log")).unwrap().contains("agent: the user hung up"));
    // One call: the hung-up session was not called again.
    assert_eq!(calls(&codex).iter().filter(|l| l.starts_with("v3")).count(), 1);
}

/// End call while the call still connects (Codex slow to answer, as when
/// the user's droid hung on Connecting…): the page stops, the worker ends
/// the session, and the late answer connects nothing. No connect chime, no
/// Listening; the call button's status says the call ended. The eyes, with the sounds off
/// (`sounds = false`): announced, not played.
#[test]
fn live_end_call_while_connecting_cancels_the_call() {
    let Some(exe) = browser::find_or_skip("live_end_call_while_connecting_cancels_the_call") else { return };
    let th = home_with_droid("live", false, "sounds = false\n");
    let h = th.path();
    let (_daemon, _browser, mut page, codex) = open_droid(&th, &exe);
    std::fs::write(codex.join("fake-call-delay-ms"), "3000").unwrap();
    screenshot(&mut page, "talk-eyes");
    page.eval("document.getElementById('stage').click(), true").unwrap();
    wait_for(Duration::from_secs(30), "the call to be asked for", || (page.eval("window.__status.calls").ok()? == 1).then_some(()));
    // Still connecting: the answer is 3 s away. A call that failed here
    // says why (the page's log has the call's error: "the droid didn't
    // answer" is the page's request to the worker failing, not a timeout).
    let status = shown(&mut page);
    if status.last().map(String::as_str) != Some("Connecting…") {
        let log = page.eval("window.__log").unwrap_or(Value::Null);
        let tail = |file: &str| {
            let text = std::fs::read_to_string(h.join(file)).unwrap_or_default();
            let lines: Vec<&str> = text.lines().collect();
            lines[lines.len().saturating_sub(40)..].join("\n")
        };
        panic!("not connecting: {status:?}\npage log: {log}\ndaemon log:\n{}\nbrowser log:\n{}", tail("daemon.log"), tail("browser.log"));
    }
    assert_eq!(page.eval(BUTTON_NAME).unwrap(), "End call");
    screenshot(&mut page, "connecting-eyes");

    page.eval("document.getElementById('call').focus(), true").unwrap();
    press(&mut page, " ");
    assert_eq!(page.eval(BUTTON_NAME).unwrap(), "Talk");
    assert_eq!(shown(&mut page).last().map(String::as_str), Some("Call ended"));
    wait_for(Duration::from_secs(10), "the session to end", || (state(h) == "idle").then_some(()));
    // The late answer comes, and connects nothing.
    wait_for(Duration::from_secs(30), "Codex's late answer", || {
        let log = page.eval("window.__log").ok()?;
        log.as_array()?.iter().any(|l| l["k"] == "call answered").then_some(())
    });
    let log = page.eval("window.__log").unwrap();
    assert!(!log.as_array().unwrap().iter().any(|l| l["k"] == "answer set"), "{log}");
    assert_eq!(state(h), "idle");
    let shown = shown(&mut page);
    assert!(!shown.iter().any(|s| s == "Listening"), "{shown:?}");
    let b = page.eval("window.__button").unwrap();
    assert_eq!(earcons(&mut page), ["wake", "end"], "{b}");
    assert!(b["earcons"].as_array().unwrap().iter().all(|e| e["played"] == false), "{b}");
    let ended: Vec<&str> = b["ended"].as_array().unwrap().iter().filter_map(|e| e["body"].as_str()).collect();
    assert_eq!(ended, ["hang-up"], "{b}");
}

/// The droid hangs up (the fake Codex calls `end_call` mid-reply, as the
/// agent does when told goodbye): the tool answers that the call is ending,
/// and the session ends only once the voice has been quiet for a second,
/// not while the droid speaks. GPT-Live was told it can hang up. The page
/// sounds the call ending.
#[test]
fn live_the_droid_hangs_up_after_its_goodbye() {
    let Some(exe) = browser::find_or_skip("live_the_droid_hangs_up_after_its_goodbye") else { return };
    let th = home_with_droid("live", false, "");
    let h = th.path();
    let (_daemon, _browser, mut page, codex) = open_droid(&th, &exe);
    std::fs::write(codex.join("fake-end-call-in-call"), "").unwrap();
    page.eval("document.getElementById('call').click(), true").unwrap();
    wait_for(Duration::from_secs(30), "end_call", || (!jsonl(&codex, "end_call.jsonl").is_empty()).then_some(()));
    let answer = &jsonl(&codex, "end_call.jsonl")[0];
    assert_eq!(answer["success"], true, "{answer}");
    assert!(answer["text"].as_str().unwrap().contains("call is ending"), "{answer}");
    wait_for(Duration::from_secs(20), "the session to end", || (state(h) == "idle").then_some(()));

    let p = page.eval("window.__probe").unwrap();
    let frames = p["frames"].as_array().unwrap();
    let spoke = frames.iter().position(|f| f["state"] == "speaking").expect("the droid spoke");
    let idle_at = frames[spoke..].iter().find(|f| f["state"] == "idle").expect("the session ended")["at"].as_f64().unwrap();
    // The voice was quiet as the session ended, and had been for a second.
    let flags: Vec<(f64, bool)> = p["speaking"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["at"].as_f64().unwrap(), s["on"] == true))
        .filter(|(at, _)| *at < idle_at)
        .collect();
    let (last_at, last_on) = *flags.last().expect("the speaking flag");
    assert!(!last_on, "ended while the droid spoke: {flags:?}, idle at {idle_at}");
    assert!(idle_at - last_at >= 950.0, "ended {} ms after the voice stopped", idle_at - last_at);
    assert!(flags.iter().any(|(_, on)| *on), "{flags:?}");

    assert_eq!(earcons(&mut page), ["wake", "connect", "end"]);
    let b = page.eval("window.__button").unwrap();
    assert!(!b["ended"].as_array().unwrap().iter().any(|e| e["body"] == "hang-up"), "the user did not hang up: {b}");
    assert!(std::fs::read_to_string(h.join("daemon.log")).unwrap().contains("agent: the droid hangs up"));
    let threads = std::fs::read_to_string(codex.join("threads.log")).unwrap();
    assert!(threads.lines().next().unwrap().contains("end_call"), "{threads}");
    let start = &jsonl(&codex, "realtime.jsonl")[0];
    assert!(told(start, "end_call tool"), "{start}");
}

// ---- Character packs ---------------------------------------------------------

/// Copies the fake pack's `window.fakeCharacter` into `window.__gestures`,
/// which the voice call keeps.
const KEEP_CHARACTER: &str = r#"
(() => {
  Object.defineProperty(window.__gestures, "character", { enumerable: true, get: () => window.fakeCharacter || null });
})();
"#;

/// The droid's character pack once its first frame is drawn (the page's
/// `body.pack`), or `None`.
const PACK_READY: &str =
    "document.body.dataset.character === 'ready' && document.body.classList.contains('pack') ? window.fakeCharacter : null";

/// A character pack on the droid's page (the fake one, installed as
/// `portos agent avatar --trust` does): it loads through the page's pack
/// loader in place of the eyes, takes the droid's states as the animations
/// its manifest names (asleep, then waking on the way out of it), and plays
/// the gestures it maps; one it does not map stops the one playing.
#[test]
fn a_character_pack_shows_the_droids_states_and_gestures() {
    let Some(exe) = browser::find_or_skip("a_character_pack_shows_the_droids_states_and_gestures") else { return };
    let th = home_with_droid("off", false, FIXTURE_CHARACTER);
    let h = th.path();
    let _daemon = start_daemon(h);
    wait_for(Duration::from_secs(30), "the droid", || (state(h) == "idle").then_some(()));
    let url = std::fs::read_to_string(th.home.instance_data_dir("agent").join("avatar-url")).unwrap();
    let browser = Browser::launch(&exe, &h.join("browser-profile"), &h.join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with(GESTURE_PROBE, url.trim()).unwrap();

    let c = wait_for(Duration::from_secs(30), "the pack", || page.eval(PACK_READY).ok().filter(|c| !c.is_null()));
    assert_eq!(c["frame"]["width"], 300, "it got its manifest: {c}");
    assert_eq!(page.eval("getComputedStyle(document.querySelector('.eyes')).display").unwrap(), "none", "the eyes are hidden");
    // While it loaded the page said so, and never showed the eyes.
    assert_eq!(page.eval("window.__gestures.loadingShown").unwrap(), true, "Loading… showed");
    assert_eq!(page.eval("window.__gestures.eyesWhileLoading").unwrap(), false, "no eyes while the pack loaded");
    assert_eq!(page.eval("getComputedStyle(document.getElementById('loading')).display").unwrap(), "none", "Loading… is gone");
    let last_state = |page: &mut browser::Cdp| page.eval("window.fakeCharacter.states.at(-1) || null").ok();
    wait_for(Duration::from_secs(10), "it to sleep", || (last_state(&mut page)?["animation"] == "Doze").then_some(()));

    // A session wakes it: its `waking` animation on the way.
    let codex = th.home.instance_data_dir("agent").join("codex");
    let answers = |n: usize| {
        wait_for(Duration::from_secs(20), "the gesture tool's answer", || Some(jsonl(&codex, "gesture.jsonl")).filter(|a| a.len() >= n))
    };
    start_session(h, &json!({"initialText": "gesture wave"}));
    answers(1);
    let gestures = |page: &mut browser::Cdp| page.eval("window.fakeCharacter.gestures").ok();
    wait_for(Duration::from_secs(10), "the wave", || gestures(&mut page)?.as_array()?.contains(&json!("Hello")).then_some(()));
    let c = page.eval("window.fakeCharacter").unwrap();
    let states = c["states"].as_array().unwrap();
    let woke = states.iter().position(|s| s["animation"] != "Doze").unwrap_or_else(|| panic!("it never woke: {c}"));
    assert_eq!(states[woke]["via"], "Stretch", "it wakes through its waking animation: {c}");
    assert!(states[woke..].iter().all(|s| s["via"].is_null() || s == &states[woke]), "{c}");

    // Mapped gestures play their animations; an unmapped one (sad) none.
    start_session(h, &json!({"initialText": "gesture sad"}));
    answers(2);
    wait_for(Duration::from_secs(10), "the page to play it", || {
        (page.eval("window.__gestures.played.length").ok()?.as_u64()? >= 2).then_some(())
    });
    start_session(h, &json!({"initialText": "gesture thumbs_up"}));
    answers(3);
    wait_for(Duration::from_secs(10), "the thumbs up", || gestures(&mut page)?.as_array()?.contains(&json!("Joy")).then_some(()));
    let played: Vec<Value> = gestures(&mut page).unwrap().as_array().unwrap().iter().filter(|g| !g.is_null()).cloned().collect();
    assert_eq!(played, [json!("Hello"), json!("Joy")], "only the mapped gestures play an animation");
    assert!(gestures(&mut page).unwrap().as_array().unwrap().contains(&Value::Null), "a gesture's end, or an unmapped one, stops it");
    assert_eq!(page.eval("window.fakeCharacter.destroyed").unwrap(), false);
}

/// A pack that fails as it loads (its look says so): the page drops it and
/// shows the eyes, as with no character at all.
#[test]
fn a_broken_character_pack_falls_back_to_the_eyes() {
    let Some(exe) = browser::find_or_skip("a_broken_character_pack_falls_back_to_the_eyes") else { return };
    let th = home_with_droid("off", false, FIXTURE_CHARACTER);
    let h = th.path();
    // Broken, but still as its manifest says (so the droid serves it).
    let pack = th.home.instance_data_dir("agent").join(portos_agent::character::DATA_DIR);
    std::fs::write(pack.join("look.json"), r#"{"fail": "no art"}"#).unwrap();
    let manifest =
        portos_agent::character::manifest_for(&pack, "Broken", "character.js", &["character.js", "look.json"], &[("idle", "Rest")], &[]);
    std::fs::write(pack.join("character.json"), manifest.to_string()).unwrap();
    let _daemon = start_daemon(h);
    wait_for(Duration::from_secs(30), "the droid", || (state(h) == "idle").then_some(()));
    let url = std::fs::read_to_string(th.home.instance_data_dir("agent").join("avatar-url")).unwrap();
    let browser = Browser::launch(&exe, &h.join("browser-profile"), &h.join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with(GESTURE_PROBE, url.trim()).unwrap();
    wait_for(Duration::from_secs(30), "the page to give up on the pack", || {
        (page.eval("document.body.dataset.character").ok()? == "failed").then_some(())
    });
    assert_eq!(page.eval("window.fakeCharacter.destroyed").unwrap(), true, "the pack was taken down");
    assert_eq!(page.eval("document.body.classList.contains('pack')").unwrap(), false);
    assert_eq!(page.eval("getComputedStyle(document.querySelector('.eyes')).display").unwrap(), "flex", "the eyes show");
    assert_eq!(page.eval("getComputedStyle(document.getElementById('loading')).display").unwrap(), "none", "no Loading… left");
    assert_eq!(page.eval("document.querySelectorAll('.fake-character').length").unwrap(), 0);
}

/// A character pack's mouth follows the droid's voice: the level the page
/// measures, frame by frame, while it speaks (as its `speaking` animation).
#[test]
fn realtime_a_character_packs_mouth_moves_with_the_voice() {
    let test = "realtime_a_character_packs_mouth_moves_with_the_voice";
    let js = [VOICE_LEVEL, KEEP_CHARACTER].join("\n");
    let Some(seen) = voice_call_with(test, Voice::Realtime, false, false, &js, FIXTURE_CHARACTER, &[]) else { return };
    let c = &seen.gestures["character"];
    let animations: Vec<&str> = c["states"].as_array().unwrap().iter().filter_map(|s| s["animation"].as_str()).collect();
    assert!(animations.contains(&"Talk") && animations.contains(&"Ear"), "{c}");
    assert!(c["loudest"].as_f64().unwrap() > 0.3, "the mouth opened with the voice: {c}");
    assert!(c["mouthSamples"].as_u64().unwrap() > 20, "frame by frame: {c}");
}

/// A click while Codex does not start (it never answers `initialize`, as
/// on the user's machine under heavy load): the button shows (Talk) though
/// the droid is setting up, the call button's status says the click is connecting while
/// Codex starts, and after 8 s the click is refused with why (the error
/// card). Codex is
/// killed and started again meanwhile.
#[test]
fn live_a_click_while_codex_starts_waits_then_says_why() {
    let Some(exe) = browser::find_or_skip("live_a_click_while_codex_starts_waits_then_says_why") else { return };
    let th = home_with_droid(
        "live",
        false,
        "sounds = false
",
    );
    let h = th.path();
    let codex = th.home.instance_data_dir("agent").join("codex");
    std::fs::create_dir_all(&codex).unwrap();
    std::fs::write(codex.join("fake-hang-initialize"), "1000").unwrap();
    // Dropped after the daemon: the test ends while the droid starts Codex
    // again, and the daemon is killed outright.
    let _hung = KillHung(codex.join("hung.log"));
    let (_daemon, _browser, mut page, _) = open_droid_ready(&th, &exe, false);
    wait_for(Duration::from_secs(30), "the button", || (page.eval("document.getElementById('call').hidden").ok()? == false).then_some(()));
    assert_eq!(page.eval(BUTTON_NAME).unwrap(), "Talk");
    assert_eq!(state(h), "setup");

    page.eval("document.getElementById('stage').click(), true").unwrap();
    wait_for(Duration::from_secs(5), "the click to connect", || {
        shown(&mut page).iter().any(|s| s == "Connecting… (Codex is starting)").then_some(())
    });
    assert_eq!(page.eval(BUTTON_NAME).unwrap(), "End call");
    // Refused: the error card says why and what to do.
    let card = wait_for(Duration::from_secs(15), "the click to be refused", || {
        let card = browser::error_card(&mut page, "#problem");
        (card["hidden"] == false).then_some(card)
    });
    assert_eq!(card["code"], "AGENT_NOT_READY", "{card}");
    assert_eq!(card["what"], "Codex, which the droid thinks with, is still starting.", "{card}");
    assert_eq!(card["detail"], "Codex is still starting", "{card}");
    assert_eq!(page.eval(BUTTON_NAME).unwrap(), "Talk");
    wait_for(Duration::from_secs(30), "a second attempt", || {
        let log = std::fs::read_to_string(h.join("daemon.log")).ok()?;
        log.contains("agent: codex did not start (attempt 1): codex did not answer initialize in time").then_some(())
    });
    assert_eq!(state(h), "setup");
    // The Codex that did not start was killed with what it started before
    // the droid said so. Its kill (`taskkill /T`) took 6 s in the worker's
    // environment, which had no `SystemDrive`: the droid gave up on it after
    // 5 s and left the Codex's child running.
    let hung = std::fs::read_to_string(codex.join("hung.log")).unwrap();
    let (pid, child) = hung.lines().next().and_then(|l| l.split_once(' ')).unwrap();
    for (pid, what) in [(pid, "the Codex that did not start"), (child, "its child")] {
        let pid: u32 = pid.parse().unwrap();
        wait_for(Duration::from_secs(1), &format!("{what} (pid {pid}) to be gone"), || (!alive(pid)).then_some(()));
    }
}

/// Kills the hung fake Codexes in `hung.log` and their children, when the
/// test ends: a Codex the droid was still starting when its daemon was
/// killed outright goes with the worker, but the child it started (the
/// fake's `idle`) is left, and would hold the test's output for a minute.
struct KillHung(PathBuf);

impl Drop for KillHung {
    fn drop(&mut self) {
        let hung = std::fs::read_to_string(&self.0).unwrap_or_default();
        for pid in hung.split_whitespace().filter(|p| p.parse::<u32>().is_ok()) {
            let _ = if cfg!(windows) {
                // Only while it is still the fake: never a process that reused the id.
                let (id, image) = (format!("PID eq {pid}"), format!("IMAGENAME eq portos-fake-codex{}", std::env::consts::EXE_SUFFIX));
                Command::new("taskkill").args(["/F", "/FI", &id, "/FI", &image]).stdout(Stdio::null()).stderr(Stdio::null()).status()
            } else {
                Command::new("kill").args(["-KILL", pid]).stderr(Stdio::null()).status()
            };
        }
    }
}

/// Whether process `pid` is running.
fn alive(pid: u32) -> bool {
    if cfg!(windows) {
        let out = Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
    } else {
        Command::new("kill").args(["-0", &pid.to_string()]).stderr(Stdio::null()).status().unwrap().success()
    }
}
