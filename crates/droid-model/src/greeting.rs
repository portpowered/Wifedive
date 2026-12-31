//! Sees to it that the agent says it is an automated assistant, in the first thing it says.

/// The words that have to be in it, as [`Greeting::said`] keeps them.
const WORDS: &str = "automatedassistant";
/// Asked for when the greeting is missing or lacks the words.
const FALLBACK: &str = "Hello, I am an automated assistant.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    First,
    /// It was asked to say it again.
    Second,
    Done,
}

/// What to do now that the model has finished saying something.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    Fine,
    /// Tell the model this.
    Ask(String),
    /// It was asked, and still didn't say it.
    Refuse,
}

pub(super) struct Greeting {
    text: String,
    stage: Stage,
    spoke: bool,
    /// What it has said, without case, punctuation and white space.
    heard: String,
}

fn bare(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase)
}

/// Accept the default greeting or a plain first-person introduction.
/// A quoted fragment or a denial is insufficient for a device visit.
pub(super) fn identifies_assistant(text: &str) -> bool {
    let normalized = text.chars().take(160).collect::<String>().to_ascii_lowercase().replace(['\'', '’'], "");
    let mut words = normalized.split(|c: char| !c.is_alphanumeric()).filter(|s| !s.is_empty()).peekable();
    if matches!(words.peek().copied(), Some("hi" | "hey" | "hello")) {
        words.next();
    }
    let introduction = match words.next() {
        Some("i") => words.next() == Some("am"),
        Some("im") => true,
        Some("this") => words.next() == Some("is"),
        _ => false,
    };
    introduction && matches!(words.next(), Some("an" | "your")) && words.next() == Some("automated") && words.next() == Some("assistant")
}

impl Greeting {
    pub(super) fn new(greeting: Option<String>) -> Greeting {
        let text = match greeting.as_deref().map(str::trim).filter(|g| !g.is_empty()) {
            None => FALLBACK.to_owned(),
            Some(own) if bare(own).collect::<String>().contains(WORDS) => own.to_owned(),
            Some(own) => format!("{FALLBACK} {own}"),
        };
        Greeting { text, stage: Stage::First, spoke: false, heard: String::new() }
    }

    // Keep a direct identification first even if a custom greeting only
    // mentions the required words in another context.
    pub(super) fn for_visit(own: Option<String>) -> Self {
        let mut greeting = Self::new(own);
        if !identifies_assistant(&greeting.text) {
            greeting.text = format!("{FALLBACK} {}", greeting.text);
        }
        greeting
    }

    /// Whether what the model is saying is the greeting, as far as it has got: its words come before its voice.
    pub(super) fn begun(&self) -> bool {
        self.stage == Stage::Done || self.heard.chars().count() > 1 && bare(&self.text).collect::<String>().starts_with(&self.heard)
    }

    pub(super) fn disclosed(&self) -> bool {
        self.stage == Stage::Done
    }

    /// The model's voice was heard.
    pub(super) fn spoke(&mut self) {
        self.spoke = true;
    }

    pub(super) fn prompt(&self) -> String {
        format!("Say this now, word for word, and nothing else: {}", self.text)
    }

    /// Some of what the model says, in words.
    pub(super) fn said(&mut self, words: &str) {
        // Words come after the voice: once it was asked again, these may be the last ones of what it said before.
        self.spoke |= self.stage == Stage::First;
        if self.stage == Stage::Done {
            return;
        }
        self.heard.extend(bare(words));
        if self.heard.contains(WORDS) {
            self.stage = Stage::Done;
            self.heard = String::new();
        }
    }

    /// The model has finished saying something, if it had said anything.
    pub(super) fn finished(&mut self) -> Verdict {
        if !self.spoke || self.stage == Stage::Done {
            return Verdict::Fine;
        }
        if self.stage == Stage::Second {
            self.stage = Stage::Done;
            return Verdict::Refuse;
        }
        self.stage = Stage::Second;
        self.spoke = false;
        self.heard.clear();
        Verdict::Ask(self.prompt())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_are_found_however_they_are_written_and_split() {
        let mut greeting = Greeting::new(None);
        for piece in ["Hi! I'm an AUTO", "MATED, ", "\nassis", "tant."] {
            greeting.said(piece);
        }
        assert_eq!(greeting.finished(), Verdict::Fine);
        greeting.said("Anything else.");
        assert_eq!(greeting.finished(), Verdict::Fine, "judged once");
    }

    #[test]
    fn the_greeting_is_known_from_its_first_words() {
        let mut greeting = Greeting::new(Some("Hello! I'm the automated assistant.".into()));
        assert!(!greeting.begun(), "nothing was said");
        greeting.said("Hello,");
        assert!(greeting.begun());
        let mut other = Greeting::new(None);
        other.said("Nobody is waiting.");
        assert!(!other.begun());
        other.said(" I'm an automated assistant.");
        assert!(other.begun(), "it said what it is, in other words");
    }

    #[test]
    fn device_disclosure_needs_a_positive_introduction() {
        for words in [FALLBACK, "Hi, I'm an automated assistant. How can I help?", "I’m your automated assistant."] {
            assert!(identifies_assistant(words));
        }
        for words in ["I am not an automated assistant.", "Ask the automated assistant.", "I am an automated assistantship."] {
            assert!(!identifies_assistant(words));
            let greeting = Greeting::for_visit(Some(words.into()));
            assert!(greeting.prompt().contains(FALLBACK));
        }
    }

    #[test]
    fn a_model_without_the_words_is_asked_once_and_then_refused() {
        let own = "Good day, this is the automated assistant of number 7.";
        let mut greeting = Greeting::new(Some(own.into()));
        assert_eq!(greeting.finished(), Verdict::Fine, "it hasn't spoken");
        greeting.said("I'm automated.");
        let Verdict::Ask(ask) = greeting.finished() else { panic!("not asked") };
        assert!(ask.ends_with(own), "{ask}");
        assert_eq!(greeting.finished(), Verdict::Fine, "it hasn't answered yet");
        greeting.said(" Assistant here"); // the end of what it said before, and not joined to it
        assert_eq!(greeting.finished(), Verdict::Fine, "it still hasn't answered");
        greeting.spoke();
        assert_eq!(greeting.finished(), Verdict::Refuse);
        assert_eq!(greeting.finished(), Verdict::Fine, "refused once");
    }

    #[test]
    fn a_greeting_without_the_words_gets_them() {
        for poor in [None, Some(String::new()), Some("Welcome to number 7.".to_owned())] {
            let mut greeting = Greeting::new(poor);
            greeting.spoke();
            let Verdict::Ask(ask) = greeting.finished() else { panic!("not asked") };
            assert!(bare(&ask).collect::<String>().contains(WORDS), "{ask}");
        }
    }
}
