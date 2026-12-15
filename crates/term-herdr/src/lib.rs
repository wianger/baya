//! `TerminalRuntime` over herdr (design §5): terminals live in herdr's
//! core (`hc`) and outlive Collie; this crate speaks hc's framed protocol
//! through `hc connect`, which finds or starts the core.
//!
//! - Calls are JSON-RPC on channel 0. One that gets no answer in time
//!   means hc stopped answering here: the connection is dropped and the
//!   next call starts a new one (waits that hc itself holds open, like
//!   `terminal.send`, get longer).
//! - Streams (attachments, events) have their own channels with credit:
//!   each frame is credited as it is handed to the caller, so a slow
//!   reader slows hc down instead of piling up output here, and one that
//!   falls far behind gets a repaint from hc.
//! - hc answers terminal queries itself; nothing here writes back to a
//!   program except input.

mod attach;
mod connection;
mod events;
mod foreground;
mod frame;
mod wire;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use core_ports::{
    PortError, PortResult, RunSpec, TermExit, TermInfo, TermProfile, TermState, TermWait,
    TerminalRuntime,
};
use core_schema::ids::TermId;
use core_schema::term::CellPx;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

pub use attach::HerdrAttachment;
use connection::{Connection, Sink};
pub use events::HerdrEvents;

/// How long hc gets to answer a call.
const ANSWER: Duration = Duration::from_secs(20);
/// `terminal.send` and `keys` wait for a quiet moment (send for a draft,
/// up to a minute) before answering.
const TYPING: Duration = Duration::from_secs(90);
/// One `terminal.wait` round; the wait goes on until the program stops.
const WAIT_ROUND_S: f64 = 60.0;

/// Which `hc` to run, and how.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HcCommand {
    pub program: PathBuf,
    /// An hc session other than the user's own (`--session`).
    pub session: Option<String>,
    /// Set for `hc connect`, and for the core it starts: an isolated core
    /// gets its own `XDG_*` folders this way.
    pub env: Vec<(String, OsString)>,
}

impl HcCommand {
    /// A core of its own: session `session`, with its state, socket and
    /// settings under `root` instead of the user's, and nothing read from
    /// the user's home. `root` must be short on Unix, where the socket
    /// path is limited to about a hundred bytes.
    #[must_use]
    pub fn isolated(program: PathBuf, session: &str, root: &Path) -> Self {
        let dir = |name: &str| root.join(name).into_os_string();
        Self {
            program,
            session: Some(session.to_owned()),
            env: vec![
                ("HOME".to_owned(), root.as_os_str().to_owned()),
                ("XDG_RUNTIME_DIR".to_owned(), dir("run")),
                ("XDG_STATE_HOME".to_owned(), dir("state")),
                ("XDG_CONFIG_HOME".to_owned(), dir("config")),
            ],
        }
    }
}

impl Default for HcCommand {
    fn default() -> Self {
        Self {
            program: PathBuf::from("hc"),
            session: None,
            env: Vec::new(),
        }
    }
}

/// Terminals in herdr's core.
#[derive(Debug)]
pub struct HerdrRuntime {
    command: HcCommand,
    connection: tokio::sync::Mutex<Option<Arc<Connection>>>,
}

impl HerdrRuntime {
    /// Connects on first use.
    #[must_use]
    pub fn new(command: HcCommand) -> Self {
        Self {
            command,
            connection: tokio::sync::Mutex::new(None),
        }
    }

    async fn connection(&self) -> PortResult<Arc<Connection>> {
        let mut slot = self.connection.lock().await;
        if let Some(conn) = slot.as_ref()
            && conn.is_alive()
        {
            return Ok(Arc::clone(conn));
        }
        let conn = Connection::open(&self.command).await?;
        *slot = Some(Arc::clone(&conn));
        Ok(conn)
    }

    async fn call(&self, method: &str, params: Value, limit: Duration) -> PortResult<Value> {
        let conn = self.connection().await?;
        let result = conn.call(method, params, limit).await;
        if result == Err(PortError::Timeout) && limit == ANSWER {
            // hc stopped answering on this connection; start over.
            conn.kill();
        }
        result
    }

    /// Stops this session's core and every program in it. For tests on a
    /// private session; never called on the user's own.
    ///
    /// # Errors
    /// When hc cannot be reached.
    pub async fn stop_server(&self) -> PortResult<()> {
        self.call("server.stop", json!({}), ANSWER).await.map(drop)
    }

    /// How the program a wait followed ended: the record's reason when
    /// it finished; a kept terminal stays live and only lost its program.
    async fn exit(&self, id: TermId, waited: Waited) -> PortResult<TermExit> {
        Ok(match self.get(id).await?.state {
            TermState::Finished(exit) => exit,
            TermState::Live => TermExit {
                code: waited.exit_code,
                signal: waited.signal,
                reason: "lost".to_owned(),
            },
        })
    }
}

/// One `terminal.wait` round.
#[derive(Deserialize)]
struct Waited {
    /// False for a check-in (timeout, or a message to the waiter).
    ended: bool,
    reason: String,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    exit_code: Option<i32>,
    #[serde(default)]
    signal: Option<i32>,
}

fn terminal(id: TermId) -> PortResult<Value> {
    Ok(json!({"terminal": wire::address(id)?}))
}

fn with(id: TermId, extra: Value) -> PortResult<Value> {
    let mut params = terminal(id)?;
    if let (Value::Object(params), Value::Object(extra)) = (&mut params, extra) {
        params.extend(extra);
    }
    Ok(params)
}

