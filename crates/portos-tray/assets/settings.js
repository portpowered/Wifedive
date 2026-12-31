// The Droid settings window. The tray pushes state with
// `window.portosSettings(state)`; the page asks with `window.ipc.postMessage`:
// `settings-load`, `settings-save` (with `changes`, each key's new value or
// null for its default), `choose-agent`, `open-url` (with `url`, one of the
// two prompting guides; the tray opens it in the browser) and
// `settings-close`.
"use strict";

(() => {
  const $ = (id) => document.getElementById(id);
  const TEXTS = ["live_instructions", "grok_instructions", "grok_agent_instructions", "codex_instructions"];
  const GROK_SELECTS = ["grok_voice", "grok_model", "grok_reasoning_effort"];
  const GROK_SWITCHES = ["grok_web_search", "grok_x_search", "grok_live_transcript", "grok_resumption", "grok_camera", "grok_local_tools"];
  const IDLES = ["session_idle_seconds", "grok_session_idle_seconds"];
  const KEYS = ["voice", "delegate_provider", "grok_agent_model", "voice_name", "grok_auth", ...GROK_SELECTS, ...GROK_SWITCHES, "grok_speed", ...TEXTS, "model", "codex_reasoning_effort", "camera", "sounds", ...IDLES];
  const post = (msg) => window.ipc && window.ipc.postMessage(JSON.stringify(msg));
  // The Wifedive section (settings-wifedive.js), with a wifedive instance.
  const wifedive = window.PortosWifediveSettings;

  let loaded = null;
  let samples = {};
  // The saved values, as the form shows them.
  let saved = {};
  let saving = false;
  let verifying = false;
  let grokVerified = false;
  const grokVoices = {};
  const auth = window.createGrokAuth({
    send: (msg) => post(["grok-sign-in", "grok-verify-account"].includes(msg.cmd) ? { ...msg, ...grokAccess() } : msg),
    setup: false, changed: update, select: selectedCredential,
    verified(voices) {
      // An agent-only check returns no speech catalogue. Keep the bundled
      // choices available if the user enables Grok Voice next.
      grokVoices.account = voices?.length ? voices : undefined;
      fillGrokVoices(grokVoice());
    },
  });
  // Live and Realtime use one persisted voice_name. Changing the runtime
  // alone must not erase it when the new catalogue lacks the saved voice.
  let codexVoices = {};
  // Keep the user's selection while browsing a voice with a fixed delegate.
  let delegateDraft = "auto";
  // The model the page shows for an unset `voice` (the droid's default).
  let unsetVoice;

  function option(select, value, label) {
    const o = document.createElement("option");
    o.value = value;
    o.textContent = label;
    select.append(o);
    return o;
  }

  function fillVoices(mode) {
    const select = $("voice_name");
    select.replaceChildren();
    if (mode !== "live" && mode !== "realtime") return;
    const voices = loaded.voices?.[mode] || [];
    option(select, "", mode === "realtime" ? "Default (marin)" : "Your ChatGPT account's voice");
    // Every voice the droid's Codex lists (Japanese, Korean and the rest
    // too), by name: Codex gives no language or description to show.
    for (const v of voices) option(select, v, v[0].toUpperCase() + v.slice(1));
    select.value = voices.includes(codexVoices[mode]) ? codexVoices[mode] : "";
    const from =
      loaded.voicesFrom === "fallback"
        ? " Codex could not be asked for its voices, so these are Port OS Wifedive's built-in ones."
        : "";
    $("voice-note").textContent =
      mode === "realtime"
        ? `The Realtime API voices your Codex lists. Choosing an agent sets its voice too.${from}`
        : `The GPT-Live voices your Codex lists. Choosing an agent sets its voice too; your ChatGPT account's own voice is not changed.${from}`;
  }

  // The bundled catalogue works offline. A successful key check supplies
  // the current catalogue without resetting other pending changes.
  function fillGrokVoices(current) {
    const select = $("grok_voice");
    const fallback = loaded.defaults.grok_voice;
    const voices = grokVoices[$("grok_auth").value] || loaded.voices.grok;
    select.replaceChildren();
    for (const voice of voices) {
      const label = voice[0].toUpperCase() + voice.slice(1);
      option(select, voice, voice === fallback ? label + " (default)" : label);
    }
    option(select, "custom", "Custom voice ID…");
    select.value = voices.includes(current) ? current : "custom";
    $("grok-custom").value = select.value === "custom" ? current : "";
    $("grok-custom-row").hidden = select.value !== "custom";
  }

  function grokVoice() {
    return $("grok_voice").value === "custom" ? $("grok-custom").value.trim() : $("grok_voice").value;
  }

  function fillGrok(settings) {
    auth.fill(loaded, settings.grok_auth, usesGrok());
    const usage = loaded.grokVoiceUsage;
    $("grok-usage").textContent = usage ?
      "Grok Voice on this profile this month (UTC) · " +
      (usage.connectedMillis / 60000).toLocaleString(undefined, { maximumFractionDigits: 2 }) +
      " min in " + usage.calls + (usage.calls === 1 ? " call" : " calls") +
      ". Local estimate after hangup. See xAI for billing." : "";
    const defaultModel = loaded.defaults.grok_agent_model || "grok-4.7";
    $("grok_agent_model").value = settings.grok_agent_model || defaultModel;
    $("grok_agent_model").placeholder = defaultModel;
    $("grok-agent-models").replaceChildren();
    option($("grok-agent-models"), defaultModel, "Default");
    fillGrokVoices(settings.grok_voice || loaded.defaults.grok_voice);
    const options = {
      grok_model: loaded.grokModels || [],
      grok_reasoning_effort: loaded.grokEfforts || [],
    };
    for (const key of Object.keys(options)) {
      const select = $(key);
      const fallback = loaded.defaults[key];
      select.replaceChildren();
      if (!fallback) option(select, "", "Grok's default");
      for (const value of options[key]) {
        const label = key === "grok_model" ? value : value[0].toUpperCase() + value.slice(1);
        option(select, value, value === fallback ? label + " (default)" : label);
      }
      select.value = settings[key] || fallback || "";
    }
    for (const key of GROK_SWITCHES) $(key).checked = settings[key] ?? loaded.defaults[key];
    const speed = $("grok_speed");
    [speed.min, speed.max] = loaded.limits.grok_speed;
    speed.value = settings.grok_speed ?? loaded.defaults.grok_speed;
    $("grok-key").value = "";
    $("grok-key-error").textContent = "";
    grokVerified = loaded.grokKeySet && usesGrok() && settings.grok_auth !== "account";
    $("grok-key-status").textContent = loaded.grokKeySet ? "Stored" : "Key required";
  }

  function selectedCredential() {
    fillGrokVoices(grokVoice());
    if (auth.account()) auth.verifyStored();
    // Changing the voice or delegate may recheck a stored key. Only an
    // explicit Verify and store click may send a replacement from the field.
    else if (loaded.grokKeySet && !grokVerified && !$("grok-key").value.trim()) checkGrokKey();
  }

  function grokAccess() {
    const agentModel = document.body.dataset.agent === "grok"
      ? $("grok_agent_model").value.trim() || loaded.defaults.grok_agent_model
      : null;
    return { speech: $("voice").value === "grok", agentModel };
  }

  function checkGrokKey() {
    if (verifying || saving || auth.account()) return;
    verifying = true;
    $("grok-key-status").textContent = "Checking with xAI…";
    $("grok-key-error").textContent = "";
    post({ cmd: "grok-key", key: $("grok-key").value, ...grokAccess() });
    $("grok-key").value = "";
    update();
  }

  function checkedGrokKey(result) {
    verifying = false;
    grokVerified = !!result.ok;
    if (result.ok) {
      loaded.grokKeySet = true;
      grokVoices.api_key = result.voices?.length ? result.voices : undefined;
      fillGrokVoices(grokVoice());
    }
    $("grok-key-status").textContent = result.ok ? "Verified and stored" : "Could not verify";
    $("grok-key-error").textContent = result.message || "";
    update();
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
    const max = loaded.limits[key] ?? loaded.limits.grok_instructions;
    const n = [...$(key).value].length;
    const el = $(`${key}-count`);
    el.textContent = `${n.toLocaleString("en")} / ${max.toLocaleString("en")} characters`;
    el.classList.toggle("over", n > max);
  }

  // The quiet time, put in its range: empty (or not a number) is the
  // default, and a number below or above the range is its end. The page
  // does this when the field is left and on Save, so the droid's own check
  // (5 to 3600) never has to refuse it.
  function clampIdle(key) {
    const el = $(key);
    const [min, max] = loaded.limits[key];
    const n = Math.round(Number(el.value.trim() === "" ? NaN : el.value));
    const value = Number.isFinite(n) ? Math.min(max, Math.max(min, n)) : loaded.defaults[key];
    if (el.value !== String(value)) el.value = String(value);
  }

  function quietSeconds(key) {
    const seconds = $(key).value.trim();
    if (seconds === "" || seconds === String(loaded.defaults[key])) return null;
    return /^\d+$/.test(seconds) ? Number(seconds) : seconds;
  }

  // Skydive requires a separate installed worker.
  const VOICES = { wifedive: "Skydive", live: "GPT Live", realtime: "GPT Realtime", grok: "Grok Voice (xAI)", off: "Off" };

  function fillVoiceModels(current, hasSkydive) {
    const select = $("voice");
    select.textContent = "";
    for (const [value, label] of Object.entries(VOICES)) {
      const missing = value === "wifedive" && !hasSkydive;
      option(select, value, missing ? label + " (not installed)" : label).disabled = missing;
    }
    if (current && !VOICES[current]) option(select, current, current);
    select.value = current || loaded.defaults.voice || "live";
    unsetVoice = current ? undefined : select.value;
    showVoice();
  }

  function usesGrok() {
    return document.body.dataset.agent === "grok" || $("voice").value === "grok";
  }

  function showAgent() {
    const mode = $("voice").value;
    const picker = $("delegate_provider");
    const fixed = mode === "wifedive" || mode === "realtime";
    $("delegate-row").hidden = fixed;
    picker.querySelector('[value="off"]').disabled = mode !== "grok";
    picker.value = fixed || (mode !== "grok" && delegateDraft === "off") ? "auto" : delegateDraft;
    const agent = picker.value === "auto" ? (mode === "grok" ? "grok" : "chatgpt") : picker.value;
    document.body.dataset.agent = mode === "wifedive" ? "skydive" : agent;
    $("grok-section").hidden = !usesGrok();
    $("grok-agent-section").hidden = document.body.dataset.agent !== "grok";
    $("h-grok").textContent = mode === "grok" ? "Grok Voice" : "Grok account and search";
    $("delegate-note").textContent = fixed ? "" :
      agent === "off" ? "Voice and search only. The droid cannot act on your computer." :
      agent === "grok" ? (mode === "live" ? "GPT Live sends what you say to Grok for answers and actions. Both accounts are needed." :
        "Grok handles tasks. No ChatGPT sign-in is needed. ChatGPT apps are unavailable.") :
      mode === "grok" ? "Grok sends tasks to ChatGPT. Both accounts are needed." : "";
  }

  // Switching changes visibility only. Each provider keeps its own choices.
  function showVoice() {
    const mode = $("voice").value;
    document.body.dataset.voice = mode;
    showAgent();
    $("voice-requirement").textContent =
      mode === "realtime" ? "GPT Realtime requires a patched Codex build." :
      mode === "off" ? "The droid answers in text only." : "";
    $("player").pause();
    fillVoices(mode);
  }

  // What the form shows now, each key as it would be saved (null: default).
  function current() {
    const text = (key) => ($(key).value.trim() ? $(key).value : null);
    const voice = $("voice").value;
    return {
      // Unset stays unset until another model is picked.
      voice: voice === unsetVoice ? null : voice || null,
      voice_name: voice === "live" || voice === "realtime" ? codexVoices[voice] : loaded.settings.voice_name || null,
      delegate_provider: $("delegate_provider").value,
      grok_agent_model: $("grok_agent_model").value.trim() || null,
      grok_agent_instructions: text("grok_agent_instructions"),
      grok_auth: $("grok_auth").value,
      grok_voice: grokVoice(),
      grok_speed: $("grok_speed").value === "" ? null : Number($("grok_speed").value),
      ...Object.fromEntries(GROK_SWITCHES.map((key) => [key, $(key).checked])),
      grok_model: $("grok_model").value || null,
      grok_reasoning_effort: $("grok_reasoning_effort").value || null,
      grok_instructions: text("grok_instructions"),
      live_instructions: text("live_instructions"),
      codex_instructions: text("codex_instructions"),
      model: $("model").value || null,
      codex_reasoning_effort: $("codex_reasoning_effort").value || null,
      camera: $("camera").checked,
      sounds: $("sounds").checked,
      ...Object.fromEntries(IDLES.map((key) => [key, quietSeconds(key)])),
    };
  }

  function changes() {
    const now = current();
    const out = {};
    for (const key of KEYS) {
      const was = saved[key] === undefined ? null : saved[key];
      // Keep drafts when browsing providers. Only the settings visible for
      // the final selection are applied or can block Save with an error.
      if (JSON.stringify(now[key]) !== JSON.stringify(was) && (key === "delegate_provider" || $(key).getClientRects().length)) out[key] = now[key];
    }
    const wd = $("voice").value === "wifedive" && wifedive.changes();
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
    const newKey = !!$("grok-key").value.trim();
    const needsLogin = usesGrok() && (auth.account() ? !auth.usable() : !grokVerified || newKey);
    $("grok_auth").disabled = saving || verifying || auth.committing();
    $("delegate_provider").disabled = $("voice").disabled = $("cancel").disabled = $("choose-agent").disabled = auth.committing();
    $("grok-key").placeholder = loaded.grokKeySet ? "Enter a replacement key" : "Paste your xAI key";
    $("grok-key").disabled = saving || verifying;
    $("grok-verify").disabled = saving || verifying || (!newKey && !loaded.grokKeySet);
    $("grok-verify").textContent = newKey || !loaded.grokKeySet ? "Verify and store" : "Verify stored key";
    $("save").disabled = saving || verifying || auth.busy() || needsLogin || wifedive.deleting() || !dirty;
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
    codexVoices = { live: s.voice_name || null, realtime: s.voice_name || null };
    delegateDraft = s.delegate_provider || "auto";
    fillVoiceModels(s.voice, !!state.wifedive);
    fillGrok(s);
    $("grok-key-command").textContent = state.grokKeyCommand;
    for (const key of TEXTS) {
      $(key).value = s[key] || "";
      count(key);
    }
    fillModels(s.model);
    fillEfforts(s.codex_reasoning_effort);
    $("camera").checked = s.camera === true;
    $("sounds").checked = s.sounds !== false;
    for (const key of IDLES) {
      const idle = $(key);
      [idle.min, idle.max] = loaded.limits[key];
      idle.value = s[key] ?? loaded.defaults[key];
      idle.placeholder = String(loaded.defaults[key]);
    }
    $("codex-base").textContent = loaded.codexBase || "";
    saved = current();
    // The first-use card can suggest account sign-in. Until Save, a legacy
    // profile still uses API-key authentication.
    saved.grok_auth = s.grok_auth || "api_key";
    wifedive.fill(state.wifedive);
    $("form").setAttribute("aria-busy", "false");
    showErrors(null);
  }

  window.portosSettings = (state) => {
    if (state.computerAccess) {
      window.PortosComputerAccess.receive(state.computerAccess);
      return;
    }
    if (state.grokAccount) {
      auth.receive(state.grokAccount);
      return;
    }
    if (state.grokKey) {
      checkedGrokKey(state.grokKey);
      return;
    }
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
      $("settings-error").scrollIntoView({ block: "nearest" });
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
  function changedRuntime() {
    showVoice();
    if ($("voice").value === "wifedive") wifedive.shown();
    if (!usesGrok()) {
      auth.cancel();
      $("grok-key").value = "";
    } else selectedCredential();
    update();
  }
  $("voice").addEventListener("change", changedRuntime);
  $("delegate_provider").addEventListener("change", () => {
    delegateDraft = $("delegate_provider").value;
    changedRuntime();
  });
  $("grok-key").addEventListener("input", update);
  $("grok-verify").addEventListener("click", checkGrokKey);
  $("grok_voice").addEventListener("change", () => {
    $("grok-custom-row").hidden = $("grok_voice").value !== "custom";
  });
  $("model").addEventListener("change", () => {
    fillEfforts($("codex_reasoning_effort").value);
    update();
  });
  $("voice_name").addEventListener("change", () => {
    codexVoices[$("voice").value] = $("voice_name").value || null;
    update();
  });
  for (const id of [...GROK_SELECTS, ...GROK_SWITCHES, "grok_agent_model", "grok-custom", "grok_speed", "codex_reasoning_effort", "camera", "sounds", ...IDLES]) {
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
  for (const key of IDLES) {
    $(key).addEventListener("change", () => {
      if (!loaded) return;
      clampIdle(key);
      update();
    });
  }
  for (const button of document.querySelectorAll("[data-step]")) {
    button.addEventListener("click", () => {
      if (!loaded) return;
      const el = $("session_idle_seconds");
      const now = Number(el.value.trim() === "" ? loaded.defaults.session_idle_seconds : el.value);
      el.value = String((Number.isFinite(now) ? Math.round(now) : loaded.defaults.session_idle_seconds) + Number(button.dataset.step));
      clampIdle("session_idle_seconds");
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
    if (loaded) IDLES.forEach(clampIdle);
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
