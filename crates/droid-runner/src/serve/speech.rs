//! The droid's speech: what the model writes on the picture is said aloud on the device's speaker.
//!
//! [`Speech::writer`] takes the text and returns at once. One thread turns it into sound with a
//! [`Voice`], a sentence at a time, and says each when the one before it is through, over music and other
//! sounds where the speaker mixes them, and after them where it takes whole sounds only. While the device is
//! held (a person has taken over, the run is ending) nothing is said: what waits is thrown away,
//! and so is what is written meanwhile. A sentence that has started plays to its end, because a
//! speaker cannot be told to stop.
//!
//! While SING is on and a melody plays, a text is sung instead: each word is made by itself, and the MIDI tab
//! ([`droid_apps::midi`]) puts them on its notes. A song does end when it is stopped.
//!
//! Speech is never worth a run: when it begins to fail that is noted, and the droid goes on. The next
//! text is tried all the same.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use droid_devices::RobotError;
use droid_model::Writes;
use droid_sound::Voices as _;
use droid_sound::sing::Word;

use super::device::DeviceSlot;
use super::folder::EventKind;
use super::journal::Journal;
use super::time::RunTime;
use crate::app::App;

/// The most texts that wait while another is said. Past that the oldest is dropped.
const WAITING_MAX: usize = 3;
/// A text that has not started this long after it was written is no longer worth saying. Nor is the
/// rest of one whose next sentence waited this long for the speaker.
const STALE: Duration = Duration::from_secs(30);
/// The most characters of one text that are said: about 20 seconds.
const TEXT_MAX: usize = 300;
/// A sentence longer than this is cut between two words, so that a hold is noticed soon enough.
const SENTENCE_MAX: usize = 150;
/// How often a speaker that is still busy with the sentence before, or with a whole sound, is asked again.
const BUSY_POLL: Duration = Duration::from_millis(50);
/// How long the panel shows why a text was not said.
const TROUBLE_SHOWN: Duration = Duration::from_secs(10);
/// How what was said begins in the log of events.
pub const SAID: &str = "Said aloud: ";
/// How long closing waits for the thread.
const CLOSE_WAIT: Duration = Duration::from_secs(1);

/// Turns text into sound.
pub trait Voice: Send + Sync {
    /// `text` as 48 kHz mono samples. Blocks; gives up soon after `stopped` says so.
    ///
    /// # Errors
    /// Why there is no sound, in words for the run's log of events. Never the text itself.
    fn say(&self, text: &str, stopped: &dyn Fn() -> bool) -> Result<Vec<i16>, String>;
}

struct Text {
    sentences: Vec<String>,
    written: Duration,
}

#[derive(Default)]
struct State {
    waiting: VecDeque<Text>,
    /// Rises with every hush: what was begun before the last one is not finished.
    hushed: u64,
    /// A text has been taken from `waiting` and is being said.
    saying: bool,
    /// When the last sentence sent to the speaker is through.
    sounds_until: Duration,
    /// When a text could not be said the last time, and why.
    failed: Option<(Duration, String)>,
    closed: bool,
}

struct Shared {
    state: Mutex<State>,
    news: Condvar,
    slot: Arc<DeviceSlot>,
    app: Arc<App>,
    voice: Arc<dyn Voice>,
    journal: Journal,
    time: RunTime,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn hush(&self) {
        let mut state = self.state();
        state.hushed += 1;
        state.waiting.clear();
    }

    /// Whether what was begun at `since` (a count of hushes) is not to go on.
    fn stopped(&self, since: u64) -> bool {
        let state = self.state();
        state.closed || state.hushed != since
    }

    fn write(&self, text: &str) {
        let sentences = sentences(text);
        if sentences.is_empty() {
            return;
        }
        // With the state locked: a hold that comes on after this look is followed by a hush.
        let mut state = self.state();
        if state.closed || self.slot.held().is_some() {
            return;
        }
        if state.waiting.len() >= WAITING_MAX {
            state.waiting.pop_front();
            tracing::info!("the droid writes faster than it can speak: a text was not said");
        }
        state.waiting.push_back(Text { sentences, written: self.time.now() });
        self.news.notify_all();
    }

