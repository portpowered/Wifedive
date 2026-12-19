// The interactive timeline: message lanes by direction and category, speech, the server's side, memory
// acknowledgements and one lane per action type with each action split into its stages. `DATA` is set
// by the page; times are milliseconds on the recording's axis.

const C = {
  grey: "#aeaeb2", amber: "#ff9f0a", blue: "#0a84ff", indigo: "#5e5ce6", purple: "#bf5af2", green: "#30d158",
  red: "#ff375f", sky: "#64d2ff", teal: "#40c8e0", dark: "#636366", light: "#d1d1d6",
};
// Each action stamp after `received`, in stage order, with the stage that ends at it and its colour.
const STAMPS = [
  ["decoded", "receive → dispatch", C.grey], ["staged", "receive → dispatch", C.grey], ["selected", "receive → dispatch", C.grey],
  ["dispatched", "receive → dispatch", C.grey], ["decided", "receive → dispatch", C.grey], ["input_first", "wait for input", C.amber],
  ["input_last", "input / execute", C.blue], ["executed", "input / execute", C.blue], ["presented", "on screen (ink)", C.indigo],
  ["result_queued", "result sent", C.purple], ["result_sent", "result sent", C.purple], ["frame_captured", "visible", C.green],
  ["frame_composed", "visible", C.green], ["visible change", "visible", C.green], ["frame_arrived", "visible", C.green],
  ["frame_encode_start", "visible", C.green], ["frame_encoded", "visible", C.green], ["frame_sent", "visible", C.green],
];
const ACK = [["applied", "apply", C.grey], ["committed", "commit", C.blue], ["ack_queued", "queue", C.amber], ["ack_sent", "send", C.green]];
const CATEGORY = { commands: C.amber, memory: C.blue, telemetry: C.teal, control: C.dark };
const LABEL = 180, INDENT = 16, GROUP = 18, ROW = 16, LANE = 20, AXIS = 22, BAR = 12;
const MIN_TICK_GAP = 60, CHAR_PX = 6.5, TICK_PAD = 12, MIN_SPAN = 0.01, SEPARATOR_PX = 4, CLICK_PX = 3, LABEL_CHARS = 24;
const DECADES = 20, MS_PER_S = 1000, ZOOM_RATE = 0.002, ZOOM_PAD = 0.15, FALLBACK_WIDTH = 1000, MIN_PLOT = 200;
const svg = document.getElementById("chart"), tip = document.getElementById("tip"), detail = document.getElementById("detail");
const fmt = (ms) => ms == null ? "–" : ms.toFixed(ms < 10 ? 2 : 1);
const esc = (s) => String(s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]);
const tipText = (lines) => lines.filter((l) => l != null && l !== "").join("\n");

// An action's stamps in time order, `received` first: [{key, t, stage, colour}].
function points(a) {
  const s = a.stamps, out = [];
  if (s.received != null) out.push({ key: "received", t: s.received, stage: "received", colour: C.grey });
  for (const [key, stage, colour] of STAMPS) {
    const t = key === "visible change" ? (s.frame_captured == null && s.frame_composed == null ? a.visible : null) : s[key];
    if (t != null) out.push({ key, t, stage, colour });
  }
  return out.sort((p, q) => p.t - q.t);
}
function ackPoints(m) {
  const out = m.stamps.received == null ? [] : [{ key: "received", t: m.stamps.received, stage: "received", colour: C.grey }];
  for (const [key, stage, colour] of ACK) if (m.stamps[key] != null) out.push({ key, t: m.stamps[key], stage, colour });
  return out.sort((p, q) => p.t - q.t);
}
const extent = (pts) => pts.length ? [pts[0].t, pts[pts.length - 1].t] : [0, 0];

// Items that overlap in time go on separate rows of their lane.
function pack(items, span) {
  const ends = [];
  for (const it of items) {
    const [a, b] = span(it);
    let row = ends.findIndex((end) => end < a);
    if (row < 0) { row = ends.length; ends.push(b); } else { ends[row] = b; }
    it.row = row;
  }
  return Math.max(ends.length, 1);
}

function actionTip(a, seg) {
  const head = seg ? `${seg.stage}: ${seg.from.key} → ${seg.to.key}  ${fmt(seg.to.t - seg.from.t)} ms` : "";
  return tipText([head, `${a.type}  ${a.command_id ?? ""}`, `action ${a.action ?? "–"}  batch ${a.batch_seq ?? "–"}  outcome ${a.outcome ?? "–"}`, "click for every stage"]);
}

