//! `get-displays`: the displays a call could see, for the screen step of the first run (Wifedive
//! CX §3.1, step 5) and Settings → Screen, with the display the instance grants now.
//!
//! Each display has its name (the `monitor:<name>` the `display` setting takes), whether it is the
//! primary one, its place in the virtual desktop and whether a call can use it in this version:
//! only the primary display, which the media lane captures (a `monitor:<name>` grant does not
//! start; see `deps::check_display`). Names and sizes only: nothing is captured.

use portos_computer_use::DisplaySelection;
use portos_computer_use::grant::DisplayInfo;
use serde_json::{Value, json};

use crate::config::SkydiveConfig;

/// The answer: `{display, displays: [{id, primary, x, y, width, height, available}]}`, where
/// `display` is the instance's grant as its setting reads (`"off"`, `"primary"` or
/// `"monitor:<name>"`), or `null` before the instance has started.
#[must_use]
pub fn answer(config: Option<&SkydiveConfig>) -> Value {
    describe(config, &all())
}

fn describe(config: Option<&SkydiveConfig>, displays: &[DisplayInfo]) -> Value {
    let list: Vec<Value> = displays
        .iter()
        .map(|d| {
            json!({
                "id": d.id, "primary": d.primary, "available": d.primary,
                "x": d.bounds.x, "y": d.bounds.y, "width": d.bounds.width, "height": d.bounds.height,
            })
        })
        .collect();
    json!({"display": config.map(|c| setting(&c.display)), "displays": list})
}

/// The `display` setting's text for `choice`.
#[must_use]
pub fn setting(choice: &DisplaySelection) -> String {
    match choice {
        DisplaySelection::Off => "off".into(),
        DisplaySelection::Primary => "primary".into(),
        DisplaySelection::Monitor(name) => format!("monitor:{name}"),
    }
}

#[cfg(windows)]
fn all() -> Vec<DisplayInfo> {
    skydive_windows::os::displays()
}

/// No displays to offer off Windows: a call runs on Windows only.
#[cfg(not(windows))]
fn all() -> Vec<DisplayInfo> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use portos_computer_use::grant::ScreenRect;

    use super::*;

    #[test]
    fn each_display_with_the_grant_and_only_the_primary_available() {
        let displays = [
            DisplayInfo { id: r"\\.\DISPLAY1".into(), primary: true, bounds: ScreenRect { x: 0, y: 0, width: 2560, height: 1440 } },
            DisplayInfo { id: r"\\.\DISPLAY2".into(), primary: false, bounds: ScreenRect { x: -1920, y: 0, width: 1920, height: 1080 } },
        ];
        let off = SkydiveConfig { display: DisplaySelection::Off, ..SkydiveConfig::default() };
        let v = describe(Some(&off), &displays);
        assert_eq!(v["display"], "off");
        assert_eq!(
            v["displays"][0],
            json!({"id": r"\\.\DISPLAY1", "primary": true, "available": true, "x": 0, "y": 0, "width": 2560, "height": 1440})
        );
        assert_eq!((&v["displays"][1]["available"], &v["displays"][1]["x"]), (&json!(false), &json!(-1920)));
        assert_eq!(describe(None, &[])["display"], Value::Null, "before the instance starts");
        assert_eq!(setting(&DisplaySelection::Monitor("DP-2".into())), "monitor:DP-2");
        assert_eq!(setting(&DisplaySelection::Primary), "primary");
    }
}
