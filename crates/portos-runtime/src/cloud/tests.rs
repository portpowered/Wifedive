use serde_json::json;

use super::*;

#[test]
fn only_catalog_attributes_of_the_routes_interfaces_are_sent() {
    let ns = |i: &str| format!("{CAPABILITY_PREFIX}{i}");
    let shared = crate::SharedAttributes {
        route: "r1".into(),
        interfaces: vec![ns("power"), ns("speaker")],
        attributes: serde_json::from_value(json!({
            "power": {"value": "ON"}, "volume": 5, "speaker/muted": true,
            "brightness": 5, "power/state": "on", "speaker/power": 1, "vendor": 1,
        }))
        .unwrap(),
        sampled_at: [
            ("power", "2026-12-03T00:00:00.000Z"),
            ("volume", "2026-12-03T00:00:00.000Z"),
            ("speaker/muted", "2026-12-03T00:00:00.000Z"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect(),
    };
    let sent: Vec<(String, Option<String>)> = events(&shared, "r1", &shared.interfaces)
        .into_iter()
        .map(|e| match e {
            portos_cloud::Event::Attribute { route, name, sampled_at, .. } => {
                assert_eq!(route, "r1");
                (name, sampled_at)
            }
            other => panic!("{other:?}"),
        })
        .collect();
    let at = Some("2026-12-03T00:00:00.000Z".to_owned());
    assert_eq!(sent, [("power/power".into(), at.clone()), ("speaker/muted".into(), at.clone()), ("speaker/volume".into(), at)]);
    // Only the declared interfaces' attributes.
    let declared = events(&shared, "r1", &[ns("speaker")]);
    assert_eq!(declared.len(), 2);
    assert!(
        declared
            .iter()
            .all(|e| matches!(e, portos_cloud::Event::Attribute { name, sampled_at: Some(_), .. } if name.starts_with("speaker/")))
    );
}

fn route(types: &[&str], interfaces: &[&str], attributes: Value) -> Route {
    Route {
        local_route_id: "local:i:cast:cast/tv".into(),
        instance_id: "cast".into(),
        plugin_id: "google-cast".into(),
        native_id: "cast/tv".into(),
        display_name: "Living Room TV".into(),
        interfaces: interfaces
            .iter()
            .map(|i| portos_domain::InterfaceRef { name: format!("{CAPABILITY_PREFIX}{i}"), version: "1.0".into(), ..Default::default() })
            .collect(),
        availability: portos_domain::Availability::Ready,
        attributes: serde_json::from_value(attributes).unwrap(),
        ontological_types: types.iter().map(|t| (*t).to_owned()).collect(),
        manufacturer: None,
        model: None,
        mac_addresses: Vec::new(),
    }
}

#[test]
fn shared_routes_are_declared_in_a_profile_of_the_device_plugin() {
    let tv =
        route(&["TELEVISION"], &["speaker", "media-player"], json!({"volume": {"value": 20}, "playback-state": {"value": "IDLE"}, "x": 1}));
    assert_eq!(
        declaration(&tv).unwrap(),
        json!({
            "associatedPluginRouteId": cloud_route_id("local:i:cast:cast/tv"),
            "name": {"type": "PLAIN", "value": "Living Room TV"},
            "ontologicalTypes": ["TELEVISION"],
            "pluginProfileId": "media",
            "interfaces": [
                {"name": format!("{CAPABILITY_PREFIX}speaker"), "version": "1.0"},
                {"name": format!("{CAPABILITY_PREFIX}media-player"), "version": "1.0"},
            ],
        })
    );

    // A manufacturer and model the device reports go along; blank ones do not.
    let tv = Route { manufacturer: Some(" ".into()), model: Some("BRAVIA 4K VH2".into()), ..tv };
    let declared = declaration(&tv).unwrap();
    assert_eq!((declared.get("manufacturer"), &declared["model"]), (None, &json!({"type": "PLAIN", "value": "BRAVIA 4K VH2"})));

    // The computer: only the interfaces its profile admits.
    let computer = declaration(&route(&["COMPUTER"], &["snapshot", "computer-use", "power"], json!({}))).unwrap();
    assert_eq!(computer["pluginProfileId"], "computer");
    assert_eq!(
        computer["interfaces"],
        json!([
            {"name": format!("{CAPABILITY_PREFIX}snapshot"), "version": "1.0"},
            {"name": format!("{CAPABILITY_PREFIX}computer-use"), "version": "1.0"},
        ])
    );

    // The RTC receiver: a computer that takes WebRTC sessions, with what it sends and receives.
    let mut receiver = route(&["COMPUTER"], &["rtc-session"], json!({}));
    receiver.interfaces[0].configuration = serde_json::from_value(json!({"iceMode": "FULL_OFFER"})).unwrap();
    let receiver = declaration(&receiver).unwrap();
    assert_eq!(receiver["pluginProfileId"], "computer");
    assert_eq!(
        receiver["interfaces"],
        json!([{"name": format!("{CAPABILITY_PREFIX}rtc-session"), "version": "1.0", "configuration": {"iceMode": "FULL_OFFER"}}])
    );

    // Without a fitting type, the interfaces pick the profile and its first type.
    let speaker = declaration(&route(&["LIGHT"], &["speaker"], json!({}))).unwrap();
    assert_eq!((speaker["pluginProfileId"].as_str(), &speaker["ontologicalTypes"]), (Some("media"), &json!(["SPEAKER"])));

    // A printer: its kind picks the profile, though connectivity alone would not.
    let printer = declaration(&route(&["PRINTER"], &["connectivity"], json!({}))).unwrap();
    assert_eq!((printer["pluginProfileId"].as_str(), &printer["ontologicalTypes"]), (Some("printer"), &json!(["PRINTER"])));
    assert_eq!(printer["interfaces"], json!([{"name": format!("{CAPABILITY_PREFIX}connectivity"), "version": "1.0"}]));

    // A printer that may not print: some of its messages, and what it accepts.
    let mut printer = route(&["PRINTER"], &["printer", "connectivity"], json!({}));
    printer.interfaces[0].messages = Some(vec!["get-job".into(), "cancel-job".into()]);
    printer.interfaces[0].configuration = serde_json::from_value(json!({"supportedDocumentTypes": ["image/jpeg"]})).unwrap();
    assert_eq!(
        declaration(&printer).unwrap()["interfaces"],
        json!([
            {
                "name": format!("{CAPABILITY_PREFIX}printer"),
                "version": "1.0",
                "messages": ["get-job", "cancel-job"],
                "configuration": {"supportedDocumentTypes": ["image/jpeg"]},
            },
            {"name": format!("{CAPABILITY_PREFIX}connectivity"), "version": "1.0"},
        ])
    );

    // A light fits no profile yet.
    assert!(declaration(&route(&["LIGHT"], &["power", "brightness"], json!({}))).is_none());
    assert!(declaration(&route(&[], &["connectivity"], json!({}))).is_none(), "connectivity alone picks no profile");
}

#[test]
fn pairing_sends_the_installation_id_and_a_bounded_name() {
    let p = pairing("7d2e4f60-1a3b-4c5d-8e9f-0a1b2c3d4e5f", "port1/systems/zero/plugins/x", Some(format!(" {} ", "é".repeat(70)))).unwrap();
    assert_eq!((p.device_id.as_str(), p.model.as_str()), ("7d2e4f60-1a3b-4c5d-8e9f-0a1b2c3d4e5f", "Port OS Desktop"));
    assert_eq!(p.device_name.unwrap().chars().count(), 64);
    assert_eq!(pairing("i", "port1/systems/zero/plugins/x", Some("  ".into())).unwrap().device_name, None);
    assert!(pairing("i", "", None).is_none(), "an empty plugin ID turns pairing off");
}

#[test]
fn route_ids_port_os_cloud_refuses_are_replaced_by_a_stable_digest() {
    let fits = "local:0b7c6e0e-8d3b-4c1e-9a52-3f1d2e4b5a69:hue-home:light.1";
    assert_eq!(cloud_route_id(fits), fits);
    let cast = "local:0b7c6e0e-8d3b-4c1e-9a52-3f1d2e4b5a69:cast:cast/5fbcb5064e9bb44467f9b9657e048126";
    let id = cloud_route_id(cast);
    assert_eq!(id, cloud_route_id(cast), "stable");
    assert_ne!(id, cloud_route_id(&cast.replace("5f", "6f")));
    assert!(id.starts_with("h:") && id.len() == 42, "{id}");
    for bad in [" x", "x y", "x@y", "-x", &"x".repeat(129)] {
        assert!(cloud_route_id(bad).starts_with("h:"), "{bad}");
    }
    assert_eq!(cloud_route_id(&"x".repeat(128)), "x".repeat(128));
}

#[test]
fn the_state_after_a_command_is_its_interfaces_catalog_attributes() {
    let tv = route(&["TELEVISION"], &["speaker", "media-player"], json!({}));
    let attributes = serde_json::from_value(json!({
        "volume": {"value": 20}, "speaker/muted": {"value": false}, "playback-state": {"value": "PLAYING"}, "vendor": 1,
    }))
    .unwrap();
    let at = "2026-12-03T00:00:00.000Z";
    let read = BTreeMap::from([("volume".to_owned(), at.to_owned())]);
    assert_eq!(
        interface_state(&tv, &format!("{CAPABILITY_PREFIX}speaker"), &attributes, &read),
        [
            json!({"name": "speaker/muted", "value": {"value": false}}),
            json!({"name": "speaker/volume", "value": {"value": 20}, "sampledAt": at}),
        ]
    );
    assert_eq!(
        interface_state(&tv, &format!("{CAPABILITY_PREFIX}media-player"), &attributes, &read),
        [json!({"name": "media-player/playback-state", "value": {"value": "PLAYING"}})]
    );
    assert_eq!(interface_state(&tv, &format!("{CAPABILITY_PREFIX}power"), &attributes, &read), Vec::<Value>::new());
}
