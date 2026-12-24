//! Shared client policy for the owner validation check and the offline formatter regression.

use std::io::{self, Read as _};
use std::net::{Ipv4Addr, TcpListener as ProxyListener};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpListener, TcpStream};

pub(super) fn client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).timeout(timeout).build().map_err(secret_free)
}

/// A request's error without its address, which holds the secret.
pub(super) fn secret_free(e: reqwest::Error) -> String {
    e.without_url().to_string()
}

const CHILD: &str = "PORTOS_ANALYTICS_VALIDATION_CHILD";
const SECRET: &str = "dummy-secret-1234";
const CASE_WAIT: Duration = Duration::from_secs(5);
const REQUEST_WAIT: Duration = Duration::from_secs(1);

#[test]
fn the_release_checks_errors_never_print_the_secret() {
    if std::env::var_os(CHILD).is_some() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let client = client(REQUEST_WAIT).unwrap();
            tokio::time::timeout(CASE_WAIT, closes_without_reply(&client)).await.expect("direct request did not finish");
            tokio::time::timeout(CASE_WAIT, sends_redirect(&client)).await.expect("redirect request did not finish");
            tokio::time::timeout(CASE_WAIT, stalls_before_reply(&client)).await.expect("stalled request exceeded the outer deadline");
        });
        return;
    }

    let proxy = ProxyListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    proxy.set_nonblocking(true).unwrap();
    let address = format!("http://{}", proxy.local_addr().unwrap());
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", "validation::the_release_checks_errors_never_print_the_secret"]).env(CHILD, "1");
    for name in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
        command.env(name, &address);
    }
    // The child uses only dummy values and loopback. Keep its output out of the logs.
    let mut child = command.env_remove("NO_PROXY").env_remove("no_proxy").stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let deadline = Instant::now() + CASE_WAIT * 4;
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::park_timeout(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    assert!(matches!(proxy.accept(), Err(e) if e.kind() == io::ErrorKind::WouldBlock), "the validation client reached the proxy");
    assert!(success, "the direct, redirect, deadline or redaction check failed in the child");
    let mut summary = String::new();
    child.stdout.take().unwrap().read_to_string(&mut summary).unwrap();
    assert!(summary.contains("1 passed"), "the child must run the validation client test");
}

async fn endpoint() -> (TcpListener, String) {
    let listener =
        TcpListener::bind((if cfg!(target_os = "macos") { Ipv4Addr::LOCALHOST } else { Ipv4Addr::new(127, 0, 0, 2) }, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    (listener, format!("http://{address}/debug/mp/collect?measurement_id=G-DUMMY00000&api_secret={SECRET}"))
}

async fn closes_without_reply(client: &reqwest::Client) {
    let (listener, url) = endpoint().await;
    let close = async {
        let (stream, _) = listener.accept().await.unwrap();
        drop(stream);
    };
    let ((), response) = tokio::join!(close, client.post(url).body("{}").send());
    let Err(error) = response else { panic!("closing the connection without an answer must fail") };
    assert!(error.url().and_then(reqwest::Url::query).is_some_and(|q| q.contains(SECRET)), "the raw error has the address");
    let shown = secret_free(error);
    assert!(!shown.contains(SECRET) && !shown.contains("api_secret"), "the formatted error leaked query data");
}

async fn sends_redirect(client: &reqwest::Client) {
    let (listener, url) = endpoint().await;
    let (redirect, location) = endpoint().await;
    let response = async {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = request_body(stream).await;
        let reply = format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        stream.write_all(reply.as_bytes()).await.unwrap();
    };
    let request = async {
        tokio::select! {
            followed = redirect.accept() => {
                assert!(followed.is_ok());
                panic!("the validation client followed a redirect");
            }
            result = client.post(url).body("{}").send() => {
                assert_eq!(result.ok().map(|r| r.status().as_u16()), Some(307));
            }
        }
    };
    tokio::join!(response, request);
}

async fn stalls_before_reply(client: &reqwest::Client) {
    let (listener, url) = endpoint().await;
    let started = Instant::now();
    let stall = async {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = request_body(stream).await;
        // Keep the connection open without a response until the client gives up.
        let _ = stream.read(&mut [0]).await;
    };
    let ((), response) = tokio::join!(stall, client.post(url).body("{}").send());
    assert!(matches!(response, Err(e) if e.is_timeout()), "the request must time out while waiting for a response");
    assert!(started.elapsed() < CASE_WAIT, "the client deadline must expire before the fixture's safety bound");
}

async fn request_body(stream: TcpStream) -> TcpStream {
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    loop {
        line.clear();
        assert_ne!(reader.read_until(b'\n', &mut line).await.unwrap(), 0, "the request headers were incomplete");
        if line == b"\r\n" {
            break;
        }
    }
    reader.read_exact(&mut [0; 2]).await.unwrap();
    reader.into_inner()
}
