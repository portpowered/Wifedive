//! Task 38's scroll calibration: how many wheel units one pixel of `computer.scroll` should be
//! (`executor::WHEEL_PER_PX`, 1.0 until now). Two measurements on the golden scroll page
//! (`tests/fixtures/scroll.html`, tall numbered sections; the page logs where it settled, in CSS
//! pixels, and its device pixel ratio):
//!
//! - **The probe** (no model): the executor scrolls the page by known `dy` and the page says how
//!   far it moved, which gives the browser's screen pixels per wheel unit on this display.
//! - **The model run**: the page measures its own target and final positions. The model's first
//!   request aims at the entire target before any correction. The real sink records wheel units.
//!
//! Which pixels the model means is not known (windows plan §7.2: "to determine"), so both
//! readings are printed: `dy` as context-picture pixels (as relative moves are read,
//! `RelativeMode::Picture`) and as desktop points. Everything here is plain arithmetic over the
//! page's log and the trace; the live runs are in `calibrate.rs`.

use serde_json::Value;

/// The golden scroll page.
pub const PAGE: &[u8] = include_bytes!("../fixtures/scroll.html");
/// The page's window title.
pub const TITLE: &str = "Golden Scroll";
/// What the model run asks.
pub const PROMPT: &str = "Use the mouse wheel to put the heading Section 4 near the top of the window, then stop. \
    Make your first scroll request for the entire distance from the top to Section 4, then correct with the mouse wheel if needed. Do not use the keyboard.";
/// The probe's scrolls, in `dy` pixels (negative scrolls down): single notches, then a long one.
pub const PROBE_DY: [f64; 5] = [-120.0, -120.0, -120.0, -360.0, -360.0];

/// The page's device pixel ratio (screen pixels per CSS pixel), from its `ready` line.
pub fn dpr(log: &[Value]) -> Option<f64> {
    log.iter().rev().find(|r| r["event"] == "ready").and_then(|r| r["dpr"].as_f64()).filter(|d| *d > 0.0)
}

/// Where the page settled, in CSS pixels from the top, in order (its `ready` position first).
pub fn positions(log: &[Value]) -> Vec<f64> {
    log.iter().filter(|r| r["event"] == "ready" || r["event"] == "settled").filter_map(|r| r["y"].as_f64()).collect()
}

/// The most recent sample by page time, regardless of HTTP arrival order.
pub fn position(log: &[Value]) -> Option<f64> {
    log.iter().filter(|l| l["event"] == "settled" || l["event"] == "ready").max_by_key(|l| l["at"].as_u64())?.get("y")?.as_f64()
}

/// Keys the page saw (the model run asks for none).
pub fn keys(log: &[Value]) -> usize {
    log.iter().filter(|r| r["event"] == "key").count()
}

/// Vertical wheel units accepted by the input sink, with Windows's sign.
pub fn wheel_units(trace: &[Value]) -> i64 {
    trace.iter().filter_map(wheel).filter(|w| w["vertical"] == true).filter_map(|w| w["delta"].as_i64()).sum()
}

fn wheel(line: &Value) -> Option<&Value> {
    (line["signal"] == "observation" && line["type"] == "wheel").then(|| &line["data"])
}

/// The target measured in document coordinates by the page itself.
pub fn target(log: &[Value]) -> Option<f64> {
    log.iter().rev().find(|l| l["event"] == "ready")?.get("target_y")?.as_f64()
}

pub struct Settled {
    pub y: f64,
    pub reached: bool,
}

fn page_wheels(log: &[Value]) -> impl Iterator<Item = (&Value, u64)> {
    log.iter().filter(|l| l["app"] == "scroll" && l["event"] == "wheel").filter_map(|l| Some((l, l["wheel_seq"].as_u64()?)))
}

/// The last browser wheel sequence before the trial, independent of HTTP arrival order.
pub fn wheel_sequence(log: &[Value]) -> u64 {
    log.iter().filter(|l| l["app"] == "scroll").filter_map(|l| l["wheel_seq"].as_u64()).max().unwrap_or(0)
}

/// Require browser delivery of all accepted inputs and a settled report from that sequence.
pub fn fresh_settled(trace: &[Value], log: &[Value], wheel_base: u64) -> Option<Settled> {
    let mut accepted = trace.iter().filter_map(wheel);
    let last_wheel = accepted.next_back()?;
    let dispatched_at = last_wheel["dispatched_at"].as_u64()?;
    let accepted_at = last_wheel["at"].as_u64()?;
    let expected = wheel_base + u64::try_from(accepted.count()).ok()? + 1;
    let (delivered, seq) = page_wheels(log).max_by_key(|&(_, seq)| seq)?;
    let delivered_at = delivered["at"].as_u64()?;
    let report = log.iter().filter(|l| l["app"] == "scroll" && l["event"] == "settled").max_by_key(|l| l["at"].as_u64())?;
    let at = report["at"].as_u64()?;
    (seq == expected && delivered_at >= dispatched_at && report["wheel_seq"].as_u64()? == seq && at > accepted_at && at > delivered_at)
        .then_some(Settled { y: report["y"].as_f64()?, reached: report["section"] == 4 })
}

/// One probe scroll: the wheel units sent and the CSS pixels the page moved down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Moved {
    pub units: i64,
    pub css: f64,
}

/// Screen pixels per wheel unit over the probe's scrolls (moved down per unit down).
pub fn px_per_unit(moves: &[Moved], dpr: f64) -> Option<f64> {
    #[allow(clippy::cast_precision_loss)] // wheel units are small
    let units: f64 = moves.iter().map(|m| m.units.unsigned_abs() as f64).sum();
    let css: f64 = moves.iter().map(|m| m.css).sum();
    (units > 0.0 && css > 0.0).then(|| css * dpr / units)
}