    /// The next text and the count of hushes it belongs to; `None` once closed.
    fn next(&self) -> Option<(Text, u64)> {
        let mut state = self.state();
        state.saying = false;
        loop {
            if state.closed {
                return None;
            }
            if let Some(text) = state.waiting.pop_front() {
                if self.time.now().saturating_sub(text.written) < STALE {
                    state.saying = true;
                    return Some((text, state.hushed));
                }
                tracing::info!("a text waited too long and was not said");
                continue;
            }
            state = self.news.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Plays `sound` once the speaker is free. `Ok(false)` when it was stopped, or `until` came, before
    /// that.
    fn play(&self, sound: &[i16], since: u64, until: Duration) -> Result<bool, RobotError> {
        loop {
            if self.stopped(since) {
                return Ok(false);
            }
            if self.time.now() >= until {
                tracing::info!("the speaker was busy for too long: a text was not said");
                return Ok(false);
            }
            match self.slot.say(sound) {
                Ok(through) => {
                    self.state().sounds_until = self.time.now() + through;
                    return Ok(true);
                }
                Err(RobotError::SoundBusy) => self.time.sleep(BUSY_POLL),
                Err(_) if self.slot.held().is_some() => return Ok(false),
                Err(e) => return Err(e),
            }
        }
    }

    /// Says `text`; whether any of it was said. An error is why it could not, in words for the log of
    /// events.
    fn say(&self, text: &Text, since: u64) -> Result<bool, String> {
        let mut said = String::new();
        let mut failure = None;
        for sentence in &text.sentences {
            let stopped = || self.stopped(since);
            let result = self.voice.say(sentence, &stopped).and_then(|sound| {
                let from = if said.is_empty() { text.written } else { self.time.now() };
                // What a voice returns once stopped is thrown away in `play`.
                self.play(&sound, since, from + STALE).map_err(|e| e.to_string())
            });
            match result {
                Ok(true) => {
                    if !said.is_empty() {
                        said.push(' ');
                    }
                    said.push_str(sentence);
                }
                Ok(false) => break,
                Err(_) if stopped() => break,
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }
        self.note(&said);
        failure.map_or(Ok(!said.is_empty()), Err)
    }

    fn note(&self, said: &str) {
        if !said.is_empty() {
            self.journal.note(EventKind::AgentMessage, format!("{SAID}{said}"), None);
        }
    }

    /// Sings `words` to their end, which the MIDI tab has begun with; as for [`Shared::say`]. A line that a word is
    /// missing of is not sung.
    fn sing(&self, words: &[String], since: u64) -> Result<bool, String> {
        let stopped = || self.stopped(since) || !self.app.singing();
        let made: Result<Vec<Word>, String> =
            words.iter().map(|word| self.voice.say(word, &stopped).map(|sound| Word::new(&sound))).collect();
        let failure = match made {
            Ok(made) => {
                // A sentence that is still said comes first.
                while self.time.now() < self.state().sounds_until && !stopped() {
                    self.time.sleep(BUSY_POLL);
                }
                self.app.sing(made);
                while !stopped() {
                    self.time.sleep(BUSY_POLL);
                }
                None
            }
            Err(why) => (!stopped()).then_some(why),
        };
        let sung = self.app.end_song();
        self.note(&words[..sung].join(" "));
        failure.map_or(Ok(sung > 0), Err)
    }

    fn run(&self) {
        let mut failing = false;
        while let Some((text, since)) = self.next() {
            let said = match words(&text.sentences) {
                Some(words) if self.app.begin_song() => self.sing(&words, since),
                _ => self.say(&text, since),
            };
            let why = match said {
                Ok(said) => {
                    // One that was dropped or hushed does not tell whether speech works again.
                    failing &= !said;
                    continue;
                }
                Err(why) => why,
            };
            tracing::warn!(why, "a text could not be said");
            if !failing {
                self.journal.note(EventKind::Error, format!("The droid could not speak: {why}"), None);
            }
            failing = true;
            self.state().failed = Some((self.time.now(), why));
        }
    }
}

/// A run's speech, on a thread of its own until it is dropped.
pub struct Speech {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Speech {
    /// Speech through `slot`'s speaker, sung when `app` says so.
    ///
    /// # Errors
    /// The thread could not be started.
    pub fn start(voice: Arc<dyn Voice>, slot: Arc<DeviceSlot>, app: Arc<App>, journal: Journal, time: RunTime) -> std::io::Result<Speech> {
        let shared = Arc::new(Shared { state: Mutex::default(), news: Condvar::new(), slot, app, voice, journal, time });
        let thread = {
            let shared = Arc::clone(&shared);
            std::thread::Builder::new().name("droid-speech".into()).spawn(move || shared.run())?
        };
        Ok(Speech { shared, thread: Some(thread) })
    }

    /// Takes what a model writes.
    pub fn writer(&self) -> Writes {
        let shared = Arc::clone(&self.shared);
        Box::new(move |text| shared.write(text))
    }

    /// Whether everything that was written has been said to its end, or thrown away.
    #[must_use]
    pub fn quiet(&self) -> bool {
        let state = self.shared.state();
        state.waiting.is_empty() && !state.saying && self.shared.time.now() >= state.sounds_until
    }

    /// Why a text was not said a moment ago, for the panel.
    #[must_use]
    pub fn trouble(&self) -> Option<String> {
        let (at, why) = self.shared.state().failed.clone()?;
        (self.shared.time.now().saturating_sub(at) < TROUBLE_SHOWN).then(|| format!("Not said: {why}"))
    }

    /// Throws away what is not playing yet.
    pub fn hush(&self) {
        self.shared.hush();
    }
}

impl Drop for Speech {
    fn drop(&mut self) {
        {
            let mut state = self.shared.state();
            state.closed = true;
            state.waiting.clear();
        }
        self.shared.news.notify_all();
        let Some(thread) = self.thread.take() else { return };
        // A device can take long to answer: the thread ends by itself after that.
        let deadline = Instant::now() + CLOSE_WAIT;
        while !thread.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1)); // a poll interval inside a deadline loop
        }
    }
}

/// `text` as sentences to say, without what cannot be said; empty when nothing is left.
fn sentences(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut sentence = String::new();
    let mut end = |sentence: &mut String| {
        let words = sentence.split_whitespace().collect::<Vec<_>>().join(" ");
        sentence.clear();
        if words.chars().any(char::is_alphanumeric) {
            found.push(words);
        }
    };
    let short = shorten(text, TEXT_MAX);
    let mut chars = short.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' => end(&mut sentence),
            '.' | '!' | '?' => {
                sentence.push(c);
                // Not in "3.5", nor between the marks of "?!".
                if chars.peek().is_none_or(|next| next.is_whitespace()) {
                    end(&mut sentence);
                }
            }
            c if c.is_whitespace() => {
                if sentence.chars().count() >= SENTENCE_MAX {
                    end(&mut sentence);
                } else {
                    sentence.push(' ');
                }
            }
            c if c.is_alphanumeric() || ",;:'’\"()-–—%&+/°$€£@#".contains(c) => sentence.push(c),
            // Emoji, control characters and the like.
            _ => sentence.push(' '),
        }
    }
    end(&mut sentence);
    found
}

