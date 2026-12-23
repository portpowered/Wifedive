use super::CommandKind;
use portos_skydive_media::MonitorRect;
use portos_skydive_media::change::{Avatar, Change, Detector, HEIGHT, Luma, WIDTH, WindowRect};

fn document(offset: usize, clicked: bool) -> Luma {
    let mut img = [[0; WIDTH]; HEIGHT];
    for (y, row) in img.iter_mut().enumerate() {
        row.fill(if (y + offset) % 6 < 3 { 16 } else { 235 });
        if y < 8 {
            row[24..40].fill(if clicked { 192 } else { 44 });
        }
    }
    img
}

pub fn evidence(kind: CommandKind) -> Change {
    let mut d = Detector::default();
    let click = kind == CommandKind::Click;
    let before = document(0, false);
    assert!(!d.observe(790, 0, before, click, false).baseline);
    assert_eq!(d.observe(810, 0, before, click, false).tiles, 0);
    d.observe(833, 0, document(if click { 0 } else { 2 }, click), false, click)
}

/// A scroll's reading while our avatar, in the screen's bottom-right corner, animates; the
/// document scrolled too when `scrolled`.
pub fn avatar(scrolled: bool) -> Change {
    let screen = MonitorRect { left: 0, top: 0, width: 1920, height: 1080, dpi: 96 };
    let exclude = Avatar::new([WindowRect { left: 1700, top: 900, right: 1900, bottom: 1060 }]).tiles(screen);
    let with_avatar = |offset, mouth: u8| {
        let mut img = document(offset, false);
        for row in &mut img[28..] {
            row[57..63].fill(mouth);
        }
        img
    };
    let mut d = Detector::default();
    d.observe_masked(790, 0, with_avatar(0, 60), false, false, exclude);
    d.observe_masked(833, 0, with_avatar(if scrolled { 2 } else { 0 }, 200), false, false, exclude)
}
