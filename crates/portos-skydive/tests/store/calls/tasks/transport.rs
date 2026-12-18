//! G2: real SDK and JSON-RPC framing on both ends, fake call dependencies throughout.

use portos_domain::protocol::{PROTOCOL_VERSION, methods};
use portos_jsonrpc::{Limits, NoopHandler, Peer};
use portos_skydive_transport::profile::MAX_SESSION_BODY;

use super::*;

async fn connect(plugin: SkydivePlugin, dir: &std::path::Path) -> (Peer, Peer) {
    let (host, worker) = tokio::io::duplex(256 * 1024);
    let (r, w) = tokio::io::split(worker);
    let server = portos_plugin_sdk::serve(plugin, "0.1.0", r, w);
    let (r, w) = tokio::io::split(host);
    let client = Peer::spawn(r, w, "host", Arc::new(NoopHandler), Limits::default());
    let init = json!({"supportedProtocolVersions":[PROTOCOL_VERSION], "hostVersion":"test", "generationId":"test"});
    let start = json!({"instanceId": ROUTE_ID, "configRevision":"1", "dataDirectory":dir,
        "config":{"analytics":false, "endpoint":"http://127.0.0.1:1"}});
    client.request(methods::INITIALIZE, init, Some(LIMIT)).await.unwrap();
    client.request(methods::INSTANCE_START, start, Some(LIMIT)).await.unwrap();
    (client, server)
}

async fn dispatch(client: &Peer, name: &str, body: Value) -> Value {
    let mut p = params();
    p.message.header.name = name.to_owned();
    p.message.body = body;
    let reply = client.request(methods::MESSAGE_DISPATCH, json!(p), Some(LIMIT)).await.unwrap();
    assert!(reply.to_string().len() < Limits::default().max_frame_bytes);
    reply["response"]["body"].clone()
}

fn large_snapshot(dir: &std::path::Path) -> (Vec<String>, String) {
    let titles: Vec<_> = (0..100).map(|n| format!("{n} {}", "t".repeat(60_000))).collect();
    let mut state = StoreState::default();
    for (id, title) in titles.iter().enumerate() {
        state.tasks.push(json!({"id":id,"state":"done","title":title}));
    }
    // One note alone exceeds a frame, including JSON escapes and multibyte characters.
    let body = "💡\"\\\u{1}".repeat(170_000);
    state.files.push(json!({"id":"note","owner_task_id":0,"title":"Long","body":body}));
    let bytes = state.encode();
    assert!((MAX_SESSION_BODY - 16_384..=MAX_SESSION_BODY).contains(&bytes.len()));
    fs::create_dir_all(dir.join(STORE_DIR)).unwrap();
    fs::write(state_file(dir), bytes).unwrap();
    (titles, body)
}

async fn read_pages(client: &Peer, dir: &std::path::Path) -> (Vec<String>, String) {
    let mut titles: Vec<String> = Vec::new();
    let mut note = String::new();
    let mut request = json!({});
    for page in 0..32 {
        let result = dispatch(client, "get-tasks", request).await;
        for task in result["tasks"].as_array().unwrap() {
            if task["continued"] != true {
                titles.push(String::new());
            }
            titles.last_mut().unwrap().push_str(task["title"].as_str().unwrap());
            for part in task["notes"].as_array().unwrap() {
                assert_eq!(part["continued"] == true, !note.is_empty());
                note.push_str(part["body"].as_str().unwrap());
            }
        }
        if page == 0 {
            // The cursor must stay on the original snapshot even as the writer advances.
            fs::write(state_file(dir), StoreState::default().encode()).unwrap();
        }
        let Some(cursor) = result.get("cursor") else {
            assert!(page > 1);
            return (titles, note);
        };
        request = json!({"cursor":cursor});
    }
    panic!("the cursor did not reach the end of the snapshot");
}

#[test]
fn near_limit_snapshot_crosses_worker_frames_without_ending_the_call() {
    let _one = ONE_CALL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_th, dir) = data_dir();
    let expected = large_snapshot(&dir);
    let fake = FakeSkydive::start(Script::input_text());
    let (deps, _log) = call::deps(&fake.endpoint());
    let deps = Mutex::new(Some(deps));
    let plugin = plugin(&dir, Box::new(move || Ok(deps.lock().unwrap().take().expect("one call"))));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let (client, server) = connect(plugin, &dir).await;
        let status = dispatch(&client, "say", json!({"text":"start"})).await;
        assert_eq!(status["callState"], "open");
        let actual = read_pages(&client, &dir).await;
        let status = dispatch(&client, "get-status", json!({})).await;
        let ended = dispatch(&client, "end-call", json!({})).await;
        client.request(methods::INSTANCE_STOP, json!({"instanceId":ROUTE_ID}), Some(LIMIT)).await.unwrap();
        client.close().await;
        server.close().await;
        assert_eq!(status["callState"], "open");
        assert_eq!(ended["stopped"], true);
        assert!(actual == expected, "all titles and the full note must arrive in order");
    });
    assert_eq!(worker::unjoined_threads(), 0);
}

#[tokio::test]
async fn invalid_snapshot_cursor_is_typed() {
    let (_th, dir) = data_dir();
    let plugin = plugin(&dir, Box::new(|| panic!("snapshot must not start a call")));
    for cursor in [json!(2), json!("expired")] {
        let mut p = params();
        p.message.body = json!({"cursor":cursor});
        let error = plugin.dispatch(p).await.unwrap_err();
        assert_eq!(error.code, error_codes::INVALID_PARAMS);
        assert_eq!(error.data, Some(json!({"type":"INVALID_PARAMS","reason":"TASKS_CURSOR_INVALID"})));
    }
}
