//! Dialling the daemon's local endpoints: a named pipe on Windows, a Unix
//! domain socket elsewhere (architecture plan §9).
//!
//! This lives here rather than in `portos-runtime` because the computer-use
//! worker and helper binaries dial the broker endpoint and must not depend
//! on the runtime; `portos_runtime::ipc` re-exports it for its own clients.

use std::io;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};

/// An accepted or dialled local connection.
pub trait IpcStream: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> IpcStream for T {}

pub type BoxStream = Box<dyn IpcStream>;

/// How long a connected socket may take to become writable. One with a listener behind it is
/// writable as soon as it is connected.
#[cfg(unix)]
const WRITABLE_WITHIN: Duration = Duration::from_secs(1);

/// Dials an endpoint (pipe name or socket path). `Ok(None)` means nothing
/// is listening there. On Windows a pipe that is not owned by the current
/// user is refused (`PermissionDenied`) before anything is sent.
pub async fn dial(name: &str) -> io::Result<Option<BoxStream>> {
    #[cfg(windows)]
    {
        use tokio::net::windows::named_pipe::ClientOptions;
        // ERROR_PIPE_BUSY: all instances busy; retry briefly.
        const PIPE_BUSY: i32 = 231;
        for _ in 0..50 {
            match ClientOptions::new().open(name) {
                Ok(client) => {
                    // A pipe owned by another user was created by someone who
                    // took the name first; send it nothing.
                    if !portos_ipc_security::is_owned_by_current_user(&client)? {
                        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{name} belongs to another user")));
                    }
                    return Ok(Some(Box::new(client)));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(e) if e.raw_os_error() == Some(PIPE_BUSY) => tokio::time::sleep(Duration::from_millis(20)).await,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other("the pipe stayed busy"))
    }
    #[cfg(unix)]
    {
        // On macOS, connecting to a listener as it closes can succeed and leave a socket with nobody
        // behind it: never writable, never readable, never an error or an end. Waiting for it to
        // become writable, as tokio's connect does, would wait for ever.
        let Ok(connected) = tokio::time::timeout(WRITABLE_WITHIN, tokio::net::UnixStream::connect(name)).await else {
            return Ok(None);
        };
        match connected {
            Ok(stream) => Ok(Some(Box::new(stream))),
            // A reset is a listener that closed before it accepted this connection: gone as well.
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused | io::ErrorKind::ConnectionReset) => {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}
