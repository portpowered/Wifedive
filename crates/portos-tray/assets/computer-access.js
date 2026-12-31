// Immediate permission changes have their own confirmation and never ride
// along with a normal Settings save.
(() => {
  "use strict";
  const el = (name) => document.getElementById("computer-" + name);
  const presets = {
    macos: [["TextEdit", "com.apple.TextEdit"], ["Safari", "com.apple.Safari"], ["Chrome", "com.google.Chrome"], ["Finder", "com.apple.finder"]],
    windows: [["Notepad", "notepad.exe"], ["Edge", "msedge.exe"], ["Chrome", "chrome.exe"], ["File Explorer", "explorer.exe"]],
    linux: [["Text Editor", "gedit"], ["Firefox", "firefox"], ["Chrome", "chrome"], ["Files", "nautilus"]],
  };
  const privacy = ["accessibility", "screen-recording", "reveal-helper"];
  let current = null;
  let pending = false;

  function selection() {
    const apps = [...el("apps").querySelectorAll("input:checked")].map((box) => box.value);
    const extra = el("extra").value.split(/[,\n]/).map((id) => id.trim()).filter(Boolean);
    const ids = [...apps, ...extra];
    return [...new Set(current?.platform === "windows" ? ids.map((id) => id.replace(/[A-Z]/g, (ch) => ch.toLowerCase())) : ids)];
  }

  function update() {
    el("picks").disabled = pending || !current?.desktopEnabled || !current?.bundled || !!current.problem;
    el("refresh").disabled = pending;
    const mac = current?.platform === "macos" && current.enabled && current.mcpEnabled && current.ready === false && !current.problem;
    el("accessibility").hidden = !mac || current.inputPermission !== "denied";
    el("screen-recording").hidden = !mac || current.capturePermission !== "denied";
    el("privacy").hidden = el("accessibility").hidden && el("screen-recording").hidden;
    for (const id of privacy) el(id).disabled = pending || el("privacy").hidden || el(id).hidden;
    el("off").hidden = !current?.mcpEnabled && !current?.savedMcpEnabled;
    el("off").disabled = pending;
    const apps = selection();
    const valid = apps.length <= 64 && apps.every((id) => /^[a-zA-Z0-9][a-zA-Z0-9._+-]{0,254}$/.test(id));
    el("invalid").textContent = valid ? "" : "Enter up to 64 individual application IDs. Wildcards and paths are not allowed.";
    el("apply").disabled = el("picks").disabled || !valid || !apps.length || !el("consent").checked;
  }

  function send(action) {
    if (pending) return;
    const message = { cmd: "computer-access", action };
    if (action === "allow") {
      if (el("apply").disabled) return;
      message.apps = selection();
    }
    if (action === "allow" || action === "off") message.confirmed = true;
    pending = true;
    el("consent").checked = false;
    el("error").textContent = "";
    el("status").textContent = message.confirmed ? "Applying permissions…" : "Checking access…";
    update();
    window.ipc.postMessage(JSON.stringify(message));
  }

  function status(state) {
    if (state.problem) {
      const live = state.mcpEnabled ? "MCP desktop control is on. " : "MCP desktop control is off. ";
      return state.savedMcpEnabled === state.mcpEnabled ? live + state.problem : state.problem;
    }
    if (!state.desktopEnabled) return "The desktop master switch is off in portos.toml.";
    if (!state.bundled) return "To enable access, install Port OS with the computer-use plugin.";
    if (!state.enabled) return state.mcpEnabled ? "MCP desktop access is on. No app grant is active here." : "Computer access is off for local MCP clients.";
    if (state.ready) return "Ready. Screen capture and input are available.";
    if (state.ready === null) return "Access is on. Start the Port OS daemon to check system permissions.";
    if (state.platform === "macos") {
      const missing = [];
      if (state.capturePermission === "denied") missing.push("Screen Recording");
      if (state.inputPermission === "denied") missing.push("Accessibility");
      if (missing.length) return "Allow " + missing.join(" and ") + " in System Settings → Privacy & Security.";
    }
    return "Access is on. Check that the computer-use worker and an interactive desktop are available.";
  }

  function receive(state) {
    pending = false;
    el("error").textContent = state.openError || "";
    if (state.error) {
      el("error").textContent = state.error;
      el("status").textContent = "Check access again to see the current permissions.";
    } else {
      current = state;
      el("status").textContent = status(state);
      const known = new Set(state.allowedApps);
      el("apps").replaceChildren();
      for (const [name, id] of presets[state.platform] || []) {
        const label = document.createElement("label");
        label.className = "check";
        const box = document.createElement("input");
        box.type = "checkbox";
        box.value = id;
        box.checked = known.delete(id);
        label.append(box, name);
        el("apps").append(label);
      }
      el("extra").value = [...known].join("\n");
      el("advanced").open = known.size > 0;
      el("broad").hidden = !state.mcpEnabled || !!state.mcpInstance;
    }
    el("consent").checked = false;
    update();
  }

  el("access").addEventListener("toggle", () => {
    if (el("access").open && !current) send("status");
  });
  el("picks").addEventListener("input", (event) => {
    if (event.target !== el("consent")) el("consent").checked = false;
    update();
  });
  for (const [button, action] of [["apply", "allow"], ["off", "off"], ["refresh", "status"]]) {
    el(button).addEventListener("click", () => send(action));
  }
  for (const id of privacy) el(id).addEventListener("click", () => send(id));
  window.PortosComputerAccess = { receive };
})();
