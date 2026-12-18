// Tests for inputline.js, run in headless Chrome by tests/inputline.rs (no
// Node needed). Evaluated after inputline.js on a blank page; the value of
// the last expression is (a promise of) the list of failures, empty when all
// pass. The line gets a recording `post` and `ipc`, and a fake clock whose
// `later` runs only when the test moves time on: the meter is driven by a
// fake level feed.
(async () => {
  const L = globalThis.DroidInputLine;
  const failures = [];
  const eq = (name, got, want) => {
    const g = JSON.stringify(got);
    const w = JSON.stringify(want);
    if (g !== w) failures.push(`${name}: got ${g}, want ${w}`);
  };
  const ok = (name, cond, detail) => {
    if (!cond) failures.push(`${name}${detail === undefined ? "" : `: ${JSON.stringify(detail)}`}`);
  };

  // A fake clock: `later` callbacks run as `advance` passes their time.
  const clock = { t: 1000, timers: [] };
  const now = () => clock.t;
  const later = (fn, ms) => clock.timers.push({ at: clock.t + ms, fn });
  const advance = (ms) => {
    const end = clock.t + ms;
    for (;;) {
      clock.timers.sort((a, b) => a.at - b.at);
      const next = clock.timers[0];
      if (!next || next.at > end) break;
      clock.timers.shift();
      clock.t = next.at;
      next.fn();
    }
    clock.t = end;
  };

  // The worker's answer to a say: sent into the call, or not.
  let saySent = true;
  const posts = [];
  const ipcs = [];
  const post = (path, body, type) => {
    posts.push([path, body, type]);
    return Promise.resolve({ ok: path !== "/v1/say" || saySent });
  };
  // Lets the answers to posts arrive.
  const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
  const press = (el) => el.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
  const ipc = (m) => ipcs.push(m);
  const taken = (list) => list.splice(0);
  const shown = (el) => !!el && !el.hidden && el.getClientRects().length > 0;
  const key = (el, k) => el.dispatchEvent(new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true }));
  const type = (el, text) => {
    el.value = text;
    el.dispatchEvent(new Event("input", { bubbles: true }));
  };

  // A stage under the line, as the page has: a click on the line is not one
  // on the character.
  let stageClicks = 0;
  document.body.addEventListener("click", () => (stageClicks += 1));

  const line = L.create({ post, ipc, now, later });
  const { root, field, mic, stop } = line;
  const meter = root.querySelector(".line-meter");

  // ---- Made, but shown only with a line in the frame ------------------------

  eq("one line on the page", document.querySelectorAll("#line").length, 1);
  line.apply(undefined);
  eq("a frame with no line: not shown", line.view().shown, false);
  eq("and the page is as before", document.body.classList.contains("has-line"), false);

  // ---- Ready -------------------------------------------------------------------

  line.apply({ mic: false, level: 0 });
  eq("shortcut is off by default", taken(ipcs), ["hotkey:null"]);
  line.apply({ mic: false, level: 0, hotkey_worker: 42, hotkey_chord: [3, 87] });
  line.apply({ mic: false, level: 0, hotkey_worker: 42, hotkey_chord: [3, 87] });
  line.apply({ mic: false, level: 0 });
  eq("one registration until disabled", taken(ipcs), ["hotkey:[42,[3,87]]", "hotkey:null"]);
  let v = line.view();
  eq("ready: shown", v.shown, true);
  eq("ready: the state", v.state, "ready");
  eq("ready: the microphone at the right", v.right, ["mic"]);
  eq("ready: the placeholder", field.placeholder, "Control computer");
  eq("ready: the field is labelled", field.getAttribute("aria-label"), "Control computer");
  ok("ready: the microphone shows", shown(mic));
  ok("ready: no meter", !shown(meter));
  ok("ready: no Stop", !shown(stop));
  eq("ready: the microphone is labelled", mic.getAttribute("aria-label"), "Turn on the microphone");
  ok("ready: the microphone is an outline (inline SVG)", !!mic.querySelector("svg rect") && mic.querySelector("svg").getAttribute("fill") === "none");
  ok("ready: the page makes room for the line", document.body.classList.contains("has-line"));
  ok("the microphone's glyph is not read out", mic.querySelector("svg").getAttribute("aria-hidden") === "true");

  // ---- Mic click: Ready -> Listening ----------------------------------------------

  mic.click();
  eq("mic click: turns the microphone on", taken(posts), [["/v1/mic", "on", "text/plain"]]);
  eq("mic click: not a click on the character", stageClicks, 0);
  eq("mic click: the line waits for the worker", line.view().state, "ready");
  line.apply({ mic: true, level: 0 });
  v = line.view();
  eq("listening: the state", v.state, "listening");
  eq("listening: meter then Stop at the right", v.right, ["meter", "stop"]);
  ok("listening: the meter shows", shown(meter));
  ok("listening: Stop shows", shown(stop));
  ok("listening: no microphone", !shown(mic));
  eq("listening: four bars", meter.children.length, 4);
  eq("listening: Stop is labelled", stop.getAttribute("aria-label"), "Stop");
  ok("listening: Stop's white square", !!stop.querySelector("svg rect"));
  eq("listening: at rest the bars are short", v.bars, [L.BAR_MIN, L.BAR_MIN, L.BAR_MIN, L.BAR_MIN]);

  // ---- The meter, from a fake level feed ------------------------------------------

  // Silence: frames at 0 never move it.
  let before = line.view().draws;
  for (let i = 0; i < 60; i++) {
    advance(1000 / 60);
    line.apply({ mic: true, level: 0 });
  }
  eq("silence: the meter sits still", line.view().draws, before);

  // A voice: a level that changes 60 times a second moves the bars at most
  // 15 times a second.
  before = line.view().draws;
  for (let i = 0; i < 60; i++) {
    advance(1000 / 60);
    line.apply({ mic: true, level: 0.2 + 0.6 * Math.abs(Math.sin(i / 3)) });
  }
  advance(200);
  const moves = line.view().draws - before;
  ok("a voice moves the meter", moves >= 10, moves);
  ok("at most 15 times a second", moves <= L.METER_PER_SECOND + 1, moves);

  // The bars follow the level: taller when louder, the latest level wins.
  line.apply({ mic: true, level: 1 });
  advance(100);
  const loud = line.view().bars;
  ok("a loud level: the bars are tall", Math.max(...loud) === L.BAR_MAX, loud);
  ok("the bars are not one block", new Set(loud).size > 1, loud);
  line.apply({ mic: true, level: 0.3 });
  line.apply({ mic: true, level: 0 });
  advance(100);
  eq("back to silence: the bars at rest", line.view().bars, [L.BAR_MIN, L.BAR_MIN, L.BAR_MIN, L.BAR_MIN]);
  eq("levels out of range are clamped", (line.apply({ mic: true, level: 7 }), advance(100), Math.max(...line.view().bars)), L.BAR_MAX);
  line.apply({ mic: true, level: "loud" });
  advance(100);
  eq("a level that is not a number is silence", line.view().bars, [L.BAR_MIN, L.BAR_MIN, L.BAR_MIN, L.BAR_MIN]);

  // ---- Typing over Listening; Enter with a call -----------------------------------

  press(field);
  eq("a press in the field asks the window for the keyboard", taken(ipcs), ["line:type"]);
  field.focus();
  eq("once", taken(ipcs), []);
  type(field, "play C E G");
  v = line.view();
  eq("typing: the state", v.state, "typing");
  eq("typing: the right side is the state's underneath", v.right, ["meter", "stop"]);
  key(field, "Enter");
  eq("Enter: the text goes into the call", taken(posts), [["/v1/say", "play C E G", "text/plain; charset=utf-8"]]);
  eq("Enter: the keyboard goes back at once", taken(ipcs), ["line:done"]);
  key(field, "Enter");
  eq("Enter again before the answer: sent once", taken(posts), []);
  await settle();
  eq("Enter: once sent, the field is cleared", field.value, "");
  eq("Enter: back to listening", line.view().state, "listening");
  ok("Enter: the field lets go", document.activeElement !== field);

  // ---- Stop: Listening -> Ready, the field cleared --------------------------------

  type(field, "half typed");
  stop.click();
  eq("Stop: the call ends", taken(posts), [["/v1/stop", "", "text/plain"]]);
  eq("Stop: the field is cleared", field.value, "");
  eq("Stop: not a click on the character", stageClicks, 0);
  line.apply({ mic: false, level: 0 });
  eq("Stop: ready again", line.view().state, "ready");
  eq("Stop: the microphone is back", line.view().right, ["mic"]);

  // ---- Enter without a call (Ready) ----------------------------------------------

  press(field);
  field.focus();
  type(field, "  open the piano  ");
  eq("typing over ready", line.view().state, "typing");
  eq("typing over ready: the microphone stays", line.view().right, ["mic"]);
  key(field, "Enter");
  eq("Enter with no call: sent the same way (the worker starts one)", taken(posts), [["/v1/say", "open the piano", "text/plain; charset=utf-8"]]);
  eq("Enter with no call: the keyboard goes back", taken(ipcs), ["line:type", "line:done"]);
  await settle();
  eq("Enter with no call: ready", line.view().state, "ready");
  // The frame the worker publishes the moment text is submitted (the call is starting): Stop, with no
  // microphone click; a failed start's frame gives the microphone back.
  line.apply({ mic: true, level: 0 });
  eq("a submit starts the call: the button is Stop", line.view().right, ["meter", "stop"]);
  eq("a submit starts the call: listening", line.view().state, "listening");
  line.apply({ mic: false, level: 0 });
  eq("the start failed: the microphone is back", line.view().right, ["mic"]);

  // ---- The call ends while a say is in flight: the microphone is back, not Stop ----

  line.apply({ mic: true, level: 0 });
  press(field);
  field.focus();
  type(field, "still talking");
  key(field, "Enter");
  taken(posts);
  taken(ipcs);
  line.apply({ mic: false, level: 0 });
  eq("the call ended with a say in flight: the microphone is back", line.view().right, ["mic"]);
  ok("the call ended with a say in flight: no Stop", !shown(stop));
  ok("the call ended with a say in flight: no meter", !shown(meter));
  await settle();
  eq("the say settled after the end: still the microphone", line.view().right, ["mic"]);
  eq("the sent text is cleared", field.value, "");

  // ---- Not sent: the text stays ----------------------------------------------------

  saySent = false;
  press(field);
  field.focus();
  type(field, "keep me");
  key(field, "Enter");
  eq("not sent: it was asked", taken(posts), [["/v1/say", "keep me", "text/plain; charset=utf-8"]]);
  await settle();
  eq("not sent: the text stays", field.value, "keep me");
  eq("not sent: still typing, ready to send again", line.view().state, "typing");
  eq("not sent: the keyboard went back all the same", taken(ipcs), ["line:type", "line:done"]);
  saySent = true;
  press(field);
  field.focus();
  key(field, "Enter");
  await settle();
  eq("sent the second time: cleared", [taken(posts).length, field.value], [1, ""]);
  taken(ipcs);

  // ---- The window losing activation; focus coming back on its own ------------------

  press(field);
  field.focus();
  type(field, "half");
  taken(ipcs);
  window.dispatchEvent(new Event("blur"));
  eq("the window lost activation: the keyboard goes back", taken(ipcs), ["line:done"]);
  ok("and the field lets go", document.activeElement !== field);
  field.focus();
  eq("the field focused again without a press: no keyboard asked", taken(ipcs), []);
  eq("and none held", line.view().holding, false);
  field.blur();
  eq("its blur: nothing to give back", taken(ipcs), []);
  type(field, "");

  // ---- The 1000-character limit: shown, not silent --------------------------------

  type(field, "a".repeat(L.MAX_TEXT - 101));
  eq("far from the limit: no counter", line.view().count, null);
  type(field, "a".repeat(L.MAX_TEXT - 100));
  eq("near the limit: the counter shows", line.view().count, `${L.MAX_TEXT - 100}/${L.MAX_TEXT}`);
  type(field, "a".repeat(L.MAX_TEXT));
  eq("at the limit", [line.view().count, root.dataset.full], [`${L.MAX_TEXT}/${L.MAX_TEXT}`, "true"]);
  field.focus();
  field.setSelectionRange(L.MAX_TEXT, L.MAX_TEXT);
  field.dispatchEvent(new InputEvent("beforeinput", { inputType: "insertText", data: "b", bubbles: true, cancelable: true }));
  eq("a key past the limit shakes the line", [line.view().bumps, root.classList.contains("bump")], [1, true]);
  field.setSelectionRange(0, 10);
  field.dispatchEvent(new InputEvent("beforeinput", { inputType: "insertText", data: "b", bubbles: true, cancelable: true }));
  eq("over a selection it fits: no shake", line.view().bumps, 1);
  type(field, "a".repeat(L.MAX_TEXT - 5));
  const paste = new ClipboardEvent("paste", { clipboardData: new DataTransfer(), bubbles: true, cancelable: true });
  paste.clipboardData.setData("text", "0123456789");
  field.setSelectionRange(L.MAX_TEXT - 5, L.MAX_TEXT - 5);
  field.dispatchEvent(paste);
  eq("a paste that does not fit shakes it too", line.view().bumps, 2);
  field.blur();
  type(field, "");
  eq("cleared: no counter", [line.view().count, root.dataset.full], [null, "false"]);
  taken(ipcs);

  // ---- Enter on nothing, Escape, leaving the field --------------------------------

  press(field);
  field.focus();
  taken(ipcs);
  type(field, "   ");
  key(field, "Enter");
  eq("Enter on blank text sends nothing", taken(posts), []);
  eq("and keeps the keyboard", taken(ipcs), []);
  type(field, "draft");
  key(field, "Escape");
  eq("Escape: the keyboard goes back", taken(ipcs), ["line:done"]);
  eq("Escape: nothing sent, the text kept", [taken(posts), field.value], [[], "draft"]);
  press(field);
  field.focus();
  field.blur();
  eq("leaving the field: the keyboard goes back", taken(ipcs), ["line:type", "line:done"]);
  type(field, "");

  // An IME composing: Enter picks the word, it does not send.
  field.focus();
  type(field, "ピアノ");
  field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", isComposing: true, bubbles: true, cancelable: true }));
  eq("Enter while composing sends nothing", taken(posts), []);
  field.blur();
  type(field, "");
  taken(ipcs);

  // ---- Microphone off: the meter rests for next time -----------------------------

  line.apply({ mic: true, level: 1 });
  advance(100);
  line.apply({ mic: false, level: 1 });
  advance(100);
  eq("microphone off: the level is ignored, the bars at rest", line.view().bars, [L.BAR_MIN, L.BAR_MIN, L.BAR_MIN, L.BAR_MIN]);

  // ---- The call's only control: the page's Talk and End call ----------------------

  {
    const calls = [];
    const own = L.create({ post, ipc, now, later, talk: () => calls.push("talk"), end: () => calls.push("end") });
    own.apply({ mic: false, level: 0 });
    own.mic.click();
    eq("mic with talk: starts the call, no post of its own", [calls.splice(0), taken(posts)], [["talk"], []]);
    own.apply({ mic: true, level: 0 });
    own.field.value = "half typed";
    own.stop.click();
    eq("Stop with end: ends the call, no post of its own", [calls.splice(0), taken(posts)], [["end"], []]);
    eq("Stop with end: the field is cleared", own.field.value, "");
    own.root.remove();
    line.apply({ mic: false, level: 0 });
  }

  // ---- Gone with the line ----------------------------------------------------------

  line.apply(null);
  eq("a frame without the line hides it", line.view().shown, false);
  ok("and the page has its row back", !document.body.classList.contains("has-line"));

  return failures;
})()
