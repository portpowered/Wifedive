//! The reference's history retention, run inside each `memory.update` it applies and never at any
//! other time: the server checks an uploaded history against the states its own updates produced,
//! so a store edited between updates (pruned at call start, say) is refused as an unknown state.
//!
//! An item goes when it is an observation, an image header or a system prompt, when its
//! `expires_at` has passed, or when it is user or assistant text older than the history's
//! retention, unless a file cites it (`referenced_item_ids`). Tasks are never removed here.
use std::collections::BTreeSet;

use serde_json::Value;

use super::format::StoreState;

const SECONDS_PER_DAY: f64 = 86_400.0;
/// `session.history.retention_days`, which the reference sends for every call.
const RETENTION_DAYS: f64 = 30.0;
/// Kinds the reference never keeps past the update that brings them.
const TRANSIENT: [&str; 3] = ["observation", "image_header", "system_prompt"];
/// Kinds kept until they are older than the retention.
const CONVERSATION: [&str; 2] = ["user_text", "assistant_text"];

/// Server timestamps are Unix seconds with a fractional part. Returns whether anything went.
pub(super) fn after_update(state: &mut StoreState, now: f64) -> bool {
    let cited: BTreeSet<String> = state
        .files
        .iter()
        .flat_map(|file| file["referenced_item_ids"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let text_cutoff = now - RETENTION_DAYS * SECONDS_PER_DAY;
    let before = state.items.len();
    state.items.retain(|item| {
        let kind = item["kind"].as_str().unwrap_or_default();
        let expired = item["expires_at"].as_f64().is_some_and(|expiry| expiry <= now);
        let old_text = CONVERSATION.contains(&kind) && item["created"].as_f64().is_some_and(|created| created <= text_cutoff);
        let goes = TRANSIENT.contains(&kind) || expired || old_text;
        !goes || item["id"].as_str().is_some_and(|id| cited.contains(id))
    });
    before != state.items.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: f64 = 1_800_000_000.25;

    fn kept(items: Value, files: Value) -> Vec<String> {
        let mut state = StoreState::default();
        state.apply(2, json!({"items": items, "files": files}).to_string().as_bytes()).unwrap();
        after_update(&mut state, NOW);
        state.items.iter().map(|i| i["id"].as_str().unwrap().to_owned()).collect()
    }

    #[test]
    fn transient_kinds_expired_items_and_old_text_go_unless_a_file_cites_them() {
        let old = NOW - 31.0 * SECONDS_PER_DAY;
        let items = json!([
            {"id":"shot","kind":"observation","created":NOW,"expires_at":NOW+9.0},
            {"id":"header","kind":"image_header","created":NOW,"expires_at":NOW+9.0},
            {"id":"prompt","kind":"system_prompt","created":NOW,"expires_at":NOW+9.0},
            {"id":"expired","kind":"reasoning","created":NOW-9.0,"expires_at":NOW},
            {"id":"old said","kind":"user_text","created":old,"expires_at":NOW+9.0},
            {"id":"old reply","kind":"assistant_text","created":old,"expires_at":NOW+9.0},
            {"id":"old step","kind":"command","created":old,"expires_at":NOW+9.0},
            {"id":"said","kind":"user_text","created":NOW-9.0,"expires_at":NOW+9.0},
            {"id":"cited","kind":"observation","created":NOW,"expires_at":NOW-9.0},
            {"id":"undated","kind":"reasoning"}
        ]);
        let files = json!([{"id":"f","referenced_item_ids":["cited"]}]);
        assert_eq!(kept(items, files), ["old step", "said", "cited", "undated"]);
    }

    #[test]
    fn tasks_are_never_removed() {
        let mut state = StoreState::default();
        state.apply(2, br#"{"tasks":[{"id":1,"state":"done","created":0}]}"#).unwrap();
        assert!(!after_update(&mut state, NOW));
        assert_eq!(state.tasks.len(), 1);
    }
}
