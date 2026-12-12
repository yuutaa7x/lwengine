//! OS-specific IPC transport: named pipe on Windows, Unix socket elsewhere.
//!
//! This module is the only place in `lwe-core` allowed to use `cfg` for OS
//! differences (see `AGENTS.md`, INV-2 exception for OS shims). It carries no
//! domain logic.

use std::fmt;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf,
};

use super::{Request, Response};

/// Upper bound for one protocol line (defensive; local clients only).
const MAX_LINE: u64 = 1 << 20;

/// A local IPC endpoint: a named pipe on Windows, a socket path elsewhere.
///
/// The daemon listens on [`Endpoint::user_default`]; explicit endpoints exist so
/// tests (and side-by-side dev daemons) can bind without touching the real one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint(String);

impl Endpoint {
    /// Build an endpoint from an OS-specific address: `\\.\pipe\<name>` on
    /// Windows, a filesystem path elsewhere.
    pub fn new(address: impl Into<String>) -> Self {
        Self(address.into())
    }

    /// The address passed to the OS.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The per-user endpoint the daemon listens on by default.
    pub fn user_default() -> Self {
        Self(default_address())
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn default_address() -> String {
    #[cfg(windows)]
    {
        PIPE_NAME.to_owned()
    }
    #[cfg(not(windows))]
    {
        socket_path().display().to_string()
    }
}

/// Human-readable endpoint used in logs and error messages.
pub fn endpoint_description() -> String {
    default_address()
}

/// Read one protocol line from a connection, bounded by [`MAX_LINE`].
async fn read_response_line(connection: &mut Connection) -> io::Result<String> {
    let mut reader = BufReader::new((&mut *connection).take(MAX_LINE));
    let mut response_line = String::new();
    reader.read_line(&mut response_line).await?;
    Ok(response_line)
}

impl Connection {
    /// Send one request and read one response.
    pub async fn call(&mut self, request: &Request) -> io::Result<Response> {
        let line = super::encode_line(request).map_err(io::Error::other)?;
        self.write_all(line.as_bytes()).await?;
        self.flush().await?;
        let response_line = read_response_line(self).await?;
        if response_line.trim().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "daemon closed the connection without responding",
            ));
        }
        super::decode_line(&response_line).map_err(io::Error::other)
    }
}

/// Connect to a running daemon, retrying briefly while it starts up.
pub async fn connect() -> io::Result<Connection> {
    connect_at(&Endpoint::user_default()).await
}

/// Connect to a daemon on an explicit endpoint, retrying briefly.
pub async fn connect_at(endpoint: &Endpoint) -> io::Result<Connection> {
    let mut last_error = None;
    for attempt in 0..5 {
        match connect_once(endpoint) {
            Ok(connection) => return Ok(connection),
            Err(error) => {
                last_error = Some(error);
                if attempt < 4 {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
        }
    }
    Err(last_error.unwrap_or_else(|| io::Error::other("failed to connect to the daemon")))
}

/// Send a single request over a fresh connection.
pub async fn call(request: &Request) -> io::Result<Response> {
    call_at(&Endpoint::user_default(), request).await
}

/// Send a single request over a fresh connection to an explicit endpoint.
pub async fn call_at(endpoint: &Endpoint, request: &Request) -> io::Result<Response> {
    let mut connection = connect_at(endpoint).await?;
    connection.call(request).await
}

// ---------------------------------------------------------------------------
// Windows: named pipe
// ---------------------------------------------------------------------------

#[cfg(windows)]
const PIPE_NAME: &str = r"\\.\pipe\lwengine";

#[cfg(windows)]
fn connect_once(endpoint: &Endpoint) -> io::Result<Connection> {
    use tokio::net::windows::named_pipe::ClientOptions;

    let client = ClientOptions::new().open(endpoint.as_str())?;
    Ok(Connection {
        inner: ConnectionInner::PipeClient(client),
    })
}

#[cfg(windows)]
fn create_pipe(
    address: &str,
    first: bool,
) -> io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    use tokio::net::windows::named_pipe::ServerOptions;

    let mut options = ServerOptions::new();
    // The default DACL restricts access to the owning user and SYSTEM; the
    // daemon never runs elevated, so this matches "same user only".
    options.first_pipe_instance(first);
    options.create(address)
}

// ---------------------------------------------------------------------------
// Unix: domain socket
// ---------------------------------------------------------------------------

#[cfg(not(windows))]
fn socket_path() -> std::path::PathBuf {
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        return std::path::PathBuf::from(runtime).join("lwengine.sock");
    }
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "default".to_owned());
    std::env::temp_dir().join(format!("lwengine-{user}.sock"))
}

#[cfg(not(windows))]
fn connect_once(endpoint: &Endpoint) -> io::Result<Connection> {
    let stream = std::os::unix::net::UnixStream::connect(endpoint.as_str())?;
    stream.set_nonblocking(true)?;
    let stream = tokio::net::UnixStream::from_std(stream)?;
    Ok(Connection {
        inner: ConnectionInner::Unix(stream),
    })
}

