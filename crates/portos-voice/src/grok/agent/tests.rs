#![allow(clippy::unwrap_used)] // The loopback server must fail the test on a malformed request.

use super::*;
use crate::grok::{account::Account, profile};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

#[derive(Default)]
struct Laptop {
    calls: Vec<(String, Value)>,
    images: Vec<String>,
    stall: Option<oneshot::Sender<()>>,
}

impl Tools for Laptop {
    fn definitions(&self) -> Vec<Value> {
        ["inspect", "act"].map(|name| json!({"type":"function","name":name,"parameters":{"type":"object"}})).into()
    }

    async fn call(&mut self, name: &str, arguments: Value) -> Output {
        self.calls.push((name.to_owned(), arguments));
        if let Some(started) = self.stall.take() {
            started.send(()).unwrap();
            return std::future::pending().await;
        }
        Output { text: "done".into(), images: std::mem::take(&mut self.images) }
    }
}

struct Packet {
    authorization: String,
    body: Value,
}

async fn read(stream: TcpStream) -> (TcpStream, Packet) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert_eq!(line, "POST /v1/responses HTTP/1.1\r\n");
    let mut length = 0;
    let mut authorization = String::new();
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).await.unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = value.trim().parse().unwrap(),
            "authorization" => authorization = value.trim().to_owned(),
            "content-type" => assert_eq!(value.trim(), "application/json"),
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).await.unwrap();
    (reader.into_inner(), Packet { authorization, body: serde_json::from_slice(&body).unwrap() })
}

/// None hangs up without acknowledging the POST. The server and the turn
/// are cancelled together, so an interrupted test cannot leak a listener.
type Reply = Option<(u16, Value)>;

async fn exchange(
    agent: &mut Conversation,
    laptop: &mut Laptop,
    prompt: &str,
    mut script: impl FnMut(usize) -> Reply,
) -> (Result<String, Error>, Vec<Packet>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    agent.http.endpoint = format!("http://{}/v1/responses", listener.local_addr().unwrap());
    let mut packets = Vec::new();
    let server = async {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let (mut stream, packet) = read(stream).await;
            let reply = script(packets.len());
            packets.push(packet);
            let Some((status, doc)) = reply else { continue };
            let body = doc.to_string();
            let response = format!(
                "HTTP/1.1 {status} Test\r\nConnection: close\r\nLocation: /forbidden\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    };
    let result = timeout(Duration::from_secs(10), async {
        tokio::select! {
            result = agent.turn(prompt.to_owned(), laptop) => result,
            () = server => Err(Error::Protocol),
        }
    })
    .await
    .unwrap();
    (result, packets)
}

fn key_agent(config: Config) -> Conversation {
    Conversation::new(Source::Key(" synthetic ".into()), config).unwrap()
}

fn action(id: &str, name: &str) -> Value {
    json!({"type":"function_call","call_id":id,"name":name,"arguments":"{\"x\":5}","status":"completed"})
}

fn message(text: &str) -> Value {
    json!({"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":text}]})
}

fn complete(items: Vec<Value>) -> (u16, Value) {
    (200, json!({"status":"completed","output":items,"error":null}))
}

#[test]
fn declarations_and_model_names_are_bounded() {
    let tool = background_tool();
    assert_eq!(tool["type"], "function");
    assert_eq!(tool["name"], "background_agent");
    assert_eq!(tool["parameters"]["properties"]["task"]["type"], "string");
    assert_eq!(tool["parameters"]["required"], json!(["task"]));
    assert_eq!(tool["parameters"]["additionalProperties"], false);
    assert_eq!(Config::default().model, "grok-4.7");
    for name in [DEFAULT_MODEL, "grok-4.7-latest", "grok-4.20-0309-reasoning"] {
        assert!(valid_model(name));
    }
    for name in ["grok-voice-3.0", "", "grok-", "grok-4\n", "other", "grok-4/elsewhere", &format!("grok-{}", "4".repeat(129))] {
        assert!(!valid_model(name));
    }
    for key in ["", "  ", "no\r\nheaders", "no spaces"] {
        assert_eq!(Conversation::new(Source::Key(key.into()), Config::default()).err(), Some(Error::Credential));
    }
}