/// What hc's terminals are like: it tells programs a cell is 10 by 20
/// pixels (CSI 16t answers `6;20;10`), and treats a grapheme cluster as
/// one character (mode 2027, Ghostty's default), after a full reset too.
pub const PROFILE: TermProfile = TermProfile {
    cell_px: CellPx {
        width: 10,
        height: 20,
    },
    grapheme_clusters: true,
};

impl TerminalRuntime for HerdrRuntime {
    type Attachment = HerdrAttachment;
    type Events = HerdrEvents;

    fn profile(&self) -> TermProfile {
        PROFILE
    }

    async fn list(&self) -> PortResult<Vec<TermInfo>> {
        let result = self
            .call("terminal.list", json!({"all": true}), ANSWER)
            .await?;
        let mut all = wire::locals(result.get("terminals").cloned().unwrap_or(Value::Null))?;
        foreground::fill(&mut all).await;
        Ok(all)
    }

    async fn run(&self, spec: RunSpec) -> PortResult<TermInfo> {
        if spec.cols == 0 || spec.rows == 0 {
            return Err(PortError::Refused(
                "a terminal needs at least one cell".to_owned(),
            ));
        }
        let mut params = json!({
            "cwd": spec.cwd,
            "env": spec.env,
            "labels": spec.labels,
            "size": {"cols": spec.cols, "rows": spec.rows},
            // Collie's terminals belong to nobody: they neither end with
            // a parent nor type notes into one.
            "no_parent": true,
            "no_notify": true,
        });
        if !spec.argv.is_empty() {
            params["argv"] = json!(spec.argv);
        }
        let mut info = wire::local(self.call("terminal.run", params, ANSWER).await?)?;
        foreground::fill(std::slice::from_mut(&mut info)).await;
        Ok(info)
    }

    async fn get(&self, id: TermId) -> PortResult<TermInfo> {
        let mut info = wire::local(self.call("terminal.get", terminal(id)?, ANSWER).await?)?;
        foreground::fill(std::slice::from_mut(&mut info)).await;
        Ok(info)
    }

    async fn attach(&self, id: TermId, history: u32) -> PortResult<HerdrAttachment> {
        #[derive(Deserialize)]
        struct Reply {
            resize_notifications: bool,
            terminal: wire::Terminal,
        }
        let conn = self.connection().await?;
        let (tx, rx) = mpsc::unbounded_channel();
        // An observer never sets the size; hc wants one all the same.
        let params = with(
            id,
            json!({
                "cols": 1,
                "rows": 1,
                "observe": true,
                "resize_notifications": true,
                "history": history,
            }),
        )?;
        let (channel, reply) = conn
            .open_channel("terminal.attach", params, Sink::Forward(tx), ANSWER)
            .await?;
        let size = (|| {
            let reply: Reply = wire::parse("attach", reply)?;
            if !reply.resize_notifications {
                return Err(PortError::Refused(
                    "hc does not announce resizes on this path: update herdr".to_owned(),
                ));
            }
            let info = reply.terminal.info()?.ok_or_else(|| {
                PortError::Corrupt("hc attached another machine's terminal".to_owned())
            })?;
            Ok(((info.cols, info.rows), info.created_ms))
        })();
        let (size, created_ms) = size.inspect_err(|_| conn.close_channel(channel))?;
        Ok(HerdrAttachment::new(
            conn,
            wire::address(id)?,
            (channel, rx),
            size,
            created_ms,
            ANSWER,
        ))
    }

    async fn events(&self) -> PortResult<HerdrEvents> {
        let conn = self.connection().await?;
        let (tx, rx) = mpsc::unbounded_channel();
        let (channel, reply) = conn
            .open_channel("events.subscribe", json!({}), Sink::Forward(tx), ANSWER)
            .await?;
        // On failure the stream is closed as the half-built value drops.
        HerdrEvents::new(conn, channel, rx, reply)
    }

    async fn send(&self, id: TermId, text: String) -> PortResult<()> {
        self.call("terminal.send", with(id, json!({"text": text}))?, TYPING)
            .await
            .map(drop)
    }

    async fn keys(&self, id: TermId, keys: Vec<String>) -> PortResult<()> {
        self.call("terminal.keys", with(id, json!({"keys": keys}))?, TYPING)
            .await
            .map(drop)
    }

    async fn read(&self, id: TermId, history: u32) -> PortResult<String> {
        #[derive(Deserialize)]
        struct Read {
            text: String,
        }
        let result = self
            .call(
                "terminal.read",
                with(id, json!({"lines": history}))?,
                ANSWER,
            )
            .await?;
        Ok(wire::parse::<Read>("read", result)?.text)
    }

    async fn label(&self, id: TermId, labels: BTreeMap<String, String>) -> PortResult<()> {
        self.call(
            "terminal.label",
            with(id, json!({"labels": labels}))?,
            ANSWER,
        )
        .await
        .map(drop)
    }

    async fn wait(&self, id: TermId) -> PortResult<TermWait> {
        let params = with(id, json!({"timeout": WAIT_ROUND_S}))?;
        loop {
            let result = self.call("terminal.wait", params.clone(), TYPING).await?;
            let waited: Waited = wire::parse("wait", result)?;
            if !waited.ended {
                continue;
            }
            return match waited.reason.as_str() {
                "status" => Ok(TermWait::Status(waited.status.unwrap_or_default())),
                "exit" => Ok(TermWait::Exited(self.exit(id, waited).await?)),
                other => Err(PortError::Corrupt(format!("hc wait ended by {other}"))),
            };
        }
    }

    async fn kill(&self, id: TermId) -> PortResult<()> {
        self.call("terminal.kill", terminal(id)?, ANSWER)
            .await
            .map(drop)
    }

    async fn remove(&self, id: TermId) -> PortResult<()> {
        self.call("terminal.rm", terminal(id)?, ANSWER)
            .await
            .map(drop)
    }
}
