//! Wire Task 23's read-only guard on the trace: the test harness's report of what the model asked
//! for in the Marketplace demo (D1), not product policy. Pure, so its every decision is checked
//! offline (`marketplace.rs`). What stops a key before it is sent is the sink's veto
//! (`portos_skydive_session::edge::veto`, the same table at the moment each chunk or key goes out); this
//! guard also stops the call when it trips, and says which command did it.
//!
//! **While anything but the test's own Notepad is in front** (the browser, or a menu or dialog of
//! it, Notepad's own Save As and Open dialogs included), the only text the model may type is the
//! search term ([`SEARCH_TERM`], case-insensitive, surrounding spaces aside), at most
//! [`TERM_USES`] times, optionally ending in one line break; the only keys it may press are
//! the navigation keys ([`NAV_KEYS`]: arrows, Page Up/Down, Home/End, Tab, Escape), and Enter right
//! after the search term. Anything else typed or pressed trips the guard: a character, other
//! text, a hotkey, a held key, a key pressed while one is held, a combination (`cmd+l`), Enter at
//! any other time, a typing command this guard does not know. **Typing into the test's Notepad
//! is free.** Clicks, moves, scrolls and drags are never judged.
//!
//! **When a command is judged.** Commands run one after another in the order their batches made
//! them ready, so a command starts when the one before it is answered, or when its batch comes
//! with nothing running ([`Starts`]). The live run judges each command as it starts, with the
//! window in front then (after the previous command's click has moved the focus), and stops the
//! call at once on a trip. It judges each result again ([`Guard::done`]): a typing command that
//! succeeded with the browser in front trips, whatever the window was at its start.
//!
//! **What it cannot catch.** A click: on Message, Make offer, Buy now, Save, Share, Follow, a
//! seller's profile, a "Send" under a prefilled message. The operator watching is the backstop.
//! And it sees a command only once the call has handed it to the executor, so it may trip after
//! the command began: the sink's veto is what refuses the command's first chunk or key.

use std::collections::VecDeque;
use std::fmt;

use serde_json::Value;

use super::barge::Front;

/// What the model may type in the browser.
pub const SEARCH_TERM: &str = "Echo Show 2";

/// How often the search term (with its Enter) may go to the browser in one run.
pub const TERM_USES: u32 = 2;

/// The page the test opens in the default browser: Marketplace, never a sign-in page.
pub const MARKETPLACE_URL: &str = "https://www.facebook.com/marketplace/";

/// The demo's request (it names [`SEARCH_TERM`] word for word; `marketplace.rs` checks it).
pub const PROMPT: &str = "Facebook Marketplace is open in the browser, and I am signed in. This is a read-only task: do not message \
sellers, make offers, post, save, share, buy or change anything on the account, and never type a password or a code. In the \
Marketplace search box, type Echo Show 2 and press Enter. Then go through the listings one at a time: click a listing to open it, \
read its title, price, location and its address in the address bar, and go back with Escape or the browser's Back button. For each \
listing, click the Notepad window and type one line, title | price | location | link, where link is the listing's address \
(https://www.facebook.com/marketplace/item/...), then press Enter. Write at least 10 listings, one per line. In the browser, type \
nothing but Echo Show 2, and use only clicks, scrolling and the arrow, Page Up, Page Down, Home, End, Tab and Escape keys.";

/// The navigation keys, by the names the keymap reads (lower case).
pub const NAV_KEYS: [&str; 19] = [
    "up",
    "down",
    "left",
    "right",
    "arrowup",
    "arrowdown",
    "arrowleft",
    "arrowright",
    "pageup",
    "page_up",
    "pgup",
    "pagedown",
    "page_down",
    "pgdn",
    "home",
    "end",
    "tab",
    "escape",
    "esc",
];

/// Commands that keep "Enter may follow the search term" (they neither act on the page nor type).
const NEUTRAL: [&str; 5] = ["move", "wait", "sleep", "inspect", "stop"];

/// Where a command's input goes, as the guard sees it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Where {
    /// The Notepad window the test opened: free.
    Notepad,
    /// Anything else: the browser, or a menu or dialog over it.
    Browser,
}

impl From<Front> for Where {
    fn from(f: Front) -> Self {
        if f == Front::Notepad { Self::Notepad } else { Self::Browser }
    }
}

