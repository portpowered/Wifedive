//! The model's keys: arrows drive (held while down), Space turns around, 1 to 3 play the sounds,
//! Esc is STOP. On a pan-tilt camera the up and down arrows tilt, once a press. While a text line has focus, Enter, Backspace, Space and typed text edit it
//! instead (see `app`), but Esc still stops. Keys are Windows virtual-key codes, the codes the
//! Skydive input carries.

use crate::moves::Motion;
use crate::panel::PanelButton;
use crate::sounds::Sound;

const VK_ESCAPE: u16 = 0x1B;
const VK_SPACE: u16 = 0x20;
const VK_LEFT: u16 = 0x25;
const VK_UP: u16 = 0x26;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;
const VK_1: u16 = 0x31;
const VK_2: u16 = 0x32;
const VK_3: u16 = 0x33;
const VK_NUMPAD1: u16 = 0x61;
const VK_NUMPAD2: u16 = 0x62;
const VK_NUMPAD3: u16 = 0x63;

/// The panel button a key stands for, if any.
#[must_use]
pub fn key_action(vk: u16) -> Option<PanelButton> {
    Some(match vk {
        VK_UP => PanelButton::Move(Motion::Forward),
        VK_DOWN => PanelButton::Move(Motion::Back),
        VK_LEFT => PanelButton::Move(Motion::TurnLeft),
        VK_RIGHT => PanelButton::Move(Motion::TurnRight),
        VK_SPACE => PanelButton::Move(Motion::TurnAround),
        VK_ESCAPE => PanelButton::Stop,
        VK_1 | VK_NUMPAD1 => PanelButton::Sound(Sound::Happy),
        VK_2 | VK_NUMPAD2 => PanelButton::Sound(Sound::Sad),
        VK_3 | VK_NUMPAD3 => PanelButton::Sound(Sound::Alarm),
        _ => return None,
    })
}

/// Whether holding the key down holds its button (the arrows); other keys act once per press.
#[must_use]
pub fn key_holds(vk: u16) -> bool {
    matches!(vk, VK_LEFT | VK_UP | VK_RIGHT | VK_DOWN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrows_drive_and_hold() {
        assert_eq!(key_action(VK_UP), Some(PanelButton::Move(Motion::Forward)));
        assert_eq!(key_action(VK_DOWN), Some(PanelButton::Move(Motion::Back)));
        assert_eq!(key_action(VK_LEFT), Some(PanelButton::Move(Motion::TurnLeft)));
        assert_eq!(key_action(VK_RIGHT), Some(PanelButton::Move(Motion::TurnRight)));
        for vk in [VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT] {
            assert!(key_holds(vk));
        }
    }

    #[test]
    fn space_turns_around_once() {
        assert_eq!(key_action(VK_SPACE), Some(PanelButton::Move(Motion::TurnAround)));
        assert!(!key_holds(VK_SPACE));
    }

    #[test]
    fn digits_play_sounds() {
        assert_eq!(key_action(u16::from(b'1')), Some(PanelButton::Sound(Sound::Happy)));
        assert_eq!(key_action(u16::from(b'2')), Some(PanelButton::Sound(Sound::Sad)));
        assert_eq!(key_action(u16::from(b'3')), Some(PanelButton::Sound(Sound::Alarm)));
        assert_eq!(key_action(VK_NUMPAD3), Some(PanelButton::Sound(Sound::Alarm)));
        assert!(!key_holds(VK_1));
    }

    #[test]
    fn other_keys_do_nothing() {
        for vk in [0, u16::from(b'4'), u16::from(b'A'), 0x0D, 0x08] {
            assert_eq!(key_action(vk), None, "{vk:#x}");
        }
    }

    #[test]
    fn esc_is_stop() {
        assert_eq!(key_action(0x1B), Some(PanelButton::Stop));
        assert!(!key_holds(0x1B));
    }
}
