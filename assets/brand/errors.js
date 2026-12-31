// The Port OS error card (error-card.css), shared by the tray's setup and
// Choose agent window, the Droid settings window and the droid's own window.
//
// A card says, in this order: a short title ("Couldn't set up the droid",
// or "Error"), then one paragraph: what went wrong in plain words and what
// to do about it (where to look if it keeps happening last). At the bottom
// its code (DROID_SETUP_FAILED), small, and Details, which opens the raw
// message (the CLI's or Codex's own words), on the left; its actions on the
// right (Try again last, as the primary). A card the user may dismiss has
// an x at its top right, and Escape dismisses it too (dismissible()).
//
// A page puts the card's frame in its markup, with its buttons:
//
//   <div class="error-card" id="..." role="alert" hidden>
//     <div class="error-card-actions"><button class="primary">Try again</button></div>
//   </div>
//
// and shows an error with PortosErrors.show(card, {code, message}): the
// title and lines come from the code (`data.reason`, or `data.type`), or,
// for the droid's page server, which answers with words alone, from the
// message. An unknown code gets the generic card (with no code, no code
// shown). Text between backticks is shown as code.
"use strict";
(function (root) {
  const LOG = "`logs\\daemon.log` in the Port OS home";
  const GENERIC = {
    title: "Error",
    what: "Something went wrong.",
    fix: `Try again. If it keeps failing, run \`portos doctor\` or check ${LOG}.`,
  };

  // Each known code: its title and lines, and `cases` for a message that
  // says more (the first whose `when` matches the raw message wins).
  const KNOWN = {
    // ---- Starting Port OS (the tray) --------------------------------------
    WIFEDIVE_SETUP_BUSY: {
      title: "Wifedive setup is busy",
      what: "There are settings still waiting to be saved.",
      fix: "Try again.",
    },
    WIFEDIVE_SETUP_OUTCOME_UNKNOWN: {
      title: "Couldn't confirm the save",
      what: "Wifedive may have saved the setting.",
      fix: "Check the current setting before trying again.",
    },
    PORTOS_NOT_FOUND: {
      title: "Couldn't start Port OS Wifedive",
      what: "Port OS Wifedive couldn't find its own program (`portos`) next to the tray.",
      fix: "Reinstall Port OS Wifedive, then try again.",
    },
    PORTOS_FAILED: {
      title: "Couldn't start Port OS Wifedive",
      what: "Port OS Wifedive couldn't run its own program (`portos`).",
      fix: "Try again. If it keeps failing, run `portos doctor` to see what's wrong.",
    },
    DAEMON_START_FAILED: {
      title: "Couldn't start Port OS Wifedive",
      what: "Port OS Wifedive's background service didn't start.",
      fix: "Try again. If it keeps failing, run `portos daemon` in a terminal to see why.",
    },
    DAEMON_TIMEOUT: {
      title: "Port OS Wifedive is taking too long",
      what: "Port OS Wifedive's background service didn't answer within 30 seconds.",
      fix: `Try again. If it keeps happening, check ${LOG}.`,
    },
    // ---- Signing in to Port OS (the tray's setup) ---------------------------
    SIGN_IN_FAILED: {
      title: "Couldn't sign in to Port OS",
      what: "Port OS couldn't start the sign-in.",
      fix: "Try again. If it keeps failing, run `portos cloud link` in a terminal to see why.",
    },
    CLOUD_UNREACHABLE: {
      title: "Couldn't reach Port OS",
      what: "Port OS Cloud didn't answer. Your network may be down, or a proxy or firewall is in the way.",
      fix: "Check your internet connection, then try again.",
    },
    CLOUD_REJECTED: {
      title: "Couldn't sign in to Port OS",
      what: "Port OS Cloud refused the sign-in.",
      fix: "Try again in a few minutes. If it keeps failing, check for an update to Port OS.",
    },
    LINK_DENIED: {
      title: "Sign-in was declined",
      what: "The sign-in was declined on the Port OS website.",
      fix: "Try again, and approve this computer on the website.",
    },
    LINK_EXPIRED: {
      title: "The sign-in took too long",
      what: "The sign-in wasn't approved in time.",
      fix: "Try again, and approve this computer on the website within a few minutes.",
    },
    GRANT_REVOKED: {
      title: "This computer was signed out",
      what: "Port OS Cloud no longer accepts this computer, for example because it was removed on the website.",
      fix: "Try again to sign in again.",
    },
    DROID_SETUP_FAILED: {
      title: "Couldn't set up the droid",
      what: "Port OS Wifedive couldn't set up the droid.",
      fix: "Try again. If it keeps failing, run `portos agent setup` in a terminal to see why.",
      cases: [
        {
          when: /not bundled/i,
          what: "Port OS Wifedive couldn't find the droid's plugin that comes with it.",
          fix: "Reinstall Port OS Wifedive, then try again.",
        },
        {
          when: /not set up|no droid yet/i,
          what: "The droid isn't set up yet.",
          fix: "Run `portos agent setup` in a terminal, then try again.",
        },
      ],
    },
    DROID_NOT_STARTED: {
      title: "The droid didn't start",
      what: "Port OS Wifedive is running, but the droid didn't start.",
      fix: "Try again. If it keeps failing, check `logs\\instances\\agent.log` in the Port OS home, or run `portos instances list`.",
    },
    WIFEDIVE_SETUP_FAILED: {
      title: "Couldn't set up wifedive",
      what: "Port OS Wifedive couldn't prepare the bundled wifedive plugin and droid voice.",
      fix: "Try again. If it keeps failing, close Port OS Wifedive, reinstall it, then start the tray again.",
    },
    DROID_UNREACHABLE: {
      title: "Couldn't reach the droid",
      what: "The droid isn't running, so it didn't answer.",
      fix: "Try again. If it keeps failing, run `portos instances list` to see why.",
    },
    // ---- Choosing an agent and saving settings (the tray) ---------------
    AGENT_UNKNOWN: {
      title: "Couldn't choose this agent",
      what: "Port OS Wifedive doesn't know this agent.",
      fix: "Close this window and open Choose agent again.",
    },
    AGENT_NOT_INSTALLED: {
      title: "Couldn't choose this agent",
      what: "This agent's character isn't part of this installation.",
      fix: "Choose another agent, or reinstall Port OS Wifedive to get them all.",
    },
    AGENT_NOT_SAVED: {
      title: "Couldn't save your agent",
      what: "Port OS Wifedive couldn't save the droid's new character and voice.",
      fix: "Try again. If it keeps failing, update Port OS Wifedive: an older droid can't take the change.",
    },
    CAMERA_NOT_SAVED: {
      title: "Couldn't save the camera setting",
      what: "Port OS Wifedive couldn't save whether the droid may use the camera.",
      fix: "Try again. If it keeps failing, update Port OS Wifedive: an older droid can't take the change.",
    },
    VOICE_CALL_ACTIVE: {
      title: "A call is still running",
      what: "Your current voice is still selected.",
      fix: "End the call, then save your settings again.",
    },
    CODEX_SIGN_IN_REQUIRED: {
      title: "Sign in to ChatGPT first",
      what: "Grok is still selected.",
      fix: "Sign in to Codex and run `portos agent setup --copy-codex-auth` for this profile, then save again.",
    },
    GROK_SIGNIN_EXPIRED: {
      title: "Sign in to Grok",
      what: "Grok needs a new sign-in for this profile.",
      fix: "Open Droid settings and sign in with your X or Grok account.",
    },
    GROK_SIGNIN_DENIED: {
      title: "Grok sign-in was declined",
      what: "Your previous sign-in is unchanged.",
      fix: "Start sign-in again when you're ready.",
    },
    GROK_ACCOUNT_UNAVAILABLE: {
      title: "Grok sign-in is unavailable",
      what: "This build can't sign in to xAI with an account.",
      fix: "Choose API key in Droid settings or use a build with xAI account sign-in.",
    },
    GROK_AGENT_REFUSED: {
      title: "Grok agent unavailable",
      what: "xAI refused access to the selected agent model.",
      fix: "Check your plan or choose another Grok agent model in Droid settings.",
    },
    GROK_VOICE_INVALID: {
      title: "Check the Grok voice",
      what: "Grok couldn't use the selected voice settings.",
      fix: "Choose a supported voice and model in Droid settings.",
    },
    GROK_ACCOUNT_STORE: {
      title: "Couldn't access the Grok account",
      what: "The private account file is unavailable.",
      fix: "Close other sign-in attempts and check the profile's permissions.",
    },
    GROK_UNREACHABLE: {
      title: "Couldn't reach xAI",
      what: "Port OS couldn't complete the request to Grok.",
      fix: "Check your connection and try again.",
    },
    SETTINGS_NOT_SAVED: {
      title: "Couldn't save your settings",
      what: "Port OS Wifedive couldn't save the droid's settings. Your changes are still here.",
      fix: "Try again. If it keeps failing, update Port OS Wifedive: an older droid can't take them.",
    },
    // ---- The droid and Codex --------------------------------------------
    // ---- The wifedive call (`voice = "wifedive"`) --------------------------
    // Another agent's `start-session`: the call is the Skydive worker's.
    WIFEDIVE_NOT_AVAILABLE: {
      title: "Couldn't start a call",
      what: "Another agent can't start a wifedive call through the droid.",
      fix: "Start it with `portos wifedive start`, or send it words with `portos wifedive say`.",
    },
    WIFEDIVE_REFUSED: {
      title: "Couldn't start a call",
      what: "wifedive refused: a call is already running, or the wifedive plugin isn't running.",
      fix: "End the call that's running, or run `portos wifedive status` to see why, then try again.",
    },
    WIFEDIVE_UNREACHABLE: {
      title: "Couldn't reach wifedive",
      what: "The droid couldn't reach the wifedive call: Port OS Wifedive isn't running, or its `portos` is missing.",
      fix: `Start Port OS Wifedive, then try again. If it keeps failing, check ${LOG}.`,
    },
    WIFEDIVE_CALL_FAILED: {
      title: "The call failed",
      what: "wifedive couldn't do it. Details says why: the computer may be locked, or you may need to sign in.",
      fix: "Run `portos wifedive status` to see why, then try again.",
    },
    WIFEDIVE_OUTCOME_UNKNOWN: {
      title: "Not sure the call got it",
      what: "wifedive didn't answer in time, so the droid doesn't know whether it took the command.",
      fix: "Run `portos wifedive status` to see where the call is before you try again.",
    },
    // The call's own cards (Wifedive CX §5): why a call couldn't start, or ended
    // without you ending it. The droid sleeps again after a while.
    SKYDIVE_NO_ACCESS: {
      title: "This account can't use Skydive",
      what: "OpenAI turned the call down for this ChatGPT account (HTTP 403).",
      fix: "Sign in with an account that has Skydive, then try again.",
    },
    SKYDIVE_BUSY: {
      title: "OpenAI is busy",
      what: "OpenAI couldn't take the call just now.",
      fix: "Try again in a minute.",
    },
    // A 503 to the offer: busy, and the call may have started anyway.
    SKYDIVE_BUSY_UNSURE: {
      title: "OpenAI is busy",
      what: "OpenAI couldn't take the call just now, and wifedive isn't sure the call started.",
      fix: "Run `portos wifedive status` to see whether a call is running, then try again in a minute.",
    },
    SKYDIVE_CLIENT_OUTDATED: {
      title: "wifedive needs an update",
      what: "OpenAI no longer takes calls from this version of wifedive.",
      fix: "Update Port OS Wifedive, then try again.",
    },
    DISPLAY_GRANT_REQUIRED: {
      title: "Choose a screen",
      what: "wifedive needs a screen it may see and act on, and none is chosen.",
      fix: "Choose one with Screen…, or in Droid settings under Screen and microphone, then try again.",
      cases: [
        {
          when: /disconnected/i,
          what: "The screen the call was acting on was disconnected, so the call ended.",
          fix: "Connect it again, or choose another one with Screen…, then try again.",
        },
      ],
    },
    SCREEN_CAPTURE_UNAVAILABLE: {
      title: "Can't see this screen",
      what: "wifedive can't capture the screen on this computer.",
      fix: `Check that the screen is on and not locked, then try again. If it keeps failing, check ${LOG}.`,
    },
    SKYDIVE_CONNECTION_LOST: {
      title: "Call dropped",
      what: "The connection was lost. Your keyboard and mouse were released.",
      fix: "Check your network, then start a new call.",
      cases: [
        {
          when: /may not have finished/i,
          what: "The connection was lost while wifedive was doing something. Your keyboard and mouse were released, and the last action may not have finished.",
          fix: "Check the screen, then start a new call.",
        },
      ],
    },
    SKYDIVE_PROTOCOL_ERROR: {
      title: "Something went wrong",
      what: "wifedive ended the call because of a problem on its side. Your keyboard and mouse were released.",
      fix: `Start a new call. If it happens again, check ${LOG}.`,
    },
    SKYDIVE_CALL_ENDED: {
      title: "Call ended",
      what: "The server ended the call.",
      fix: "Start a new call when you're ready.",
    },
    SECURE_DESKTOP: {
      title: "Windows asked for your permission",
      what: "An administrator prompt or the sign-in screen stayed up, so the call ended. wifedive can't see or answer those.",
      fix: "Answer the prompt yourself, then start a new call.",
    },
    SKYDIVE_STORE_UNREADABLE: {
      title: "Your tasks couldn't be saved",
      what: "Saving the call's tasks and notes failed, so the call ended. The next call starts fresh.",
      fix: `Start a new call. If it keeps happening, check ${LOG}.`,
      notice: {
        title: "Your saved tasks couldn't be read",
        what: "This call started fresh. Your old copy was kept.",
        fix: `If it keeps happening, check ${LOG}.`,
      },
    },
    AGENT_NOT_READY: {
      title: "The droid isn't ready",
      what: "The droid isn't set up yet: Codex is missing, starting or signed out.",
      fix: "Wait a few seconds, then try again.",
      cases: [

        {
          when: /sign in/i,
          what: "The droid needs you to sign in to ChatGPT first.",
          fix: "Follow the sign-in steps in the droid's window, then try again.",
        },
        { when: /still starting/i, what: "Codex, which the droid thinks with, is still starting.", fix: "Wait a few seconds, then try again." },
        {
          when: /isn't ready/i,
          what: "Codex, which the droid thinks with, isn't running.",
          fix: "Try again. If it keeps failing, run `portos agent doctor` to see why.",
        },
      ],
    },
    AGENT_BUSY: {
      title: "The droid is busy",
      what: "The droid is still working on the last request.",
      fix: "Wait for it to finish, then try again.",
    },
    CODEX_NOT_FOUND: {
      title: "Codex isn't installed",
      what: "The droid thinks with Codex, and Port OS Wifedive couldn't find or run it.",
      fix: "Install Codex (`npm install -g @openai/codex`), then try again.",
    },
    CODEX_EXITED: {
      title: "Codex stopped",
      what: "Codex, which the droid thinks with, stopped running.",
      fix: "Run `portos instances restart agent`, then try again.",
    },
    CODEX_REFUSED: {
      title: "Codex refused",
      what: "Codex answered with an error. A Codex too old or too new for Port OS Wifedive is the usual cause.",
      fix: "Update Codex, then try again.",
    },
    CODEX_TIMEOUT: {
      title: "Codex is too slow",
      what: "Codex didn't answer in time.",
      fix: "Try again: the droid starts a fresh Codex.",
    },
    CODEX_LOST: {
      title: "The droid lost its answer",
      what: "Codex stopped while the droid was answering, so the answer is lost.",
      fix: "Check whether the droid already did what you asked, then try again.",
    },
    CODEX_LOGIN_UNEXPECTED: {
      title: "Couldn't sign in to ChatGPT",
      what: "Codex answered the sign-in in a way Port OS Wifedive doesn't understand.",
      fix: "Update Codex, then try again.",
    },
    TURN_FAILED: {
      title: "The droid couldn't answer",
      what: "Codex failed while answering.",
      fix: "Check whether the droid already did what you asked, then try again.",
    },
    TURN_TIMEOUT: {
      title: "The droid took too long",
      what: "Codex didn't finish its answer in time.",
      fix: "Check whether the droid already did what you asked, then try again.",
    },
    GROK_KEY_REQUIRED: {
      title: "Grok Voice needs an API key",
      what: "The xAI key is missing or the service rejected it.",
      fix: "Open Droid settings to check the key setup, then try calling again.",
    },
    GROK_KEY_REJECTED: {
      title: "The xAI key was rejected",
      what: "Grok couldn't authenticate with this key.",
      fix: "Replace the API key in Droid settings.",
    },
    GROK_KEY_CHANGED: {
      title: "The xAI key changed",
      what: "The previous call ended to keep its conversation private.",
      fix: "Start a new call to use the new key.",
    },
    GROK_PLAN_REFUSED: {
      title: "Grok Voice access denied",
      what: "The xAI account or key lacks voice access.",
      fix: "Check your plan or use another key in Droid settings.",
    },
    CALL_FAILED: {
      title: "Couldn't connect",
      what: "The voice call didn't start.",
      fix: "Try again. If it keeps failing, run `portos agent doctor` to see why.",
      cases: [
        // Wifedive CX B2, B3: the Skydive server can't be reached, or its media can't.
        {
          when: /cannot reach the skydive server/i,
          what: "You're offline, or OpenAI can't be reached.",
          fix: "Check your network, then try again.",
        },
        {
          when: /connect timed out at stage/i,
          what: "A firewall or VPN may be blocking OpenAI's media servers.",
          fix: "Try another network, or ask whoever runs the firewall or VPN to allow them, then try again.",
        },
        { when: /connection failed/i, what: "The voice call's connection failed.", fix: "Check your network, then try again." },
        { when: /didn't answer|did not answer/i, what: "The droid didn't answer the call.", fix: "Try again." },
      ],
    },
    CALL_TIMEOUT: {
      title: "Couldn't connect",
      what: "The voice call took too long to start.",
      fix: "Try again.",
    },
    REALTIME_NEEDS_PATCHED_CODEX: {
      title: "Couldn't connect",
      what: "This Codex can't make the voice call the droid's settings ask for.",
      fix: "Choose another voice in Droid settings, or run `portos agent doctor` to see what's needed.",
    },
    SKYDIVE_HISTORY_REFUSED: {
      title: "Starting without earlier history",
      what: "Skydive couldn't use this computer's earlier call history, so this call starts without it.",
      fix: "Nothing to do. The call goes on.",
      notice: {
        title: "Starting without earlier history",
        what: "Skydive couldn't use this computer's earlier call history, so this call starts without it.",
        fix: "Nothing to do. The call goes on.",
      },
    },
    MICROPHONE_UNAVAILABLE: {
      title: "Couldn't use the microphone",
      what: "The microphone didn't open.",
      fix: "Check that a microphone is connected, then try again.",
      notice: {
        title: "Couldn't use the microphone",
        what: "The call is continuing with text. You can still type.",
        fix: "Reconnect your microphone or choose another one in Windows to resume voice input.",
      },
      cases: [
        {
          when: /blocked/i,
          what: "Access to the microphone is blocked.",
          fix: "Allow microphone access in your system's privacy settings, then try again.",
        },
        { when: /no microphone/i, what: "There's no microphone.", fix: "Connect a microphone, then try again." },
        { when: /in use/i, what: "Another app is using the microphone.", fix: "Close that app, or wait for it to let go, then try again." },
      ],
    },
  };

  // The droid's page server answers a click it cannot take with words alone
  // (a 409): their code, by what they say.
  const BY_MESSAGE = [
    [/^sign in to chatgpt first/i, "AGENT_NOT_READY"],
    [/^codex isn't ready/i, "AGENT_NOT_READY"],
    [/^codex is still starting/i, "AGENT_NOT_READY"],
    [/still working on the last request/i, "AGENT_BUSY"],
  ];
  function codeOf(error) {
    if (error.code) return String(error.code);
    const message = String(error.message || "");
    const found = BY_MESSAGE.find(([when]) => when.test(message));
    return found ? found[1] : "";
  }

  // What the card says for `error` ({code, message}): {code, title, what,
  // fix, detail, known}.
  function describe(error) {
    error = error || {};
    const code = codeOf(error);
    const message = String(error.message || "").trim();
    const entry = Object.prototype.hasOwnProperty.call(KNOWN, code) ? KNOWN[code] : null;
    const base = (error.notice && entry?.notice) || entry || GENERIC;
    const match = (entry && entry.cases && entry.cases.find((c) => c.when.test(message))) || {};
    return {
      code,
      title: base.title,
      what: match.what || base.what,
      fix: match.fix || base.fix,
      detail: message,
      known: !!entry,
    };
  }

  // `text`, with what is between backticks as <code>.
  function setText(el, text) {
    el.textContent = "";
    String(text)
      .split("`")
      .forEach((part, i) => {
        if (!part) return;
        if (i % 2) {
          const code = document.createElement("code");
          code.textContent = part;
          el.appendChild(code);
        } else {
          el.appendChild(document.createTextNode(part));
        }
      });
  }

  function make(tag, cls) {
    const el = document.createElement(tag);
    if (cls) el.className = cls;
    return el;
  }

  // The card's parts, made the first time it is shown: its title (and the
  // dismiss x, with dismissible()), the paragraph, the raw message, and
  // the bottom row of the code, Details and the page's own actions.
  function build(card) {
    let head = card.querySelector(":scope > .error-card-head");
    if (head) return head;
    const actions = card.querySelector(":scope > .error-card-actions") || make("div", "error-card-actions");
    head = make("div", "error-card-head");
    head.appendChild(make(card.dataset.heading || "h3", "error-card-title"));
    const text = make("p", "error-card-text");
    text.append(make("span", "error-card-what"), " ", make("span", "error-card-fix"));
    const raw = make("p", "error-card-raw");
    raw.id = `${card.id || "error-card"}-detail`;
    raw.hidden = true;
    const code = make("span", "error-card-code");
    const label = make("span", "error-card-sr");
    label.textContent = "Error code ";
    code.append(label, make("code"));
    const more = make("button", "error-card-more");
    more.type = "button";
    more.textContent = "Details";
    more.setAttribute("aria-expanded", "false");
    more.setAttribute("aria-controls", raw.id);
    more.addEventListener("click", () => openDetails(card, raw.hidden));
    const meta = make("div", "error-card-meta");
    meta.append(code, more);
    const foot = make("div", "error-card-foot");
    foot.append(meta, actions);
    card.append(head, text, raw, foot);
    return head;
  }

  function openDetails(card, open) {
    const more = card.querySelector(".error-card-more");
    card.querySelector(".error-card-raw").hidden = !open;
    if (more) more.setAttribute("aria-expanded", String(open));
  }

  // Shows `error` in `card`; returns what it says.
  function show(card, error) {
    const d = describe(error);
    build(card);
    card.querySelector(".error-card-title").textContent = d.title;
    setText(card.querySelector(".error-card-what"), d.what);
    setText(card.querySelector(".error-card-fix"), d.fix);
    const code = card.querySelector(".error-card-code");
    code.querySelector("code").textContent = d.code;
    code.hidden = !d.code;
    card.querySelector(".error-card-raw").textContent = d.detail;
    card.querySelector(".error-card-more").hidden = !d.detail;
    openDetails(card, false);
    card.querySelector(".error-card-meta").hidden = !d.code && !d.detail;
    card.dataset.code = d.code;
    card.hidden = false;
    return d;
  }

  function hide(card) {
    card.hidden = true;
  }

  // Gives `card` a dismiss x at its top right, and has Escape dismiss it
  // while it shows: both call `onDismiss` (which hides it, say). Returns
  // the x, `<card id>-dismiss`.
  function dismissible(card, onDismiss) {
    const head = build(card);
    const x = make("button", "error-card-close");
    x.type = "button";
    if (card.id) x.id = `${card.id}-dismiss`;
    x.setAttribute("aria-label", "Dismiss");
    x.title = "Dismiss";
    x.innerHTML = '<svg viewBox="0 0 14 14" aria-hidden="true" focusable="false"><path d="M2 2l10 10M12 2L2 12"/></svg>';
    x.addEventListener("click", () => onDismiss());
    head.appendChild(x);
    document.addEventListener("keydown", (e) => {
      if (e.key !== "Escape" || e.defaultPrevented || card.hidden) return;
      e.preventDefault();
      onDismiss();
    });
    return x;
  }

  root.PortosErrors = { describe, show, hide, dismissible, KNOWN, GENERIC };
})(typeof globalThis !== "undefined" ? globalThis : window);