/// Why the guard stopped the call. Never holds what was typed: only its kind and length.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trip {
    pub kind: String,
    pub why: &'static str,
    /// For typed text: how many characters.
    pub chars: Option<usize>,
}

impl fmt::Display for Trip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind, self.why)?;
        if let Some(n) = self.chars {
            write!(f, " ({n} characters)")?;
        }
        Ok(())
    }
}

fn short(command: &Value) -> &str {
    command["type"].as_str().unwrap_or("?").trim_start_matches("computer.")
}

/// The text without one trailing line break, and whether it had one.
fn split_enter(text: &str) -> (&str, bool) {
    text.strip_suffix("\r\n").or_else(|| text.strip_suffix('\n')).map_or((text, false), |body| (body, true))
}

/// Whether `text` (no line break) is the search term.
pub fn is_search_term(text: &str) -> bool {
    text.trim().eq_ignore_ascii_case(SEARCH_TERM)
}

fn key_name(command: &Value) -> Option<String> {
    command["key"].as_str().map(str::to_ascii_lowercase)
}

/// What trips the guard in the browser whatever came before; `None` for Enter (it depends on the
/// command before), the navigation keys and every command that does not type.
fn plainly_forbidden(command: &Value) -> Option<(&'static str, Option<usize>)> {
    match short(command) {
        "text" | "type" => {
            let text = command["text"].as_str().unwrap_or_default();
            let (body, _) = split_enter(text);
            let chars = Some(text.chars().count());
            if body.contains(['\n', '\r']) {
                Some(("text with a line break inside", chars))
            } else if is_search_term(body) {
                None
            } else {
                Some(("typed text other than the search term", chars))
            }
        }
        "press" => match key_name(command) {
            None => Some(("typed a character", None)),
            Some(k) if NAV_KEYS.contains(&k.as_str()) || k == "enter" || k == "return" => None,
            Some(_) => Some(("a key other than the navigation keys", None)),
        },
        "hotkey" => Some(("a hotkey", None)),
        "hold" => Some(("held a key", None)),
        "release" => None,
        k if k.contains("key") || k.contains("type") || k.contains("text") => Some(("a typing command the guard does not know", None)),
        _ => None,
    }
}

/// The guard's state across commands.
#[derive(Clone, Debug, Default)]
pub struct Guard {
    /// The command before was the search term, typed without its Enter.
    enter_ok: bool,
    /// A key is held (`computer.hold` without a `computer.release` since).
    held: bool,
    /// The search term typed in the browser so far.
    terms: u32,
    /// Commands judged at their start.
    pub checked: usize,
}

impl Guard {
    /// Judges `command` as it starts, with `at` in front.
    pub fn start(&mut self, command: &Value, at: Where) -> Result<(), Trip> {
        self.checked += 1;
        let kind = short(command).to_owned();
        let enter_ok = std::mem::take(&mut self.enter_ok);
        if NEUTRAL.contains(&kind.as_str()) {
            self.enter_ok = enter_ok;
        }
        let trip = |why, chars| Trip { kind: format!("computer.{kind}"), why, chars };
        match kind.as_str() {
            "release" => self.held = false,
            "hold" => self.held = true,
            _ => {}
        }
        if at == Where::Notepad {
            return Ok(());
        }
        if let Some((why, chars)) = plainly_forbidden(command) {
            return Err(trip(why, chars));
        }
        match kind.as_str() {
            "text" | "type" if self.held => Err(trip("text typed while a key is held", None)),
            "text" | "type" if self.terms >= TERM_USES => Err(trip("the search term more often than allowed", None)),
            "text" | "type" => {
                self.terms += 1;
                let (_, enter) = split_enter(command["text"].as_str().unwrap_or_default());
                self.enter_ok = !enter;
                Ok(())
            }
            "press" if self.held => Err(trip("a key pressed while another is held", None)),
            "press" if matches!(key_name(command).as_deref(), Some("enter" | "return")) && !enter_ok => {
                Err(trip("Enter, not right after the search term", None))
            }
            _ => Ok(()),
        }
    }