#[test]
fn search_flags_are_independent_and_empty_tools_omit_tool_choice() {
    for (web_search, x_search) in [(false, false), (false, true), (true, false), (true, true)] {
        let config = Config { web_search, x_search, ..Config::default() };
        let body = serde_json::to_value(Request::new(&config, Vec::new(), &mut Vec::new()).unwrap()).unwrap();
        let tools = body["tools"].as_array().map_or(&[][..], Vec::as_slice);
        assert_eq!(tools.contains(&json!({"type":"web_search"})), web_search);
        assert_eq!(tools.contains(&json!({"type":"x_search"})), x_search);
        assert_eq!(body.get("tool_choice").is_some(), web_search || x_search);
        assert_eq!(body.get("tools").is_some(), web_search || x_search);
        for invalid in [vec![json!({"type":"custom","name":"act"})], vec![background_tool(), background_tool()]] {
            assert_eq!(Request::new(&config, invalid, &mut Vec::new()).err(), Some(Error::Settings));
        }
    }
}

#[tokio::test]
async fn replay_preserves_reasoning_search_and_inline_images_across_turns() {
    let config = Config { web_search: true, x_search: true, instructions: "Use the available tools.".into(), ..Config::default() };
    let mut agent = key_agent(config);
    let images = vec!["data:image/png;base64,iVBORw0KGgo=".to_owned(), "data:image/jpeg;base64,/9j/".to_owned()];
    let mut laptop = Laptop { images: images.clone(), ..Laptop::default() };
    let mut reasoning = json!({"type":"reasoning","encrypted_content":"encrypted","summary":[],"id":"r","content":null});
    let search = json!({"type":"web_search_call","status":"completed","id":"w"});
    let x = json!({"type":"custom_tool_call","name":"x_search","status":"completed","id":"x"});
    let steps = vec![reasoning.clone(), search.clone(), x.clone(), action("look", "inspect"), action("go", "act")];
    let answer = message("All done.");
    let (result, packets) = exchange(&mut agent, &mut laptop, "Check the laptop.", |step| {
        Some(if step == 0 { complete(steps.clone()) } else { complete(vec![answer.clone()]) })
    })
    .await;
    assert_eq!(result, Ok("All done.".into()));
    assert_eq!(packets.len(), 2);
    assert_eq!(laptop.calls, [("inspect".into(), json!({"x":5})), ("act".into(), json!({"x":5}))]);
    for packet in &packets {
        assert_eq!(packet.authorization, "Bearer synthetic");
        assert_eq!(packet.body["store"], false);
        assert_eq!(packet.body["include"], json!(["reasoning.encrypted_content"]));
        assert!(packet.body.get("previous_response_id").is_none());
        assert_eq!(packet.body["instructions"], "Use the available tools.");
        assert_eq!(packet.body["parallel_tool_calls"], false);
        assert_eq!(packet.body["tools"][2]["type"], "web_search");
        assert_eq!(packet.body["tools"][3]["type"], "x_search");
    }
    let input = &packets[1].body["input"];
    assert_eq!(input[0], json!({"role":"user","content":"Check the laptop."}));
    reasoning.as_object_mut().unwrap().remove("content");
    assert_eq!(input[1], reasoning);
    assert_eq!(input[2], search);
    assert_eq!(input[3], x);
    assert_eq!(input[4], action("look", "inspect"));
    assert_eq!(input[5], action("go", "act"));
    assert_eq!(
        input[6],
        json!({"type":"function_call_output", "call_id":"look", "output":[
            {"type":"input_text","text":"done"},
            {"type":"input_image","image_url":images[0]},
            {"type":"input_image","image_url":images[1]}
        ]})
    );
    assert_eq!(input[7], json!({"type":"function_call_output","call_id":"go","output":"done"}));
    let (result, packets) = exchange(&mut agent, &mut laptop, "Remember?", |_| Some(complete(vec![message("Yes.")]))).await;
    assert_eq!(result, Ok("Yes.".into()));
    let resumed = packets[0].body["input"].as_array().unwrap();
    assert_eq!(&resumed[..8], input.as_array().unwrap());
    assert_eq!(resumed[8], answer);
    assert_eq!(resumed[9], json!({"role":"user","content":"Remember?"}));
    assert_eq!(laptop.calls.len(), 2);
}

