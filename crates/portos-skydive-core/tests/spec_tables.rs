//! The spec's tables are machine-checked against the code (spec §9), so they cannot drift.
//!
//! Tables are found by heading ("2.2", "4.2", "6.1", ...), never by line number, and rows are
//! identified by their text, so a row added by another change fails here with its own name rather
//! than shifting the others. Every failure names the section, the spec line, the row and both values.
#![allow(
    clippy::disallowed_methods,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

use std::fs;
use std::path::{Path, PathBuf};

use portos_skydive_core::input::bus::{
    ARM_INSPECT_CAP, ARM_REVIEW_CAP, BATCH_READY_CAP, CANCEL_REVIEW_CAP, CLOSE_CAP, COMPLETED_CAP, INSPECT_TIMEOUT_NS, INTERRUPT_CAP,
};
use portos_skydive_core::schedule::{ORDER, SystemId};
use portos_skydive_core::systems::inspect::SETTLE_NS;
use portos_skydive_core::systems::lifecycle::{CLOSE_TIMEOUT_NS, CONNECT_TIMEOUT_NS, CREATED_TIMEOUT_NS};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

// ---------------------------------------------------------------------------------------------
// A small markdown table reader
// ---------------------------------------------------------------------------------------------

/// One data row of a spec table. `line` is 1-based, for messages only.
struct Row {
    line: usize,
    cells: Vec<String>,
}

impl Row {
    fn cell(&self, i: usize) -> &str {
        self.cells.get(i).map_or("", String::as_str)
    }
}

/// Splits a table line on `|`, but not inside backticks or after a backslash.
fn split_cells(line: &str) -> Vec<String> {
    let inner = line.trim().trim_start_matches('|');
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let (mut cells, mut cur, mut code, mut esc) = (Vec::new(), String::new(), false, false);
    for c in inner.chars() {
        match c {
            '\\' if !esc => esc = true,
            '|' if !code && !esc => cells.push(std::mem::take(&mut cur).trim().to_owned()),
            _ => {
                if c == '`' {
                    code = !code;
                }
                if esc && c != '|' {
                    cur.push('\\');
                }
                esc = false;
                cur.push(c);
            }
        }
    }
    cells.push(cur.trim().to_owned());
    cells
}

/// The data rows of the first table under the heading that starts with `section` (e.g. "2.2").
fn table(spec: &str, section: &str) -> Vec<Row> {
    let lines: Vec<&str> = spec.lines().collect();
    let is_heading = |l: &&str| {
        let t = l.trim_start_matches('#');
        l.starts_with('#') && t.trim_start().strip_prefix(section).is_some_and(|r| r.starts_with(' '))
    };
    let head = lines.iter().position(is_heading).unwrap_or_else(|| panic!("spec has no heading for section {section}"));
    let first = lines.iter().skip(head).position(|l| l.starts_with('|')).unwrap_or_else(|| panic!("§{section} has no table")) + head;
    let rows: Vec<Row> = lines
        .iter()
        .enumerate()
        .skip(first)
        .take_while(|(_, l)| l.starts_with('|'))
        .map(|(i, l)| Row { line: i + 1, cells: split_cells(l) })
        .filter(|r| !r.cells.iter().all(|c| c.chars().all(|ch| matches!(ch, '-' | ':' | ' '))))
        .collect();
    assert!(rows.len() > 1, "§{section}: table has no data rows");
    rows.into_iter().skip(1).collect() // the header
}

