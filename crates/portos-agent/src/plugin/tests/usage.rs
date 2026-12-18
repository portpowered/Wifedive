use super::*;

#[tokio::test]
async fn usage_reads_on_start_and_pushes_a_sparse_notification_to_an_open_page() {
    let (dir, droid) = live_droid(&[]).await;
    let mut changes = droid.usage.watch();
    tokio::time::timeout(Duration::from_secs(10), changes.wait_for(Value::is_object)).await.unwrap().unwrap();
    let url = droid.url().unwrap();
    assert!(page_request(&droid, "HEAD", "/v1/usage/events", b"").await.starts_with("HTTP/1.1 405"));
    let mut events = Events::subscribe(url, "POST /v1/usage/events").await;
    assert_eq!(events.first["primary"]["usedPercent"], 23);
    let push = json!({"rateLimits":{"primary":{"usedPercent":100},"rateLimitReachedType":"rate_limit_reached"}});
    let confirmed = json!({"ordinaryUsageAllowed":false,"rateLimits":{
        "primary":{"usedPercent":100},"secondary":{"usedPercent":47},"credits":{"balance":"12.345"}
    }});
    std::fs::write(dir.path().join("codex/fake-usage-next.json"), confirmed.to_string()).unwrap();
    std::fs::write(dir.path().join("codex/fake-usage-update.json"), push.to_string()).unwrap();
    droid.handle().usage.refresh().await.unwrap();
    let updated = events.next_where(|s| s["limitReached"] == true).await;
    assert_eq!(updated["primary"]["usedPercent"], 100);
    assert_eq!(updated["secondary"]["usedPercent"], 47);
    assert_eq!(updated["credits"]["balance"], 12.345);
}

#[tokio::test]
async fn a_signed_out_droid_serves_no_numbers_until_login() {
    let f = droid_with_files(workspace_bin("portos-fake-codex"), &["fake-signed-out", "fake-login-pending"]).await;
    until(&f.droid, "the device code", |s| s.login.is_some()).await;
    let mut events = Events::subscribe(f.droid.url().unwrap(), "POST /v1/usage/events").await;
    assert!(events.first.is_null());
    let err = f.droid.handle().usage.refresh().await.unwrap_err();
    assert_eq!(reason(&err), Some("USAGE_UNAVAILABLE"));
    std::fs::remove_file(f.dir.path().join("codex/fake-login-pending")).unwrap();
    events.next_where(|s| s["primary"]["usedPercent"] == 23).await;
}

const READ: &str = "account/rateLimits/read";

fn readers(dir: &tempfile::TempDir) -> Vec<u32> {
    crate::codex::tests::requests(&dir.path().join("codex")).into_iter().filter_map(|(p, m)| (m == READ).then_some(p)).collect()
}

#[tokio::test]
async fn a_delayed_refresh_cannot_replace_a_newer_percentage() {
    let (dir, droid) = live_droid(&[]).await;
    let mut changes = droid.usage.watch();
    let wait = Duration::from_secs(10);
    tokio::time::timeout(wait, changes.wait_for(|v| v["primary"]["usedPercent"] == 23)).await.unwrap().unwrap();
    let gate = dir.path().join("codex/fake-usage-before-reply.json");
    std::fs::write(&gate, json!({"rateLimits":{"primary":{"usedPercent":45}}}).to_string()).unwrap();
    let release = async {
        tokio::time::timeout(wait, changes.wait_for(|v| v["primary"]["usedPercent"] == 45)).await.unwrap().unwrap();
        std::fs::remove_file(gate).unwrap();
    };
    let (result, ()) = tokio::join!(droid.usage.refresh(), release);
    assert_eq!(result.unwrap()["primary"]["usedPercent"], 45);
    assert_eq!(changes.borrow()["primary"]["usedPercent"], 45);
    assert_eq!(readers(&dir).len(), 2);
    drop(droid);
    crate::codex::tests::gone(readers(&dir)[0], "the shared reader").await;
}

fn refusal(method: &str, message: &str) -> String {
    json!({"method":method,"error":{"code":-32603,"message":message}}).to_string()
}