/// The display, as the two readings of `dy` need it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    /// Context-picture pixels per screen pixel (`Letterbox::scale_x`).
    pub picture_per_screen: f64,
    /// Screen pixels per desktop point (1.5 at 150 %).
    pub screen_per_point: f64,
}

/// A `wheel_per_px` for each reading of `dy`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Recommend {
    /// `dy` in context-picture pixels.
    pub picture: f64,
    /// `dy` in desktop points.
    pub points: f64,
}

/// From the probe: the wheel units one `dy` pixel needs for the page to move that pixel, given
/// `px_per_unit` screen pixels per wheel unit.
pub fn from_probe(px_per_unit: f64, g: Geometry) -> Recommend {
    Recommend { picture: 1.0 / (g.picture_per_screen * px_per_unit), points: g.screen_per_point / px_per_unit }
}

/// A model run's scrolling: what it meant and what the page did.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelScroll {
    /// Succeeded `computer.scroll` commands.
    pub scrolls: usize,
    /// First requested down displacement, before feedback or corrections.
    pub first_down: Option<f64>,
    /// Net wheel units sent down by the real sink.
    pub units_down: i64,
    /// Target and actual displacement, both measured by the page.
    pub target_screen: f64,
    pub moved_screen: Option<f64>,
    pub reached: bool,
}

/// Combine the complete wheel trace with the page's final settled measurement.
pub fn measure_model(trace: &[Value], log: &[Value], wheel_base: u64, top: f64, target: f64, dpr: f64) -> ModelScroll {
    let settled = fresh_settled(trace, log, wheel_base);
    ModelScroll {
        scrolls: meant(trace).0,
        first_down: first_down(trace),
        units_down: -wheel_units(trace),
        target_screen: (target - top) * dpr,
        moved_screen: settled.as_ref().map(|sample| (sample.y - top) * dpr),
        reached: settled.is_some_and(|sample| sample.reached),
    }
}

/// The succeeded scrolls in a trace: how many and their `dy` summed, negated (down positive).
pub fn meant(trace: &[Value]) -> (usize, f64) {
    let mut ready: Vec<(Value, f64)> = Vec::new();
    let (mut n, mut down) = (0, 0.0);
    for l in trace {
        if l["signal"] == "client_in" && l["type"] == "computer.commands" {
            for u in l["data"]["updates"].as_array().into_iter().flatten() {
                if u["op"] == "ready" && u["command"]["type"] == "computer.scroll" {
                    ready.push((u["command_id"].clone(), u["command"]["dy"].as_f64().unwrap_or(0.0)));
                }
            }
        }
        if l["signal"] == "client_out" && l["type"] == "computer.command.results" {
            for r in l["data"]["results"].as_array().into_iter().flatten().filter(|r| r["status"] == "succeeded") {
                if let Some((_, dy)) = ready.iter().find(|(id, _)| id == &r["command_id"]) {
                    n += 1;
                    down -= dy;
                }
            }
        }
    }
    (n, down)
}

/// First scroll request before any correction, if it succeeded.
pub fn first_down(trace: &[Value]) -> Option<f64> {
    let first = trace
        .iter()
        .filter(|l| l["signal"] == "client_in" && l["type"] == "computer.commands")
        .flat_map(|l| l["data"]["updates"].as_array().into_iter().flatten())
        .find(|u| u["op"] == "ready" && u["command"]["type"] == "computer.scroll")?;
    let id = first["command_id"].as_str()?;
    let succeeded = trace
        .iter()
        .filter(|l| l["signal"] == "client_out" && l["type"] == "computer.command.results")
        .flat_map(|l| l["data"]["results"].as_array().into_iter().flatten())
        .any(|r| r["command_id"] == id && r["status"] == "succeeded");
    succeeded.then_some(-first["command"]["dy"].as_f64()?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Units {
    Picture,
    Points,
}

/// Compare the first intent against the independently measured target. Use the wheel and motion
/// observations for the factor, and require the separate probe to confirm its measured gain.
pub fn from_model(m: ModelScroll, g: Geometry, probe_px_per_unit: f64) -> Option<(Units, f64)> {
    let dy = m.first_down.filter(|dy| *dy > 0.0)?;
    let moved_screen = m.moved_screen.filter(|moved| *moved > 0.0)?;
    if !m.reached || m.scrolls == 0 || m.units_down <= 0 || m.target_screen <= 0.0 {
        return None;
    }
    #[allow(clippy::cast_precision_loss, reason = "the run's sum of i32 wheel chunks is small")]
    let observed_gain = moved_screen / m.units_down as f64;
    let gain_error = (observed_gain / probe_px_per_unit - 1.0).abs();
    if !gain_error.is_finite() || gain_error > 0.2 {
        return None;
    }
    let picture_error = (dy / g.picture_per_screen / m.target_screen - 1.0).abs();
    let points_error = (dy * g.screen_per_point / m.target_screen - 1.0).abs();
    let gain = from_probe(observed_gain, g);
    if picture_error <= 0.2 && picture_error + 0.1 < points_error {
        Some((Units::Picture, gain.picture))
    } else if points_error <= 0.2 && points_error + 0.1 < picture_error {
        Some((Units::Points, gain.points))
    } else {
        None
    }
}

/// The median of `values` (`None` when empty).
pub fn median(values: &[f64]) -> Option<f64> {
    let mut v: Vec<f64> = values.iter().copied().filter(|x| x.is_finite()).collect();
    v.sort_by(f64::total_cmp);
    let n = v.len();
    match n {
        0 => None,
        _ if n % 2 == 1 => v.get(n / 2).copied(),
        _ => Some(f64::midpoint(v[n / 2 - 1], v[n / 2])),
    }
}
