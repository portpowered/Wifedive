// The Wifedive steps of the setup page (Wifedive CX §3.1): with a wifedive
// instance, the camera step gives way to the microphone and speaker (step 4),
// your screen (step 5) and usage statistics (step 6). With a grant, the
// droid opens asleep for practice (step 7). setup.js drives the steps through
// window.PortosOobe; the tray's state for them is `wifedive` (null: no
// wifedive) with `save` and `wifediveError`.
//
// The microphone is tested here, in the page: the picker lists the
// microphones, the meter shows the live level, and Play a test sound plays a
// short tone and listens for it (the echo check). The tray only stores the
// microphone picked (`microphone`), the display granted (`grant-display`,
// after the required tick) and the statistics choice (`analytics`). Each
// Wifedive step left forward is a `setup-step` for usage statistics
// (`wd_setup_step`: its CX number, `done` or `failed` with the card's code).
(() => {
  "use strict";
  const $ = (id) => document.getElementById(id);
  const STEPS = ["view-mic", "view-screen", "view-stats"];
  // Each step's number in the CX (§3.1), as usage statistics name it.
  const NUMBER = { "view-mic": 4, "view-screen": 5, "view-stats": 6, "view-done": 7 };
  // A default or communications pseudo-device is Windows' own choice.
  const PSEUDO = ["default", "communications"];
  const METER_MS = 100;
  // The echo check: the quiet level first, then the level while the tone plays.
  const QUIET_MS = 600;
  const TONE_MS = 1200;
  const TONE_HZ = 880;
  const TONE_GAIN = 0.3;
  // Heard: the tone's level is this many times the quiet one, and at least FLOOR.
  const LEAK_RATIO = 3;
  const LEAK_FLOOR = 0.02;
  const LEAK =
    "Your speakers are leaking into your microphone. Use headphones, or your agent may interrupt itself.";
  const CLEAR = "No echo heard: your microphone and speaker are ready.";

  let wifedive; // undefined until the current window receives its first snapshot; null means no instance
  let send = () => {};
  let render = () => {};
  let next = () => {}; // to the next step
  let audio = null; // {stream, ctx, analyser, timer}
  let level = 0;
  let testing = false;
  let opening = false; // a getUserMedia is on its way
  // Changes are saved one at a time, each with its own id, which the tray's answer carries back:
  // only the answer to the save in flight counts, so a stale answer, or an earlier change's (a
  // microphone picked, which restarts the instance), can neither advance a later step nor clear it.
  // This window's own: a window opened again starts its ids anew, and must not take an answer
  // meant for the one before it (the tray also drops those).
  const WINDOW = `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 8)}`;
  let saves = 0; // the last save number given
  let saving = null; // the save in flight: {id, view, advance}
  const queued = []; // changes waiting for it: {view, msg, advance}
  let baseline;
  let poll;
  let attempted = false;
  let misses = 0;
  let showing = null; // the step shown last
  let skipCodex = false;
  let standaloneVoice = false; // No Codex, camera, or Skydive display grant.
  let showedCodex = false;
  const counted = new Set(); // the steps already sent as `setup-step` (the tray also records each once per computer)

  // ---- Microphone (step 4) ------------------------------------------------

  function rms(analyser) {
    const data = new Float32Array(analyser.fftSize);
    analyser.getFloatTimeDomainData(data);
    let sum = 0;
    for (const v of data) sum += v * v;
    return Math.sqrt(sum / data.length);
  }

  function stop() {
    if (!audio) return;
    clearInterval(audio.timer);
    audio.stream.getTracks().forEach((t) => t.stop());
    audio.ctx.close();
    audio = null;
  }

  // What failed, for the card's Details: the step, and the error's name, constraint and message.
  function why(step, e) {
    const said = [e?.constraint && `constraint ${e.constraint}`, e?.message].filter(Boolean).join(", ");
    return `${step} failed with ${e?.name || String(e)}${said ? ` (${said})` : ""}`;
  }

  // What the failure at `step` means, in words the error card knows, then why.
  function micMessage(step, e) {
    const reason = why(step, e);
    if (e?.name === "NotAllowedError") return `Access to the microphone is blocked in Windows privacy settings: ${reason}.`;
    if (e?.name === "NotFoundError") return `There's no microphone connected: ${reason}.`;
    if (e?.name === "NotReadableError") return `The microphone is in use by another app: ${reason}.`;
    return `The microphone didn't open: ${reason}.`;
  }

  // The microphone listed as `label`. None for the Windows default (""), and none without a
  // label and an id: until the microphone's permission is granted, Chromium lists one microphone
  // with neither, and an exact empty id matches no microphone (an OverconstrainedError that never
  // asks for the permission, so the labels never show).
  const listed = (mics, label) => (label ? mics.find((m) => m.label === label && m.deviceId) : undefined);

  const ask = (device) => navigator.mediaDevices.getUserMedia({ audio: device ? { deviceId: { exact: device.deviceId } } : true });

  async function listMics() {
    const pick = $("mic-pick");
    const all = await navigator.mediaDevices.enumerateDevices();
    const mics = all.filter((d) => d.kind === "audioinput" && !PSEUDO.includes(d.deviceId));
    const chosen = wifedive?.microphone || "";
    pick.replaceChildren(new Option("Windows default microphone", ""));
    for (const m of mics) if (m.label) pick.append(new Option(m.label, m.label));
    if (chosen && ![...pick.options].some((o) => o.value === chosen)) pick.append(new Option(`${chosen} (not connected)`, chosen));
    pick.value = chosen;
    return mics;
  }

  async function openMic() {
    if (opening) return;
    opening = true;
    stop();
    let step = "enumerateDevices";
    let stream = null;
    try {
      const mics = await listMics();
      step = "getUserMedia";
      stream = await ask(listed(mics, $("mic-pick").value));
      if (!mics.some((m) => m.label)) {
        // Labels show once access is granted: list them, then open the microphone picked if the
        // Windows default stood in for it.
        step = "enumerateDevices";
        const device = listed(await listMics(), $("mic-pick").value);
        if (device && stream.getAudioTracks()[0]?.label !== device.label) {
          stream.getTracks().forEach((t) => t.stop());
          stream = null;
          step = "getUserMedia";
          stream = await ask(device);
        }
      }
      step = "AudioContext";
      const ctx = new AudioContext();
      const analyser = ctx.createAnalyser();
      analyser.fftSize = 2048;
      ctx.createMediaStreamSource(stream).connect(analyser);
      const timer = setInterval(() => {
        level = rms(analyser);
        const pct = Math.min(100, Math.round(level * 400));
        $("mic-level").style.width = `${pct}%`;
        $("mic-meter").setAttribute("aria-valuenow", String(pct));
      }, METER_MS);
      audio = { stream, ctx, analyser, timer };
      window.PortosErrors.hide($("mic-error"));
      $("mic-test").disabled = false;
    } catch (e) {
      // Opened, then the page's audio failed: let the microphone go.
      if (stream && !audio) stream.getTracks().forEach((t) => t.stop());
      $("mic-test").disabled = true;
      window.PortosErrors.show($("mic-error"), { code: "MICROPHONE_UNAVAILABLE", message: micMessage(step, e) });
    } finally {
      opening = false;
    }
  }

  const wait = (ms) => new Promise((done) => setTimeout(done, ms));

  // Average level over `ms`.
  async function listen(ms) {
    let sum = 0;
    let n = 0;
    const end = performance.now() + ms;
    while (performance.now() < end) {
      sum += rms(audio.analyser);
      n += 1;
      await wait(METER_MS / 2);
    }
    return n ? sum / n : 0;
  }

  // Play a test sound: the quiet level, then a short tone through the
  // speaker; heard well above the quiet level, the speakers leak (CX A3).
  async function testSound() {
    if (!audio || testing) return;
    testing = true;
    $("mic-test").disabled = true;
    $("mic-echo").textContent = "Listening...";
    const quiet = await listen(QUIET_MS);
    const tone = audio.ctx.createOscillator();
    const gain = audio.ctx.createGain();
    tone.frequency.value = TONE_HZ;
    gain.gain.value = TONE_GAIN;
    tone.connect(gain).connect(audio.ctx.destination);
    tone.start();
    const heard = await listen(TONE_MS);
    tone.stop();
    const leak = heard > Math.max(quiet * LEAK_RATIO, LEAK_FLOOR);
    document.body.dataset.echo = leak ? "leak" : "clear";
    $("mic-echo").textContent = leak ? LEAK : CLEAR;
    $("mic-test").disabled = false;
    testing = false;
  }

  // ---- Your screen (step 5) -------------------------------------------------

  // The displays the tray listed, or the primary one alone when it could not.
  function displays() {
    const listed = wifedive?.displays || [];
    if (listed.length) return listed;
    const r = window.devicePixelRatio || 1;
    return [{ id: "", primary: true, available: true, width: Math.round(screen.width * r), height: Math.round(screen.height * r) }];
  }

  const grantOf = (d) => (d.primary ? "primary" : `monitor:${d.id}`);

  function paintDisplays() {
    const box = $("displays");
    const list = displays();
    const granted = wifedive?.display;
    const keep = box.querySelector("input:checked")?.value;
    box.replaceChildren();
    list.forEach((d, i) => {
      const value = grantOf(d);
      const item = document.createElement("label");
      item.className = "display";
      const radio = document.createElement("input");
      radio.type = "radio";
      radio.name = "display";
      radio.value = value;
      radio.disabled = !d.available;
      radio.checked = d.available && (keep ? keep === value : granted && granted !== "off" ? granted === value : d.primary);
      const thumb = document.createElement("span");
      thumb.className = "thumb";
      thumb.style.aspectRatio = `${d.width || 16} / ${d.height || 9}`;
      thumb.textContent = String(i + 1);
      const name = document.createElement("span");
      const what = [d.primary ? "Primary display" : `Display ${i + 1}`, `${d.width} × ${d.height}`];
      if (!d.available) what.push("not in this version");
      name.textContent = what.join(" · ");
      item.append(radio, thumb, name);
      box.append(item);
    });
  }

  // ---- Usage statistics (step 6) --------------------------------------------

  function paintStats() {
    const a = wifedive?.analytics;
    if (!a) return;
    $("stats-status").textContent = a.offBy
      ? `${a.offBy} is set on this computer, so nothing is sent whatever you choose.`
      : a.analytics
        ? "Usage statistics are on."
        : "Usage statistics are off.";
  }

  // ---- Practice (step 7) ---------------------------------------------------

  function checkCall() {
    if (showing === "view-done" && !counted.has(showing)) change(showing, { cmd: "practice-status" }, null);
  }

  function practice(status, error) {
    if (showing !== "view-done" || counted.has(showing)) return;
    const result = $("practice-result");
    if (!status) {
      // A settings change can briefly restart the worker. Give it time to
      // come back, then let the person retry instead of polling forever.
      if (++misses >= 3) {
        result.textContent = "";
        window.PortosErrors.show($("practice-error"), { code: error?.reason, message: error?.message });
        return;
      }
      result.textContent = "Checking call status…";
    } else {
      misses = 0;
      if (!baseline) {
        baseline = status;
        // Take the baseline before inviting the person to start a call.
        $("try-it").hidden = false;
        send({ cmd: "open-droid" });
      }
      // Ignore ink retained from before the page opened. A change in the
      // worker's total catches a short call even between consecutive polls.
      const running = status.callState !== "idle";
      // A worker restart resets both counters. Start watching that worker afresh.
      if (status.callsStarted < baseline.callsStarted) {
        baseline = status;
        attempted = false;
      }
      const later = status.callsStarted > baseline.callsStarted;
      attempted ||= running || later;
      if (attempted && status.inkDrawn > (later ? 0 : baseline.inkDrawn)) {
        $("h-done").textContent = "Done!";
        $("try-it").hidden = true;
        $("practice-end").hidden = !running;
        result.textContent = "Ink drawn. Practice complete.";
        counted.add(showing);
        send({ cmd: "setup-step", step: NUMBER[showing], outcome: "done" });
        return;
      }
      result.textContent = running ? "Waiting for ink…" : attempted ? "Didn't see any ink. Try again?" : "";
    }
    poll = setTimeout(checkCall, 500);
  }

  function finish() {
    const granted = !!wifedive.display && wifedive.display !== "off";
    $("screen-later").hidden = granted;
    $("try-it").hidden = true;
    $("h-done").textContent = granted ? "Try it" : "Done!";
    $("practice-result").hidden = !granted;
    $("practice-end").hidden = true;
    window.PortosErrors.hide($("practice-error"));
    if (!granted) return;
    baseline = undefined;
    attempted = false;
    misses = 0;
    $("practice-result").textContent = "Checking call status…";
    checkCall();
  }

  // ---- Usage statistics of the steps ------------------------------------------

  // `from` was left for `to`: forward only, each step once.
  function stepLeft(from, to) {
    const order = [...STEPS, "view-done"];
    if (!wifedive || !NUMBER[from] || counted.has(from) || order.indexOf(to) <= order.indexOf(from)) return;
    counted.add(from);
    const failed = from === "view-mic" && !$("mic-error").hidden;
    const msg = { cmd: "setup-step", step: NUMBER[from], outcome: failed ? "failed" : "done" };
    if (failed) msg.error_code = "MICROPHONE_UNAVAILABLE";
    send(msg);
  }

  // ---- To setup.js --------------------------------------------------------------

  // Takes the tray's state; returns what to do once setup.js has its steps
  // again (go on, after a change saved), or null.
  let revision = 0;
  function update(state) {
    if ("wifediveRefreshError" in state) {
      $("wifedive-refresh-error").hidden = false;
      return null;
    }
    // A save reply must match both this page's generation and the save in flight. Check
    // the composite id before changing the model or painting any part of the reply.
    const reply = "wifediveError" in state || "save" in state;
    if (reply && (!saving || state.save !== saving.id)) return null;
    if (typeof state.skipCodex === "boolean") skipCodex = state.skipCodex;
    if (typeof state.standaloneVoice === "boolean") {
      standaloneVoice = state.standaloneVoice;
      $("voice-ready").hidden = !standaloneVoice;
    }
    const incoming = state.wifediveRevision ?? 0;
    if ("wifedive" in state && incoming >= revision && (wifedive !== undefined || !reply)) {
      revision = incoming;
      wifedive = state.wifedive;
      document.body.classList.toggle("wifedive", !!wifedive);
      $("wifedive-refresh-error").hidden = true;
      if (wifedive) {
        paintDisplays();
        paintStats();
      }
    }
    if (!reply) return null;
    const done = saving;
    const error = state.wifediveError;
    if (done.view === "view-done") practice(state.practice, error);
    const card = { "view-screen": "screen-error", "view-stats": "stats-error", "view-mic": "mic-save-error" }[done.view];
    if (error && card) window.PortosErrors.show($(card), { code: error.reason, message: error.message });
    saveNext();
    return error ? null : done.advance;
  }

  // Asks the tray for `msg` once the save in flight is answered; once it has answered this one
  // without an error, `advance`. A step saved again (Next pressed twice) advances once: on its
  // last save's answer.
  function change(view, msg, advance) {
    const waiting = queued.findIndex((c) => c.view === view);
    if (waiting >= 0) queued.splice(waiting, 1);
    if (saving?.view === view) saving.advance = null;
    queued.push({ view, msg, advance });
    if (!saving) saveNext();
  }

  function saveNext() {
    const next = queued.shift();
    saving = null;
    if (!next) return;
    saves += 1;
    saving = { id: `${WINDOW}-${saves}`, view: next.view, advance: next.advance };
    send({ ...next.msg, save: saving.id });
  }

  window.PortosOobe = {
    init(sendTo, renderWith, nextWith) {
      send = sendTo;
      render = renderWith;
      next = nextWith;
      $("wifedive-refresh-retry").onclick = () => send({ cmd: "wifedive" });
    },
    update,
    // The setup's steps: the camera step gives way to the three Wifedive ones.
    checking: () => wifedive === undefined,
    standaloneVoice: () => standaloneVoice,
    steps: (base) => {
      if (standaloneVoice) {
        // Statistics cover installation and setup too. Keep the opt-out
        // where they are active even though the call won't use Skydive.
        const stats = wifedive?.analytics;
        const active = stats && stats.enabled !== false && stats.analytics !== false && !stats.offBy;
        return active ? ["view-agents", "view-stats", "view-done"] : ["view-agents", "view-done"];
      }
      if (!wifedive) return base;
      const steps = skipCodex && !showedCodex ? base.filter((view) => view !== "view-codex") : base;
      return steps.flatMap((view) => (view === "view-devices" ? STEPS : [view]));
    },
    // Whether Next waits: the screen step while its box is unticked (it starts ticked).
    blocks: (view) => view === "view-screen" && !$("screen-ok").checked,
    label: (view) => (view === "view-stats" ? "Continue" : null),
    // The step on show: the microphone opens on its step only.
    shown(view) {
      if (view === "view-codex") showedCodex = true;
      // The displays may have changed: look again as the screen step comes.
      if (view === "view-screen" && showing !== view) {
        send({ cmd: "wifedive" });
        // The screen (the primary display, unless the person chose another) starts ticked; they can untick it.
        $("screen-ok").checked = true;
      }
      if (showing) stepLeft(showing, view);
      const entering = showing !== view;
      showing = view;
      if (view === "view-mic" && !audio && $("mic-error").hidden) openMic();
      if (view !== "view-mic") stop();
      if (view !== "view-done") clearTimeout(poll);
      if (view === "view-done" && wifedive && !standaloneVoice && entering) finish();
    },
    // Next on `view`: true when the step saves first and advances itself.
    leave(view, advance) {
      if (view === "view-screen") {
        window.PortosErrors.hide($("screen-error"));
        const display = $("displays").querySelector("input:checked")?.value || "primary";
        change(view, { cmd: "grant-display", display, understood: $("screen-ok").checked }, advance);
        return true;
      }
      if (view === "view-stats") {
        // Continue keeps the existing choice. Only Turn off writes it.
        if (standaloneVoice) return false;
        window.PortosErrors.hide($("stats-error"));
        change(view, { cmd: "analytics", on: true }, advance);
        return true;
      }
      return false;
    },
  };

  $("mic-pick").onchange = (e) => {
    if (wifedive) wifedive.microphone = e.target.value;
    change("view-mic", { cmd: "microphone", name: e.target.value }, () => {});
    openMic();
  };
  $("mic-test").onclick = testSound;
  $("mic-retry").onclick = openMic;
  $("mic-settings").onclick = () => send({ cmd: "open-microphone-settings" });
  // Back from Windows' privacy settings: look again (CX A1).
  window.addEventListener("focus", () => {
    if ($("view-mic").classList.contains("on") && !$("mic-error").hidden) openMic();
  });
  $("practice-retry").onclick = () => {
    window.PortosErrors.hide($("practice-error"));
    $("practice-result").textContent = "Checking call status…";
    misses = 0;
    checkCall();
  };
  $("screen-ok").onchange = () => render();
  $("screen-refuse").onclick = () => {
    window.PortosErrors.hide($("screen-error"));
    $("screen-ok").checked = false;
    render();
    change("view-screen", { cmd: "grant-display", display: "off", understood: false }, () => next());
  };
  $("stats-off").onclick = () => {
    window.PortosErrors.hide($("stats-error"));
    change("view-stats", { cmd: "analytics", on: false }, () => next());
  };
  $("stats-what").onclick = () => send({ cmd: "open-statistics" });
})();
