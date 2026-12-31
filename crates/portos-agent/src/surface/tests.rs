//! The surface model: show, update, close, get, clicks, and what is refused.

#![allow(clippy::unwrap_used)]

use super::*;

fn reason(e: &RpcError) -> &str {
    e.data.as_ref().and_then(|d| d["reason"].as_str()).unwrap_or_default()
}

/// The kitchen light's card: a status bound to the data model and a button.
fn kitchen() -> Value {
    json!({"surfaceId": "kitchen", "a2ui": [{"version": "1.0", "createSurface": {
        "surfaceId": "kitchen", "catalogId": catalog::BASIC_CATALOG,
        "components": [
            {"id": "root", "component": "Card", "child": "body"},
            {"id": "body", "component": "Column", "children": ["title", "status", "off"]},
            {"id": "title", "component": "Text", "text": "## Kitchen light"},
            {"id": "status", "component": "Text", "text": {"@path": "/light/status"}},
            {"id": "off", "component": "Button", "child": "off-label", "variant": "primary",
                "action": {"event": {"name": "turn-off", "context": {"device": "kitchen", "was": {"@path": "/light/status"}}}}},
            {"id": "off-label", "component": "Text", "text": "Turn off"},
        ],
        "dataModel": {"light": {"status": "On"}}}}]})
}

fn update(messages: Value) -> Value {
    json!({"surfaceId": "kitchen", "a2ui": messages})
}

#[test]
fn shows_updates_and_closes() {
    let s = Surfaces::new();
    let page = s.watch();
    assert_eq!(*page.borrow(), Value::Null);
    assert_eq!(s.show(&kitchen()).unwrap(), 1);
    let shown = page.borrow().clone();
    assert_eq!(shown["surfaceId"], "kitchen");
    assert_eq!(shown["sequence"], 1);
    assert_eq!(shown["visible"], true);
    assert_eq!(shown["components"].as_array().unwrap().len(), 6);
    assert_eq!(shown["components"][0]["id"], "root");

    let seq = s
        .update(&update(json!([
            {"version": "1.0", "updateDataModel": {"surfaceId": "kitchen", "path": "/light/status", "value": "Off"}},
            {"version": "1.0", "updateComponents": {"surfaceId": "kitchen",
                "components": [{"id": "title", "component": "Text", "text": "## Kitchen"}]}},
        ])))
        .unwrap();
    assert_eq!(seq, 2);
    let got = s.get(&json!({})).unwrap();
    assert_eq!(got["sequence"], 2);
    assert_eq!(got["dataModel"], json!({"light": {"status": "Off"}}));
    assert_eq!(got["components"][2]["text"], "## Kitchen", "replaced in place");
    assert_eq!(got["display"]["viewingDistance"], "TEN_FOOT");
    assert_eq!(page.borrow()["sequence"], 2);

    s.close(&json!({"surfaceId": "kitchen"})).unwrap();
    assert_eq!(*page.borrow(), Value::Null);
    let none = s.get(&Value::Null).unwrap();
    assert_eq!(none["surfaceId"], Value::Null);
    assert_eq!(none["sequence"], 0);
    assert_eq!(none["components"], json!([]));
}

#[test]
fn a_new_show_replaces_the_surface() {
    let s = Surfaces::new();
    s.show(&kitchen()).unwrap();
    let other = json!({"surfaceId": "hello", "a2ui": [{"version": "1.0", "createSurface": {"surfaceId": "hello",
        "catalogId": catalog::BASIC_CATALOG, "components": [{"id": "root", "component": "Text", "text": "Hi"}]}}]});
    assert_eq!(s.show(&other).unwrap(), 1);
    assert_eq!(s.get(&json!({})).unwrap()["surfaceId"], "hello");
    assert_eq!(s.get(&json!({"surfaceId": "kitchen"})).unwrap()["surfaceId"], Value::Null);
    let e = s.update(&update(json!([{"version": "1.0", "updateDataModel": {"surfaceId": "kitchen", "value": {}}}]))).unwrap_err();
    assert_eq!((e.code, reason(&e)), (error_codes::CONFLICT, SURFACE_NOT_HELD));
    let e = s.close(&json!({"surfaceId": "kitchen"})).unwrap_err();
    assert_eq!((e.code, reason(&e)), (error_codes::CONFLICT, SURFACE_NOT_HELD));
}