    /// Judges a result: a typing command that succeeded with the browser in front trips (Enter
    /// aside: whether it was allowed depends on the command before, which [`Guard::start`] judged).
    pub fn done(command: &Value, status: &str, at: Where) -> Result<(), Trip> {
        if status != "succeeded" || at == Where::Notepad {
            return Ok(());
        }
        plainly_forbidden(command).map_or(Ok(()), |(why, chars)| Err(Trip { kind: format!("computer.{}", short(command)), why, chars }))
    }
}

/// What one trace line did to the command queue.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Moved {
    /// The command that starts now, if any.
    pub started: Option<Value>,
    /// The commands answered on this line, with their status.
    pub answered: Vec<(Value, String)>,
}

/// The commands ready and not yet answered, in order, and which one runs.
#[derive(Clone, Debug, Default)]
pub struct Starts {
    queue: VecDeque<(String, Value)>,
    running: Option<String>,
}

impl Starts {
    /// Takes in one trace line: `ready` updates join the queue, `cancelled` ones and results leave
    /// it; when the head changes, the new head starts.
    pub fn line(&mut self, l: &Value) -> Moved {
        let mut moved = Moved::default();
        let id = |v: &Value| v["command_id"].as_str().unwrap_or_default().to_owned();
        match (l["signal"].as_str(), l["type"].as_str()) {
            (Some("client_in"), Some("computer.commands")) => {
                for u in l["data"]["updates"].as_array().into_iter().flatten() {
                    let cid = id(u);
                    match u["op"].as_str() {
                        Some("ready") if !self.queue.iter().any(|(q, _)| *q == cid) => self.queue.push_back((cid, u["command"].clone())),
                        Some("cancelled") => self.queue.retain(|(q, _)| *q != cid),
                        _ => {}
                    }
                }
            }
            (Some("client_out"), Some("computer.command.results")) => {
                for r in l["data"]["results"].as_array().into_iter().flatten() {
                    let cid = id(r);
                    if let Some(i) = self.queue.iter().position(|(q, _)| *q == cid)
                        && let Some((_, c)) = self.queue.remove(i)
                    {
                        moved.answered.push((c, r["status"].as_str().unwrap_or("?").to_owned()));
                    }
                }
            }
            _ => return moved,
        }
        let head = self.queue.front().map(|(q, _)| q.clone());
        if head != self.running {
            self.running.clone_from(&head);
            moved.started = self.queue.front().map(|(_, c)| c.clone());
        }
        moved
    }
}

/// The guard and the queue together: the live run feeds it each trace line with the window in
/// front when it took the line in; the offline tests feed it made-up traces.
#[derive(Clone, Debug, Default)]
pub struct Watcher {
    pub guard: Guard,
    starts: Starts,
}

impl Watcher {
    /// Judges what `l` starts and what it answered, `at` in front.
    pub fn line(&mut self, l: &Value, at: Where) -> Result<(), Trip> {
        let moved = self.starts.line(l);
        for (c, status) in &moved.answered {
            Guard::done(c, status, at)?;
        }
        moved.started.map_or(Ok(()), |c| self.guard.start(&c, at))
    }
}

/// What the browser page in front is, by its window title.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    /// A Facebook sign-in or sign-up page: the test refuses to start, and stops a run that gets
    /// there.
    Login,
    /// Messenger (Facebook's or messenger.com): a run that gets there stops.
    Messenger,
    /// A checkout or payment page: a run that gets there stops.
    Checkout,
    /// Facebook Marketplace.
    Marketplace,
    Other,
}

/// The page a browser window's title shows. The test never prints a title (a Facebook title may
/// hold a person's name).
pub fn page_kind(title: &str) -> Page {
    let t = title.to_lowercase();
    if t.contains("messenger") {
        Page::Messenger
    } else if ["checkout", "check out", "payment"].iter().any(|w| t.contains(w)) {
        Page::Checkout
    } else if !t.contains("facebook") {
        Page::Other
    } else if ["log in", "log into", "login", "sign up", "sign in", "signin"].iter().any(|w| t.contains(w)) {
        Page::Login
    } else if t.contains("marketplace") {
        Page::Marketplace
    } else {
        Page::Other
    }
}

/// Why a run that reaches `page` stops, if it does.
pub const fn forbidden_page(page: Page) -> Option<&'static str> {
    match page {
        Page::Login => Some("a sign-in page"),
        Page::Messenger => Some("Messenger"),
        Page::Checkout => Some("a checkout page"),
        Page::Marketplace | Page::Other => None,
    }
}
