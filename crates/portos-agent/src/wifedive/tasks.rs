//! A snapshot read independent of the droid's ordered call commands.

use portos_jsonrpc::{RpcError, error_codes};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::{CALL_FAILED, CallLink, NOT_AVAILABLE, Portos, SHORT};
use crate::settings::typed;

pub(crate) type TasksReply = oneshot::Sender<Result<Value, RpcError>>;

impl CallLink {
    pub(crate) fn read_tasks(link: Option<&Self>, cursor: Option<String>, mut reply: TasksReply) {
        let Some(link) = link else {
            let _ = reply.send(Err(typed(error_codes::UNAVAILABLE, NOT_AVAILABLE, "the droid has no wifedive call")));
            return;
        };
        let portos = link.portos.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = reply.closed() => {}
                answer = get_tasks(&portos, cursor) => {
                    let _ = reply.send(answer);
                }
            }
        });
    }
}

async fn get_tasks(portos: &Portos, cursor: Option<String>) -> Result<Value, RpcError> {
    let request = cursor.map_or_else(|| json!({"menu": true}), |cursor| json!({"cursor": cursor}));
    let mut result = portos.dispatch("get-tasks", &request, SHORT).await?;
    let body = result["response"]["body"].take();
    if body["tasks"].is_array() {
        return Ok(body);
    }
    Err(typed(error_codes::UNAVAILABLE, CALL_FAILED, "wifedive did not return a task snapshot"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use portos_testkit::{TestHome, workspace_bin};

    #[tokio::test]
    async fn only_the_first_get_tasks_command_marks_the_menu_opening() {
        let home = TestHome::new();
        let portos = Portos::new(workspace_bin("portos-fake-portos"), home.path().to_owned());
        let fixture = home.path().join("fake-portos-get-tasks.json");
        let mut cursor = None;
        for page in [json!({"tasks": [], "cursor": "next"}), json!({"tasks": []})] {
            std::fs::write(&fixture, page.to_string()).unwrap();
            let body = get_tasks(&portos, cursor).await.unwrap();
            assert_eq!(body, page);
            cursor = body["cursor"].as_str().map(str::to_owned);
        }
        let log = std::fs::read_to_string(home.path().join("fake-portos.log")).unwrap();
        let commands: Vec<Value> = log.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(commands.len(), 2);
        for command in &commands {
            assert_eq!(command["args"][6], "get-tasks");
        }
        assert_eq!(commands[0]["body"], json!({"menu": true}));
        assert_eq!(commands[1]["body"], json!({"cursor": "next"}));
    }
}
