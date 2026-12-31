use super::*;

const CHARACTERS: &str = include_str!("../../../portos-agent/assets/characters.js");
const POSTER: &str = include_str!("../../../../scripts/character_poster.js");
const CLAUDIA_MANIFEST: &str = include_str!("../../../../assets/agents/claudia/character.json");
const CLAUDIA: &str = include_str!("../../../../assets/agents/claudia/character.js");

/// In a page with `characters.js` and `scripts/character_poster.js`: a
/// stand-in for Claudia's portrait (it is in Git LFS, which CI does not
/// fetch: figures in flat colours, her art's size), and her poster drawn
/// from it by her real script, as the poster script draws it, in the state
/// her slide rests her in (poses.js). Both as PNG bytes.
const STAND_INS: &str = r##"
(async () => {
  const art = document.createElement("canvas");
  art.width = 1122;
  art.height = 1402;
  const c = art.getContext("2d");
  c.fillStyle = "#3b3150";
  c.fillRect(200, 60, 720, 700);
  c.fillStyle = "#d9a07a";
  c.fillRect(380, 200, 360, 440);
  c.fillStyle = "#c8551f";
  c.fillRect(160, 700, 800, 702);
  c.fillStyle = "#202020";
  c.fillRect(420, 640, 280, 762);
  const portrait = art.toDataURL("image/png");
  const files = {
    "character.json": "data:application/json," + encodeURIComponent(MANIFEST),
    "character.js": "data:text/javascript," + encodeURIComponent(SCRIPT),
    "portrait.png": portrait,
  };
  const poster = await window.portosPoster({ files, state: "listening", scale: 1 });
  const bytes = (url) => Array.from(atob(url.slice(url.indexOf(",") + 1)), (ch) => ch.charCodeAt(0));
  return [bytes(portrait), bytes(poster)];
})()
"##;

/// Keeps a copy of Claudia's live canvas as it is when her slide is first
/// drawn (`live`): her first frame, before the next one replaces it. Runs
/// before the page's own scripts.
const KEEP_FIRST_FRAME: &str = r#"
// With motion, start the real greeting after the pack has a handle, but
// hold the portrait's decode promise until the player has fired 'playing'.
// With reduced motion, let the browser choose the order.
if (matchMedia("(prefers-reduced-motion: no-preference)").matches) {
  const play = HTMLMediaElement.prototype.play;
  const decode = HTMLImageElement.prototype.decode;
  let start, greeting;
  const portrait = new Promise((resolve) => { start = resolve; });
  HTMLMediaElement.prototype.play = function () {
    if (this.id !== "player") return play.call(this);
    greeting = portrait.then(() => play.call(this));
    return greeting;
  };
  HTMLImageElement.prototype.decode = async function () {
    await decode.call(this);
    if (!this.src.endsWith("/agents/claudia/portrait.png")) return;
    start();
    await greeting;
  };
}
window.firstFrame = null;
new MutationObserver((_, watch) => {
  const pane = document.querySelector(".pane[data-agent=claudia]");
  if (!pane?.classList.contains("live")) return;
  window.greeted = document.querySelector(".toast[data-agent=claudia]")?.dataset.played === "true";
  const live = pane.querySelector(".view canvas");
  const copy = document.createElement("canvas");
  copy.width = live.width;
  copy.height = live.height;
  copy.getContext("2d").drawImage(live, 0, 0);
  window.firstFrame = copy;
  watch.disconnect();
}).observe(document, { subtree: true, attributes: true, attributeFilter: ["class"] });
"#;

/// Claudia's poster layer drawn where the page places it, against her
/// first live frame, pixel for pixel: each one's bounds (where it is
/// opaque) and the share of pixels that differ.
const POSTER_AGAINST_LIVE: &str = r#"
(async () => {
  const pane = document.querySelector(".pane[data-agent=claudia]");
  const view = pane.querySelector(".view");
  const layer = pane.querySelector(".poster");
  const style = getComputedStyle(layer);
  const [sw, sh] = style.backgroundSize.split(" ").map(parseFloat);
  const [px, py] = style.backgroundPosition.split(" ").map(parseFloat);
  const url = style.backgroundImage.slice(5, -2);
  const img = new Image();
  img.src = url;
  await img.decode();
  const first = window.firstFrame;
  const { width: w, height: h } = first;
  const [kx, ky] = [w / view.clientWidth, h / view.clientHeight];
  const still = document.createElement("canvas");
  still.width = w;
  still.height = h;
  const g = still.getContext("2d");
  g.drawImage(img, px * kx, py * ky, sw * kx, sh * ky);
  const a = g.getImageData(0, 0, w, h).data;
  const b = first.getContext("2d").getImageData(0, 0, w, h).data;
  const bounds = (d) => {
    let [x0, y0, x1, y1] = [w, h, -1, -1];
    for (let y = 0; y < h; y++) {
      for (let x = 0; x < w; x++) {
        if (d[(y * w + x) * 4 + 3] < 128) continue;
        [x0, y0, x1, y1] = [Math.min(x0, x), Math.min(y0, y), Math.max(x1, x), Math.max(y1, y)];
      }
    }
    return [x0, y0, x1, y1];
  };
  // Premultiplied: a pixel differs when a channel is off by more than 48.
  const channel = (d, i, k) => (k < 3 ? (d[i + k] * d[i + 3]) / 255 : d[i + 3]);
  let differ = 0;
  for (let i = 0; i < a.length; i += 4) {
    if ([0, 1, 2, 3].some((k) => Math.abs(channel(a, i, k) - channel(b, i, k)) > 48)) differ++;
  }
  return { url, poster: bounds(a), live: bounds(b), differ: differ / (w * h) };
})()
"#;

