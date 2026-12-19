//! Usage statistics (W21, Skydive Windows plan §9.4) are compiled in only when our release pipeline
//! gives both Google Analytics ids at build time: `WIFEDIVE_GA_MEASUREMENT_ID` and
//! `WIFEDIVE_GA_API_SECRET`. Then this sets `cfg(wifedive_ga)`, which compiles the sender and
//! Google's address in; any other build (every build from source, every fork, every test build)
//! has neither. The ids themselves are read with `env!` where they are used, never printed here.
//!
//! It also sets the build stamp each recording notes about its client (`../portos-tray/build/stamp.rs`).
//!
//! `cfg(wifedive_sender)` compiles the sender's thread and HTTP code: with `wifedive_ga`, or with
//! the `test-util` feature, whose sender can reach only a loopback test endpoint (the fake in
//! `portos-testkit`), so tests never reach Google.

include!("../portos-tray/build/stamp.rs");

const IDS: [&str; 2] = ["WIFEDIVE_GA_MEASUREMENT_ID", "WIFEDIVE_GA_API_SECRET"];

fn main() {
    build_stamp();
    println!("cargo::rustc-check-cfg=cfg(wifedive_ga)");
    println!("cargo::rustc-check-cfg=cfg(wifedive_sender)");
    for id in IDS {
        println!("cargo::rerun-if-env-changed={id}");
    }
    let ga = IDS.iter().all(|id| std::env::var(id).is_ok_and(|v| !v.trim().is_empty()));
    if ga {
        println!("cargo::rustc-cfg=wifedive_ga");
    }
    if ga || std::env::var_os("CARGO_FEATURE_TEST_UTIL").is_some() {
        println!("cargo::rustc-cfg=wifedive_sender");
    }
}
