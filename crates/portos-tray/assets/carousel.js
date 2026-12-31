// The setup carousel's navigation, slide transitions, and voice samples.
"use strict";
window.createPortosCarousel = ($, render, greets = () => true) => {
  // ---- The agents carousel ------------------------------------------------
  //
  // One full-width slide per agent, moved by a swipe or drag, the arrow keys
  // (Home and End), the dots under it, or the chevrons at its sides. Each slide's
  // character is drawn live, as the droid will draw it: a VRM model, a
  // character pack, the droid's face, or the agent's initial when it cannot
  // be. A character stays drawn out of sight once shown (the last few), so
  // going back is instant; the next one is made ready while this one shows;
  // each VRM model is fetched once. A pack shows its still at once while it
  // loads.

  const stage = $("stage");
  const viewport = $("viewport");
  const player = $("player");
  const motion = window.matchMedia ? window.matchMedia("(prefers-reduced-motion: reduce)") : null;
  const still = () => !!motion?.matches;
  const KEEP = 3; // characters kept drawn out of sight, besides the one shown
  const slides = new Map(); // agent id -> {agent, pane, character, face, ready, dead, used}
  let shown = null; // the slide shown
  let uses = 0;
  let settling = Promise.resolve(); // the slide transition running
  let finishing = null; // ends the slide transition running at once
  let agents = [];
  let current = null; // the droid's agent now
  let index = -1; // the agent shown
  const idle = (f) => (window.requestIdleCallback ? requestIdleCallback(f, { timeout: 1500 }) : setTimeout(f, 200));
  const { slideFor, dispose, pose, restState } = window.createPortosCarouselSlides({
    $, stage, slides, activeSlide: () => shown, transition: () => settling, isSpeaking: () => speaking, pointed: () => pointed(), motion, ready: warm,
  });

  // Keeps the slide shown, its neighbours and KEEP others, packs first (a
  // pack's first drawing takes longest), then the last shown; the rest are
  // taken down.
  function trim() {
    const near = new Set([agents[index - 1]?.id, agents[index + 1]?.id]);
    const others = [...slides.values()].filter((s) => s !== shown && !near.has(s.agent.id) && !s.pane.classList.contains("warming"));
    const pack = (s) => (s.agent.format === "character" && s.character ? 1 : 0);
    others.sort((a, b) => pack(b) - pack(a) || b.used - a.used);
    others.slice(KEEP).forEach(dispose);
  }

  // Once the slide shown is drawn, its neighbours are made ready, one at a
  // time, the next first: a VRM drawn out of sight (a pack's first drawing
  // keeps the page busy, so it waits to be shown).
  function warm() {
    const at = index;
    idle(() => {
      if (at !== index || !shown?.ready || [...slides.values()].some((s) => s.pane.classList.contains("warming"))) return;
      const vrm = (a) => a && a.installed && a.model && a.format !== "character" && !slides.has(a.id);
      const near = [agents[index + 1], agents[index - 1]].find(vrm);
      if (near) slideFor(near, "warming");
    });
  }

  // Shows agents[index], sliding in from `dir` (1 from the right, -1 from
  // the left), from `from` pixels where a drag left it.
  function present(dir, from) {
    finishing?.();
    const agent = agents[index];
    const next = slides.get(agent.id) || slideFor(agent);
    const old = shown;
    shown = next;
    next.used = ++uses;
    outlined();
    delete stage.dataset.ready;
    next.pane.classList.remove("parked", "warming");
    next.character?.pause?.(false);
    if (next.ready) {
      if (next.character || next.face) stage.dataset.ready = agent.id;
      warm();
    }
    if (!old || old === next) {
      next.pane.style.transform = "";
      return trim();
    }
    const park = () => {
      finishing = null;
      next.pane.classList.remove("moving");
      next.pane.style.transform = "";
      old.pane.classList.remove("moving");
      old.pane.style.transform = "";
      if (old !== shown) {
        old.pane.classList.add("parked");
        old.character?.pause?.(true);
      }
      trim();
    };
    if (still() || !dir) return park();
    const w = viewport.clientWidth || 1;
    next.pane.classList.remove("moving");
    old.pane.classList.remove("moving");
    next.pane.style.transform = `translateX(${dir * w + from}px)`;
    old.pane.style.transform = `translateX(${from}px)`;
    void next.pane.offsetWidth;
    next.pane.classList.add("moving");
    old.pane.classList.add("moving");
    next.pane.style.transform = "translateX(0px)";
    old.pane.style.transform = `translateX(${-dir * w}px)`;
    settling = new Promise((resolve) => {
      let done = false;
      finishing = () => {
        if (done) return;
        done = true;
        park();
        resolve();
      };
      const end = finishing;
      old.pane.addEventListener("transitionend", end, { once: true });
      setTimeout(end, 600); // if the transition never ends (a hidden window)
    });
  }

  // The character's outline shows only while the pointer is over it (the
  // button over the character) or the keyboard focus is on it.
  let hovered = false;
  const pointed = () => hovered || $("hi").matches(":focus-visible");
  function outlined() {
    const on = pointed();
    slides.forEach((s) => s.outline?.show(s === shown && on));
  }
  $("hi").addEventListener("pointerenter", () => ((hovered = true), outlined()));
  $("hi").addEventListener("pointerleave", () => ((hovered = false), outlined()));
  $("hi").addEventListener("focus", outlined);
  $("hi").addEventListener("blur", outlined);

  // A drag that left the slide where it was: back into place.
  function settle() {
    if (!shown) return;
    if (!still()) shown.pane.classList.add("moving");
    shown.pane.style.transform = "translateX(0px)";
  }

  function go(i, from = 0) {
    if (!agents.length) return;
    const next = Math.max(0, Math.min(agents.length - 1, i));
    if (next === index) return settle();
    const dir = next > index ? 1 : -1;
    index = next;
    quiet();
    renderAgent();
    present(dir, from);
    render();
    greet();
  }

  function renderAgent() {
    const agent = agents[index];
    if (!agent) return;
    $("agent-name").textContent = agent.name;
    $("agent-about").textContent = agent.about;
    $("agent-current").hidden = agent.id !== current;
    $("hi").setAttribute("aria-label", `Say hi to ${agent.name}`);
    $("prev").hidden = index === 0;
    $("next-agent").hidden = index === agents.length - 1;
    $("slide").setAttribute("aria-label", `${agent.name}, ${index + 1} of ${agents.length}`);
    $("agents-live").textContent = `${agent.name}, ${index + 1} of ${agents.length}. ${agent.about}${agent.id === current ? " Your agent now." : ""}`;
    const dots = $("dots");
    if (dots.children.length !== agents.length) {
      dots.replaceChildren(
        ...agents.map((a, i) => {
          const b = document.createElement("button");
          b.setAttribute("role", "tab");
          b.setAttribute("aria-controls", "slide");
          b.setAttribute("aria-label", a.name);
          b.onclick = () => go(i);
          return b;
        }),
      );
    }
    [...dots.children].forEach((b, i) => {
      b.setAttribute("aria-selected", String(i === index));
      b.tabIndex = i === index ? 0 : -1;
    });
  }

  $("prev").onclick = () => go(index - 1);
  $("next-agent").onclick = () => go(index + 1);
  document.addEventListener("keydown", (e) => {
    if (!$("view-agents").classList.contains("on") || e.altKey || e.ctrlKey || e.metaKey) return;
    if (e.target.closest?.("input, textarea, select")) return;
    const to = { ArrowLeft: index - 1, ArrowRight: index + 1, Home: 0, End: agents.length - 1 }[e.key];
    if (to === undefined) return;
    e.preventDefault();
    const dots = $("dots").contains(document.activeElement);
    go(to);
    if (dots) $("dots").querySelector('[aria-selected="true"]')?.focus();
  });

  // A swipe or drag moves to the next or previous slide; a short one, or
  // one past the end, springs back.
  let drag = null;
  let dragged = false;
  viewport.addEventListener("pointerdown", (e) => {
    if (e.button !== 0 || e.target.closest(".toast, .chev")) return;
    drag = { id: e.pointerId, x: e.clientX, y: e.clientY, dx: 0, on: false, t: e.timeStamp };
  });
  viewport.addEventListener("pointermove", (e) => {
    if (!drag || e.pointerId !== drag.id) return;
    const dx = e.clientX - drag.x;
    if (!drag.on) {
      if (Math.abs(dx) < 8 || Math.abs(dx) < Math.abs(e.clientY - drag.y)) return;
      drag.on = true;
      viewport.setPointerCapture(e.pointerId);
      viewport.classList.add("dragging");
      shown?.pane.classList.remove("moving");
    }
    const edge = (dx > 0 && index === 0) || (dx < 0 && index === agents.length - 1);
    drag.dx = edge ? dx / 3 : dx;
    if (shown) shown.pane.style.transform = `translateX(${drag.dx}px)`;
  });
  const release = (e) => {
    if (!drag || e.pointerId !== drag.id) return;
    const d = drag;
    drag = null;
    if (!d.on) return;
    dragged = true;
    setTimeout(() => (dragged = false));
    viewport.classList.remove("dragging");
    const w = viewport.clientWidth || 1;
    const fast = Math.abs(d.dx) / Math.max(1, e.timeStamp - d.t) > 0.5 && Math.abs(d.dx) > 24;
    const step = d.dx < 0 ? 1 : -1;
    if ((Math.abs(d.dx) > w * 0.18 || fast) && agents[index + step]) go(index + step, d.dx);
    else settle();
  };
  viewport.addEventListener("pointerup", release);
  viewport.addEventListener("pointercancel", release);

  // ---- Lines: toasts under the face, in the agent's voice -----------------
  //
  // When a slide comes into view its first line pops up and plays, if the
  // page may play sound by itself (else its toast has a play button). A
  // click on the character says the next line, with a gesture. A toast goes
  // after its line, or after reading time without one; its × dismisses it
  // and stops the line.

  const EMOTES = ["wave", "happy", "nod"]; // in turn, a gesture with each line
  let audio = null; // {ctx, analyser, buf}
  let frame = 0;
  let toast = null; // {el, line, play, timer, hold, slide}
  let speaking = false;
  let turn = 0; // the line said last, of the agent shown
  let lastHi = -Infinity;
  let emotes = 0;
  let says = 0;
  let emoteTimer = 0;
  let greeted = false;

  function meter() {
    if (audio !== null) return audio;
    try {
      const ctx = new AudioContext();
      const analyser = ctx.createAnalyser();
      analyser.fftSize = 1024;
      ctx.createMediaElementSource(player).connect(analyser);
      analyser.connect(ctx.destination);
      audio = { ctx, analyser, buf: new Float32Array(analyser.fftSize) };
    } catch {
      audio = false; // plays without moving the mouth
    }
    return audio;
  }

  function tick() {
    if (audio) {
      audio.analyser.getFloatTimeDomainData(audio.buf);
      let sum = 0;
      for (const v of audio.buf) sum += v * v;
      const level = Math.min(1, Math.sqrt(sum / audio.buf.length) * 6);
      const character = shown?.character;
      character?.mouth(level > 0.45 ? "open" : level > 0.15 ? "half" : "closed");
      character?.level?.(level);
      shown?.face?.style.setProperty("--level", level.toFixed(2));
    }
    frame = requestAnimationFrame(tick);
  }

  const reading = (text) => Math.min(10000, Math.max(3000, 1500 + text.length * 60));

  // Shows line `i` of the agent shown as a toast, and plays it.
  function say(i) {
    const agent = agents[index];
    const line = agent?.lines[i];
    if (!line) return;
    quiet();
    const el = document.createElement("div");
    el.className = "toast";
    el.dataset.agent = agent.id;
    el.dataset.line = String(i);
    const text = document.createElement("span");
    text.className = "say";
    text.textContent = line.text;
    const close = document.createElement("button");
    close.className = "dismiss";
    close.setAttribute("aria-label", "Dismiss");
    close.textContent = "×";
    const t = { el, line, play: null, timer: 0, hold: false, agent };
    if (line.clip) {
      const play = document.createElement("button");
      play.className = "play";
      play.setAttribute("aria-label", `Play ${agent.name} saying: ${line.text}`);
      play.textContent = "▶";
      play.onclick = () => (speaking ? player.pause() : start(t));
      t.play = play;
      el.append(play);
    }
    el.append(text, close);
    close.onclick = () => {
      const focus = el.contains(document.activeElement);
      if (toast === t) hide();
      if (focus) $("hi").focus();
    };
    // Kept while the pointer or focus is on it.
    el.addEventListener("pointerenter", () => hold(t, true));
    el.addEventListener("pointerleave", () => hold(t, false));
    el.addEventListener("focusin", () => hold(t, true));
    el.addEventListener("focusout", () => hold(t, false));
    $("toasts").replaceChildren(el);
    $("toast-live").textContent = `${agent.name}: ${line.text}`;
    toast = t;
    if (line.clip) start(t);
    else later(t, reading(line.text));
  }

  function start(t) {
    if (toast !== t) return;
    clearTimeout(t.timer);
    player.src = t.line.clip;
    const m = meter();
    m?.ctx.resume().catch(() => {});
    player.play().catch((e) => {
      if (toast !== t) return;
      // Not allowed to play by itself: the play button is there.
      if (e.name !== "NotAllowedError" && e.name !== "AbortError") {
        $("agents-note").textContent = `This sample cannot play here: ${e.message}`;
      }
      later(t, reading(t.line.text));
    });
  }

  function later(t, ms) {
    clearTimeout(t.timer);
    t.wait = ms;
    if (!t.hold) t.timer = setTimeout(() => toast === t && hide(), ms);
  }

  function hold(t, on) {
    t.hold = on;
    if (on) clearTimeout(t.timer);
    else if (!speaking && toast === t) later(t, 2000);
  }

  // Takes the toast away (fading, unless reduced motion).
  function hide() {
    const t = toast;
    if (!t) return;
    toast = null;
    clearTimeout(t.timer);
    if (speaking || !player.paused) player.pause();
    silent();
    $("toast-live").textContent = "";
    if (still()) return t.el.remove();
    t.el.classList.add("leaving");
    t.el.addEventListener("animationend", () => t.el.remove(), { once: true });
    setTimeout(() => t.el.remove(), 400);
  }

  // Stops any line and takes its toast away at once.
  function quiet() {
    if (!player.paused) player.pause();
    silent();
    if (toast) {
      clearTimeout(toast.timer);
      toast.el.remove();
      toast = null;
    }
    $("toast-live").textContent = "";
  }

  function silent() {
    cancelAnimationFrame(frame);
    const was = speaking;
    speaking = false;
    const character = shown?.character;
    character?.mouth("closed");
    character?.level?.(0);
    if (was) character?.state(restState(shown?.agent));
    shown?.face?.style.setProperty("--level", "0");
    if (toast?.play) {
      toast.play.textContent = "▶";
      toast.play.setAttribute("aria-label", `Play ${toast.agent.name} saying: ${toast.line.text}`);
    }
  }

  player.addEventListener("playing", () => {
    const t = toast;
    if (!t || !t.line.clip || !player.src.endsWith(t.line.clip)) return;
    speaking = true;
    t.el.dataset.played = "true";
    clearTimeout(t.timer);
    if (t.play) {
      t.play.textContent = "❚❚";
      t.play.setAttribute("aria-label", "Stop");
    }
    // A pack can have a handle while its portrait is still decoding.
    // Keep its poster pose queued for the first draw. drawn() picks up
    // a line already playing as soon as that frame is on the canvas.
    if (shown && (shown.agent.format !== "character" || shown.ready)) shown.character?.state("speaking");
    cancelAnimationFrame(frame);
    tick();
  });
  player.addEventListener("pause", () => {
    if (!speaking) return;
    silent();
    if (toast) later(toast, 4000);
  });
  player.addEventListener("ended", () => {
    silent();
    if (toast) later(toast, 1500);
  });

  // The first line of the agent that came into view.
  // Wifedive does not greet (`greets()` is false): a first install is quiet until the person clicks a character.
  function greet() {
    if (!greeted || !agents[index] || !greets()) return;
    turn = 0;
    say(0);
  }

  // A click on the character: its next line, and a gesture.
  $("hi").onclick = () => {
    if (dragged || !agents[index]) return;
    const now = performance.now();
    if (now - lastHi < 600) return; // a double click says one line
    lastHi = now;
    const n = agents[index].lines.length;
    if (n) {
      turn = (turn + 1) % n;
      say(turn);
    }
    emote(EMOTES[emotes++ % EMOTES.length]);
    $("carousel").dataset.says = String(++says);
  };

  function emote(name) {
    clearTimeout(emoteTimer);
    const slide = shown;
    $("carousel").dataset.emote = name;
    try {
      slide?.character?.emotion?.(name);
    } catch {
      /* the line still plays */
    }
    if (slide?.face && !still()) {
      slide.face.classList.remove("emote");
      void slide.face.offsetWidth;
      slide.face.classList.add("emote");
    }
    // Then back to its pose (a VRM's), or to its state.
    emoteTimer = setTimeout(() => {
      delete $("carousel").dataset.emote;
      slide?.face?.classList.remove("emote");
      try {
        if (!slide?.dead) slide?.character?.emotion?.(slide.agent.format === "character" ? undefined : pose(slide.agent));
      } catch {
        /* nothing to stop */
      }
    }, 1900);
  }

  // Called by render(): greets when the carousel comes into view, and
  // stops talking when it goes.
  function carouselShown(on) {
    on = on && index >= 0;
    if (on === greeted) return;
    greeted = on;
    if (on) greet();
    else quiet();
  }

  function setAgents(a) {
    const first = index < 0;
    agents = a.list || [];
    current = a.current ?? null;
    if (first && agents.length) {
      index = Math.max(0, agents.findIndex((x) => x.id === current));
      renderAgent();
      present(0, 0);
    } else {
      renderAgent();
    }
  }

  return { setAgents, active: () => agents[index], shown: carouselShown, quiet };
};
