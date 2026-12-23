//! The rolling windows, the median and the mean on a fake clock: every time is given.
#![allow(clippy::unwrap_used)]

use portos_skydive_core::latency::CommandKind;
use portos_skydive_core::latency::event::Data;
use serde_json::json;

use super::*;

const MS: u64 = 1_000_000;
const S: u64 = 1_000 * MS;

fn ready(t: &mut Tracker, at: u64, action: u64, kind: CommandKind) {
    t.observe(at, Data::CommandReady { turn: None, batch: action, action, kind });
}

fn landed(t: &mut Tracker, at: u64, action: u64) {
    t.observe(at, Data::InputFirst { action, epoch: 0, region: 1 });
}

fn visible(t: &mut Tracker, at: u64, action: u64) {
    t.observe(at, Data::VisibleChange { turn: None, batch: action, action, epoch: 0, frame: action });
}

/// A click received at `ready_ms` that landed `us_ms` later.
fn click(t: &mut Tracker, action: u64, ready_ms: u64, us_ms: u64) {
    ready(t, ready_ms * MS, action, CommandKind::Click);
    landed(t, (ready_ms + us_ms) * MS, action);
}

#[test]
fn nothing_yet_is_dashes() {
    let mut t = Tracker::default();
    t.tick(5 * S);
    let s = t.snapshot();
    assert_eq!((s.clicks, s.actions, s.elapsed_ms), (0, 0, 5_000));
    assert_eq!((s.clicks_per_min, s.actions_per_min, s.reaction), (None, None, None));
    assert_eq!((s.call_clicks_per_sec, s.call_clicks_per_min, s.call_reaction), (None, None, None));
    let v = s.to_json();
    assert_eq!(v["reactionMs"], json!(null));
    assert_eq!(v["call"], json!({"clicksPerSec": null, "clicksPerMin": null, "reactionMs": null}));
    assert_eq!(v["windows"], json!({"rateSeconds": 60, "reactionActions": 20}));
}

#[test]
fn counts_only_inputs_that_landed_and_clicks_by_kind() {
    let mut t = Tracker::default();
    click(&mut t, 1, 100, 5);
    ready(&mut t, 200 * MS, 2, CommandKind::Press);
    landed(&mut t, 210 * MS, 2);
    ready(&mut t, 300 * MS, 3, CommandKind::Click); // refused: never landed
    ready(&mut t, 400 * MS, 4, CommandKind::Inspect); // no input
    landed(&mut t, 220 * MS, 2); // a repeat report
    landed(&mut t, 90 * MS, 5); // unknown action
    t.tick(S);
    let s = t.snapshot();
    assert_eq!((s.clicks, s.actions), (1, 2));
    assert_eq!((s.clicks_per_min, s.actions_per_min), (Some(1), Some(2)));
}

#[test]
fn the_rolling_rates_keep_the_last_sixty_seconds() {
    let mut t = Tracker::default();
    // One click every second for 90 s, and a key press every other second.
    for i in 0..90u64 {
        click(&mut t, 2 * i + 1, i * 1000, 10);
        if i % 2 == 0 {
            ready(&mut t, (i * 1000 + 20) * MS, 2 * i + 2, CommandKind::Text);
            landed(&mut t, (i * 1000 + 30) * MS, 2 * i + 2);
        }
        t.tick(i * S + 500 * MS);
    }
    t.tick(90 * S);
    let s = t.snapshot();
    assert_eq!((s.clicks, s.actions), (90, 135));
    // Landed in (30 s, 90 s]: clicks at 30.01..89.01 s, presses at 30.03, 32.03 .. 88.03 s.
    assert_eq!(s.clicks_per_min, Some(60));
    assert_eq!(s.actions_per_min, Some(90));
    // Whole call: 90 clicks over 90 s.
    assert_eq!((s.call_clicks_per_sec, s.call_clicks_per_min), (Some(1.0), Some(60)));
    // Another minute with nothing: the rolling rate is zero, the whole-call one falls.
    t.tick(180 * S);
    let s = t.snapshot();
    assert_eq!((s.clicks_per_min, s.actions_per_min), (Some(0), Some(0)));
    assert_eq!((s.call_clicks_per_sec, s.call_clicks_per_min), (Some(0.5), Some(30)));
}

#[test]
fn whole_call_clicks_per_second_has_two_decimals() {
    let mut t = Tracker::default();
    for i in 0..7 {
        click(&mut t, i + 1, i * 100, 1);
    }
    t.tick(3 * S);
    let s = t.snapshot();
    assert_eq!(s.call_clicks_per_sec, Some(2.33));
    assert_eq!(s.call_clicks_per_min, Some(140));
    assert_eq!(s.to_json()["call"]["clicksPerSec"], json!(2.33));
}

