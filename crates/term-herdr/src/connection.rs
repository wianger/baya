//! One `hc connect`: JSON-RPC on channel 0, streams on the others.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use core_ports::{PortError, PortResult};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot};

use crate::HcCommand;
use crate::frame::{self, Frame, kind};

/// hc's protocol generation this client speaks.
const GENERATION: u64 = 1;
/// What the core must offer.
const FEATURES: [&str; 3] = ["attach", "events", "resize_notifications"];
/// The reply to `hello` is one line; longer means something else answered.
const MAX_HELLO: usize = 1 << 20;
const HELLO_TIMEOUT: Duration = Duration::from_secs(15);
/// The most bytes of input waiting to be written to hc: past it, typing
/// waits for hc to read, so a terminal that takes nothing holds back its
/// typists rather than the host's memory.
const WRITE_BUDGET: usize = 4 << 20;

/// Where a channel's frames go.
#[derive(Debug)]
pub(crate) enum Sink {
    Forward(mpsc::UnboundedSender<Frame>),
    /// Output nobody reads (the typing side of an attachment): credited and
    /// dropped as it arrives, so the core never holds it back.
    Discard,
}

#[derive(Debug)]
struct Pending {
    reply: oneshot::Sender<PortResult<Value>>,
    /// Registered under the reply's `channel` before the reply is handed
    /// over, so no early frame of the stream is lost.
    opens: Option<Sink>,
}

#[derive(Debug, Default)]
struct Shared {
    next_id: u64,
    pending: HashMap<u64, Pending>,
    channels: HashMap<u32, Sink>,
    dead: bool,
}

/// Bytes for hc's stdin, holding their share of [`WRITE_BUDGET`] until
/// written.
type Write = (Vec<u8>, Option<tokio::sync::OwnedSemaphorePermit>);

#[derive(Debug)]
pub(crate) struct Connection {
    writer: mpsc::UnboundedSender<Write>,
    budget: Arc<tokio::sync::Semaphore>,
    shared: Arc<Mutex<Shared>>,
    child: Mutex<Option<Child>>,
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Deserialize)]
struct RpcError {
    message: String,
    #[serde(default)]
    data: Option<ErrorData>,
}

#[derive(Deserialize)]
struct ErrorData {
    kind: Option<String>,
    hint: Option<String>,
}

/// hc's stable error kinds, reduced to what callers act on.
fn port_error(error: RpcError) -> PortError {
    let (kind, hint) = error.data.map_or((None, None), |d| (d.kind, d.hint));
    let text = match hint {
        Some(hint) if !hint.is_empty() => format!("{} ({hint})", error.message),
        _ => error.message,
    };
    match kind.as_deref() {
        Some("not_found" | "machine_unknown") => PortError::NotFound,
        Some("unavailable") => PortError::Io(text),
        _ => PortError::Refused(text),
    }
}

/// Windows' `CREATE_NO_WINDOW`: a console program started with it gets a hidden console.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

