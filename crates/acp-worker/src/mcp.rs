//! `acp-worker mcp <endpoint>`: the Coordination MCP server the agent is
//! given (design §6), over stdio.
//!
//! Shared resources and topics:
//! - `claim {resource}`: take a resource now, or learn who holds it;
//! - `release {resource}`;
//! - `wait {resource}`: wait until the resource is free and take it
//!   (refused at once if that would deadlock, ended if a deadlock is found
//!   later), or `wait {topic}`: wait for the next message posted there;
//! - `notify {topic, message}`: post to everyone waiting on the topic.
//!
//! Other sessions of the caller's tree, on any host of the Trust Ring:
//! `session_spawn`, `session_send`, `session_wait`, `session_read`,
//! `session_list` and `session_cancel`.
//!
//! Each call goes to the session's worker over its IPC endpoint and on to
//! the host's daemon; with no daemon running the answer says to retry.
//! Newline-delimited JSON-RPC, written by hand: the protocol is four
//! methods.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use core_ports::{Duplex as _, PortError, WorkerEndpoint, WorkerIpc as _};
use core_schema::codec;
use core_schema::collab::{
    ChangeKind, Delivery, Liveness, ReadOut, ReadView, SessionRef, SessionRequest, SessionSummary,
    Spawn, WaitLimit, WaitUntil, Waited, WorkspaceMode,
};
use core_schema::hex::hex;
use core_schema::ids::TurnId;
use core_schema::worker::{
    CoordOutcome, CoordRequest, FromWorker, ResourceRequest, ToWorker, WORKER_HASH, WorkerHello,
    WorkerReply, WorkerRequest,
};
use ipc_local::LocalIpc;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

/// MCP revisions this server speaks, newest first.
const VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// How long what is written may take to go out once stdin has closed.
pub const DRAIN: std::time::Duration = std::time::Duration::from_secs(2);

/// Serves the agent on stdin/stdout until it closes stdin: then the
/// calls still out end unanswered (each closes its connection, and the
/// worker lets go of what it asked), and what is written already goes
/// out within [`DRAIN`].
///
/// # Errors
/// Failures to read stdin or write stdout.
pub async fn run(endpoint: WorkerEndpoint) -> std::io::Result<()> {
    let (out, mut lines) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(message) = lines.recv().await {
            let mut line = message.to_string();
            line.push('\n');
            stdout.write_all(line.as_bytes()).await?;
            stdout.flush().await?;
        }
        Ok::<_, std::io::Error>(())
    });
    // Tool calls in flight, by request ID: a cancelled one is dropped,
    // which closes its connection, and the worker lets go of what it asked.
    let calls: Arc<Mutex<HashMap<String, AbortHandle>>> = Arc::default();
    let mut stdin = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = stdin.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            let _ = out.send(error(&Value::Null, -32700, "not JSON"));
            continue;
        };
        let Some(id) = message.get("id").cloned() else {
            // Notifications need no answer; a cancellation stops its call,
            // which then answers nothing (MCP: cancellation).
            if message.get("method").and_then(Value::as_str) == Some("notifications/cancelled")
                && let Some(request) = message.pointer("/params/requestId")
                && let Some(call) = calls
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&request.to_string())
            {
                call.abort();
            }
            continue;
        };
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "initialize" => {
                let _ = out.send(result(&id, initialized(&params)));
            }
            "ping" => {
                let _ = out.send(result(&id, json!({})));
            }
            "tools/list" => {
                let _ = out.send(result(&id, json!({ "tools": tools() })));
            }
            "tools/call" => {
                // Calls run side by side: a wait must not hold up the rest.
                let (out, endpoint, done) = (out.clone(), endpoint.clone(), calls.clone());
                let key = id.to_string();
                let mut in_flight = calls.lock().unwrap_or_else(PoisonError::into_inner);
                let call = tokio::spawn(async move {
                    let answer = match request(&params) {
                        Ok(request) => {
                            outcome_text(&request, ask(&endpoint, request.clone()).await)
                        }
                        Err(why) => (why, true),
                    };
                    let (text, is_error) = answer;
                    done.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .remove(&id.to_string());
                    let _ = out.send(result(
                        &id,
                        json!({
                            "content": [{ "type": "text", "text": text }],
                            "isError": is_error,
                        }),
                    ));
                });
                in_flight.insert(key, call.abort_handle());
            }
            other => {
                let _ = out.send(error(&id, -32601, &format!("no method {other}")));
            }
        }
    }
    // No one reads the answers of the calls still out.
    for (_, call) in calls.lock().unwrap_or_else(PoisonError::into_inner).drain() {
        call.abort();
    }
    drop(out);
    let drained = tokio::time::timeout(DRAIN, writer).await;
    match drained {
        Ok(written) => written.map_err(std::io::Error::other)?,
        // A reader that stopped reading too: what is left is dropped.
        Err(_) => Ok(()),
    }
}

