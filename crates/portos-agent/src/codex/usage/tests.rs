use super::*;

fn parse(v: Value) -> Value {
    snapshot(&json!({"rateLimits":v}), &Value::Null).unwrap()
}

#[test]
fn missing_fields_do_not_invent_a_window_or_a_balance() {
    for bad in [Value::Null, json!({}), json!({"rateLimits": {"primary": {}}})] {
        assert!(snapshot(&bad, &Value::Null).is_none());
    }
    let s = parse(json!({"primary":{"usedPercent":0}}));
    assert_eq!(s["primary"]["usedPercent"], 0);
    assert!(s["secondary"].is_null() && s["primary"]["resetsAt"].is_null() && s["credits"].is_null());
}

#[test]
fn unlimited_and_reached_are_distinct() {
    let s = parse(json!({"credits":{"unlimited":true, "hasCredits":false}}));
    assert_eq!(s["credits"]["unlimited"], true);
    assert!(s["credits"]["overageLimitReached"].is_null());
    assert_eq!(s["limitReached"], false);
    for v in [
        json!({"secondary":{"usedPercent":100}}),
        json!({"rateLimitReachedType":"rate_limit_reached"}),
        json!({"spendControlReached":true}),
        json!({"credits":{"overageLimitReached":true}}),
        json!({"allowed":false}),
        json!({"limitReached":true}),
    ] {
        assert_eq!(parse(v)["limitReached"], true);
    }
    let allowed = json!({"ordinaryUsageAllowed":true,"rateLimits":{"primary":{"usedPercent":100}}});
    assert_eq!(snapshot(&allowed, &Value::Null).unwrap()["limitReached"], false);
}

#[test]
fn the_snapshot_contains_no_metadata_or_free_text() {
    for secret in portos_testkit::skydive::FAKE_SECRETS {
        let raw = json!({"accountId": secret, "email":secret, "rateLimits":{
            "primary":{"usedPercent":20, "extra":secret}, "limitName":secret, "rateLimitReachedType":secret,
            "credits":{"hasCredits":true,"balance":secret}
        }});
        let clean = snapshot(&raw, &Value::Null).unwrap();
        assert!(!clean.to_string().contains(secret));
        assert!(clean["credits"]["balance"].is_null());
    }
}

#[test]
fn rolling_updates_keep_missing_fields_and_ignore_other_buckets() {
    let usage = Usage::new();
    usage.latest.send_replace(parse(json!({"primary":{"usedPercent":5,"resetsAt":987},"credits":{"balance":"12.345"}})));
    let update = |v: Value| usage.notification("account/rateLimits/updated", &json!({"rateLimits":v}));
    update(json!({"primary":{"usedPercent":13},"credits":null}));
    update(json!({"limitId":"other","primary":{"usedPercent":88}}));
    let s = usage.latest.borrow().clone();
    assert_eq!(s["primary"]["usedPercent"], 13);
    assert_eq!(s["primary"]["resetsAt"], 987);
    assert_eq!(s["credits"]["balance"], 12.345);
    usage.notification("account/updated", &json!({"reason":"workspaceRoutingReady"}));
    assert!(usage.latest.borrow().is_object());
    usage.notification("account/updated", &Value::Null);
    assert!(usage.latest.borrow().is_null());
}

#[test]
fn full_windows_and_reached_reasons_override_stale_permission_until_reread() {
    for limits in [
        json!({"primary":{"usedPercent":100}}),
        json!({"secondary":{"usedPercent":101}}),
        json!({"rateLimitReachedType":"workspace_member_usage_limit_reached"}),
    ] {
        let usage = Usage::new();
        usage.latest.send_replace(parse(json!({"allowed":true,"primary":{"usedPercent":23}})));
        usage.notification("account/rateLimits/updated", &json!({"rateLimits":limits}));
        let state = usage.latest.borrow();
        assert_eq!(state["limitReached"], true);
        assert!(state["allowed"].is_null());
        assert!(usage.reread.load(Ordering::Relaxed));
    }
}

