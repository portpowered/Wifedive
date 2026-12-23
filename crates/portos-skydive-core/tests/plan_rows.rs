//! Plan §8.5's M8 core rows (decode, lifecycle, codec) are machine-checked: each row of the plan
//! names the tests that cover it, or is deferred with a reason, so a row cannot go untested.

#![allow(clippy::disallowed_methods, clippy::indexing_slicing, clippy::panic)]

use std::fs;
use std::path::{Path, PathBuf};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

/// Names of the `#[test]` functions in the core's sources and tests, and in the client's tests: the
/// session engine's (where the keymap agreement lives) and the Wifedive worker's.
fn test_fns() -> Vec<String> {
    let root = crate_dir();
    let dirs = [
        "src",
        "src/systems",
        "src/systems/memory",
        "src/wire",
        "src/wire/tests",
        "tests",
        "../portos-skydive-session/tests",
        "../portos-skydive/tests",
    ];
    let mut files: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        let entries = fs::read_dir(root.join(dir)).unwrap_or_else(|e| panic!("cannot list {dir}: {e}"));
        files.extend(entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "rs")));
    }
    let mut out = Vec::new();
    for path in files {
        let mut is_test = false;
        for line in read(&path).lines() {
            let t = line.trim();
            if t.starts_with("#[test]") {
                is_test = true;
            } else if let Some(rest) = t.strip_prefix("fn ").filter(|_| is_test) {
                out.push(rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect());
                is_test = false;
            } else if !t.starts_with('#') && !t.starts_with("//") && !t.is_empty() {
                is_test = false;
            }
        }
    }
    out
}

/// Plan §8.5's M8 core rows (decode, lifecycle, codec), each found by a phrase of its text, with
/// the tests that cover it. A row is in exactly one of this table and [`PLAN_8_5_DEFERRED`].
const PLAN_8_5_M8: &[(&str, &[&str])] = &[
    (
        "per-command strictness",
        &[
            "every_command_refusal_fails_only_itself_as_invalid_command",
            "malformed_command_fields_become_invalid",
            "confirm_accepts_the_edges_of_its_bounds",
            "the_keymaps_chords_are_accepted_hotkeys",
            "a_hotkey_name_follows_the_keymaps_fn_grammar_at_any_length",
            "the_decoder_accepts_exactly_the_hotkeys_the_keymap_translates",
            "a_malformed_command_is_invalid_even_when_its_capture_is_stale_or_missing",
        ],
    ),
    (
        "`gesture` enums and `speed`",
        &[
            "every_command_refusal_fails_only_itself_as_invalid_command",
            "previews_are_validated_and_a_bad_one_fails_the_batch",
            "previews_are_checked_by_operation_and_a_text_begin_is_the_typing_signal",
            "ready_ink_validates_every_point_before_allocating_payload",
            "long_plain_and_escaped_points_share_the_ink_and_preview_grammar",
            "ready_batches_go_to_commands_in_order_and_previews_are_counted",
        ],
    ),
    (
        "required event fields",
        &[
            "an_event_without_a_field_the_reference_requires_is_refused",
            "an_event_missing_a_required_field_closes_with_protocol_error",
            "an_event_the_reference_cannot_read_closes_protocol_error_and_counts_bad_event",
            "an_unreadable_event_before_the_handshake_still_closes",
            "a_65_byte_close_reason_still_ends_the_session",
            "a_memory_update_body_has_the_required_shape_under_either_naming",
            "an_update_under_the_real_servers_names_is_written_and_acknowledged",
            "a_malformed_body_closes_before_any_store_write",
            "a_joined_body_the_reference_cannot_decode_closes_before_any_store_write",
        ],
    ),
    (
        "`session.created` checks",
        &[
            "row_awaiting_created_mismatch_closes_with_protocol_error_and_no_startup",
            "an_event_without_a_field_the_reference_requires_is_refused",
        ],
    ),
    (
        "reject NaN, Infinity",
        &["the_codec_refuses_nan_infinity_overflow_and_non_integers", "an_outbound_event_over_65536_bytes_is_never_queued"],
    ),
];

/// Plan §8.5's M8 core rows left for later, each with why; no test claims them.
const PLAN_8_5_DEFERRED: &[(&str, &str)] = &[(
    "the draw-form schema",
    "deferred: the draw forms stay unadvertised (plan 7.1) and keep today's `points`; this matters only if they are ever advertised",
)];

#[test]
fn plan_8_5_every_m8_core_decode_row_names_its_tests() {
    let plan = read(&crate_dir().join("../../docs/skydive-windows-plan.md"));
    // A bullet runs from its `- ` line to the next bullet or blank line.
    let mut rows: Vec<String> = Vec::new();
    for line in plan.lines() {
        match rows.last_mut() {
            Some(r) if !line.trim().is_empty() && !line.starts_with("- ") && line.starts_with("  ") => r.push_str(line),
            _ => rows.push(line.to_owned()),
        }
    }
    let core: Vec<&String> = rows
        .iter()
        .filter(|r| ["- M8, core decode", "- M8, core lifecycle", "- M8, core codec"].iter().any(|p| r.starts_with(p)))
        .collect();
    let listed = PLAN_8_5_M8.len() + PLAN_8_5_DEFERRED.len();
    assert_eq!(core.len(), listed, "§8.5 has {} M8 core rows; the tables list {listed}", core.len());
    let tests = test_fns();
    for row in core {
        let deferred = PLAN_8_5_DEFERRED.iter().filter(|(phrase, _)| row.contains(phrase)).count();
        let found: Vec<_> = PLAN_8_5_M8.iter().filter(|(phrase, _)| row.contains(phrase)).collect();
        assert_eq!(found.len() + deferred, 1, "§8.5 row needs exactly one entry in PLAN_8_5_M8 or PLAN_8_5_DEFERRED: {row}");
        if deferred == 1 {
            continue;
        }
        for name in found[0].1 {
            assert!(tests.iter().any(|n| n == name), "§8.5 row names {name}, which is not a test: {row}");
        }
    }
}