/// The answer to `initialize`: the revision asked for if spoken here,
/// else the newest.
fn initialized(params: &Value) -> Value {
    let asked = params.get("protocolVersion").and_then(Value::as_str);
    let version = asked
        .filter(|v| VERSIONS.contains(v))
        .unwrap_or(VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "collie", "version": env!("CARGO_PKG_VERSION") },
        "instructions": "Coordinate with other agents: claim or wait for \
            a shared resource (a file, a port, a branch) before using it and \
            release it after; notify a topic to wake agents waiting on it. \
            Spawn sessions to work beside you, on this host or another, then \
            send them prompts, wait for them and read their replies and diffs. \
            Sessions are named <host>:<session> as session_list shows them.",
    })
}

fn result(id: &Value, result: Value) -> Value {
    let mut message = json!({ "jsonrpc": "2.0", "id": id });
    message["result"] = result;
    message
}

fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn tools() -> Value {
    let mut tools = coord_tools();
    if let (Value::Array(all), Value::Array(more)) = (&mut tools, session_tools()) {
        all.extend(more);
    }
    tools
}

/// The `timeout_s` of a waiting tool.
fn timeout() -> Value {
    json!({
        "type": "integer",
        "minimum": 1,
        "maximum": WaitLimit::MAX_SECS,
        "description": "Give up after this many seconds (timed_out); what this session holds, it keeps. Waits as long as it takes if left out.",
    })
}

/// A waiting tool's `timeout_s`.
fn limit(arguments: &Value) -> Result<Option<WaitLimit>, String> {
    match arguments.get("timeout_s") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .and_then(WaitLimit::from_secs)
            .map(Some)
            .ok_or_else(|| format!("`timeout_s` must be between 1 and {}", WaitLimit::MAX_SECS)),
    }
}

/// The resource and topic tools.
fn coord_tools() -> Value {
    let string = |description: &str| json!({ "type": "string", "description": description });
    json!([
        {
            "name": "claim",
            "description": "Take a shared resource for this session, or learn which session holds it. Never waits.",
            "inputSchema": {
                "type": "object",
                "properties": { "resource": string("Any agreed name, such as a path or a port.") },
                "required": ["resource"],
            },
        },
        {
            "name": "release",
            "description": "Give back a resource this session holds.",
            "inputSchema": {
                "type": "object",
                "properties": { "resource": string("The resource to release.") },
                "required": ["resource"],
            },
        },
        {
            "name": "wait",
            "description": "Wait until a resource is free and take it (refused at once if waiting would deadlock, and ended if a deadlock through it is found later), or wait for the next message on a topic. Give exactly one of resource and topic.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "resource": string("Wait for this resource and hold it."),
                    "topic": string("Wait for the next message posted on this topic."),
                    "timeout_s": timeout(),
                },
            },
        },
        {
            "name": "notify",
            "description": "Post a message to every session waiting on a topic.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "topic": string("The topic."),
                    "message": string("What to tell them."),
                },
                "required": ["topic", "message"],
            },
        },
    ])
}

