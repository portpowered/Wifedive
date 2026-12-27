//! The piano as a tab, with one tune that can be recorded, played again and saved as a macro.

use droid_sound::tune;

use super::{Instrument, Piano};
use crate::app::{App, Host, Input};
use crate::canvas::{Canvas, Hits, MUTED, Point, RED, Rect, under};
use crate::player::{BUSY, Player};

const KEYS: Rect = (8, 48, 648, 340);

#[derive(Default)]
pub struct PianoApp {
    piano: Piano,
    player: Player,
    /// The tune to be saved as a macro.
    tune: Option<String>,
    message: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Button {
    Key(usize),
    Record,
    Play,
    Save,
}

impl PianoApp {
    /// The tune that is to be saved as a macro, as a sound macro's text.
    pub fn take_tune(&mut self) -> Option<String> {
        self.tune.take()
    }

    pub fn say(&mut self, message: &str) {
        message.clone_into(&mut self.message);
    }

    fn paint(&self, canvas: &mut Canvas<'_>) -> Hits<Button> {
        canvas.text((8, 16), 2, MUTED, "Hold a key, or type A W S E D F T G Y H U J K");
        let mut hits: Hits<Button> = self.piano.draw(canvas, KEYS).into_iter().map(|(r, n)| (r, Button::Key(n))).collect();
        for (r, button) in [((8, 404, 116, 42), Button::Record), ((132, 404, 90, 42), Button::Play), ((230, 404, 186, 42), Button::Save)] {
            canvas.button(r, self.label(button), (self.piano.recording() && button == Button::Record).then_some(RED));
            hits.push((r, button));
        }
        canvas.text((430, 418), 2, MUTED, &format!("{} keys", self.piano.len()));
        canvas.text((8, 470), 2, MUTED, &self.message);
        hits
    }

    fn label(&self, button: Button) -> &'static str {
        match button {
            Button::Key(n) => tune::NOTES[n],
            Button::Record if self.piano.recording() => "Stop",
            Button::Record => "Record",
            Button::Play => "Play",
            Button::Save => "Save as macro",
        }
    }

    fn pointer_down(&mut self, p: Point, host: &Host) {
        let Some(button) = under(p, |canvas| self.paint(canvas)) else { return };
        self.message.clear();
        let mut out = Out { player: &mut self.player, host };
        match button {
            Button::Key(n) => {
                let played = self.piano.pointer_down(n, &mut out);
                self.tell(played);
            }
            Button::Record => {
                self.piano.release_all(&mut out);
                self.piano.record();
            }
            Button::Play | Button::Save => {
                self.piano.release_all(&mut out);
                let Some(tune) = self.piano.tune() else {
                    self.message = "Record some keys first".into();
                    return;
                };
                if button == Button::Save {
                    self.tune = Some(format!("{}{tune}", tune::TUNE));
                } else if let Err(why) = tune::render(&tune).and_then(|sound| out.play(sound, None)) {
                    self.message = why;
                }
            }
        }
    }

    /// Holds a key or strikes it once, or says why not.
    fn key(&mut self, n: usize, held: bool, host: &Host) {
        let played = self.piano.play(n, held, &mut Out { player: &mut self.player, host });
        self.tell(played);
    }

    fn tell(&mut self, played: Result<bool, String>) {
        match played {
            Ok(false) => {}
            Ok(true) => self.message = "The recording is full".into(),
            Err(why) => self.message = why,
        }
    }
}

impl App for PianoApp {
    fn guide(&self) -> &'static str {
        "Piano: press and hold a key, or type A W S E D F T G Y H U J K (C4 to C5); Record, Play and Save as macro."
    }

    fn draw(&self, canvas: &mut Canvas<'_>) -> Hits<String> {
        self.paint(canvas).into_iter().map(|(r, b)| (r, self.label(b).to_owned())).collect()
    }

    fn input(&mut self, input: Input<'_>, host: &Host) {
        match input {
            Input::Down(p) => self.pointer_down(p, host),
            Input::Up => self.piano.pointer_up(&mut Out { player: &mut self.player, host }),
            Input::Open | Input::Close | Input::Stop => {
                self.piano.release_all(&mut Out { player: &mut self.player, host });
                if input == Input::Open {
                    self.message.clear();
                } else if input == Input::Stop {
                    host.sound.hush();
                }
            }
            Input::Key(c, down) => {
                let Some(n) = super::key(c) else { return };
                if down {
                    self.message.clear();
                    self.key(n, true, host);
                } else {
                    self.piano.release(n, &mut Out { player: &mut self.player, host });
                }
            }
            Input::Text(text) => {
                self.message.clear();
                for n in text.chars().filter_map(super::key) {
                    self.key(n, false, host);
                }
            }
            Input::Drag(_) => {}
        }
    }

    fn tick(&mut self, host: &Host) {
        if host.sound.broke_off() {
            self.say("The speaker stopped taking sound");
        }
        if let Some(Err(why)) = self.player.answer() {
            self.message = why;
        }
    }
}

