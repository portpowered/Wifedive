//! Wire Task 23, demo D1: a Facebook Marketplace scan on the real Skydive server and the real
//! desktop. The model searches Marketplace for "Echo Show 2" in the owner's own browser, where the
//! owner is already signed in, looks through the listings and types one line per listing (title,
//! price, location, link) into a Notepad the test opened. The run: `g3/market.rs`.
//!
//! Read only: the request says so; the sink's veto (`portos_skydive_session::edge::veto`, built with
//! `test-util` only) refuses, before it is sent, any text but the search term and any key but the
//! navigation keys while anything but the test's Notepad is in front, and the call stops; the
//! trace guard (`g3/readonly.rs`) reports which command it was; the owner watches the run, the
//! backstop for what neither can see (a single click on Message or Buy). The test never opens a
//! sign-in page, never types a password or code, refuses to start on a sign-in page and stops on
//! one (or on Messenger or a checkout page) reached during the run.
//!
//! Passes when the guard never tripped, no input is left held, Notepad holds at least 10 distinct
//! Marketplace listings (`g3/listings.rs`), and the owner says the printed lines match the page.
//!
//! **It uses the owner's Facebook account in the owner's browser, sends the primary display to the
//! server and clicks and types on the real desktop**, so only the owner runs it, by hand
//! (`docs/development/TESTING.md`, "The Marketplace demo"). `#[ignore]`, and it returns at once
//! unless `PORTOS_SKYDIVE_LIVE=1`, `PORTOS_SKYDIVE_DESKTOP=1` and
//! `PORTOS_SKYDIVE_DEMO_MARKETPLACE=1`. The offline parts are `marketplace.rs`.
#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod g3;

use std::path::PathBuf;

use g3::listings::MIN_LISTINGS;
use g3::market;

/// The run's temporary directory (under the target's), or `None` (the test returns) unless every
/// opt-in is set.
fn enabled() -> Option<tempfile::TempDir> {
    let on = |k: &str| std::env::var(k).as_deref() == Ok("1");
    if on("PORTOS_SKYDIVE_LIVE") && on("PORTOS_SKYDIVE_DESKTOP") && on("PORTOS_SKYDIVE_DEMO_MARKETPLACE") {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        std::fs::create_dir_all(&root).unwrap();
        return Some(tempfile::Builder::new().prefix("marketplace-run-").tempdir_in(root).unwrap());
    }
    eprintln!(
        "skipped: set PORTOS_SKYDIVE_LIVE=1, PORTOS_SKYDIVE_DESKTOP=1 and PORTOS_SKYDIVE_DEMO_MARKETPLACE=1 (your Facebook account, your real desktop)"
    );
    None
}

#[test]
#[ignore = "the owner's Facebook account on the real desktop: PORTOS_SKYDIVE_LIVE=1 PORTOS_SKYDIVE_DESKTOP=1 PORTOS_SKYDIVE_DEMO_MARKETPLACE=1"]
fn live_marketplace_scan() {
    let Some(dir) = enabled() else { return };
    let o = market::run(dir.path());
    println!("[desk] the test leaves the browser as it is: close the Marketplace tab yourself");
    assert_eq!(o.trip, None, "the read-only guard stopped the call");
    assert_eq!((o.stuck, o.left_held), (0, false), "no input left held");
    assert_eq!(o.dropped, 0, "the tap dropped none of the call's texts");
    assert!(o.score.passed(), "at least {MIN_LISTINGS} distinct listings in Notepad: {} (ended {:?})", o.score.listings.len(), o.end);
    assert!(o.owner_agrees, "the owner did not confirm that the lines match the page");
}
