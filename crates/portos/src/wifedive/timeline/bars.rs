//! The breakdown charts as static HTML: per kind of action a legend, one stacked horizontal bar per
//! statistic (average, p90, p99, max) with the measured whole beside it, and the same numbers as a
//! table. Each segment carries its numbers as a hover tooltip (`data-tip`) and an SVG `<title>`.

use std::fmt::Write as _;

use super::breakdown::{Breakdown, Breakdowns, Part};
use super::report::esc;
use super::stats::Spread;

/// Segment colours in part order; parts after the sixth reuse them, hatched.
pub const COLOURS: [&str; 6] = ["#257de0", "#f47230", "#00b894", "#f2a600", "#b5b5b5", "#ee7fac"];
const TEXT: &str = "#191919";
const MUTED: &str = "#666666";
const GRID: &str = "#e6e6e6";
const WIDTH: f64 = 1000.0;
const LEFT: f64 = 96.0;
const PLOT: f64 = 620.0;
const TOP: f64 = 8.0;
const BAR: f64 = 34.0;
const ROW_GAP: f64 = 18.0;
const AXIS: f64 = 40.0;
const TICK_DROP: f64 = 16.0;
const UNIT_DROP: f64 = 32.0;
const LABEL_PAD: f64 = 12.0;
const WHOLE_PAD: f64 = 8.0;
/// From a bar's middle to its labels' baseline.
const BASELINE: f64 = 5.0;
/// The white gap between two segments.
pub const SEGMENT_GAP: f64 = 2.0;
const MIN_SEGMENT: f64 = 0.5;
/// The narrowest segment that gets its value written inside.
const INSIDE_LABEL: f64 = 34.0;
/// Past this many times the p99 bar, the max bar is cut rather than squashing the others.
const CUT_RATIO: f64 = 2.0;
const HEADROOM: f64 = 1.1;
const MAX_TICKS: f64 = 8.0;
const NICE: [f64; 3] = [1.0, 2.0, 5.0];
const HATCH: f64 = 6.0;
const HATCH_STRIPE: f64 = 2.0;
const PERCENT: f64 = 100.0;
const DEFAULT_KIND: &str = "click";

fn avg(s: &Spread) -> f64 {
    s.avg
}
fn p90(s: &Spread) -> f64 {
    s.p90
}
fn p99(s: &Spread) -> f64 {
    s.p99
}
fn max(s: &Spread) -> f64 {
    s.max
}

