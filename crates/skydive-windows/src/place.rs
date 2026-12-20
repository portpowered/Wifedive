//! Plain arithmetic between the surface the model sees and the screen: built and tested on every
//! system, so the Windows parts stay thin.

use skydive::{Button, Size};

/// A rectangle of the screen in physical pixels (virtual-desktop coordinates).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
}

/// The surface for a screen of `width`×`height`: the screen's aspect, at most `max`, even sides and at
/// least 64 pixels a side (the encoder's smallest).
#[must_use]
pub fn surface_size(width: u32, height: u32, max: Size) -> Size {
    let (w, h) = (u64::from(width.max(1)), u64::from(height.max(1)));
    let (mw, mh) = (u64::from(max.width.max(64)), u64::from(max.height.max(64)));
    // The largest scale that fits both sides, never above 1.
    let (sw, sh) = if w * mh <= h * mw {
        let sh = h.min(mh);
        (w * sh / h, sh)
    } else {
        let sw = w.min(mw);
        (sw, h * sw / w)
    };
    let even = |v: u64| u32::try_from(v.max(64) & !1).unwrap_or(u32::MAX - 1);
    Size::new(even(sw), even(sh))
}

/// The screen point under surface pixel `(x, y)`: the centre of the screen pixels it covers,
/// inside `area`.
#[must_use]
pub fn to_screen(area: Area, surface: Size, x: u32, y: u32) -> (i32, i32) {
    let axis = |v: u32, len: u32, extent: u32, origin: i32| {
        let len = u64::from(len.max(1));
        let v = u64::from(v.min(u32::try_from(len - 1).unwrap_or(0)));
        let p = ((2 * v + 1) * u64::from(extent) / (2 * len)).min(u64::from(extent.saturating_sub(1)));
        origin.saturating_add(i32::try_from(p).unwrap_or(i32::MAX))
    };
    (axis(x, surface.width, area.width, area.left), axis(y, surface.height, area.height, area.top))
}

/// Wheel units (120 a notch, as the facade gives them) as whole notches: rounded to the nearest,
/// and at least one for any movement.
#[must_use]
pub fn notches(units: i32) -> i32 {
    if units == 0 {
        return 0;
    }
    let n = (units + units.signum() * 60) / 120;
    if n == 0 { units.signum() } else { n }
}

/// Whether a virtual key is an extended key (sent with `KEYEVENTF_EXTENDEDKEY`): the arrows, the
/// block above them, the Windows keys, the menu key, numpad Divide, Num Lock, and right Ctrl and Alt.
#[must_use]
pub const fn extended(vk: u16) -> bool {
    matches!(vk, 0x21..=0x28 | 0x2C..=0x2E | 0x5B..=0x5D | 0x6F | 0x90 | 0xA3 | 0xA5)
}

/// Three-byte RGB rows (no padding) as four-byte RGBA, into `out`.
pub fn rgb_to_rgba(rgb: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.reserve(rgb.len() / 3 * 4);
    for [r, g, b] in rgb.as_chunks::<3>().0 {
        out.extend_from_slice(&[*r, *g, *b, 255]);
    }
}

/// What the model holds down now, so all of it can be let go when the call ends.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Held {
    keys: Vec<u16>,
    buttons: Vec<Button>,
}

impl Held {
    pub fn key(&mut self, vk: u16, down: bool) {
        self.keys.retain(|&k| k != vk);
        if down {
            self.keys.push(vk);
        }
    }

    pub fn button(&mut self, button: Button, down: bool) {
        self.buttons.retain(|&b| b != button);
        if down {
            self.buttons.push(button);
        }
    }

    /// Everything held, newest first, and nothing held afterwards.
    pub fn take(&mut self) -> (Vec<u16>, Vec<Button>) {
        let mut keys = std::mem::take(&mut self.keys);
        let mut buttons = std::mem::take(&mut self.buttons);
        keys.reverse();
        buttons.reverse();
        (keys, buttons)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_screen_is_scaled_down_keeping_its_shape() {
        assert_eq!(surface_size(3840, 2160, Size::new(1920, 1080)), Size::new(1920, 1080));
        assert_eq!(surface_size(5120, 1440, Size::new(1920, 1080)), Size::new(1920, 540));
        assert_eq!(surface_size(1080, 1920, Size::new(1920, 1080)), Size::new(606, 1080));
        // Never scaled up, and always even.
        assert_eq!(surface_size(1365, 767, Size::new(1920, 1080)), Size::new(1364, 766));
        assert_eq!(surface_size(10, 10, Size::new(1920, 1080)), Size::new(64, 64));
    }

    #[test]
    fn surface_pixels_land_on_the_screen_pixels_they_cover() {
        let area = Area { left: -1920, top: 0, width: 3840, height: 1080 };
        let s = Size::new(1920, 540);
        assert_eq!(to_screen(area, s, 0, 0), (-1919, 1));
        assert_eq!(to_screen(area, s, 1919, 539), (1919, 1079));
        assert_eq!(to_screen(area, s, 960, 270), (1, 541));
        // Past the surface: its last pixel.
        assert_eq!(to_screen(area, s, 9_999, 9_999), (1919, 1079));
    }

    #[test]
    fn wheel_units_become_whole_notches() {
        assert_eq!(
            [notches(0), notches(120), notches(-120), notches(240), notches(10), notches(-10), notches(179), notches(180)],
            [0, 1, -1, 2, 1, -1, 1, 2]
        );
    }

    #[test]
    fn arrows_and_their_block_are_extended_keys() {
        // ... and right Ctrl, right Alt, Num Lock and numpad Divide; not their left or numpad twins.
        for vk in [0x25, 0x26, 0x27, 0x28, 0x2E, 0x24, 0x23, 0x21, 0x22, 0x2D, 0x5B, 0xA3, 0xA5, 0x90, 0x6F] {
            assert!(extended(vk), "{vk:#x}");
        }
        for vk in [0x41, 0x0D, 0x10, 0x20, 0x1B, 0xA2, 0xA4, 0x6A, 0x60] {
            assert!(!extended(vk), "{vk:#x}");
        }
    }

    #[test]
    fn rgb_becomes_opaque_rgba() {
        let mut out = vec![9; 3];
        rgb_to_rgba(&[1, 2, 3, 4, 5, 6], &mut out);
        assert_eq!(out, [1, 2, 3, 255, 4, 5, 6, 255]);
    }

    #[test]
    fn everything_held_is_let_go_newest_first_once() {
        let mut held = Held::default();
        held.key(0x10, true);
        held.key(0x41, true);
        held.key(0x41, false);
        held.key(0x11, true);
        held.button(Button::Left, true);
        assert_eq!(held.take(), (vec![0x11, 0x10], vec![Button::Left]));
        assert_eq!(held.take(), (vec![], vec![]));
    }
}