#[test]
fn a_lower_percentage_cannot_clear_a_limit_until_codex_confirms_recovery() {
    let usage = Usage::new();
    let update = |used| usage.notification("account/rateLimits/updated", &json!({"rateLimits":{"primary":{"usedPercent":used}}}));
    update(100);
    update(17);
    let state = usage.cached().unwrap();
    assert_eq!(state["primary"]["usedPercent"], 17);
    assert_eq!(state["limitReached"], true);
    assert!(state["allowed"].is_null());
    let read = |v| usage.publish(usage.revision(), Ok(v)).unwrap();
    assert_eq!(read(json!({"rateLimits":{"primary":{"usedPercent":10}}}))["limitReached"], true);
    assert_eq!(read(json!({"ordinaryUsageAllowed":true,"rateLimits":{"primary":{"usedPercent":10}}}))["limitReached"], false);
}

#[test]
fn account_change_discards_limits_and_invalidates_the_previous_read() {
    let usage = Usage::new();
    let old = usage.revision();
    let full = json!({"rateLimits":{"primary":{"usedPercent":100}}});
    assert_eq!(usage.publish(old, Ok(full.clone())).unwrap()["limitReached"], true);
    usage.notification("account/updated", &json!({"reason":"login"}));
    assert!(usage.reread.load(Ordering::Relaxed));
    assert!(usage.publish(old, Ok(full)).is_err());
    assert!(usage.latest.borrow().is_null());
    let fresh = json!({"rateLimits":{"primary":{"usedPercent":23}}});
    assert_eq!(usage.publish(usage.revision(), Ok(fresh)).unwrap()["limitReached"], false);
}

#[test]
fn only_explicit_authentication_errors_require_a_new_login() {
    for (message, data, auth) in [
        ("workspace routing discovery failed", Value::Null, false),
        ("internal error", Value::Null, false),
        ("Authentication Required", Value::Null, false),
        ("HTTP 407 Proxy Authentication Required", Value::Null, false),
        ("request 401 failed after 401 ms", Value::Null, false),
        ("HTTP 4010", Value::Null, false),
        ("request 4070 failed: HTTP 401 Unauthorized", Value::Null, true),
        ("HTTP code 4070: authentication required to read rate limits", Value::Null, true),
        ("request_407 via nonproxy: HTTP 401 Unauthorized", Value::Null, true),
        ("ChatGPT Authentication Required to read rate limits", Value::Null, true),
        ("failed to read rate limits: HTTP 401", Value::Null, true),
        ("request failed with status code: 401", Value::Null, true),
        ("workspace routing discovery unauthorized (401)", Value::Null, true),
        ("refused", json!({"httpStatusCode":401}), true),
        ("refused", json!({"codexErrorInfo":"unauthorized"}), true),
    ] {
        let mut remote = codex_jsonrpc::RemoteError { code: -32603, message: message.into(), data: Some(data), retryable: false };
        assert_eq!(auth_required(&remote), auth);
        remote.retryable = true;
        assert!(!auth_required(&remote));
    }
}

#[test]
fn proxy_failures_take_precedence_over_login_indicators() {
    let required = "ChatGPT authentication required to read rate limits";
    for (code, message, data) in [
        (407, required, Value::Null),
        (-32603, required, json!({"httpStatusCode":407})),
        (401, "PROXY refused the connection", Value::Null),
        (-32603, "proxy authentication required to read rate limits", Value::Null),
        (-32603, "HTTP 407: authentication required to read rate limits", Value::Null),
        (-32603, "HTTP code 407: authentication required to read rate limits", Value::Null),
        (-32603, "HTTP response code 407: authentication required to read rate limits", Value::Null),
        (401, "status 407", Value::Null),
        (-32603, "(407) ChatGPT authentication required to read rate limits", Value::Null),
        (-32603, "request 407 failed: HTTP 401 Unauthorized", Value::Null),
        (-32603, "HTTP/1.1 407: authentication required to read rate limits", Value::Null),
        (-32603, "HTTP 401 Unauthorized, upstream status code: 407", Value::Null),
    ] {
        let remote = codex_jsonrpc::RemoteError { code, message: message.into(), data: Some(data), retryable: false };
        assert!(!auth_required(&remote));
    }
}

#[test]
fn account_refusals_never_forward_server_details() {
    for secret in portos_testkit::skydive::FAKE_SECRETS {
        let remote =
            codex_jsonrpc::RemoteError { code: -32000, message: secret.to_owned(), data: Some(json!({"detail":secret})), retryable: false };
        for method in ["account/read", "account/login/start"] {
            let error = super::super::refused(method, &remote);
            assert_eq!(error.kind(), Some("UNAVAILABLE"));
            assert!(!error.message.contains(secret));
            assert!(!error.data.unwrap().to_string().contains(secret));
        }
    }
}
