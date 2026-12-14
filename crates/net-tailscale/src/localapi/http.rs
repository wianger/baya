//! The LocalAPI over HTTP/1.0 on tailscaled's local endpoint: a Unix
//! socket on Linux, a named pipe on Windows. The pipe is opened at
//! Identification impersonation level (tokio's default for pipe clients),
//! which tailscaled accepts for every call Collie makes; no `unsafe` is
//! involved.
//!
//! HTTP/1.0 keeps it small: one request per connection, the body runs to
//! the end of the stream, and the IPN bus is one long body of
//! newline-separated JSON objects.
//!
//! Every call has [`CALL`] from connecting to the last byte of its answer,
//! the bus to the head of its own: a tailscaled that takes a connection
//! and says nothing holds nothing up for longer.

use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::{
    AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWriteExt as _, BufReader,
};

use super::{ApiError, Bus, LocalApi, Status, WhoIs};

/// The longest a call may take.
const CALL: Duration = Duration::from_secs(5);
/// Most bytes of a `status` or `whois` body.
const MAX_BODY: u64 = 16 << 20;
/// Most bytes of one IPN bus message (a full network map).
const MAX_LINE: usize = 16 << 20;
/// Ask the bus for the current state at once, so the first change is
/// immediate.
const NOTIFY_INITIAL_STATE: u32 = 2;

#[cfg(unix)]
type Conn = tokio::net::UnixStream;
#[cfg(windows)]
type Conn = tokio::net::windows::named_pipe::NamedPipeClient;

/// Where tailscaled listens on this platform.
#[must_use]
pub fn default_endpoint() -> String {
    if cfg!(windows) {
        r"\\.\pipe\ProtectedPrefix\Administrators\Tailscale\tailscaled".to_owned()
    } else {
        "/var/run/tailscale/tailscaled.sock".to_owned()
    }
}

/// The LocalAPI at a socket path (Unix) or pipe name (Windows).
#[derive(Clone, Debug)]
pub(crate) struct HttpApi {
    endpoint: String,
}

impl HttpApi {
    pub(crate) fn new(endpoint: String) -> Self {
        Self { endpoint }
    }

    #[cfg(unix)]
    async fn connect(&self) -> Result<Conn, ApiError> {
        Conn::connect(&self.endpoint)
            .await
            .map_err(|e| ApiError::Unreachable(format!("{}: {e}", self.endpoint)))
    }

    #[cfg(windows)]
    async fn connect(&self) -> Result<Conn, ApiError> {
        use tokio::net::windows::named_pipe::ClientOptions;
        /// `ERROR_PIPE_BUSY`: every instance is in use; another frees soon.
        const PIPE_BUSY: i32 = 231;
        let mut tries = 0;
        loop {
            match ClientOptions::new().open(&self.endpoint) {
                Ok(pipe) => return Ok(pipe),
                Err(e) if e.raw_os_error() == Some(PIPE_BUSY) && tries < 40 => {
                    tries += 1;
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Err(e) => {
                    return Err(ApiError::Unreachable(format!("{}: {e}", self.endpoint)));
                }
            }
        }
    }

    /// Sends `GET path` and returns the response's status code and the
    /// connection positioned at the body.
    async fn get(&self, path: &str) -> Result<(u16, BufReader<Conn>), ApiError> {
        let mut conn = self.connect().await?;
        let request = format!("GET {path} HTTP/1.0\r\nHost: local-tailscaled.sock\r\n\r\n");
        conn.write_all(request.as_bytes())
            .await
            .map_err(|e| ApiError::Unreachable(e.to_string()))?;
        let mut reader = BufReader::new(conn);
        let code = read_head(&mut reader).await?;
        Ok((code, reader))
    }

    /// `path`'s answer, within [`CALL`].
    async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
    ) -> Result<Option<T>, ApiError> {
        within(path, self.answer(path)).await?
    }

    async fn answer<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
    ) -> Result<Option<T>, ApiError> {
        let (code, reader) = self.get(path).await?;
        let mut body = Vec::new();
        reader
            .take(MAX_BODY)
            .read_to_end(&mut body)
            .await
            .map_err(|e| ApiError::Unreachable(e.to_string()))?;
        match code {
            200 => serde_json::from_slice(&body)
                .map(Some)
                .map_err(|e| ApiError::Malformed(format!("{path}: {e}"))),
            404 => Ok(None),
            _ => Err(ApiError::Status(format!(
                "{code} to {path}: {}",
                String::from_utf8_lossy(&body).trim()
            ))),
        }
    }
}

