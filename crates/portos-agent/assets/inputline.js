// The input line under the droid (docs/wifedive-cx.md §4.3). Wifedive
// sends text through the call link. A local delegate also accepts typed
// tasks without a call, with each command bound to the frame's scope.
//
// Its states, in `#line[data-state]`:
//
// - ready (the microphone off): the "Control computer" field and an outline
//   microphone at the right; a click on it starts the call when there is
//   none (`talk`, as Talk does) and turns the microphone on (`POST /v1/mic on`);
// - listening (the frame's `line.mic`): the field, a level meter of four
//   short bars driven by `line.level` (0..1), and a round black Stop button
//   (`end`, as End call does; `POST /v1/stop` by default), which ends the call
//   and clears the field;
// - typing (the field has text, over either): Enter sends the text into
//   the call (`POST /v1/say`) and clears the field once it went; when it
//   did not (the worker shows why on the error card), the text stays.
//
// The field takes at most MAX_TEXT characters; near the end a counter
// shows how many, and a keystroke or paste past it shakes the line instead
// of being dropped unseen.
//
// With wifedive the window never keeps the keyboard (focus_back.rs): a press
// in the field asks the window for it (`line:type` to `window.ipc`), and
// Enter, Escape, leaving the field or the window losing activation gives it
// back to the app the user was in (`line:done`). Only a press asks: the
// field getting focus back on its own (the window activated again by a
// click or a drag) does not. The meter moves only when the level does, at
// most METER_PER_SECOND times a second, and sits still at 0.
// Tested in tests/inputline.test.js. Plain ES2020, no build step.
"use strict";
(() => {
  const METER_PER_SECOND = 15;
  const METER_MS = 1000 / METER_PER_SECOND;
  // Each bar's share of the level, so the four do not move as one block.
  const WEIGHTS = [0.55, 1, 0.8, 0.65];
  const BAR_MIN = 4; // px: the bars at rest (silence)
  const BAR_MAX = 16; // px: at full level
  const PLACEHOLDER = "Control computer";
  const MAX_TEXT = 1000; // characters, within /v1/say's 4096 bytes
  const COUNT_FROM = MAX_TEXT - 100; // the counter shows from here

  // An outline microphone, and Stop's white square.
  const MIC_SVG =
    '<svg viewBox="0 0 24 24" aria-hidden="true" focusable="false" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round">' +
    '<rect x="9" y="3" width="6" height="11.5" rx="3"/><path d="M5.5 11.5a6.5 6.5 0 0 0 13 0M12 18v3"/></svg>';
  const STOP_SVG = '<svg viewBox="0 0 24 24" aria-hidden="true" focusable="false"><rect x="7.5" y="7.5" width="9" height="9" rx="2.5" fill="currentColor"/></svg>';
  const SEND_SVG = '<svg viewBox="0 0 24 24" aria-hidden="true" focusable="false" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 19V5m-6 6 6-6 6 6"/></svg>';

  const clamp = (v) => (typeof v === "number" && Number.isFinite(v) ? Math.min(1, Math.max(0, v)) : 0);
  const heightAt = (level, i) => Math.round(BAR_MIN + (BAR_MAX - BAR_MIN) * clamp(level * WEIGHTS[i]));

  function button(cls, label, svg) {
    const b = document.createElement("button");
    b.type = "button";
    b.className = cls;
    b.setAttribute("aria-label", label);
    b.title = label;
    b.innerHTML = svg;
    return b;
  }

  // `post(path, body, type, scope)` sends a command to the worker; `ipc(message)`
  // talks to the window; `talk()` and `end()` start and end the call (the
  // page's own Talk and End call, as the line is the call's only control);
  // `now()` and `later(fn, ms)` are the clock (the tests' own).
  function create(opts) {
    const post = opts.post;
    const talk = opts.talk || (() => post("/v1/mic", "on", "text/plain"));
    const end = opts.end || (() => post("/v1/stop", "", "text/plain"));
    const ipc = opts.ipc || ((m) => window.ipc?.postMessage(m));
    const now = opts.now || (() => performance.now());
    const later = opts.later || ((fn, ms) => setTimeout(fn, ms));

    const root = document.createElement("div");
    root.id = "line";
    root.setAttribute("role", "group");
    root.setAttribute("aria-label", PLACEHOLDER);
    const field = document.createElement("input");
    field.type = "text";
    field.id = "line-text";
    field.placeholder = PLACEHOLDER;
    field.setAttribute("aria-label", PLACEHOLDER);
    field.autocomplete = "off";
    field.spellcheck = false;
    field.maxLength = MAX_TEXT;
    const count = document.createElement("span");
    count.className = "line-count";
    count.setAttribute("aria-live", "polite");
    count.hidden = true;
    const mic = button("line-mic", "Turn on the microphone", MIC_SVG);
    const meter = document.createElement("div");
    meter.className = "line-meter";
    meter.setAttribute("aria-hidden", "true");
    const bars = WEIGHTS.map(() => meter.appendChild(document.createElement("span")));
    const stop = button("line-stop", "Stop", STOP_SVG);
    const submit = button("line-send", "Send", SEND_SVG);
    root.append(field, count, submit, mic, meter, stop);
    document.body.appendChild(root);

    let on = false; // the microphone, from the worker's frames
    let scope; // a local task or call, including idle, changes on each session boundary
    let active = false;
    let voice = true;
    let working = false;
    let holding = false; // the window has the keyboard for the field
    let level = 0; // the level to show
    let shownLevel = -1; // the level the bars show
    let drawnAt = -Infinity;
    let pending = false; // a draw is waiting for its turn
    let draws = 0;
    let sending = false; // a say is waiting for the worker's answer
    let bumps = 0; // keystrokes or pastes refused at the limit

    function drawMeter() {
      pending = false;
      if (level === shownLevel) return;
      bars.forEach((bar, i) => (bar.style.height = `${heightAt(level, i)}px`));
      shownLevel = level;
      drawnAt = now();
      draws += 1;
    }

    // At most one draw each METER_MS; the latest level wins.
    function setLevel(v) {
      level = on ? clamp(v) : 0;
      if (level === shownLevel || pending) return;
      const wait = drawnAt + METER_MS - now();
      if (wait <= 0) drawMeter();
      else {
        pending = true;
        later(drawMeter, wait);
      }
    }

    function render() {
      const typing = field.value.trim() !== "";
      const n = field.value.length;
      count.hidden = n < COUNT_FROM;
      count.textContent = `${n}/${MAX_TEXT}`;
      root.dataset.full = n >= MAX_TEXT ? "true" : "false";
      root.dataset.state = typing ? "typing" : on ? "listening" : "ready";
      root.dataset.mic = on ? "on" : "off";
      submit.hidden = scope === undefined || !typing;
      submit.disabled = sending || working;
      mic.hidden = active || !voice || !submit.hidden;
      meter.hidden = !on || scope !== undefined;
      stop.hidden = !active;
    }

    // The keyboard: the window's while the user types in the field.
    function hold() {
      if (holding) return;
      holding = true;
      ipc("line:type");
    }
    function release() {
      if (!holding) return;
      holding = false;
      ipc("line:done");
    }

    // Enter: the keyboard goes back at once; the field is cleared once the
    // text went into the call (unless the user has typed on meanwhile), and
    // kept when it did not.
    function send() {
      const text = field.value.trim();
      if (!text || sending || root.hidden) return;
      if (working) return bump();
      sending = true;
      root.dataset.sending = "true";
      render();
      field.blur();
      release();
      Promise.resolve(post("/v1/say", text, "text/plain; charset=utf-8", scope))
        .then((r) => r && r.ok)
        .catch(() => false)
        .then((sent) => {
          sending = false;
          delete root.dataset.sending;
          if (sent && field.value.trim() === text) field.value = "";
          if (!sent && scope !== undefined) bump();
          render();
        });
    }

    // At the limit, more text shakes the line rather than vanishing.
    function bump() {
      bumps += 1;
      root.classList.remove("bump");
      void root.offsetWidth; // restart the animation
      root.classList.add("bump");
    }
    const selected = () => (field.selectionEnd ?? 0) - (field.selectionStart ?? 0);
    field.addEventListener("beforeinput", (e) => {
      if (e.inputType === "insertText" && e.data && field.value.length - selected() + e.data.length > MAX_TEXT) bump();
    });
    field.addEventListener("paste", (e) => {
      const text = e.clipboardData?.getData("text") ?? "";
      if (field.value.length - selected() + text.length > MAX_TEXT) bump();
    });
    root.addEventListener("animationend", () => root.classList.remove("bump"));

    // Only a press asks for the keyboard: the field regaining focus as the
    // window is activated again does not.
    field.addEventListener("pointerdown", hold);
    field.addEventListener("blur", release);
    // The window lost activation (Alt+Tab, a click on another app): the
    // field lets go, so coming back does not type into it.
    window.addEventListener("blur", () => {
      if (document.activeElement === field) field.blur();
      release();
    });
    field.addEventListener("input", render);
    field.addEventListener("keydown", (e) => {
      if (e.isComposing) return;
      if (e.key === "Enter") {
        e.preventDefault();
        send();
      } else if (e.key === "Escape") {
        e.preventDefault();
        field.blur();
        release();
      }
    });
    submit.addEventListener("click", send);
    mic.addEventListener("click", () => {
      if (!root.hidden && !mic.hidden) talk();
    });
    stop.addEventListener("click", () => {
      if (root.hidden || stop.hidden) return;
      field.value = "";
      render();
      if (scope === undefined) end();
      else post("/v1/stop", "", "text/plain", scope);
    });
    // A click on the line is the line's, not the character's.
    root.addEventListener("click", (e) => e.stopPropagation());

    // The worker hides local controls during sessions begun by another agent.
    let hotkey;
    function apply(line, frame = {}) {
      const next = JSON.stringify(line?.hotkey_worker && line?.hotkey_chord ? [line.hotkey_worker, line.hotkey_chord] : null);
      if (next !== hotkey) {
        hotkey = next;
        ipc("hotkey:" + next);
      }
      root.hidden = !line;
      document.body.classList.toggle("has-line", !!line);
      if (!line) {
        field.blur();
        release();
        return;
      }
      on = line.mic === true;
      scope = line.scope;
      active = scope === undefined ? on : !!frame.session;
      voice = scope === undefined || frame.voice === true;
      working = scope !== undefined && frame.state === "thinking";
      const label = scope === undefined ? PLACEHOLDER : "Ask Grok";
      field.placeholder = working ? "Working…" : label;
      field.setAttribute("aria-label", label);
      root.setAttribute("aria-label", label);
      render();
      setLevel(line.level);
    }

    function view() {
      return {
        shown: !root.hidden,
        state: root.dataset.state,
        right: [submit, mic, meter, stop].filter((el) => !el.hidden).map((el) => el.className.slice(5)),
        text: field.value,
        bars: bars.map((b) => parseFloat(b.style.height) || BAR_MIN),
        draws,
        holding,
        count: count.hidden ? null : count.textContent,
        bumps,
      };
    }

    drawMeter();
    render();
    return { apply, view, root, field, mic, stop };
  }

  window.DroidInputLine = { create, METER_MS, METER_PER_SECOND, BAR_MIN, BAR_MAX, PLACEHOLDER, MAX_TEXT };
})();