// ---------------------------------------------------------------------------
// Shared connection type
// ---------------------------------------------------------------------------

/// A bidirectional IPC connection.
#[derive(Debug)]
pub struct Connection {
    inner: ConnectionInner,
}

#[derive(Debug)]
enum ConnectionInner {
    #[cfg(windows)]
    PipeClient(tokio::net::windows::named_pipe::NamedPipeClient),
    #[cfg(windows)]
    PipeServer(tokio::net::windows::named_pipe::NamedPipeServer),
    #[cfg(not(windows))]
    Unix(tokio::net::UnixStream),
}

impl AsyncRead for Connection {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match &mut self.get_mut().inner {
            #[cfg(windows)]
            ConnectionInner::PipeClient(pipe) => Pin::new(pipe).poll_read(cx, buf),
            #[cfg(windows)]
            ConnectionInner::PipeServer(pipe) => Pin::new(pipe).poll_read(cx, buf),
            #[cfg(not(windows))]
            ConnectionInner::Unix(stream) => Pin::new(stream).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Connection {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match &mut self.get_mut().inner {
            #[cfg(windows)]
            ConnectionInner::PipeClient(pipe) => Pin::new(pipe).poll_write(cx, buf),
            #[cfg(windows)]
            ConnectionInner::PipeServer(pipe) => Pin::new(pipe).poll_write(cx, buf),
            #[cfg(not(windows))]
            ConnectionInner::Unix(stream) => Pin::new(stream).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut().inner {
            #[cfg(windows)]
            ConnectionInner::PipeClient(pipe) => Pin::new(pipe).poll_flush(cx),
            #[cfg(windows)]
            ConnectionInner::PipeServer(pipe) => Pin::new(pipe).poll_flush(cx),
            #[cfg(not(windows))]
            ConnectionInner::Unix(stream) => Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut().inner {
            #[cfg(windows)]
            ConnectionInner::PipeClient(pipe) => Pin::new(pipe).poll_shutdown(cx),
            #[cfg(windows)]
            ConnectionInner::PipeServer(pipe) => Pin::new(pipe).poll_shutdown(cx),
            #[cfg(not(windows))]
            ConnectionInner::Unix(stream) => Pin::new(stream).poll_shutdown(cx),
        }
    }
}

// ---------------------------------------------------------------------------
// Listener
// ---------------------------------------------------------------------------

/// Accepts local connections. Created with [`bind`].
#[derive(Debug)]
pub struct Listener {
    inner: ListenerInner,
}

#[derive(Debug)]
enum ListenerInner {
    #[cfg(windows)]
    Pipe {
        endpoint: Endpoint,
        pending: Option<tokio::net::windows::named_pipe::NamedPipeServer>,
    },
    #[cfg(not(windows))]
    Unix(tokio::net::UnixListener),
}

/// Start listening on the per-user endpoint.
pub fn bind() -> io::Result<Listener> {
    bind_at(&Endpoint::user_default())
}

/// Start listening on an explicit endpoint.
pub fn bind_at(endpoint: &Endpoint) -> io::Result<Listener> {
    #[cfg(windows)]
    {
        let pending = create_pipe(endpoint.as_str(), true)?;
        Ok(Listener {
            inner: ListenerInner::Pipe {
                endpoint: endpoint.clone(),
                pending: Some(pending),
            },
        })
    }
    #[cfg(not(windows))]
    {
        let path = std::path::PathBuf::from(endpoint.as_str());
        if path.exists() {
            match std::os::unix::net::UnixStream::connect(&path) {
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        format!("another daemon is already listening on {}", path.display()),
                    ));
                }
                Err(_) => {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
        let listener = tokio::net::UnixListener::bind(&path)?;
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(Listener {
            inner: ListenerInner::Unix(listener),
        })
    }
}

impl Listener {
    /// Accept the next connection.
    pub async fn accept(&mut self) -> io::Result<Connection> {
        match &mut self.inner {
            #[cfg(windows)]
            ListenerInner::Pipe { endpoint, pending } => {
                let endpoint = endpoint.clone();
                let server = pending.take().ok_or_else(|| {
                    io::Error::other("named pipe listener is missing its pending instance")
                })?;
                server.connect().await?;
                // Re-arm immediately so the next client can connect.
                *pending = Some(create_pipe(endpoint.as_str(), false)?);
                Ok(Connection {
                    inner: ConnectionInner::PipeServer(server),
                })
            }
            #[cfg(not(windows))]
            ListenerInner::Unix(listener) => {
                let (stream, _address) = listener.accept().await?;
                Ok(Connection {
                    inner: ConnectionInner::Unix(stream),
                })
            }
        }
    }
}