/// `call`, unless it takes longer than [`CALL`].
async fn within<T>(path: &str, call: impl Future<Output = T>) -> Result<T, ApiError> {
    tokio::time::timeout(CALL, call)
        .await
        .map_err(|_| ApiError::Unreachable(format!("no answer to {path} in {CALL:?}")))
}

/// Reads the status line and headers; returns the status code.
async fn read_head<R: AsyncRead + Unpin>(reader: &mut BufReader<R>) -> Result<u16, ApiError> {
    let mut line = String::new();
    let mut code = None;
    let mut read = 0;
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|e| ApiError::Unreachable(e.to_string()))?;
        read += n;
        if n == 0 || read > 64 << 10 {
            return Err(ApiError::Malformed("a truncated HTTP head".to_owned()));
        }
        let trimmed = line.trim_end();
        if code.is_none() {
            let status = trimmed
                .strip_prefix("HTTP/1.")
                .and_then(|rest| rest.get(2..5))
                .and_then(|c| c.parse().ok())
                .ok_or_else(|| ApiError::Malformed(format!("status line {trimmed:?}")))?;
            code = Some(status);
        } else if trimmed.is_empty() {
            return Ok(code.unwrap_or_default());
        }
    }
}

impl LocalApi for HttpApi {
    type Bus = HttpBus;

    async fn status(&self) -> Result<Status, ApiError> {
        self.get_json("/localapi/v0/status")
            .await?
            .ok_or_else(|| ApiError::Status("404 to status".to_owned()))
    }

    async fn whois(&self, addr: SocketAddr) -> Result<Option<WhoIs>, ApiError> {
        self.get_json(&format!("/localapi/v0/whois?addr={addr}"))
            .await
    }

    async fn watch(&self) -> Result<HttpBus, ApiError> {
        let path = format!("/localapi/v0/watch-ipn-bus?mask={NOTIFY_INITIAL_STATE}");
        let (code, reader) = within(&path, self.get(&path)).await??;
        if code != 200 {
            return Err(ApiError::Status(format!("{code} to watch-ipn-bus")));
        }
        Ok(HttpBus {
            reader,
            line: Vec::new(),
        })
    }
}

#[derive(Debug)]
pub(crate) struct HttpBus {
    reader: BufReader<Conn>,
    line: Vec<u8>,
}

impl Bus for HttpBus {
    async fn changed(&mut self) -> Result<(), ApiError> {
        loop {
            self.line.clear();
            let n = (&mut self.reader)
                .take(MAX_LINE as u64)
                .read_until(b'\n', &mut self.line)
                .await
                .map_err(|e| ApiError::Unreachable(e.to_string()))?;
            if n == 0 {
                return Err(ApiError::Unreachable("the IPN bus ended".to_owned()));
            }
            if self.line.last() != Some(&b'\n') {
                return Err(ApiError::Malformed(
                    "an IPN bus message too long".to_owned(),
                ));
            }
            if !self.line.trim_ascii().is_empty() {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn heads_are_parsed() {
        let mut ok =
            BufReader::new(&b"HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{}"[..]);
        assert_eq!(read_head(&mut ok).await.unwrap(), 200);
        let mut rest = String::new();
        ok.read_to_string(&mut rest).await.unwrap();
        assert_eq!(rest, "{}");
        let mut missing = BufReader::new(&b"HTTP/1.1 404 Not Found\r\n\r\n"[..]);
        assert_eq!(read_head(&mut missing).await.unwrap(), 404);
        let mut garbage = BufReader::new(&b"SSH-2.0\r\n\r\n"[..]);
        assert!(matches!(
            read_head(&mut garbage).await,
            Err(ApiError::Malformed(_))
        ));
        let mut short = BufReader::new(&b"HTTP/1.0 200 OK\r\n"[..]);
        assert!(read_head(&mut short).await.is_err());
    }

    /// A tailscaled that takes the connection and says nothing.
    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn a_tailscaled_that_says_nothing_is_given_up_on() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tailscaled.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let mute = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((conn, _)) = listener.accept().await {
                held.push(conn);
            }
        });
        let api = HttpApi::new(path.to_string_lossy().into_owned());
        let started = tokio::time::Instant::now();
        assert!(matches!(api.status().await, Err(ApiError::Unreachable(_))));
        assert!(matches!(api.watch().await, Err(ApiError::Unreachable(_))));
        assert!(started.elapsed() <= CALL * 2);
        mute.abort();
    }

    #[test]
    fn the_endpoint_is_the_platform_one() {
        let endpoint = default_endpoint();
        assert!(endpoint.ends_with("tailscaled") || endpoint.ends_with("tailscaled.sock"));
    }
}
