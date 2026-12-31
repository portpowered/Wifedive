// The Wifedive section of the Droid settings window, shown when the tray's
// state has a `wifedive` instance: the display grant (a new grant needs the
// "I understand" tick), the microphone, the call shortcut (a control that records
// the next key combination), what is kept and usage statistics (with "See exactly
// what is sent"), how long an administrator prompt may pause a call and whether a call shows the
// performance panel under the droid ("Show performance stats", `performance_stats`).
// settings.js asks it for its changes, which go under `changes.wifedive`,
// and gives it the field errors keyed `wifedive.<key>`.
"use strict";

window.PortosWifediveSettings = (() => {
  const $ = (id) => document.getElementById(id);
  const KEYS = ["hotkey", "display", "microphone", "analytics", "secure_desktop_wait_ms", "record", "performance_stats"];
  // The installer's opt-out, as `offBy` names it.
  const INSTALLER = "ANALYTICS=0";
  const DEFAULT_MIC = "Windows default microphone";
  // The call shortcut: "off" or a chord as the config has it ("ctrl+alt+w").
  let chosen = "off";
  let capturing = false;
  let saveNow;
  let changed;
  let state = null;
  let saved = {};
  let hotkeyCheck;
  let requestStatus;
  let deleting = false;
  // The microphone list has been filled (until then, the saved one stands).
  let filled = false;
  let enumeratedFor = null;

  function option(select, value, label, disabled) {
    const o = document.createElement("option");
    o.value = value;
    o.textContent = label;
    o.disabled = !!disabled;
    select.append(o);
  }

  function fillDisplays() {
    const select = $("wd-display");
    select.replaceChildren();
    option(select, "off", "Off: the agent can't see or use any screen");
    const list = state.displays && state.displays.length ? state.displays : [{ id: "primary", primary: true, available: true }];
    for (const d of list) {
      const value = d.primary ? "primary" : `monitor:${d.id}`;
      const size = d.width ? ` (${d.width} × ${d.height})` : "";
      const label = d.primary ? `Main display${size}` : `${d.id}${size}, not in this version`;
      option(select, value, label, !d.available);
    }
    const now = state.display || "off";
    if (![...select.options].some((o) => o.value === now)) option(select, now, now);
    select.value = now;
  }

  // The microphones Windows lists, by name (their names need the
  // microphone's permission; without it only the default and the saved one).
  async function fillMicrophones() {
    // A bundled Skydive instance can be present while another provider
    // is selected. Only its visible settings need microphone permission.
    if (!state || enumeratedFor === state || $("voice").value !== "wifedive") return;
    const request = state;
    enumeratedFor = request;
    const select = $("wd-microphone");
    const now = state.microphone || "";
    select.replaceChildren();
    option(select, "", DEFAULT_MIC);
    let names = [];
    let stream;
    try {
      stream = await navigator.mediaDevices.getUserMedia({ audio: true });
      const devices = await navigator.mediaDevices.enumerateDevices();
      names = devices
        .filter((d) => d.kind === "audioinput" && d.label && d.deviceId !== "default" && d.deviceId !== "communications")
        .map((d) => d.label);
    } catch {
      // Blocked or none: the default and the saved one only.
    } finally {
      for (const track of stream?.getTracks() || []) track.stop();
    }
    if (state !== request) return;
    for (const name of new Set(names)) option(select, name, name);
    if (now && !names.includes(now)) option(select, now, now);
    select.value = now;
    filled = true;
    $("wd-microphone").dispatchEvent(new Event("wd-filled"));
  }

  function waitSeconds() {
    const limits = state.limits.secure_desktop_wait_ms;
    const ms = state.secure_desktop_wait_ms === null ? limits.default : state.secure_desktop_wait_ms;
    return String(Math.round(ms / 1000));
  }

  // The wait, put in its range (like the quiet time): empty is the default.
  function clampWait() {
    const el = $("wd-wait");
    const { min, max, default: def } = state.limits.secure_desktop_wait_ms;
    const n = Math.round(Number(el.value.trim() === "" ? NaN : el.value));
    const s = Number.isFinite(n) ? Math.min(max / 1000, Math.max(min / 1000, n)) : def / 1000;
    if (el.value !== String(s)) el.value = String(s);
  }

  function current() {
    const limits = state.limits.secure_desktop_wait_ms;
    const seconds = $("wd-wait").value.trim();
    const ms = /^\d+$/.test(seconds) ? Number(seconds) * 1000 : null;
    return {
      display: $("wd-display").value,
      microphone: filled ? $("wd-microphone").value : saved.microphone,
      hotkey: chosen,
      analytics: $("wd-analytics").checked,
      record: $("wd-record").checked,
      performance_stats: $("wd-perf").checked,
      secure_desktop_wait_ms: ms === null || ms === limits.default ? null : ms,
    };
  }

  // A new grant needs the tick; the tick shows only then.
  function granting() {
    return !!state && $("wd-display").value !== "off" && $("wd-display").value !== (saved.display || "off");
  }

  // Screen... in the tray (or the droid's Choose a screen card): the display
  // grant, in view and focused.
  function focusScreen() {
    if (!state) return;
    $("wd-section").scrollIntoView({ block: "start" });
    $("wd-display").focus();
  }

  // A chord's keys as the keycaps show them: "ctrl+alt+w" is Ctrl, Alt, W.
  function keyName(key) {
    return key.length === 1 || /^f\d+$/.test(key) ? key.toUpperCase() : key.charAt(0).toUpperCase() + key.slice(1);
  }

  function paintHotkey() {
    const button = $("wd-hotkey");
    button.replaceChildren();
    button.dataset.capturing = String(capturing);
    if (capturing) {
      button.textContent = "Press the shortcut…";
    } else if (chosen === "off") {
      button.textContent = "Off";
    } else {
      chosen.split("+").forEach((key, i) => {
        if (i) {
          const plus = document.createElement("span");
          plus.className = "plus";
          plus.textContent = "+";
          plus.setAttribute("aria-hidden", "true");
          button.append(plus);
        }
        const cap = document.createElement("kbd");
        cap.textContent = keyName(key);
        button.append(cap);
      });
    }
    const now = chosen === "off" ? "off" : chosen.split("+").map(keyName).join(" plus ");
    button.setAttribute(
      "aria-label",
      capturing
        ? "Talk or end call shortcut: press the new key combination, or Escape to cancel"
        : `Talk or end call shortcut: ${now}. Press Enter to record a new shortcut`,
    );
    $("wd-hotkey-off").hidden = chosen === "off";
  }

  // The next combination pressed while recording: modifiers plus one key.
  const CODES = {
    Space: "space", Enter: "enter", Tab: "tab", Backspace: "backspace", Delete: "delete", Insert: "insert", Home: "home", End: "end",
    PageUp: "pageup", PageDown: "pagedown", ArrowLeft: "left", ArrowRight: "right", ArrowUp: "up", ArrowDown: "down",
    Minus: "-", Equal: "=", Comma: ",", Period: ".", Slash: "/", Semicolon: ";", Quote: "'", BracketLeft: "[", BracketRight: "]",
    Backslash: "\\", Backquote: "`", CapsLock: "capslock", PrintScreen: "printscreen", ContextMenu: "menu",
  };
  function chordOf(e) {
    let key = null;
    if (/^Key[A-Z]$/.test(e.code)) key = e.code.slice(3).toLowerCase();
    else if (/^Digit\d$/.test(e.code)) key = e.code.slice(5);
    else if (/^F\d{1,2}$/.test(e.code)) key = e.code.toLowerCase();
    else key = CODES[e.code] || null;
    if (!key) return null;
    const mods = [e.ctrlKey && "ctrl", e.altKey && "alt", e.shiftKey && "shift", e.metaKey && "win"].filter(Boolean);
    return { mods, key, text: [...mods, key].join("+") };
  }

  function stopCapture(focus) {
    capturing = false;
    paintHotkey();
    if (focus) $("wd-hotkey").focus();
  }

  function choose(value) {
    chosen = value;
    $("wd-hotkey-error").textContent = "";
    stopCapture(true);
    paint();
    changed();
    saveNow();
  }

  function captured(e) {
    if (!capturing) return;
    if (e.key === "Tab" && !e.ctrlKey && !e.altKey && !e.metaKey) {
      // Plain Tab leaves the control as in any form; Tab with a modifier is a chord.
      stopCapture(false);
      return;
    }
    e.preventDefault();
    e.stopPropagation();
    if (["Control", "Alt", "Shift", "Meta", "AltGraph", "OS"].includes(e.key)) return;
    if (e.key === "Escape" && !e.ctrlKey && !e.altKey && !e.shiftKey && !e.metaKey) {
      stopCapture(true);
      return;
    }
    const chord = chordOf(e);
    if (!chord) {
      $("wd-hotkey-error").textContent = "That key can't be used. Try another.";
      return;
    }
    if (!chord.mods.length && !/^f\d+$/.test(chord.key)) {
      $("wd-hotkey-error").textContent = "Hold Ctrl, Alt, Shift or Win while you press the key.";
      return;
    }
    choose(chord.text);
  }

  function paint() {
    paintHotkey();
    $("wd-understand").hidden = !granting();
    const notes = {
      off: "Off. Click the shortcut and press a key combination to turn it on.",
      pending: "Shortcut saved. Waiting for Windows to register it in the droid window.",
      registered: "Windows granted the shortcut.",
      taken: state?.hotkeyError?.message,
      native_failure: state?.hotkeyError?.message,
    };
    $("wd-hotkey-note").textContent = notes[state?.hotkeyState] || "";
    const off = state && state.analytics && state.analytics.offBy;
    // A build from source without the ids has no sender.
    const none = state && state.analytics && state.analytics.sender === false;
    $("wd-analytics-note").textContent =
      off === INSTALLER ? "Turned off when Port OS Wifedive was installed."
        : off ? `Off whatever this says: ${off} is set.`
        : none ? "This build has no sender: nothing is sent." : "";
  }

  // See what is sent: the stored client id and the last events exactly as sent, newest first.
  function fillSent() {
    const a = state.analytics || {};
    const sent = Array.isArray(a.sent) ? a.sent.slice().reverse() : [];
    const lines = [`Client id: ${a.clientId || "none stored"}`];
    if (!sent.length) lines.push("No events stored on this computer.");
    for (const line of sent) {
      const when = new Date((line.time || 0) * 1000).toLocaleString();
      lines.push(`${when}${line.delivered ? "" : " (not delivered)"}  ${JSON.stringify(line.event)}`);
    }
    $("wd-sent-list").textContent = lines.join("\n");
  }

  function checkAgain() {
    clearTimeout(hotkeyCheck);
    if (state && state.hotkey !== "off") {
      hotkeyCheck = setTimeout(requestStatus, 1000);
    }
  }

  function wireDeletion(action, cmd, update, remove) {
    const button = $("wd-" + action);
    const prompt = $("wd-" + action + "-confirm");
    const cancel = $("wd-cancel-" + action);
    const result = $("wd-" + action + "-result");
    function show(open) {
      prompt.hidden = !open;
      button.setAttribute("aria-expanded", String(open));
      result.hidden = true;
      (open ? cancel : button).focus();
    }
    button.addEventListener("click", () => {
      const other = action === "forget" ? "delete" : "forget";
      if (!$("wd-" + other + "-confirm").hidden) $("wd-cancel-" + other).click();
      $("wd-" + other + "-result").hidden = true;
      show(prompt.hidden);
    });
    cancel.addEventListener("click", () => show(false));
    $("wd-confirm-" + action).addEventListener("click", () => {
      if (deleting || !state || prompt.hidden) return;
      show(false);
      deleting = action;
      result.hidden = false;
      result.classList.remove("bad");
      result.textContent = "Deleting…";
      update();
      remove(cmd);
    });
  }

  function deleted(result) {
    if (!deleting) return;
    const historyOnly = deleting === "forget";
    const card = $("wd-" + deleting + "-result");
    deleting = false;
    card.classList.toggle("bad", !!result.error);
    if (result.error) {
      card.textContent = result.error.reason === "SKYDIVE_BUSY" ? "End the call first" : result.error.message;
      if (!historyOnly && result.error.type === "OUTCOME_UNKNOWN") $("wd-sent-list").textContent = "Reopen Settings to check the event list.";
      return;
    }
    if (historyOnly) {
      card.textContent = "The next call will start fresh. Recordings and the call list are unchanged.";
      return;
    }
    state.analytics = result.analytics || {};
    if (result.analytics) fillSent();
    else $("wd-sent-list").textContent = "Reopen Settings to check the event list.";
    card.textContent = result.removed.length ? "Deleted from this computer" : "No saved Wifedive data to delete.";
    if (result.removed.length) {
      const list = document.createElement("ul");
      for (const item of result.removed) {
        const li = document.createElement("li");
        li.textContent = item;
        list.append(li);
      }
      card.append(list);
    }
  }

  return {
    shown: fillMicrophones,
    fill(next) {
      state = next || null;
      clearTimeout(hotkeyCheck);
      for (const section of document.querySelectorAll(".wd")) section.hidden = !state;
      capturing = false;
      if (!state) return;
      fillDisplays();
      // The installer's ANALYTICS=0 shows as off: ticking it turns statistics on.
      $("wd-analytics").checked = !state.analytics || (state.analytics.analytics !== false && state.analytics.offBy !== INSTALLER);
      fillSent();
      chosen = state.hotkey || "off";
      $("wd-data-folder").textContent = state.dataFolder || "";
      $("wd-open-folder").hidden = !state.dataFolder;
      $("wd-wait").value = waitSeconds();
      $("wd-record").checked = state.record === true;
      $("wd-perf").checked = state.performance_stats === true;
      $("wd-ok").checked = false;
      filled = false;
      saved = { ...current(), microphone: state.microphone || "", display: state.display || "off" };
      fillMicrophones();
      paint();
      checkAgain();
      // Opened at the screen section: once, not again at each later state.
      if (location.hash === "#screen") {
        history.replaceState(null, "", location.pathname + location.search);
        focusScreen();
      }
    },
    activation(next) {
      if (state && next.hotkey === state.hotkey) {
        Object.assign(state, next);
        paint();
      }
      checkAgain();
    },
    focusScreen,
    // The changed keys, as they would be saved (null: the default), or null.
    changes() {
      if (!state) return null;
      const now = current();
      const out = {};
      for (const key of KEYS) if (JSON.stringify(now[key]) !== JSON.stringify(saved[key])) out[key] = now[key];
      if (!Object.keys(out).length) return null;
      if ("display" in out && granting()) out.understood = $("wd-ok").checked;
      return out;
    },
    showErrors(errors) {
      let first = null;
      // A refused shortcut is not kept: the saved one shows again, with the reason.
      if (errors && errors["wifedive.hotkey"]) {
        chosen = saved.hotkey;
        capturing = false;
        paintHotkey();
      }
      for (const key of KEYS) {
        const message = (errors && errors[`wifedive.${key}`]) || "";
        $(`wd-${key}-error`).textContent = message;
        if (message && !first) first = key;
      }
      return first ? $({ hotkey: "wd-hotkey", display: "wd-display", microphone: "wd-microphone", analytics: "wd-analytics", secure_desktop_wait_ms: "wd-wait", record: "wd-record", performance_stats: "wd-perf" }[first]) : null;
    },
    clamp() {
      if (state) clampWait();
    },
    deleting: () => !!deleting,
    deleted,
    init(update, status, remove, save) {
      requestStatus = status;
      saveNow = save;
      changed = update;
      const button = $("wd-hotkey");
      button.addEventListener("click", () => {
        if (!state) return;
        capturing = !capturing;
        $("wd-hotkey-error").textContent = "";
        paintHotkey();
      });
      button.addEventListener("keydown", captured);
      button.addEventListener("blur", () => capturing && stopCapture(false));
      $("wd-hotkey-off").addEventListener("click", () => state && choose("off"));
      wireDeletion("forget", "settings-forget-history", update, remove);
      wireDeletion("delete", "settings-delete-data", update, remove);
      for (const id of ["wd-display", "wd-microphone", "wd-analytics", "wd-ok", "wd-wait", "wd-record", "wd-perf"]) {
        $(id).addEventListener("change", () => {
          if (id === "wd-wait") clampWait();
          paint();
          update();
        });
        $(id).addEventListener("input", update);
      }
      $("wd-microphone").addEventListener("wd-filled", update);
      // "See exactly what is sent" is an a.guide: settings.js opens it in the browser.
    },
  };
})();