/// Claudia's slide shows her poster at once: a frame of her own renderer,
/// in the pose her slide rests her in, placed where her live character
/// then draws. Her first live frame is the poster, with motion or without:
/// the switch from one to the other moves nothing.
#[test]
fn claudia_s_poster_is_her_first_frame() {
    let Some(exe) = browser::find_or_skip("claudia_s_poster_is_her_first_frame") else { return };
    let th = TestHome::new();
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    // Her poster, as scripts/character_poster.mjs draws it (still).
    let reduce = json!({"features": [{"name": "prefers-reduced-motion", "value": "reduce"}]});
    page.call("Emulation.setEmulatedMedia", reduce).unwrap();
    page.eval(CHARACTERS).unwrap();
    page.eval(POSTER).unwrap();
    let stand_ins = STAND_INS.replace("MANIFEST", &json!(CLAUDIA_MANIFEST).to_string()).replace("SCRIPT", &json!(CLAUDIA).to_string());
    let stand_ins = page.eval(&stand_ins).unwrap();
    let png = |v: &Value| v.as_array().unwrap().iter().map(|b| u8::try_from(b.as_u64().unwrap()).unwrap()).collect::<Vec<u8>>();

    // Her pack, installed: her real manifest and script, the stand-ins for
    // her art.
    let install = th.path().join("install").join("agents");
    let pack = install.join("claudia");
    std::fs::create_dir_all(&pack).unwrap();
    std::fs::write(pack.join("character.json"), CLAUDIA_MANIFEST).unwrap();
    std::fs::write(pack.join("character.js"), CLAUDIA).unwrap();
    std::fs::write(pack.join("portrait.png"), png(&stand_ins[0])).unwrap();
    std::fs::write(pack.join("poster.png"), png(&stand_ins[1])).unwrap();
    let agents = Agents::new(Some(install));
    let state = json!({"boot": {"stage": "ready"}, "agents": agents.page_state(&th.home)});
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let tray = Arc::new(Tray {
        cli,
        home: th.home.clone(),
        agents,
        boot: json!({}),
        commands: Mutex::new(vec![]),
        files: vec![],
        state: Some(state),
        opened: Mutex::new(vec![]),
    });
    let server = Server::start(tray);

    let size = json!({"width": 520, "height": 720, "deviceScaleFactor": 1, "mobile": false});
    page.call("Emulation.setDeviceMetricsOverride", size).unwrap();
    for motion in ["no-preference", "reduce"] {
        page.call("Emulation.setEmulatedMedia", json!({"features": [{"name": "prefers-reduced-motion", "value": motion}]})).unwrap();
        page.open_with(&format!("{IPC}{KEEP_FIRST_FRAME}"), &format!("http://127.0.0.1:{}/setup.html?view=agents", server.port)).unwrap();
        // Her slide shows first, and her line plays: she still starts in
        // her pose.
        until(&mut page, "document.getElementById('agent-name').textContent === 'Claudia'", Duration::from_secs(30));
        until(&mut page, "!!document.querySelector('.pane[data-agent=claudia] .poster')", Duration::from_secs(30));
        until(&mut page, "!!window.firstFrame", Duration::from_secs(30));

        if motion == "no-preference" {
            assert_eq!(text(&mut page, "window.greeted"), true, "the greeting started before Claudia's first frame");
        }
        let seen = text(&mut page, POSTER_AGAINST_LIVE);
        assert!(seen["url"].as_str().unwrap().ends_with("/agents/claudia/poster.png"), "{motion}: her poster, not her art: {seen}");
        for (p, l) in seen["poster"].as_array().unwrap().iter().zip(seen["live"].as_array().unwrap()) {
            let (p, l) = (p.as_f64().unwrap(), l.as_f64().unwrap());
            assert!((p - l).abs() <= 3.0, "{motion}: the poster's bounds are not her first frame's: {seen}");
        }
        let differ = seen["differ"].as_f64().unwrap();
        assert!(differ < 0.02, "{motion}: {:.1}% of the poster differs from her first frame: {seen}", differ * 100.0);
    }

    drop(page);
    drop(browser);
}
