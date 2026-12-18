use portos_cloud::{DpopKey, TokenReply};
use portos_testkit::TestHome;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::{HomeLock, LocalApi, Runtime, RuntimeDeps};

#[tokio::test]
async fn approval_cannot_leave_a_gap_in_cloud_status() {
    let th = TestHome::new();
    let _lock = HomeLock::try_acquire(&th.home).unwrap();
    let runtime = Runtime::open(th.home.clone(), RuntimeDeps::production(&th.home)).unwrap();
    let api = LocalApi::new(runtime.clone(), CancellationToken::new());
    let mut state = runtime.linker().state.lock().await;
    *state = LinkState::Pending { view: json!({"linked": false, "state": "linking"}), cancel: tokio_util::sync::CancellationToken::new() };

    // The approval task holds this lock from before saving the grant
    // through clearing Pending. Start the status poll during that interval.
    let status = api.call("cloud/status", Value::Null);
    tokio::pin!(status);
    let first = std::future::poll_fn(|cx| std::task::Poll::Ready(status.as_mut().poll(cx))).await;
    assert!(first.is_pending());

    let reply = TokenReply { access_token: "fixture".to_owned(), refresh_token: None, token_type: None, expires_in: 3600, scope: None };
    let key = DpopKey::generate().unwrap();
    *state = LinkState::after_poll(&th.home, &key, Ok(reply), || {});
    assert!(matches!(*state, LinkState::Idle));
    drop(state);

    let status = status.await.unwrap();
    runtime.shutdown().await;
    assert_eq!(status["linked"], true);
    assert_eq!(status["state"], "linked-offline");
}
