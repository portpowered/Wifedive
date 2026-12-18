//! W19. The input thread owns the query and its two deadlines. Only the edited
//! text goes to the overlay. No keystrokes are synthesized to perform a search.
use std::time::{Duration, Instant};

use crate::command::{Command, KeyRef};
use crate::edge::CoordEpoch;

// One wire arena of characters is more than a Windows caption or app name.
// Count excess edits so backspacing still works and a truncated prefix never launches.
const QUERY_CHARS: usize = 65_536;
const IDLE: Duration = Duration::from_secs(10);
const MISS: Duration = Duration::from_secs(1);
const NO_RESULTS: &str = "No results";
const ESCAPE: &[&str] = &["esc", "escape"];
const ENTER: &[&str] = &["return", "enter"];
const BACKSPACE: &[&str] = &["backspace", "delete"];

#[derive(Default)]
enum Spotlight {
    #[default]
    Idle,
    Query {
        text: String,
        since: Instant,
    },
}

pub type ShowBox = Box<dyn Fn(Option<&str>, CoordEpoch) + Send>;

#[derive(Default)]
pub(crate) struct Search {
    state: Spotlight,
    miss_until: Option<Instant>,
    chars: usize,
    display: Option<CoordEpoch>,
    pub show: Option<ShowBox>,
}

pub(crate) enum Action {
    Pass,
    Consumed,
    Resolve(String),
}

impl Search {
    pub fn begin(&mut self, epoch: CoordEpoch, initial: &str, now: Instant) {
        self.miss_until = None;
        self.display = Some(epoch);
        self.chars = initial.chars().count();
        let text: String = initial.chars().take(QUERY_CHARS).collect();
        self.paint(Some(&text));
        self.state = Spotlight::Query { text, since: now };
    }

    pub fn finish(&mut self, found: bool, now: Instant) {
        self.state = Spotlight::Idle;
        if found {
            self.cancel();
        } else {
            self.miss_until = Some(now + MISS);
            self.paint(Some(NO_RESULTS));
        }
    }

    fn paint(&self, text: Option<&str>) {
        if let (Some(show), Some(epoch)) = (&self.show, self.display) {
            show(text, epoch);
        }
    }

    pub fn querying(&self) -> bool {
        matches!(self.state, Spotlight::Query { .. })
    }

    pub fn end_batch(&mut self) {
        if self.querying() {
            self.cancel();
        }
    }

    pub fn cancel(&mut self) {
        self.paint(None);
        *self = Self { show: self.show.take(), ..Self::default() };
    }

    pub fn poll(&mut self, now: Instant) {
        if matches!(self.state, Spotlight::Query { since, .. } if now.duration_since(since) >= IDLE)
            || self.miss_until.is_some_and(|until| now >= until)
        {
            self.cancel();
        }
    }

    pub fn command(&mut self, cmd: &Command, epoch: CoordEpoch, now: Instant) -> Action {
        self.poll(now);
        let Spotlight::Query { text, since } = &mut self.state else { return Action::Pass };
        let mut append = |s: &str| {
            text.extend(s.chars().take(QUERY_CHARS.saturating_sub(self.chars)));
            self.chars = self.chars.saturating_add(s.chars().count());
        };
        match cmd {
            Command::Text(t) => append(t),
            Command::Press(KeyRef::Char(c)) if !c.is_control() => append(c.encode_utf8(&mut [0; char::MAX.len_utf8()])),
            Command::Press(KeyRef::Name(key)) => {
                let name = key.to_ascii_lowercase();
                match name.as_str() {
                    k if ESCAPE.contains(&k) => {
                        self.cancel();
                        return Action::Consumed;
                    }
                    k if ENTER.contains(&k) => {
                        let full = self.chars <= QUERY_CHARS;
                        return Action::Resolve(if full { std::mem::take(text) } else { String::new() });
                    }
                    k if BACKSPACE.contains(&k) => {
                        if self.chars <= QUERY_CHARS {
                            text.pop();
                        }
                        self.chars = self.chars.saturating_sub(1);
                    }
                    "space" => append(" "),
                    "plus" => append("+"),
                    "minus" => append("-"),
                    _ if key.chars().count() == 1 && !key.contains(char::is_control) => append(key),
                    _ => return Action::Consumed,
                }
            }
            Command::Press(_) => return Action::Consumed,
            _ => {
                self.cancel();
                return Action::Pass;
            }
        }
        *since = now;
        self.display = Some(epoch);
        if let Some(show) = &self.show {
            show(Some(text), epoch);
        }
        Action::Consumed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excess_edits_never_resolve_a_truncated_name() {
        let now = Instant::now();
        let epoch = CoordEpoch(0);
        let mut search = Search::default();
        let enter = Command::Press(KeyRef::Name("enter".into()));
        let excess = "あ".repeat(QUERY_CHARS + 1);
        search.begin(epoch, &excess, now);
        assert!(matches!(search.command(&enter, epoch, now), Action::Resolve(s) if s.is_empty()));
        search.begin(epoch, &excess, now);
        search.command(&Command::Press(KeyRef::Name("backspace".into())), epoch, now);
        assert!(matches!(search.command(&enter, epoch, now), Action::Resolve(s) if s.chars().count() == QUERY_CHARS));
    }

    #[test]
    fn edits_restart_ten_seconds_and_a_miss_lasts_one_second() {
        let mut search = Search::default();
        let epoch = CoordEpoch(1);
        let start = Instant::now();
        search.begin(epoch, "", start);
        let edit = start + Duration::from_secs(9);
        search.command(&Command::Text("a".into()), epoch, edit);
        let timeout = Duration::from_secs(10);
        search.poll(edit + timeout.saturating_sub(Duration::from_nanos(1)));
        assert!(matches!(search.state, Spotlight::Query { .. }));
        search.poll(edit + timeout);
        assert!(matches!(search.state, Spotlight::Idle) && search.display.is_none());
        search.begin(epoch, "", start);
        search.finish(false, start);
        search.poll(start + MISS.saturating_sub(Duration::from_nanos(1)));
        assert_eq!(search.display, Some(epoch));
        search.poll(start + MISS);
        assert!(search.display.is_none());
    }
}