// The lanes, grouped: {name, lanes: [{name, title, kind, items, rows}]}.
const groups = [];
function group(name, lanes) { if (lanes.length) groups.push({ name, lanes }); }
function lane(name, kind, items, span, title) { return { name, kind, items, title: title ?? name, rows: span ? pack(items, span) : 1 }; }
for (const [dir, name] of [["in", "server → us"], ["out", "us → server"]]) {
  group(name, DATA.message_lanes.filter((l) => l.dir === dir).map((l) =>
    lane(l.cat, "message", DATA.messages.filter((m) => (m.in ? "in" : "out") === dir && m.cat === l.cat))));
}
group("call", DATA.speech.length ? [lane("speech", "speech", DATA.speech, (s) => [s.start, s.end ?? s.start])] : []);
group("server side", [
  DATA.decisions.length && lane("decision", "decision", DATA.decisions, (d) => [d.capture, d.ready]),
  DATA.gaps.length && lane("gap", "gap", DATA.gaps, (g) => [g.from, g.to]),
].filter(Boolean));
group("memory", DATA.acks.length ? [lane("update → ack", "ack", DATA.acks, (m) => extent(ackPoints(m)))] : []);
const types = [...new Set(DATA.actions.map((a) => a.type))].sort();
group("actions", types.map((t) => {
  const short = t.length > LABEL_CHARS ? t.slice(0, LABEL_CHARS - 1) + "…" : t;
  return lane(short, "action", DATA.actions.filter((a) => a.type === t), (a) => extent(points(a)), t);
}));

let height = AXIS;
for (const g of groups) {
  g.y = height; height += GROUP;
  for (const l of g.lanes) { l.y = height; height += Math.max(LANE, l.rows * ROW + 4); }
}
svg.setAttribute("height", height + 4);
const whole = [0, Math.max(DATA.end, 1)];
let view = whole.slice();

function el(name, attrs, parent, tipString) {
  const e = document.createElementNS("http://www.w3.org/2000/svg", name);
  for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
  if (tipString) e.dataset.tip = tipString;
  (parent ?? svg).appendChild(e);
  return e;
}

// `ms` or `s` labels with as many decimals as `step` needs.
function tickFormat(step) {
  if (step >= MS_PER_S) {
    const d = Math.max(0, -Math.floor(Math.log10(step / MS_PER_S) + 1e-9));
    return (t) => `${(t / MS_PER_S).toFixed(d)} s`;
  }
  const d = Math.max(0, -Math.floor(Math.log10(step) + 1e-9));
  return (t) => `${t.toFixed(d)} ms`;
}
// The smallest 1, 2 or 5 × 10ⁿ ms step whose labels, at `k` px per ms, never touch.
function ticks(t0, t1, k) {
  const first = Math.floor(Math.log10(MIN_TICK_GAP / k)), from = Number.isFinite(first) ? first : 0;
  for (let e = from; e < from + DECADES; e++) {
    for (const m of [1, 2, 5]) {
      const step = m * Math.pow(10, e), format = tickFormat(step);
      const widest = Math.max(format(t0).length, format(t1).length, format(-step).length) * CHAR_PX + TICK_PAD;
      if (step * k >= Math.max(MIN_TICK_GAP, widest)) return { step, format };
    }
  }
  return { step: t1 - t0, format: tickFormat(t1 - t0) };
}

const wfSvg = document.getElementById("waterfall"), wfAxis = document.getElementById("wf-axis");
const WF_ROW = 16, WF_BAR = 10, WF_SEG = { "server → us": C.light, "received → input": C.amber, "input → result sent": C.blue,
  "result → visible": C.green, "result → presented": C.indigo };
