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

impl Socket {
    pub(crate) async fn send(&mut self, message: Message) -> Result<(), Error> {
        timeout(Duration::from_secs(3), self.0.send(message)).await.map_err(|_| Error::Backpressure)?.map_err(|_| Error::Disconnected)
    }

    pub(crate) async fn read(&mut self) -> Result<Option<Input>, Error> {
        loop {
            match self.0.next().await {
                Some(Ok(Message::Binary(bytes))) => return Ok(Some(Input::Audio(bytes.to_vec()))),
                Some(Ok(Message::Text(text))) => {
                    let v: Value = serde_json::from_str(&text).map_err(|_| Error::InvalidInput)?;
                    let string = |key: &str| v[key].as_str().map(str::to_owned).ok_or(Error::InvalidInput);
                    return match v["type"].as_str() {
                        Some("text") => Ok(Some(Input::request(string("text")?))),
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
