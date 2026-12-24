use super::Point;
use skydive::{Button, InputError, InputSink, Key};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::SyncSender,
};

#[derive(Debug)]
pub enum Action {
    Cancel,
    #[cfg(feature = "viewer")]
    Local(Box<Self>),
    Pointer(Point),
    Button(bool),
    Text(String),
    Key(Key),
    Release(Key),
}

#[derive(Clone)]
pub struct Input(pub SyncSender<Action>, pub Arc<AtomicBool>);
impl Input {
    fn send(&self, a: Action) -> Result<(), InputError> {
        self.0.try_send(a).map_err(|_| {
            self.1.store(true, Ordering::Release);
            InputError("panel busy or closed".into())
        })
    }
}
impl InputSink for Input {
    fn pointer(&mut self, x: u32, y: u32) -> Result<(), InputError> {
        self.send(Action::Pointer((x, y)))
    }
    fn button(&mut self, b: Button, down: bool) -> Result<(), InputError> {
        if b != Button::Left {
            return Err(InputError("use left click".into()));
        }
        self.send(Action::Button(down))
    }
    fn wheel(&mut self, _: i32, _: i32) -> Result<(), InputError> {
        Err(InputError("no scrolling".into()))
    }
    fn key(&mut self, k: Key, down: bool) -> Result<(), InputError> {
        self.send(if down { Action::Key(k) } else { Action::Release(k) })
    }
    fn text(&mut self, text: &str) -> Result<(), InputError> {
        self.send(Action::Text(text.into()))
    }
}

#[cfg(feature = "viewer")]
pub struct View {
    window: minifb::Window,
    mouse: Option<Point>,
    held: bool,
    down: bool,
    focused: bool,
    pixels: Vec<u32>,
}
#[cfg(feature = "viewer")]
impl View {
    pub fn open(tx: Input) -> Result<Self, super::Failure> {
        struct Keys(Input);
        impl minifb::InputCallback for Keys {
            fn add_char(&mut self, c: u32) {
                if let Some(c) = char::from_u32(c).filter(|c| c.is_ascii_graphic() || *c == ' ') {
                    let _ = self.0.send(Action::Local(Box::new(Action::Text(c.to_string()))));
                }
            }
            fn set_key_state(&mut self, k: minifb::Key, down: bool) {
                let arrow = match k {
                    minifb::Key::Left => Some(Key::ARROW_LEFT),
                    minifb::Key::Right => Some(Key::ARROW_RIGHT),
                    minifb::Key::Up => Some(Key::ARROW_UP),
                    minifb::Key::Down => Some(Key::ARROW_DOWN),
                    _ => None,
                };
                if let Some(key) = arrow {
                    let _ = self.0.send(Action::Local(Box::new(if down { Action::Key(key) } else { Action::Release(key) })));
                    return;
                }
                let name = format!("{k:?}");
                if name.len() == 1
                    && let Some(key) = name.chars().next().and_then(Key::letter)
                {
                    let _ = self.0.send(Action::Local(Box::new(if down { Action::Key(key) } else { Action::Release(key) })));
                    return;
                }
                if !down {
                    return;
                }
                let key = match k {
                    minifb::Key::Backspace => Key::BACKSPACE,
                    minifb::Key::Enter => Key::ENTER,
                    minifb::Key::Tab => Key::TAB,
                    _ => return,
                };
                let _ = self.0.send(Action::Key(key));
            }
        }
        let mut window = minifb::Window::new("Wifedive", super::W as usize, super::H as usize, minifb::WindowOptions::default())
            .map_err(|e| super::Failure::failed(e.to_string()))?;
        window.set_target_fps(30);
        window.set_input_callback(Box::new(Keys(tx)));
        Ok(Self { window, mouse: None, held: false, down: false, focused: false, pixels: Vec::new() })
    }
    pub fn show(&mut self, rgba: &[u8], tx: &Input) -> Result<bool, super::Failure> {
        self.pixels.clear();
        self.pixels.extend(rgba.as_chunks::<4>().0.iter().map(|p| u32::from_be_bytes([0, p[0], p[1], p[2]])));
        self.window
            .update_with_buffer(&self.pixels, super::W as usize, super::H as usize)
            .map_err(|e| super::Failure::failed(e.to_string()))?;
        let pos = self.window.get_mouse_pos(minifb::MouseMode::Discard).map(|(x, y)| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Discard returns only in-window coordinates.
            (x as u32, y as u32)
        });
        // minifb 0.28 reports the same state for become-main and resign-main on macOS.
        #[cfg(target_os = "macos")]
        let active = objc2::MainThreadMarker::new().is_some_and(|mtm| {
            let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
            app.isActive() && app.keyWindow().is_some()
        });
        #[cfg(not(target_os = "macos"))]
        let active = self.window.is_active();
        let down = self.window.get_mouse_down(minifb::MouseButton::Left);
        let send = |event| {
            let _ = tx.send(Action::Local(Box::new(event)));
        };
        if !active && self.focused || self.held && pos.is_none() {
            send(Action::Cancel);
            self.held = false;
        }
        self.focused = active;
        if active && let Some(pt) = pos {
            if self.mouse != pos || down && !self.down {
                send(Action::Pointer(pt));
            }
            if down && !self.down {
                self.held = true;
                send(Action::Button(true));
            }
        }
        if !down && self.held {
            send(Action::Button(false));
            self.held = false;
        }
        self.down = down;
        self.mouse = pos;
        Ok(self.window.is_open() && !self.window.is_key_down(minifb::Key::Escape))
    }
}
