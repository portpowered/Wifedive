use super::*;

/// I12 (the local half), F15: `cloud status` reads the stored link and
/// `cloud unlink` removes it, without a daemon and without the network. No
/// token is ever printed. Revoking at the server waits for the transport.
#[test]
fn cloud_status_and_unlink_use_the_stored_link() {
    let th = TestHome::new();
    let service = FakeTokenService::start();
    service.configure(&th);
    let h = th.home.root();
    let status = |args: &[&str]| -> Value { serde_json::from_slice(&run(h, args).stdout).unwrap() };
    assert_eq!(status(&["--json", "cloud", "status"])["linked"], false);

    let dir = th.home.private_dir().join("cloud");
    std::fs::create_dir_all(&dir).unwrap();
    let grant = dir.join("grant.json");
    let seed = format!("{}=", "A".repeat(43));
    let stored = json!({"accessToken": "secret-at", "refreshToken": "secret-rt", "expiresAt": 4_102_444_800u64, "scope": "endpoint:read", "dpopSeed": seed});
    std::fs::write(&grant, stored.to_string()).unwrap();
    let o = run(h, &["--json", "cloud", "status"]);
    assert!(o.status.success());
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!((v["linked"].clone(), v["scope"].clone()), (json!(true), json!("endpoint:read")));
    assert_eq!(status(&["--json", "status"])["cloud"]["linked"], true);
    for o in [run(h, &["cloud", "status"]), run(h, &["status"])] {
        assert!(!stdout(&o).contains("secret") && !stderr(&o).contains("secret"));
    }

    // The refresh token is revoked at the server (RFC 7009), without DPoP.
    let o = run(h, &["--json", "cloud", "unlink"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v, json!({"linked": false, "wasLinked": true, "revokedAtServer": true}));
    let revoke = service.requests().into_iter().find(|r| r.path == "/auth/revoke").expect("a revocation request");
    assert_eq!(revoke.form.get("token").map(String::as_str), Some("secret-rt"));
    assert_eq!(revoke.form.get("client_id").map(String::as_str), Some("port1/systems/zero/oauth-clients/desktop"));
    assert!(!revoke.dpop);
    assert!(!grant.exists());
    assert_eq!(status(&["--json", "cloud", "status"])["linked"], false);
    assert_eq!(status(&["--json", "cloud", "unlink"])["wasLinked"], false);

    // A server that cannot revoke does not keep the grant here, and is not
    // reported as having revoked it.
    std::fs::write(&grant, stored.to_string()).unwrap();
    service.set_revoke_status(503);
    assert_eq!(status(&["--json", "cloud", "unlink"]), json!({"linked": false, "wasLinked": true, "revokedAtServer": false}));
    assert!(!grant.exists());
}

/// M13: `portos cloud link` runs the device-code flow in the terminal: the
/// code on stderr, the link state on stdout, never a token on either.
#[test]
fn m13_cloud_link_runs_the_device_code_flow() {
    let th = TestHome::new();
    let service = FakeTokenService::start();
    service.configure(&th);
    let h = th.home.root();

    let o = run(h, &["--json", "cloud", "link"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["linked"], true);
    assert!(stderr(&o).contains("TEST-CODE") && stderr(&o).contains(&format!("{}/device", service.url())));
    assert!(stderr(&o).contains("[device_client] enabled = true"), "the device client is off in a new home");
    assert!(!stderr(&o).contains("Opened"), "no browser when stderr is not a terminal");
    for text in [stdout(&o), stderr(&o)] {
        assert!(!text.contains("at-test") && !text.contains("rt-test") && !text.contains("dc-test"));
    }
    let paths: Vec<_> = service.requests().into_iter().map(|r| (r.path, r.dpop)).collect();
    assert_eq!(paths, [("/auth/device-authorization".to_owned(), true), ("/auth/token".to_owned(), true)]);
    assert!(th.home.private_dir().join("cloud").join("grant.json").exists());
    assert_eq!(serde_json::from_slice::<Value>(&run(h, &["--json", "cloud", "status"]).stdout).unwrap()["linked"], true);

    let o = run(h, &["cloud", "link", "--no-browser"]);
    assert_eq!(o.status.code(), Some(7), "already linked: {}", stderr(&o));
    assert!(stderr(&o).contains("cloud unlink"));
    assert_eq!(service.requests().len(), 2, "a second link makes no request");
}

/// M13 for the setup window: `portos cloud link --no-wait` asks the daemon
/// to start the link and prints its code and sign-in page at once; the
/// daemon waits for approval and `cloud status` follows it. Without a
/// daemon it is exit code 4; once linked, 7.
#[test]
fn m13_cloud_link_no_wait_hands_the_link_to_the_daemon() {
    let th = TestHome::new();
    let service = FakeTokenService::start();
    service.configure(&th);
    service.set_device_code_error(Some("authorization_pending"));
    let h = th.home.root();
    assert_eq!(run(h, &["--json", "cloud", "link", "--no-wait"]).status.code(), Some(4), "no daemon");

    let _daemon = start_daemon(h);
    let o = run(h, &["--json", "cloud", "link", "--no-wait"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!((v["state"].clone(), v["userCode"].clone()), (json!("linking"), json!("TEST-CODE")));
    assert_eq!(v["verificationUri"], format!("{}/device", service.url()));
    assert!(!stdout(&o).contains("dc-test") && !stderr(&o).contains("Opened"), "no device code, no browser");
    let status = |args: &[&str]| -> Value { serde_json::from_slice(&run(h, args).stdout).unwrap() };
    assert_eq!(status(&["--json", "cloud", "status"])["state"], "linking");

    service.set_device_code_error(None);
    let deadline = Instant::now() + Duration::from_secs(15);
    while status(&["--json", "cloud", "status"])["linked"] != true {
        assert!(Instant::now() < deadline, "the daemon did not store the link");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(run(h, &["--json", "cloud", "link", "--no-wait"]).status.code(), Some(7), "already linked");
}

/// `portos cloud publish` and `unpublish` edit the instance file without a
/// daemon, keep its comments, and report an unknown instance with exit 7.
#[test]
fn cloud_publish_edits_the_instance_file() {
    let th = home_with_lights();
    let h = th.home.root();
    let file = th.home.instances_dir().join("lights.toml");
    let before = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, format!("# kitchen and living room\n{before}")).unwrap();

    let o = run(h, &["--json", "cloud", "publish", "lights"]);
    assert!(o.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&o.stdout).unwrap()["changed"], true);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.starts_with("# kitchen and living room\n") && text.contains("publish = true"), "{text}");

    assert!(run(h, &["cloud", "unpublish", "lights"]).status.success());
    assert!(std::fs::read_to_string(&file).unwrap().contains("publish = false"));
    assert_eq!(run(h, &["cloud", "publish", "garage"]).status.code(), Some(7));
}

/// Rewrites `[device_client]`: `enabled`, and `auth_url`/`api_url` when given.
pub(super) fn set_device_client(th: &TestHome, enabled: bool, url: Option<&str>) {
    let file = th.home.config_file();
    let text = std::fs::read_to_string(&file).unwrap();
    let start = text.find("[device_client]").expect("a [device_client] table");
    let (head, rest) = text.split_at(start);
    let mut table: Vec<String> = Vec::new();
    let mut lines = rest.lines();
    table.push(lines.next().unwrap().to_owned());
    if let Some(url) = url {
        table.push(format!("auth_url = \"{url}\"\napi_url = \"{url}\""));
    }
    let mut after = Vec::new();
    let mut in_table = true;
    for line in lines {
        if line.starts_with('[') {
            in_table = false;
        }
        if !in_table {
            after.push(line);
        } else if line.starts_with("enabled") {
            table.push(format!("enabled = {enabled}"));
        } else if !(url.is_some() && (line.starts_with("auth_url") || line.starts_with("api_url"))) {
            table.push(line.to_owned());
        }
    }
    std::fs::write(&file, format!("{head}{}\n\n{}\n", table.join("\n").trim_end(), after.join("\n"))).unwrap();
}

fn store_grant(th: &TestHome) -> std::path::PathBuf {
    let dir = th.home.private_dir().join("cloud");
    std::fs::create_dir_all(&dir).unwrap();
    let seed = format!("{}=", "A".repeat(43));
    let grant = json!({"accessToken": "secret-at", "refreshToken": "secret-rt", "expiresAt": 4_102_444_800u64, "scope": "endpoint:read", "dpopSeed": seed});
    std::fs::write(dir.join("grant.json"), grant.to_string()).unwrap();
    dir.join("grant.json")
}

fn cloud_checks(h: &Path) -> (bool, Vec<(String, String)>) {
    let o = run(h, &["--json", "doctor"]);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(o.status.success(), v["ok"] == true);
    assert!(!stdout(&o).contains("secret") && !stderr(&o).contains("secret"), "no token in doctor output");
    let checks = v["checks"].as_array().unwrap().iter().filter(|c| c["check"] == "cloud");
    (v["ok"] == true, checks.map(|c| (c["status"].as_str().unwrap().to_owned(), c["message"].as_str().unwrap().to_owned())).collect())
}

/// `portos doctor` checks the cloud link offline: the token service
/// settings, a stored link that cannot be read, and a link through which
/// Port OS Cloud could reach nothing. It never prints a token.
#[test]
fn doctor_checks_the_cloud_link_offline() {
    let th = home_with_lights();
    let h = th.home.root();
    let (ok, checks) = cloud_checks(h);
    assert!(ok);
    assert_eq!(checks, [("ok".to_owned(), "not linked to Port OS Cloud".to_owned())]);

    set_device_client(&th, false, Some("http://auth.example.com"));
    let (ok, checks) = cloud_checks(h);
    assert!(!ok && checks.iter().any(|(s, m)| s == "fail" && m.contains("auth_url must be an https://")), "{checks:?}");
    set_device_client(&th, false, Some("https://auth.example.com"));

    let grant = store_grant(&th);
    let (ok, checks) = cloud_checks(h);
    assert!(ok, "warnings only: {checks:?}");
    let warns: Vec<_> = checks.iter().filter(|(s, _)| s == "warn").map(|(_, m)| m.as_str()).collect();
    assert!(warns.iter().any(|m| m.contains("[device_client] enabled = false")), "{warns:?}");
    assert!(warns.iter().any(|m| m.contains("no instance is shared")), "{warns:?}");

    set_device_client(&th, true, None);
    assert!(run(h, &["cloud", "publish", "lights"]).status.success());
    let (ok, checks) = cloud_checks(h);
    assert!(ok);
    assert_eq!(checks, [("ok".to_owned(), "linked to Port OS Cloud (endpoint:read)".to_owned())]);

    std::fs::write(&grant, "{not json").unwrap();
    let (ok, checks) = cloud_checks(h);
    assert!(!ok && checks.iter().any(|(s, m)| s == "fail" && m.contains("cloud unlink")), "{checks:?}");
}

/// I07: without a network, local control works, linking fails with a typed
/// error, and unlinking still forgets the link here and says the server
/// was not told.
#[test]
fn i07_without_a_network_local_control_works_and_the_cloud_degrades() {
    let th = home_with_lights();
    let h = th.home.root();
    // A loopback port nothing listens on: connections are refused at once.
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", l.local_addr().unwrap())
    };
    set_device_client(&th, true, Some(&closed));

    let o = run(h, &["cloud", "link", "--no-browser"]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(stderr(&o).contains("cannot reach Port OS Cloud"), "{}", stderr(&o));
    assert!(!th.home.private_dir().join("cloud").join("grant.json").exists());

    let o = run(h, &["devices", "control", "Kitchen", "power", "turn-off"]);
    assert!(o.status.success(), "local control without the cloud: {}", stderr(&o));

    let grant = store_grant(&th);
    let o = run(h, &["--json", "cloud", "unlink"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v, json!({"linked": false, "wasLinked": true, "revokedAtServer": false}));
    assert!(!grant.exists());
}

/// F1: `portos cloud token --export` prints the access token alone, on one line. A token with
/// more than 10 minutes left is printed as it is; one with less is refreshed first. It needs no
/// daemon, never prints the refresh token, and without `--export` it prints nothing.
#[test]
fn f1_cloud_token_export_prints_only_the_access_token() {
    let th = TestHome::new();
    let service = FakeTokenService::start();
    service.configure(&th);
    let h = th.home.root();
    let o = run(h, &["cloud", "token", "--export"]);
    assert_eq!(o.status.code(), Some(7), "not linked: {}", stderr(&o));
    assert_eq!(stdout(&o), "");

    let dir = th.home.private_dir().join("cloud");
    std::fs::create_dir_all(&dir).unwrap();
    let seed = format!("{}=", "A".repeat(43));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let store = |access: &str, expires_at: u64| {
        let stored = json!({"accessToken": access, "refreshToken": "secret-rt", "expiresAt": expires_at, "scope": "endpoint:read", "dpopSeed": seed});
        std::fs::write(dir.join("grant.json"), stored.to_string()).unwrap();
    };

    store("stored-at", now + 3600);
    let o = run(h, &["cloud", "token", "--export"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(stdout(&o), "stored-at\n");
    assert_eq!(stderr(&o), "", "nothing but the token is printed");
    assert!(!stderr(&o).contains("secret-rt") && !stdout(&o).contains("secret-rt"));
    assert!(service.requests().is_empty(), "a token with time left is not refreshed");

    // Json mode does not wrap it either.
    assert_eq!(stdout(&run(h, &["--json", "cloud", "token", "--export"])), "stored-at\n");

    store("old-at", now + 300);
    let o = run(h, &["cloud", "token", "--export"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(stdout(&o), "at-test\n", "refreshed first");
    assert_eq!(stderr(&o), "");
    assert_eq!(service.requests().iter().filter(|r| r.path == "/auth/token").count(), 1);
    assert!(!stderr(&o).contains("rt-test"));

    let o = run(h, &["cloud", "token"]);
    assert_eq!(o.status.code(), Some(2), "--export is required");
    assert_eq!(stdout(&o), "");
}