#[tokio::test]
async fn invalid_or_partial_batches_never_start_a_tool() {
    let mut laptop = Laptop::default();
    let mut agent = key_agent(Config::default());
    let first = action("one", "act");
    let mut bad = action("two", "act");
    let mut replies = vec![
        json!({"status":"incomplete","output":[first]}),
        json!({"status":"completed","error":{"message":"private"},"output":[first]}),
        complete(vec![first.clone(), first.clone()]).1,
        complete(vec![first.clone(), action("two", "unknown")]).1,
        complete(vec![first.clone(), action("", "act")]).1,
        complete(vec![json!({"type":"reasoning","summary":[]})]).1,
    ];
    for value in [json!("[]"), json!("bad json"), json!({})] {
        bad["arguments"] = value;
        replies.push(complete(vec![first.clone(), bad.clone()]).1);
    }
    bad = action("two", "act");
    bad["status"] = json!("incomplete");
    replies.push(complete(vec![first, bad]).1);
    for doc in replies {
        let (result, packets) = exchange(&mut agent, &mut laptop, "act", |_| Some((200, doc.clone()))).await;
        assert!(matches!(result, Err(Error::Refused | Error::Protocol)));
        assert_eq!(packets.len(), 1);
    }
    assert_eq!(laptop.calls.len(), 0);
}

#[tokio::test]
async fn refusal_redirect_and_lost_reply_are_never_retried_or_exposed() {
    let mut agent = key_agent(Config::default());
    for (status, error) in [
        (401, Error::Rejected),
        (402, Error::AgentRefused),
        (403, Error::AgentRefused),
        (404, Error::AgentRefused),
        (429, Error::Disconnected),
        (503, Error::Disconnected),
        (307, Error::Refused),
        (200, Error::Protocol),
    ] {
        let (result, packets) =
            exchange(&mut agent, &mut Laptop::default(), "private", |_| Some((status, json!({"error":"private"})))).await;
        assert_eq!(result, Err(error));
        assert_eq!(packets.len(), 1);
    }
    for next in [None, Some((502, json!({}))), Some(complete(vec![action("one", "act")]))] {
        let mut laptop = Laptop::default();
        let (result, packets) = exchange(&mut key_agent(Config::default()), &mut laptop, "act", |i| {
            if i == 0 { Some(complete(vec![action("one", "act")])) } else { next.clone() }
        })
        .await;
        assert_eq!(result, Err(Error::AgentOutcomeUnknown));
        assert_eq!(packets.len(), 2);
        assert_eq!(laptop.calls.len(), 1);
    }
    assert_eq!(Error::AgentOutcomeUnknown.reason(), "OUTCOME_UNKNOWN");
    assert_eq!(Error::AgentRefused.reason(), "GROK_AGENT_REFUSED");
}

#[tokio::test]
async fn hanging_up_cancels_the_pending_tool_and_consumes_the_call_id() {
    let mut agent = key_agent(Config::default());
    let mut laptop = Laptop::default();
    let (first, _) = exchange(&mut agent, &mut laptop, "before", |_| Some(complete(vec![message("saved")]))).await;
    assert_eq!(first, Ok("saved".into()));
    let (tx, rx) = oneshot::channel();
    laptop.stall = Some(tx);
    let step = |_| Some(complete(vec![action("one", "act")]));
    let started = tokio::select! {
        result = rx => result.is_ok(),
        _ = exchange(&mut agent,&mut laptop,"act",step) => false,
    };
    assert!(started);
    let (result, packets) = exchange(&mut agent, &mut laptop, "next", step).await;
    assert_eq!(result, Err(Error::Protocol));
    assert_eq!(packets[0].body["input"], json!([{"role":"user","content":"before"},message("saved"),{"role":"user","content":"next"}]));
    assert_eq!(laptop.calls.len(), 1);
}

