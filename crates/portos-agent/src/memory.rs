//! The droid window's memory guard. The page (`assets/avatar.js`) reports
//! its JavaScript heap and element count every 30 seconds
//! (`memory:{"heap":…,"nodes":…,"call":…}` over the window's IPC), and on
//! Windows `portos-avatar` also reads its webview's largest process (the
//! page's renderer). This module decides what to do with those figures;
//! `portos-avatar` logs and acts, so the decisions are tested on every
//! platform.
//!
//! - Every ten minutes (and on the first report after a load) it logs the
//!   figures, so a log shows how the page's memory went over hours.
//! - Over a soft ceiling it warns and asks the page to drop what it can
//!   rebuild (it mounts its character again), once until the figures fall
//!   back under the ceiling.
//! - Over a hard ceiling it reloads the page, after the call when there is
//!   one: reloading ends the call.
//! - When reports stop for three minutes while the window shows (the
//!   page's renderer crashed or hangs: `WebView2`'s "Out of Memory" page) it
//!   logs the last figures and reloads the page, which brings the droid
//!   back.
//!
//! Ceilings are well above a healthy page: its renderer holds 250 to 450
//! MB with a character pack drawing; the one that ran out of memory had
//! reached about 1.3 GB.

use std::time::{Duration, Instant};

use serde::Deserialize;

const MIB: u64 = 1024 * 1024;

/// What the page reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Report {
    /// The JavaScript heap in use, in bytes (`performance.memory`); absent
    /// where the engine does not say (`WKWebView`).
    #[serde(default)]
    pub heap: Option<u64>,
    /// The page's elements.
    #[serde(default)]
    pub nodes: Option<u64>,
    /// Whether a voice call is up (or connecting).
    #[serde(default)]
    pub call: bool,
}

impl Report {
    /// The report in an IPC message (`memory:<json>`), if it is one.
    #[must_use]
    pub fn parse(message: &str) -> Option<Self> {
        serde_json::from_str(message.strip_prefix("memory:")?).ok()
    }
}

/// When the guard acts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub soft_heap: u64,
    pub hard_heap: u64,
    pub soft_renderer: u64,
    pub hard_renderer: u64,
    /// No report for this long while the window shows: the page is gone.
    pub silence: Duration,
    /// How often the figures are logged when nothing is wrong.
    pub log_every: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            soft_heap: 256 * MIB,
            hard_heap: 512 * MIB,
            soft_renderer: 768 * MIB,
            hard_renderer: 1024 * MIB,
            silence: Duration::from_secs(180),
            log_every: Duration::from_secs(600),
        }
    }
}

/// What `portos-avatar` should do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Write this line to the log.
    Log(String),
    /// Ask the page to drop what it can rebuild.
    Trim,
    /// Reload the page.
    Reload,
}

/// The guard's state: the last figures and what it already did about them.
#[derive(Debug)]
pub struct Guard {
    limits: Limits,
    /// The last report and when it came; none since the page (re)loaded.
    last: Option<(Instant, Report)>,
    /// The renderer's private bytes when last read.
    renderer: Option<u64>,
    logged: Option<Instant>,
    trimmed: bool,
    /// Over the hard ceiling during a call: reload when it ends.
    deferred: bool,
}

impl Guard {
    #[must_use]
    pub fn new(limits: Limits) -> Self {
        Self { limits, last: None, renderer: None, logged: None, trimmed: false, deferred: false }
    }

    /// The figures, for a log line.
    #[must_use]
    pub fn figures(&self) -> String {
        let mb = |b: Option<u64>| b.map_or_else(|| "?".to_owned(), |b| format!("{} MB", b / MIB));
        let report = self.last.map_or_else(Report::default, |(_, r)| r);
        let nodes = report.nodes.map_or_else(|| "?".to_owned(), |n| n.to_string());
        format!("heap {}, {} elements, renderer {}", mb(report.heap), nodes, mb(self.renderer))
    }

