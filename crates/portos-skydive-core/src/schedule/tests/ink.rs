//! Dense point lists through phase A, the command queue and the acknowledged overlay path.

use super::*;
use crate::wire::types::{Command, Point, Points};

#[test]
fn dense_ink_reaches_the_overlay_queue_with_all_points_and_signs() {
    let limit = (crate::telemetry::COMMAND_TEXT_MAX - "pen".len()) / Points::POINT_BYTES;
    for (count, last) in [(7400, "1,1"), (limit, "1,1"), (limit, "+0,1"), (7400, "+0,1"), (64, "+0,1")] {
        let mut s = open();
        s.require_overlay_ack();
        let points = r#""1,1","#.repeat(count - 1);
        let raw = format!(
            r#"{{"type":"computer.commands","batch_seq":1,"updates":[{{
            "op":"ready","command_id":"dense","input_video_capture_ntp_ms":1,
            "command":{{"type":"computer.ink","tool":"pen","points":[{points}"{last}"]}}
        }}]}}"#
        );
        let batch = s.receive_text(&raw).unwrap();
        let inputs = [Input::new(MonoTime(1), 0, InputKind::CaptureMark(mark())), Input::new(now(2).mono, 2, batch)];
        let mut delivered = false;
        s.tick(now(5), inputs, |e| {
            if let Emitted::Effect { effect: Effect::Execute { cmd: Command::Ink(ink), .. }, arena } = e {
                assert_eq!(ink.points.len(), count);
                let mut points = ink.points.marked_in(arena);
                assert!(points.by_ref().take(count - 1).all(|p| p == (Point { x: 1.0, y: 1.0 }, false)));
                let relative = last.starts_with('+');
                assert_eq!(points.next(), Some((Point { x: if relative { 0.0 } else { 1.0 }, y: 1.0 }, relative)));
                assert!(points.next().is_none());
                delivered = true;
            }
        });
        assert!(delivered && s.close_reason().is_none());
    }
}

/// Ink timing in a live call: what each tick hands the overlay, and the results it sends.
mod timing {
    use super::*;
    use crate::input::{ExecReport, PhysicalInput, PhysicalKind, Scope};
    use crate::wire::types::{HeldKeys, ResultStatus};

    const TICK_MS: u64 = crate::time::TICK_NS / 1_000_000;

    fn moving(ms: u64) -> InputKind {
        InputKind::Physical(PhysicalInput { scope: Scope::Pointer, kind: PhysicalKind::Motion, at: MonoTime::from_ms(ms) })
    }

    fn report(id: &str, status: ResultStatus, ms: u64) -> ExecReport {
        ExecReport { id: crate::ids::IdStr::new(id).unwrap(), status, code: None, held: HeldKeys::new(), at: MonoTime::from_ms(ms) }
    }

    /// The overlay presented `id`, or could not: measured only.
    fn presented(id: &str, status: ResultStatus, ms: u64) -> InputKind {
        InputKind::OverlayReport(report(id, status, ms))
    }

    /// The loop could not hand `id` to the overlay.
    fn refused(id: &str, ms: u64) -> InputKind {
        InputKind::OverlayRefused(report(id, ResultStatus::Failed, ms))
    }