/// The words to sing `sentences` with. A dash or three dots part two words as a space does: the voice pauses there, and
/// what comes after a pause is not sung. `None` for a script without spaces, such as Chinese, whose words are not
/// told apart here.
fn words(sentences: &[String]) -> Option<Vec<String>> {
    let unspaced = |c| matches!(c, '\u{e00}'..='\u{eff}' | '\u{1000}'..='\u{109f}' | '\u{1780}'..='\u{17ff}' | '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}');
    let text = sentences.join(" ").replace("--", " ").replace("...", " ");
    let words = text.split([' ', '–', '—']).filter(|word| word.chars().any(char::is_alphanumeric));
    (!text.contains(unspaced)).then(|| words.map(str::to_owned).collect())
}

/// `text` up to `max` characters, cut between two words where there are any.
fn shorten(text: &str, max: usize) -> &str {
    let Some((cut, next)) = text.char_indices().nth(max) else { return text };
    let head = &text[..cut];
    if next.is_whitespace() {
        return head;
    }
    head.rfind(char::is_whitespace).map_or(head, |space| &head[..space])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_said_a_sentence_at_a_time() {
        assert_eq!(
            sentences("Hi! I'm in the kitchen.  It is 3.5 m wide\nReally?!"),
            ["Hi!", "I'm in the kitchen.", "It is 3.5 m wide", "Really?!"]
        );
        assert_eq!(sentences("Größe 5°, déjà vu"), ["Größe 5°, déjà vu"]);
    }

    #[test]
    fn what_cannot_be_said_is_left_out() {
        assert_eq!(sentences("Hello 👋 there\u{7}!"), ["Hello there !"]);
        for nothing in ["", "  \n ", "👋", "...", "→ ?!"] {
            assert_eq!(sentences(nothing), [""; 0], "{nothing:?}");
        }
    }

    #[test]
    fn a_text_is_sung_a_word_at_a_time_also_between_dashes() {
        let sung = |text| words(&sentences(text)).map(|words| words.join("|"));
        assert_eq!(sung("Me—now, wait – what?\nLove--it's").unwrap(), "Me|now,|wait|what?|Love|it's");
        assert_eq!(sung("Well... so-so. Wait...what, in 1990–95 - or").unwrap(), "Well|so-so.|Wait|what,|in|1990|95|or");
        assert_eq!(sung("Größe déjà 노래 해요").unwrap(), "Größe|déjà|노래|해요");
        for unspaced in ["你好，我在厨房里", "わたしは ここ", "สวัสดีครับ"] {
            assert_eq!(sung(unspaced), None, "{unspaced}");
        }
    }

    #[test]
    fn a_long_text_is_cut_between_words() {
        let long = "word ".repeat(100);
        let said = sentences(&long);
        assert_eq!(said.join(" ").split(' ').count(), 60);
        assert!(said.iter().all(|s| s.len() <= SENTENCE_MAX + 5), "{said:?}");
        assert_eq!(sentences(&"é".repeat(400)), ["é".repeat(300)]);
    }
}
