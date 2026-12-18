//! Pure unit tests of the display grant: one per refusal and per session rule.

use serde_json::json;

use super::*;

const DROID: WindowId = WindowId(0x1234);
const PORTOS_PID: u32 = 4242;
const PRIMARY: &str = "\\\\.\\DISPLAY1";
const SECOND: &str = "\\\\.\\DISPLAY2";
const IN: ScreenPoint = ScreenPoint { x: 100, y: 100 };

fn displays() -> Vec<DisplayInfo> {
    vec![
        DisplayInfo { id: PRIMARY.into(), primary: true, bounds: ScreenRect { x: 0, y: 0, width: 1920, height: 1080 } },
        DisplayInfo { id: SECOND.into(), primary: false, bounds: ScreenRect { x: -1280, y: 0, width: 1280, height: 1024 } },
    ]
}

/// Another app's window on the primary monitor.
fn window(id: u64) -> WindowInfo {
    WindowInfo {
        window_id: WindowId(id),
        process_id: 7,
        app_id: "chrome.exe".into(),
        elevation: Elevation::No,
        monitor: Some(PRIMARY.into()),
    }
}

fn primary() -> DisplayGrant {
    let mut g = DisplayGrant::from_config(&json!({"display_grant": "primary"}))
        .unwrap()
        .with_own_windows(vec![DROID])
        .with_own_processes(vec![PORTOS_PID]);
    g.bind(&displays()).unwrap();
    g
}

fn by_name(name: &str) -> DisplayGrant {
    let mut g = DisplayGrant::new(DisplaySelection::Monitor(name.into()));
    g.bind(&displays()).unwrap();
    g
}

/// The refusal's reason, after checking it is `DENIED` with that reason.
fn reason(r: Result<(), GrantRefusal>) -> &'static str {
    let refusal = r.unwrap_err();
    let err = refusal.to_rpc_error();
    assert_eq!(err.kind(), Some("DENIED"), "{refusal:?}");
    assert_eq!(err.data.as_ref().unwrap()["reason"], refusal.reason());
    refusal.reason()
}

#[test]
fn the_setting_is_off_by_default_and_has_one_syntax() {
    assert_eq!(DisplayGrant::from_config(&json!({})).unwrap(), DisplayGrant::default());
    assert_eq!(DisplayGrant::from_config(&json!({"display_grant": "off"})).unwrap(), DisplayGrant::default());
    assert!(!DisplayGrant::default().is_on());
    assert_eq!(DisplayGrant::from_config(&json!({"display_grant": "primary"})).unwrap().monitor(), &DisplaySelection::Primary);
    let named = DisplayGrant::from_config(&json!({"display_grant": "monitor:\\\\.\\DISPLAY2"})).unwrap();
    assert_eq!(named.monitor(), &DisplaySelection::Monitor(SECOND.into()));
    for bad in [json!("\\\\.\\DISPLAY2"), json!(""), json!("monitor:"), json!("Primary"), json!(2)] {
        let err = DisplayGrant::from_config(&json!({ "display_grant": bad })).unwrap_err();
        assert_eq!(err.kind(), Some("INVALID_CONFIG"), "{bad}");
        assert_eq!(err.data.as_ref().unwrap()["reason"], "DISPLAY_INVALID", "{bad}");
    }
}

#[test]
fn a_target_on_the_granted_display_is_allowed() {
    let g = primary();
    assert_eq!(g.check(IN, window(1)), Ok(()));
    assert_eq!(g.check(ScreenPoint { x: 1919, y: 1079 }, window(1)), Ok(()));
    assert_eq!(g.check_keys(window(1)), Ok(()));
    let second = by_name(SECOND);
    assert_eq!(second.display().unwrap().bounds.x, -1280);
    let there = WindowInfo { monitor: Some(SECOND.into()), ..window(1) };
    assert_eq!(second.check(ScreenPoint { x: -1, y: 0 }, there.clone()), Ok(()));
    assert_eq!(second.check_keys(there), Ok(()));
}

#[test]
fn no_grant_is_display_grant_required() {
    let mut off = DisplayGrant::default();
    assert_eq!(off.bind(&displays()), Err(GrantRefusal::NoGrant));
    assert_eq!(reason(off.check(IN, window(1))), "DISPLAY_GRANT_REQUIRED");
    assert_eq!(reason(off.check_keys(window(1))), "DISPLAY_GRANT_REQUIRED");
}

#[test]
fn a_missing_display_is_display_grant_required() {
    let mut g = DisplayGrant::new(DisplaySelection::Monitor("gone".into()));
    assert_eq!(g.bind(&displays()), Err(GrantRefusal::DisplayGone));
    assert_eq!(reason(g.check(IN, window(1))), "DISPLAY_GRANT_REQUIRED");
    let unbound = DisplayGrant::new(DisplaySelection::Primary);
    assert_eq!(unbound.check(IN, window(1)), Err(GrantRefusal::DisplayGone));
    assert_eq!(unbound.check_keys(window(1)), Err(GrantRefusal::DisplayGone));
}

#[test]
fn a_point_off_the_granted_display_is_outside_grant() {
    let g = primary();
    for at in [ScreenPoint { x: -1, y: 0 }, ScreenPoint { x: 1920, y: 0 }, ScreenPoint { x: 0, y: 1080 }] {
        assert_eq!(g.check(at, window(1)), Err(GrantRefusal::OutsideGrant), "{at:?}");
        assert_eq!(reason(g.check(at, window(1))), "OUTSIDE_GRANT");
    }
}