#[tokio::test]
async fn sparse_updates_during_startup_and_recovery_get_one_full_reread() {
    let gate = "fake-usage-before-reply.json";
    let push = json!({"rateLimits":{"primary":{"usedPercent":45}}}).to_string();
    let (dir, droid) = live_droid(&[(gate, &push)]).await;
    let home = dir.path().join("codex");
    let mut changes = droid.usage.watch();
    let wait = Duration::from_secs(10);
    for recovery in [false, true] {
        if recovery {
            std::fs::write(home.join("fake-refusal.json"), refusal(READ, "internal error")).unwrap();
            assert!(droid.usage.refresh().await.is_err());
            assert!(changes.borrow().is_null());
            std::fs::remove_file(home.join("fake-refusal.json")).unwrap();
            std::fs::write(home.join(gate), &push).unwrap();
        } else {
            // Join the startup read only once it is in flight.
            tokio::time::timeout(wait, changes.wait_for(|v| v["primary"]["usedPercent"] == 45)).await.unwrap().unwrap();
        }
        let expected = if recovery { readers(&dir).len() + 2 } else { 2 };
        let used = if recovery { 48 } else { 46 };
        let release = async {
            tokio::time::timeout(wait, changes.wait_for(|v| v["primary"]["usedPercent"] == 45)).await.unwrap().unwrap();
            assert!(changes.borrow()["credits"].is_null());
            let next = json!({"rateLimits":{"primary":{"usedPercent":used,"resetsAt":1234},
                "secondary":{"usedPercent":51},"credits":{"balance":"2.75"}}});
            std::fs::write(home.join("fake-usage.json"), next.to_string()).unwrap();
            std::fs::remove_file(home.join(gate)).unwrap();
        };
        let (result, ()) = tokio::join!(droid.usage.refresh(), release);
        let state = result.unwrap();
        assert_eq!(state["primary"]["usedPercent"], used);
        assert_eq!(state["primary"]["resetsAt"], 1234);
        assert_eq!(state["secondary"]["usedPercent"], 51);
        assert_eq!(state["credits"]["balance"], 2.75);
        assert_eq!(readers(&dir).len(), expected);
    }
    let pid = readers(&dir)[0];
    drop(droid);
    crate::codex::tests::gone(pid, "the shared reader").await;
}

#[tokio::test]
async fn rate_limit_authentication_refusals_start_device_login_even_with_an_api_key() {
    for message in [
        "codex account authentication required to read rate limits",
        "chatgpt authentication required to read rate limits",
        "failed to read rate limits: unexpected status 401 Unauthorized",
    ] {
        let error = refusal(READ, message);
        let files = [("auth.json", "{}"), ("fake-refusal.json", error.as_str()), ("fake-login-pending", "")];
        let (dir, droid) = droid_on("wifedive", &files, Deadlines::default()).await;
        let home = dir.path().join("codex");
        let mut events = Events::subscribe(droid.url().unwrap(), "POST /v1/usage/events").await;
        assert!(events.first.is_null());
        droid.handle().show(true).await.unwrap();
        until(&droid, "the device code", |s| s.login.is_some()).await;
        let requests = crate::codex::tests::requests(&home);
        let pid = requests.iter().find_map(|(p, m)| (m == "account/login/start").then_some(*p)).unwrap();
        assert!(requests.iter().any(|(p, m)| *p == pid && m == "account/read"));
        std::fs::remove_file(home.join("fake-refusal.json")).unwrap();
        std::fs::remove_file(home.join("fake-login-pending")).unwrap();
        events.next_where(|v| v["primary"]["usedPercent"] == 23).await;
        crate::codex::tests::gone(pid, "the sign-in process").await;
    }
}

#[tokio::test]
async fn a_new_wifedive_login_does_not_inherit_the_previous_limit() {
    let full = json!({"rateLimits":{"primary":{"usedPercent":100}}}).to_string();
    let files = [("auth.json", "{}"), ("fake-usage.json", full.as_str()), ("fake-login-pending", "")];
    let (dir, droid) = droid_on("wifedive", &files, Deadlines::default()).await;
    let home = dir.path().join("codex");
    let mut events = Events::subscribe(droid.url().unwrap(), "POST /v1/usage/events").await;
    assert_eq!(events.first["limitReached"], true);
    std::fs::remove_file(home.join("fake-usage.json")).unwrap();
    // The fake's default 23% reply omits ordinaryUsageAllowed. On the
    // same account, that alone does not confirm recovery.
    assert_eq!(droid.usage.refresh().await.unwrap()["limitReached"], true);
    std::fs::write(home.join("fake-signed-out"), "").unwrap();
    droid.handle().show(true).await.unwrap();
    until(&droid, "the new account's device code", |s| s.login.is_some()).await;
    std::fs::remove_file(home.join("fake-login-pending")).unwrap();
    let fresh = events.next_where(|v| v["primary"]["usedPercent"] == 23 && v["limitReached"] == false).await;
    assert!(fresh["allowed"].is_null());
    crate::codex::tests::gone(*readers(&dir).last().unwrap(), "the replacement login child").await;
}