/// The session tools.
fn session_tools() -> Value {
    let string = |description: &str| json!({ "type": "string", "description": description });
    json!([
        {
            "name": "session_spawn",
            "description": "Start a session of another agent with a first prompt. Returns its name and first turn at once; use session_wait to wait for it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent": string("An agent the target host has configured."),
                    "prompt": string("Its first prompt."),
                    "workspace": {
                        "type": "string",
                        "enum": ["direct", "worktree", "snapshot"],
                        "description": "direct: work in this session's directory; worktree (the default): a worktree on a branch of its own; snapshot: a detached copy of this session's current work, uncommitted changes included (this host only).",
                    },
                    "target_host": string("A host ID or label; this host if left out."),
                    "repo": string("For a worktree: a repository alias or absolute path on the target host; this session's repository if left out."),
                    "base": string("For a worktree: the revision to start from; the repository's HEAD if left out."),
                    "mode": string("The agent's mode, if it has modes."),
                },
                "required": ["agent", "prompt"],
            },
        },
        {
            "name": "session_send",
            "description": "Send a prompt to a session of your tree. It starts a turn, or waits for the next one; with steer, it joins the running turn instead.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": string("The session, <host>:<session>."),
                    "prompt": string("The prompt."),
                    "steer": { "type": "boolean", "description": "Join the running turn if one runs." },
                },
                "required": ["session", "prompt"],
            },
        },
        {
            "name": "session_wait",
            "description": "Wait until a session's turn ends (by default the last one you started there) or until it is idle. With wake_on_blocked, returns early when it needs a person's approval. Refused at once if waiting would deadlock, and ended if a deadlock through it is found later.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": string("The session, <host>:<session>."),
                    "until": { "type": "string", "enum": ["turn", "idle"], "description": "turn (the default) or idle." },
                    "turn": { "type": "integer", "minimum": 1, "description": "The turn to wait for." },
                    "wake_on_blocked": { "type": "boolean" },
                    "timeout_s": timeout(),
                },
                "required": ["session"],
            },
        },
        {
            "name": "session_read",
            "description": "Read a session's final reply (the last message of its last ended turn), its workspace diff since it started, or its latest events.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": string("The session, <host>:<session>."),
                    "view": { "type": "string", "enum": ["final_reply", "diff", "events"] },
                    "last": { "type": "integer", "minimum": 1, "maximum": 200, "description": "How many events; 20 if left out." },
                },
                "required": ["session", "view"],
            },
        },
        {
            "name": "session_list",
            "description": "List the sessions of your tree on a host.",
            "inputSchema": {
                "type": "object",
                "properties": { "host": string("A host ID or label; this host if left out.") },
            },
        },
        {
            "name": "session_cancel",
            "description": "Stop a session's running turn and drop its queued prompts.",
            "inputSchema": {
                "type": "object",
                "properties": { "session": string("The session, <host>:<session>.") },
                "required": ["session"],
            },
        },
    ])
}