/// A cell without markup and without parenthesised asides: `` `deadline` (8 s, F14) `` is "deadline".
fn clean(cell: &str) -> String {
    let (mut out, mut depth) = (String::new(), 0_u32);
    for c in cell.replace(['`', '*'], "").chars() {
        match c {
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The first "<number> s" in a cell, in nanoseconds ("1.553 s" is 1 553 000 000).
fn seconds_ns(cell: &str) -> Option<u64> {
    let words: Vec<&str> = cell.split_whitespace().collect();
    words.iter().zip(words.iter().skip(1)).find_map(|(n, unit)| {
        let n = n.trim_start_matches(|c: char| !c.is_ascii_digit());
        let unit = unit.trim_end_matches([')', ',', '}', '.']);
        if unit != "s" {
            return None;
        }
        let (whole, frac) = n.split_once('.').unwrap_or((n, ""));
        let frac = format!("{frac:0<9}");
        whole.parse::<u64>().ok()?.checked_mul(1_000_000_000)?.checked_add(frac.get(..9)?.parse::<u64>().ok()?)
    })
}

// ---------------------------------------------------------------------------------------------
// Source scanning
// ---------------------------------------------------------------------------------------------

fn rs_in(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("cannot list {}: {e}", dir.display()))
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "rs"))
        .collect();
    v.sort();
    v
}

/// Names of the `#[test]` functions in `src/*.rs`, `src/systems/*.rs` (and the memory system's
/// tests), `src/wire/*.rs` (and its tests) and `tests/*.rs`, with their file.
fn test_fns() -> Vec<(String, String)> {
    let root = crate_dir();
    let mut out = Vec::new();
    let dirs = ["src", "src/systems", "src/systems/memory", "src/wire", "src/wire/tests", "tests"];
    for path in dirs.iter().flat_map(|d| rs_in(&root.join(d))) {
        let mut is_test = false;
        for line in read(&path).lines() {
            let t = line.trim();
            if t.starts_with("#[test]") {
                is_test = true;
            } else if let Some(rest) = t.strip_prefix("fn ").filter(|_| is_test) {
                let name: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
                out.push((name, path.file_name().map_or_else(String::new, |f| f.to_string_lossy().into_owned())));
                is_test = false;
            } else if !t.starts_with('#') && !t.starts_with("//") && !t.is_empty() {
                is_test = false;
            }
        }
    }
    out
}

