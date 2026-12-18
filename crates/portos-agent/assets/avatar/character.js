  // ---- Character ----------------------------------------------------------

  let state = "idle";
  let character; // the character (a pack's or the VRM's) once its first frame is drawn
  let mounting; // the character while it loads

  // Fallback eyes blink at random intervals (not while asleep: they are
  // half closed).
  (function blink() {
    if (!document.body.classList.contains("asleep")) {
      eyes.classList.add("blink");
      setTimeout(() => eyes.classList.remove("blink"), 120);
    }
    setTimeout(blink, 2500 + Math.random() * 4000);
  })();

  // Asleep: idle with no session and no click waiting for one. The eyes
  // half close and breathe (CSS, `body.asleep`); the character takes Echo's
  // "sleeping" pose (it dozes, eyes closed) and wakes when a session starts.
  let asleep = false;
  let posed; // the pack state the character was last given

  function packState() {
    return asleep ? "sleeping" : PACK_STATE[state];
  }

  function pose() {
    const next = packState();
    const who = character || mounting;
    if (!who || next === posed) return;
    posed = next;
    try {
      who.state(next);
    } catch {
      /* the eyes still show the state */
    }
  }

  function setAsleep(on) {
    asleep = on;
    document.body.classList.toggle("asleep", on);
    pose();
  }

  // The character's pose follows in renderStatus(), which also knows
  // whether the droid is asleep.
  function setState(name) {
    state = PACK_STATE[name] ? name : "idle";
    document.body.dataset.state = state;
  }

  let shape; // the mouth shape last sent to the character
  function setMouth(next, level) {
    stage.style.setProperty("--level", level.toFixed(3));
    // A pack's mouth follows the voice's level, frame by frame; below the
    // half-open threshold (noise, a pause) it is shut.
    try {
      character?.level?.(next === "closed" || next === undefined ? 0 : level);
    } catch {
      /* a mouth that fails leaves the rest */
    }
    if (next === shape) return;
    shape = next;
    try {
      character?.mouth(next);
    } catch {
      /* a mouth that fails leaves the rest */
    }
  }

  // ---- Gestures ----------------------------------------------------------------

  const GESTURE_NAME = /^[a-z][a-z0-9_]{0,31}$/; // as the runtime's emote names
  let gestureTimer = 0;
  let gestures = 0; // gestures played
  let refusalShakes = 0; // including the one in progress
  let refusalShakeMs = 0;
  let shaking = false;
  const deferredGestures = [];
  const GESTURE_BACKLOG = 32; // same bound as the server's gesture stream

  function receiveGesture({ name, ms, repeat }) {
    if (typeof name !== "string" || !GESTURE_NAME.test(name)) return;
    if (name === "shake_head" && Number.isSafeInteger(repeat) && repeat > 0) {
      refusalShakes += repeat;
      refusalShakeMs = ms;
      playNext();
    } else if (refusalShakes || deferredGestures.length) {
      if (deferredGestures.length === GESTURE_BACKLOG) deferredGestures.shift();
      deferredGestures.push({ name, ms });
    } else {
      gesture(name, ms);
    }
  }

  function playNext() {
    if (shaking || gestureTimer) return;
    if (refusalShakes) {
      shaking = true;
      gesture("shake_head", refusalShakeMs);
    } else if (deferredGestures.length) {
      const { name, ms } = deferredGestures.shift();
      gesture(name, ms);
    }
  }

  // Ordinary gestures can replace one another, but a refusal must finish.
  function gesture(name, ms) {
    ms = Math.min(Math.max(Number(ms) || 1500, 300), 8000);
    clearTimeout(gestureTimer);
    // Restart the eyes' animation even for the same gesture twice.
    delete document.body.dataset.gesture;
    void eyes.offsetWidth;
    eyes.style.setProperty("--gesture-ms", `${ms}ms`);
    document.body.dataset.gesture = name;
    document.body.dataset.gestures = String(++gestures);
    try {
      (character || mounting)?.emotion(name);
    } catch {
      /* the eyes still play it */
    }
    // A timer can fire before the eyes' last frame. Wait for the CSS pass
    // when visible. Packs and VRM hide the eyes and use the emote duration.
    const animation = shaking && eyes.getAnimations().find((a) => a.animationName === "gesture-shake_head");
    if (animation) {
      const until = performance.now() + ms;
      // Mounting a character mid-shake can cancel the eyes' animation.
      animation.finished.then(finishGesture, () => {
        gestureTimer = setTimeout(finishGesture, Math.max(0, until - performance.now()));
      });
    } else {
      gestureTimer = setTimeout(finishGesture, ms);
    }
  }

  function finishGesture() {
    gestureTimer = 0;
    if (shaking) {
      --refusalShakes;
      shaking = false;
    }
    delete document.body.dataset.gesture;
    try {
      (character || mounting)?.emotion(undefined);
    } catch {
      /* nothing to stop */
    }
    playNext();
  }

  // `body.loading`: the character is loading, and the page says
  // "Loading…" instead of showing the fallback eyes (avatar.css). Off once
  // a character shows, or the eyes are the droid.
  function loading(on) {
    document.body.classList.toggle("loading", on);
  }

  function showEyes(reason) {
    if (reason) console.warn("droid: character unavailable:", reason);
    loading(false);
    const failed = character || mounting;
    character = mounting = undefined;
    posed = undefined;
    document.body.classList.remove("vrm", "pack");
    try {
      failed?.dispose();
    } catch {
      /* already gone */
    }
    document.getElementById("vrm-stage")?.remove();
    vrmFraming(false);
  }

  function loadScript(src) {
    return new Promise((resolve, reject) => {
      const script = document.createElement("script");
      script.src = src;
      script.onload = resolve;
      script.onerror = () => reject(new Error(src.split("?")[0]));
      document.head.appendChild(script);
    });
  }

  // The character pack, when one is configured (the worker serves its files
  // at /v1/character/); the eyes stay until its first frame is drawn. One
  // that does not load or fails gives way to the VRM model or the eyes.
  async function mountCharacter() {
    loading(true);
    let pending;
    let dead = false;
    const giveUp = (reason) => {
      dead = true;
      const was = pending && (mounting === pending || character === pending);
      if (!pending || was) {
        showEyes(reason);
        document.body.dataset.character = "failed";
        loading(true);
        mountVrm();
      }
    };
    try {
      const head = await fetch(url("/v1/character/character.json"), { method: "HEAD", cache: "no-store" });
      if (!head.ok) return mountVrm();
      await loadScript(url("/characters.js"));
      document.body.dataset.character = "loading";
      pending = await window.portosCharacters.load({
        stage,
        file: (path) => url(`/v1/character/${path.split("/").map(encodeURIComponent).join("/")}`),
        ready: () => {
          if (dead || mounting !== pending) return;
          character = pending;
          mounting = undefined;
          document.body.classList.add("pack");
          loading(false);
          document.body.dataset.character = "ready";
          character.level(Number(stage.style.getPropertyValue("--level")) || 0);
        },
        failed: giveUp,
      });
      if (dead) return pending.dispose();
      mounting = pending;
      posed = packState();
      pending.state(posed);
    } catch (err) {
      giveUp(String(err && err.message ? err.message : err));
    }
  }

  // The VRM runtime frames a bust, and zooms out on a stage shorter than
  // the bust (1.08 times as tall as wide). Its stage here, #vrm-stage
  // (avatar.css), is never that short and is as tall as the window or
  // taller, so a shorter window crops the character from the bottom, as it
  // does a pack: the width sets its scale and the height how much shows,
  // down to the head. Dragging the bottom edge then resizes its canvas
  // only while the window is taller than the bust.
  // The window's shapes for it (resize.js): from its chin, 0.62 of the
  // width down (the view's top is 0.53 torso lengths over the head bone and
  // a VRoid chin about 0.06 under it), to as tall as the window goes.
  const VRM_FRAMING = { min: 0.62, max: 2.5 };
  let vrmFramed = false;
  function vrmFraming(on) {
    if (on === vrmFramed) return;
    vrmFramed = on;
    document.dispatchEvent(new CustomEvent("portos-character-framing", { detail: on ? VRM_FRAMING : null }));
  }

  // The VRM character, when a model is configured; the eyes stay until its
  // first frame is drawn, and come back if WebGL or the model fails.
  async function mountVrm() {
    try {
      const head = await fetch(url("/v1/model.vrm"), { method: "HEAD", cache: "no-store" });
      if (!head.ok) return loading(false); // no model: the eyes are the droid
      await loadScript(url("/vrm.js"));
      if (!window.echoVrm) return showEyes("no runtime");
      // The VRM character has no outline. VRoid's models give each MToon
      // material a dark outline and a rim, and the runtime draws them; it has
      // no option to leave them out, so outline.js (shared with the tray's
      // picker, which shows them on hover) holds them at 0 and the page never
      // shows them. Should it not load, the character still shows.
      await loadScript(url("/outline.js")).catch(() => undefined);
      document.getElementById("vrm-stage")?.remove();
      const vrmStage = document.createElement("div");
      vrmStage.id = "vrm-stage";
      stage.appendChild(vrmStage);
      // `failed` may run inside mount() itself (no WebGL), before `pending` is set.
      let pending;
      let dead = false;
      const options = {
        stage: vrmStage,
        model: url("/v1/model.vrm"),
        emote: (name) => url(`/v1/emotes/${encodeURIComponent(name)}`),
        seed: (Math.random() * 1e9) | 0,
        ready: () => {
          if (dead || mounting !== pending) return;
          character = pending;
          mounting = undefined;
          document.body.classList.add("vrm");
          loading(false);
          vrmFraming(true);
          character.mouth(shape);
          outline?.ready();
        },
        failed: (reason) => {
          dead = true;
          if (pending && (mounting === pending || character === pending)) showEyes(reason);
        },
      };
      let outline = null;
      if (window.portosOutline) {
        // Off from the start, and never shown.
        ({ character: pending, outline } = window.portosOutline.mount(() => window.echoVrm.mount(options)));
        outline.show(false);
      } else {
        pending = window.echoVrm.mount(options);
      }
      if (dead) {
        mounting = pending;
        return showEyes("webgl");
      }
      mounting = pending;
      posed = packState();
      pending.state(posed);
    } catch (err) {
      showEyes(String(err && err.message ? err.message : err));
    }
  }