#[tokio::test]
async fn failed_wifedive_sign_in_allows_refresh_without_restarting() {
    for method in ["initialize", "account/read", "account/login/start", "disconnect"] {
        let (dir, droid) = call::signed_in_droid().await;
        let home = dir.path().join("codex");
        let mut changes = droid.usage.watch();
        tokio::time::timeout(Duration::from_secs(10), changes.wait_for(Value::is_object)).await.unwrap().unwrap();
        if method == "account/login/start" {
            std::fs::write(home.join("fake-signed-out"), "").unwrap();
        }
        let (marker, contents) = match method {
            "disconnect" => ("fake-lose-reply", "disconnect account/read".to_owned()),
            _ => ("fake-refusal.json", refusal(method, "workspace routing discovery failed")),
        };
        std::fs::write(home.join(marker), contents).unwrap();
        droid.handle().show(true).await.unwrap();
        until(&droid, "sign-in failure", |s| s.state == "error").await;
        let requests = crate::codex::tests::requests(&home);
        let (pid, last) = requests.last().unwrap();
        assert_eq!(last, if method == "disconnect" { "account/read" } else { method });
        crate::codex::tests::gone(*pid, "the failed sign-in child").await;
        std::fs::remove_file(home.join(marker)).unwrap();
        if method == "account/login/start" {
            std::fs::remove_file(home.join("fake-signed-out")).unwrap();
        }
        assert_eq!(droid.usage.refresh().await.unwrap()["primary"]["usedPercent"], 23);
        let open = Events::subscribe(droid.url().unwrap(), "POST /v1/usage/events").await;
        assert_eq!(open.first["primary"]["usedPercent"], 23);
        assert_eq!(readers(&dir).len(), 3);
    }
}

#[tokio::test]
async fn an_internal_usage_error_does_not_start_device_login() {
    assert_no_device_login("internal error").await;
}

#[tokio::test]
async fn a_proxy_challenge_does_not_start_device_login() {
    for message in [
        "HTTP 407 Proxy Authentication Required",
        "HTTP code 407: authentication required to read rate limits",
        "status 407: authentication required to read rate limits",
    ] {
        assert_no_device_login(message).await;
    }
}

async fn assert_no_device_login(message: &str) {
    let error = refusal(READ, message);
    let files = [("auth.json", "{}"), ("fake-refusal.json", error.as_str()), ("fake-login-pending", "")];
    let (dir, droid) = droid_on("wifedive", &files, Deadlines::default()).await;
    let home = dir.path().join("codex");
    let open = Events::subscribe(droid.url().unwrap(), "POST /v1/usage/events").await;
    assert!(open.first.is_null());
    std::fs::remove_file(home.join("fake-refusal.json")).unwrap();
    droid.handle().show(true).await.unwrap();
    let status = until(&droid, "account check", |s| s.login.is_some() || s.state == "idle").await;
    let requests = crate::codex::tests::requests(&home);
    assert!(requests.iter().any(|(_, m)| m == "account/read"));
    assert!(!requests.iter().any(|(_, m)| m == "account/login/start"));
    assert!(status.login.is_none());
    let mut changes = droid.usage.watch();
    tokio::time::timeout(Duration::from_secs(10), changes.wait_for(Value::is_object)).await.unwrap().unwrap();
    crate::codex::tests::gone(*readers(&dir).last().unwrap(), "the account check").await;
}

#[tokio::test]
async fn usage_sign_in_checks_stale_wifedive_credentials_and_starts_device_login() {
    let unauthorized = refusal("account/read", "workspace routing discovery unauthorized (401)");
    for (marker, contents) in [("fake-signed-out", ""), ("fake-usage-rejected", ""), ("fake-refusal.json", unauthorized.as_str())] {
        let files = [("auth.json", "{}"), (marker, contents), ("fake-login-pending", "")];
        let (dir, droid) = droid_on("wifedive", &files, Deadlines::default()).await;
        let home = dir.path().join("codex");
        let mut events = Events::subscribe(droid.url().unwrap(), "POST /v1/usage/events").await;
        assert_eq!(events.first.is_null(), marker != "fake-refusal.json");
        let plugin = AgentPlugin::default();
        let mut status = droid.watch();
        plugin.lock().droid = Some(droid);
        let header = MessageHeader { namespace: ns(), name: "sign-in".into(), version: "1.0".into() };
        let request = DispatchParams {
            instance_id: "agent".into(),
            local_route_id: ROUTE_ID.into(),
            dispatch_id: "sign-in".into(),
            timeout_ms: 1000,
            message: Message { header, body: json!({}) },
        };
        plugin.dispatch(request).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), status.wait_for(|s| s.login.is_some())).await.unwrap().unwrap();
        let requests = crate::codex::tests::requests(&home);
        let pid = requests.iter().find_map(|(p, m)| (m == "account/login/start").then_some(*p)).unwrap();
        assert!(requests.iter().any(|(p, m)| *p == pid && m == "account/read"));
        if marker != "fake-signed-out" {
            std::fs::remove_file(home.join(marker)).unwrap();
        }
        std::fs::remove_file(home.join("fake-login-pending")).unwrap();
        events.next_where(|v| v["primary"]["usedPercent"] == 23).await;
        crate::codex::tests::gone(pid, "the sign-in process").await;
        assert_eq!(plugin.status().state, "idle");
    }
}