/// The text of `pub struct <name> { ... }` or `pub enum <name> { ... }` in `file`, or `None`.
fn item_body(file: &str, name: &str) -> Option<String> {
    let src = read(&crate_dir().join(file));
    let lines: Vec<&str> = src.lines().collect();
    let start = lines.iter().position(|l| {
        let t = l.trim_start();
        ["pub struct ", "pub enum "].iter().any(|p| {
            t.strip_prefix(p)
                .is_some_and(|r| r.strip_prefix(name).is_some_and(|x| !x.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')))
        })
    })?;
    let indent = lines.get(start)?.len() - lines.get(start)?.trim_start().len();
    let body: Vec<&str> = lines
        .iter()
        .skip(start)
        .scan(false, |done, l| {
            let ended = *done;
            *done = l.len() - l.trim_start().len() == indent && (l.trim() == "}" || l.trim_end().ends_with(';'));
            (!ended).then_some(*l)
        })
        .collect();
    Some(body.join("\n"))
}

// ---------------------------------------------------------------------------------------------
// §2.2: the order
// ---------------------------------------------------------------------------------------------

/// The spec's name for each system, and the code's id.
const SYSTEM_NAMES: [(&str, SystemId); 12] = [
    ("Context", SystemId::Context),
    ("Guard", SystemId::Guard),
    ("Batches", SystemId::Batches),
    ("Commands", SystemId::Commands),
    ("Inspect", SystemId::Inspect),
    ("Review", SystemId::Review),
    ("Memory", SystemId::Memory),
    ("History", SystemId::History),
    ("Safety", SystemId::Safety),
    ("Tools", SystemId::Tools),
    ("Text input", SystemId::TextInput),
    ("Lifecycle", SystemId::Lifecycle),
];

#[test]
fn s2_2_the_order_table_equals_order_with_its_numbers_and_plan_ids() {
    let spec = read(&crate_dir().join("../../docs/skydive-core-spec.md"));
    let rows = table(&spec, "2.2");
    assert_eq!(rows.len(), ORDER.len(), "§2.2 has {} rows, ORDER has {} systems", rows.len(), ORDER.len());
    for (i, (row, code)) in rows.iter().zip(ORDER).enumerate() {
        let at = format!("§2.2 row #{} (spec line {})", i + 1, row.line);
        let name = clean(row.cell(1));
        let Some((_, want)) = SYSTEM_NAMES.iter().find(|(n, _)| *n == name) else {
            panic!("{at}: the spec names system {name:?}, which the test's name table does not know");
        };
        assert_eq!(*want, code, "{at}: the spec puts {name:?} here, ORDER[{i}] is {code:?}");
        assert_eq!(clean(row.cell(0)), (i + 1).to_string(), "{at}: the `#` column of {name:?} is not its position");
        let plan = clean(row.cell(2));
        let plan = plan.split_whitespace().next().unwrap_or("");
        assert_eq!(plan, code.plan_id(), "{at}: the spec's plan id for {name:?} differs from SystemId::plan_id()");
    }
}

// ---------------------------------------------------------------------------------------------
// §4.2: the lane messages
// ---------------------------------------------------------------------------------------------

/// Spec message name, the code type in `src/input.rs`, and the code's capacity constant.
const MESSAGES: [(&str, &str, usize); 7] = [
    ("Interrupt", "Interrupt", INTERRUPT_CAP),
    ("BatchReady", "BatchReady", BATCH_READY_CAP),
    ("ArmInspect", "ArmInspect", ARM_INSPECT_CAP),
    ("ArmReview", "ArmReview", ARM_REVIEW_CAP),
    ("CancelReview", "CancelReviewLane", CANCEL_REVIEW_CAP),
    ("Completed", "Completed", COMPLETED_CAP),
    ("Close", "CloseLane", CLOSE_CAP),
];

#[test]
fn s4_2_every_lane_message_exists_with_the_spec_capacity_and_lane() {
    let spec = read(&crate_dir().join("../../docs/skydive-core-spec.md"));
    let rows = table(&spec, "4.2");
    let next_tick = item_body("src/schedule/bus.rs", "NextTick").expect("src/schedule/bus.rs lost `pub struct NextTick`");
    let mut seen = Vec::new();
    for row in &rows {
        let at = format!("§4.2 row {:?} (spec line {})", clean(row.cell(0)), row.line);
        let name = clean(row.cell(0)).split(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or("").to_owned();
        let Some((_, ty, cap)) = MESSAGES.iter().find(|(n, ..)| *n == name) else {
            panic!("{at}: no code type is mapped to message {name:?}: add it to MESSAGES with its capacity constant");
        };
        seen.push(name.clone());
        assert!(item_body("src/input.rs", ty).is_some(), "{at}: no `pub struct|enum {ty}` in src/input.rs");
        let spec_cap: usize =
            clean(row.cell(3)).parse().unwrap_or_else(|_| panic!("{at}: capacity cell {:?} is not a number", row.cell(3)));
        assert_eq!(spec_cap, *cap, "{at}: the spec says capacity {spec_cap}, the code's constant for {ty} is {cap}");
        let spec_next = clean(row.cell(2)).contains("next tick");
        let code_next = next_tick.contains(&name);
        let lane = |next| if next { "next tick" } else { "forward" };
        assert_eq!(
            spec_next,
            code_next,
            "{at}: the spec says the {} lane, the code puts it on the {} lane",
            lane(spec_next),
            lane(code_next)
        );
    }
    for (name, ..) in MESSAGES {
        assert!(seen.iter().any(|s| s == name), "§4.2 lost message {name:?}, which the code still has (MESSAGES in this test)");
    }
}

// ---------------------------------------------------------------------------------------------
// §6: every state-machine row has a test, and the timings agree
// ---------------------------------------------------------------------------------------------

/// (section, From cell, Event cell, test name). The cells are the spec's, markup and asides removed.
/// Several rows may share one test when it walks them all.
const ROW_TESTS: &[(&str, &str, &str, &str)] = &[
    ("6.1", "Connecting", "DcOpen", "row_connecting_dc_open_awaits_created_and_arms_1553_ms"),
    ("6.1", "Connecting", "deadline", "row_connecting_deadline_closes_naming_the_data_channel_stage"),
    ("6.1", "AwaitingCreated", "session.created, valid", "row_awaiting_created_valid_opens_and_emits_startup_telemetry_in_on_input"),
    ("6.1", "AwaitingCreated", "session.created, mismatched", "row_awaiting_created_mismatch_closes_with_protocol_error_and_no_startup"),
    ("6.1", "AwaitingCreated", "deadline", "row_awaiting_created_deadline_closes_naming_the_session_created_stage"),
    ("6.1", "Open", "Close { reason }, UserStop, Hangup", "row_open_close_user_stop_and_hangup_go_closing_with_session_close_and_2_s"),
    ("6.1", "Open", "session.closed", "row_open_session_closed_closes_with_the_server_reason"),
    ("6.1", "Open", "error", "row_open_error_stays_open"),
    ("6.1", "Closing", "session.closed", "row_closing_session_closed_keeps_the_local_reason_and_a_duplicate_changes_nothing"),
    ("6.1", "Closing", "deadline", "row_closing_deadline_closes"),
    ("6.1", "Closing", "computer.commands", "a_batch_stamped_after_a_stop_in_the_same_tick_gets_no_result_and_runs_nothing"),
    ("6.1", "Closing", "memory.update", "a_memory_update_applied_while_closing_is_not_written_or_acknowledged"),
    ("6.1", "any", "TransportLost", "row_any_transport_lost_closes_with_connection_lost_unless_already_closing"),
    ("6.1", "any", "TransportOverflow", "transport_overflow_retains_its_cause_unless_already_closing"),
    ("6.2", "Unarmed { id, c }", "mark in the current epoch", "row_unarmed_mark_in_current_epoch_arms_with_a_equal_b_equal_mark"),
    ("6.2", "Armed", "mark in the current epoch", "row_armed_mark_in_current_epoch_moves_only_b"),
    ("6.2", "any", "DisplayEpoch changed", "row_any_display_epoch_changed_unarms_bumps_id_and_sets_c_to_old_b"),
    ("6.2", "any", "mark from an old epoch", "row_any_mark_from_an_old_epoch_is_dropped"),
    ("6.3", "Idle", "ArmInspect", "settles_350_ms_after_the_matching_write_and_start"),
    ("6.3", "Pending, Written, Settling", "ArmInspect", "a_second_inspect_is_skipped_while_one_is_open"),
    ("6.3", "Pending", "InspectSent for this inspect", "settles_350_ms_after_the_matching_write_and_start"),
    ("6.3", "Pending, Written", "telemetry.frame", "even_matching_frame_telemetry_cannot_select_a_still"),
    ("6.3", "Written", "fresh inspect.started after the write", "settles_350_ms_after_the_matching_write_and_start"),
    ("6.3", "Pending, Written", "unmatched inspect.started", "stale_future_or_missing_starts_and_other_inspects_idrs_do_not_count"),
    ("6.3", "Settling", "done", "settles_350_ms_after_the_matching_write_and_start"),
    ("6.3", "Pending, Written, Settling", "timeout", "inspect_times_out_3_s_after_ready_and_a_second_one_is_skipped"),
    ("6.3", "any", "Closing", "closing_drops_the_open_inspect_silently"),
    ("6.4", "Idle", "ArmReview", "tab_continues_and_the_countdown_elapses"),
    ("6.4", "Showing", "ReviewContinue", "tab_continues_and_the_countdown_elapses"),
    ("6.4", "Showing", "until", "tab_continues_and_the_countdown_elapses"),
    ("6.4", "Showing", "CancelReview", "a_cancel_or_a_newer_review_ends_the_open_one_review_cancelled_without_output"),
    ("6.4", "Showing", "ArmReview", "a_cancel_or_a_newer_review_ends_the_open_one_review_cancelled_without_output"),
    (
        "6.5",
        "Idle",
        "queue not empty, command needs the desktop",
        "a_two_command_batch_answers_in_order_each_result_followed_by_its_telemetry",
    ),
    ("6.5", "Idle", "sleep or wait", "a_300_ms_sleep_answers_300_to_305_ms_after_its_start"),
    ("6.5", "Executing", "ExecReport", "a_two_command_batch_answers_in_order_each_result_followed_by_its_telemetry"),
    ("6.5", "Sleeping", "until", "a_300_ms_sleep_answers_300_to_305_ms_after_its_start"),
    ("6.5", "Executing, Sleeping", "Interrupt", "real_input_interrupts_the_command_in_flight_and_the_rest_of_its_batch_only"),
    ("6.5", "any", "Closing", "hangup_with_a_key_held_and_a_review_open_releases_once_hides_the_card_and_closes"),
];

const SECTIONS_6: [&str; 5] = ["6.1", "6.2", "6.3", "6.4", "6.5"];

#[test]
fn s6_every_state_machine_row_has_a_test_that_exists() {
    let spec = read(&crate_dir().join("../../docs/skydive-core-spec.md"));
    let tests = test_fns();
    let mut used = vec![false; ROW_TESTS.len()];
    for section in SECTIONS_6 {
        for row in table(&spec, section) {
            let (from, event) = (clean(row.cell(0)), clean(row.cell(1)));
            let at = format!("§{section} row [{from}] / [{event}] (spec line {})", row.line);
            let Some(i) = ROW_TESTS.iter().position(|(s, f, e, _)| *s == section && *f == from && *e == event) else {
                panic!("{at}: no test is listed for this row: add (\"{section}\", \"{from}\", \"{event}\", <test name>) to ROW_TESTS");
            };
            if let Some(u) = used.get_mut(i) {
                *u = true;
            }
            let name = ROW_TESTS.get(i).map_or("", |r| r.3);
            let files: Vec<&str> = tests.iter().filter(|(n, _)| n == name).map(|(_, f)| f.as_str()).collect();
            assert_eq!(
                files.len(),
                1,
                "{at}: the listed test `{name}` must be one #[test] fn in src/systems/*.rs or tests/*.rs, found in {files:?}"
            );
        }
    }
    for ((section, from, event, name), used) in ROW_TESTS.iter().zip(used) {
        assert!(used, "ROW_TESTS lists `{name}` for §{section} [{from}] / [{event}], but the spec has no such row any more");
    }
}

/// The row of `section` whose From and Event cells are `from` and `event`.
fn find_row(spec: &str, section: &str, from: &str, event: &str) -> Row {
    let rows = table(spec, section);
    let found = rows.into_iter().find(|r| clean(r.cell(0)) == from && clean(r.cell(1)) == event);
    found.unwrap_or_else(|| panic!("§{section} has no row [{from}] / [{event}]"))
}

#[test]
fn s6_the_deadlines_in_the_tables_equal_the_code_constants() {
    let spec = read(&crate_dir().join("../../docs/skydive-core-spec.md"));
    // (section, from, event, cell holding the number, spec meaning, constant name, constant)
    let checks: [(&str, &str, &str, usize, &str, &str, u64); 5] = [
        ("6.1", "Connecting", "DcOpen", 3, "created deadline", "CREATED_TIMEOUT_NS", CREATED_TIMEOUT_NS),
        ("6.1", "Connecting", "deadline", 1, "connect deadline", "CONNECT_TIMEOUT_NS", CONNECT_TIMEOUT_NS),
        ("6.1", "Open", "Close { reason }, UserStop, Hangup", 3, "closed deadline", "CLOSE_TIMEOUT_NS", CLOSE_TIMEOUT_NS),
        ("6.3", "Idle", "ArmInspect", 2, "inspect timeout", "INSPECT_TIMEOUT_NS", INSPECT_TIMEOUT_NS),
        ("6.3", "Pending", "InspectSent for this inspect", 2, "settle", "SETTLE_NS", SETTLE_NS),
    ];
    for (section, from, event, col, what, constant, value) in checks {
        let row = find_row(&spec, section, from, event);
        let at = format!("§{section} row [{from}] / [{event}] (spec line {})", row.line);
        let cell = row.cell(col);
        let Some(ns) = seconds_ns(cell) else { panic!("{at}: cell {col} ({cell:?}) holds no \"<number> s\" for the {what}") };
        assert_eq!(ns, value, "{at}: the spec's {what} is {ns} ns, the code's {constant} is {value} ns");
    }
}

// ---------------------------------------------------------------------------------------------
// §8: the wire-order guarantees are named in the golden comparator
// ---------------------------------------------------------------------------------------------

/// True when `text` holds `id` as a whole word (`O1` is not found in `O10`).
fn names(text: &str, id: &str) -> bool {
    text.match_indices(id).any(|(i, _)| {
        let before = text.get(..i).and_then(|t| t.chars().next_back());
        let after = text.get(i + id.len()..).and_then(|t| t.chars().next());
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(|c| c.is_alphanumeric() || c == '_')
    })
}

#[test]
fn s8_every_wire_order_guarantee_is_named_in_the_golden_comparator() {
    let spec = read(&crate_dir().join("../../docs/skydive-core-spec.md"));
    let rows = table(&spec, "8.");
    let ids: Vec<String> = rows.iter().map(|r| clean(r.cell(0))).collect();
    let want: Vec<String> = (1..=7).map(|n| format!("O{n}")).collect();
    for w in &want {
        assert!(ids.contains(w), "§8 has no row {w}: the guarantees O1..O7 are the contract of the golden comparator");
    }
    // The comparator is core Task 7's; a missing file is a failure, not a pass.
    let goldens = crate_dir().join("tests/goldens.rs");
    assert!(goldens.is_file(), "§8: tests/goldens.rs is missing; the guarantees O1..O7 have no comparator");
    let mut sources = vec![read(&goldens)];
    sources.extend(["tests/evaluator.rs"].iter().map(|f| crate_dir().join(f)).filter(|p| p.is_file()).map(|p| read(&p)));
    let tests = test_fns();
    for row in &rows {
        let id = clean(row.cell(0));
        let lower = id.to_lowercase();
        let by_name = tests.iter().any(|(n, _)| n.split('_').any(|w| w == lower));
        let by_marker = sources.iter().any(|t| has_marker(t, &id));
        assert!(
            by_name || by_marker,
            "§8 row {id} (spec line {}) has no covering test: name a test fn `..._{lower}_...` or put a `// {id}` marker comment in tests/goldens.rs or tests/evaluator.rs: {}",
            row.line,
            clean(row.cell(1))
        );
    }
}

/// True when some line of `text` is a `// <id>` marker comment (not `//!` or `///`), `O1` not `O10`.
fn has_marker(text: &str, id: &str) -> bool {
    text.lines().any(|l| {
        let t = l.trim();
        t.strip_prefix("//").is_some_and(|r| r.starts_with(' ') && names(r.trim_start().get(..id.len() + 1).unwrap_or(""), id))
    })
}

const BATCH_OVERLOAD: portos_skydive_core::input::bus::CloseReason =
    portos_skydive_core::input::bus::CloseReason::ClientOverloaded(portos_skydive_core::overflow::Overflow {
        source: portos_skydive_core::overflow::OverflowSource::BatchReady,
        capacity: 8,
        fill: 8,
    });

/// Every close reason the code has is listed here, so a new one fails the build until the table test knows it.
#[test]
fn every_close_reason_is_known_to_the_tables() {
    use portos_skydive_core::input::bus::{CloseReason, HandshakeStage};
    use portos_skydive_core::overflow::{Overflow, OverflowSource};
    let spec = read(&crate_dir().join("../../docs/skydive-core-spec.md"));
    let close = |r: CloseReason| match r {
        CloseReason::UserStop => "UserStop",
        CloseReason::Hangup => "Hangup",
        CloseReason::ProtocolError => "ProtocolError",
        CloseReason::ClientOverloaded(_) => "ClientOverloaded",
        CloseReason::StoreUnreadable => "StoreUnreadable",
        CloseReason::ConnectionLost => "ConnectionLost",
        CloseReason::TransportOverflow(_) => "TransportOverflow",
        CloseReason::HandshakeTimeout(HandshakeStage::DataChannel | HandshakeStage::SessionCreated) => "HandshakeTimeout",
        CloseReason::Server(_) => "Server",
    };
    let closes = [
        CloseReason::UserStop,
        CloseReason::Hangup,
        CloseReason::ProtocolError,
        BATCH_OVERLOAD,
        CloseReason::StoreUnreadable,
        CloseReason::ConnectionLost,
        CloseReason::TransportOverflow(Overflow::full(OverflowSource::TransportOutput, 256)),
        CloseReason::HandshakeTimeout(HandshakeStage::DataChannel),
        CloseReason::HandshakeTimeout(HandshakeStage::SessionCreated),
        CloseReason::Server(None),
    ];
    assert_eq!(closes.map(close).len(), 10);
    for r in [CloseReason::UserStop, CloseReason::Hangup, CloseReason::ProtocolError, BATCH_OVERLOAD] {
        let name = close(r);
        assert!(spec.contains(name), "the code has CloseReason::{name}, the spec no longer names it");
    }
    // The handshake timeouts are the two 6.1 deadlines (F14).
    assert_eq!(HandshakeStage::DataChannel.label(), "DATA_CHANNEL_TIMEOUT");
    assert_eq!(HandshakeStage::SessionCreated.label(), "SESSION_CREATED_TIMEOUT");
}

#[test]
fn every_rejection_is_known_to_the_tables() {
    use portos_skydive_core::wire::RejectReason;
    let spec = read(&crate_dir().join("../../docs/skydive-core-spec.md"));
    let reject = |r: RejectReason| match r {
        RejectReason::InvalidJson => "InvalidJson",
        RejectReason::UnknownType => "UnknownType",
        RejectReason::UnknownOp => "UnknownOp",
        RejectReason::MissingField(_) => "MissingField",
        RejectReason::BadField(_) => "BadField",
        RejectReason::IdTooLong => "IdTooLong",
        RejectReason::ArenaFull => "ArenaFull",
        RejectReason::Oversized => "Oversized",
        RejectReason::BadBatch(_) => "BadBatch",
        RejectReason::BadEvent(_) => "BadEvent",
    };
    let rejects = [
        RejectReason::InvalidJson,
        RejectReason::UnknownType,
        RejectReason::UnknownOp,
        RejectReason::MissingField("f"),
        RejectReason::BadField("f"),
        RejectReason::IdTooLong,
        RejectReason::ArenaFull,
        RejectReason::Oversized,
        RejectReason::BadBatch("f"),
        RejectReason::BadEvent("f"),
    ];
    // The rejections the spec names (§2.3, §3.2) must still be named there.
    for name in rejects.map(reject) {
        if matches!(name, "UnknownType" | "UnknownOp" | "Oversized" | "BadBatch" | "BadEvent") {
            assert!(spec.contains(name), "the code has RejectReason::{name}, the spec no longer names it");
        }
    }
}

#[test]
fn the_table_reader_handles_backticked_pipes_and_asides() {
    assert_eq!(split_cells("| `a | b` | c |"), ["`a | b`", "c"]);
    assert_eq!(clean("`deadline` (8 s after the answer, F14)"), "deadline");
    assert_eq!(seconds_ns("deadline (8 s after the answer, F14)"), Some(8_000_000_000));
    assert_eq!(seconds_ns("arms the created deadline (1.553 s, F14)"), Some(1_553_000_000));
    assert_eq!(seconds_ns("`Pending { timeout = ready + 3.0 s }`"), Some(3_000_000_000));
    assert!(names("see O1, O2.", "O1") && !names("O10", "O1") && !names("MO1", "O1"));
}

#[test]
fn s4_3_lists_history_and_session_effects() {
    let spec = read(&crate_dir().join("../../docs/skydive-core-spec.md"));
    let rows = table(&spec, "4.3");
    for (effect, owner) in [
        ("`WireHistory(FrameRef)`", "History"),
        ("`StoreSession`", "Lifecycle"),
        ("`Snapshot { origin_revision, page, legacy }`", "History"),
    ] {
        assert!(rows.iter().any(|row| row.cell(0) == effect && row.cell(1) == owner), "missing {effect} from {owner}");
    }
}
