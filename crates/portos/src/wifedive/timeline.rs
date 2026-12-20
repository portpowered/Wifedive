//! `portos wifedive timeline`: one self-contained HTML page of a recorded call's timings.

use std::io::BufRead as _;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::exit::{self, Failure};
use crate::output::Out;

mod bars;
mod breakdown;
mod histogram;
mod model;
mod report;
mod server;
mod stats;
mod summary;
#[cfg(test)]
mod tests;

const TEMPLATE: &str = include_str!("timeline/page.html");
/// The interactive chart, inlined into the page.
const SCRIPT: &str = include_str!("timeline/timeline.js");
/// Where the tables and distributions, the data and the script go, in the template's order.
const REPORT_MARK: &str = "<!--TIMELINE_REPORT-->";
const DATA_MARK: &str = "/*TIMELINE_DATA*/null";
const SCRIPT_MARK: &str = "/*TIMELINE_SCRIPT*/";

pub(super) fn run(dir: &Path, out_path: Option<PathBuf>, out: Out) -> Result<(), Failure> {
    let index = dir.join("index.jsonl");
    let unreadable = |e: std::io::Error| exit::recording_unreadable(format!("cannot read {}: {e}", index.display()));
    let file = std::fs::File::open(&index).map_err(unreadable)?;
    let mut rows = Vec::new();
    for line in std::io::BufReader::new(file).lines() {
        // A call cut short can leave a partial last line; the rows before it still draw.
        if let Ok(row) = serde_json::from_str::<Value>(&line.map_err(unreadable)?) {
            rows.push(row);
        }
    }
    let build = summary::build(&rows);
    let model = model::Model::read(rows);
    let title = dir.file_name().map_or_else(|| dir.display().to_string(), |n| n.to_string_lossy().into_owned());
    let tables = stats::tables(&model);
    let html = render(&stats::page(&model, &title), &report::html(&tables));
    let path = out_path.unwrap_or_else(|| dir.join("timeline.html"));
    std::fs::write(&path, html).map_err(|e| exit::timeline_unwritable(format!("cannot write {}: {e}", path.display())))?;
    if out.json {
        let mut summary = summary::json(&model, build, &tables.breakdowns);
        summary["path"] = json!(path);
        out.value(&summary);
    } else {
        println!("{}", path.display());
    }
    Ok(())
}

/// The page with the report, data and script inlined, each in its own place, so nothing a recording
/// holds is read as a mark. `<` in the data is escaped so no string can close the script.
fn render(data: &Value, report: &str) -> String {
    let data = data.to_string().replace('<', "\\u003c");
    let mut html = String::with_capacity(TEMPLATE.len() + report.len() + data.len() + SCRIPT.len());
    let mut rest = TEMPLATE;
    for (mark, value) in [(REPORT_MARK, report), (DATA_MARK, data.as_str()), (SCRIPT_MARK, SCRIPT)] {
        let (head, tail) = rest.split_once(mark).unwrap_or((rest, ""));
        html.push_str(head);
        html.push_str(value);
        rest = tail;
    }
    html.push_str(rest);
    html
}
