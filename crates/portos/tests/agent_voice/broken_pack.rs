use super::*;

/// Hold the VRM fallback lookup so the pack can fail while Loading… still shows.
const HOLD_FALLBACK: &str = r"
(() => {
  const fetch = window.fetch;
  const released = new Promise((resolve) => { window.releaseFallback = resolve; });
  window.fetch = (url, options) => {
    if (options?.method !== 'HEAD' || new URL(url, location.href).pathname !== '/v1/model.vrm') return fetch(url, options);
    window.fallbackRequested = true;
    return released.then(() => fetch(url, options));
  };
})();
";

const FALLBACK_STATE: &str = r"
(() => ({
  failed: document.body.dataset.character === 'failed',
  loading: document.body.classList.contains('loading'),
  pack: document.body.classList.contains('pack'),
  destroyed: window.fakeCharacter?.destroyed === true,
  boxes: document.querySelectorAll('.fake-character').length,
  eyesDisplay: getComputedStyle(document.querySelector('.eyes')).display,
  loadingDisplay: getComputedStyle(document.getElementById('loading')).display,
}))()
";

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
    page.open_with(HOLD_FALLBACK, url.trim()).unwrap();
    wait_for(Duration::from_secs(30), "the page to try the fallback", || {
        (page.eval("window.fallbackRequested").ok()? == true).then_some(())
    });
    let pending = page.eval(FALLBACK_STATE).unwrap();
    assert_eq!(pending["failed"], true, "the pack failed before the fallback finished");
    assert_eq!(pending["loading"], true, "the page is still loading the fallback");
    page.eval("window.releaseFallback()").unwrap();

    let finished = json!({"failed": true, "loading": false, "pack": false, "destroyed": true, "boxes": 0,
        "eyesDisplay": "flex", "loadingDisplay": "none"});
    let mut last = Value::Null;
    let deadline = Instant::now() + Duration::from_secs(30);
    while last != finished && Instant::now() < deadline {
        if let Ok(state) = page.eval(FALLBACK_STATE) {
            last = state;
        }
        if last != finished {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    assert_eq!(last, finished, "the page must finish the fallback, take down the pack and show the eyes");
}
