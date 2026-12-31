// The tray's window (see crates/portos-tray/src/page.rs): Port OS starting,
// the agents carousel, Codex, the camera and done. The tray pushes state with
// window.portosSetup(state); the page posts commands with window.ipc.
"use strict";
(() => {
  const $ = (id) => document.getElementById(id);
  const send = (msg) => window.ipc.postMessage(JSON.stringify(msg));
  const VIEWS = ["setup", "agents", "boot"];
  const asked = new URLSearchParams(location.search).get("view");
  const view = VIEWS.includes(asked) ? asked : "setup";
  // With wifedive, window.PortosOobe (oobe.js) puts its steps in for the camera.
  const BASE = ["view-agents", "view-codex", "view-devices", "view-done"];
  let SETUP = BASE;
  const oobe = window.PortosOobe;
  // Other than Wifedive and standalone voice, setup requires Sign in to Port OS: the agent's
  // steps come once this computer is linked (the droid starts meanwhile).
  // Not so with Wifedive: it needs no Port OS account, so the start there is
  // one line, "Starting Port OS Wifedive", with no steps and no sign-in. Until
  // the tray has said whether there is a wifedive instance, the page assumes it.
  // Setup can reopen after the provider choice or start from the CLI.
  // Wait for both snapshots before deciding whether a Cloud link is needed.
  let awaitingProfile = view === "setup";
  const wifedive = () => document.body.classList.contains("wifedive") || oobe.checking() || awaitingProfile;
  const signInRequired = () => view === "setup" && !wifedive() && !oobe.standaloneVoice();
  const stages = () => (signInRequired() ? ["daemon", "cloud", "droid", "ready"] : ["daemon", "droid", "ready"]);

  let step = 0; // the setup view's step, in SETUP
  let boot = { stage: "daemon" };
  let lastStage = "daemon"; // the step a failure happened in
  let ready = false;
  let cloud = null; // the sign-in's state from the tray: {state: unlinked|linking|linked|failed, ...}
  let cloudAsked = false;
  let cloudPressed = false; // Sign in was pressed in this window
  let cloudPoll = null; // the next look while the daemon waits for the sign-in
  let login = null;
  let choosing = false;
  let settingUpGrok = false;
  let grokActivated = false;
  function sendGrok(msg) {
    const start = ["grok-sign-in", "grok-verify-account", "grok-activate"].includes(msg.cmd);
    send(start ? { ...msg, backgroundTasks: $("grok-background").checked } : msg);
  }
  const auth = window.createGrokAuth({
    send: sendGrok, setup: true, changed: render, verified: () => {},
    select: () => { $("grok-result").textContent = ""; },
  });
  const carousel = window.createPortosCarousel($, render, () => !wifedive() && !oobe.standaloneVoice());

  // ---- Views ------------------------------------------------------------

  function show(section) {
    document.querySelectorAll("body > section").forEach((s) => s.classList.toggle("on", s.id === section));
  }

  function render() {
    paint();
    carousel.shown($("view-agents").classList.contains("on"));
  }

  function paint() {
    const failed = boot.stage === "failed";
    document.body.classList.toggle("failed", failed);
    const starting = !ready || view === "boot" || !signedIn();
    const checking = view === "setup" && (oobe.checking() || awaitingProfile);
    const grok = view === "setup" && ready && (settingUpGrok || (oobe.standaloneVoice() && !grokActivated));
    $("grok-choice").hidden = view !== "setup" || !ready || grok || checking || oobe.standaloneVoice() || choosing || step !== 0;
    if (boot.stage === "provider") {
      $("title").textContent = "Set up Port OS Wifedive";
      $("progress").hidden = $("footer").hidden = true;
      show("view-provider");
      return;
    }
    if (grok) {
      $("grok-background").disabled = $("grok_auth").disabled = auth.busy() || $("grok-activate").disabled;
      $("grok-activate").hidden = auth.account();
      $("grok-cancel").hidden = auth.busy();
      $("title").textContent = "Set up Port OS Wifedive";
      $("progress").hidden = $("footer").hidden = true;
      show("view-grok");
      return;
    }
    $("progress").hidden = starting || checking || view !== "setup";
    $("footer").hidden = starting || checking;
    if (starting) {
      // The header is the title alone: the stepper says where the start is.
      $("title").textContent = "Port OS Wifedive";
      show("view-boot");
      return;
    }
    const agent = carousel.active();
    const pick = agent ? (choosing ? `Setting up ${agent.name}...` : `Choose ${agent.name}`) : "Choose";
    if (view === "agents") {
      $("title").textContent = "Choose your agent";
      show("view-agents");
      $("back").hidden = true;
      $("next").textContent = pick;
      $("next").disabled = !agent || !agent.installed || choosing;
      return;
    }
    $("title").textContent = "Set up Port OS Wifedive";
    if (checking) {
      show("view-checking");
      $("next").disabled = true;
      return;
    }
    show(SETUP[step]);
    const bar = $("progress");
    while (bar.children.length < SETUP.length) bar.append(document.createElement("li"));
    while (bar.children.length > SETUP.length) bar.lastElementChild.remove();
    document.querySelectorAll("#progress li").forEach((li, i) => li.classList.toggle("on", i <= step));
    oobe.shown(SETUP[step]);
    // Practice is optional. Finish closes the window without starting a call.
    $("back").hidden = step === 0 || step === SETUP.length - 1;
    const onAgents = SETUP[step] === "view-agents";
    $("next").textContent = onAgents ? pick : step === SETUP.length - 1 ? "Finish" : oobe.label(SETUP[step]) || "Next";
    $("next").disabled = (onAgents && (!agent || !agent.installed || choosing)) || oobe.blocks(SETUP[step]);
  }

  const signedIn = () => !signInRequired() || cloud?.state === "linked";

  // The step the stepper is at: the start's, except that after Port OS has
  // started the setup waits at Sign in to Port OS until it is linked.
  function stageAt() {
    if (boot.stage === "failed") return lastStage;
    if (boot.stage === "daemon" || signedIn()) return boot.stage;
    return "cloud";
  }

  function renderBoot() {
    if (boot.stage === "provider") return;
    const failed = boot.stage === "failed";
    const signIn = !failed && stageAt() === "cloud";
    const cloudFailed = signIn && cloud?.state === "failed";
    const at = stages().indexOf(stageAt());
    const allDone = boot.stage === "ready" && signedIn();
    // Wifedive: the one line, and no list.
    const line = wifedive();
    document.querySelector('#boot-steps li[data-stage="cloud"]').hidden = !signInRequired();
    $("boot-steps").hidden = line;
    $("boot-line").hidden = !line;
    $("boot-line").className = failed ? "failed" : "";
    const steps = [...document.querySelectorAll("#boot-steps li")].filter((li) => !li.hidden);
    steps.forEach((li, i) => {
      // Sign in is done only once linked, even when a later step failed.
      const done = allDone || (i < at && (stages()[i] !== "cloud" || signedIn()));
      li.className = done ? "done" : i === at ? (failed || cloudFailed ? "failed" : "active") : "";
      li.setAttribute("aria-current", i === at && !done && !failed ? "step" : "false");
    });
    renderCloud(signIn, cloudFailed);
    // A failed start: the error card says what went wrong and what to do
    // (errors.js), with the start's own words under Details.
    if (failed) window.PortosErrors.show($("boot-error"), { code: boot.reason, message: boot.message });
    else window.PortosErrors.hide($("boot-error"));
    // There is no heading: a screen reader hears the step the start is at,
    // or that it failed and the error card's title.
    const label = (i) => steps[i]?.textContent.trim() ?? "";
    const title = (card) => $(card).querySelector(".error-card-title")?.textContent.trim() ?? "";
    announce(
      failed
        ? `Port OS Wifedive did not start. ${title("boot-error")}`
        : cloudFailed
          ? `Sign in to Port OS: ${title("cloud-error")}`
          : signIn && cloud?.state === "linking"
            ? "Sign in to Port OS: finish signing in in your browser."
            : allDone
              ? "Port OS Wifedive is ready."
              : line
                ? "Starting Port OS Wifedive..."
                : `${label(at)}...`,
    );
    followCloud(signIn);
  }

  // Sign in to Port OS: Sign in opens the sign-in page (the tray opens the
  // daemon's address, with the code in it); then the page says to finish in
  // the browser, and the code is there small for another device. A failed
  // sign-in is the error card, with Try again; there is no way around it.
  function renderCloud(signIn, cloudFailed) {
    $("cloud-step").hidden = !signIn || cloudFailed;
    const linking = cloud?.state === "linking";
    $("cloud-text").textContent = linking
      ? "Finish signing in in your browser. This window goes on by itself."
      : "Sign in with your Port OS account to finish setting up this computer.";
    $("cloud-sign-in").textContent = linking ? "Open the sign-in page again" : "Sign in";
    $("cloud-sign-in").className = linking ? "" : "primary";
    // Finish the first status request before a link request can overtake it.
    $("cloud-sign-in").disabled = !cloud || cloud.state === "starting";
    $("cloud-waiting").hidden = !linking || !cloud.code;
    if (linking) {
      $("cloud-code").textContent = cloud.code;
      $("cloud-page").textContent = String(cloud.page || "").replace(/^https?:\/\//, "");
    }
    if (cloudFailed) window.PortosErrors.show($("cloud-error"), { code: cloud.error?.reason, message: cloud.error?.message });
    else window.PortosErrors.hide($("cloud-error"));
  }

  // Asks the tray for the sign-in's state when the step comes, then once a
  // second while the daemon waits for it.
  function followCloud(signIn) {
    if (!signIn) {
      clearTimeout(cloudPoll);
      cloudPoll = null;
      return;
    }
    if (!cloudAsked) {
      cloudAsked = true;
      send({ cmd: "cloud" });
    }
    if (cloud?.state === "linking" && !cloudPoll) {
      cloudPoll = setTimeout(() => {
        cloudPoll = null;
        send({ cmd: "cloud" });
      }, 1000);
    }
  }

  function signIn() {
    cloudPressed = true;
    cloud = { state: "starting" };
    renderBoot();
    send({ cmd: "cloud-link" });
  }

  // Tells a screen reader `text` (politely), once.
  function announce(text) {
    if ($("boot-live").textContent !== text) $("boot-live").textContent = text;
  }

  // ---- From the tray -------------------------------------------------------

  function setAgents(a) {
    carousel.setAgents(a);
    if (a.error) {
      choosing = false;
      window.PortosErrors.show($("agents-error"), { code: a.error.reason, message: a.error.message });
    }
    if (a.chosen) {
      choosing = false;
      const chosen = (a.list || []).find((x) => x.id === a.chosen);
      $("agents-live").textContent = `${chosen ? chosen.name : a.chosen} is your agent now.`;
      if (view === "agents") send({ cmd: "done" });
      else if (!oobe.checking() && SETUP[step] === "view-agents") step += 1;
    }
  }

  // Called by the tray (see page.rs).
  window.portosSetup = (state) => {
    if ("grokAccountAvailable" in state && !auth.busy() && !$("grok-activate").disabled) {
      // The saved preference seeds the checkbox. Once edited, a refresh
      // changes its default without overwriting the user's current choice.
      if (typeof state.grokBackgroundTasks === "boolean") $("grok-background").defaultChecked = state.grokBackgroundTasks;
      auth.fill(state, state.grokAuth, false);
    }
    if (state.grokAccount) auth.receive(state.grokAccount);
    if (state.grokActivated || state.grokKey) {
      $("grok-activate").disabled = $("grok-cancel").disabled = $("grok-key").disabled = false;
      $("grok-result").textContent = state.grokKey?.message || "";
      if (state.grokActivated) {
        if (auth.account()) auth.receive({ phase: "ready" });
        settingUpGrok = false;
        grokActivated = true;
      }
    }
    if (state.boot) {
      boot = state.boot;
      if (stages().includes(boot.stage) && boot.stage !== "ready") lastStage = boot.stage;
      ready = boot.stage === "ready";
      renderBoot();
    }
    if (state.cloud) {
      // A look that was on its way when Sign in was pressed does not undo it;
      // a sign-in that failed before this window opened is not this one's.
      const stale = (cloud?.state === "starting" && state.cloud.state === "unlinked") || (!cloudPressed && state.cloud.state === "failed");
      cloud = stale ? cloud ?? { state: "unlinked" } : state.cloud;
      renderBoot();
    }
    if (state.codex) {
      const c = state.codex;
      const dot = { "signed-in": "ok", missing: "bad", error: "bad" }[c.state] || "wait";
      // Signed in, the step is one line; otherwise how to fix it.
      const signedIn = c.state === "signed-in";
      $("view-codex").classList.toggle("ready", signedIn);
      $("h-codex").textContent = signedIn ? "You've already logged in! Using Codex." : "Codex";
      $("codex-dot").className = "dot " + dot;
      $("codex-message").textContent = c.message;
      // The droid could not start or sign in to Codex: the error card, with
      // Try again (Check again) and Open the droid.
      const failed = c.state === "error";
      $("codex-status").hidden = failed;
      $("codex-actions").hidden = failed;
      if (failed) {
        const card = $("codex-error");
        const info = window.PortosErrors.show(card, { code: c.reason, message: c.message });
        if (!info.known) {
          card.querySelector(".error-card-title").textContent = "Couldn't check your ChatGPT sign-in";
          card.querySelector(".error-card-what").textContent = "Open the droid to check your sign-in.";
          card.querySelector(".error-card-fix").textContent = "Then select Try again to refresh the code.";
        }
      } else window.PortosErrors.hide($("codex-error"));
      login = c.login;
      $("codex-login").hidden = !login;
      if (login) $("codex-code").textContent = login.code;
    }
    if (typeof state.camera === "boolean") $("camera").checked = state.camera;
    if (typeof state.droid === "boolean") $("camera").disabled = !state.droid;
    if ("cameraError" in state) $("camera-error").textContent = state.cameraError || "";
    if (state.agents) setAgents(state.agents);
    if ("wifedive" in state || "standaloneVoice" in state || "skipCodex" in state || "wifediveRefreshError" in state || "save" in state || "wifediveError" in state) {
      const at = SETUP[step];
      const then = oobe.update(state);
      if (typeof state.standaloneVoice === "boolean") awaitingProfile = false;
      SETUP = oobe.steps(BASE);
      step = Math.max(0, SETUP.indexOf(at) >= 0 ? SETUP.indexOf(at) : Math.min(step, SETUP.length - 1));
      if (then) then();
      renderBoot(); // whether there is a wifedive decides the start's steps
    }
    render();
  };

  // ---- To the tray ---------------------------------------------------------

  for (const provider of ["chatgpt", "grok"]) {
    $("first-" + provider).onclick = () => {
      if (boot.stage !== "provider") return;
      $("first-chatgpt").disabled = $("first-grok").disabled = true;
      send({ cmd: "first-voice", provider });
    };
  }
  $("grok-start").onclick = () => {
    carousel.quiet();
    settingUpGrok = true;
    render();
    $(auth.account() ? "grok_auth" : "grok-key").focus();
  };
  $("grok-cancel").onclick = () => {
    auth.cancel();
    $("grok-key").value = $("grok-result").textContent = "";
    if (oobe.standaloneVoice()) return send({ cmd: "done" });
    settingUpGrok = false;
    render();
  };
  $("grok-activate").onclick = () => {
    if (auth.account() || auth.busy()) return;
    $("grok-activate").disabled = $("grok-cancel").disabled = $("grok-key").disabled = true;
    $("grok-result").textContent = "Checking with xAI…";
    render();
    sendGrok({ cmd: "grok-activate", key: $("grok-key").value });
    $("grok-key").value = "";
  };
  $("boot-retry").onclick = () => {
    boot = { stage: "daemon" };
    lastStage = "daemon";
    renderBoot();
    render();
    send({ cmd: "retry" });
  };
  $("cloud-sign-in").onclick = signIn;
  $("cloud-retry").onclick = signIn;
  $("cloud-copy").onclick = () => {
    navigator.clipboard?.writeText($("cloud-code").textContent).then(() => ($("cloud-copy").textContent = "Copied"), () => {});
  };
  $("codex-refresh").onclick = () => {
    $("codex-message").textContent = "Checking Codex...";
    send({ cmd: "refresh" });
  };
  $("codex-retry").onclick = () => $("codex-refresh").click();
  $("codex-droid").onclick = () => send({ cmd: "open-droid" });
  $("codex-error-droid").onclick = () => send({ cmd: "open-droid" });
  // Try again chooses the agent shown again.
  $("agents-retry").onclick = () => $("next").click();
  $("codex-link").onclick = () => login && send({ cmd: "open-url", url: login.url });
  $("camera").onchange = (e) => {
    $("camera-error").textContent = "";
    send({ cmd: "camera", on: e.target.checked });
  };
  $("back").onclick = () => {
    step = Math.max(0, step - 1);
    render();
  };
  $("next").onclick = () => {
    if (view === "setup" && oobe.checking()) return;
    const onAgents = view === "agents" || SETUP[step] === "view-agents";
    if (onAgents) {
      const agent = carousel.active();
      if (!agent || choosing) return;
      carousel.quiet();
      choosing = true;
      window.PortosErrors.hide($("agents-error"));
      $("agents-note").textContent = "";
      render();
      send({ cmd: "choose", agent: agent.id });
      return;
    }
    if (step === SETUP.length - 1) send({ cmd: "done" });
    else if (!oobe.leave(SETUP[step], forward)) forward();
  };
  function forward() {
    if (oobe.checking()) return;
    step = Math.min(step + 1, SETUP.length - 1);
    render();
  }
  oobe.init(send, render, forward);

  renderBoot();
  render();
  send({ cmd: "refresh" });
})();
