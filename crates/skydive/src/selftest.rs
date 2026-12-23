//! What `skydive test` reports: the live checks a desktop add-on runs on this computer.
//!
//! Each OS's add-on (`skydive-windows`, `skydive-linux`, `skydive-macos`) owns its checks and
//! returns them as [`Check`]s; the command line only prints them. A check that needs something
//! [`Options`] did not allow (sending real input, a person at the keyboard) is
//! [`Verdict::Skip`]ped with the flag that would run it, never run quietly.

use std::fmt;
use std::time::Duration;

/// What the person running the checks allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// How long the capture check takes pictures.
    pub capture_for: Duration,
    /// Send real input: small pointer moves and keys into a window the check opens itself (or a
    /// key no keyboard has), never into anyone else's window.
    pub input: bool,
    /// A person is at this computer's keyboard and mouse, and will press a key when asked. Implies
    /// `input`.
    pub takeover: bool,
    /// How long to wait for that person.
    pub person_within: Duration,
}

impl Default for Options {
    fn default() -> Options {
        Options { capture_for: Duration::from_secs(3), input: false, takeover: false, person_within: Duration::from_secs(15) }
    }
}

impl Options {
    /// Whether checks that send real input may run.
    #[must_use]
    pub fn sends_input(&self) -> bool {
        self.input || self.takeover
    }
}

/// How a check came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Verdict {
    /// It did what it should, within its limits.
    Pass,
    /// It did not: [`Check::detail`] says what happened.
    Fail,
    /// Not run: [`Check::detail`] says why, and which flag runs it.
    Skip,
}

/// One live check: a short name (`capture`, `injected input`, `takeover`, ...), how it came out
/// and one line on what was measured or why it failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub verdict: Verdict,
    pub detail: String,
}

impl Check {
    /// A check that passed.
    #[must_use]
    pub fn pass(name: &str, detail: impl Into<String>) -> Check {
        Check { name: name.to_owned(), verdict: Verdict::Pass, detail: detail.into() }
    }

    /// A check that failed.
    #[must_use]
    pub fn fail(name: &str, detail: impl Into<String>) -> Check {
        Check { name: name.to_owned(), verdict: Verdict::Fail, detail: detail.into() }
    }

    /// A check not run.
    #[must_use]
    pub fn skip(name: &str, detail: impl Into<String>) -> Check {
        Check { name: name.to_owned(), verdict: Verdict::Skip, detail: detail.into() }
    }
}

impl fmt::Display for Check {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mark = match self.verdict {
            Verdict::Pass => "✓",
            Verdict::Fail => "✗",
            Verdict::Skip => "·",
        };
        write!(f, "{mark} {:<16} {}", self.name, self.detail)
    }
}

/// The median and the 95th percentile of `samples` (sorted in place), or `None` when empty.
#[must_use]
pub fn median_p95(samples: &mut [Duration]) -> Option<(Duration, Duration)> {
    if samples.is_empty() {
        return None;
    }
    samples.sort_unstable();
    let at = |q: usize| samples.get((samples.len() - 1) * q / 100).copied().unwrap_or_default();
    Some((at(50), at(95)))
}

/// `d` in milliseconds with one decimal: `8.2 ms`.
#[must_use]
pub fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_check_prints_its_mark_name_and_detail() {
        assert_eq!(Check::pass("capture", "30 pictures").to_string(), "✓ capture          30 pictures");
        assert_eq!(Check::skip("takeover", "--takeover runs it").to_string(), "· takeover         --takeover runs it");
        assert!(Check::fail("windows", "none").to_string().starts_with("✗ windows "));
    }

    #[test]
    fn median_and_p95_of_samples() {
        let mut none: Vec<Duration> = Vec::new();
        assert_eq!(median_p95(&mut none), None);
        let mut v: Vec<Duration> = (1..=100).rev().map(Duration::from_millis).collect();
        assert_eq!(median_p95(&mut v), Some((Duration::from_millis(50), Duration::from_millis(95))));
        assert_eq!(ms(Duration::from_micros(8_249)), "8.2 ms");
    }

    #[test]
    fn takeover_sends_input_too() {
        assert!(!Options::default().sends_input());
        assert!(Options { takeover: true, ..Options::default() }.sends_input());
    }
}