function svgEl(parent, name, attrs, tipString) {
  const e = document.createElementNS("http://www.w3.org/2000/svg", name);
  for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
  if (tipString) e.dataset.tip = tipString;
  parent.appendChild(e);
  return e;
}
// The waterfall: one fixed-height row per command on the main timeline's axis and view.
function drawWaterfall() {
  const width = Math.max(wfSvg.clientWidth || FALLBACK_WIDTH, LABEL + MIN_PLOT), [t0, t1] = view, k = (width - LABEL) / (t1 - t0);
  const x = (t) => LABEL + (t - t0) * k, rows = DATA.waterfall;
  wfAxis.textContent = ""; wfSvg.textContent = "";
  wfSvg.setAttribute("height", rows.length * WF_ROW + 4);
  const { step, format } = ticks(t0, t1, k);
  const grid = svgEl(wfSvg, "g", {});
  for (let i = Math.ceil(t0 / step); i * step <= t1; i++) {
    const t = i * step;
    svgEl(wfAxis, "text", { x: x(t) + 3, y: 14, fill: "#8e8e93" }).textContent = format(t);
    svgEl(grid, "line", { x1: x(t), x2: x(t), y1: 0, y2: rows.length * WF_ROW + 4, stroke: "#f2f2f7" });
  }
  const clip = svgEl(svgEl(wfSvg, "defs", {}), "clipPath", { id: "wfplot" });
  svgEl(clip, "rect", { x: LABEL, y: 0, width: width - LABEL, height: rows.length * WF_ROW + 4 });
  const plot = svgEl(wfSvg, "g", { "clip-path": "url(#wfplot)" });
  rows.forEach((r, n) => {
    const y = n * WF_ROW + 2, a = DATA.actions[r.action];
    const label = r.label.length > LABEL_CHARS + 8 ? r.label.slice(0, LABEL_CHARS + 7) + "…" : r.label;
    svgEl(wfSvg, "text", { x: 4, y: y + WF_BAR, fill: "#3a3a3c" }, r.label).textContent = label;
    const pts = points(a), head = `${r.label}  outcome ${a.outcome ?? "–"}`;
    const stamps = pts.map((p, i) => `${p.key.padEnd(15)} ${fmt(p.t)} ms${i ? `  (+${fmt(p.t - pts[i - 1].t)})` : ""}`);
    for (const g of r.segments) {
      if (g.to < t0 || g.from > t1) continue;
      const rect = svgEl(plot, "rect", { x: x(g.from), y, width: Math.max(x(g.to) - x(g.from), 1.5), height: WF_BAR, fill: WF_SEG[g.stage] ?? C.grey },
        tipText([`${g.stage}  ${fmt(g.to - g.from)} ms`, head, "", ...stamps, "", "click for every stage"]));
      rect._detail = () => showAction(a);
    }
    if (r.note) {
      const end = r.segments.length ? r.segments[r.segments.length - 1].to : 0;
      svgEl(plot, "text", { x: x(end) + 5, y: y + WF_BAR, fill: "#8e8e93" }, r.note).textContent = "◦ " + r.note.split(":")[0];
    }
  });
  svgEl(wfSvg, "line", { x1: LABEL, x2: LABEL, y1: 0, y2: rows.length * WF_ROW + 4, stroke: "#d1d1d6" });
}