    /// A report from the page, and the webview's largest process now
    /// where it can be read.
    pub fn report(&mut self, now: Instant, report: Report, renderer: Option<u64>) -> Vec<Action> {
        if renderer.is_some() {
            self.renderer = renderer;
        }
        let first = self.last.is_none();
        self.last = Some((now, report));
        let mut actions = self.check(now);
        if first && !actions.iter().any(|a| matches!(a, Action::Log(_))) {
            self.logged = Some(now);
            actions.insert(0, Action::Log(format!("page memory: {}", self.figures())));
        }
        actions
    }

    /// A periodic check: `renderer` is the webview's largest process now,
    /// where it can be read; `showing` whether the window is on screen (a
    /// hidden page's timers are slowed, so its reports may lag).
    pub fn tick(&mut self, now: Instant, renderer: Option<u64>, showing: bool) -> Vec<Action> {
        if renderer.is_some() {
            self.renderer = renderer;
        }
        if let Some((at, _)) = self.last
            && showing
            && now.duration_since(at) >= self.limits.silence
        {
            let line = format!(
                "the page stopped reporting {} s ago (it crashed or hangs; last: {}); reloading it",
                now.duration_since(at).as_secs(),
                self.figures()
            );
            self.reloaded();
            return vec![Action::Log(line), Action::Reload];
        }
        if self.last.is_none() {
            return Vec::new();
        }
        self.check(now)
    }

    /// The page was reloaded: it starts over.
    pub fn reloaded(&mut self) {
        self.last = None;
        self.renderer = None;
        self.trimmed = false;
        self.deferred = false;
    }

