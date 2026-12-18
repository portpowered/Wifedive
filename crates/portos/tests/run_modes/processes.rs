use super::*;

#[test]
fn m01_m04_m06_daemon_serves_one_shots_and_owns_the_home() {
    let th = home_with_lights();
    let h = th.home.root();
    let mut daemon = start_daemon(h);

    // M04: one-shots use the daemon: no hint, works with --no-ephemeral.
    let o = run(h, &["--no-ephemeral", "devices", "control", "Living room", "power", "turn-off"]);
    assert!(o.status.success());
    assert!(!stderr(&o).contains("hint"));
    let o = run(h, &["--json", "status"]);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["daemon"], true);
    assert_eq!(v["routes"], 2);

    // M06: a second daemon for the same home is refused.
    let o = run(h, &["daemon"]);
    assert_eq!(o.status.code(), Some(5));

    // Config changes are picked up without a restart.
    th.add_mock_instance("more", "[config]\nlights = [{id = \"porch\", name = \"Porch\"}]\n");
    let deadline = Instant::now() + Duration::from_secs(15);
    while !stdout(&run(h, &["--no-ephemeral", "devices", "list"])).contains("Porch") {
        assert!(Instant::now() < deadline, "config change not applied");
        std::thread::sleep(Duration::from_millis(200));
    }

    // M01: graceful stop, lock released.
    assert!(run(h, &["stop"]).status.success());
    assert_eq!(wait_exit(&mut daemon.0, Duration::from_secs(20)), Some(0));
    let o = run(h, &["devices", "show", "lights/living-room"]);
    assert!(o.status.success(), "home usable after the daemon stopped");
    assert_eq!(stdout(&o).trim(), "power = off");
}

/// F04: a daemon that starts after a bad edit runs the last configuration
/// it accepted, says so, and goes back to the files once they are fixed.
#[test]
fn f04_a_daemon_started_with_a_bad_edit_runs_the_last_known_good_configuration() {
    let th = home_with_lights();
    let h = th.home.root();
    let mut daemon = start_daemon(h);
    assert!(run(h, &["stop"]).status.success());
    assert_eq!(wait_exit(&mut daemon.0, Duration::from_secs(20)), Some(0));

    th.add_mock_instance("lights", "[config]\nno_such_setting = 1\n");
    let _daemon = start_daemon(h);
    let o = run(h, &["status"]);
    assert!(stdout(&o).contains("running the last known good one"), "{}", stdout(&o));
    let o = run(h, &["--no-ephemeral", "devices", "control", "Living room", "power", "turn-off"]);
    assert!(o.status.success(), "{}", stderr(&o));

    th.add_mock_instance("lights", "");
    assert!(run(h, &["config", "apply"]).status.success());
    let v: Value = serde_json::from_slice(&run(h, &["--json", "status"]).stdout).unwrap();
    assert_eq!(v["lastKnownGood"], false, "{v}");
}

