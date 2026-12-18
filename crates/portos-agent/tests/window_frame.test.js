// Tests for window.js, run in headless Chrome by tests/window_frame.rs (no
// Node needed). Evaluated after the page's stage, a recording `window.ipc`
// and window.js; the value of the last expression is the list of failures,
// empty when all pass. `window.fetch` is a stand-in for the page's server
// (`/v1/tray`), set up by window_frame.rs.
(async () => {
  const failures = [];
  const eq = (name, got, want) => {
    const g = JSON.stringify(got);
    const w = JSON.stringify(want);
    if (g !== w) failures.push(`${name}: got ${g}, want ${w}`);
  };
  const ok = (name, cond, detail) => {
    if (!cond) failures.push(`${name}${detail === undefined ? "" : `: ${JSON.stringify(detail)}`}`);
  };
  const sent = () => window.__sent.splice(0);
  const press = (el) => el.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }));
  const key = (el, k) => el.dispatchEvent(new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true }));
  // Waits for `cond` (the stand-in server answers on a later task), up to 2 s.
  const until = async (name, cond) => {
    const deadline = performance.now() + 2000;
    while (!cond()) {
      if (performance.now() > deadline) {
        failures.push(`timed out waiting for ${name}`);
        return false;
      }
      await new Promise((r) => setTimeout(r, 5));
    }
    return true;
  };

  const strip = document.getElementById("droid-frame");
  ok("the frame is added", !!strip);
  if (!strip) return failures;
  const close = strip.querySelector("button.close");
  const minimize = strip.querySelector("button.minimize");
  const menu = strip.querySelector("button.menu");
  const stage = document.getElementById("stage");

  // ---- Labelled and keyboard reachable -----------------------------------

  for (const [name, b, label] of [
    ["close", close, "Close the droid's window"],
    ["minimize", minimize, "Minimize the droid's window"],
    ["menu", menu, "Port OS Wifedive menu"],
  ]) {
    ok(`${name}: a button`, b instanceof HTMLButtonElement && b.type === "button");
    if (!b) continue;
    eq(`${name}: its accessible label`, b.getAttribute("aria-label"), label);
    ok(`${name}: in the tab order`, b.tabIndex === 0 && !b.disabled);
    eq(`${name}: the glyph is not read out`, b.firstElementChild && b.firstElementChild.getAttribute("aria-hidden"), "true");
  }
  if (!close || !minimize || !menu) return failures;
  eq("the strip is a labelled toolbar", [strip.getAttribute("role"), strip.getAttribute("aria-label")], ["toolbar", "Droid window"]);

  // Hidden until wanted, shown when a button has the keyboard's focus.
  eq("the buttons are faint until hovered or focused", getComputedStyle(close).opacity, "0");
  close.focus();
  eq("focus reaches the close button", document.activeElement === close, true);
  eq("a focused button shows", getComputedStyle(close).opacity, "1");
  close.blur();

  // ---- What it sends -----------------------------------------------------

  sent();
  close.click();
  eq("close closes the window", sent(), ["close"]);
  minimize.click();
  eq("minimize minimizes it", sent(), ["minimize"]);
  press(close);
  press(minimize);
  eq("pressing a button does not drag", sent(), []);
  press(strip);
  eq("pressing the strip drags", sent(), ["drag"]);
  strip.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 2 }));
  eq("only the left button drags", sent(), []);

  // ---- The click-to-talk area stays clear ---------------------------------

  let talked = 0;
  stage.addEventListener("click", () => talked++);
  close.click();
  strip.click();
  eq("clicks on the frame do not reach the stage", talked, 0);
  sent();
  const r = strip.getBoundingClientRect();
  eq("the strip is the top 22 px only", [r.top, r.height], [0, 22]);
  for (const b of [close, minimize, menu]) {
    const br = b.getBoundingClientRect();
    ok("a button stays inside the strip", br.top >= 0 && br.bottom <= 22, br);
  }
  const below = document.elementFromPoint(innerWidth / 2, 23);
  eq("just below the strip is the stage", below && below.id, "stage");
  const middle = document.elementFromPoint(innerWidth / 2, innerHeight / 2);
  eq("the character's middle is the stage", middle && middle.id, "stage");

  // ---- The tray's menu ---------------------------------------------------

  const list = document.getElementById("droid-menu");
  ok("the menu is there", !!list);
  if (!list) return failures;
  const items = [...list.querySelectorAll("button:not([hidden])")];
  const [choose, settings, usage, signIn] = items;
  const why = list.querySelector(".why");
  const calls = () => window.__trayCalls.splice(0);
  const disabled = () => items.map((b) => b.getAttribute("aria-disabled"));
  eq("the button says it opens a menu", [menu.getAttribute("aria-haspopup"), menu.getAttribute("aria-expanded")], ["menu", "false"]);
  eq("the menu is labelled", [list.getAttribute("role"), list.getAttribute("aria-label")], ["menu", "Port OS Wifedive"]);
  eq(
    "its items",
    items.map((b) => [b.getAttribute("role"), b.textContent]),
    [
      ["menuitem", "Choose agent…"],
      ["menuitem", "Settings…"],
      ["menuitem", "Usage…"],
      ["menuitemcheckbox", "Start at sign-in"],
    ],
  );
  eq("closed at first", list.hidden, true);

  // A running tray: a click opens the menu, asks the server, and puts the
  // keyboard on the first item; nothing goes to the window.
  sent();
  calls();
  menu.click();
  eq("open", [list.hidden, menu.getAttribute("aria-expanded")], [false, "true"]);
  eq("the first item has the focus", document.activeElement === choose, true);
  eq("the window is not told", sent(), []);
  await until("the tray's status", () => disabled().join() === "false,false,false,false");
  eq("it asks the server for the tray", calls(), ["GET /v1/tray?t="]);
  eq("start at sign-in is off", signIn.getAttribute("aria-checked"), "false");
  eq("nothing to explain", why.textContent, "");
  const mr = list.getBoundingClientRect();
  ok("the menu is under the strip, inside the window", mr.top >= 22 && mr.right <= innerWidth && mr.bottom <= innerHeight, mr);

  // The keyboard moves through the items and Escape closes, back on the button.
  key(choose, "ArrowDown");
  eq("↓ goes to Settings", document.activeElement === settings, true);
  key(settings, "End");
  eq("End goes to the last item", document.activeElement === signIn, true);
  key(signIn, "ArrowDown");
  eq("↓ wraps to the first", document.activeElement === choose, true);
  key(choose, "Escape");
  eq("Escape closes", list.hidden, true);
  eq("the focus is back on the button", document.activeElement === menu, true);
  key(menu, "ArrowUp");
  eq("↑ on the button opens at the last item", [list.hidden, document.activeElement === signIn], [false, true]);

  // Start at sign-in toggles and the menu stays open; Choose agent closes it.
  press(signIn);
  eq("pressing an item does not drag", sent(), []);
  signIn.click();
  await until("start at sign-in on", () => signIn.getAttribute("aria-checked") === "true");
  eq("it asks the tray to turn it on", calls().filter((c) => c.startsWith("POST")), ["POST /v1/tray?t= start-at-sign-in on"]);
  eq("the menu stays open", list.hidden, false);
  choose.click();
  await until("the menu to close", () => list.hidden);
  eq("Choose agent asks the tray", calls(), ["POST /v1/tray?t= choose-agent"]);
  eq("the focus is back on the button after it", document.activeElement === menu, true);

  // Settings… opens the tray's Droid settings; ↓ reaches it (a button's
  // Enter or Space is its click).
  key(menu, "ArrowDown");
  await until("the status", () => disabled().join() === "false,false,false,false");
  key(choose, "ArrowDown");
  eq("Settings has the focus", document.activeElement === settings, true);
  calls();
  settings.click();
  await until("the menu to close", () => list.hidden);
  eq("Settings asks the tray", calls(), ["POST /v1/tray?t= settings"]);
  eq("the focus is back on the button after Settings", document.activeElement === menu, true);

  menu.click();
  await until("the status", () => disabled().join() === "false,false,false,false");
  calls();
  usage.click();
  await until("Usage closes the menu", () => list.hidden);
  eq("Usage asks the tray", calls(), ["POST /v1/tray?t= usage"]);

  // A tray that fails says why, and the menu stays.
  window.__trayFail = "The Port OS Wifedive tray failed: the running tray did not answer";
  menu.click();
  await until("the status", () => disabled().join() === "false,false,false,false");
  settings.click();
  await until("the failure", () => why.textContent !== "");
  eq("the failure shows", why.textContent, "The Port OS Wifedive tray failed: the running tray did not answer");
  eq("the menu stays open after a failure", list.hidden, false);
  window.__trayFail = null;

  // A click elsewhere only closes the menu: the droid does not wake.
  talked = 0;
  stage.click();
  eq("a click outside closes the menu", list.hidden, true);
  eq("and does not reach the stage", talked, 0);
  stage.click();
  eq("the next click on the character wakes the droid", talked, 1);

  // No tray running: the items are off and the menu says why.
  window.__tray = { available: true, running: false, startAtSignIn: true, reason: "The Port OS Wifedive tray isn't running" };
  calls();
  menu.click();
  await until("the tray's reason", () => why.textContent === "The Port OS Wifedive tray isn't running");
  eq("Choose agent and Settings are off", disabled(), ["true", "true", "true", "false"]);
  eq("start at sign-in shows on", signIn.getAttribute("aria-checked"), "true");
  eq("the items say why", [choose, settings].map((b) => b.getAttribute("aria-describedby")), [why.id, why.id]);
  calls();
  choose.click();
  settings.click();
  eq("an item that is off does nothing", [calls(), list.hidden], [[], false]);
  key(choose, "Escape");

  // No tray installed: everything is off.
  window.__tray = { available: false, running: false, startAtSignIn: null, reason: "The Port OS Wifedive tray isn't installed here" };
  menu.click();
  await until("not installed", () => why.textContent === "The Port OS Wifedive tray isn't installed here");
  eq("all items are off", disabled(), ["true", "true", "true", "true"]);
  key(document.activeElement, "Escape");
  eq("closed", list.hidden, true);

  // ---- Added once --------------------------------------------------------

  eq("one frame", document.querySelectorAll("#droid-frame").length, 1);

  return failures;
})();