/// The coordination request a tool call asks for, or why it is invalid.
fn request(params: &Value) -> Result<CoordRequest, String> {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
    let arg = |key: &str| {
        arguments
            .get(key)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    let need = |key: &str| arg(key).ok_or_else(|| format!("`{name}` needs a non-empty `{key}`"));
    let resource = match name {
        "claim" => ResourceRequest::Claim {
            resource: need("resource")?,
        },
        "release" => ResourceRequest::Release {
            resource: need("resource")?,
        },
        "wait" => match (arg("resource"), arg("topic")) {
            (Some(resource), None) => ResourceRequest::Wait {
                resource,
                limit: limit(&arguments)?,
            },
            (None, Some(topic)) => ResourceRequest::Listen {
                topic,
                limit: limit(&arguments)?,
            },
            _ => return Err("`wait` needs exactly one of `resource` and `topic`".to_owned()),
        },
        "notify" => ResourceRequest::Notify {
            topic: need("topic")?,
            message: need("message")?,
        },
        _ => return session_request(name, &arguments).map(CoordRequest::Session),
    };
    Ok(CoordRequest::Resource(resource))
}

/// The session tools.
fn session_request(name: &str, arguments: &Value) -> Result<SessionRequest, String> {
    let arg = |key: &str| {
        arguments
            .get(key)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    let need = |key: &str| arg(key).ok_or_else(|| format!("`{name}` needs a non-empty `{key}`"));
    let flag = |key: &str, default: bool| match arguments.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("`{key}` must be true or false")),
    };
    let target = || {
        let text = need("session")?;
        SessionRef::parse(&text)
            .ok_or_else(|| format!("`{text}` is not a session name (<host>:<session>)"))
    };
    match name {
        "session_spawn" => Ok(SessionRequest::Spawn(Spawn {
            agent: need("agent")?,
            prompt: need("prompt")?,
            workspace: match arg("workspace").as_deref().unwrap_or("worktree") {
                "direct" => WorkspaceMode::Direct,
                "worktree" => WorkspaceMode::Worktree,
                "snapshot" => WorkspaceMode::Snapshot,
                other => return Err(format!("no workspace `{other}`")),
            },
            target_host: arg("target_host"),
            repo: arg("repo"),
            base: arg("base"),
            mode: arg("mode"),
        })),
        "session_send" => Ok(SessionRequest::Send {
            target: target()?,
            prompt: need("prompt")?,
            steering: flag("steer", false)?,
        }),
        "session_wait" => {
            let turn = match arguments.get("turn") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .filter(|n| *n > 0)
                        .map(TurnId)
                        .ok_or("`turn` must be a positive integer")?,
                ),
            };
            let until = match (arg("until").as_deref(), turn) {
                (None | Some("turn"), turn) => WaitUntil::Turn(turn),
                (Some("idle"), None) => WaitUntil::Idle,
                (Some("idle"), Some(_)) => return Err("`turn` goes with until=turn".to_owned()),
                (Some(other), _) => return Err(format!("no until `{other}`")),
            };
            Ok(SessionRequest::Wait {
                target: target()?,
                until,
                wake_on_blocked: flag("wake_on_blocked", false)?,
                limit: limit(arguments)?,
            })
        }
        "session_read" => {
            let view = match need("view")?.as_str() {
                "final_reply" => ReadView::FinalReply,
                "diff" => ReadView::Diff,
                "events" => {
                    let last = match arguments.get("last") {
                        None | Some(Value::Null) => 20,
                        Some(v) => v
                            .as_u64()
                            .filter(|n| (1..=200).contains(n))
                            .and_then(|n| u32::try_from(n).ok())
                            .ok_or("`last` must be between 1 and 200")?,
                    };
                    ReadView::Events { last }
                }
                other => return Err(format!("no view `{other}`")),
            };
            Ok(SessionRequest::Read {
                target: target()?,
                view,
            })
        }
        "session_list" => Ok(SessionRequest::List { host: arg("host") }),
        "session_cancel" => Ok(SessionRequest::Cancel { target: target()? }),
        other => Err(format!("no tool `{other}`")),
    }
}

/// Asks the worker; its own connection per call.
async fn ask(endpoint: &WorkerEndpoint, request: CoordRequest) -> Result<CoordOutcome, PortError> {
    let mut stream = LocalIpc.connect(endpoint).await?;
    let mine = WorkerHello {
        schema_hash: WORKER_HASH,
        build_version: env!("CARGO_PKG_VERSION").to_owned(),
        session: None,
    };
    ipc_local::hello(&mut stream, &mine).await?;
    let ask = ToWorker {
        id: 1,
        request: WorkerRequest::Coordinate(request),
    };
    stream.send(codec::encode(&ask)).await?;
    loop {
        let frame = stream.recv().await?.ok_or(PortError::Closed)?;
        let frame: FromWorker =
            codec::decode(&frame).map_err(|e| PortError::Corrupt(e.to_string()))?;
        if let FromWorker::Reply { id: 1, outcome } = frame {
            let _ = stream.finish().await;
            return match outcome {
                Ok(WorkerReply::Coordination(outcome)) => Ok(outcome),
                Ok(other) => Err(PortError::Corrupt(format!("unexpected reply {other:?}"))),
                Err(e) => Err(PortError::Refused(format!("{e:?}"))),
            };
        }
    }
}

