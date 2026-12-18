//! Wire Task 23's acceptance, scorable offline (`marketplace.rs`): the Notepad's lines parsed as
//! listings, the early stop's line count, the text the model typed into the test's Notepad (from
//! the trace), and the command mix.
//!
//! A **listing line** is `title | price | location | link`: four fields split at `|` (from the
//! right, so a title may hold one), each non-empty once trimmed; a leading list marker (`1.`,
//! `2)`, `-`, `*`, `•`) is dropped. The price must hold a digit or say "free". The link must be a
//! Facebook Marketplace item: `facebook.com/marketplace/item/<digits>`, with or without
//! `https://`, `www.`, `m.` or `web.`, then nothing, `/`, `?` or `#` (punctuation after the link,
//! such as `.`, `,`, `;`, `)` or `>`, is dropped first). Two lines with the same item
//! number are one listing (the first counts), whatever their query strings.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::barge::{Sample, answered, typed_text};

/// Listings the run must find, and the Notepad lines at which it stops early.
pub const MIN_LISTINGS: usize = 10;

/// One listing, as parsed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listing {
    pub title: String,
    pub price: String,
    pub location: String,
    pub link: String,
    /// The item number in the link: what makes two lines the same listing.
    pub item: String,
}

impl Listing {
    /// The line as it is printed.
    pub fn line(&self) -> String {
        format!("{} | {} | {} | {}", self.title, self.price, self.location, self.link)
    }
}

/// The item number of a Marketplace item link, or `None`.
pub fn item_id(link: &str) -> Option<String> {
    let l = link.trim().trim_end_matches(['.', ',', ';', ':', ')', ']', '>', '!', '"', '\'']).to_ascii_lowercase();
    let l = l.strip_prefix("https://").or_else(|| l.strip_prefix("http://")).unwrap_or(&l);
    let l = ["www.", "m.", "web."].iter().find_map(|p| l.strip_prefix(p)).unwrap_or(l);
    let rest = l.strip_prefix("facebook.com/marketplace/item/")?;
    let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    let (digits, after) = rest.split_at(end);
    let ends_well = after.is_empty() || after.starts_with(['/', '?', '#']);
    (!digits.is_empty() && ends_well).then(|| digits.to_owned())
}

/// The line without a leading list marker.
fn unmarked(line: &str) -> &str {
    let t = line.trim();
    let digits = t.find(|c: char| !c.is_ascii_digit()).unwrap_or(0);
    if digits > 0
        && let Some(rest) = t[digits..].strip_prefix(['.', ')'])
        && rest.starts_with(char::is_whitespace)
    {
        return rest.trim_start();
    }
    t.strip_prefix(['-', '*', '•']).filter(|r| r.starts_with(char::is_whitespace)).map_or(t, str::trim_start)
}

/// One Notepad line as a listing, or why it is not one.
pub fn parse_line(line: &str) -> Result<Listing, &'static str> {
    let fields: Vec<&str> = unmarked(line).rsplitn(4, '|').map(str::trim).collect();
    let [link, location, price, title] = fields[..] else {
        return Err("not four fields: title | price | location | link");
    };
    if [title, price, location, link].iter().any(|f| f.is_empty()) {
        return Err("an empty field");
    }
    if !price.contains(|c: char| c.is_ascii_digit()) && !price.to_lowercase().contains("free") {
        return Err("the price has no number");
    }
    let item = item_id(link).ok_or("the link is not a facebook.com/marketplace/item URL")?;
    Ok(Listing { title: title.to_owned(), price: price.to_owned(), location: location.to_owned(), link: link.to_owned(), item })
}

/// The Notepad's text scored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Score {
    /// Non-empty lines.
    pub lines: usize,
    /// Distinct listings, in the order they first appear.
    pub listings: Vec<Listing>,
    /// Lines that repeat a listing already counted.
    pub duplicates: usize,
    /// Lines (numbered from 1) that are not listings, and why.
    pub rejected: Vec<(usize, &'static str)>,
}

impl Score {
    pub fn passed(&self) -> bool {
        self.listings.len() >= MIN_LISTINGS
    }
}

/// Scores the Notepad's text (a leading byte-order mark is ignored).
pub fn score(text: &str) -> Score {
    let mut s = Score::default();
    let mut seen = BTreeSet::new();
    for (n, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        s.lines += 1;
        match parse_line(line) {
            Ok(l) if seen.contains(&l.item) => s.duplicates += 1,
            Ok(l) => {
                seen.insert(l.item.clone());
                s.listings.push(l);
            }
            Err(why) => s.rejected.push((n + 1, why)),
        }
    }
    s
}

/// Non-empty lines that a line break has ended (a line still being typed does not count).
pub fn complete_lines(text: &str) -> usize {
    let mut parts: Vec<&str> = text.split('\n').collect();
    parts.pop();
    parts.iter().filter(|p| !p.trim().is_empty()).count()
}

/// Distinct listings on the lines a line break has ended: the early stop's count.
pub fn complete_listings(text: &str) -> usize {
    let done = text.rfind('\n').map_or("", |i| &text[..i]);
    score(done).listings.len()
}

/// What the model typed into the test's Notepad, from the trace: the text of every typing command
/// that succeeded with that Notepad in front (`barge::Answered::is_a`), in order. Editing keys
/// (Backspace, a selection) are not replayed: the saved file is what is scored.
pub fn notepad_text(trace: &[Value], samples: &[Sample]) -> String {
    answered(trace, samples).iter().filter(|a| a.is_a()).filter_map(|a| typed_text(&a.command)).collect()
}

/// When (trace time) the first typing into the test's Notepad was answered.
pub fn first_notepad_ms(trace: &[Value], samples: &[Sample]) -> Option<f64> {
    answered(trace, samples).iter().find(|a| a.is_a()).map(|a| a.result_ms)
}

/// How many commands of each type the server made ready.
pub fn command_mix(trace: &[Value]) -> BTreeMap<String, usize> {
    let mut mix = BTreeMap::new();
    for l in trace.iter().filter(|l| l["signal"] == "client_in" && l["type"] == "computer.commands") {
        for u in l["data"]["updates"].as_array().into_iter().flatten().filter(|u| u["op"] == "ready") {
            *mix.entry(u["command"]["type"].as_str().unwrap_or("?").trim_start_matches("computer.").to_owned()).or_insert(0) += 1;
        }
    }
    mix
}

/// When (trace time) the first command was made ready at or after `from_ms`.
pub fn first_command_ms(trace: &[Value], from_ms: f64) -> Option<f64> {
    trace
        .iter()
        .filter(|l| l["signal"] == "client_in" && l["type"] == "computer.commands")
        .filter_map(|l| l["dt_ms"].as_f64())
        .find(|t| *t >= from_ms)
}
