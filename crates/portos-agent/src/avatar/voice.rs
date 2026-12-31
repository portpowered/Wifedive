//! The avatar's authenticated, provider-independent audio connection.
use std::io::Cursor;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use portos_voice::{Error, Input};
use serde_json::Value;
use tokio::io::{AsyncReadExt, Chain, Join, join};
use tokio::net::{
    TcpStream,
    tcp::{OwnedReadHalf, OwnedWriteHalf},
};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};
use tokio_tungstenite::{WebSocketStream, accept_async_with_config};

use super::{AvatarRequest, Shared, http};

type Connection = Join<Chain<Cursor<Vec<u8>>, OwnedReadHalf>, OwnedWriteHalf>;

pub struct Socket(WebSocketStream<Connection>);

impl std::fmt::Debug for Socket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Voice socket")
    }
}

pub(super) async fn upgrade(mut stream: TcpStream, shared: &Shared, head: http::Head) {
    let Some(session) = http::query_param(&head.query, "session").filter(|s| !s.is_empty() && s.len() <= 24) else {
        http::status(&mut stream, 400).await;
        return;
    };
    let frame = shared.latest().clone();
    if !frame.pcm || frame.session.as_deref() != Some(session) {
        http::status(&mut stream, 409).await;
        return;
    }
    // Replay the already authenticated head so tungstenite validates the
    // entire upgrade and enforces masking and message limits.
    let (read, write) = stream.into_split();
    let connection = join(Cursor::new(head.upgrade).chain(read), write);
    // A control character can expand to six bytes in a JSON text item.
    let limit = 6 * portos_voice::MAX_TEXT_BYTES + 256;
    let config = WebSocketConfig::default().max_message_size(Some(limit)).max_frame_size(Some(limit));
    let handshake = accept_async_with_config(connection, Some(config));
    if let Ok(Ok(socket)) = timeout(http::READ_TIMEOUT, handshake).await {
        shared.forward(AvatarRequest::Stream { session: session.to_owned(), socket: Box::new(Socket(socket)) }).await;
    }
}

impl super::AvatarServer {
    /// Only the worker owns queued text. Once playback finishes the page
    /// releases a single item by ID. Resolve and acknowledge it together
    /// so a racing HTTP acknowledgement cannot discard the original time.
    pub(crate) fn queued_text(&self, session: String) -> impl FnMut(u64) -> Result<Input, Error> + Send + 'static {
        let shared = self.shared.clone();
        let mut last = 0;
        move |id| {
            let frame = shared.latest();
            let line = frame
                .call_text
                .as_ref()
                .filter(|t| frame.session.as_ref() == Some(&session) && id == t.id && id > last)
                .ok_or(Error::InvalidInput)?;
            let input = Input::Text { text: line.text.clone(), requested: Some(line.requested) };
            shared.requests.try_send(AvatarRequest::CallTextSent(id)).map_err(|_| Error::Backpressure)?;
            last = id;
            Ok(input)
        }
    }
}

impl Socket {
    pub(crate) async fn send(&mut self, message: Message) -> Result<(), Error> {
        timeout(Duration::from_secs(3), self.0.send(message)).await.map_err(|_| Error::Backpressure)?.map_err(|_| Error::Disconnected)
    }

    pub(crate) async fn read(&mut self, queued: &mut impl FnMut(u64) -> Result<Input, Error>) -> Result<Option<Input>, Error> {
        loop {
            match self.0.next().await {
                Some(Ok(Message::Binary(bytes))) => return Ok(Some(Input::Audio(bytes.to_vec()))),
                Some(Ok(Message::Text(text))) => {
                    let v: Value = serde_json::from_str(&text).map_err(|_| Error::InvalidInput)?;
                    let string = |key: &str| v[key].as_str().map(str::to_owned).ok_or(Error::InvalidInput);
                    return match v["type"].as_str() {
                        Some("text") => queued(v["id"].as_u64().ok_or(Error::InvalidInput)?).map(Some),
                        Some("truncate") => Ok(Some(Input::Truncate {
                            item: string("item")?,
                            played_ms: v["played_ms"].as_u64().ok_or(Error::InvalidInput)?,
                        })),
                        _ => Err(Error::InvalidInput),
                    };
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                _ => return Ok(None),
            }
        }
    }
}
