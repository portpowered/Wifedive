use super::CommandKind;
use portos_skydive_media::change::{Change, Detector, HEIGHT, Luma, WIDTH};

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