#[test]
fn refusals_are_typed_and_change_nothing() {
    let s = Surfaces::new();
    s.show(&kitchen()).unwrap();
    let before = s.get(&json!({})).unwrap();
    let bad_component = update(json!([{"version": "1.0", "updateComponents": {"surfaceId": "kitchen",
        "components": [{"id": "status", "component": "TextField", "label": "PIN 1234"}]}}]));
    let e = s.update(&bad_component).unwrap_err();
    assert_eq!(e.code, error_codes::INVALID_PARAMS);
    assert_eq!(e.kind(), Some("INVALID_PARAMS"));
    assert_eq!(reason(&e), UNSUPPORTED_COMPONENT);
    assert_eq!(e.data.as_ref().unwrap()["component"], "status");
    assert!(e.message.starts_with("a2ui[0]: component status"), "{}", e.message);
    assert!(!e.message.contains("1234"), "{}", e.message);
    assert_eq!(s.get(&json!({})).unwrap(), before, "a refused update changes nothing");

    for (body, why) in [
        (
            update(
                json!([{"version": "1.0", "updateComponents": {"surfaceId": "other", "components": [{"id": "x", "component": "Divider"}]}}]),
            ),
            "target",
        ),
        (update(json!([{"version": "1.0", "deleteSurface": {"surfaceId": "kitchen"}}])), "deleteSurface"),
        (update(json!([{"version": "0.9", "updateDataModel": {"surfaceId": "kitchen", "value": 1}}])), "version"),
        (update(json!([{"version": "1.0", "updateDataModel": {"surfaceId": "kitchen", "path": "/light"}}])), "no value"),
        (update(json!([{"version": "1.0", "updateDataModel": {"surfaceId": "kitchen", "path": "light", "value": 1}}])), "pointer"),
        (update(json!([{"version": "1.0", "createSurface": {"surfaceId": "kitchen", "catalogId": catalog::BASIC_CATALOG}}])), "create"),
        (
            update(json!([{"version": "1.0", "updateComponents": {"surfaceId": "kitchen",
                "components": [{"id": "body", "component": "Column", "children": ["title", "ghost"]}]}}])),
            "missing child",
        ),
        (
            update(json!([{"version": "1.0", "updateComponents": {"surfaceId": "kitchen",
                "components": [{"id": "off-label", "component": "Card", "child": "root"}]}}])),
            "cycle",
        ),
        (
            update(json!([{"version": "1.0", "updateComponents": {"surfaceId": "kitchen",
                "components": [{"id": "body", "component": "Column", "children": ["title", "title"]}]}}])),
            "two parents",
        ),
        (
            update(json!([{"version": "1.0", "updateComponents": {"surfaceId": "kitchen",
                "components": [{"id": "off-label", "component": "Button", "child": "title", "action": {"event": {"name": "x"}}}]}}])),
            "button in a button",
        ),
        (update(json!([])), "empty"),
        (json!({"surfaceId": "kitchen", "a2ui": [], "extra": 1}), "extra key"),
        (json!({"surfaceId": "-bad", "a2ui": [{}]}), "surface id"),
    ] {
        let e = s.update(&body).unwrap_err();
        assert_eq!(e.code, error_codes::INVALID_PARAMS, "{why}: {}", e.message);
        assert_eq!(reason(&e), A2UI_INVALID, "{why}: {}", e.message);
    }
    assert_eq!(s.get(&json!({})).unwrap(), before);
}

#[test]
fn show_needs_create_surface_and_a_root() {
    let s = Surfaces::new();
    let no_create = json!({"surfaceId": "a", "a2ui": [{"version": "1.0", "updateComponents": {"surfaceId": "a",
        "components": [{"id": "root", "component": "Divider"}]}}]});
    assert_eq!(reason(&s.show(&no_create).unwrap_err()), A2UI_INVALID);
    let no_root = json!({"surfaceId": "a", "a2ui": [{"version": "1.0", "createSurface": {"surfaceId": "a",
        "catalogId": catalog::BASIC_CATALOG, "components": [{"id": "top", "component": "Divider"}]}}]});
    assert!(s.show(&no_root).unwrap_err().message.contains("root"));
    let bad_catalog = json!({"surfaceId": "a", "a2ui": [{"version": "1.0", "createSurface": {"surfaceId": "a",
        "catalogId": "https://example.com/catalog.json", "components": [{"id": "root", "component": "Divider"}]}}]});
    assert_eq!(reason(&s.show(&bad_catalog).unwrap_err()), A2UI_INVALID);
    // The root may come in a later message of the same call.
    let later = json!({"surfaceId": "a", "a2ui": [
        {"version": "1.0", "createSurface": {"surfaceId": "a", "catalogId": catalog::TV_CATALOG}},
        {"version": "1.0", "updateComponents": {"surfaceId": "a", "components": [
            {"id": "root", "component": "Timer", "mode": "COUNTDOWN", "endsAt": "2026-12-11T19:00:00Z"}]}}]});
    assert_eq!(s.show(&later).unwrap(), 1);
    assert_eq!(s.get(&Value::Null).unwrap()["surfaceId"], "a");
}