    fn batch(s: &mut Schedule, seq: u32, commands: &[(&str, &str)]) -> InputKind {
        let updates: Vec<String> = commands
            .iter()
            .map(|(id, command)| format!(r#"{{"op":"ready","command_id":"{id}","input_video_capture_ntp_ms":1,"command":{command}}}"#))
            .collect();
        s.receive_text(&format!(r#"{{"type":"computer.commands","batch_seq":{seq},"updates":[{}]}}"#, updates.join(","))).unwrap()
    }

    const INK: &str = r#"{"type":"computer.ink","tool":"pen","points":["1,1","9,9"]}"#;
    const CLICK: &str = r#"{"type":"computer.click","button":"left"}"#;

    /// One tick at `ms`: the ids handed to the overlay or the executor, and the results sent.
    fn tick(s: &mut Schedule, ms: u64, inputs: Vec<(u64, InputKind)>) -> (Vec<String>, Vec<(String, String)>) {
        let inputs =
            inputs.into_iter().enumerate().map(|(i, (at, kind))| Input::new(MonoTime::from_ms(at), u32::try_from(i).unwrap(), kind));
        let (mut started, mut answered) = (Vec::new(), Vec::new());
        s.tick(now(ms), inputs, |e| match e {
            Emitted::Effect { effect: Effect::Execute { id, .. }, .. } => started.push(id.as_str().to_owned()),
            Emitted::Wire { text, .. } if text.contains("computer.command.results") => {
                let field = |name: &str| {
                    text.split(&format!(r#""{name}":""#)).nth(1).and_then(|r| r.split('"').next()).unwrap_or_default().to_owned()
                };
                answered.push((field("command_id"), field("status")));
            }
            Emitted::Effect { .. } | Emitted::Wire { .. } | Emitted::Body { .. } => {}
        });
        (started, answered)
    }

    fn ids(answered: &[(String, String)]) -> Vec<&str> {
        answered.iter().map(|(id, _)| id.as_str()).collect()
    }

    fn ink_call() -> Box<Schedule> {
        let mut s = open();
        s.require_overlay_ack();
        s
    }

    /// An ink that arrives while the user's pointer is moving goes to the overlay on the tick it
    /// arrives (it injects no input, so neither the guard nor a quiet period holds it) and is
    /// answered on the next, when a refused hand-off would have come back: 0 ms to the overlay,
    /// 5 ms to the result, with no presentation report at all.
    #[test]
    fn ink_while_the_pointer_moves_is_answered_one_tick_after_it_arrives() {
        let mut s = ink_call();
        let arrived = 5;
        let mut inputs = vec![(1, InputKind::CaptureMark(mark())), (4, moving(4)), (arrived, batch(&mut s, 1, &[("ink", INK)]))];
        let (mut drawn, mut answered) = (None, None);
        for at in (arrived..arrived + 100).step_by(usize::try_from(TICK_MS).unwrap()) {
            inputs.push((at, moving(at)));
            let (started, done) = tick(&mut s, at, std::mem::take(&mut inputs));
            if started.iter().any(|id| id == "ink") {
                drawn = Some(at);
            }
            if let Some((_, status)) = done.iter().find(|(id, _)| id == "ink") {
                assert_eq!(status, "succeeded");
                answered = Some(at);
                break;
            }
        }
        let to_overlay = drawn.unwrap() - arrived;
        let to_result = answered.unwrap() - arrived;
        println!("ink while the pointer moves: command to overlay {to_overlay} ms, command to result {to_result} ms");
        assert_eq!(to_overlay, 0, "handed to the overlay on the tick it arrived");
        assert!(to_result <= 5, "ink command to result: {to_result} ms");
        assert!(s.close_reason().is_none());
    }

    /// A burst of ink is handed to the overlay together and answered together, in command order.
    #[test]
    fn a_burst_of_ink_goes_to_the_overlay_on_the_tick_it_arrives() {
        let mut s = ink_call();
        let ink = batch(&mut s, 1, &[("a", INK), ("b", INK), ("c", INK)]);
        let (started, _) = tick(&mut s, 5, vec![(1, InputKind::CaptureMark(mark())), (5, ink)]);
        assert_eq!(started, ["a", "b", "c"]);
        let (started, answered) = tick(&mut s, 10, vec![]);
        assert_eq!(started, Vec::<String>::new());
        assert_eq!(ids(&answered), ["a", "b", "c"], "each answered a tick after arriving, in command order");
        // Their presentation comes later and changes nothing.
        let (_, answered) = tick(&mut s, 15, ["a", "b", "c"].map(|id| (12, presented(id, ResultStatus::Succeeded, 12))).to_vec());
        assert_eq!(answered, Vec::new());
        assert!(s.close_reason().is_none());
    }

    /// Desktop input after ink waits only for the ink's hand-off (one tick, so results keep command
    /// order), not for the overlay to draw it: the reference does not wait either.
    #[test]
    fn a_click_after_ink_waits_for_the_hand_off_not_the_drawing() {
        let mut s = ink_call();
        let commands = batch(&mut s, 1, &[("ink", INK), ("click", CLICK), ("more", INK)]);
        let (started, _) = tick(&mut s, 5, vec![(1, InputKind::CaptureMark(mark())), (5, commands)]);
        assert_eq!(started, ["ink"]);
        let (started, answered) = tick(&mut s, 10, vec![]);
        assert_eq!((started, ids(&answered)), (vec!["click".to_owned()], vec!["ink"]), "not drawn yet, and the click goes");
    }

    /// A refused hand-off fails that drawing alone, in command order; a presentation failure after
    /// the answer changes nothing.
    #[test]
    fn a_refused_hand_off_fails_only_that_drawing_in_command_order() {
        let mut s = ink_call();
        let ink = batch(&mut s, 1, &[("a", INK), ("b", INK)]);
        tick(&mut s, 5, vec![(1, InputKind::CaptureMark(mark())), (5, ink)]);
        let (_, answered) = tick(&mut s, 10, vec![(5, refused("b", 5))]);
        let failed = ResultStatus::Failed;
        assert_eq!(answered, [("a".to_owned(), "succeeded".to_owned()), ("b".to_owned(), "failed".to_owned())]);
        let (_, answered) = tick(&mut s, 15, vec![(11, presented("a", failed, 11))]);
        assert_eq!(answered, Vec::new());
        assert!(s.close_reason().is_none());
    }
}
