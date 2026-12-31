  // A click wakes the droid. One it cannot take says why (409, with the
  // reason); a worker that does not answer says so too.
  stage.addEventListener("click", () => wake());

  const callControl = window.PortosCallButton.mount({ wake, hangUp, post });

  // A 409's words and code: a wifedive call's refusal starts with its typed
  // reason (`[REASON] words`), which picks the card; other words have the
  // page's stand-in code.
  function refusal(said) {
    const typed = /^\[([A-Z][A-Z0-9_]*)\] ([\s\S]*)$/.exec(said);
    return typed ? [typed[2], typed[1]] : [said, "AGENT_NOT_READY"];
  }

  async function wake(press) {
    if (document.body.classList.contains("local-line") && !voiceOn) {
      line?.field.focus();
      return;
    }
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
    // not ready, or the call's typed reason first; errors.js tells its cases
    // apart), or that the droid did not answer.
    let why = null;
    let code;
    try {
      const res = await fetch(url("/v1/wake"), { method: "POST", body: press === undefined ? "" : JSON.stringify(press), cache: "no-store" });
      if (res.status === 409) [why, code] = refusal((await res.text()) || "The droid can't talk now");
      else if (!res.ok) [why, code] = [`the droid's page server answered ${res.status}`, "DROID_UNREACHABLE"];
    } catch (err) {
      [why, code] = [`the droid didn't answer: ${err && err.message ? err.message : err}`, "DROID_UNREACHABLE"];
    }
    // Once the call is asked for, the input line (wifedive) shows it
    // listening, with its Stop.
    if (!why && document.body.classList.contains("wifedive")) post("/v1/mic", "on", "text/plain");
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

  // Where a wifedive call is (the frame's `call`), as the call button says
  // it. Thinking and Speaking are the droid's own states' words.
  const CALL_STATUS = {
    connecting: ["Connecting…", "busy"],
    listening: ["Listening", "live"],
    thinking: ["Thinking", "live"],
    working: ["Working", "live"],
    speaking: ["Speaking", "live"],
    paused: ["Paused", "live"],
    ended: ["Call ended", "ended"],
  };
  let callPhase = null; // the wifedive call's, from the worker's last frame

  function liveStatus() {
    if (textSession) return state === "thinking" ? ["Working", "busy"] : null;
    if (current && current === hungUp) return ["Call ended", "ended"];
    if (current && call?.reconnecting) return ["Reconnecting…", "busy"];
    if (current && CALL_STATUS[callPhase]) return CALL_STATUS[callPhase];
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
    const end = !!((current && current !== hungUp) || connecting || call);
    callControl.render(text, kind, {
      end,
      hidden: state === "setup" && !starting && !connecting,
    });
  }

  // ---- Error card ------------------------------------------------------------

  // Why a call or a click failed, or why the droid is in its error state
  // (the worker's caption, with its code in the frame's `reason`), and what
  // to do: the error card (errors.js), under the window strip. It stays
  // until Try again (a wake, as Talk is), its x or Escape, or the next session.
  const problemCard = document.getElementById("problem");
  const retryButton = document.getElementById("problem-retry");
  const screenButton = document.getElementById("problem-screen");
  let problem = null; // {code, message, session}: a call or click that failed
  let textFailure = false;
  let callNotice = null; // a card for the call that is still active
  let noticedSession = null;
  const dismissedNotices = new Set();
  const MICROPHONE_UNAVAILABLE = "MICROPHONE_UNAVAILABLE";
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
    const p = problem || stateProblem() || callNotice;
    const key = p ? JSON.stringify([p.code, p.message, p.notice]) : "";
    if (key !== problemShown) {
      problemShown = key;
      if (p) window.PortosErrors.show(problemCard, p);
      else window.PortosErrors.hide(problemCard);
      screenButton.hidden = !p || p.code !== "DISPLAY_GRANT_REQUIRED";
      screenButton.title = "";
      retryButton.hidden = !!p?.notice || textFailure;
    }
    document.body.classList.toggle("problem", !!p);
  }

  retryButton.addEventListener("click", () => wake());
  // Choose a screen: the tray's Screen... (Droid settings, at the screen).
  // Without a running tray, the button says why.
  screenButton.addEventListener("click", async () => {
    const res = await post("/v1/tray", "screen");
    if (!res) screenButton.title = "The droid didn't answer";
    else screenButton.title = res.ok ? "" : (await res.text()) || "The Port OS Wifedive tray didn't open it";
  });
  // Its x at the top right, or Escape, dismisses it.
  window.PortosErrors.dismissible(problemCard, () => {
    if (!problem && state === "error") {
      dismissed = caption;
      // The worker may leave the error state now (a wifedive call failure does).
      post("/v1/dismissed");
    }
    if (!problem && state !== "error" && callNotice) {
      dismissedNotices.add(callNotice.code);
      callNotice = null;
    }
    problem = null;
    renderProblem();
    callControl.focus();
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
    const preparing = call?.preparing && state !== "error" ? "Connecting to Grok with your account…" : null;
    const text = notice || preparing || (state === "error" || (call && call.captioned && captionSpoken) ? null : caption);
    if (text && bubble.textContent !== text) {
      bubble.textContent = text;
      bubble.scrollTop = 0;
    }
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
