use super::*;

#[test]
fn agent_usage_reads_the_running_droid_and_filters_the_reply() {
    let th = home_with_droid("wake_engine = \"off\"\n");
    let home = th.path();
    assert_eq!(run(home, &["agent", "usage"]).status.code(), Some(4));
    let _daemon = start_daemon(home);
    wait_state(home, "idle");
    let plain = run(home, &["agent", "usage"]);
    assert!(plain.status.success());
    assert!(text(&plain).contains("23% used") && text(&plain).contains("47% used") && text(&plain).contains("Resets in"));
    let fixture = th.home.instance_data_dir("agent").join("codex/fake-usage.json");
    let plan = json!({"accountId":"private", "rateLimits":{
        "primary":{"usedPercent":100,"windowDurationMins":300,"resetsAt":2_000_000_000},
        "credits":{"unlimited":true,"hasCredits":true}, "limitName":"private"
    }});
    std::fs::write(&fixture, plan.to_string()).unwrap();
    let output = run(home, &["agent", "usage", "--json"]);
    assert!(output.status.success() && !text(&output).contains("private"));
    let data: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(data["primary"]["usedPercent"], 100);
    assert_eq!(data["credits"]["unlimited"], true);
    assert!(data["secondary"].is_null());
    assert_eq!(data["limitReached"], true);
    std::fs::write(fixture, "{}").unwrap();
    let bad = portos(home).env("PORTOS_ERROR_FORMAT", "json").args(["agent", "usage"]).output().unwrap();
    assert_eq!(bad.status.code(), Some(1));
    assert!(text(&bad).contains("USAGE_UNAVAILABLE"));
}