#[tokio::test]
async fn failed_turns_roll_back_only_uncommitted_items_and_never_restore_call_ids() {
    let mut agent = key_agent(Config::default());
    let mut laptop = Laptop::default();
    let (first, _) = exchange(&mut agent, &mut laptop, "before", |_| Some(complete(vec![message("saved")]))).await;
    assert_eq!(first, Ok("saved".into()));
    let (failed, _) = exchange(&mut agent, &mut laptop, "attempt", |i| (i == 0).then(|| complete(vec![action("one", "act")]))).await;
    assert_eq!(failed, Err(Error::AgentOutcomeUnknown));
    let (replay, _) = exchange(&mut agent, &mut laptop, "repeat", |_| Some(complete(vec![action("one", "act")]))).await;
    assert_eq!(replay, Err(Error::Protocol));
    let (next, packets) = exchange(&mut agent, &mut laptop, "next", |_| Some(complete(vec![message("ok")]))).await;
    assert_eq!(next, Ok("ok".into()));
    assert_eq!(packets[0].body["input"], json!([{"role":"user","content":"before"},message("saved"),{"role":"user","content":"next"}]));
    assert_eq!(laptop.calls.len(), 1);
}

#[tokio::test]
async fn only_a_new_token_for_the_same_account_can_continue_a_task() {
    let temp = tempfile::tempdir().unwrap();
    let private = temp.path();
    let mut account = Account {
        id: "original".into(),
        client_id: "synthetic".into(),
        access_token: "first".into(),
        // This token cannot be sent to the issuer, even if the test regresses.
        refresh_token: "invalid test token".into(),
        expires_at: u64::MAX,
    };
    profile::save(private, &account).unwrap();
    let mut agent = Conversation::new(Source::Account(private.to_owned()), Config::default()).unwrap();
    assert_eq!(profile::sign_out(private), Err(Error::CallActive));
    let credential = private.join("xai/credential");
    let (result, packets) = exchange(&mut agent, &mut Laptop::default(), "hello", |i| {
        if i == 0 {
            // A concurrent refresh committed before the first bearer was rejected.
            account.access_token = "second".into();
            std::fs::write(&credential, serde_json::to_vec(&account).unwrap()).unwrap();
            Some((401, json!({"error":"expired"})))
        } else {
            Some(complete(vec![message("Hi.")]))
        }
    })
    .await;
    assert_eq!(result, Ok("Hi.".into()));
    assert_eq!(packets.len(), 2);
    assert_eq!(packets[0].authorization, "Bearer first");
    assert_eq!(packets[1].authorization, "Bearer second");
    assert_eq!(packets[0].body, packets[1].body);
    account.id = "another".into();
    std::fs::write(&credential, serde_json::to_vec(&account).unwrap()).unwrap();
    let (result, packets) = exchange(&mut agent, &mut Laptop::default(), "follow up", |_| None).await;
    assert_eq!(result, Err(Error::CredentialChanged));
    assert!(packets.is_empty());
    drop(agent);
    profile::sign_out(private).unwrap();
}

#[test]
fn refuse_links_malformed_images_and_mismatched_types() {
    for url in [
        "https://elsewhere.test/image.png",
        "data:image/webp;base64,/9j/",
        "data:image/jpeg;base64,***",
        "data:image/png;base64,/9j/",
        "data:image/jpeg;base64,iVBORw0KGgo=",
    ] {
        let config = Config::default();
        let mut input = Vec::new();
        let mut request = Request::new(&config, Vec::new(), &mut input).unwrap();
        assert_eq!(request.result("a".into(), Output { text: String::new(), images: vec![url.into()] }), Err(Error::InvalidInput));
        assert_eq!(request.input.len(), 0);
    }
}

#[tokio::test]
async fn bound_the_loop_before_dispatching_a_tool_without_a_remaining_round() {
    let mut agent = key_agent(Config::default());
    let mut laptop = Laptop::default();
    let (result, packets) = exchange(&mut agent, &mut laptop, "act", |i| Some(complete(vec![action(&i.to_string(), "act")]))).await;
    assert_eq!(result, Err(Error::AgentOutcomeUnknown));
    assert_eq!(packets.len(), MAX_ROUNDS);
    assert_eq!(laptop.calls.len(), MAX_ROUNDS - 1);
}