#[test]
fn a_reaction_runs_from_the_change_seen_to_the_next_input() {
    let mut t = Tracker::default();
    click(&mut t, 1, 1_000, 10); // landed at 1.010 s
    visible(&mut t, 1_050 * MS, 1); // the screen answered at 1.050 s
    click(&mut t, 2, 1_400, 20); // received 350 ms later, landed 20 ms after that
    t.tick(2 * S);
    let r = t.snapshot().reaction.unwrap();
    assert_eq!((r.ms, r.agent_ms, r.us_ms, r.samples), (370, 350, 20, 1));
    assert_eq!(t.snapshot().call_reaction, Some(r));
    assert_eq!(t.snapshot().to_json()["reactionMs"], json!({"median": 370, "agent": 350, "us": 20, "samples": 1}));
    assert_eq!(t.snapshot().to_json()["call"]["reactionMs"], json!({"mean": 370, "agent": 350, "us": 20, "samples": 1}));
}

#[test]
fn an_action_with_no_change_seen_before_it_has_no_reaction() {
    let mut t = Tracker::default();
    click(&mut t, 1, 1_000, 10);
    // The agent sent the next one before the screen changed: no reaction for it.
    click(&mut t, 2, 1_020, 5);
    visible(&mut t, 1_060 * MS, 1);
    // A change that came before the previous input landed is not what this action reacts to.
    click(&mut t, 3, 1_500, 5); // pairs with 1.060 s
    visible(&mut t, 1_400 * MS, 2); // late report, still before #3's receipt: the latest one wins
    click(&mut t, 4, 1_700, 5); // no change after #3 landed
    t.tick(2 * S);
    let s = t.snapshot();
    let r = s.reaction.unwrap();
    assert_eq!((r.ms, r.agent_ms, r.us_ms, r.samples), (105, 100, 5, 1));
    assert_eq!(s.actions, 4);
}

#[test]
fn the_median_is_of_the_last_twenty_and_the_mean_of_the_whole_call() {
    let mut t = Tracker::default();
    // 30 reactions: agent 100, 200 .. 3000 ms, each landing 10 ms after receipt.
    let mut at = 0;
    for i in 0..30u64 {
        click(&mut t, i + 1, at, 10);
        visible(&mut t, (at + 20) * MS, i + 1);
        at += 20 + (i + 1) * 100;
        t.tick(at * MS);
    }
    click(&mut t, 31, at, 10);
    t.tick((at + 100) * MS);
    let s = t.snapshot();
    // Reactions 2..31 have agent (i)*100 for i = 1..30; the last twenty are 1100..3000 ms.
    let r = s.reaction.unwrap();
    assert_eq!(r.samples, 20);
    assert_eq!((r.agent_ms, r.us_ms, r.ms), (2050, 10, 2060), "even count: the two middle ones averaged");
    let mean = s.call_reaction.unwrap();
    assert_eq!((mean.samples, mean.agent_ms, mean.us_ms, mean.ms), (30, 1550, 10, 1560));
}

#[test]
fn settled_samples_count_the_same_as_live_ones() {
    let mut t = Tracker::default();
    click(&mut t, 1, 0, 10);
    visible(&mut t, 50 * MS, 1);
    click(&mut t, 2, 250, 10);
    visible(&mut t, 300 * MS, 2);
    click(&mut t, 3, 700, 20);
    t.tick(S);
    let before = t.snapshot();
    // Long after: both settle, and the numbers do not move.
    t.tick(100 * S);
    let after = t.snapshot();
    assert_eq!(before.reaction, after.reaction);
    assert_eq!(before.call_reaction, after.call_reaction);
    let r = after.reaction.unwrap();
    assert_eq!((r.samples, r.ms), (2, 315), "median of 210 and 420");
    assert!(t.held.is_empty() && t.visible.is_empty(), "settled and pruned");
    // A later action reacts only to changes after the last settled input.
    click(&mut t, 4, 101_000, 10);
    t.tick(102 * S);
    assert_eq!(t.snapshot().call_reaction.unwrap().samples, 2);
}

#[test]
fn the_median_of_an_odd_count_is_the_middle_sample_and_its_split() {
    let s = |total_us, us_us| Sample { total_us, agent_us: total_us - us_us, us_us };
    assert_eq!(median(vec![s(300_000, 10_000), s(100_000, 1_000), s(200_000, 50_000)]), Some(s(200_000, 50_000)));
    assert_eq!(median(vec![]), None);
    let r = Reaction::of(s(200_400, 50_600), 3);
    assert_eq!((r.ms, r.agent_ms, r.us_ms), (200, 149, 51), "agent + us = total in whole ms");
}

#[test]
fn the_shared_handle_ignores_other_rows() {
    let perf = Perf::default();
    perf.observe(5, Data::TextSent { turn: 1 });
    perf.observe(10, Data::CommandReady { turn: None, batch: 1, action: 1, kind: CommandKind::Click });
    perf.observe(20, Data::InputFirst { action: 1, epoch: 0, region: 0 });
    perf.tick(S);
    assert_eq!(perf.clone().snapshot().clicks, 1);
}
