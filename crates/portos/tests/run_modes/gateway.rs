use super::cloud::set_device_client;
use super::*;

/// The declaration of `route` in the route-discovery report posted to
/// `/messages`, which must be for this home's installation.
/// Whether the attribute report `m` gives `value` as the first attribute of
/// `route`, with when the desktop read it (`sampledAt`).
fn reports(m: &Value, route: &str, value: &Value) -> bool {
    let item = &m["payload"]["items"][0];
    item["associatedPluginRouteId"] == route && item["attributes"][0]["value"] == *value && item["attributes"][0]["sampledAt"].is_string()
}

fn declared_route(service: &FakeTokenService, home: &Path, route: &str) -> Value {
    let installation: Value =
        serde_json::from_str(&std::fs::read_to_string(home.join("state").join("installation.json")).unwrap()).unwrap();
    let declaration = wait_for(Duration::from_secs(20), "the route declaration", || {
        service.messages().into_iter().find(|m| m["header"]["name"] == "route-discovery-report")
    });
    assert_eq!(declaration["target"], json!({"type": "ROUTE", "value": installation["installationId"]}), "{declaration}");
    let declared = declaration["payload"]["routes"].as_array().unwrap().iter().find(|r| r["associatedPluginRouteId"] == route).cloned();
    declared.unwrap_or_else(|| panic!("{route} is not declared: {declaration}"))
}

/// M3 end to end: the daemon holds the gateway connection for a linked
/// home, declares the published routes and reports their state, runs a
/// command the gateway sends to a published route through the local
/// policy, posts the reply to `/messages`, and drops the connection on
/// `cloud unlink`. One-shot commands never connect.
#[test]
fn m03_the_daemon_holds_the_gateway_connection_and_answers_commands() {
    let th = home_with_lights();
    let h = th.home.root();
    let service = FakeTokenService::start();
    service.configure(&th);
    let gateway = FakeGateway::start();
    gateway.configure(&th);
    set_device_client(&th, true, None);
    th.add_mock_instance(
        "lights",
        "[config]
event_on_dispatch = \"power/changed\"
speaker = true
",
    );
    assert!(run(h, &["cloud", "publish", "lights"]).status.success());
    let dir = th.home.private_dir().join("cloud");
    std::fs::create_dir_all(&dir).unwrap();
    let token = device_token();
    let seed = format!("{}=", "A".repeat(43));
    let grant = json!({"accessToken": token, "refreshToken": "secret-rt", "expiresAt": 4_102_444_800u64, "scope": "endpoint:read", "dpopSeed": seed});
    std::fs::write(dir.join("grant.json"), grant.to_string()).unwrap();

    // A one-shot command does not take the connection from a daemon.
    assert!(serde_json::from_slice::<Value>(&run(h, &["--json", "cloud", "status"]).stdout).unwrap().get("connection").is_none());
    assert_eq!(gateway.upgrades(), [], "a one-shot command connected");

    let _daemon = start_daemon(h);
    let upgrade = wait_for(Duration::from_secs(20), "the upgrade", || gateway.upgrades().into_iter().next());
    assert_eq!(upgrade.path, format!("/devices/{}", FAKE_AUTH_LINK.replace('/', "%2F")));
    assert!(upgrade.authorization == Some(format!("Bearer {token}")), "the gateway received the fixture authorization");
    let v = wait_for(Duration::from_secs(20), "online", || {
        let v: Value = serde_json::from_slice(&run(h, &["--json", "cloud", "status"]).stdout).ok()?;
        (v["connection"] == "online").then_some(v)
    });
    assert_eq!(v["state"], "linked-online", "{v}");

    let id = check_gateway_route(&service, h);
    check_gateway_messages(&service, &gateway, &id, &token);
    check_gateway_lifecycle(&th, &service, &gateway, &token);
}

