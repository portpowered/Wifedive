"use strict";
(() => {
  const $ = (id) => document.getElementById(id);
  const send = (action) => window.ipc.postMessage(action);
  const refresh = () => send("load");
  const number = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 });
  const stamp = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });

  function label(minutes, fallback) {
    if (!minutes) return fallback;
    if (minutes === 10080) return "Weekly";
    if (minutes % 1440 === 0) return minutes / 1440 + "-day";
    if (minutes % 60 === 0) return minutes / 60 + "-hour";
    return minutes + "-minute";
  }

  function resetText(at) {
    const mins = Math.ceil((at - Date.now()) / 60000);
    if (mins <= 0 || mins >= 1440) return "Resets at " + stamp.format(at);
    const hours = Math.floor(mins / 60);
    return "Resets in " + (hours ? hours + " h " : "") + (mins % 60) + " min";
  }

  function drawWindow(w, fallback) {
    const name = label(w.windowDurationMins, fallback);
    const group = document.createElement("div");
    group.className = "window";
    const row = document.createElement("div");
    row.className = "row";
    const value = document.createElement("span");
    value.className = "value";
    value.textContent = w.usedPercent + "% used";
    row.append(name, value);
    const bar = document.createElement("progress");
    bar.max = 100;
    bar.value = w.usedPercent;
    bar.setAttribute("aria-label", name);
    group.append(row, bar);
    if (w.resetsAt && Number.isFinite(new Date(w.resetsAt * 1000).getTime())) {
      const reset = document.createElement("p");
      reset.className = "reset";
      reset.textContent = resetText(w.resetsAt * 1000);
      group.append(reset);
    }
    $("windows").append(group);
  }

  function drawCredits(usage) {
    const c = usage.credits;
    const balance = Number.isFinite(c?.balance) ? number.format(c.balance) : "Not reported";
    $("balance").textContent = c?.unlimited ? "Unlimited" : balance;
    const warnings = [];
    const depleted = ["workspace_owner_credits_depleted", "workspace_member_credits_depleted"].includes(usage.rateLimitReachedType);
    if ((c?.hasCredits === false || depleted) && !c?.unlimited) warnings.push("Credits are exhausted.");
    if (c?.overageLimitReached) warnings.push("Overage limit reached.");
    if (usage.spendControlReached) warnings.push("Spend control reached.");
    $("warnings").hidden = !warnings.length;
    $("warnings").textContent = warnings.join(" ");
  }

  function drawGrok({ voice, grokVoiceUsage: usage }) {
    $("grok-title").textContent = voice ? "Grok Voice" : "Grok tasks";
    $("grok-meter").hidden = !usage;
    $("grok-unavailable").hidden = !voice || !!usage;
    if (!usage) return;
    const minutes = usage.connectedMillis / 60000;
    const duration = minutes > 0 && minutes < 0.01 ? "< " + number.format(0.01) : number.format(minutes);
    $("grok-time").textContent = duration + " min";
    $("grok-calls").textContent = number.format(usage.calls);
  }

  window.portosUsage = (usage) => {
    const grok = usage?.provider === "grok";
    $("loading").hidden = true;
    $("error").hidden = !!usage;
    $("snapshot").hidden = !usage || grok;
    $("grok").hidden = !grok;
    $("windows").replaceChildren();
    if (!usage) return;
    if (grok) return drawGrok(usage);
    const { primary, secondary } = usage;
    if (primary) drawWindow(primary, "Primary");
    if (secondary) drawWindow(secondary, "Secondary");
    $("none").hidden = !!(primary || secondary);
    drawCredits(usage);
    const full = [primary, secondary].filter((w) => w?.usedPercent >= 100);
    const resets = full.every((w) => w.resetsAt > 0) ? full.map((w) => w.resetsAt) : [];
    const at = new Date(Math.max(0, ...resets) * 1000);
    $("limit").hidden = !usage.limitReached;
    $("limit").textContent = at.getTime() ? "You've reached your limit; it resets at " + stamp.format(at) + "." : "You've reached your limit.";
  };

  $("sign-in").onclick = () => send("sign-in");
  window.addEventListener("focus", refresh);
  window.setInterval(refresh, 60000);
  refresh();
})();