/// The tool's text, and whether it is an error.
fn outcome_text(
    request: &CoordRequest,
    outcome: Result<CoordOutcome, PortError>,
) -> (String, bool) {
    let subject = match request {
        CoordRequest::Resource(
            ResourceRequest::Claim { resource }
            | ResourceRequest::Release { resource }
            | ResourceRequest::Wait { resource, .. },
        ) => resource.clone(),
        CoordRequest::Resource(
            ResourceRequest::Notify { topic, .. } | ResourceRequest::Listen { topic, .. },
        ) => topic.clone(),
        CoordRequest::Session(
            SessionRequest::Send { target, .. }
            | SessionRequest::Wait { target, .. }
            | SessionRequest::Read { target, .. }
            | SessionRequest::Cancel { target },
        ) => target.text(),
        CoordRequest::Session(SessionRequest::Spawn(_) | SessionRequest::List { .. }) => {
            String::new()
        }
    };
    let ok = |text: String| (text, false);
    match outcome {
        Ok(CoordOutcome::Held) => ok(format!("This session now holds {subject}.")),
        Ok(CoordOutcome::Released) => ok(format!("Released {subject}.")),
        Ok(CoordOutcome::Notified { delivered }) => ok(format!(
            "Posted to {subject}; {delivered} waiting session(s) received it."
        )),
        Ok(CoordOutcome::Message { from, message }) => ok(format!(
            "Message on {subject} from session {}: {message}",
            hex(&from.0)
        )),
        Ok(CoordOutcome::Busy { holder }) => (
            format!("{subject} is held by session {}.", hex(&holder.0)),
            true,
        ),
        Ok(CoordOutcome::Deadlock { cycle }) => {
            let cycle: Vec<String> = cycle.iter().map(SessionRef::text).collect();
            (
                format!(
                    "Not waiting for {subject}: sessions {} would wait for each other forever. What this session holds, it still holds.",
                    cycle.join(" → ")
                ),
                true,
            )
        }
        Ok(CoordOutcome::Spawned { session, turn }) => ok(format!(
            "Started session {} on turn {}.",
            session.text(),
            turn.0
        )),
        Ok(CoordOutcome::Sent(delivery)) => ok(match delivery {
            Delivery::Started(t) => format!("{subject} started turn {} with it.", t.0),
            Delivery::Queued(t) => format!("Queued for {subject}'s turn {}.", t.0),
            Delivery::Steered(t) => format!("Added to {subject}'s running turn {}.", t.0),
            Delivery::SteerQueued(t) => format!(
                "{subject}'s agent cannot take input mid-turn; it goes into turn {}.",
                t.0
            ),
        }),
        Ok(CoordOutcome::Waited(waited)) => match waited {
            Waited::Ended { turn, stop } => ok(format!(
                "{subject}'s turn {} ended{}.",
                turn.0,
                stop.map_or_else(String::new, |s| format!(" ({s:?})"))
            )),
            Waited::Blocked { title, .. } => ok(format!(
                "{subject} waits for a person to approve: {title}"
            )),
            Waited::Lost => (format!("{subject}'s worker is gone."), true),
            Waited::Dropped => (
                format!("{subject} dropped the prompt before it ran (it was aborted)."),
                true,
            ),
        },
        Ok(CoordOutcome::Read(read)) => ok(read_text(&read)),
        Ok(CoordOutcome::Sessions(sessions)) => ok(sessions_text(&sessions)),
        Ok(CoordOutcome::Cancelled) => ok(format!(
            "Cancelled {subject}'s running turn and dropped its queue."
        )),
        Ok(CoordOutcome::TimedOut) => (
            format!(
                "Stopped waiting for {subject}: the time limit ran out. What this session holds, it still holds."
            ),
            true,
        ),
        Ok(CoordOutcome::Unavailable) => (
            "Coordination is unavailable right now (the host daemon is not running); try again shortly."
                .to_owned(),
            true,
        ),
        Ok(CoordOutcome::Refused(why)) => (format!("Refused: {why}"), true),
        Err(e) => (format!("The session's worker could not be reached: {e}"), true),
    }
}