fn check_gateway_route(service: &FakeTokenService, h: &Path) -> String {
    let routes: Value = serde_json::from_slice(&run(h, &["--no-ephemeral", "--json", "devices", "list"]).stdout).unwrap();
    let kitchen = routes["routes"].as_array().unwrap().iter().find(|r| r["displayName"] == "Kitchen").expect("the Kitchen route");
    let id = kitchen["localRouteId"].as_str().unwrap().to_owned();
    // The shared routes are declared for the paired device (this
    // installation), in the profile that fits them.
    let declared = declared_route(service, h, &id);
    assert_eq!(declared["pluginProfileId"], "media");
    assert_eq!(declared["ontologicalTypes"], json!(["SPEAKER"]));
    assert_eq!(declared["name"], json!({"type": "PLAIN", "value": "Kitchen"}));
    assert_eq!(
        declared["interfaces"],
        json!([{"name": "port1/systems/zero/capability-interfaces/speaker", "version": "1.0"}]),
        "no messages or attributes: the profile's full support"
    );
    id
}

fn check_gateway_messages(service: &FakeTokenService, gateway: &FakeGateway, id: &str, token: &str) {
    // Their state goes up as attribute reports of the declared interfaces:
    // every route's last known values on connect, then each change, all with sampledAt.
    let report = |muted: bool| {
        service.messages().into_iter().find(|m| {
            let attribute = &m["payload"]["items"][0]["attributes"][0];
            m["header"]["name"] == "attribute-report"
                && m["target"]["value"] == id
                && attribute["name"] == "muted"
                && attribute["value"] == json!({ "value": muted })
        })
    };
    let snapshot = wait_for(Duration::from_secs(20), "the snapshot", || report(false));
    assert!(reports(&snapshot, id, &json!({"value": false})), "{snapshot}");
    assert_eq!(snapshot["payload"]["items"][0]["attributes"][0]["namespace"], "port1/systems/zero/capability-interfaces/speaker");
    assert!(
        !service.messages().iter().any(|m| m["payload"]["items"][0]["attributes"][0]["name"] == "power"),
        "power is not a declared interface"
    );
    gateway.send_command("cmd-1", id, "power/turn-off", &json!({}));
    let replied = |command: &str| service.messages().into_iter().find(|m| m["context"]["correlationToken"] == command);
    let reply = wait_for(Duration::from_secs(20), "the reply", || replied("cmd-1"));
    assert_eq!(reply["target"], json!({"type": "ROUTE", "value": id}), "{reply}");
    // No response message of its own: the reply is the power interface's state after the command.
    assert_eq!(reply["header"]["name"], "attribute-report", "{reply}");
    assert!(reports(&reply, id, &json!({"value": "off"})), "{reply}");
    let change = wait_for(Duration::from_secs(20), "the change event", || report(true));
    assert!(reports(&change, id, &json!({"value": true})), "{change}");
    // An event the plugin publishes goes up the same way, under its name.
    let event = wait_for(Duration::from_secs(20), "the published event", || {
        service.messages().into_iter().find(|m| m["header"]["name"] == "changed" && m["target"]["value"] == id)
    });
    assert_eq!(event["payload"], json!({"on": false}), "{event}");
    let post = service.requests().into_iter().find(|r| r.path == "/messages").unwrap();
    assert!(post.authorization == Some(format!("Bearer {token}")), "the service received the fixture authorization");
    assert!(post.idempotency_key.is_some());

    // A route the cloud does not know by its local ID is an error reply.
    gateway.send_command("cmd-2", "Kitchen", "power/turn-off", &json!({}));
    let reply = wait_for(Duration::from_secs(20), "the error reply", || replied("cmd-2"));
    assert_eq!(reply["header"]["name"], "error-dispatch", "{reply}");
    assert_eq!(reply["payload"]["error"]["family"], "ENDPOINT_NOT_FOUND", "{reply}");
}