#[test]
fn sizes_are_capped() {
    let s = Surfaces::new();
    let big = "x".repeat(MAX_PAYLOAD);
    let e = s
        .show(&json!({"surfaceId": "a", "a2ui": [{"version": "1.0", "createSurface": {"surfaceId": "a",
            "catalogId": catalog::BASIC_CATALOG, "components": [{"id": "root", "component": "Text", "text": big}]}}]}))
        .unwrap_err();
    assert_eq!((e.code, reason(&e)), (error_codes::INVALID_PARAMS, A2UI_TOO_LARGE));

    s.show(&kitchen()).unwrap();
    let chunk = "y".repeat(MAX_PAYLOAD - 200);
    let grow = update(json!([{"version": "1.0", "updateDataModel": {"surfaceId": "kitchen", "path": "/note", "value": chunk}}]));
    s.update(&grow).unwrap();
    let e = s.update(&grow).unwrap_err();
    assert_eq!((e.code, reason(&e)), (error_codes::CONFLICT, SURFACE_TOO_LARGE));
}

#[test]
fn a_click_reads_the_held_action() {
    let s = Surfaces::new();
    assert_eq!(s.action("kitchen", "off"), Err(Stale::Surface));
    s.show(&kitchen()).unwrap();
    let text = s.action("kitchen", "off").unwrap();
    assert_eq!(
        text,
        "Screen action turn-off on surface kitchen. Context: {\"device\":\"kitchen\",\"was\":\"On\"}. \
         Screen data: {\"light\":{\"status\":\"On\"}}"
    );
    assert_eq!(s.action("kitchen", "status"), Err(Stale::Button), "not a button");
    assert_eq!(s.action("kitchen", "nope"), Err(Stale::Button));
    assert_eq!(s.action("other", "off"), Err(Stale::Surface));
}

#[test]
fn a_click_text_stays_short() {
    let s = Surfaces::new();
    s.show(&kitchen()).unwrap();
    let chunk = "z".repeat(3000);
    s.update(&update(json!([{"version": "1.0", "updateDataModel": {"surfaceId": "kitchen", "path": "/big", "value": chunk}}]))).unwrap();
    let text = s.action("kitchen", "off").unwrap();
    assert!(text.ends_with("Screen data: too large to include."), "{text}");
    assert!(text.chars().count() <= MAX_ACTION_TEXT);
}

#[test]
fn hiding_keeps_the_surface() {
    let s = Surfaces::new();
    s.show(&kitchen()).unwrap();
    s.hide("kitchen").unwrap();
    let got = s.get(&json!({})).unwrap();
    assert_eq!((got["surfaceId"].as_str(), got["visible"].as_bool()), (Some("kitchen"), Some(false)));
    assert_eq!(s.hide("other"), Err(Stale::Surface));
    assert_eq!(s.show(&kitchen()).unwrap(), 1);
    assert_eq!(s.get(&json!({})).unwrap()["visible"], true, "a new show is visible again");
}

#[test]
fn the_configuration_lists_what_the_page_draws() {
    let c = configuration();
    assert_eq!(c["catalogVersion"], "1.0");
    assert_eq!(c["catalogIds"], json!([catalog::BASIC_CATALOG, catalog::TV_CATALOG]));
    assert_eq!(c["maxPayloadBytes"], MAX_PAYLOAD);
    let names = c["supportedComponents"].as_array().unwrap();
    assert!(names.contains(&json!("Button")) && names.contains(&json!("Timer")), "{names:?}");
    let all = components();
    assert_eq!(all["components"].as_array().unwrap().len(), names.len());
    for key in ["widthPx", "heightPx", "widthDp", "heightDp", "density", "safeAreaInsetDp", "viewingDistance"] {
        assert!(all["display"].get(key).is_some(), "{key}");
    }
}

#[test]
fn grok_delegate_preserves_the_source_of_a_surface_and_its_updates() {
    let s = Surfaces::new();
    let external = s.external_writer();
    let changed = update(json!([{"version":"1.0","updateDataModel":{"surfaceId":"kitchen", "path":"/light/status","value":"Off"}}]));
    s.show(&kitchen()).unwrap();
    assert!(!s.scoped_action("kitchen", "off").unwrap().1);
    external.update(&changed).unwrap();
    assert!(s.scoped_action("kitchen", "off").unwrap().1);
    s.update(&changed).unwrap();
    assert!(s.scoped_action("kitchen", "off").unwrap().1);
    external.show(&kitchen()).unwrap();
    assert!(s.scoped_action("kitchen", "off").unwrap().1);
    s.show(&kitchen()).unwrap();
    assert!(!s.scoped_action("kitchen", "off").unwrap().1);
}