    fn check(&mut self, now: Instant) -> Vec<Action> {
        let l = self.limits;
        let report = self.last.map_or_else(Report::default, |(_, r)| r);
        let heap = report.heap.unwrap_or(0);
        let renderer = self.renderer.unwrap_or(0);
        if heap >= l.hard_heap || renderer >= l.hard_renderer {
            if report.call {
                if self.deferred {
                    return Vec::new();
                }
                self.deferred = true;
                return vec![Action::Log(format!("page memory over its hard ceiling ({}); reloading after the call", self.figures()))];
            }
            let line = format!("page memory over its hard ceiling ({}); reloading the page", self.figures());
            self.reloaded();
            self.logged = Some(now);
            return vec![Action::Log(line), Action::Reload];
        }
        self.deferred = false;
        let mut actions = Vec::new();
        if heap >= l.soft_heap || renderer >= l.soft_renderer {
            if !self.trimmed {
                self.trimmed = true;
                self.logged = Some(now);
                actions.push(Action::Log(format!("page memory over its soft ceiling ({}); asking it to drop its caches", self.figures())));
                if !report.call {
                    actions.push(Action::Trim);
                }
            }
        } else {
            self.trimmed = false;
        }
        if self.logged.is_none_or(|at| now.duration_since(at) >= l.log_every) {
            self.logged = Some(now);
            actions.push(Action::Log(format!("page memory: {}", self.figures())));
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEC: Duration = Duration::from_secs(1);

    fn report(heap_mb: u64, call: bool) -> Report {
        Report { heap: Some(heap_mb * MIB), nodes: Some(120), call }
    }

    fn logs(actions: &[Action]) -> Vec<&str> {
        actions.iter().filter_map(|a| if let Action::Log(l) = a { Some(l.as_str()) } else { None }).collect()
    }

    #[test]
    fn parses_the_pages_message() {
        assert_eq!(
            Report::parse(r#"memory:{"heap":1048576,"nodes":12,"call":true}"#),
            Some(Report { heap: Some(MIB), nodes: Some(12), call: true })
        );
        assert_eq!(Report::parse(r#"memory:{"nodes":3}"#), Some(Report { heap: None, nodes: Some(3), call: false }));
        assert_eq!(Report::parse("drag"), None);
        assert_eq!(Report::parse("memory:nope"), None);
    }

    #[test]
    fn logs_the_first_report_then_every_ten_minutes() {
        let t = Instant::now();
        let mut g = Guard::new(Limits::default());
        let a = g.report(t, report(10, false), None);
        assert_eq!(logs(&a), ["page memory: heap 10 MB, 120 elements, renderer ?"]);
        assert_eq!(g.report(t + 30 * SEC, report(10, false), None), Vec::<Action>::new());
        let a = g.tick(t + 60 * SEC, Some(300 * MIB), true);
        assert_eq!(a, Vec::<Action>::new());
        assert_eq!(g.report(t + 590 * SEC, report(11, false), None), Vec::<Action>::new());
        let a = g.report(t + 600 * SEC, report(11, false), None);
        assert_eq!(logs(&a), ["page memory: heap 11 MB, 120 elements, renderer 300 MB"]);
    }

    #[test]
    fn soft_ceiling_trims_once_until_memory_falls() {
        let t = Instant::now();
        let mut g = Guard::new(Limits::default());
        g.report(t, report(10, false), None);
        let a = g.tick(t + SEC, Some(800 * MIB), true);
        assert_eq!(a.len(), 2, "{a:?}");
        assert!(logs(&a)[0].contains("soft ceiling"));
        assert_eq!(a[1], Action::Trim);
        assert_eq!(g.tick(t + 2 * SEC, Some(800 * MIB), true), Vec::<Action>::new());
        assert_eq!(g.tick(t + 3 * SEC, Some(400 * MIB), true), Vec::<Action>::new());
        assert!(g.report(t + 4 * SEC, report(300, false), None).contains(&Action::Trim));
    }

    #[test]
    fn soft_ceiling_during_a_call_warns_without_trimming() {
        let t = Instant::now();
        let mut g = Guard::new(Limits::default());
        let a = g.report(t, report(300, true), None);
        assert!(logs(&a).iter().any(|l| l.contains("soft ceiling")));
        assert!(!a.contains(&Action::Trim));
    }

    #[test]
    fn hard_ceiling_reloads_after_the_call() {
        let t = Instant::now();
        let mut g = Guard::new(Limits::default());
        g.report(t, report(10, true), None);
        let a = g.tick(t + SEC, Some(1100 * MIB), true);
        assert!(logs(&a)[0].contains("after the call"), "{a:?}");
        assert!(!a.contains(&Action::Reload));
        assert_eq!(g.tick(t + 2 * SEC, Some(1100 * MIB), true), Vec::<Action>::new());
        let a = g.report(t + 3 * SEC, report(10, false), None);
        assert!(logs(&a)[0].contains("reloading the page"), "{a:?}");
        assert!(a.contains(&Action::Reload));
        // It starts over: nothing until the reloaded page reports.
        assert_eq!(g.tick(t + 400 * SEC, None, true), Vec::<Action>::new());
    }

    #[test]
    fn hard_heap_ceiling_reloads() {
        let t = Instant::now();
        let mut g = Guard::new(Limits::default());
        assert!(g.report(t, report(600, false), None).contains(&Action::Reload));
    }

    #[test]
    fn silence_while_showing_reloads_with_the_last_figures() {
        let t = Instant::now();
        let mut g = Guard::new(Limits::default());
        g.report(t, report(42, false), None);
        assert_eq!(g.tick(t + 179 * SEC, Some(500 * MIB), true), Vec::<Action>::new());
        // Hidden or minimized, its timers slow down: no verdict.
        assert!(g.tick(t + 400 * SEC, None, false).iter().all(|a| *a != Action::Reload));
        let a = g.tick(t + 401 * SEC, None, true);
        assert_eq!(a.last(), Some(&Action::Reload));
        let line = logs(&a)[0];
        assert!(line.contains("stopped reporting 401 s ago") && line.contains("heap 42 MB") && line.contains("renderer 500 MB"), "{line}");
        assert_eq!(g.tick(t + 900 * SEC, None, true), Vec::<Action>::new(), "it waits for the reloaded page");
    }

    #[test]
    fn no_verdict_before_the_first_report() {
        let t = Instant::now();
        let mut g = Guard::new(Limits::default());
        assert_eq!(g.tick(t + 3600 * SEC, Some(2000 * MIB), true), Vec::<Action>::new());
    }
}