impl Connection {
    /// Starts `hc connect` and switches it to framed mode.
    pub(crate) async fn open(command: &HcCommand) -> PortResult<Arc<Self>> {
        let mut cmd = Command::new(&command.program);
        cmd.arg("connect");
        if let Some(session) = &command.session {
            cmd.args(["--session", session]);
        }
        cmd.envs(command.env.iter().map(|(k, v)| (k, v)));
        // Started from a process without a console (the worker), `hc` would
        // otherwise open an empty window on the host's screen.
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                let what = format!("{}: {e}", command.program.display());
                if e.kind() == std::io::ErrorKind::NotFound {
                    PortError::Absent(what)
                } else {
                    PortError::Io(what)
                }
            })?;
        let mut stdin = child.stdin.take().expect("piped");
        let mut stdout = BufReader::new(child.stdout.take().expect("piped"));

        let hello = json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "hello",
            "params": {"framed": true, "generation": GENERATION},
        });
        let handshake = async {
            let mut line = serde_json::to_vec(&hello).expect("JSON");
            line.push(b'\n');
            stdin.write_all(&line).await?;
            stdin.flush().await?;
            read_line(&mut stdout).await
        };
        let line = tokio::time::timeout(HELLO_TIMEOUT, handshake)
            .await
            .map_err(|_| PortError::Timeout)?
            .map_err(|e| PortError::Io(format!("hc connect: {e}")))?;
        check_hello(&line)?;

        let (writer, mut outbox) = mpsc::unbounded_channel::<Write>();
        tokio::spawn(async move {
            while let Some((bytes, _held)) = outbox.recv().await {
                if stdin.write_all(&bytes).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });
        let shared = Arc::new(Mutex::new(Shared::default()));
        tokio::spawn(read_loop(stdout, Arc::clone(&shared), writer.clone()));
        Ok(Arc::new(Self {
            writer,
            budget: Arc::new(tokio::sync::Semaphore::new(WRITE_BUDGET)),
            shared,
            child: Mutex::new(Some(child)),
        }))
    }

    pub(crate) fn is_alive(&self) -> bool {
        !lock(&self.shared).dead && !self.writer.is_closed()
    }

    /// Ends the connection: pending calls fail, streams end.
    pub(crate) fn kill(&self) {
        fail_all(&self.shared);
        if let Some(child) = self
            .child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
        {
            let _ = child.start_kill();
        }
    }

    pub(crate) fn send_frame(&self, channel: u32, kind: u8, payload: &[u8]) -> PortResult<()> {
        self.writer
            .send((frame::encode(channel, kind, payload), None))
            .map_err(|_| PortError::Closed)
    }

    /// Sends input once there is room for it among the bytes not yet
    /// written.
    pub(crate) async fn send_input(&self, channel: u32, payload: &[u8]) -> PortResult<()> {
        let share = u32::try_from(payload.len().min(WRITE_BUDGET)).expect("within the budget");
        let held = Arc::clone(&self.budget)
            .acquire_many_owned(share)
            .await
            .map_err(|_| PortError::Closed)?;
        self.writer
            .send((frame::encode(channel, kind::DATA, payload), Some(held)))
            .map_err(|_| PortError::Closed)
    }

    /// Stops a stream from this side; later frames for it are dropped.
    pub(crate) fn close_channel(&self, channel: u32) {
        if lock(&self.shared).channels.remove(&channel).is_some() {
            let _ = self.send_frame(channel, kind::CLOSE, &[]);
        }
    }

    pub(crate) async fn call(
        &self,
        method: &str,
        params: Value,
        limit: Duration,
    ) -> PortResult<Value> {
        self.request(method, params, None, limit).await
    }

    /// Calls a method that opens a stream; returns its channel and the
    /// whole reply.
    pub(crate) async fn open_channel(
        &self,
        method: &str,
        params: Value,
        sink: Sink,
        limit: Duration,
    ) -> PortResult<(u32, Value)> {
        let reply = self.request(method, params, Some(sink), limit).await?;
        let channel = channel_of(&reply)
            .ok_or_else(|| PortError::Corrupt(format!("{method} opened no channel")))?;
        Ok((channel, reply))
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        opens: Option<Sink>,
        limit: Duration,
    ) -> PortResult<Value> {
        let (tx, rx) = oneshot::channel();
        let id = {
            let mut shared = lock(&self.shared);
            if shared.dead {
                return Err(PortError::Closed);
            }
            shared.next_id += 1;
            let id = shared.next_id;
            shared.pending.insert(id, Pending { reply: tx, opens });
            id
        };
        let mut waiting = Waiting {
            conn: self,
            id,
            rx: Some(rx),
        };
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.send_frame(0, kind::DATA, &serde_json::to_vec(&message).expect("JSON"))?;
        let rx = waiting.rx.as_mut().expect("until taken");
        let reply = tokio::time::timeout(limit, rx)
            .await
            .map_err(|_| PortError::Timeout)?;
        waiting.rx = None;
        reply.map_err(|_| PortError::Closed)?
    }
}

/// A call waiting for its reply. Given up on (timed out, or its caller
/// gone), it is taken back; a reply already there that opened a stream has
/// that stream closed, as nobody will read it.
struct Waiting<'a> {
    conn: &'a Connection,
    id: u64,
    /// Taken once the reply is in the caller's hands.
    rx: Option<oneshot::Receiver<PortResult<Value>>>,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let Some(mut rx) = self.rx.take() else {
            return;
        };
        // Under the lock the reader either has not answered yet, and never
        // will to this call, or has answered into `rx` already.
        if lock(&self.conn.shared).pending.remove(&self.id).is_some() {
            return;
        }
        if let Ok(Ok(result)) = rx.try_recv()
            && let Some(channel) = channel_of(&result)
        {
            self.conn.close_channel(channel);
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.kill();
    }
}

async fn read_line(stdout: &mut BufReader<ChildStdout>) -> std::io::Result<Vec<u8>> {
    let mut line = Vec::new();
    loop {
        let available = stdout.fill_buf().await?;
        if available.is_empty() {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        if let Some(end) = available.iter().position(|b| *b == b'\n') {
            line.extend_from_slice(&available[..end]);
            stdout.consume(end + 1);
            return Ok(line);
        }
        line.extend_from_slice(available);
        let used = available.len();
        stdout.consume(used);
        if line.len() > MAX_HELLO {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "no hello reply",
            ));
        }
    }
}

