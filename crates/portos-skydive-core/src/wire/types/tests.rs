use super::*;
use crate::bounded::{ArenaRef, BumpArena, Full, Gen};
use crate::ids::IdStr;
use crate::time::NtpMs;

fn id(s: &str) -> IdStr {
    IdStr::new(s).unwrap()
}

#[test]
fn every_command_round_trips_through_a_record() {
    let r = ArenaRef::new(3, 7);
    let p = Points(ArenaRef::new(16, 24));
    let cmds = [
        Command::Move { x: Coord::Absolute(400.0), y: Coord::Relative(-3.5) },
        Command::Click { button: Some(r) },
        Command::Click { button: None },
        Command::Drag { button: Some(r) },
        Command::Press { key: Key::Named(r) },
        Command::Hold { key: Key::Character(r) },
        Command::Release,
        Command::Text { text: r },
        Command::Hotkey { name: r, argument: Some(r) },
        Command::Scroll { dx: 0.0, dy: -120.0 },
        Command::Sleep { ms: 300.0 },
        Command::Wait { timestamp: 123.25 },
        Command::Stop,
        Command::Hangup,
        Command::Inspect,
        Command::Confirm { at: Some(Point { x: 10.0, y: 20.0 }), ms: Some(100.0), action: Some(r) },
        Command::Confirm { at: None, ms: None, action: None },
        Command::ConfirmCancel,
        Command::Ink(Ink {
            tool: Some(r),
            points: p,
            gesture: None,
            color: Some(r),
            style: InkStyle::new(Some(11.9), Some(1.25)),
            text: Some(r),
        }),
        Command::Draw { form: DrawForm::Platter, points: p, text: None },
        Command::Draw { form: DrawForm::Label, points: p, text: Some(r) },
        Command::Angle { degrees: 90.0 },
        Command::AnnotationsClear,
        Command::CanvasList,
        Command::Task { action: TaskAction::Finish, task_id: 209 },
        Command::Unknown { type_name: IdStr::new_truncated(&"z".repeat(64)) },
        Command::Invalid { type_name: id("computer.move") },
    ];
    for c in cmds {
        for (op, capture) in [(UpdateOp::Ready, Some(NtpMs(4_006_385_860_294))), (UpdateOp::Cancelled, None)] {
            let u =
                CommandUpdate { op, command_id: IdStr::new_truncated(&"c".repeat(64)), capture, command: Some(c), begins_typing: false };
            let mut buf = [0u8; UpdateList::RECORD_LEN];
            u.write(&mut buf).unwrap();
            assert_eq!(CommandUpdate::read(&buf, Gen::FIRST), Some(u), "{c:?}");
        }
    }
    let preview = CommandUpdate { op: UpdateOp::Begin, command_id: id("p"), capture: None, command: None, begins_typing: true };
    let mut buf = [0u8; UpdateList::RECORD_LEN];
    preview.write(&mut buf).unwrap();
    assert_eq!(CommandUpdate::read(&buf, Gen::FIRST), Some(preview));
    assert_eq!(preview.write(&mut [0u8; 10]), Err(Full));
    assert_eq!(CommandUpdate::read(&buf[..20], Gen::FIRST), None);
}

#[test]
fn text_span_slices_inside_bounds_only() {
    let t = "{\"a\":\"é\"}";
    let a: BumpArena<1> = BumpArena::new();
    assert_eq!(TextSpan::new(5, 4).slice(t, &a), Some("\"é\""));
    assert_eq!(TextSpan::new(7, 1).slice(t, &a), None, "not a char boundary");
    assert_eq!(TextSpan::new(u32::MAX, u32::MAX).slice(t, &a), None);
}
