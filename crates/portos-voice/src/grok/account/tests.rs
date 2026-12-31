#![allow(clippy::unwrap_used)] // Any unexpected result fails the synthetic exchange.

use super::*;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

// A loopback-only service. Production discovery never accepts these URLs.
async fn serve(script: Vec<(u16, &str, Value)>) -> (Url, JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let responses: Vec<_> = script
        .into_iter()
        .map(|(status, headers, doc)| {
            let body = doc.to_string();
            format!("HTTP/1.1 {status} Test\r\nConnection: close\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len())
        })
        .collect();
    let task = tokio::spawn(async move {
        let mut requests = Vec::new();
        for response in responses {
            let (stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept()).await.unwrap().unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            let mut length = 0;
            loop {
                line.clear();
                assert!(reader.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                    length = n.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).await.unwrap();
            requests.push(String::from_utf8(body).unwrap());
            reader.get_mut().write_all(response.as_bytes()).await.unwrap();
        }
        requests
    });
    (url, task)
}

fn device() -> Value {
    json!({
        "device_code":"fake+secret",
        "user_code":"ABCD-1234",
        "verification_uri":"https://accounts.x.ai/oauth2/device",
        "verification_uri_complete":"https://accounts.x.ai/oauth2/device?user_code=ABCD-1234",
        "expires_in":60, "interval":1
    })
}

fn grant() -> Value {
    json!({"access_token":"fake-access","refresh_token":"fake-refresh","expires_in":3600})
}

#[test]
fn only_the_issuer_can_receive_secrets() {
    assert!(trusted("https://auth.x.ai/oauth2/token", false).is_ok());
    assert!(trusted("https://accounts.x.ai/device", false).is_err());
    assert!(trusted("https://accounts.x.ai/device", true).is_ok());
    for bad in [
        "http://auth.x.ai",
        "https://auth.x.ai:444/token",
        "https://user@auth.x.ai",
        "https://auth.x.ai@elsewhere.test",
        "https://auth.x.ai.elsewhere.test",
        "https://elsewhere.test",
    ] {
        assert!(trusted(bad, true).is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn pending_and_slow_down_respect_the_poll_interval() {
    let start = Instant::now();
    let mut calls = Vec::new();
    let mut replies = [Reply::Pending, Reply::SlowDown, Reply::Pending, Reply::Success(grant())].into_iter();
    let doc = poll_until(start + Duration::from_secs(60), Duration::from_secs(1), async || {
        calls.push(start.elapsed().as_secs());
        Ok(replies.next().unwrap())
    })
    .await
    .unwrap();
    assert_eq!(calls, [1, 2, 8, 14]);
    assert_eq!(doc, grant());
    let stalled = poll_until(start + Duration::from_secs(17), Duration::from_secs(1), std::future::pending);
    assert_eq!(stalled.await, Err(Error::SignInExpired));
    assert_eq!(start.elapsed().as_secs(), 17);
}

#[tokio::test]
async fn sign_in_exchanges_url_encoded_forms_for_a_grant() {
    let (url, server) = serve(vec![(200, "", device()), (400, "", json!({"error":"authorization_pending"})), (200, "", grant())]).await;
    let mut code = authorize(client().unwrap(), "synthetic", url.clone(), url).await.unwrap();
    assert_eq!(code.url, "https://accounts.x.ai/oauth2/device?user_code=ABCD-1234");
    assert_eq!(code.user_code, "ABCD-1234");
    assert_eq!(code.interval, Duration::from_secs(1));
    code.interval = Duration::ZERO;
    let account = code.poll().await.unwrap();
    assert_eq!(account.access_token, "fake-access");
    assert_eq!(account.refresh_token, "fake-refresh");
    assert_eq!(account.client_id, "synthetic");
    let requests = server.await.unwrap();
    assert_eq!(requests[0], "client_id=synthetic&scope=openid+profile+email+offline_access+grok-cli%3Aaccess+api%3Aaccess");
    for body in &requests[1..] {
        assert_eq!(body, "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code&client_id=synthetic&device_code=fake%2Bsecret");
    }
}

#[tokio::test]
async fn denial_expiry_and_unsafe_browser_urls_are_terminal() {
    for (name, expected) in
        [("access_denied", Error::SignInDenied), ("authorization_denied", Error::SignInDenied), ("expired_token", Error::SignInExpired)]
    {
        let (url, server) = serve(vec![(200, "", device()), (400, "", json!({"error":name,"error_description":"fake-secret"}))]).await;
        let mut code = authorize(client().unwrap(), "synthetic", url.clone(), url).await.unwrap();
        code.interval = Duration::ZERO;
        assert_eq!(code.poll().await.err(), Some(expected));
        server.await.unwrap();
    }
    let (url, server) = serve(vec![(200, "", device())]).await;
    let mut code = authorize(client().unwrap(), "synthetic", url.clone(), url).await.unwrap();
    code.deadline = Instant::now();
    assert_eq!(code.poll().await.err(), Some(Error::SignInExpired));
    server.await.unwrap();

    let mut bad = device();
    bad["verification_uri_complete"] = json!("https://elsewhere.test");
    let (url, server) = serve(vec![(200, "", bad)]).await;
    assert_eq!(authorize(client().unwrap(), "synthetic", url.clone(), url).await.err(), Some(Error::Protocol));
    server.await.unwrap();
}

#[tokio::test]
async fn refresh_retries_only_verified_challenges_and_keeps_grant_identity() {
    let previous = tokens(&grant(), "synthetic", None).unwrap();
    let challenge = (403, "cf-mitigated: challenge\r\n", Value::Null);
    let rotated = json!({"access_token":"next","refresh_token":"rotated","expires_in":300});
    let (url, server) = serve(vec![challenge.clone(), challenge.clone(), (200, "", rotated)]).await;
    let next = refresh_at(&client().unwrap(), &url, &previous).await.unwrap();
    assert_eq!(next.id, previous.id);
    assert_eq!(next.refresh_token, "rotated");
    assert_eq!(next.access_token, "next");
    for body in server.await.unwrap() {
        assert_eq!(body, "grant_type=refresh_token&client_id=synthetic&refresh_token=fake-refresh");
    }
    let (url, server) = serve(vec![challenge; 3]).await;
    assert_eq!(refresh_at(&client().unwrap(), &url, &next).await.err(), Some(Error::Disconnected));
    server.await.unwrap();
    assert_eq!(next.refresh_token, "rotated");
    for (status, headers, expected) in
        [(403, "", Error::PlanRefused), (401, "", Error::SignInExpired), (307, "Location: /forbidden\r\n", Error::Protocol)]
    {
        let (url, server) = serve(vec![(status, headers, json!({"error_description":"fake-secret"}))]).await;
        assert_eq!(refresh_at(&client().unwrap(), &url, &next).await.err(), Some(expected));
        server.await.unwrap();
    }
}

#[tokio::test]
async fn reject_oversized_replies_and_errors_even_with_http_success() {
    let client = client().unwrap();
    let mut oversized = grant();
    oversized["padding"] = json!("a".repeat(MAX_BYTES));
    let mut expired = grant();
    expired["error"] = json!("invalid_grant");
    for (doc, expected) in [(oversized, Error::Protocol), (expired, Error::SignInExpired)] {
        let (url, server) = serve(vec![(200, "", doc)]).await;
        assert_eq!(request(client.get(url)).await.err(), Some(expected));
        server.await.unwrap();
    }
}

#[test]
fn require_a_refresh_token_on_sign_in_and_allow_omission_on_renewal() {
    let account = tokens(&grant(), "synthetic", None).unwrap();
    let mut body = json!({"access_token":"next","expires_in":60});
    assert_eq!(tokens(&body, "synthetic", None).err(), Some(Error::Protocol));
    let updated = tokens(&body, "synthetic", Some(&account)).unwrap();
    assert_eq!(updated.refresh_token, account.refresh_token);
    body["refresh_token"] = json!("");
    assert_eq!(tokens(&body, "synthetic", Some(&account)).err(), Some(Error::Protocol));
    body["refresh_token"] = json!("another");
    body["expires_in"] = json!(u64::MAX);
    assert_eq!(tokens(&body, "synthetic", None).err(), Some(Error::Protocol));
    let payload = URL_SAFE_NO_PAD.encode(br#"{"exp":4102444800}"#);
    let jwt = json!({"access_token":format!("test.{payload}.signature"),"refresh_token":"rotated"});
    assert_eq!(tokens(&jwt, "synthetic", None).unwrap().expires_at, 4_102_444_800);
}

#[tokio::test]
#[ignore = "Requests a real xAI device code using PORTOS_XAI_CLIENT_ID. No browser or token exchange."]
async fn live_device_code() {
    let client_id = std::env::var("PORTOS_XAI_CLIENT_ID").unwrap();
    let code = begin(&client_id).await.unwrap();
    assert!(visible(&code.user_code));
    assert!(code.url.starts_with("https://"));
}
