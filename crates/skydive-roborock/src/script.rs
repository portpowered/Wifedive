//! Scripts that drive the panel without a model (M2): one step a line.
//!
//! ```text
//! # comments and blank lines are skipped
//! click forward        # one step (or one sound: happy, sad, alarm)
//! hold left 1500       # hold a move button for 1.5 s
//! wait 500             # do nothing for 0.5 s
//! line F0.6 L45        # run a move line, as typed into MOVE
//! stop                 # STOP: clear the queue and halt
//! home                 # GO HOME
//! ```
//!
//! Buttons: `forward`, `back`, `left`, `right`, `around`, `happy`, `sad`, `alarm`, `stop`, `home`.

use std::time::Duration;

use crate::app::App;
use crate::moves::Motion;
use crate::panel::PanelButton;
use crate::sounds::Sound;

/// One line of a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Click(PanelButton),
    Hold(PanelButton, Duration),
    Wait(Duration),
    /// A move line, its tokens joined by single spaces.
    Line(String),
    Stop,
    Home,
}

/// Reads a script.
///
/// # Errors
/// The first line that is not a step, with its number.
pub fn parse(text: &str) -> Result<Vec<Step>, String> {
    let mut steps = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let bad = || {
            format!(
                "line {}: expected `click <button>`, `hold <button> <ms>`, `wait <ms>`, `line <tokens>`, `stop` or `home`, not `{line}`",
                n + 1
            )
        };
        let ms = |w: &str| w.parse::<u64>().map(Duration::from_millis).map_err(|_| bad());
        let step = match words.as_slice() {
            ["click", b] => Step::Click(button(b).ok_or_else(bad)?),
            ["hold", b, t] => Step::Hold(button(b).ok_or_else(bad)?, ms(t)?),
            ["wait", t] => Step::Wait(ms(t)?),
            ["line", tokens @ ..] if !tokens.is_empty() => Step::Line(tokens.join(" ")),
            ["stop"] => Step::Stop,
            ["home"] => Step::Home,
            _ => return Err(bad()),
        };
        steps.push(step);
    }
    Ok(steps)
}

/// A button by its script name.
#[must_use]
pub fn button(name: &str) -> Option<PanelButton> {
    Some(match name.to_ascii_lowercase().as_str() {
        "forward" => PanelButton::Move(Motion::Forward),
        "back" => PanelButton::Move(Motion::Back),
        "left" => PanelButton::Move(Motion::TurnLeft),
        "right" => PanelButton::Move(Motion::TurnRight),
        "around" => PanelButton::Move(Motion::TurnAround),
        "happy" => PanelButton::Sound(Sound::Happy),
        "sad" => PanelButton::Sound(Sound::Sad),
        "alarm" => PanelButton::Sound(Sound::Alarm),
        "stop" => PanelButton::Stop,
        "home" => PanelButton::GoHome,
        _ => return None,
    })
}

/// Runs `steps` on `app`, in real time, until done or `stopped()` says so.
pub fn run(app: &App, steps: &[Step], stopped: impl Fn() -> bool) {
    for step in steps {
        if stopped() {
            return;
        }
        match step {
            Step::Click(b) => app.click(*b),
            Step::Hold(b, t) => {
                app.press(*b);
                sleep_unless(*t, &stopped);
                app.release(*b);
            }
            Step::Wait(t) => sleep_unless(*t, &stopped),
            Step::Line(text) => app.run_line(text),
            Step::Stop => app.click(PanelButton::Stop),
            Step::Home => app.click(PanelButton::GoHome),
        }
    }
}

/// A script's own wait (it is the script's timing, not a wait for state).
fn sleep_unless(t: Duration, stopped: &impl Fn() -> bool) {
    let end = std::time::Instant::now() + t;
    while !stopped() {
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return;
        }
        std::thread::sleep(left.min(Duration::from_millis(50)));
    }
}

/// The script `--no-agent` runs when none is given: every move once and a sound.
/// A click while a move runs is dropped (one move at a time), so the steps are spaced by a move's
/// length.
pub const DEMO: &str =
    "click forward\nwait 1200\nclick left\nwait 1200\nhold forward 2500\nwait 1200\nclick happy\nclick right\nwait 1200\nclick back\n";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_reads_its_steps_and_names_a_bad_line() {
        let steps = parse("# demo\nclick forward\n\nhold left 1500 # turn\nwait 20\nclick alarm\n");
        assert_eq!(
            steps,
            Ok(vec![
                Step::Click(PanelButton::Move(Motion::Forward)),
                Step::Hold(PanelButton::Move(Motion::TurnLeft), Duration::from_millis(1500)),
                Step::Wait(Duration::from_millis(20)),
                Step::Click(PanelButton::Sound(Sound::Alarm)),
            ])
        );
        let bad = parse("click forward\njump 3\n");
        assert!(bad.as_ref().is_err_and(|e| e.starts_with("line 2:")), "{bad:?}");
        assert!(parse("hold forward soon").is_err());
        assert!(parse(DEMO).is_ok());
    }

    #[test]
    fn a_script_runs_lines_stops_and_goes_home() {
        let steps = parse("line F0.6  L45 # square corner\nstop\nhome\nclick stop\nclick home\n");
        assert_eq!(
            steps,
            Ok(vec![
                Step::Line("F0.6 L45".into()),
                Step::Stop,
                Step::Home,
                Step::Click(PanelButton::Stop),
                Step::Click(PanelButton::GoHome),
            ])
        );
        assert!(parse("line").is_err(), "a line needs tokens");
        assert!(parse("stop now").is_err());
    }
}
