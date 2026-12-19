//! The latency tables and distributions, as static HTML under the timeline.

use std::fmt::Write as _;

use super::histogram::{self, MARKERS};
use super::stats::{Row, Tables};

const ACK_BARS: &str = "#9ec5fe";
const VISIBLE_BARS: &str = "#a6e3b8";
const AGENT_BARS: &str = "#d7b8f5";
const COLUMNS: [&str; 7] = ["count", "avg (ms)", "median (ms)", "p90 (ms)", "p95 (ms)", "p99 (ms)", "max (ms)"];

/// `s` safe inside HTML text and attributes.
pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// One table: an `id`, the first column's heading, the rows, and whether to add our share of a cycle.
fn table(id: &str, first: &str, rows: &[Row], share: bool) -> String {
    let mut html = format!(r#"<table id="{id}"><thead><tr><th>{first}</th>"#);
    for c in COLUMNS {
        let _ = write!(html, "<th>{c}</th>");
    }
    if share {
        html.push_str("<th>our share (%)</th>");
    }
    html.push_str("</tr></thead><tbody>");
    for row in rows {
        let Some(s) = row.spread else { continue };
        let _ = write!(
            html,
            "<tr><td>{}</td><td>{}</td><td>{:.1}</td><td>{:.1}</td><td>{:.1}</td><td>{:.1}</td><td>{:.1}</td><td>{:.1}</td>",
            esc(&row.name),
            s.count,
            s.avg,
            s.median,
            s.p90,
            s.p95,
            s.p99,
            s.max
        );
        if share {
            let _ = write!(html, "<td>{}</td>", row.share.map_or_else(String::new, |p| format!("{p:.1}")));
        }
        html.push_str("</tr>");
    }
    html.push_str("</tbody></table>");
    html
}

/// The visible table: count, then avg, median, p90, p95, p99 and max from command received (the owner's
/// end-to-end target) and again from the first input, side by side.
fn visible_table(received: &[Row], input: &[Row]) -> String {
    let mut html = String::from(r#"<table id="visible-table"><thead><tr><th rowspan="2">operation</th><th rowspan="2">count</th>"#);
    html.push_str(r#"<th colspan="6" class="group">from command received (received → visible)</th>"#);
    html.push_str(r#"<th colspan="6" class="group">from first input (input_first → visible)</th></tr><tr>"#);
    for _ in 0..2 {
        for c in &COLUMNS[1..] {
            let _ = write!(html, "<th>{c}</th>");
        }
    }
    html.push_str("</tr></thead><tbody>");
    for (row, from_input) in received.iter().zip(input) {
        let Some(s) = row.spread else { continue };
        let _ = write!(html, "<tr><td>{}</td><td>{}</td>", esc(&row.name), s.count);
        for s in [Some(s), from_input.spread] {
            match s {
                Some(s) => {
                    let _ = write!(
                        html,
                        "<td>{:.1}</td><td>{:.1}</td><td>{:.1}</td><td>{:.1}</td><td>{:.1}</td><td>{:.1}</td>",
                        s.avg, s.median, s.p90, s.p95, s.p99, s.max
                    );
                }
                None => html.push_str(r#"<td colspan="6" class="muted">no input stamp</td>"#),
            }
        }
        html.push_str("</tr>");
    }
    html.push_str("</tbody></table>");
    html
}

/// A titled section with its note and a table, or a line saying there is nothing to show.
fn section(id: &str, title: &str, note: &str, body: Option<String>) -> String {
    let body = body.unwrap_or_else(|| r#"<p class="note">Nothing measured in this recording.</p>"#.to_owned());
    format!(r#"<section id="{id}"><h2>{title}</h2><p class="note">{note}</p>{body}</section>"#)
}

fn some_table(id: &str, first: &str, rows: &[Row], share: bool) -> Option<String> {
    (!rows.is_empty()).then(|| table(id, first, rows, share))
}

fn visible_body(t: &Tables) -> Option<String> {
    let table = (!t.visible.is_empty()).then(|| visible_table(&t.visible, &t.visible_input));
    let missing = (!t.unmeasured.is_empty())
        .then(|| format!(r#"<p class="note muted">no visible measurement: {}</p>"#, esc(&t.unmeasured.join(", "))));
    (table.is_some() || missing.is_some()).then(|| table.into_iter().chain(missing).collect())
}

/// A table (with its own heading) followed by a histogram per row, for one measure.
fn measure(id: &str, title: &str, note: &str, rows: &[Row], colour: &str) -> String {
    if rows.is_empty() {
        return String::new();
    }
    format!(r#"<h3>{title}</h3><p class="note">{note}</p>{}{}"#, table(id, "command type", rows, false), distributions_of(rows, colour))
}

fn distributions_of(rows: &[Row], colour: &str) -> String {
    format!(r#"<div class="grid">{}</div>"#, rows.iter().map(|r| histogram::figure(r, colour)).collect::<String>())
}

pub fn html(t: &Tables) -> String {
    let legend = MARKERS.iter().fold(String::new(), |mut html, (name, colour)| {
        let _ = write!(html, r#"<span><i style="background:{colour}"></i>{name}</span>"#);
        html
    });
    let key = format!(
        r#"Histograms below each table: ms on the x axis (log scale when the tail is long). Markers: <span class="legend">{legend}</span>. Percentiles by nearest rank."#
    );
    let ack = measure(
        "ack-table",
        "Ack / result latency",
        "From receiving a command or memory update to sending our answer (<code>computer.command.results</code>, <code>memory.updated</code>).",
        &t.ack,
        ACK_BARS,
    );
    let wait = measure(
        "wait-table",
        "Wait for input",
        "From receiving a command to its first input (<code>input_first</code>).",
        &t.wait,
        ACK_BARS,
    );
    let visible = if t.visible.is_empty() && t.unmeasured.is_empty() {
        String::new()
    } else {
        let figures = distributions_of(&t.visible, VISIBLE_BARS);
        let figures = if t.visible.is_empty() { String::new() } else { figures };
        format!(
            r#"<h3 id="visible-latency">Visible latency</h3><p class="note">Per command type, from the moment it is measured from to the first visible change on screen: the first new picture sent after the input, or for ink the overlay's presented stamp. Any new composite counts there (the cursor, the avatar window), so those rows can be faster than the app; the <i>app-specific change</i> rows count only a change the action's own check accepts (the click's region), for the actions that recorded one. The left group starts when we receive the command (the end-to-end target is under 33 ms); the right group starts at <code>input_first</code>, when the first input was sent. The last row mixes types. Histograms: command received → visible.</p>{}{figures}"#,
            visible_body(t).unwrap_or_default()
        )
    };
    let video = if t.video.is_empty() && t.predictions.1 == 0 {
        String::new()
    } else {
        let (hit, all) = t.predictions;
        let predicted =
            if all == 0 { String::new() } else { format!(" Predicted inputs: {hit} of {all} landed on the predicted composite.") };
        format!(
            r#"<h3>Video pacing and network</h3><p class="note">Each context frame from the composite that showed its picture to str0m taking it, by why it was sent (a change, or the steady rate), and the ICE round trip of the selected pair.{predicted}</p>{}"#,
            table("video-table", "measure", &t.video, false)
        )
    };
    let client = [ack, wait, visible, video].concat();
    let mut html = section(
        "breakdown",
        "Where the time goes",
        "Per kind of action (switch it above each chart): average, p90, p99 and max of each part, stacked, with the measured whole beside each bar; hover a segment for its numbers, and the table under each chart has them all with n. A part with fewer than three samples, or whose fields the recording lacks, is not recorded rather than 0.",
        super::bars::html(&t.breakdowns),
    );
    html += &section(
        "client-latency",
        "Client (our time)",
        &format!("What this computer spent: receiving a command to answering it, to starting input, and to the screen showing it. {key}"),
        (!client.is_empty()).then_some(client),
    );
    let agent = [
        measure(
            "frame-table",
            "Frame → command arrived",
            "From the capture time of the frame the agent decided on (<code>input_video_capture_ntp_ms</code>) to its command arriving here: the agent's decision plus network travel.",
            &t.frame,
            AGENT_BARS,
        ),
        measure(
            "decision-table",
            "Agent decision",
            "From the frame the agent decided on to its command being ready (<code>capture_to_ready_ms</code>).",
            &t.decision,
            AGENT_BARS,
        ),
        measure(
            "gap-table",
            "Gap after our result",
            "From our latest result before a command arrived to that command arriving.",
            &t.gap,
            AGENT_BARS,
        ),
        measure(
            "react-table",
            "Our visible change → next command",
            "From the screen first showing an action's effect to the next command of any type to arrive after it, listed under the type of our action.",
            &t.react,
            AGENT_BARS,
        ),
        some_table("cycle-table", "cycle", &t.cycles, true)
            .map_or_else(String::new, |table| {
                format!(r#"<h3>Cycle per command type</h3><p class="note">Each type to the next of its type, with the share of it we held a command.</p>{table}"#)
            }),
    ]
    .concat();
    html += &section(
        "agent-latency",
        "Agent (server / model time)",
        &format!("The agent's own times, from the screen it saw to what it sent back. {key}"),
        (!agent.is_empty()).then_some(agent),
    );
    html
}