/// `portos instances disable|enable|restart`: a running daemon applies the
/// change at once; without one the file changes and nothing restarts.
#[test]
fn instances_are_disabled_enabled_and_restarted_from_the_cli() {
    let th = home_with_lights();
    let h = th.home.root();
    let o = run(h, &["instances", "disable", "lights"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("takes effect when a daemon or app-server starts"), "{}", stdout(&o));
    let o = run(h, &["instances", "restart", "lights"]);
    assert_eq!(o.status.code(), Some(4), "restart needs a daemon");
    assert!(run(h, &["instances", "enable", "lights"]).status.success());

    let _daemon = start_daemon(h);
    let status = |h: &Path| -> Value {
        let v: Value = serde_json::from_slice(&run(h, &["--json", "instances", "list"]).stdout).unwrap();
        v["instances"][0].clone()
    };
    let before = status(h)["generationId"].clone();
    let o = run(h, &["instances", "restart", "lights"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(stdout(&o).trim(), "Restarted lights.");
    let after = status(h);
    assert_eq!(after["status"], "ready", "{after}");
    assert_ne!(after["generationId"], before, "{after}");

    let o = run(h, &["instances", "disable", "lights"]);
    assert_eq!(stdout(&o).trim(), "lights is now disabled.");
    assert_ne!(status(h)["status"], "ready");
    let o = run(h, &["instances", "restart", "lights"]);
    assert_eq!(o.status.code(), Some(7), "CONFLICT: disabled");
    assert!(stderr(&o).contains("portos instances enable lights"), "{}", stderr(&o));
    let o = run(h, &["instances", "enable", "lights"]);
    assert_eq!(stdout(&o).trim(), "lights is now enabled.");
    assert_eq!(status(h)["status"], "ready");
    assert_eq!(run(h, &["instances", "restart", "garage"]).status.code(), Some(7));
}

/// `portos instances create|update|delete`: checked before anything is
/// written, then applied by a running daemon.
#[test]
fn instances_are_created_updated_and_deleted_from_the_cli() {
    let th = home_with_lights();
    let h = th.home.root();
    let file = th.home.instances_dir().join("porch.toml");
    let create = ["instances", "create", "porch", "--plugin", "mock-light", "--version", "0.1.0"];
    let o = run(h, &[&create[..], &["--config", r#"{"colour": 1}"#]].concat());
    assert_eq!(o.status.code(), Some(3), "invalid against the schema: {}", stderr(&o));
    assert!(stderr(&o).contains("colour"), "{}", stderr(&o));
    assert!(!file.exists());
    assert_eq!(run(h, &[&create[..], &["--config", "[1]"]].concat()).status.code(), Some(2));
    let o = run(h, &create);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("takes effect when a daemon or app-server starts"), "{}", stdout(&o));
    assert_eq!(run(h, &create).status.code(), Some(7), "exists");

    let _daemon = start_daemon(h);
    let listed = |h: &Path| -> Value { serde_json::from_slice(&run(h, &["--json", "instances", "list"]).stdout).unwrap() };
    let ready = |v: &Value, id: &str| v["instances"].as_array().unwrap().iter().any(|i| i["id"] == id && i["status"] == "ready");
    // The daemon is ready once it answers; the instance starts meanwhile.
    wait_for(Duration::from_secs(20), "porch to be ready", || ready(&listed(h), "porch").then_some(()));
    let o = run(h, &["--json", "instances", "update", "porch", "--config", r#"{"dispatch_delay_ms": 1}"#]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!((&v["changed"], &v["applied"]), (&json!(true), &json!(true)), "{v}");
    assert!(std::fs::read_to_string(&file).unwrap().contains("dispatch_delay_ms = 1"));
    let o = run(h, &["instances", "update", "porch", "--config", r#"{"dispatch_delay_ms": 1}"#]);
    assert_eq!(stdout(&o).trim(), "porch already has that configuration.");
    let o = run(h, &["instances", "delete", "porch"]);
    assert!(stdout(&o).contains("applied"), "{}", stdout(&o));
    assert!(!file.exists());
    let v = listed(h);
    assert!(!v["instances"].as_array().unwrap().iter().any(|i| i["id"] == "porch"), "{v}");
    assert!(ready(&v, "lights"), "{v}");
    assert_eq!(run(h, &["instances", "delete", "porch"]).status.code(), Some(7));
}

/// `portos devices commands` shows what the daemon did lately.
#[test]
fn recent_commands_are_listed_by_the_daemon() {
    let th = home_with_lights();
    let h = th.home.root();
    assert_eq!(run(h, &["devices", "commands"]).status.code(), Some(4), "needs a daemon");
    let _daemon = start_daemon(h);
    let o = run(h, &["--json", "devices", "control", "Kitchen", "power", "turn-off"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let id = v["dispatchId"].as_str().unwrap().to_owned();
    let o = run(h, &["--json", "devices", "commands"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["messages"][0]["dispatchId"], id.as_str(), "{v}");
    assert_eq!(v["messages"][0]["state"], "completed", "{v}");
    let o = run(h, &["devices", "commands", &id]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("Kitchen  power/turn-off completed"), "{}", stdout(&o));
    assert_eq!(run(h, &["devices", "commands", "dispatch-nope"]).status.code(), Some(7));
}

/// `portos events`: needs a daemon; prints instance changes as JSON lines.
#[test]
fn events_are_printed_as_they_happen() {
    let th = home_with_lights();
    let h = th.home.root();
    assert_eq!(run(h, &["events", "--count", "1"]).status.code(), Some(4), "needs a daemon");
    let _daemon = start_daemon(h);
    let mut events = Command::new(workspace_bin("portos"))
        .args(["--home", &h.display().to_string(), "--json", "events", "--type", "instance", "--count", "1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Subscribed once it says so on stderr.
    let mut err = BufReader::new(events.stderr.take().unwrap());
    let mut line = String::new();
    err.read_line(&mut line).unwrap();
    assert!(line.contains("Waiting for events"), "{line}");
    assert!(run(h, &["instances", "disable", "lights"]).status.success());
    assert_eq!(wait_exit(&mut events, Duration::from_secs(20)), Some(0), "portos events did not stop after one event");
    let mut out = String::new();
    std::io::Read::read_to_string(&mut events.stdout.take().unwrap(), &mut out).unwrap();
    let event: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!((&event["type"], &event["instance"]), (&json!("instance"), &json!("lights")), "{event}");
    assert!(event["seq"].as_u64().is_some(), "{event}");
}

/// `portos logs`: needs a daemon; prints the lines it writes from now on.
#[test]
fn daemon_log_lines_are_printed_as_they_are_written() {
    let th = home_with_lights();
    let h = th.home.root();
    assert_eq!(run(h, &["logs", "--count", "1"]).status.code(), Some(4), "needs a daemon");
    let _daemon = start_daemon_logging(h, "info");
    let mut logs = Command::new(workspace_bin("portos"))
        .args(["--home", &h.display().to_string(), "--json", "logs", "--count", "1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut err = BufReader::new(logs.stderr.take().unwrap());
    let mut line = String::new();
    err.read_line(&mut line).unwrap();
    assert!(line.contains("Waiting for log lines"), "{line}");
    // Restarting logs at info level ("instance ready").
    assert!(run(h, &["instances", "restart", "lights"]).status.success());
    assert_eq!(wait_exit(&mut logs, Duration::from_secs(20)), Some(0), "portos logs did not stop after one line");
    let mut out = String::new();
    std::io::Read::read_to_string(&mut logs.stdout.take().unwrap(), &mut out).unwrap();
    let line: Value = serde_json::from_str(out.trim()).unwrap();
    let text = line["text"].as_str().unwrap();
    assert!(!text.is_empty() && !text.contains('\u{1b}'), "{line}");
    assert!(line["seq"].as_u64().is_some(), "{line}");
}

/// A connection to `app-server --listen`: its reader and its writer.
type Listener = (BufReader<Box<dyn std::io::Read>>, Box<dyn Write>);

/// A client of `app-server --listen` on a socket or pipe, std only.
fn dial_listener(name: &str) -> Option<Listener> {
    #[cfg(windows)]
    {
        let file = std::fs::OpenOptions::new().read(true).write(true).open(name).ok()?;
        let reader: Box<dyn std::io::Read> = Box::new(file.try_clone().ok()?);
        Some((BufReader::new(reader), Box::new(file)))
    }
    #[cfg(unix)]
    {
        let stream = std::os::unix::net::UnixStream::connect(name).ok()?;
        let reader: Box<dyn std::io::Read> = Box::new(stream.try_clone().ok()?);
        Some((BufReader::new(reader), Box::new(stream)))
    }
}

fn call_listener(conn: &mut Listener, id: i64, method: &str) -> Value {
    writeln!(conn.1, "{}", json!({"jsonrpc": "2.0", "id": id, "method": method})).unwrap();
    conn.1.flush().unwrap();
    let mut line = String::new();
    conn.0.read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

/// M02: `app-server --listen` serves the local API on a socket or pipe the
/// parent names, and exits on `shutdown` or when its stdin closes.
#[test]
fn m02_app_server_listens_on_a_socket_or_pipe() {
    let th = home_with_lights();
    let h = th.home.root();
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let unique = format!("portos-test-{}-{nanos}", std::process::id());
    let (listen, name) = if cfg!(windows) {
        (format!("pipe://{unique}"), format!(r"\\.\pipe\{unique}"))
    } else {
        let path = th.home.root().join("api.sock").display().to_string();
        (format!("unix://{path}"), path)
    };
    let spawn = || {
        Guard(
            portos(h)
                .args(["app-server", "--listen", &listen])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let connect = || wait_for(Duration::from_secs(20), "the listener", || dial_listener(&name));

    let mut server = spawn();
    let mut conn = connect();
    let routes = wait_for(Duration::from_secs(20), "the routes", || {
        let v = call_listener(&mut conn, 1, "routes/list");
        (v["result"]["routes"].as_array().map_or(0, Vec::len) == 2).then_some(v)
    });
    assert_eq!(routes["result"]["routes"].as_array().unwrap().len(), 2);
    assert!(call_listener(&mut conn, 2, "shutdown").get("result").is_some());
    assert_eq!(wait_exit(&mut server.0, Duration::from_secs(20)), Some(0));

    // Closing its stdin stops it too: it never outlives its parent.
    let mut server = spawn();
    drop(connect());
    drop(server.0.stdin.take());
    assert_eq!(wait_exit(&mut server.0, Duration::from_secs(20)), Some(0));

    let wrong = if cfg!(windows) { "unix:///tmp/portos.sock" } else { "pipe://portos" };
    for listen in [wrong, "tcp://127.0.0.1:1"] {
        assert_eq!(run(h, &["app-server", "--listen", listen]).status.code(), Some(2), "{listen}");
    }
}

#[test]
fn m06_concurrent_daemons_have_one_owner() {
    let th = home_with_lights();
    let h = th.home.root();
    let mut kids: Vec<Guard> = (0..3)
        .map(|_| Guard(portos(h).arg("daemon").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()))
        .collect();
    // Wait until one daemon answers and the other two have given up.
    let deadline = Instant::now() + Duration::from_secs(20);
    let (mut refused, mut running) = (vec![], vec![]);
    loop {
        refused.clear();
        running.clear();
        for (i, k) in kids.iter_mut().enumerate() {
            match k.0.try_wait().unwrap() {
                Some(s) => refused.push(s.code()),
                None => running.push(i),
            }
        }
        let answering = portos(h).args(["--no-ephemeral", "status"]).output().unwrap().status.success();
        if answering && refused.len() == 2 {
            break;
        }
        assert!(Instant::now() < deadline, "expected one owner and two refusals; exited with {refused:?}, answering: {answering}");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(refused, [Some(5), Some(5)]);
    assert!(run(h, &["stop"]).status.success());
    assert_eq!(wait_exit(&mut kids[running[0]].0, Duration::from_secs(20)), Some(0));
}

#[test]
fn m02_m03_app_server_speaks_the_local_api_on_stdio() {
    let th = home_with_lights();
    let h = th.home.root();
    let mut s = Stdio2::spawn(h, &["app-server", "--listen", "stdio://"]);
    let init = s.call("initialize", json!({"clientInfo": {"name": "test"}}));
    assert_eq!(init["result"]["protocolVersion"], 1);
    let routes = s.call("endpoints/list", Value::Null);
    assert_eq!(routes["result"]["routes"].as_array().unwrap().len(), 2);
    let d = s.call("message/dispatch", json!({"target": "Kitchen", "message": "power/turn-off"}));
    assert_eq!(d["result"]["outcome"], "completed");
    let e = s.call("message/dispatch", json!({"target": "Kitchen", "message": "power/turn-off", "origin": "cloud"}));
    assert_eq!(e["error"]["code"], -32602);
    // No IPC listener: the home looks daemon-less but owned.
    assert_eq!(run(h, &["--no-ephemeral", "status"]).status.code(), Some(4));
    assert!(s.call("shutdown", Value::Null)["result"].is_object());
    assert_eq!(wait_exit(&mut s.child.0, Duration::from_secs(20)), Some(0));

    // M03: closing stdin also ends it, and the home is reusable.
    let mut s = Stdio2::spawn(h, &["app-server"]);
    s.call("initialize", json!({}));
    drop(s.stdin.take());
    assert_eq!(wait_exit(&mut s.child.0, Duration::from_secs(20)), Some(0));
    assert!(run(h, &["devices", "list"]).status.success());

    // A host that writes its requests and closes stdin at once still gets
    // every answer before the app-server exits.
    let mut s = Stdio2::spawn(h, &["app-server"]);
    s.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}));
    s.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "message/dispatch", "params": {"target": "Kitchen", "message": "power/turn-on"}}));
    drop(s.stdin.take());
    assert_eq!(wait_exit(&mut s.child.0, Duration::from_secs(20)), Some(0));
    let answers: Vec<Value> = s.lines.iter().map(|l| serde_json::from_str(&l).unwrap()).collect();
    let dispatch = answers.iter().find(|v| v["id"] == 2).expect("the dispatch is answered");
    assert_eq!(dispatch["result"]["outcome"], "completed");
    assert!(answers.iter().any(|v| v["id"] == 1), "initialize is answered");
}

#[test]
fn mcp_controls_devices_for_an_mcp_client() {
    let th = home_with_lights();
    let h = th.home.root();
    let mut s = Stdio2::spawn(h, &["mcp"]);
    let init =
        s.call("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}));
    assert_eq!(init["result"]["serverInfo"]["name"], "portos");
    s.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let tools = s.call("tools/list", json!({}));
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 3);
    let q = s.call("tools/call", json!({"name": "endpoint_query", "arguments": {"query": "living"}}));
    let routes = &q["result"]["structuredContent"]["routes"];
    assert_eq!(routes.as_array().unwrap().len(), 1);
    let id = routes[0]["localRouteId"].as_str().unwrap().to_owned();
    let c = s.call("tools/call", json!({"name": "control", "arguments": {"target": id, "message": "power/turn-off"}}));
    assert_eq!(c["result"]["isError"], false);
    assert_eq!(c["result"]["structuredContent"]["outcome"], "completed");
    let show = s.call("tools/call", json!({"name": "endpoint_show", "arguments": {"target": "Living room"}}));
    assert_eq!(show["result"]["structuredContent"]["attributes"]["power"], "off");
    drop(s.stdin.take());
    assert_eq!(wait_exit(&mut s.child.0, Duration::from_secs(20)), Some(0));
}

#[test]
fn log_level_in_portos_toml_sets_the_default_filter() {
    let th = TestHome::new();
    let mcp_stderr = || {
        // stdin closes at once, so `portos mcp` starts, logs and exits.
        let out = portos(th.home.root()).env_remove("PORTOS_LOG").arg("mcp").stdin(Stdio::null()).output().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        stderr(&out)
    };
    assert!(mcp_stderr().contains("serving on stdio"), "info is the default");
    let cfg = th.home.config_file();
    let text = std::fs::read_to_string(&cfg).unwrap();
    std::fs::write(&cfg, text.replace("log_level = \"info\"", "log_level = \"error\"")).unwrap();
    assert!(!mcp_stderr().contains("serving on stdio"), "log_level = error hides info lines");
}