function draw() {
  drawWaterfall();
  svg.textContent = "";
  const width = Math.max(svg.clientWidth || FALLBACK_WIDTH, LABEL + MIN_PLOT), [t0, t1] = view, k = (width - LABEL) / (t1 - t0);
  const x = (t) => LABEL + (t - t0) * k, inView = (a, b) => b >= t0 && a <= t1;
  const clip = el("clipPath", { id: "plot" }, el("defs", {}));
  el("rect", { x: LABEL, y: 0, width: width - LABEL, height }, clip);
  const { step, format } = ticks(t0, t1, k);
  for (let i = Math.ceil(t0 / step); i * step <= t1; i++) {
    const t = i * step;
    el("line", { x1: x(t), x2: x(t), y1: AXIS - 4, y2: height, stroke: "#f2f2f7" });
    el("text", { x: x(t) + 3, y: AXIS - 8, fill: "#8e8e93" }).textContent = format(t);
  }
  for (const g of groups) {
    el("rect", { x: 0, y: g.y, width, height: GROUP, fill: "#f5f5f7" });
    el("text", { x: 4, y: g.y + GROUP - 5, fill: "#1d1d1f", "font-weight": 600 }).textContent = g.name;
    for (const l of g.lanes) {
      el("text", { x: INDENT, y: l.y + ROW - 3, fill: "#3a3a3c" }, null, l.title).textContent = l.name;
      el("line", { x1: 0, x2: width, y1: l.y + Math.max(LANE, l.rows * ROW + 4), y2: l.y + Math.max(LANE, l.rows * ROW + 4), stroke: "#e5e5ea" });
    }
  }
  el("line", { x1: LABEL, x2: LABEL, y1: AXIS, y2: height, stroke: "#d1d1d6" });
  const plot = el("g", { "clip-path": "url(#plot)" });
  const bar = (a, b, top, colour, text, h = BAR) => {
    if (!inView(a, b)) return null;
    return el("rect", { x: x(a), y: top, width: Math.max(x(b) - x(a), 1.5), height: h, fill: colour }, plot, text);
  };
  // Stage segments with a white line between two that are both wide enough to tell apart.
  const staged = (pts, top, item, show, tipOf) => {
    if (pts.length === 1) { const r = bar(pts[0].t, pts[0].t, top, C.grey, tipOf(null)); if (r) r._detail = () => show(item); }
    for (let i = 1; i < pts.length; i++) {
      const seg = { from: pts[i - 1], to: pts[i], stage: pts[i].stage };
      if (seg.to.t === seg.from.t) continue;
      const r = bar(seg.from.t, seg.to.t, top, seg.to.colour, tipOf(seg));
      if (r) r._detail = () => show(item);
      const left = i > 1 ? x(pts[i - 1].t) - x(pts[i - 2].t) : 0, right = x(seg.to.t) - x(seg.from.t);
      if (i > 1 && left >= SEPARATOR_PX && right >= SEPARATOR_PX) {
        el("line", { x1: x(seg.from.t), x2: x(seg.from.t), y1: top, y2: top + BAR, stroke: "#fff", "stroke-width": 1 }, plot);
      }
    }
  };
  for (const l of groups.flatMap((g) => g.lanes)) {
    const top = (it) => l.y + (it.row ?? 0) * ROW + 2;
    for (const it of l.items) {
      if (l.kind === "message") {
        if (!inView(it.t, it.t)) continue;
        el("rect", { x: x(it.t) - 1, y: l.y + 2, width: 2, height: ROW - 2, fill: CATEGORY[it.cat] ?? C.dark }, plot,
          tipText([`${it.log ? "log" : it.in ? "in" : "out"}  ${it.type}`, it.label, `at ${fmt(it.t)} ms`]));
      } else if (l.kind === "speech") {
        bar(it.start, it.end ?? it.start, top(it), C.sky, `speech turn ${it.turn}\nstart ${fmt(it.start)}  end ${fmt(it.end)}`);
      } else if (l.kind === "decision") {
        bar(it.capture, it.ready, top(it), C.red, tipText([`server decision for ${it.type ?? "command"}  ${it.command_id}`,
          `frame captured ${fmt(it.capture)}`, `ready ${fmt(it.ready)}  (+${fmt(it.decision)} ms)`, it.execution == null ? "" : `execution ${fmt(it.execution)} ms`]));
      } else if (l.kind === "gap") {
        bar(it.from, it.to, top(it), C.light, tipText([`server gap before ${it.type}  ${it.command_id ?? ""}`,
          `our last result ${fmt(it.from)}`, `command arrived ${fmt(it.to)}  (+${fmt(it.to - it.from)} ms)`]));
      } else if (l.kind === "ack") {
        staged(ackPoints(it), top(it), it, showAck, (seg) => tipText([seg && `${seg.stage}  ${fmt(seg.to.t - seg.from.t)} ms`,
          `memory ${it.update_id ?? ""}  revision ${it.revision ?? "–"}`, "click for every stage"]));
      } else {
        staged(points(it), top(it), it, showAction, (seg) => actionTip(it, seg));
      }
    }
  }
}

// The detail panel: every stamp with its time, time since received and since the stamp before.
function stageTable(pts) {
  const r = pts.length ? pts[0].t : null;
  const rows = pts.map((p, i) => `<tr><td><i style="display:inline-block;width:10px;height:10px;margin-right:6px;background:${p.colour}"></i>` +
    `${esc(p.key)}</td><td>${esc(p.stage)}</td><td>${fmt(p.t)}</td><td>${fmt(p.t - r)}</td><td>${i ? fmt(p.t - pts[i - 1].t) : ""}</td></tr>`);
  return "<table><thead><tr><th>stamp</th><th>stage</th><th>at (ms)</th><th>since first (ms)</th><th>since previous (ms)</th></tr></thead>" +
    `<tbody>${rows.join("")}</tbody></table>`;
}
function showDetail(head, pts) {
  detail.innerHTML = `<h3>${head} <button id="zoom" type="button">Zoom to it</button></h3>` + stageTable(pts);
  document.getElementById("zoom").onclick = () => {
    const [a, b] = extent(pts), pad = Math.max((b - a) * ZOOM_PAD, MIN_SPAN);
    view = [a - pad, b + pad];
    draw();
  };
}
const NS_PER_MS = 1e6;
// The executor's steps: each SendInput span, and the gap since the previous step ended.
function stepsText(steps) {
  if (!Array.isArray(steps) || !steps.length) return "";
  return "  steps " + steps.map((s, i) => {
    const send = s.send_start_ns != null && s.send_end_ns != null ? fmt((s.send_end_ns - s.send_start_ns) / NS_PER_MS) : "–";
    const gap = i ? ` after ${fmt((s.start_ns - steps[i - 1].end_ns) / NS_PER_MS)}` : "";
    const hook = s.hook_entered_ns != null && s.send_start_ns != null
      ? ` (our hook at +${fmt((s.hook_entered_ns - s.send_start_ns) / NS_PER_MS)} for ${fmt((s.hook_left_ns - s.hook_entered_ns) / NS_PER_MS)})` : "";
    return `${s.kind} send ${send}${hook}${gap}`;
  }).join(", ");
}
function showAction(a) {
  const x = a.extra || {};
  let extra = x.ticks_waited != null ? `  ticks waited ${x.ticks_waited}  waiting for ${x.waiting_for ?? "–"}` : "";
  if (x.waited_for) extra += `  queued behind action ${x.waited_for.action ?? "–"} (${x.waited_for.kind}) for ${fmt(x.waited_for.overlap_ns / NS_PER_MS)}`;
  extra += stepsText(x.input_steps);
  const ev = x.evidence, input = a.stamps && a.stamps.input_last;
  if (ev && input != null) {
    const after = (t) => (t == null ? "–" : `+${fmt(t - input)}`);
    extra += `  after input_last: any composite ${after(ev.first_frame)}, any change ${after(ev.first_change)}, app-specific ${after(ev.first_region)}`;
  }
  showDetail(esc(`${a.type}  ${a.command_id ?? ""}  action ${a.action ?? "–"}  batch ${a.batch_seq ?? "–"}  outcome ${a.outcome ?? "–"}${extra}`), points(a));
}
function showAck(m) { showDetail(esc(`memory ${m.update_id ?? ""}  revision ${m.revision ?? "–"}`), ackPoints(m)); }

