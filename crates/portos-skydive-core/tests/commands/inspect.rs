use super::*;

#[test]
fn ordinary_telemetry_cannot_complete_an_inspect() {
    let mut s = open();
    send(&mut s, 1, 2_000, &[("i1", json!({"type": "computer.inspect"}))]);
    s.push_text(ms(2_040), &json!({"type": "telemetry.frame", "frame_id": 3, "input_video_capture_ntp_ms": ntp(2_035)}).to_string());
    s.run_until(ms(5_010));
    assert_eq!(ids(s.sent()), [not_ok("i1", ResultStatus::Failed, ResultCode::InspectionTimeout)]);
}

#[test]
fn replay_correlates_server_starts_to_the_command_independently_of_the_still() {
    // Command at 1,980 ms. The simulated encoder captures at dispatch (2,000 ms) and writes at 2,030 ms.
    for (stamp, succeeds) in [(1_929, false), (1_930, true), (1_980, true), (2_035, true), (2_062, true), (62_000, false)] {
        let mut s = open();
        send(&mut s, 1, 2_000, &[("i1", json!({"type": "computer.inspect"}))]);
        s.push_text(ms(2_060), &json!({"type":"computer.inspect.started","input_video_capture_ntp_ms":ntp(stamp)}).to_string());
        s.run_until(ms(5_010));
        let expected = if succeeds { ok("i1") } else { not_ok("i1", ResultStatus::Failed, ResultCode::InspectionTimeout) };
        assert_eq!(ids(s.sent()), [expected], "start at {stamp} ms");
    }
}
