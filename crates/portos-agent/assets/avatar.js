// The droid's page: shows the character (a character pack through
// characters.js, else Echo's VRM runtime, else glowing eyes), follows the worker's state over SSE, and carries
// the voice call over WebRTC. During a call it reads the realtime events on
// the `oai-events` data channel: the droid's transcript becomes subtitles
// (captions.js), and when the server cuts the droid off because the user
// talked over it (barge-in), its mouth closes and the rest of the cut reply
// is dropped. Both the Realtime API's events (`voice = "realtime"`) and
// GPT-Live's (`voice = "live"`) are read. With the `camera` setting the call
// also opens the camera: the brain's `camera` tool asks for what it sees
// now (a `look` event; the page posts a JPEG back), and on a Realtime API
// call the page also shows the model a frame each time the user starts
// speaking. The brain's `gesture` tool has the character play a gesture (a
// `gesture` event): a character pack plays the animation its manifest maps
// it to, the VRM runtime plays the emote of that name (fetched from
// /v1/emotes/<name>), or the eyes play a CSS animation of it.
// `body[data-gesture]` names the gesture playing, and `data-gestures`
// counts those played (for tests and the curious).
// The call button under the character says Talk (a click on it wakes the
// droid, as a click on the character does) or End call (the page hangs up
// and the worker ends the session, also while the call still connects).
// Short, quiet sounds, made here with Web Audio, say when a click wakes
// the droid, when the call connects and when it ends or fails.
// Another agent's session (`start-session`) is the one Talk opens: the
// page plays Talk's sound and makes the call, and the voice answers the
// agent's text in it (on the Realtime API, the page sends that text into
// the call; on GPT-Live, the worker does).
// Plain ES2020, no build step.
"use strict";
(() => {
  const token = new URLSearchParams(location.search).get("t") || "";
  const url = (path) => `${path}?t=${encodeURIComponent(token)}`;
  const post = (path, body, type) =>
    fetch(url(path), {
      method: "POST",
      body: body === undefined ? "" : body,
      headers: type ? { "Content-Type": type } : {},
      cache: "no-store",
    }).catch(() => undefined);

  const stage = document.getElementById("stage");
  const eyes = stage.querySelector(".eyes");
  const bubble = document.getElementById("bubble");
  const login = document.getElementById("login");
  const voice = document.getElementById("voice");
  const subtitle = document.getElementById("subtitle");
  const captions = window.DroidCaptions.create();
  const callButton = document.getElementById("call");

  // Our states as Echo's pack state names (packs/player.ts stateName; the VRM
  // runtime maps them to poses in vrm/pose.ts). "setup" is Echo's link-code
  // state: an idle pose while the sign-in code shows.
  const PACK_STATE = {
    setup: "setup",
    idle: "idle",
    listening: "listening",
    thinking: "thinking",
    speaking: "speaking",
    error: "error",
  };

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
  // Plays gesture `name` for `ms` (one pass), then lets the character go
  // back to its state. A new gesture replaces the one playing.
  function gesture(name, ms) {
    if (typeof name !== "string" || !GESTURE_NAME.test(name)) return;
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
    gestureTimer = setTimeout(() => {
      delete document.body.dataset.gesture;
      try {
        (character || mounting)?.emotion(undefined);
      } catch {
        /* nothing to stop */
      }
    }, ms);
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

  // A click wakes the droid. One it cannot take says why (409, with the
  // reason); a worker that does not answer says so too.
  stage.addEventListener("click", () => wake());

  // The call button: Talk wakes the droid, as a click on it does; End call
  // hangs up. A real button outside the window's drag strip: its name says
  // which, and Enter and Space press it.
  callButton.addEventListener("click", (e) => {
    e.stopPropagation();
    if (callButton.dataset.mode === "end") hangUp();
    else wake();
  });

  async function wake() {
    clearHold();
    clearProblem();
    refused = null;
    hungUp = null;
    stopHangUpPending();
    stopConnecting();
    earcon("wake");
    if (!current) connecting = setTimeout(() => ((connecting = 0), renderStatus()), CONNECT_WAIT_MS);
    renderStatus();
    maybeCall();
    // Why the click was not taken: the worker's words (a 409: the droid is
    // not ready; errors.js tells its cases apart), or that the droid did not
    // answer.
    let why = null;
    let code;
    try {
      const res = await fetch(url("/v1/wake"), { method: "POST", body: "", cache: "no-store" });
      if (res.status === 409) [why, code] = [(await res.text()) || "The droid can't talk now", "AGENT_NOT_READY"];
      else if (!res.ok) [why, code] = [`the droid's page server answered ${res.status}`, "DROID_UNREACHABLE"];
    } catch (err) {
      [why, code] = [`the droid didn't answer: ${err && err.message ? err.message : err}`, "DROID_UNREACHABLE"];
    }
    if (why) {
      console.warn("droid: wake refused:", why);
      stopConnecting();
      stopHangUpPending();
      fail(why, current, code);
    }
  }

  // End call: the page closes its side of the call (or stops connecting)
  // and the worker ends the session, whatever it is doing, as `end-session`
  // does. A click still waiting for its session gets that session hung up
  // as soon as it arrives.
  const HANG_UP_PENDING_MS = 5000;
  let hungUp = null; // the session the user hung up, until the worker ends it
  let hangUpPending = 0; // a timer: the session a click waits for is hung up

  function stopHangUpPending() {
    clearTimeout(hangUpPending);
    hangUpPending = 0;
  }

  function hangUp() {
    stopConnecting();
    stopHangUpPending();
    if (current) hungUp = current;
    else hangUpPending = setTimeout(() => (hangUpPending = 0), HANG_UP_PENDING_MS);
    earcon("end");
    holdStatus("Call ended", "ended", current, ENDED_MS);
    if (call) endCall(call, "hang-up");
    else post("/v1/ended", "hang-up", "text/plain");
  }

  // ---- Call status -----------------------------------------------------------

  // Where the call is: connecting from the click until the call is up, then
  // listening, thinking or speaking; briefly that the call ended. No badge
  // or dot says it: the call button does, by its look (it pulses while the
  // call connects; red while the call is on) and its tooltip ("End call:
  // Listening"), with the status in its `data-status` and `data-kind`
  // (busy, live, ended). Idle, there is none: the droid looks asleep and the
  // button says Talk. Why a call failed is the error card's.
  const CONNECT_WAIT_MS = 10000; // a click with no session after this is over
  // Codex answers a call in a second or two; one that has not after this is
  // slow (busy, or being restarted by the worker), and the pill says so.
  const SLOW_CALL_MS = 5000;
  const ENDED_MS = 2500;
  let current = null; // the worker's session, from its last frame
  let voiceOn = false; // the worker makes a call for each session
  let starting = false; // Codex is starting: a click waits for it
  let connecting = 0; // a click is waiting for its session (a timer)
  let hold = null; // {text, kind, session, timer}: an ended call

  function stopConnecting() {
    clearTimeout(connecting);
    connecting = 0;
  }

  function clearHold() {
    if (hold) clearTimeout(hold.timer);
    hold = null;
  }

  // Shows `text` for a while: it stays over the session it is about until
  // that session is over and the time is up, or a new session starts.
  function holdStatus(text, kind, session, ms) {
    clearHold();
    const h = { text, kind, session, timer: 0 };
    h.timer = setTimeout(() => {
      if (hold === h) hold = null;
      renderStatus();
    }, ms);
    hold = h;
    renderStatus();
  }

  // A call or a click that failed: the error card says why (`why`, under
  // Details) and what to do, by `code` (errors.js; from `why` when none).
  function fail(why, session, code) {
    earcon("fail");
    clearHold();
    problem = { code, message: why, session };
    renderProblem();
    renderStatus();
  }

  function liveStatus() {
    if (current && current === hungUp) return ["Call ended", "ended"];
    if (!current) return connecting ? [starting ? "Connecting… (Codex is starting)" : "Connecting…", "busy"] : null;
    if (state === "thinking") return ["Thinking", "live"];
    if (state === "speaking") return ["Speaking", "live"];
    if (state !== "listening") return null;
    if (voiceOn && refused !== current && !(call && call.up)) {
      return [call && call.slow ? "Connecting… (Codex is slow)" : "Connecting…", "busy"];
    }
    return ["Listening", "live"];
  }

  function renderStatus() {
    setAsleep(state === "idle" && !current && !connecting);
    const held = hold && (!current || current === hold.session);
    const [text, kind] = held ? [hold.text, hold.kind] : liveStatus() || [null, ""];
    renderCallButton(text, kind);
  }

  // Talk while the droid sleeps; End call from the click until the session
  // is over (connecting, in the call, thinking or speaking). Not while
  // signing in or setting up: there is nothing to call yet.
  const callStatus = document.getElementById("call-status");
  function renderCallButton(status, kind) {
    const end = !!((current && current !== hungUp) || connecting || call);
    const mode = end ? "end" : "talk";
    const name = end ? "End call" : "Talk";
    if (callButton.dataset.mode !== mode) {
      callButton.dataset.mode = mode;
      callButton.setAttribute("aria-label", name);
    }
    // Screen readers hear each change, as a polite live region; not while
    // signing in, where the sign-in card says what to do.
    const heard = document.body.classList.contains("login") ? "" : status || "";
    if (callStatus.textContent !== heard) callStatus.textContent = heard;
    const title = status ? `${name}: ${status}` : name;
    if (callButton.title !== title) callButton.title = title;
    if (status) {
      callButton.dataset.status = status;
      callButton.dataset.kind = kind;
    } else {
      delete callButton.dataset.status;
      delete callButton.dataset.kind;
    }
    // Setting up hides it, but not while Codex starts: a click waits.
    callButton.hidden = state === "setup" && !starting && !connecting;
  }

  // ---- Error card ------------------------------------------------------------

  // Why a call or a click failed, or why the droid is in its error state
  // (the worker's caption, with its code in the frame's `reason`), and what
  // to do: the error card (errors.js), under the window strip. It stays
  // until Try again (a wake, as Talk is), its x or Escape, or the next session.
  const problemCard = document.getElementById("problem");
  let problem = null; // {code, message, session}: a call or click that failed
  let reason = null; // the error state's code, from the worker's frame
  let dismissed = null; // the error state's caption the user dismissed
  let problemShown = ""; // what the card shows, so a frame does not redo it

  function clearProblem() {
    problem = null;
    renderProblem();
  }

  function stateProblem() {
    return state === "error" && caption && caption !== dismissed ? { code: reason, message: caption } : null;
  }

  function renderProblem() {
    const p = problem || stateProblem();
    const key = p ? JSON.stringify([p.code, p.message]) : "";
    if (key !== problemShown) {
      problemShown = key;
      if (p) window.PortosErrors.show(problemCard, p);
      else window.PortosErrors.hide(problemCard);
    }
    document.body.classList.toggle("problem", !!p);
  }

  document.getElementById("problem-retry").addEventListener("click", () => wake());
  // Its x at the top right, or Escape, dismisses it.
  window.PortosErrors.dismissible(problemCard, () => {
    if (!problem && state === "error") dismissed = caption;
    problem = null;
    renderProblem();
    if (!callButton.hidden) callButton.focus();
  });

  // ---- Caption and sign-in -------------------------------------------------

  let caption = null; // the worker's caption
  let captionSpoken = false; // it is the call's transcript of the droid's voice
  let notice = null; // a local message, e.g. a blocked microphone
  let noticeTimer = 0;

  function renderCaption() {
    // During a call whose events carry the droid's words, the subtitles show
    // them in time with its voice; the worker's transcript caption would
    // repeat them. Any other caption (a text reply) shows; an error's is the
    // error card's.
    const text = notice || (state === "error" || (call && call.captioned && captionSpoken) ? null : caption);
    if (text) bubble.textContent = text;
    bubble.classList.toggle("shown", !!text);
  }

  function showNotice(text) {
    notice = text;
    clearTimeout(noticeTimer);
    noticeTimer = setTimeout(() => {
      notice = null;
      renderCaption();
    }, 6000);
    renderCaption();
  }

  function renderLogin(info) {
    const on = !!(info && info.url);
    login.hidden = !on;
    document.body.classList.toggle("login", on);
    if (!on) return;
    document.getElementById("login-url").textContent = info.url;
    document.getElementById("login-code").textContent = info.code || "";
  }

  // ---- Voice call ------------------------------------------------------------

  // Mouth thresholds on the remote voice's RMS (0..1), and the hysteresis for
  // telling the worker the droid is audible.
  const HALF_AT = 0.02;
  const OPEN_AT = 0.07;
  const SPEAK_AT = 0.015;
  const SPEAK_ON_MS = 120;
  const SPEAK_OFF_MS = 600;
  const SPEAKING_AGAIN_MS = 30000;
  // A pause in the voice, for telling when a reply's voice starts.
  const VOICE_PAUSE_MS = 120;

  let call = null; // the one call, from its first step to teardown
  let refused = null; // a session whose call failed: no retry for it
  let camera = false; // the `camera` setting, from the worker's frame
  let cameraStills = false; // also frames on the data channel (Realtime API)

  // A camera frame for the model: at most this often, this large, as JPEG
  // of this quality; smaller and lower only to fit the data channel.
  const FRAME_EVERY_MS = 3000;
  const FRAME_MAX_SIDE = 640;
  const FRAME_MIN_SIDE = 160;
  const FRAME_QUALITIES = [0.7, 0.55, 0.4];
  // The largest data-channel message when the answer names none (RFC 8841).
  const DEFAULT_MESSAGE_MAX = 65536;
  const KEEP_FRAMES = 2;
  const FRAME_LABEL = "Camera view, for context only; not a request.";
  // A picture for the `camera` tool: the worker's cap (MAX_PICTURE), and how
  // long a camera that has just opened may take to show its first frame.
  const PICTURE_MAX = 65536;
  const LOOK_WAIT_MS = 3000;
  let frameCount = 0; // item ids stay unique across calls
  let replyCount = 0;

  // ---- Subtitles ---------------------------------------------------------------

  // The strip's type: as large as fits two rows, down to the smallest, past
  // which the strip grows. No word is ever clipped. The smallest is the type
  // scale's title (/type.css), the largest 1.5 times it: 20 and 30 px.
  // The subtitle's type: 1.5 times the title's size down to the title's,
  // and down to the body's only while the line would not fit the window
  // otherwise (beside the call button in a narrow window).
  function subtitleSizes() {
    const root = getComputedStyle(document.documentElement);
    const title = parseFloat(root.getPropertyValue("--type-title-size"));
    const body = parseFloat(root.getPropertyValue("--type-body-size"));
    const min = title > 0 ? title : 20;
    return [Math.round(min * 1.5), min, body > 0 ? Math.min(body, min) : 14];
  }

  function fitSubtitle() {
    const [largest, smallest, least] = subtitleSizes();
    let size = largest;
    subtitle.style.fontSize = `${size}px`;
    // The strip's height less its 8px top and bottom padding, in rows (a
    // row with readings above it is taller: subtitles.css).
    const lineHeight = subtitle.classList.contains("ruby") ? 1.9 : 1.3;
    const rows = () => (subtitle.clientHeight - 16) / (size * lineHeight);
    while (rows() > 2.2 && size > smallest) {
      size = Math.max(smallest, size - 2);
      subtitle.style.fontSize = `${size}px`;
    }
    // Still over the window's top edge (8px from it): smaller.
    while (subtitle.getBoundingClientRect().top < 8 && size > least) {
      size = Math.max(least, size - 1);
      subtitle.style.fontSize = `${size}px`;
    }
  }

  // A resized window (its grips, resize.js): the type fits the new width.
  window.addEventListener("resize", () => {
    if (subtitle.textContent) fitSubtitle();
  });

  // A Chinese, Japanese or Korean line's readings, from the worker; the
  // line is drawn again when they arrive.
  const readings = window.DroidCaptions.readings(
    (text) =>
      fetch(url("/v1/readings"), { method: "POST", body: text, cache: "no-store" }).then((r) => (r.ok ? r.json() : null)),
    () => renderSubtitle(),
  );

  let subtitleTimer = 0;
  let subtitleText = ""; // the line drawn
  let subtitleLine = null; // and the readings it was drawn with
  function renderSubtitle() {
    clearTimeout(subtitleTimer);
    const view = captions.view();
    const line = view.text ? readings.get(view.text) : null;
    if (subtitleText !== view.text || subtitleLine !== line) {
      subtitleText = view.text;
      subtitleLine = line;
      window.DroidCaptions.renderLine(subtitle, view.text, line);
      if (view.text) fitSubtitle();
    }
    subtitle.classList.toggle("shown", !!view.text);
    if (view.next !== null) subtitleTimer = setTimeout(renderSubtitle, Math.max(0, view.next - performance.now()));
  }

  function iceGathered(pc, ms) {
    if (pc.iceGatheringState === "complete") return Promise.resolve();
    return new Promise((resolve) => {
      const done = () => {
        clearTimeout(timer);
        pc.removeEventListener("icegatheringstatechange", check);
        resolve();
      };
      const check = () => pc.iceGatheringState === "complete" && done();
      const timer = setTimeout(done, ms);
      pc.addEventListener("icegatheringstatechange", check);
    });
  }

  // The microphone, and the camera when the setting is on. A blocked camera
  // leaves the call voice only.
  async function openMedia(c) {
    const audio = { echoCancellation: true, noiseSuppression: true, autoGainControl: true };
    if (c.camera) {
      try {
        return await navigator.mediaDevices.getUserMedia({
          audio,
          video: { width: { ideal: FRAME_MAX_SIDE }, height: { ideal: 480 }, facingMode: "user" },
        });
      } catch (err) {
        if (err && err.name === "NotAllowedError" && !c.closed) showNotice("Camera blocked");
        c.camera = false;
      }
    }
    try {
      return await navigator.mediaDevices.getUserMedia({ audio });
    } catch (err) {
      // Say what happened: blocked, missing or busy (another app holds it).
      const name = err && err.name ? err.name : String(err);
      console.warn("droid: the microphone did not open:", name);
      const notice = window.DroidCaptions.micNotice(name);
      throw Object.assign(new Error(notice), { mic: notice.toLowerCase() });
    }
  }

  async function startCall(session) {
    const c = {
      session,
      closed: false,
      camera,
      stills: cameraStills,
      mic: null,
      video: null,
      canvas: null,
      lastFrame: -Infinity,
      frames: [], // the ids of the frames still in the conversation
      framing: false, // a frame is being encoded
      reply: null, // GPT-Live: the droid's current reply (this page's id)
      pc: null,
      channel: null,
      audio: null,
      raf: 0,
      up: false, // the WebRTC connection is up: the user can talk
      speaking: false,
      again: 0, // sends the speaking flag again while it is on
      since: 0,
      events: false, // the channel reports the droid's audio: it, not the level, sets the speaking flag
      hush: false, // cut off: the mouth stays closed until the next reply
      captioned: false, // the channel carries the droid's words
      slow: false, // the worker has not answered the call for SLOW_CALL_MS
      slowTimer: 0,
    };
    call = c;
    captions.reset();
    renderSubtitle();
    try {
      c.mic = await openMedia(c);
      // The worker ended the session while the user was asked for the mic.
      if (c.closed) return c.mic.getTracks().forEach((t) => t.stop());
      const cam = c.mic.getVideoTracks()[0];
      if (cam) {
        // Frames are drawn from this element when needed; it is never shown.
        c.video = document.createElement("video");
        c.video.muted = true;
        c.video.playsInline = true;
        c.video.srcObject = new MediaStream([cam]);
        c.video.play().catch(() => undefined);
      }
      const pc = new RTCPeerConnection();
      c.pc = pc;
      pc.ontrack = (e) => hear(c, e.streams[0] || new MediaStream([e.track]));
      pc.onconnectionstatechange = () => {
        if (pc.connectionState === "connected" && !c.closed && !c.up) {
          c.up = true;
          earcon("connect");
          renderStatus();
          post("/v1/call-up", "", "text/plain");
          sendCallText();
        }
        if (pc.connectionState === "failed" || pc.connectionState === "closed") {
          if (!c.closed && !c.up) fail("the call's connection failed", c.session, "CALL_FAILED");
          endCall(c, true);
        }
      };
      // Only the voice goes over WebRTC; the camera is sent as still frames.
      for (const track of c.mic.getAudioTracks()) pc.addTrack(track, c.mic);
      c.channel = pc.createDataChannel("oai-events");
      c.channel.onmessage = (e) => realtimeEvent(c, e.data);
      c.channel.onopen = () => sendCallText();
      // GPT-Live's rules, for the gestures and the camera, come with the
      // call's start (the worker's `thread/realtime/start`), not from here.
      await pc.setLocalDescription(await pc.createOffer());
      await iceGathered(pc, 2000);
      if (c.closed) return;
      c.slowTimer = setTimeout(() => {
        c.slow = !c.closed;
        renderStatus();
      }, SLOW_CALL_MS);
      const res = await fetch(url("/v1/call"), {
        method: "POST",
        headers: { "Content-Type": "application/sdp" },
        body: pc.localDescription.sdp,
        cache: "no-store",
      });
      const text = await res.text();
      clearTimeout(c.slowTimer);
      if (!res.ok) {
        const err = new Error(`call ${res.status}: ${text}`);
        err.why = text || `the droid answered ${res.status}`;
        throw err;
      }
      if (c.closed) return;
      await pc.setRemoteDescription({ type: "answer", sdp: text });
    } catch (err) {
      console.warn("droid: call failed:", err);
      if (!c.closed) {
        refused = session;
        fail(callFailure(err), session, callCode(err));
      }
      endCall(c, true);
    }
  }

  // Why a call did not start, in a few words.
  function callFailure(err) {
    if (err && err.why) return err.why;
    if (err && err.mic) return err.mic;
    if (err instanceof TypeError) return "the droid didn't answer";
    return err && err.message ? err.message : String(err);
  }

  // The code of why a call did not start (errors.js).
  function callCode(err) {
    if (err && err.why) return "CALL_FAILED";
    if (err && err.mic) return "MICROPHONE_UNAVAILABLE";
    if (err instanceof TypeError) return "DROID_UNREACHABLE";
    return "CALL_FAILED";
  }

  // Close a call. `report` tells the worker the call ended on our side
  // ("hang-up": the user pressed End call, so the session ends too); a call
  // the worker ended (idle, no session) is closed silently.
  function endCall(c, report) {
    if (!c || c.closed) return;
    c.closed = true;
    if (call === c) call = null;
    clearTimeout(c.slowTimer);
    cancelAnimationFrame(c.raf);
    clearInterval(c.again);
    try {
      c.mic?.getTracks().forEach((t) => t.stop());
      c.pc?.close();
      c.audio?.close();
    } catch {
      /* teardown is best effort */
    }
    if (c.video) c.video.srcObject = null;
    if (c.canvas) c.canvas.width = c.canvas.height = 0;
    c.video = c.canvas = null;
    voice.srcObject = null;
    setMouth(undefined, 0);
    captions.ended();
    renderSubtitle();
    renderCaption();
    renderStatus();
    if (report) post("/v1/ended", report === "hang-up" ? report : "", "text/plain");
  }

  // Whether the droid is audible, to the worker (its "speaking" state).
  // While it is, the flag is sent again every SPEAKING_AGAIN_MS: the worker
  // gives up on a voice it has had no news of for two minutes (a page that
  // went away), and a long reply is still news.
  function setSpeaking(c, on) {
    if (c.speaking === on) return;
    c.speaking = on;
    c.since = 0;
    clearInterval(c.again);
    if (on) duckChime();
    if (on) c.again = setInterval(() => postSpeaking(true), SPEAKING_AGAIN_MS);
    postSpeaking(on);
    // A text waiting for the droid to finish its reply goes now.
    if (!on) sendCallText();
  }

  // The speaking flag goes to the worker one post at a time, in order. Each
  // post has its own connection, so two sent at once (a reply of one word:
  // on, then off a millisecond later) could reach the worker the other way
  // round, and it would think the droid still talks until the flag went
  // stale. A flag set while a post is out is sent once it is answered; only
  // the last such flag matters.
  let speakingOut = false;
  let speakingNext = null;
  function postSpeaking(on) {
    if (speakingOut) {
      speakingNext = on;
      return;
    }
    speakingOut = true;
    post("/v1/speaking", on ? "1" : "0", "text/plain").then(() => {
      speakingOut = false;
      const next = speakingNext;
      speakingNext = null;
      if (next !== null) postSpeaking(next);
    });
  }

  // The server cut the droid off because the user talked over it (it
  // cancels the reply and clears its audio itself; no `response.cancel`
  // from here). The mouth closes, the cut reply's later lines never show,
  // and the worker hears the voice stop.
  function bargeIn(c, id) {
    captions.cut(id);
    // Until the next reply starts (only known when the channel reports the
    // droid's audio; otherwise the level closes the mouth as the voice stops).
    c.hush = c.events;
    setMouth("closed", 0);
    setSpeaking(c, false);
  }

  // One server event from the `oai-events` channel. Both the current and the
  // older (`response.audio_transcript.*`) names of the transcript events.
  function realtimeEvent(c, data) {
    if (c.closed || typeof data !== "string") return;
    let e;
    try {
      e = JSON.parse(data);
    } catch {
      return;
    }
    switch (e && e.type) {
      case "response.output_audio_transcript.delta":
      case "response.audio_transcript.delta":
        c.captioned = true;
        captions.delta(e.response_id || e.item_id, e.delta);
        break;
      case "response.output_audio_transcript.done":
      case "response.audio_transcript.done":
        c.captioned = true;
        captions.done(e.response_id || e.item_id, e.transcript);
        break;
      case "output_audio_buffer.started":
        c.events = true;
        c.hush = false;
        captions.started(e.response_id);
        setSpeaking(c, true);
        break;
      case "output_audio_buffer.stopped":
        c.events = true;
        captions.stopped(e.response_id);
        setSpeaking(c, false);
        break;
      // The server cut the reply off: it cleared the droid's audio, or
      // cancelled the response. Either may come; the second does nothing.
      case "output_audio_buffer.cleared":
        c.events = true;
        bargeIn(c, e.response_id);
        break;
      case "response.done":
        if (e.response && e.response.status === "cancelled") bargeIn(c, e.response.id);
        break;
      // The user started speaking. That alone cuts nothing: the server may
      // not cancel (a cough, `interrupt_response` off), and then the droid
      // talks on. Only with no audio events on the channel does the voice
      // level stand in for them.
      case "input_audio_buffer.speech_started":
        if (!c.events && c.speaking) bargeIn(c);
        sendFrame(c);
        break;
      // GPT-Live (`voice = "live"`, realtime v3): the droid's words arrive
      // as they are said, each piece its own item, and turns, not audio
      // buffers, mark who talks. A reply runs from its first piece (which
      // comes before its `turn.created`) to the assistant's `turn.done`,
      // which also ends a reply the user cut off: its words stop with its
      // voice. GPT-Live sends no barge-in event and takes no images.
      case "output_transcript.added":
        c.events = true;
        c.captioned = true;
        if (!c.reply) c.reply = `live_${++replyCount}`;
        captions.spoken(c.reply, e.item && e.item.text);
        setSpeaking(c, true);
        break;
      case "turn.done":
        if (e.turn && e.turn.role === "assistant" && c.reply) {
          captions.done(c.reply, e.turn.transcript);
          c.reply = null;
          setSpeaking(c, false);
        }
        break;
      default:
        return;
    }
    renderSubtitle();
    renderCaption();
  }

  // Shows the model what the camera sees now, as a user image item labelled
  // as context (as Echo does). At most one every FRAME_EVERY_MS; only the
  // newest KEEP_FRAMES stay in the conversation, because the model reads
  // (and bills) every image in it again at each reply. The frame is sent,
  // never kept here. One message must fit the data channel's largest
  // (`maxMessageSize`, 64 KiB when the answer names none), so a frame that
  // does not steps its quality down, then its size. The JPEG is encoded off
  // the page's thread (`toBlob`), so the call's events (a barge-in) are not
  // held up while it is made.
  async function sendFrame(c) {
    const v = c.video;
    if (!c.stills || c.framing || !v || !v.videoWidth || !c.channel || c.channel.readyState !== "open") return;
    const now = performance.now();
    if (now - c.lastFrame < FRAME_EVERY_MS) return;
    c.lastFrame = now;
    c.framing = true;
    try {
      const largest = c.pc && c.pc.sctp && c.pc.sctp.maxMessageSize;
      const limit = Number.isFinite(largest) && largest > 0 ? largest : DEFAULT_MESSAGE_MAX;
      const id = `droid_cam_${++frameCount}`;
      // The message less its image: the envelope and the data URL's prefix.
      const envelope = frameItem(id, "").length + JPEG_URL.length;
      c.canvas = c.canvas || document.createElement("canvas");
      // Start from the size that fitted last time: the camera's picture
      // changes little, and each try is an encode. Bytes, as the channel
      // counts them (the JSON is ASCII; base64 is 4/3).
      const fit = await encode(c, c.canvas, c.frameSide || FRAME_MAX_SIDE, (blob, side) => {
        const fits = envelope + 4 * Math.ceil(blob.size / 3) <= limit;
        if (fits) c.frameSide = side;
        return fits;
      });
      if (c.closed) return;
      if (!fit) {
        console.warn("droid: no camera frame fits the data channel");
        return;
      }
      const message = frameItem(id, await dataUrl(fit));
      if (c.closed || c.channel.readyState !== "open") return;
      c.channel.send(message);
      c.frames.push(id);
      while (c.frames.length > KEEP_FRAMES) {
        c.channel.send(JSON.stringify({ type: "conversation.item.delete", item_id: c.frames.shift() }));
      }
    } catch (err) {
      console.warn("droid: no camera frame:", err);
    } finally {
      c.framing = false;
    }
  }

  // The call's camera picture as a JPEG that `fits`: from `start` pixels on
  // its long side, each quality in turn, then smaller. Null when none fits
  // or the call closed.
  async function encode(c, canvas, start, fits) {
    const v = c.video;
    let side = Math.min(start, Math.max(v.videoWidth, v.videoHeight));
    while (side >= FRAME_MIN_SIDE) {
      if (c.closed || !c.video) return null;
      const scale = side / Math.max(v.videoWidth, v.videoHeight);
      canvas.width = Math.max(1, Math.round(v.videoWidth * scale));
      canvas.height = Math.max(1, Math.round(v.videoHeight * scale));
      canvas.getContext("2d").drawImage(v, 0, 0, canvas.width, canvas.height);
      for (const quality of FRAME_QUALITIES) {
        const blob = await jpeg(canvas, quality);
        if (c.closed) return null;
        if (blob && fits(blob, side)) return blob;
      }
      side = Math.floor(side * 0.75);
    }
    return null;
  }

  // Waits until the camera has shown a frame, for at most `ms`.
  function videoReady(v, ms) {
    if (v.videoWidth) return Promise.resolve();
    return new Promise((resolve) => {
      const done = () => {
        clearTimeout(timer);
        v.removeEventListener("loadeddata", done);
        v.removeEventListener("resize", done);
        resolve();
      };
      const timer = setTimeout(done, ms);
      v.addEventListener("loadeddata", done);
      v.addEventListener("resize", done);
    });
  }

  // The `camera` tool's request `id` (a `look` event): what the call's camera
  // sees now, as a JPEG within the worker's cap, or "none" when no camera is
  // open (no call, the setting off, or the camera blocked or missing). The
  // picture is sent and dropped, never kept or logged.
  async function look(id) {
    if (!Number.isSafeInteger(id) || id < 0) return;
    const c = call;
    let picture = null;
    if (c && !c.closed && c.video) {
      const canvas = document.createElement("canvas");
      try {
        await videoReady(c.video, LOOK_WAIT_MS);
        if (!c.closed && c.video && c.video.videoWidth) {
          picture = await encode(c, canvas, FRAME_MAX_SIDE, (blob) => blob.size <= PICTURE_MAX);
        }
      } catch (err) {
        console.warn("droid: no camera picture:", err);
      } finally {
        canvas.width = canvas.height = 0;
      }
    }
    if (picture) post(`/v1/look/${id}`, picture, "image/jpeg");
    else post(`/v1/look/${id}/none`);
  }

  const JPEG_URL = "data:image/jpeg;base64,";

  function jpeg(canvas, quality) {
    return new Promise((resolve) => canvas.toBlob(resolve, "image/jpeg", quality));
  }

  function dataUrl(blob) {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result));
      reader.onerror = () => reject(reader.error);
      reader.readAsDataURL(blob);
    });
  }

  // The user item that shows the model one frame.
  function frameItem(id, image) {
    return JSON.stringify({
      type: "conversation.item.create",
      item: {
        id,
        type: "message",
        role: "user",
        content: [
          { type: "input_text", text: FRAME_LABEL },
          { type: "input_image", image_url: image },
        ],
      },
    });
  }

  // Play the droid's voice and drive the mouth and the speaking flag from it.
  function hear(c, stream) {
    if (c.closed || c.audio) return;
    voice.srcObject = stream;
    voice.play().catch(() => undefined);
    try {
      const Ctx = window.AudioContext || window.webkitAudioContext;
      const audio = new Ctx();
      c.audio = audio;
      audio.resume().catch(() => undefined);
      const analyser = audio.createAnalyser();
      analyser.fftSize = 1024;
      // Not connected to the destination: the <audio> element plays it.
      audio.createMediaStreamSource(stream).connect(analyser);
      const data = new Float32Array(analyser.fftSize);
      let smooth = 0;
      let quietSince = -Infinity; // the voice has been inaudible since then
      const frame = (now) => {
        if (c.closed) return;
        c.raf = requestAnimationFrame(frame);
        analyser.getFloatTimeDomainData(data);
        let sum = 0;
        for (let i = 0; i < data.length; i++) sum += data[i] * data[i];
        const rms = Math.sqrt(sum / data.length);
        // Fast attack, slower release, so the mouth does not flutter.
        smooth = rms > smooth ? rms : smooth * 0.8 + rms * 0.2;
        const next = c.hush || smooth < HALF_AT ? "closed" : smooth < OPEN_AT ? "half" : "open";
        setMouth(next, c.hush ? 0 : Math.min(1, smooth / (OPEN_AT * 2)));
        speaking(c, rms >= SPEAK_AT, now);
        // The voice audible after a pause: on GPT-Live, whose words run
        // ahead of its voice, a sentence or clause is heard from now.
        if (rms < SPEAK_AT) {
          if (quietSince === null) quietSince = now;
        } else {
          if (quietSince !== null && now - quietSince >= VOICE_PAUSE_MS) {
            captions.audible();
            renderSubtitle();
          }
          quietSince = null;
        }
      };
      c.raf = requestAnimationFrame(frame);
    } catch (err) {
      console.warn("droid: no voice analyser:", err);
    }
  }

  // Hysteresis: on after SPEAK_ON_MS above the threshold, off after
  // SPEAK_OFF_MS below it. Only while the channel has not reported the
  // droid's audio itself (`output_audio_buffer.*`), which is exact.
  function speaking(c, loud, now) {
    if (c.events) return;
    if (loud === c.speaking) {
      c.since = 0;
      return;
    }
    if (!c.since) c.since = now;
    if (now - c.since < (loud ? SPEAK_ON_MS : SPEAK_OFF_MS)) return;
    setSpeaking(c, loud);
  }

  // ---- Other agents' sessions ------------------------------------------------

  // The reply to a session another agent started with no voice (`voice =
  // "off"; "your code just finished"): bring the window forward (the native
  // window listens for "show"; a browser tab has no window.ipc) to show it.
  // With a voice, the call says the reply.
  let said = 0; // the last reply shown, by id
  function say(s) {
    if (!s || typeof s.id !== "number" || s.id <= said) return;
    said = s.id;
    try {
      window.ipc?.postMessage("show");
    } catch {
      /* no native window */
    }
  }

  // Another agent started a session: the sound a click on Talk makes.
  let woken = 0;
  function woke(n) {
    if (typeof n !== "number" || n <= woken) return;
    woken = n;
    earcon("wake");
  }

  // Another agent's text for a Realtime API call (`voice = "realtime"`): once
  // the session's call is up and the droid is not speaking, it goes on the
  // call's `oai-events` channel as the user's item, then `response.create`
  // (Codex's appendText asks for no reply), and the voice answers it. The
  // worker hears it was sent (`/v1/call-text`) and stops sending it.
  let callTextSent = 0; // the last text sent, by id
  let callText = null; // {id, text, session}: waiting for the call
  function setCallText(t, session) {
    callText =
      t && typeof t.id === "number" && t.id > callTextSent && session ? { id: t.id, text: String(t.text || ""), session } : null;
    sendCallText();
  }

  function sendCallText() {
    const c = call;
    const t = callText;
    if (!t || !c || c.closed || !c.up || c.speaking || c.session !== t.session) return;
    if (!c.channel || c.channel.readyState !== "open") return;
    callText = null;
    callTextSent = t.id;
    try {
      c.channel.send(
        JSON.stringify({
          type: "conversation.item.create",
          item: { type: "message", role: "user", content: [{ type: "input_text", text: t.text }] },
        }),
      );
      c.channel.send(JSON.stringify({ type: "response.create" }));
    } catch (err) {
      console.warn("droid: the text did not go into the call:", err);
      return;
    }
    post("/v1/call-text", String(t.id), "text/plain");
  }

  // ---- Coming forward ---------------------------------------------------------

  // `show-avatar` (the tray's click): a new number each time; the native
  // window listens for "show" and comes forward, even if minimized.
  let shown = 0;
  function show(n) {
    if (typeof n !== "number" || n <= shown) return;
    shown = n;
    try {
      window.ipc?.postMessage("show");
    } catch {
      /* no native window */
    }
  }

  // ---- Sounds ------------------------------------------------------------------

  // Echo's earcons, made here with Web Audio (no audio files), as quiet as
  // Echo's (a peak of 983/32767, about -30 dBFS): a rising two-tone (750
  // then 1000 Hz, 80 ms each) as a click wakes the droid, Echo's D major
  // chime as the call connects, the two-tone falling as the call ends, and
  // lower when it fails. The chime fades out at once when the droid starts
  // speaking. They play on this computer only, never into the call. Each
  // is announced as a `droid-earcon` event (`detail.kind`, and `played`:
  // false with the `sounds` setting off), for tests.
  const EARCON_PEAK = 983 / 32767;
  const EARCON_TONE_S = 0.08;
  const EARCON_FADE_S = 0.01;
  const EARCON_TONES = { wake: [750, 1000], end: [1000, 750], fail: [500, 375] };
  // Echo's connect chime: 20 ms frames, and the MIDI notes they play.
  const CHIME = [
    [9, [62]],
    [6, [69]],
    [12, [66, 74]],
    [8, [73]],
    [13, [69, 78]],
    [46, [62, 69, 74, 78]],
  ];
  let sounds = true; // the `sounds` setting, from the worker's frame
  let earcons = null; // {ctx, buffers, rest}
  let chimePlaying = null; // {gain, source}: faded out when the droid speaks

  // Two tones, each with 10 ms raised-cosine fades.
  function tonesBuffer(ctx, freqs) {
    const rate = ctx.sampleRate;
    const tone = Math.round(rate * EARCON_TONE_S);
    const fade = Math.round(rate * EARCON_FADE_S);
    const buffer = ctx.createBuffer(1, tone * freqs.length, rate);
    const data = buffer.getChannelData(0);
    freqs.forEach((hz, k) => {
      for (let i = 0; i < tone; i++) {
        const edge = Math.min(i, tone - 1 - i, fade);
        const env = (1 - Math.cos((Math.PI * edge) / fade)) / 2;
        data[k * tone + i] = EARCON_PEAK * env * Math.sin((2 * Math.PI * hz * i) / rate);
      }
    });
    return buffer;
  }

  // Each step's notes share the peak; 0.88 sin(p) - 0.12 sin(3p) each, with
  // a 10 ms attack and a 50 ms release.
  function chimeBuffer(ctx) {
    const rate = ctx.sampleRate;
    const frame = rate * 0.02;
    const total = CHIME.reduce((n, [frames]) => n + Math.round(frames * frame), 0);
    const buffer = ctx.createBuffer(1, total, rate);
    const data = buffer.getChannelData(0);
    const attack = rate * 0.01;
    const release = rate * 0.05;
    let at = 0;
    for (const [frames, notes] of CHIME) {
      const length = Math.round(frames * frame);
      const hz = notes.map((n) => 440 * Math.pow(2, (n - 69) / 12));
      const gain = EARCON_PEAK / notes.length;
      for (let i = 0; i < length; i++) {
        const edge = Math.min(Math.min(i, attack) / attack, Math.min(length - 1 - i, release) / release);
        const env = (1 - Math.cos(Math.PI * edge)) / 2;
        const t = (2 * Math.PI * i) / rate;
        let sum = 0;
        for (const f of hz) sum += 0.88 * Math.sin(t * f) - 0.12 * Math.sin(3 * t * f);
        data[at + i] = gain * env * sum;
      }
      at += length;
    }
    return buffer;
  }

  function earcon(kind) {
    window.dispatchEvent(new CustomEvent("droid-earcon", { detail: { kind, played: sounds } }));
    if (!sounds) return;
    try {
      if (!earcons) {
        const Ctx = window.AudioContext || window.webkitAudioContext;
        earcons = { ctx: new Ctx(), buffers: {}, rest: 0 };
      }
      const { ctx, buffers } = earcons;
      ctx.resume().catch(() => undefined);
      if (!buffers[kind]) buffers[kind] = kind === "connect" ? chimeBuffer(ctx) : tonesBuffer(ctx, EARCON_TONES[kind]);
      const source = ctx.createBufferSource();
      source.buffer = buffers[kind];
      const gain = ctx.createGain();
      source.connect(gain).connect(ctx.destination);
      source.start();
      if (kind === "connect") chimePlaying = { gain, source };
      source.onended = () => {
        if (chimePlaying && chimePlaying.source === source) chimePlaying = null;
      };
      // Quiet between sounds: the audio device is let go.
      clearTimeout(earcons.rest);
      earcons.rest = setTimeout(() => ctx.suspend().catch(() => undefined), source.buffer.duration * 1000 + 1000);
    } catch (err) {
      console.warn("droid: no sound:", err);
    }
  }

  // The droid's first words do not wait for the chime: it fades out.
  function duckChime() {
    if (!chimePlaying || !earcons) return;
    const { gain, source } = chimePlaying;
    chimePlaying = null;
    const now = earcons.ctx.currentTime;
    try {
      gain.gain.setTargetAtTime(0, now, 0.03);
      source.stop(now + 0.2);
    } catch {
      /* already stopped */
    }
  }

  // ---- Events from the worker ----------------------------------------------

  function apply(frame) {
    show(frame.show);
    say(frame.say);
    woke(frame.wake);
    camera = frame.camera === true;
    cameraStills = camera && frame.camera_stills === true;
    setState(frame.state);
    caption = typeof frame.caption === "string" && frame.caption ? frame.caption : null;
    captionSpoken = frame.caption_spoken === true;
    reason = typeof frame.reason === "string" && frame.reason ? frame.reason : null;
    // Out of the error state, a dismissed error may show again next time.
    if (state !== "error") dismissed = null;
    renderCaption();
    renderLogin(frame.login);
    sounds = frame.sounds !== false;
    const session = frame.session || null;
    // The session a click was waiting for when the user hung up: end it too.
    if (session && session !== current && hangUpPending) {
      stopHangUpPending();
      hungUp = session;
      post("/v1/ended", "hang-up", "text/plain");
    }
    // The worker ended the session (or moved to another): close quietly.
    if (call && (frame.state === "idle" || !session || session !== call.session)) endCall(call, false);
    // A session that ended: briefly say so, unless it failed (the error
    // card says why).
    if (current && current !== session && !(problem && problem.session === current)) {
      // The user's End call already sounded.
      if (current !== hungUp) earcon("end");
      holdStatus("Call ended", "ended", current, ENDED_MS);
    }
    if (session) stopConnecting();
    // A new session: the last failure is over.
    if (session && problem && problem.session !== session) problem = null;
    current = session;
    voiceOn = frame.voice === true;
    starting = frame.starting === true;
    if (!session) refused = hungUp = null;
    maybeCall();
    setCallText(frame.call_text, session);
    renderProblem();
    renderStatus();
  }

  // A call for the session, when it listens and has none (and its last
  // call did not fail; a click lets it try again).
  function maybeCall() {
    if (voiceOn && state === "listening" && current && !call && refused !== current && hungUp !== current) startCall(current);
  }

  let backoff = 1000;
  function listen() {
    const events = new EventSource(url("/v1/events"));
    events.onopen = () => {
      backoff = 1000;
    };
    events.onmessage = (e) => {
      try {
        apply(JSON.parse(e.data));
      } catch (err) {
        console.warn("droid: bad frame:", err);
      }
    };
    events.addEventListener("gesture", (e) => {
      try {
        const g = JSON.parse(e.data);
        gesture(g.name, g.ms);
      } catch (err) {
        console.warn("droid: bad gesture:", err);
      }
    });
    events.addEventListener("look", (e) => {
      try {
        look(JSON.parse(e.data).id);
      } catch (err) {
        console.warn("droid: bad look request:", err);
      }
    });
    // EventSource retries network errors itself; a refused stream is closed
    // for good, so reopen it with a backoff.
    events.onerror = () => {
      if (events.readyState !== EventSource.CLOSED) return;
      setTimeout(listen, backoff);
      backoff = Math.min(backoff * 2, 30000);
    };
  }

  // Memory: the window (portos-avatar) gets the page's JavaScript heap and
  // element count every 30 seconds, logs them, and trims or reloads the
  // page when it grows too large or reloads it when the reports stop
  // (portos_agent::memory). Trimming mounts the character again, which
  // drops its canvases, buffers and GPU context; never during a call.
  // `body[data-trims]` counts trims (for tests).
  const MEMORY_MS = 30000;
  function reportMemory() {
    const heap = performance.memory ? performance.memory.usedJSHeapSize : undefined;
    const nodes = document.getElementsByTagName("*").length;
    window.ipc?.postMessage("memory:" + JSON.stringify({ heap, nodes, call: !!call }));
  }
  window.addEventListener("portos-trim", () => {
    if (call || mounting || !character) return;
    document.body.dataset.trims = String(Number(document.body.dataset.trims || 0) + 1);
    showEyes();
    mountCharacter();
  });
  setTimeout(reportMemory, 5000);
  setInterval(reportMemory, MEMORY_MS);

  setState("idle");
  mountCharacter();
  listen();
})();