function legend() {
  const item = (name, colour) => `<span><i style="background:${colour}"></i>${esc(name)}</span>`;
  const stages = [...new Map(STAMPS.map(([, stage, colour]) => [stage, colour])).entries()];
  document.getElementById("legend").innerHTML = [
    "<b>messages</b>" + Object.entries(CATEGORY).map(([n, c]) => item(n, c)).join(""),
    "<b>waterfall</b>" + Object.entries(WF_SEG).map(([n, c]) => item(n, c)).join("") +
    "<br><b>action stages</b>" + stages.map(([n, c]) => item(n, c)).join(""),
    "<b>memory</b>" + ACK.map(([, n, c]) => item(n, c)).join("") +
      "<b>server</b>" + item("decision (frame → ready)", C.red) + item("gap (our result → next command)", C.light) + "<b>call</b>" + item("speech", C.sky),
  ].join("<br>");
}

function interact(target) {
  target.addEventListener("wheel", (e) => {
    e.preventDefault();
    const [t0, t1] = view, at = t0 + (e.offsetX - LABEL) / (target.clientWidth - LABEL) * (t1 - t0);
    const span = Math.max((t1 - t0) * Math.exp(e.deltaY * ZOOM_RATE), MIN_SPAN), share = (at - t0) / (t1 - t0);
    view = [at - share * span, at - share * span + span];
    draw();
  }, { passive: false });
  target.addEventListener("mousedown", (e) => { drag = { x: e.clientX, view: view.slice(), moved: false, width: target.clientWidth }; target.classList.add("drag"); });
}
let drag = null;
for (const t of [svg, wfSvg, wfAxis]) interact(t);
window.addEventListener("mouseup", (e) => {
  if (drag && !drag.moved && e.target._detail) e.target._detail();
  drag = null;
  for (const t of [svg, wfSvg, wfAxis]) t.classList.remove("drag");
});
window.addEventListener("mousemove", (e) => {
  if (drag && Math.abs(e.clientX - drag.x) > CLICK_PX) drag.moved = true;
  if (drag && drag.moved) {
    const shift = (e.clientX - drag.x) / (drag.width - LABEL) * (drag.view[1] - drag.view[0]);
    view = [drag.view[0] - shift, drag.view[1] - shift];
    draw();
  }
  const text = !drag && e.target.dataset && e.target.dataset.tip;
  tip.style.display = text ? "block" : "none";
  if (text) { tip.textContent = text; tip.style.left = e.clientX + 12 + "px"; tip.style.top = e.clientY + 12 + "px"; }
});
window.addEventListener("resize", draw);
document.getElementById("reset").onclick = () => { view = whole.slice(); draw(); };

// The breakdown charts: each kind switch shows its chart's view for that kind of action.
for (const select of document.querySelectorAll("select[data-chart]")) {
  const views = document.querySelectorAll(`#${select.dataset.chart} .kind-view`);
  select.addEventListener("change", () => { for (const v of views) v.hidden = v.dataset.kind !== select.value; });
}

document.getElementById("title").textContent = `Wifedive call ${DATA.title}` + (DATA.legacy ? " (older recording: bars from messages and e2e rows)" : "");
legend();
draw();
