"use strict";
// Call timings: the tray sends the recordings (`{recordings}`) and each one's timings as
// `portos wifedive timeline --json` worked them out (`{call}`). Every statistic comes from there;
// this page only lays the numbers out.
(() => {
  const $ = (id) => document.getElementById(id);
  const send = (msg) => window.ipc.postMessage(typeof msg === "string" ? msg : JSON.stringify(msg));
  const STATS = ["avg", "p50", "p90", "p99", "max"];
  let recordings = [];
  const calls = {};
  let selected = null;
  let kind = "click";

  const pad = (n) => String(n).padStart(2, "0");
  function when(unix) {
    if (typeof unix !== "number") return "unknown";
    const d = new Date(unix * 1000);
    return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
  }
  function length(ms) {
    if (typeof ms !== "number") return "unknown";
    const s = Math.round(ms / 1000);
    const min = Math.floor(s / 60);
    return min >= 60 ? `${Math.floor(min / 60)} h ${pad(min % 60)} min` : `${min}:${pad(s % 60)}`;
  }
  const build = (b) => (b && b.sha ? `${b.version} · ${b.sha}${b.dirty ? "+dirty" : ""}` : "unknown");
  const ms = (v) => (Math.abs(v) < 1 ? v.toFixed(2) : v.toFixed(1));

  function el(tag, text, className) {
    const e = document.createElement(tag);
    if (text != null) e.textContent = text;
    if (className) e.className = className;
    return e;
  }

  function listRow(r) {
    const c = calls[r.name];
    const t = c && c.status === "ready" ? c.timeline : null;
    const busy = r.in_progress ? "recording now" : c && c.status === "failed" ? "couldn't read" : "…";
    const tr = el("tr");
    tr.tabIndex = 0;
    tr.dataset.name = r.name;
    tr.setAttribute("aria-selected", String(r.name === selected));
    tr.append(
      el("td", when(r.start_unix)),
      el("td", t ? length(t.duration_ms) : busy),
      el("td", t ? String(t.actions) : r.in_progress ? "" : "…"),
      el("td", t ? build(t.build) : ""),
    );
    tr.addEventListener("click", () => choose(r.name));
    tr.addEventListener("keydown", (e) => {
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        choose(r.name);
      }
    });
    return tr;
  }

  function showList() {
    $("loading").hidden = true;
    $("none").hidden = recordings.length > 0;
    $("calls").hidden = recordings.length === 0;
    $("calls").tBodies[0].replaceChildren(...recordings.map(listRow));
  }

  // A call that was still being recorded when last listed has not been read yet.
  const loaded = (name) => Boolean(calls[name]) && calls[name].status !== "in_progress";

  function choose(name) {
    selected = name;
    showList();
    const r = recordings.find((x) => x.name === name);
    if (r && !r.in_progress && !loaded(name)) send({ cmd: "select", name });
    showCall();
  }

  function stat(cells, p) {
    if (p.avg == null) {
      const why = p.n > 0 ? `under 3 samples` : "not recorded";
      const td = el("td", why, "muted");
      td.colSpan = STATS.length;
      cells.append(td);
    } else {
      cells.append(...STATS.map((s) => el("td", ms(p[s]))));
    }
  }

  function row(label, p, className, swatch) {
    const tr = el("tr", null, className);
    const name = el("td");
    if (swatch) name.append(el("i", null, `key ${swatch}`));
    name.append(label);
    tr.append(name, el("td", String(p.n)));
    stat(tr, p);
    return tr;
  }

  // One chart: a thin bar of the parts' averages, a legend and the table.
  function chart(id, b, sleepLabel, wholeLabel) {
    const bar = $(`${id}-bar`);
    const recorded = b.parts.map((p, i) => [p, i]).filter(([p]) => p.avg != null);
    bar.hidden = recorded.length === 0;
    bar.replaceChildren(
      ...recorded.map(([p, i]) => {
        const s = el("span", null, `c${i}`);
        s.style.flexGrow = String(Math.max(p.avg, 0));
        s.title = `${p.name}: ${ms(p.avg)} ms on average (n = ${p.n})`;
        return s;
      }),
    );
    bar.setAttribute("aria-label", recorded.map(([p]) => `${p.name} ${ms(p.avg)} ms`).join(", ") || "nothing recorded");
    const legend = b.parts.map((p, i) => {
      const item = el("span");
      item.append(el("i", null, `key c${i}`), p.avg == null ? `${p.name}: not recorded` : p.name);
      return item;
    });
    const sleep = b.server_sleep && b.server_sleep.n > 0 ? b.server_sleep : null;
    if (sleep) {
      const item = el("span");
      item.append(el("i", null, "key cs"), `${sleepLabel} (not stacked)`);
      legend.push(item);
    }
    $(`${id}-legend`).replaceChildren(...legend);
    const head = el("tr");
    head.append(...["Part", "n", ...STATS.map((s) => `${s} (ms)`)].map((h) => el("th", h)));
    head.firstChild.scope = "col";
    const body = el("tbody");
    body.append(...b.parts.map((p, i) => row(p.name, p, "", `c${i}`)));
    if (sleep) body.append(row(sleepLabel, sleep, "server", "cs"));
    body.append(row(wholeLabel, b.whole, "whole"));
    const thead = el("thead");
    thead.append(head);
    $(`${id}-table`).replaceChildren(thead, body);
  }

  function kinds(t) {
    const select = $("kind");
    const present = t.breakdowns.owner.map((b) => b.kind);
    if (!present.includes(kind)) kind = present.includes("click") ? "click" : present[0];
    select.replaceChildren(
      ...t.breakdowns.owner.map((b) => {
        const o = el("option", `${b.kind} (${b.actions} actions)`);
        o.value = b.kind;
        o.selected = b.kind === kind;
        return o;
      }),
    );
  }

  function details(t) {
    const owner = t.breakdowns.owner.find((b) => b.kind === kind);
    const client = t.breakdowns.client.find((b) => b.kind === kind);
    $("details").hidden = !owner || !client;
    if (!owner || !client) {
      $("call-state").textContent = "No actions in this call.";
      return;
    }
    const basis = client.basis;
    $("basis").textContent = `n = ${owner.whole.n} cycles and ${client.whole.n} actions of ${client.actions} ${kind} actions. Change measured on: ${basis.app_specific} app-specific, ${basis.any_composite} first new composite.`;
    chart("owner", owner, "of which server-requested sleep", "Response cycle (measured)");
    chart("stages", client, "server-requested sleep (the server's time)", "Our whole (measured)");
    $("owner-excluded").textContent = owner.excluded.length ? `Excluded: ${owner.excluded.map((e) => `${e.n} ${e.reason}`).join("; ")}.` : "";
    $("stages-invalid").textContent = client.invalid ? `Invalid: ${client.invalid} actions whose older frame stamps were out of order: counted, not used.` : "";
  }

  function showCall() {
    const r = recordings.find((x) => x.name === selected);
    $("call").hidden = !r;
    if (!r) return;
    const c = calls[r.name];
    $("h-call").textContent = `Call started ${when(r.start_unix)}`;
    const ready = c && c.status === "ready";
    const failed = c && c.status === "failed";
    $("open").hidden = !ready;
    $("details").hidden = !ready;
    $("error").hidden = !failed;
    $("call-state").textContent = r.in_progress
      ? "This call is still being recorded. Its timings come once it ends."
      : !loaded(r.name)
        ? "Working out timings…"
        : "";
    // The tray sends a reason and a fixed message, never what portos printed.
    if (failed) {
      const e = c.error || {};
      $("error-text").textContent = `${e.message || "Port OS couldn’t work out this call’s timings."}${e.reason ? ` (${e.reason})` : ""}`;
    }
    if (ready) {
      kinds(c.timeline);
      details(c.timeline);
    }
  }

  window.portosTimings = (msg) => {
    if (msg && Array.isArray(msg.recordings)) {
      recordings = msg.recordings;
      if (!recordings.some((r) => r.name === selected)) {
        const first = recordings.find((r) => !r.in_progress) || recordings[0];
        selected = first ? first.name : null;
      }
      showList();
      showCall();
    }
    if (msg && msg.call && msg.call.name) {
      calls[msg.call.name] = msg.call;
      showList();
      if (msg.call.name === selected) showCall();
    }
  };

  $("kind").addEventListener("change", (e) => {
    kind = e.target.value;
    showCall();
  });
  $("open").addEventListener("click", () => send({ cmd: "open", name: selected }));
  $("retry").addEventListener("click", () => {
    delete calls[selected];
    send({ cmd: "select", name: selected });
    showCall();
  });
  // Choosing the menu item again looks for new recordings.
  window.portosTimingsReload = () => send("load");
  send("load");
})();