/// A statistic: its name and how to read it from a spread.
type Stat = (&'static str, fn(&Spread) -> f64);

/// The bars, top to bottom.
const STATS: [Stat; 4] = [("Average", avg), ("p90", p90), ("p99", p99), ("Max", max)];

/// `12.3`, or `0.42` under a millisecond.
fn ms(v: f64) -> String {
    if v.abs() < 1.0 { format!("{v:.2}") } else { format!("{v:.1}") }
}

/// The smallest 1, 2 or 5 × 10ⁿ at least `least`.
fn nice_step(least: f64) -> f64 {
    if least <= 0.0 || !least.is_finite() {
        return 1.0;
    }
    let decade = 10f64.powf(least.log10().floor());
    NICE.iter().map(|m| m * decade).find(|s| *s >= least).unwrap_or(decade * 10.0)
}

/// The fill of part `i`: a colour, or for parts after the sixth that colour hatched.
fn fill(id: &str, i: usize) -> String {
    let colour = COLOURS.get(i % COLOURS.len()).copied().unwrap_or(MUTED);
    if i < COLOURS.len() { colour.to_owned() } else { format!("url(#{id}-h{i})") }
}

/// A legend swatch's CSS background for part `i`.
fn swatch(i: usize) -> String {
    let colour = COLOURS.get(i % COLOURS.len()).copied().unwrap_or(MUTED);
    if i < COLOURS.len() { colour.to_owned() } else { format!("repeating-linear-gradient(45deg,{colour} 0 3px,#fff 3px 5px)") }
}

/// One bar: the statistic's name, each part's value (`None`: not recorded) and the whole's.
struct Bar {
    stat: &'static str,
    parts: Vec<Option<f64>>,
    whole: Option<f64>,
}

impl Bar {
    fn stacked(&self) -> f64 {
        self.parts.iter().flatten().map(|v| v.max(0.0)).sum()
    }

    fn length(&self) -> f64 {
        self.stacked().max(self.whole.unwrap_or(0.0))
    }
}

/// The chart's SVG, or `None` when nothing in it was recorded.
fn svg(id: &str, title: &str, b: &Breakdown) -> Option<String> {
    let bars: Vec<Bar> = STATS
        .iter()
        .map(|(stat, pick)| Bar {
            stat,
            parts: b.parts.iter().map(|p| p.spread.as_ref().map(pick)).collect(),
            whole: b.whole.spread.as_ref().map(pick),
        })
        .collect();
    let full = bars.iter().map(Bar::length).fold(0.0, f64::max);
    if full <= 0.0 && bars.iter().all(|b| b.parts.iter().all(Option::is_none) && b.whole.is_none()) {
        return None;
    }
    let body = bars.iter().filter(|b| b.stat != "Max").map(Bar::length).fold(0.0, f64::max);
    let limit = if body <= 0.0 || full <= CUT_RATIO * body { full } else { body * HEADROOM };
    let step = nice_step(limit / MAX_TICKS);
    let limit = (limit / step).ceil().max(1.0) * step;
    #[allow(clippy::cast_precision_loss)]
    let bottom = TOP + bars.len() as f64 * (BAR + ROW_GAP) - ROW_GAP;
    let height = bottom + AXIS;
    let mut svg = format!(
        r#"<svg class="bars" viewBox="0 0 {WIDTH} {height}" width="{WIDTH}" height="{height}" role="img" aria-label="{}: stacked bars per statistic; the table below has the numbers">"#,
        esc(title)
    );
    svg.push_str("<defs>");
    for i in COLOURS.len()..b.parts.len() {
        let colour = COLOURS.get(i % COLOURS.len()).copied().unwrap_or(MUTED);
        let _ = write!(
            svg,
            r##"<pattern id="{id}-h{i}" width="{HATCH}" height="{HATCH}" patternUnits="userSpaceOnUse" patternTransform="rotate(45)"><rect width="{HATCH}" height="{HATCH}" fill="{colour}"/><rect width="{HATCH_STRIPE}" height="{HATCH}" fill="#ffffff" opacity="0.7"/></pattern>"##
        );
    }
    svg.push_str("</defs>");
    axis(&mut svg, limit, step, bottom);
    for (row, bar) in (0u32..).zip(&bars) {
        bar_row(&mut svg, id, b, bar, f64::from(row), limit);
    }
    svg.push_str("</svg>");
    Some(svg)
}

/// The grid, its tick labels and the unit under the bars, on an axis from 0 to `limit` ms.
fn axis(svg: &mut String, limit: f64, step: f64, bottom: f64) {
    let scale = PLOT / limit;
    let mut tick = 0.0;
    while tick <= limit * (1.0 + f64::EPSILON) {
        let x = LEFT + tick * scale;
        let _ = write!(
            svg,
            r#"<line x1="{x:.1}" y1="{}" x2="{x:.1}" y2="{}" stroke="{GRID}"/><text x="{x:.1}" y="{}" font-size="11" fill="{MUTED}" text-anchor="middle">{}</text>"#,
            TOP - 4.0,
            bottom + 4.0,
            bottom + TICK_DROP,
            ms(tick).trim_end_matches('0').trim_end_matches('.')
        );
        tick += step;
    }
    let _ = write!(
        svg,
        r#"<text x="{}" y="{}" font-size="12" fill="{MUTED}" text-anchor="middle">ms</text>"#,
        LEFT + PLOT / 2.0,
        bottom + UNIT_DROP
    );
}

/// Bar number `row`: its statistic, its segments (cut at `limit` ms) and the measured whole beside it.
fn bar_row(svg: &mut String, id: &str, b: &Breakdown, bar: &Bar, row: f64, limit: f64) {
    let scale = PLOT / limit;
    let end = LEFT + PLOT;
    let y = TOP + row * (BAR + ROW_GAP);
    let mid = y + BAR / 2.0 + BASELINE;
    let _ = write!(
        svg,
        r#"<text x="{}" y="{mid:.1}" font-size="14" font-weight="600" fill="{TEXT}" text-anchor="end">{}</text>"#,
        LEFT - LABEL_PAD,
        bar.stat
    );
    let stacked = bar.stacked();
    let mut x = LEFT;
    for (i, (part, value)) in b.parts.iter().zip(&bar.parts).enumerate() {
        let Some(v) = *value else { continue };
        let w = v.max(0.0) * scale;
        let shown = w.min(end - x).max(0.0);
        if shown > 0.0 {
            let share = if stacked > 0.0 {
                format!(", {:.0}% of the stacked {} ms", PERCENT * v.max(0.0) / stacked, ms(stacked))
            } else {
                String::new()
            };
            let tip = format!("{} · {}: {} ms{share} (n = {})", bar.stat, part.name, ms(v), part.n);
            let _ = write!(
                svg,
                r#"<rect x="{x:.1}" y="{y:.1}" width="{:.1}" height="{BAR}" fill="{}" data-part="{i}" data-tip="{}"><title>{}</title></rect>"#,
                (shown - SEGMENT_GAP).max(MIN_SEGMENT),
                fill(id, i),
                esc(&tip),
                esc(&tip)
            );
            if shown >= INSIDE_LABEL {
                let label = if v.abs() < 10.0 { format!("{v:.1}") } else { format!("{v:.0}") };
                let _ = write!(
                    svg,
                    r#"<text x="{:.1}" y="{mid:.1}" font-size="12" fill="{TEXT}" text-anchor="middle" pointer-events="none">{label}</text>"#,
                    x + (shown - SEGMENT_GAP) / 2.0
                );
            }
        }
        x += w;
    }
    let cut = stacked > limit;
    let mut label = if b.parts.iter().any(|p| p.spread.is_some()) { format!("{} ms", ms(stacked)) } else { String::new() };
    let whole = bar.whole.map_or_else(|| "whole not recorded".to_owned(), |w| format!("whole {} ms", ms(w)));
    label = if label.is_empty() { whole } else { format!("{label} · {whole}") };
    if cut {
        label.push_str(" (bar cut)");
    }
    let _ = write!(
        svg,
        r#"<text x="{:.1}" y="{mid:.1}" font-size="13" font-weight="600" fill="{TEXT}">{}</text>"#,
        LEFT + stacked.min(limit) * scale + WHOLE_PAD,
        esc(&label)
    );
}

fn legend(b: &Breakdown) -> String {
    let mut html = String::from(r#"<div class="legend">"#);
    for (i, p) in b.parts.iter().enumerate() {
        let missing = if p.spread.is_some() { "" } else { ": not recorded" };
        let class = if p.spread.is_some() { "" } else { r#" class="muted""# };
        let _ = write!(html, r#"<span{class}><i style="background:{}"></i>{}{missing}</span>"#, swatch(i), esc(p.name));
    }
    html.push_str("</div>");
    html
}

fn cells(p: &Part) -> String {
    match p.spread {
        Some(s) => [s.avg, s.median, s.p90, s.p95, s.p99, s.max].iter().fold(String::new(), |mut html, v| {
            let _ = write!(html, "<td>{}</td>", ms(*v));
            html
        }),
        None => r#"<td colspan="6" class="muted">not recorded</td>"#.to_owned(),
    }
}

/// The table view: one row per part, the server-requested sleep (`sleep`: what it is in this chart)
/// when the recording says how long its actions slept, and the measured whole.
fn table(id: &str, b: &Breakdown, sleep: &str) -> String {
    let mut html = format!(
        r#"<table class="breakdown" id="{id}-table"><thead><tr><th>part</th><th>n</th><th>avg (ms)</th><th>median (ms)</th><th>p90 (ms)</th><th>p95 (ms)</th><th>p99 (ms)</th><th>max (ms)</th></tr></thead><tbody>"#
    );
    for (i, p) in b.parts.iter().enumerate() {
        let _ = write!(
            html,
            r#"<tr><td><i class="key" style="background:{}"></i>{}</td><td>{}</td>{}</tr>"#,
            swatch(i),
            esc(p.name),
            p.n,
            cells(p)
        );
    }
    if let Some(p) = b.sleep.as_ref().filter(|p| p.n > 0) {
        let _ = write!(html, r#"<tr class="sleep"><td>{} ({sleep})</td><td>{}</td>{}</tr>"#, esc(p.name), p.n, cells(p));
    }
    let _ = write!(html, r#"<tr class="whole"><td>{}</td><td>{}</td>{}</tr>"#, esc(b.whole.name), b.whole.n, cells(&b.whole));
    html.push_str("</tbody></table>");
    html
}

/// What the change in a breakdown was measured on.
fn basis(b: &Breakdown) -> String {
    let mut parts = Vec::new();
    if b.app_specific > 0 {
        parts.push(format!(
            "{} app-specific (the action's own check, <code>e2e.visual_evidence</code>, before the next action's input and the next command)",
            b.app_specific
        ));
    }
    if b.any_composite > 0 {
        let why: Vec<String> = [
            (b.no_record, "no app-specific record"),
            (b.none_found, "its check found no app-specific change"),
            (b.after_next, "its app-specific change came after the next action's input or the next command"),
        ]
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, why)| format!("{n} {why}"))
        .collect();
        parts.push(format!(
            "{} first new composite after the input ({}: any change on screen counts, the cursor or another window, so app/OS time can be understated)",
            b.any_composite,
            why.join(", ")
        ));
    }
    if parts.is_empty() { String::from(" No change measured.") } else { format!(" Change basis: {}.", parts.join("; ")) }
}

/// What a chart is: its id, heading, note, what its whole counts, and what its sleep row is.
struct Chart {
    id: &'static str,
    title: &'static str,
    note: &'static str,
    unit: &'static str,
    sleep: &'static str,
}

/// One chart: its heading, note, kind switch and, per kind, the legend, bars and table.
fn chart(c: &Chart, breakdowns: &[Breakdown]) -> String {
    let Chart { id, title, note, unit, sleep } = *c;
    let selected = breakdowns.iter().find(|b| b.kind == DEFAULT_KIND).or_else(|| breakdowns.first()).map_or("", |b| b.kind);
    let mut html = format!(
        r#"<div class="breakdown-chart" id="{id}"><h3>{title}</h3><p class="note">{note}</p><div class="toolbar"><label>Action kind <select data-chart="{id}">"#
    );
    for b in breakdowns {
        let on = if b.kind == selected { " selected" } else { "" };
        let _ = write!(html, r#"<option value="{0}"{on}>{0} ({1} actions)</option>"#, b.kind, b.actions);
    }
    html.push_str("</select></label></div>");
    for b in breakdowns {
        let view = format!("{id}-{}", b.kind);
        let hidden = if b.kind == selected { "" } else { " hidden" };
        let missing: Vec<&str> = b.parts.iter().filter(|p| p.spread.is_none()).map(|p| p.name).collect();
        let missing = if missing.is_empty() {
            String::new()
        } else {
            format!(
                r#"<p class="note muted">Not recorded (missing in this recording, or under {} samples): {}.</p>"#,
                super::breakdown::MIN_SAMPLES,
                esc(&missing.join(", "))
            )
        };
        let left_out = left_out(b);
        let bars = svg(&view, title, b).unwrap_or_else(|| r#"<p class="note">Nothing recorded for this kind.</p>"#.to_owned());
        let _ = write!(
            html,
            r#"<div class="kind-view" data-kind="{}"{hidden}><p class="note"><b>n = {} {unit}</b> of {} {} actions.{}</p>{left_out}{}{bars}{missing}{}</div>"#,
            b.kind,
            b.whole.n,
            b.actions,
            b.kind,
            basis(b),
            legend(b),
            table(&view, b, sleep)
        );
    }
    html.push_str("</div>");
    html
}

/// The cycles left out and why, and the invalid combined stages, as a note.
fn left_out(b: &Breakdown) -> String {
    let mut html = String::new();
    if !b.excluded.is_empty() {
        let total: usize = b.excluded.iter().map(|(_, n)| n).sum();
        let why: Vec<String> = b.excluded.iter().map(|(why, n)| format!("{n} {why}")).collect();
        let _ =
            write!(html, r#"<p class="note excluded"><b>Excluded: {total} {}</b> ({}).</p>"#, plural(total, "cycle"), esc(&why.join("; ")));
    }
    if b.invalid > 0 {
        let _ = write!(
            html,
            r#"<p class="note excluded"><b>Invalid: {} {}</b> whose older <code>frame_captured</code> stamp came after the next stamp: counted, not used.</p>"#,
            b.invalid,
            plural(b.invalid, "action")
        );
    }
    html
}

fn plural(n: usize, one: &str) -> String {
    if n == 1 { one.to_owned() } else { format!("{one}s") }
}

/// Both charts, or `None` when the recording has no actions.
pub fn html(b: &Breakdowns) -> Option<String> {
    if b.owner.is_empty() {
        return None;
    }
    let owner = chart(
        &Chart {
            id: "owner-chart",
            title: "Response cycle by owner",
            note: "One cycle per action whose change reached a sent frame: from receiving the command to the model's next command arriving after that frame went out (the measured whole), counted only while that next command is part of the same model turn. The recording has no response ids, so a cycle is left out when the action is not the last command of its batch (<code>batch_seq</code>: the model sent the next one with it), when the next command's request turn differs (<code>e2e.command_ready</code> <code>turn</code>, where set), when user speech overlaps it (<code>e2e.speech_start</code>/<code>speech_end</code>), or when an <code>e2e.interrupted</code>, an <code>e2e.spoken_summary</code> or a <code>memory.update</code> that changes a task falls between the command and the next. A cycle whose server residual comes out negative (the next command arrived before our frame could have reached the server, so it cannot have answered that frame) is left out under its own reason. No time cutoff is applied. <b>Us</b>: command received → last input returned, plus the changed frame's composition → handed to str0m (capture, send-slot pacing, encode, hand-off). <b>App / OS</b>: last input → the change's composition. <b>Network</b>: the ICE round trip (<code>e2e.ice_rtt</code>) last measured before the next command. <b>Server (agent)</b>: next command − frame sent − network, plus any server-requested sleep the action waited out before it was selected (<code>waits.sleep_ns</code>: the agent's own sleep or wait command), so it also holds anything unmeasured; that sleep is left out of Us, and the table shows how much of the server's part it was. Each bar stacks the parts' own statistic; percentiles do not add, so the stack can differ from the whole. The tables further down still count the sleep where it fell. n here counts only the cycles kept, the stage chart every valid action, so the two charts' n can differ.",
            unit: "cycles",
            sleep: "of Server (agent)",
        },
        &b.owner,
    );
    let client = chart(
        &Chart {
            id: "client-chart",
            title: "Our client time for one action, by stage",
            note: "From receiving the command to the frame showing its change handed to str0m (the measured whole), from <code>e2e.action_stages</code> joined with <code>e2e.visual_evidence</code> by action. <b>Dispatch → button down</b> runs from decode to the button-down <code>SendInput</code> call, less the time queued behind an earlier command (staging, selection and dispatch). For other kinds, button down is the main input step (the wheel, the key) and up the last step. <b>Encoder wait</b> is taken from capture → encoder submission: the wait for the send slot, plus scaling. Input steps and the frame's arrival and encode times need <code>stages_version</code> 3. For versions 1 and 2 the queue is decoded → selected, dispatch is selected → first input, button down → up is first → last input (the button-down <code>SendInput</code> wait cannot be separated), and the frame is one combined stage from <code>frame_captured</code> to sent (on version 2 the composition → <code>frame_captured</code> part is shown as change → capture arrival). Those stamps could be taken after the capture, so an action with a negative stage is counted as invalid and left out of the chart, and its cycle out of the cycle chart. Each bar stacks the stages' own statistic; the whole is measured per action. The change is the action's app-specific change only if it came before the next action's first input and before the next command arrived; otherwise, and for actions without one, it is the first new composite after the input, and the note under each chart says how many of each. A change is taken as no later than its picture's arrival from capture: rows before <code>stages_version</code> 4 stamped it with Windows' present target, about a refresh after the composition. A server-requested sleep (<code>waits.sleep_ns</code>: the agent's own sleep or wait command, waited out before the action was selected) is the server's time, not ours: it is taken out of the queued and dispatch stages (version 3: the queue first when the action queued behind that sleep; older rows: the queue) and out of the measured whole, and shown as its own row under the stages, not stacked; the tables further down still count it. The other waits before selection (an earlier command still running, our outbox, the guard waiting for your own input to go quiet) are ours and stay in.",
            unit: "actions",
            sleep: "the server's time: not stacked, not in the whole",
        },
        &b.client,
    );
    Some(owner + &client)
}