fn check_gateway_lifecycle(th: &TestHome, service: &FakeTokenService, gateway: &FakeGateway, token: &str) {
    let h = th.path();
    // Turning the device client off drops the connection; on again reconnects.
    let connection = || -> Option<Value> {
        let v: Value = serde_json::from_slice(&run(h, &["--json", "cloud", "status"]).stdout).ok()?;
        Some(v["connection"].clone())
    };
    set_device_client(th, false, None);
    wait_for(Duration::from_secs(20), "disabled", || (connection()? == "disabled" && !gateway.is_open()).then_some(()));
    set_device_client(th, true, None);
    wait_for(Duration::from_secs(20), "a second upgrade", || (gateway.upgrades().len() == 2).then_some(()));
    wait_for(Duration::from_secs(20), "online again", || (connection()? == "online").then_some(()));

    let o = run(h, &["--json", "cloud", "unlink"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(serde_json::from_slice::<Value>(&o.stdout).unwrap()["wasLinked"], true);
    wait_for(Duration::from_secs(20), "the connection to close", || (!gateway.is_open()).then_some(()));
    assert!(service.requests().iter().any(|r| r.path == "/auth/revoke"));
    let v: Value = serde_json::from_slice(&run(h, &["--json", "cloud", "status"]).stdout).unwrap();
    assert_eq!(v["linked"], false);
    for o in [run(h, &["cloud", "status"]), run(h, &["status"])] {
        assert!(!stdout(&o).contains(token) && !stderr(&o).contains(token));
    }
}

/// M3: a new link is paired with Port OS Cloud's Port OS Device plugin
/// before the daemon connects. The exchange is made with the link's access
/// token and the installation ID; the refreshed token carries the auth link
/// the gateway connection uses.
#[test]
fn m03_a_new_link_is_paired_before_it_connects() {
    let th = home_with_lights();
    let h = th.home.root();
    let service = FakeTokenService::start();
    service.configure(&th);
    service.set_paired_access_token(&device_token());
    let gateway = FakeGateway::start();
    gateway.configure(&th);
    set_device_client(&th, true, None);
    let dir = th.home.private_dir().join("cloud");
    std::fs::create_dir_all(&dir).unwrap();
    let seed = format!("{}=", "A".repeat(43));
    let grant = json!({"accessToken": "at-unpaired", "refreshToken": "rt-unpaired", "expiresAt": 4_102_444_800u64, "scope": "endpoint:read", "dpopSeed": seed});
    std::fs::write(dir.join("grant.json"), grant.to_string()).unwrap();

    let _daemon = start_daemon(h);
    let upgrade = wait_for(Duration::from_secs(20), "the upgrade", || gateway.upgrades().into_iter().next());
    assert!(upgrade.authorization == Some(format!("Bearer {}", device_token())), "connected with the paired token");

    let requests = service.requests();
    let exchange = requests.iter().position(|r| r.path == "/plugin-auth-code-exchanges").expect("the pairing exchange");
    let refresh = requests.iter().position(|r| r.form.get("grant_type").map(String::as_str) == Some("refresh_token"));
    assert!(refresh.is_some_and(|r| r > exchange), "a refresh follows the exchange");
    let exchange = &requests[exchange];
    assert!(exchange.authorization.as_deref() == Some("Bearer at-unpaired"), "the exchange used the unpaired token");
    assert!(exchange.idempotency_key.is_some());
    let installation: Value = serde_json::from_str(&std::fs::read_to_string(h.join("state").join("installation.json")).unwrap()).unwrap();
    let body: Value = serde_json::from_str(&exchange.body).unwrap();
    assert_eq!(body["principalId"], "~self");
    assert_eq!(body["pluginId"], "port1/systems/zero/plugins/ba3ab3a3-c7ea-4eaa-90a7-4ecd28fe856f");
    let data = &body["pluginAuthenticationData"];
    assert_eq!((&data["deviceId"], &data["model"]), (&installation["installationId"], &json!("Port OS Desktop")), "{body}");
    assert_eq!(requests.iter().filter(|r| r.path == "/plugin-auth-code-exchanges").count(), 1);
}
