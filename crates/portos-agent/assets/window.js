// The droid window's frame. `portos-avatar` adds this to the avatar page
// (a browser tab showing the page has none): the window has no title bar,
// so a strip along its top moves it, and two buttons at the strip's right
// minimize and close it. The strip shows a faint grip; hovering it, or
// focusing one of its buttons from the keyboard, shows the bar and buttons.
// It covers only the top 22 px, above the character: a click anywhere else
// still reaches the page (clicking the character wakes the droid).
//
// The window hears it through `window.ipc`: "drag" (the left button pressed
// on the strip), "minimize" and "close". Closing ends the window process
// only; the droid keeps running, and the tray's Open droid opens it again.
//
// A menu button (⋯) left of them holds the tray's actions: Choose agent…,
// Settings…, Usage… and Start at sign-in. The page's server runs the Port OS tray
// for them (`GET /v1/tray` says what it can do, `POST /v1/tray` does it).
// Wifedive adds Tasks and notes, which opens its own window like Usage.
// Plain ES2020, no build step.
"use strict";
(() => {
  const STYLE = `
#droid-frame {
  position: fixed; top: 0; left: 0; right: 0; height: 22px; z-index: 2147483647;
  box-sizing: border-box; padding: 0 3px; display: flex; align-items: center; justify-content: flex-end; gap: 2px;
  cursor: move; -webkit-app-region: drag; background: transparent; user-select: none;
}
#droid-frame::before {
  content: ""; position: absolute; top: 9px; left: 50%; width: 36px; height: 4px; margin-left: -18px;
  border-radius: 2px; background: rgb(250 250 250 / 0.3); pointer-events: none;
}
#droid-frame:hover, #droid-frame:focus-within { background: rgb(9 9 11 / 0.65); }
#droid-frame button {
  -webkit-app-region: no-drag; cursor: default; width: 24px; height: 18px; padding: 0; border: 0; border-radius: 4px;
  background: transparent; color: #fafafa; font: 12px/18px system-ui, sans-serif; opacity: 0;
}
#droid-frame:hover button, #droid-frame:focus-within button { opacity: 1; }
#droid-frame button:hover { background: rgb(250 250 250 / 0.18); }
#droid-frame button.close:hover { background: #c42b1c; }
#droid-frame button:focus-visible { outline: 2px solid #ffda36; outline-offset: -2px; }
#droid-frame.open { background: rgb(9 9 11 / 0.65); }
#droid-frame.open button { opacity: 1; }
#droid-menu {
  position: absolute; top: 22px; right: 3px; min-width: 190px; max-width: calc(100vw - 6px); box-sizing: border-box;
  padding: 4px; border: 1px solid #2e2e33; border-radius: 8px; background: rgb(9 9 11 / 0.94); color: #fafafa;
  max-height: calc(100vh - 24px); overflow-y: auto;
  display: flex; flex-direction: column; gap: 1px; cursor: default; -webkit-app-region: no-drag;
  font: var(--type-body, 400 14px/22px Manrope, system-ui, sans-serif); box-shadow: 0 6px 20px rgb(0 0 0 / 0.4);
}
#droid-menu[hidden] { display: none; }
#droid-frame #droid-menu button {
  width: 100%; height: auto; padding: 6px 8px 6px 24px; text-align: left; opacity: 1; position: relative;
  font: inherit; color: inherit; border-radius: 5px;
}
#droid-frame #droid-menu button[aria-disabled="true"] { color: #71717a; }
#droid-frame #droid-menu button[aria-disabled="true"]:hover { background: transparent; }
#droid-menu button[aria-checked="true"]::before { content: "✓"; position: absolute; left: 8px; }
#droid-menu .why { padding: 4px 8px 2px; color: #a1a1aa; font: var(--type-caption, 500 12px/18px Manrope, system-ui, sans-serif); white-space: normal; }
#droid-menu .why:empty { display: none; }
`;

  const send = (message) => {
    if (window.ipc) window.ipc.postMessage(message);
  };

  function button(message, label, glyph, onClick = () => send(message)) {
    const b = document.createElement("button");
    b.type = "button";
    b.className = message;
    b.title = label;
    b.setAttribute("aria-label", label);
    const g = document.createElement("span");
    g.setAttribute("aria-hidden", "true");
    g.textContent = glyph;
    b.appendChild(g);
    // A press on a button is not a drag.
    b.addEventListener("mousedown", (e) => e.stopPropagation());
    b.addEventListener("click", (e) => {
      e.stopPropagation();
      onClick();
    });
    return b;
  }

  // The page's token, for its server's `/v1/tray`.
  const token = new URLSearchParams(location.search).get("t") || "";
  const trayUrl = () => `/v1/tray?t=${encodeURIComponent(token)}`;

  function menuElements(onToggle) {
    const toggle = button("menu", "Port OS Wifedive menu", "⋯", onToggle);
    toggle.setAttribute("aria-haspopup", "menu");
    toggle.setAttribute("aria-expanded", "false");
    toggle.setAttribute("aria-controls", "droid-menu");
    const list = document.createElement("div");
    list.id = "droid-menu";
    list.setAttribute("role", "menu");
    list.setAttribute("aria-label", "Port OS Wifedive");
    list.hidden = true;
    const item = (role, label, action) => {
      const b = document.createElement("button");
      b.type = "button";
      b.setAttribute("role", role);
      b.tabIndex = -1;
      b.textContent = label;
      b.dataset.action = action;
      b.setAttribute("aria-disabled", "true");
      return b;
    };
    const choose = item("menuitem", "Choose agent…", "choose-agent");
    // Choose agent includes setup. Settings includes the display grant.
    const settings = item("menuitem", "Settings…", "settings");
    const usage = item("menuitem", "Usage…", "usage");
    const tasks = item("menuitem", "Tasks and notes", "tasks");
    tasks.hidden = true;
    const signIn = item("menuitemcheckbox", "Start at sign-in", "start-at-sign-in");
    signIn.setAttribute("aria-checked", "false");
    const why = document.createElement("div");
    why.className = "why";
    why.id = "droid-menu-why";
    why.setAttribute("role", "none");
    const items = [choose, settings, usage, tasks, signIn];
    for (const b of items) {
      b.setAttribute("aria-describedby", why.id);
      list.appendChild(b);
    }
    list.appendChild(why);
    return { toggle, list, items, choose, settings, usage, tasks, signIn, why };
  }

  function trayState({ choose, settings, usage, tasks, signIn, why }) {
    let status = null;
    let asked = 0;

    const render = (s, note) => {
      status = s;
      const running = !!(s && s.running);
      const signInKnown = !!(s && s.available && typeof s.startAtSignIn === "boolean");
      for (const b of [choose, settings, usage, tasks]) b.setAttribute("aria-disabled", String(!running));
      signIn.setAttribute("aria-disabled", String(!signInKnown));
      signIn.setAttribute("aria-checked", String(signInKnown && s.startAtSignIn));
      why.textContent = note || (s && s.reason) || "";
    };
    const failed = async (r) => {
      const text = await r.text().catch(() => "");
      return text.trim() || `The droid could not ask the tray (${r.status})`;
    };
    const refresh = async () => {
      const mine = ++asked;
      why.textContent = "";
      try {
        const r = await window.fetch(trayUrl(), { cache: "no-store" });
        const s = r.ok ? await r.json() : null;
        const note = r.ok ? "" : await failed(r);
        if (mine === asked) render(s, note);
      } catch (_) {
        if (mine === asked) render(null, "The droid isn't answering");
      }
    };
    const submit = async (b, hide) => {
      let action = b.dataset.action;
      if (action === "start-at-sign-in") action += b.getAttribute("aria-checked") === "true" ? " off" : " on";
      const mine = ++asked;
      try {
        const r = await window.fetch(trayUrl(), { method: "POST", body: action });
        if (r.ok) {
          const s = await r.json();
          if (mine === asked) render(s, "");
          if (b !== signIn) hide(true);
        } else {
          const note = await failed(r);
          if (mine === asked) render(status, note);
        }
      } catch (_) {
        if (mine === asked) render(status, "The droid isn't answering");
      }
    };

    return { refresh, submit, redraw: () => render(status, "") };
  }

  function menuEvents(strip, { toggle, list }, { open, show, hide, visibleItems, focusItem }, submit) {
    const act = (b) => {
      if (b.getAttribute("aria-disabled") === "true") return;
      submit(b, hide);
    };
    // The toggle opens it on a click, Enter or Space, or ↓ (↑: at the last item).
    toggle.addEventListener("keydown", (e) => {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        show(e.key === "ArrowDown" ? 0 : -1);
      }
    });
    list.addEventListener("mousedown", (e) => e.stopPropagation());
    list.addEventListener("click", (e) => {
      e.stopPropagation();
      const b = e.target.closest("button");
      if (b && list.contains(b)) act(b);
    });
    list.addEventListener("keydown", (e) => {
      const at = visibleItems().indexOf(document.activeElement);
      if (e.key === "ArrowDown") focusItem(at + 1);
      else if (e.key === "ArrowUp") focusItem(at - 1);
      else if (e.key === "Home") focusItem(0);
      else if (e.key === "End") focusItem(-1);
      else if (e.key === "Escape") hide(true);
      else if (e.key === "Tab") {
        hide(false);
        return;
      } else return;
      e.preventDefault();
    });
    // A click anywhere else closes the menu, and only closes it.
    document.addEventListener(
      "click",
      (e) => {
        if (open() && !strip.contains(e.target)) {
          e.stopPropagation();
          e.preventDefault();
          hide(false);
        }
      },
      true,
    );
    window.addEventListener("blur", () => hide(false));
  }

  function trayMenu(strip) {
    const elements = menuElements(() => open() ? hide(false) : show(0));
    const { toggle, list, items, tasks } = elements;
    const { refresh, submit, redraw } = trayState(elements);
    const open = () => list.hidden === false;
    const visibleItems = () => items.filter((item) => !item.hidden);
    const focusItem = (i) => {
      const visible = visibleItems();
      visible[(i + visible.length) % visible.length].focus();
    };
    const show = (focusAt) => {
      if (!open()) {
        tasks.hidden = !document.body.classList.contains("wifedive");
        list.hidden = false;
        strip.classList.add("open");
        toggle.setAttribute("aria-expanded", "true");
        redraw();
        refresh();
      }
      focusItem(focusAt);
    };
    const hide = (refocus) => {
      if (!open()) return;
      list.hidden = true;
      strip.classList.remove("open");
      toggle.setAttribute("aria-expanded", "false");
      if (refocus) toggle.focus();
    };
    menuEvents(strip, elements, { open, show, hide, visibleItems, focusItem }, submit);
    return [toggle, list];
  }

  function frame() {
    if (document.getElementById("droid-frame")) return;
    const style = document.createElement("style");
    style.textContent = STYLE;
    document.head.appendChild(style);
    const strip = document.createElement("div");
    strip.id = "droid-frame";
    strip.setAttribute("role", "toolbar");
    strip.setAttribute("aria-label", "Droid window");
    const [menu, list] = trayMenu(strip);
    strip.appendChild(menu);
    strip.appendChild(button("minimize", "Minimize the droid's window", "–"));
    strip.appendChild(button("close", "Close the droid's window", "✕"));
    strip.addEventListener("mousedown", (e) => {
      if (e.button === 0) send("drag");
    });
    // Clicks on the strip are not clicks on the page below it.
    strip.addEventListener("click", (e) => e.stopPropagation());
    strip.appendChild(list);
    document.body.appendChild(strip);
  }

  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", frame);
  else frame();
})();