fn read_text(read: &ReadOut) -> String {
    use std::fmt::Write as _;

    match read {
        ReadOut::FinalReply(Some(text)) => text.clone(),
        ReadOut::FinalReply(None) => "No turn has ended with a reply yet.".to_owned(),
        ReadOut::Diff(diff) if diff.files.is_empty() => {
            format!("No changes since {}.", diff.base)
        }
        ReadOut::Diff(diff) => {
            let mut text = format!("Changes since {}:\n", diff.base);
            for file in &diff.files {
                let kind = match file.kind {
                    ChangeKind::Added => "added",
                    ChangeKind::Modified => "modified",
                    ChangeKind::Deleted => "deleted",
                    ChangeKind::Renamed => "renamed",
                    ChangeKind::Copied => "copied",
                    ChangeKind::TypeChanged => "type changed",
                };
                let from = file
                    .from
                    .as_ref()
                    .map_or_else(String::new, |f| format!(" from {f}"));
                let lines = file
                    .lines
                    .map_or_else(|| " (binary)".to_owned(), |(a, r)| format!(" +{a} -{r}"));
                let _ = writeln!(text, "- {kind} {}{from}{lines}", file.path);
            }
            text.push('\n');
            text.push_str(&diff.patch);
            if !diff.left_out.is_empty() {
                let _ = write!(
                    text,
                    "\nThe patch stops at {} KiB: these files' changes are left out; read them in \
                     the workspace:\n",
                    core_schema::collab::PATCH_BYTES >> 10
                );
                for path in &diff.left_out {
                    let _ = writeln!(text, "- {path}");
                }
            }
            text
        }
        ReadOut::Events(events) if events.is_empty() => "No events yet.".to_owned(),
        ReadOut::Events(events) => events
            .iter()
            .map(|e| format!("#{} {}", e.seq.0, e.line))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

fn sessions_text(sessions: &[SessionSummary]) -> String {
    if sessions.is_empty() {
        return "No sessions of your tree there.".to_owned();
    }
    sessions
        .iter()
        .map(|s| {
            let liveness = match s.liveness {
                Liveness::Live => "live",
                Liveness::Unresponsive => "unresponsive",
                Liveness::Dead => "dead",
            };
            let running = s
                .running
                .map_or_else(|| "idle".to_owned(), |t| format!("running turn {}", t.0));
            let parent = s
                .parent
                .map_or_else(|| "root".to_owned(), |p| format!("child of {}", p.text()));
            let approvals = if s.approvals > 0 {
                format!(", {} approval(s) waiting", s.approvals)
            } else {
                String::new()
            };
            format!(
                "{} {} ({liveness}, {running}, {parent}{approvals})",
                s.session.text(),
                s.agent
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_calls_become_requests() {
        let call = |name: &str, arguments: Value| {
            request(&json!({ "name": name, "arguments": arguments }))
        };
        assert_eq!(
            call("wait", json!({ "resource": "port:8080" })),
            Ok(CoordRequest::Resource(ResourceRequest::Wait {
                resource: "port:8080".to_owned(),
                limit: None,
            }))
        );
        assert_eq!(
            call("wait", json!({ "topic": "build", "timeout_s": 30 })),
            Ok(CoordRequest::Resource(ResourceRequest::Listen {
                topic: "build".to_owned(),
                limit: WaitLimit::from_secs(30),
            }))
        );
        for bad in [json!(0), json!(86_401), json!(-1), json!("10")] {
            assert!(call("wait", json!({ "topic": "t", "timeout_s": bad })).is_err());
        }
        assert!(call("wait", json!({ "resource": "a", "topic": "b" })).is_err());
        assert!(call("claim", json!({ "resource": "" })).is_err());
        assert!(call("notify", json!({ "topic": "t" })).is_err());
        assert!(call("steal", json!({})).is_err());

        let session = SessionRef {
            host: core_schema::ids::DeviceId::from_static("d1"),
            session: core_schema::ids::SessionId([2; 16]),
        };
        assert_eq!(
            call(
                "session_wait",
                json!({ "session": session.text(), "turn": 3 })
            ),
            Ok(CoordRequest::Session(SessionRequest::Wait {
                target: session,
                until: WaitUntil::Turn(Some(TurnId(3))),
                wake_on_blocked: false,
                limit: None,
            }))
        );
        assert!(
            call(
                "session_wait",
                json!({ "session": session.text(), "until": "idle", "turn": 3 })
            )
            .is_err()
        );
        assert!(call("session_send", json!({ "session": "nope", "prompt": "hi" })).is_err());
        assert_eq!(
            call(
                "session_read",
                json!({ "session": session.text(), "view": "events" })
            ),
            Ok(CoordRequest::Session(SessionRequest::Read {
                target: session,
                view: ReadView::Events { last: 20 },
            }))
        );
        assert!(
            call(
                "session_spawn",
                json!({ "agent": "a", "prompt": "p", "workspace": "container" })
            )
            .is_err()
        );
    }
}
