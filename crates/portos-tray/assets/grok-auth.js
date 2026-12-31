// Shared by setup and Droid settings. Device grants, tokens and browser
// launch stay in the tray. Only the short user code appears in the page.
"use strict";
window.createGrokAuth = ({ send, setup, changed, verified, select }) => {
  const $ = (id) => document.getElementById(id);
  const account = () => $("grok_auth").value === "account";
  let available = false;
  let stored = false;
  let ready = false;
  let activeAccount = false;
  let pending = "";
  const committing = () => pending === "grok-commit" || pending === "grok-sign-out";

  // Only static markup. Values received from the tray are assigned to textContent.
  $("grok-account").innerHTML = `
    <span id="grok-account-status" class="note" role="status"></span>
    <div id="grok-device" hidden>
      <p id="grok-url"></p>
      <div class="row"><strong id="grok-code"></strong><button id="grok-copy">Copy code</button></div>
    </div>
    <div class="row">
      <button id="grok-account-check">Verify account</button>
      <button id="grok-sign-in">Sign in with X or Grok</button>
      <button id="grok-open" hidden>Reopen sign-in page</button>
      <button id="grok-stop" hidden>Cancel sign-in</button>
      <button id="grok-sign-out" hidden>Sign out</button>
    </div>
    <div id="grok-confirm" hidden>
      <p>Remove the saved Grok sign-in from this Port OS profile? Calls using this account will need a new sign-in.</p>
      <div class="row"><button id="grok-confirm-out">Sign out of Grok</button><button id="grok-keep">Keep account</button></div>
    </div>
    <p id="grok-account-error" class="error" role="alert"></p>`;

  function paint() {
    $("grok-account").hidden = !account();
    $("grok-key-block").hidden = account();
    $("grok-sign-in").hidden = !available || !!pending;
    $("grok-sign-in").textContent = stored ? "Use another account" : "Sign in with X or Grok";
    $("grok-sign-in").classList.toggle("primary", !stored);
    $("grok-sign-out").hidden = setup || !stored || !!pending;
    $("grok-account-check").hidden = !stored || !!pending;
    $("grok-account-check").textContent = setup ? "Verify and use account" : "Verify account";
    $("grok-open").hidden = $("grok-device").hidden;
    $("grok-stop").hidden = !pending || committing();
    if (setup) $("grok_auth").disabled = committing();
    $("grok-account-status").textContent = pending ? (
      pending === "grok-sign-out" ? "Signing out…" :
      pending === "grok-commit" ? "Saving verified account…" :
      pending === "grok-verify-account" ? "Checking voice access with xAI…" :
      $("grok-device").hidden ? "Requesting a code from xAI…" : "Finish in your browser. Only enter this code on the xAI sign-in page."
    ) : (
      ready ? "Grok account verified" :
      stored ? "Grok account saved" :
      available ? "Sign in to check voice access for this account." : "Account sign-in is unavailable in this build. Choose an API key."
    );
  }

  function clearCode() {
    $("grok-device").hidden = true;
    $("grok-code").textContent = $("grok-url").textContent = "";
    $("grok-copy").textContent = "Copy code";
    $("grok-confirm").hidden = true;
  }

  function cancel() {
    if (pending && !committing()) {
      send({ cmd: "grok-cancel" });
      pending = "";
    }
    clearCode();
    paint();
  }

  function start(cmd) {
    if (pending || !account()) return;
    clearCode();
    pending = cmd;
    $("grok-account-error").textContent = "";
    paint();
    changed();
    send(cmd === "grok-sign-out" ? { cmd, confirmed: true } : { cmd });
  }

  function receive(result) {
    if (!pending) return;
    if (result.phase === "device") {
      if (pending !== "grok-sign-in") return;
      $("grok-code").textContent = result.code;
      $("grok-url").textContent = result.url;
      $("grok-device").hidden = false;
    } else if (result.phase === "approved") {
      // A cancelled prompt cannot change the account or switch providers,
      // even if a successful validation was already queued on the way here.
      if (committing() || !account()) return;
      clearCode();
      pending = "grok-commit";
      paint();
      changed();
      send({ cmd: "grok-commit", request: result.request });
      return;
    } else {
      clearCode();
      if (result.phase === "ready") {
        stored = ready = true;
        verified(result.voices);
      } else if (result.phase === "signed-out") {
        activeAccount = stored = ready = false;
      } else {
        if (pending === "grok-verify-account") activeAccount = ready = false;
        $("grok-account-error").textContent = result.message;
      }
      pending = "";
    }
    paint();
    changed();
  }

  function fill(state, method, active) {
    cancel();
    available = !!state.grokAccountAvailable;
    stored = !!state.grokAccountSet;
    ready = false;
    // Editing the active account's voice works offline. Switching to it
    // requires a fresh check, and only that check warrants "verified".
    activeAccount = active && stored && method === "account";
    $("grok-login").hidden = !available && !stored && method !== "account";
    $("grok_auth").value = method || (!active && !state.grokKeySet && (stored || available) ? "account" : "api_key");
    $("grok-account-error").textContent = "";
    paint();
  }

  $("grok_auth").onchange = () => {
    cancel();
    $("grok-key").value = "";
    select();
    changed();
  };
  $("grok-sign-in").onclick = () => start("grok-sign-in");
  $("grok-account-check").onclick = () => start("grok-verify-account");
  $("grok-sign-out").onclick = () => ($("grok-confirm").hidden = false);
  $("grok-keep").onclick = () => ($("grok-confirm").hidden = true);
  $("grok-confirm-out").onclick = () => start("grok-sign-out");
  $("grok-open").onclick = () => send({ cmd: "grok-open" });
  $("grok-stop").onclick = () => { cancel(); changed(); };
  $("grok-copy").onclick = async () => {
    try {
      await navigator.clipboard.writeText($("grok-code").textContent);
      $("grok-copy").textContent = "Copied";
    } catch {
      window.getSelection()?.selectAllChildren($("grok-code"));
      $("grok-copy").textContent = "Copy selection";
    }
  };
  return {
    fill, receive, cancel, account, committing, busy: () => !!pending, usable: () => ready || activeAccount,
    verifyStored: () => { if (stored && !ready) start("grok-verify-account"); },
  };
};
