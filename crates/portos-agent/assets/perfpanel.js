// The performance panel under the droid with `voice = "wifedive"`: a small dark card at the bottom
// of the droid's window, under the character and its input line, while a call is open and the
// wifedive instance's `performance_stats` setting is on (Settings, Ease of use). avatar.js hands it
// each frame's `perf` (src/wifedive/perf.rs); a frame without one hides it.
//
// A header ("Live · m:ss", "Performance"), three whole-call figures as a clicker benchmark shows
// them (clicks a second, clicks a minute, the mean reaction in ms) and a footer with the counts and
// the reaction's split: the agent's part, and ours (command received to input landed). A number
// the call has not given yet is a dash. The worker sends new numbers about once a second; the
// clock ticks on its own between them.
//
// The droid's window is in screen capture (see src/bin/avatar.rs), so screen recordings show the
// panel, and the agent may see it too. A click on it does nothing.
// Plain ES2020, no build step.
"use strict";
(() => {
  const DASH = "—";
  let root;
  let fields;
  let clock;
  // The call's elapsed time at the last frame, and when that frame came (performance.now()).
  let elapsed = null;
  let since = 0;

  function el(tag, cls, text) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  }

  function create() {
    root = el("section", "perf");
    root.id = "perf";
    root.hidden = true;
    root.setAttribute("aria-label", "Performance");
    const head = el("div", "perf-head");
    const live = el("span", "perf-live");
    live.append(el("span", "perf-dot"), el("span", "perf-clock", "Live"));
    head.append(live, el("span", "perf-title", "Performance"));
    const figures = el("div", "perf-figures");
    const figure = (label, unit) => {
      const f = el("div", "perf-figure");
      const value = el("span", "perf-value", DASH);
      const number = el("div", "perf-number");
      number.append(value);
      if (unit) number.append(el("span", "perf-unit", unit));
      f.append(el("div", "perf-label", label), number);
      figures.append(f);
      return value;
    };
    fields = {
      clock: live.querySelector(".perf-clock"),
      perSec: figure("Clicks/s"),
      perMin: figure("Clicks/min"),
      reaction: figure("Avg. reaction", "ms"),
      foot: el("div", "perf-foot"),
    };
    root.append(head, figures, fields.foot);
    // The card is not the character: a press on it neither wakes the droid nor drags the window.
    for (const type of ["pointerdown", "click", "dblclick"]) root.addEventListener(type, (e) => e.stopPropagation());
    document.body.append(root);
  }

  const number = (v) => (typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : null);
  const whole = (v) => (number(v) === null ? DASH : String(Math.round(v)));
  const ms = (v) => (number(v) === null ? DASH : Math.round(v) + " ms");

  function time(msElapsed) {
    if (msElapsed === null) return "Live";
    const s = Math.floor(msElapsed / 1000);
    return "Live · " + Math.floor(s / 60) + ":" + String(s % 60).padStart(2, "0");
  }

  function tick() {
    fields.clock.textContent = time(elapsed === null ? null : elapsed + (performance.now() - since));
  }

  // A frame's `perf`: none hides the panel.
  function apply(perf) {
    if (!perf) {
      if (root) root.hidden = true;
      document.body.classList.remove("has-perf");
      if (clock) clearInterval(clock);
      clock = null;
      elapsed = null;
      return;
    }
    if (!root) create();
    elapsed = number(perf.elapsed_ms);
    since = performance.now();
    const perSec = number(perf.clicks_per_sec);
    fields.perSec.textContent = perSec === null ? DASH : perSec.toFixed(2);
    fields.perMin.textContent = whole(perf.clicks_per_min);
    fields.reaction.textContent = whole(perf.reaction_ms);
    fields.foot.textContent = [
      whole(perf.clicks) + " clicks",
      whole(perf.actions) + " actions",
      "agent " + ms(perf.agent_ms),
      "us " + ms(perf.us_ms),
    ].join(" · ");
    tick();
    if (!clock) clock = setInterval(tick, 1000);
    root.hidden = false;
    document.body.classList.add("has-perf");
  }

  window.DroidPerfPanel = { apply };
})();
