// The Droid settings window. The tray pushes state with
// `window.portosSettings(state)`; the page asks with `window.ipc.postMessage`:
// `settings-load`, `settings-save` (with `changes`, each key's new value or
// null for its default), `choose-agent`, `open-url` (with `url`, one of the
// two prompting guides; the tray opens it in the browser) and
// `settings-close`.
"use strict";

(() => {
  const $ = (id) => document.getElementById(id);
  const KEYS = ["voice", "voice_name", "live_instructions", "codex_instructions", "model", "codex_reasoning_effort", "camera", "sounds", "session_idle_seconds"];
  const TEXTS = ["live_instructions", "codex_instructions"];
  const post = (msg) => window.ipc && window.ipc.postMessage(JSON.stringify(msg));
  // The Wifedive section (settings-wifedive.js), with a wifedive instance.
  const wifedive = window.PortosWifediveSettings;

  let loaded = null;
  let samples = {};
  // The saved values, as the form shows them.
  let saved = {};
  let saving = false;
  // The model the page shows for an unset `voice` (the droid's default).
  let unsetVoice;

  function option(select, value, label) {
    const o = document.createElement("option");
    o.value = value;
    o.textContent = label;
    select.append(o);
  }

  function fillVoices(current) {
    const select = $("voice_name");
    select.replaceChildren();
    const mode = loaded.voice || "live";
    const voices = (loaded.voices && loaded.voices[mode === "realtime" ? "realtime" : "live"]) || [];
    option(select, "", mode === "realtime" ? "Default (marin)" : "Your ChatGPT account's voice");
    // Every voice the droid's Codex lists (Japanese, Korean and the rest
    // too), by name: Codex gives no language or description to show.
    for (const v of voices) option(select, v, v[0].toUpperCase() + v.slice(1));
    if (current && !voices.includes(current)) option(select, current, current);
    select.value = current || "";
    select.disabled = mode === "off";
    const from =
      loaded.voicesFrom === "fallback"
        ? " Codex could not be asked for its voices, so these are Port OS Wifedive's built-in ones."
        : "";
    $("voice-note").textContent =
      mode === "off"
        ? "The droid has no voice now (voice = \"off\"): it answers in text."
        : mode === "realtime"
          ? `The Realtime API voices your Codex lists. Choosing an agent sets its voice too.${from}`
          : `The GPT-Live voices your Codex lists. Choosing an agent sets its voice too; your ChatGPT account's own voice is not changed.${from}`;
  }

  function fillModels(current) {
    const select = $("model");
    select.replaceChildren();
    option(select, "", "Codex's default");
    const models = loaded.models || [];
    for (const m of models) option(select, m.slug, m.name && m.name !== m.slug ? `${m.name} (${m.slug})` : m.slug);
    if (current && !models.some((m) => m.slug === current)) option(select, current, current);
    select.value = current || "";
    $("model-note").textContent = models.length
      ? "The models your Codex account offers."
      : "Codex lists its models here once the droid has signed in. `portos agent settings set model=<name>` sets any model.";
  }

  // The efforts the chosen model takes (all of them when it is not known).
  function fillEfforts(current) {
    const select = $("codex_reasoning_effort");
    select.replaceChildren();
    option(select, "", "Codex's default");
    const model = (loaded.models || []).find((m) => m.slug === $("model").value);
    const efforts = (model && model.efforts.length ? model.efforts : loaded.efforts || []).filter((e) => (loaded.efforts || []).includes(e));
    for (const e of efforts) option(select, e, e[0].toUpperCase() + e.slice(1));
    if (current && !efforts.includes(current)) option(select, current, current);
    select.value = current || "";
  }

  function count(key) {
    const max = loaded.limits[key];
    const n = [...$(key).value].length;
    const el = $(`${key}-count`);
    el.textContent = `${n.toLocaleString("en")} / ${max.toLocaleString("en")} characters`;
    el.classList.toggle("over", n > max);
  }

  // The quiet time, put in its range: empty (or not a number) is the
  // default, and a number below or above the range is its end. The page
  // does this when the field is left and on Save, so the droid's own check
  // (5 to 3600) never has to refuse it.
  function clampIdle() {
    const el = $("session_idle_seconds");
    const [min, max] = loaded.limits.session_idle_seconds;
    const n = Math.round(Number(el.value.trim() === "" ? NaN : el.value));
    const value = Number.isFinite(n) ? Math.min(max, Math.max(min, n)) : loaded.defaults.session_idle_seconds;
    if (el.value !== String(value)) el.value = String(value);
  }

  // The voice models the page offers, by the droid's `voice` value. Another
  // saved value (realtime, off) is shown as it is, so Save keeps it.
  const VOICES = { wifedive: "Skydive", live: "GPT Live" };
  const OTHER_VOICES = { realtime: "GPT Realtime", off: "Off" };

  function fillVoiceModels(current) {
    const select = $("voice");
    select.textContent = "";
    for (const [value, label] of Object.entries(VOICES)) option(select, value, label);
    if (current && !VOICES[current]) option(select, current, OTHER_VOICES[current] || current);
    select.value = current || loaded.defaults.voice || "live";
    unsetVoice = current ? undefined : select.value;
    showVoice();
  }

  // GPT Live's own settings show with GPT Live only; the Skydive section
  // with Skydive only (settings.html's CSS reads `data-voice`).
  function showVoice() {
    document.body.dataset.voice = $("voice").value;
  }

  // What the form shows now, each key as it would be saved (null: default).
  function current() {
    const text = (key) => ($(key).value.trim() ? $(key).value : null);
    let idle = $("session_idle_seconds").value.trim();
    if (idle === String(loaded.defaults.session_idle_seconds)) idle = "";
    const voice = $("voice").value;
    return {
      // Unset stays unset until another model is picked.
      voice: voice === unsetVoice ? null : voice || null,
      voice_name: $("voice_name").value || null,
      live_instructions: text("live_instructions"),
      codex_instructions: text("codex_instructions"),
      model: $("model").value || null,
      codex_reasoning_effort: $("codex_reasoning_effort").value || null,
      camera: $("camera").checked,
      sounds: $("sounds").checked,
      session_idle_seconds: idle === "" ? null : /^\d+$/.test(idle) ? Number(idle) : idle,
    };
  }

  function changes() {
    const now = current();
    const out = {};
    for (const key of KEYS) {
      const was = saved[key] === undefined ? null : saved[key];
      if (JSON.stringify(now[key]) !== JSON.stringify(was)) out[key] = now[key];
    }
    const wd = wifedive.changes();
    if (wd) out.wifedive = wd;
    return out;
  }

  function status(text, kind) {
    const el = $("status");
    el.textContent = text;
    el.className = `status${kind ? ` ${kind}` : ""}`;
  }

  function update() {
    if (!loaded) return;
    const dirty = Object.keys(changes()).length > 0;
    $("save").disabled = saving || wifedive.deleting() || !dirty;
    for (const action of ["delete", "forget"]) {
      $("wd-" + action).disabled = $("wd-confirm-" + action).disabled = saving || wifedive.deleting();
    }
    if (dirty && !saving && $("status").classList.contains("ok")) status("");
    const sample = samples[$("voice_name").value];
    $("voice-play").disabled = !sample;
    $("voice-play").setAttribute(
      "aria-label",
      sample ? `Play a sample of ${$("voice_name").selectedOptions[0].textContent}` : "No sample of this voice",
    );
  }

  function showErrors(errors) {
    let first = null;
    for (const key of KEYS) {
      const message = (errors && errors[key]) || "";
      $(`${key}-error`).textContent = message;
      if (message) $(key).setAttribute("aria-invalid", "true");
      else $(key).removeAttribute("aria-invalid");
      if (message && !first) first = $(key);
    }
    first = first || wifedive.showErrors(errors);
    if (first) first.focus();
  }

  function fill(state) {
    loaded = state.loaded;
    samples = state.samples || {};
    const s = loaded.settings;
    const name = state.character ? state.character.name : "Your own character";
    $("character-name").textContent = name;
    fillVoiceModels(s.voice);
    fillVoices(s.voice_name);
    for (const key of TEXTS) {
      $(key).value = s[key] || "";
      count(key);
    }
    fillModels(s.model);
    fillEfforts(s.codex_reasoning_effort);
    $("camera").checked = s.camera === true;
    $("sounds").checked = s.sounds !== false;
    const [min, max] = loaded.limits.session_idle_seconds;
    const idle = $("session_idle_seconds");
    idle.min = min;
    idle.max = max;
    idle.value = s.session_idle_seconds === null ? loaded.defaults.session_idle_seconds : s.session_idle_seconds;
    idle.placeholder = String(loaded.defaults.session_idle_seconds);
    $("codex-base").textContent = loaded.codexBase || "";
    saved = current();
    wifedive.fill(state.wifedive);
    $("form").setAttribute("aria-busy", "false");
    showErrors(null);
  }

  window.portosSettings = (state) => {
    if (state.deleteResult) {
      wifedive.deleted(state.deleteResult);
      update();
      return;
    }
    if (state.hotkeyActivation) {
      wifedive.activation(state.hotkeyActivation);
      return;
    }
    saving = false;
    if (state.error) {
      window.PortosErrors.show($("settings-error"), { code: state.error.reason, message: state.error.message });
    } else {
      window.PortosErrors.hide($("settings-error"));
    }
    if (state.errors) {
      showErrors(state.errors);
      status("Not saved: fix the fields marked in red.", "bad");
    } else if (state.error) {
      status("");
    } else if (state.loaded) {
      fill(state);
      const savedMessage = state.hotkeySaved ? "Preferences saved" : "Saved — applies to your next call";
      status(state.saved ? savedMessage : "", state.saved ? "ok" : "");
    }
    update();
  };

  for (const key of TEXTS) {
    $(key).addEventListener("input", () => {
      count(key);
      update();
    });
  }
  $("voice").addEventListener("change", () => {
    showVoice();
    update();
  });
  $("model").addEventListener("change", () => {
    fillEfforts($("codex_reasoning_effort").value);
    update();
  });
  for (const id of ["voice_name", "codex_reasoning_effort", "camera", "sounds", "session_idle_seconds"]) {
    $(id).addEventListener("input", update);
    $(id).addEventListener("change", update);
  }
  for (const button of document.querySelectorAll("[data-reset]")) {
    button.addEventListener("click", () => {
      const key = button.dataset.reset;
      $(key).value = "";
      count(key);
      update();
      $(key).focus();
    });
  }
  $("voice-play").addEventListener("click", () => {
    const sample = samples[$("voice_name").value];
    if (!sample) return;
    const player = $("player");
    player.src = sample;
    player.currentTime = 0;
    player.play().then(
      () => ($("voice-play").dataset.played = "true"),
      () => status("The sample did not play.", "bad"),
    );
  });
  $("session_idle_seconds").addEventListener("change", () => {
    if (!loaded) return;
    clampIdle();
    update();
  });
  for (const button of document.querySelectorAll("[data-step]")) {
    button.addEventListener("click", () => {
      if (!loaded) return;
      const el = $("session_idle_seconds");
      const now = Number(el.value.trim() === "" ? loaded.defaults.session_idle_seconds : el.value);
      el.value = String((Number.isFinite(now) ? Math.round(now) : loaded.defaults.session_idle_seconds) + Number(button.dataset.step));
      clampIdle();
      update();
    });
  }
  // The prompting guides open in the browser, not in this window.
  for (const link of document.querySelectorAll("a.guide")) {
    link.addEventListener("click", (e) => {
      e.preventDefault();
      post({ cmd: "open-url", url: link.getAttribute("href") });
    });
  }
  // An ⓘ shows its explanation while hovered (CSS) or focused; Escape
  // hides it until the pointer or the focus leaves.
  for (const about of document.querySelectorAll(".about")) {
    about.addEventListener("mouseleave", () => about.classList.remove("dismissed"));
    about.addEventListener("focusin", () => about.classList.add("focused"));
    about.addEventListener("focusout", () => about.classList.remove("focused", "dismissed"));
  }
  // Try again: loads the settings again if they never loaded, or saves the
  // changes again.
  $("settings-retry").addEventListener("click", () => {
    window.PortosErrors.hide($("settings-error"));
    if (loaded) $("save").click();
    else post({ cmd: "settings-load" });
  });
  $("choose-agent").addEventListener("click", () => post({ cmd: "choose-agent" }));
  $("wd-open-folder").addEventListener("click", () => post({ cmd: "open-data-folder" }));
  $("wd-open-timings").addEventListener("click", () => post({ cmd: "open-timings" }));
  $("cancel").addEventListener("click", () => post({ cmd: "settings-close" }));
  wifedive.init(update, () => post({ cmd: "settings-hotkey" }), (cmd) => post({ cmd, confirmed: true }), () => $("save").click());
  $("save").addEventListener("click", () => {
    if (loaded) clampIdle();
    wifedive.clamp();
    const out = changes();
    if (!Object.keys(out).length) return;
    saving = true;
    status("Saving…");
    update();
    post({ cmd: "settings-save", changes: out });
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape") {
      for (const about of document.querySelectorAll(".about")) about.classList.add("dismissed");
    }
    if (e.key === "s" && (e.ctrlKey || e.metaKey) && !$("save").disabled) {
      e.preventDefault();
      $("save").click();
    }
  });

  // The running build (`window.portosBuild`, build.js): `Port OS Wifedive 0.8.2 · 3b84efb ·
  // built 2026-12-19 08:24`, the time in local time, `+dirty` when the tree had uncommitted changes.
  function showBuild(build) {
    if (!build) return;
    const pad = (n) => String(n).padStart(2, "0");
    const parts = [`${build.name} ${build.version}`, `${build.sha}${build.dirty ? "+dirty" : ""}`];
    if (build.built_unix) {
      const t = new Date(build.built_unix * 1000);
      parts.push(`built ${t.getFullYear()}-${pad(t.getMonth() + 1)}-${pad(t.getDate())} ${pad(t.getHours())}:${pad(t.getMinutes())}`);
    }
    $("build-stamp").textContent = parts.join(" · ");
  }

  showBuild(window.portosBuild);
  post({ cmd: "settings-load" });
})();