#[test]
fn keys_to_a_window_off_the_granted_display_are_outside_grant() {
    let g = primary();
    for monitor in [Some(SECOND.to_owned()), None] {
        let w = WindowInfo { monitor, ..window(1) };
        assert_eq!(reason(g.check_keys(w)), "OUTSIDE_GRANT");
    }
}

#[test]
fn our_own_windows_are_refused_by_handle_and_by_process() {
    let g = primary();
    assert_eq!(reason(g.check(IN, window(DROID.0))), "OWN_WINDOW");
    assert_eq!(reason(g.check_keys(window(DROID.0))), "OWN_WINDOW");
    // An owned popup or the consent window: another handle, our process.
    let popup = WindowInfo { process_id: PORTOS_PID, ..window(99) };
    assert_eq!(reason(g.check(IN, popup.clone())), "OWN_WINDOW");
    assert_eq!(reason(g.check_keys(popup)), "OWN_WINDOW");
    // Ours comes before elevation.
    let elevated = WindowInfo { elevation: Elevation::Yes, ..window(DROID.0) };
    assert_eq!(g.check(IN, elevated), Err(GrantRefusal::OwnWindow));
}

#[test]
fn an_elevated_or_unknown_target_is_refused_and_named() {
    let g = primary();
    for elevation in [Elevation::Yes, Elevation::Unknown] {
        let admin = WindowInfo { app_id: "regedit.exe".into(), elevation, ..window(9) };
        let refusal = g.check(IN, admin.clone()).unwrap_err();
        assert_eq!(refusal, GrantRefusal::ElevatedTarget { app_id: "regedit.exe".into() });
        assert!(refusal.to_rpc_error().message.contains("regedit.exe"));
        assert_eq!(reason(g.check(IN, admin.clone())), "ELEVATED_TARGET");
        assert_eq!(reason(g.check_keys(admin)), "ELEVATED_TARGET");
    }
}

#[test]
fn lock_logoff_and_revocation_end_the_session_for_good() {
    let events = [
        (SessionEvent::Lock, EndReason::Locked),
        (SessionEvent::Logoff, EndReason::LoggedOff),
        (SessionEvent::Revoked, EndReason::Revoked),
    ];
    for (event, why) in events {
        let mut g = primary();
        assert_eq!(g.on_session_event(event), GrantDecision::End(why));
        assert_eq!(g.check(IN, window(1)), Err(GrantRefusal::Ended(why)));
        assert_eq!(g.check_keys(window(1)), Err(GrantRefusal::Ended(why)));
        assert_eq!(reason(g.check(IN, window(1))), "DISPLAY_GRANT_REQUIRED");
        // No resume: a later display change or bind does not bring it back.
        assert_eq!(g.on_session_event(SessionEvent::DisplaysChanged(displays())), GrantDecision::End(why));
        assert_eq!(g.bind(&displays()), Err(GrantRefusal::Ended(why)));
    }
    assert_eq!(EndReason::Locked.card(), None);
    assert_eq!(EndReason::LoggedOff.card(), None);
    assert_eq!(EndReason::Revoked.card(), Some("DISPLAY_GRANT_REQUIRED"));
}

#[test]
fn display_changes_follow_the_monitor_or_end_the_session() {
    let mut g = primary();
    let mut resized = displays();
    resized[0].bounds = ScreenRect { x: 0, y: 0, width: 2560, height: 1440 };
    assert_eq!(g.on_session_event(SessionEvent::DisplaysChanged(resized)), GrantDecision::Continue);
    assert_eq!(g.check(ScreenPoint { x: 2000, y: 1200 }, window(1)), Ok(()));
    let mut named = by_name(SECOND);
    let unplugged = vec![displays().remove(0)];
    assert_eq!(named.on_session_event(SessionEvent::DisplaysChanged(unplugged)), GrantDecision::End(EndReason::DisplayGone));
    assert_eq!(reason(named.check(ScreenPoint { x: -1, y: 0 }, window(1))), "DISPLAY_GRANT_REQUIRED");
    assert_eq!(EndReason::DisplayGone.card(), Some("DISPLAY_GRANT_REQUIRED"));
    // With no grant there is no display session to end.
    assert_eq!(DisplayGrant::default().on_session_event(SessionEvent::DisplaysChanged(displays())), GrantDecision::Continue);
}

#[test]
fn primary_does_not_follow_the_primary_to_another_screen() {
    let mut g = primary();
    let mut swapped = displays();
    swapped[0].primary = false;
    swapped[1].primary = true;
    assert_eq!(g.on_session_event(SessionEvent::DisplaysChanged(swapped.clone())), GrantDecision::End(EndReason::DisplayGone));
    assert_eq!(g.check(IN, window(1)), Err(GrantRefusal::Ended(EndReason::DisplayGone)));
    // A direct bind ends it the same way.
    let mut h = primary();
    assert_eq!(h.bind(&swapped), Err(GrantRefusal::DisplayGone));
    assert_eq!(h.bind(&displays()), Err(GrantRefusal::Ended(EndReason::DisplayGone)));
}