fn check_hello(line: &[u8]) -> PortResult<()> {
    #[derive(Deserialize)]
    struct Reply {
        result: Option<HelloResult>,
        error: Option<RpcError>,
    }
    #[derive(Deserialize)]
    struct HelloResult {
        generation: u64,
        framed: bool,
        features: Vec<String>,
    }
    let reply: Reply =
        serde_json::from_slice(line).map_err(|e| PortError::Corrupt(format!("hc hello: {e}")))?;
    if let Some(error) = reply.error {
        return Err(port_error(error));
    }
    let hello = reply
        .result
        .ok_or_else(|| PortError::Corrupt("hc hello without result".to_owned()))?;
    if hello.generation != GENERATION || !hello.framed {
        return Err(PortError::Refused(format!(
            "hc speaks protocol generation {}, framed {}",
            hello.generation, hello.framed
        )));
    }
    if let Some(missing) = FEATURES
        .iter()
        .find(|f| !hello.features.iter().any(|have| have == *f))
    {
        return Err(PortError::Refused(format!(
            "hc lacks `{missing}`: update herdr"
        )));
    }
    Ok(())
}

fn fail_all(shared: &Mutex<Shared>) {
    let mut shared = lock(shared);
    shared.dead = true;
    for (_, pending) in shared.pending.drain() {
        let _ = pending.reply.send(Err(PortError::Closed));
    }
    // Dropping the senders ends every stream.
    shared.channels.clear();
}

async fn read_loop(
    mut stdout: BufReader<ChildStdout>,
    shared: Arc<Mutex<Shared>>,
    writer: mpsc::UnboundedSender<Write>,
) {
    while let Ok(Some(frame)) = frame::read(&mut stdout).await {
        if frame.channel == 0 {
            if frame.kind == kind::DATA {
                match reply(&shared, &frame.payload) {
                    Ok(None) => {}
                    Ok(Some(orphan)) => {
                        let _ = writer.send((frame::encode(orphan, kind::CLOSE, &[]), None));
                    }
                    // Not JSON-RPC: this is no hc to talk to.
                    Err(_) => break,
                }
            }
            continue;
        }
        let mut shared = lock(&shared);
        let channel = frame.channel;
        let closing = frame.kind == kind::CLOSE;
        match shared.channels.get(&channel) {
            Some(Sink::Forward(tx)) => {
                // A receiver that went away detaches on its own.
                let _ = tx.send(frame);
            }
            Some(Sink::Discard) if frame.kind == kind::DATA => {
                let consumed = u32::try_from(frame.payload.len()).expect("at most 16 MiB");
                let credit = frame::encode(channel, kind::CREDIT, &consumed.to_le_bytes());
                let _ = writer.send((credit, None));
            }
            // Closed from this side, or nothing to do.
            Some(Sink::Discard) | None => {}
        }
        if closing {
            shared.channels.remove(&channel);
        }
    }
    fail_all(&shared);
}

fn channel_of(result: &Value) -> Option<u32> {
    result
        .get("channel")
        .and_then(Value::as_u64)
        .and_then(|c| u32::try_from(c).ok())
}

/// Hands a reply to its caller. Returns a stream nobody waits for any more
/// (its caller timed out), to close; errors on a message that is not
/// JSON-RPC.
fn reply(shared: &Mutex<Shared>, payload: &[u8]) -> Result<Option<u32>, serde_json::Error> {
    #[derive(Deserialize)]
    struct Message {
        id: Option<u64>,
        result: Option<Value>,
        error: Option<RpcError>,
    }
    let message: Message = serde_json::from_slice(payload)?;
    // Notifications on channel 0 belong to plain mode; nothing waits.
    let Some(id) = message.id else {
        return Ok(None);
    };
    let mut shared = lock(shared);
    let Some(pending) = shared.pending.remove(&id) else {
        return Ok(message.result.as_ref().and_then(channel_of));
    };
    let outcome = match (message.result, message.error) {
        (_, Some(error)) => Err(port_error(error)),
        (Some(result), None) => {
            if let (Some(sink), Some(channel)) = (pending.opens, channel_of(&result)) {
                shared.channels.insert(channel, sink);
            }
            Ok(result)
        }
        (None, None) => Ok(Value::Null),
    };
    let _ = pending.reply.send(outcome);
    Ok(None)
}

#[cfg(test)]
mod tests;
