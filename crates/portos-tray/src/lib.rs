//! What the tray launcher (`portos-tray`) does that needs no window: start
//! Port OS ([`portos`]), the setup page's steps ([`first_run`]), its sign-in
//! to Port OS ([`cloud`]) and agents ([`agents`]), the Droid settings window ([`settings`]), the Call timings window's data ([`timings`]), the Wifedive steps and settings ([`wifedive`]), Wifedive's usage statistics events ([`usage`]), and the pages'
//! files ([`page`]). The binary adds the icon,
//! its menu and the window on Windows and macOS; the tests drive these
//! directly, with the page in a headless browser.

pub mod agents;
/// This build's stamp (`build/build_info.rs`), for the settings page's footer.
pub mod build_info {
    include!("../build/build_info.rs");
}
pub mod cloud;
pub mod first_run;
pub mod instance;
pub mod page;
pub mod plan_usage;
pub mod portos;
pub mod settings;
pub mod setup_commands;
pub mod tasks;
pub mod timings;
pub mod usage;
pub mod wifedive;
pub mod wifedive_settings;

/// The build script's own helpers (`build/stamp.rs`), checked here: the script cannot test itself.
#[cfg(test)]
#[allow(dead_code)]
mod stamp_tests {
    include!("../build/stamp.rs");

    #[test]
    fn build_times_are_written_in_utc_by_hand() {
        assert_eq!(stamp_utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(stamp_utc(951_782_400), "2000-02-29 00:00 UTC");
        assert_eq!(stamp_utc(1_797_693_826), "2026-12-19 15:23 UTC");
        assert_eq!(stamp_utc(4_102_444_799), "2099-12-31 23:59 UTC");
    }
}