/// Where the piano sounds.
struct Out<'a> {
    player: &'a mut Player,
    host: &'a Host,
}

impl Out<'_> {
    fn play(&mut self, sound: Vec<i16>, key: Option<usize>) -> Result<(), String> {
        if self.host.sound.mixes() {
            return self.host.sound.press(sound, key).map_err(|_| BUSY.to_owned());
        }
        self.player.play(sound, self.host).unwrap_or(Ok(()))
    }
}

impl Instrument for Out<'_> {
    type Error = String;
    /// A speaker that only takes whole sounds gets a short note: it could not be ended.
    fn sound(&mut self, n: usize, held: bool) -> Result<(), String> {
        let held = held && self.host.sound.mixes();
        self.play(tune::saved_sound(&tune::note(n, held))?, held.then_some(n))
    }
    fn release(&mut self, n: usize) {
        self.host.sound.release(n);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use droid_devices::{RobotError, Speaker};

    use super::*;
    use crate::bench::Bench;
    use crate::look::Scale;

    fn piano() -> Bench<PianoApp> {
        Bench::new(Scale { width: 1024, height: 576 }, PianoApp::default())
    }

    /// Whether something sounded in the last 100 ms.
    fn sounds(b: &Bench<PianoApp>) -> bool {
        b.sound().iter().rev().take(4800).any(|s| *s != 0)
    }

    #[test]
    fn a_key_sounds_until_it_is_let_go_or_the_tab_is_left() {
        let mut b = piano();
        for end in [Input::Up, Input::Close, Input::Stop] {
            b.press("E4");
            b.run_ms(1000);
            assert!(sounds(&b));
            b.input(end);
            b.run_ms(400);
            assert!(!sounds(&b), "{end:?}");
        }
        b.input(Input::Key('A', true));
        b.run_ms(1000);
        assert!(sounds(&b));
        b.input(Input::Key('A', false));
        b.run_ms(400);
        assert!(!sounds(&b));
    }

    /// A speaker that takes whole sounds only, two of them, and answers when the test lets it.
    #[derive(Default)]
    struct Whole {
        played: Mutex<Vec<usize>>,
        slow: Mutex<()>,
    }
    impl Speaker for Whole {
        fn play(&self, pcm: &[i16]) -> Result<(), RobotError> {
            drop(self.slow.lock().unwrap());
            let mut played = self.played.lock().unwrap();
            if played.len() == 2 {
                return Err(RobotError::SoundBusy);
            }
            played.push(pcm.len());
            Ok(())
        }
    }

    /// Waits until the speaker takes another sound.
    fn sent(b: &mut Bench<PianoApp>) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while b.app.player.asking() {
            assert!(Instant::now() < deadline, "the sound is not taken");
            b.run_ms(20);
            std::thread::yield_now();
        }
    }

    #[test]
    fn a_speaker_that_takes_whole_sounds_gets_short_notes_and_the_whole_tune() {
        let speaker = Arc::new(Whole::default());
        let mut b = piano();
        b.host.sound = Arc::new(droid_sound::Desk::new(Arc::clone(&speaker) as _));
        b.click("Save as macro");
        assert!(b.app.take_tune().is_none() && b.app.message.contains("Record"));
        b.click("Record");
        // Nobody waits for the speaker's answer.
        let slow = speaker.slow.lock().unwrap();
        b.click("C4");
        b.press("C#4");
        assert_eq!(b.app.message, BUSY);
        drop(slow);
        sent(&mut b);
        b.click("Stop");
        b.click("Play");
        sent(&mut b);
        assert_eq!(speaker.played.lock().unwrap().len(), 2);
        assert!(speaker.played.lock().unwrap()[0] < 48_000, "a note that ends by itself soon");
        b.press("D4");
        sent(&mut b);
        assert_eq!(b.app.message, RobotError::SoundBusy.to_string());
        b.click("Save as macro");
        assert!(b.app.take_tune().unwrap().starts_with("keys "));
    }
}