#[tokio::test]
async fn sparse_updates_reread_permission_on_limit_and_recovery() {
    let allowed = json!({"ordinaryUsageAllowed":true,"rateLimits":{"primary":{"usedPercent":23}}});
    let denied =
        json!({"ordinaryUsageAllowed":false,"rateLimits":{"primary":{"usedPercent":100},"rateLimitReachedType":"rate_limit_reached"}});
    let (dir, droid) = live_droid(&[("fake-usage.json", &allowed.to_string())]).await;
    let mut changes = droid.usage.watch();
    let wait = Duration::from_secs(10);
    tokio::time::timeout(wait, changes.wait_for(|v| v["allowed"] == true)).await.unwrap().unwrap();
    for (used, next, blocked) in [(100, denied, true), (23, allowed, false)] {
        let before = readers(&dir).len();
        let home = dir.path().join("codex");
        std::fs::write(home.join("fake-usage-next.json"), next.to_string()).unwrap();
        let push = json!({"rateLimits":{"primary":{"usedPercent":used}}});
        std::fs::write(home.join("fake-usage-update.json"), push.to_string()).unwrap();
        droid.usage.refresh().await.unwrap();
        let confirmed = changes.wait_for(|v| v["allowed"] == !blocked && v["limitReached"] == blocked);
        let state = tokio::time::timeout(wait, confirmed).await.unwrap().unwrap();
        assert_eq!(state["primary"]["usedPercent"], used);
        assert_eq!(readers(&dir).len(), before + 2);
    }
}

#[tokio::test]
async fn wifedive_reaps_each_reader_and_never_restarts_one_that_exits() {
    let (dir, droid) = call::signed_in_droid().await;
    let home = dir.path().join("codex");
    let startup = eventually("startup read", || readers(&dir).first().copied()).await;
    crate::codex::tests::gone(startup, "the startup reader").await;
    let open = Events::subscribe(droid.url().unwrap(), "POST /v1/usage/events").await;
    assert_eq!(open.first["primary"]["usedPercent"], 23);
    assert_eq!(readers(&dir).len(), 2);
    crate::codex::tests::gone(readers(&dir)[1], "the page reader").await;
    std::fs::write(home.join("fake-lose-reply"), "disconnect account/rateLimits/read").unwrap();
    for n in 3..=4 {
        let err = droid.usage.refresh().await.unwrap_err();
        assert_eq!(reason(&err), Some("USAGE_UNAVAILABLE"));
        let pids = readers(&dir);
        assert_eq!(pids.len(), n);
        crate::codex::tests::gone(pids[n - 1], "the failed reader").await;
    }
    std::fs::remove_file(home.join("fake-lose-reply")).unwrap();
    droid.usage.refresh().await.unwrap();
    assert_eq!(readers(&dir).len(), 5);
    assert_eq!(droid.status().state, "idle");
    assert!(droid.status().problem.is_none());
}

#[tokio::test]
async fn a_hanging_usage_read_coalesces_and_does_not_delay_end_call() {
    let (dir, droid) = live_droid(&[]).await;
    let home = dir.path().join("codex");
    let mut changes = droid.usage.watch();
    tokio::time::timeout(Duration::from_secs(10), changes.wait_for(Value::is_object)).await.unwrap().unwrap();
    click_and_call(&droid).await;
    std::fs::write(home.join("fake-lose-reply"), "hold account/rateLimits/read").unwrap();
    let pending = async { tokio::join!(droid.usage.refresh(), droid.usage.refresh(), droid.usage.refresh()) };
    let stop = async {
        eventually("the pending usage read", || (readers(&dir).len() == 2).then_some(())).await;
        let hang_up = async {
            page_post(&droid, "/v1/ended", b"hang-up").await;
            eventually("the call stop", || {
                crate::codex::tests::requests(&home).iter().any(|(_, m)| m == "thread/realtime/stop").then_some(())
            })
            .await;
        };
        tokio::time::timeout(Duration::from_secs(2), hang_up).await.expect("usage blocked EndCall");
    };
    let ((a, b, c), ()) = tokio::join!(pending, stop);
    for result in [a, b, c] {
        assert_eq!(reason(&result.unwrap_err()), Some("USAGE_UNAVAILABLE"));
    }
    let pids = readers(&dir);
    assert_eq!(pids.len(), 2);
    assert_eq!(pids[0], pids[1]);
    drop(droid);
    crate::codex::tests::gone(pids[0], "the fake live call").await;
}
