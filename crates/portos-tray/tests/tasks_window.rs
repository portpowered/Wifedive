//! Tasks and notes is a standard Port OS window: the same shared brand styles as Usage and no
//! stylesheet of its own. Its data is read from a fake droid store.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use portos_agent::avatar::{AvatarRequest, AvatarServer};
use portos_jsonrpc::{RpcError, error_codes};
use portos_testkit::browser::{self, Browser};
use portos_tray::agents::Agents;
use portos_tray::{page, tasks};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

struct Files(Agents);

impl common::Respond for Files {
    fn respond(&self, stream: std::net::TcpStream) {
        common::answer(stream, &self.0, |_| Value::Null);
    }
}

const IPC: &str = "window.actions = []; window.ipc = {postMessage: cmd => actions.push(cmd)};";

#[test]
fn it_opens_with_the_shared_port_os_styles_and_no_stylesheet_of_its_own() {
    let agents = Agents::new(None);
    let html = String::from_utf8(page::serve("/tasks.html", &agents).body.into_owned()).unwrap();
    let sheets: Vec<&str> = html.split("rel=\"stylesheet\" href=\"").skip(1).map(|s| s.split('"').next().unwrap()).collect();
    // The same four shared sheets as Usage and Settings; each is served by the window.
    assert_eq!(sheets, ["fonts.css", "tokens.css", "type.css", "error-card.css"]);
    for sheet in &sheets {
        assert_eq!(page::serve(&format!("/{sheet}"), &agents).status, 200, "{sheet}");
    }
    assert_eq!(page::serve("/tasks.css", &agents).status, 404);
    assert_eq!(page::serve("/tasks.js", &agents).status, 200);
    assert!(html.contains("<title>Tasks and notes</title>"));
    assert!(html.contains("var(--color-card)") && html.contains("var(--type-body)"));
    assert!(!html.contains(": #"), "no hard-coded colours");
}

#[test]
fn it_lists_tasks_with_their_state_opens_notes_and_shows_the_empty_and_error_states() {
    let Some(exe) = browser::find_or_skip("it_lists_tasks_with_their_state_opens_notes_and_shows_the_empty_and_error_states") else {
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let server = common::Server::start(Arc::new(Files(Agents::new(None))));
    let browser = Browser::launch(&exe, &temp.path().join("profile"), &temp.path().join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with(IPC, &format!("http://127.0.0.1:{}/tasks.html", server.port)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while page.eval("typeof portosTasks === 'function'").ok() != Some(Value::Bool(true)) {
        assert!(Instant::now() < deadline, "the tasks page did not load");
    }
    assert_eq!(page.eval("actions[0]").unwrap(), "load");
    let state = json!({"tasks": [
        {"state":"active","title":"Play a chord","notes":[{"title":"<b>Chord</b>","body":"C\nE\nG"},{"available":false}]},
        {"state":"queued","title":"Next chord","notes":[]},
        {"state":"done","title":"","notes":[]}
    ]});
    page.eval(&format!("portosTasks({state}); true")).unwrap();
    let listed = page
        .eval(
            r"(() => ({
        titles: [...document.querySelectorAll('section h2')].map(e => e.textContent),
        states: [...document.querySelectorAll('.state')].map(e => e.textContent),
        notes: [...document.querySelectorAll('details summary')].map(e => e.textContent),
        markup: document.querySelector('summary b') === null,
        body: document.querySelector('details p').textContent,
        closed: !document.querySelector('details').open,
        gone: document.querySelector('#none').hidden && document.querySelector('#loading').hidden && document.querySelector('#error').hidden,
      }))()",
        )
        .unwrap();
    assert_eq!(
        listed,
        json!({
            "titles": ["Play a chord", "Next chord", "Untitled task"],
            "states": ["Active", "Queued", "Done"],
            "notes": ["<b>Chord</b>", "Saved note unavailable on this device"],
            "markup": true,
            "body": "C\nE\nG",
            "closed": true,
            "gone": true
        })
    );
    // A note opens to be read; an unavailable one stays closed.
    page.eval("document.querySelector('details summary').click(); true").unwrap();
    assert_eq!(page.eval("document.querySelector('details').open").unwrap(), true);
    assert_eq!(browser::type_scale_problems(&mut page, ""), Vec::<String>::new());

    assert_eq!(
        page.eval("portosTasks({tasks: []}); [document.querySelector('#none').hidden, document.querySelector('#tasks').hidden]").unwrap(),
        json!([false, true])
    );
    assert_eq!(page.eval("document.querySelector('#none').textContent").unwrap(), "No saved tasks yet.");

    let unreadable = "portosTasks({error: 'unreadable'}); [document.querySelector('#error').hidden, document.querySelector('#error-title').textContent, document.querySelector('#none').hidden]";
    assert_eq!(page.eval(unreadable).unwrap(), json!([false, "Your saved tasks couldn't be read", true]));
    assert_eq!(page.eval("portosTasks(null); document.querySelector('#error-title').textContent").unwrap(), "Couldn't load saved tasks");
    assert_eq!(page.eval("actions.length = 0; document.querySelector('#retry').click(); actions").unwrap(), json!(["load"]));
}

#[test]
fn the_tray_reads_every_page_of_a_fake_store_and_the_unreadable_and_empty_cases() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (tx, mut rx) = mpsc::channel(4);
    let server = runtime.block_on(AvatarServer::start(0, None, None, None, tx)).unwrap();
    let home = portos_testkit::TestHome::new();
    let data = home.home.instance_data_dir("agent");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("avatar-url"), server.url()).unwrap();

    let mut serve = |replies: Vec<Result<Value, RpcError>>, expect: Vec<Option<&str>>| {
        runtime.block_on(async {
            let read = tasks::read(&home.home);
            let answer = async {
                for (reply, expected) in replies.into_iter().zip(expect) {
                    let AvatarRequest::Tasks { cursor, reply: to } =
                        tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.unwrap().unwrap()
                    else {
                        panic!("expected a task read")
                    };
                    assert_eq!(cursor.as_deref(), expected);
                    to.send(reply).ok().unwrap();
                }
            };
            tokio::join!(read, answer).0
        })
    };

    let paged = serve(
        vec![
            Ok(json!({"tasks": [{"state":"active","title":"Play a ch","notes":[{"title":"Cho","body":"C\n"}]}], "cursor": "page-two_2"})),
            Ok(json!({"tasks": [
                {"continued":true,"state":"active","title":"ord","notes":[{"continued":true,"title":"rd","body":"E\nG"},{"available":false}]},
                {"state":"done","title":"Previous","notes":[]}
            ]})),
        ],
        vec![None, Some("page-two_2")],
    );
    assert_eq!(
        paged,
        json!({"tasks": [
            {"state":"active","title":"Play a chord","notes":[{"title":"Chord","body":"C\nE\nG"},{"available":false}]},
            {"state":"done","title":"Previous","notes":[]}
        ]})
    );
    assert_eq!(serve(vec![Ok(json!({"tasks": []}))], vec![None]), json!({"tasks": []}));
    let err = RpcError::new(error_codes::UNAVAILABLE, "unreadable").with_data("reason", json!("SKYDIVE_STORE_UNREADABLE"));
    assert_eq!(serve(vec![Err(err)], vec![None]), json!({"error": "unreadable"}));
    let other = RpcError::new(error_codes::UNAVAILABLE, "busy");
    assert_eq!(serve(vec![Err(other)], vec![None]), json!({"error": "failed"}));
    drop(server);
    assert_eq!(runtime.block_on(tasks::read(&home.home)), json!({"error": "failed"}));
}
