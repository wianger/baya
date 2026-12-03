//! `acp-worker mcp <endpoint>`: the Coordination MCP server the agent is
//! given (design §6). Four tools over stdio:
//!
//! - `claim {resource}`: take a resource now, or learn who holds it;
//! - `release {resource}`;
//! - `wait {resource}`: wait until the resource is free and take it
//!   (refused at once if that would deadlock), or `wait {topic}`: wait for
//!   the next message posted there;
//! - `notify {topic, message}`: post to everyone waiting on the topic.
//!
//! Each call goes to the session's worker over its IPC endpoint and on to
//! the host's arbiter; with no arbiter running the answer says to retry.
//! Newline-delimited JSON-RPC, written by hand: the protocol is four
//! methods.

use core_ports::{Duplex as _, PortError, WorkerEndpoint, WorkerIpc as _};
use core_schema::codec;
use core_schema::hex::hex;
use core_schema::worker::{
    CoordOutcome, CoordRequest, FromWorker, ToWorker, WORKER_SCHEMA_HASH, WorkerHello, WorkerReply,
    WorkerRequest,
};
use ipc_local::LocalIpc;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::sync::mpsc;

/// MCP revisions this server speaks, newest first.
const VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// Serves the agent on stdin/stdout until it closes stdin.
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
            // Notifications (`notifications/initialized`, cancellations)
            // need no answer.
            continue;
        };
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "initialize" => {
                let asked = params.get("protocolVersion").and_then(Value::as_str);
                let version = asked
                    .filter(|v| VERSIONS.contains(v))
                    .unwrap_or(VERSIONS[0]);
                let _ = out.send(result(
                    &id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "cockpit", "version": env!("CARGO_PKG_VERSION") },
                        "instructions": "Coordinate with the other agents on this host: \
                            claim or wait for a shared resource (a file, a port, a branch) \
                            before using it and release it after; notify a topic to wake \
                            agents waiting on it.",
                    }),
                ));
            }
            "ping" => {
                let _ = out.send(result(&id, json!({})));
            }
            "tools/list" => {
                let _ = out.send(result(&id, json!({ "tools": tools() })));
            }
            "tools/call" => {
                // Calls run side by side: a wait must not hold up the rest.
                let (out, endpoint) = (out.clone(), endpoint.clone());
                tokio::spawn(async move {
                    let answer = match request(&params) {
                        Ok(request) => {
                            outcome_text(&request, ask(&endpoint, request.clone()).await)
                        }
                        Err(why) => (why, true),
                    };
                    let (text, is_error) = answer;
                    let _ = out.send(result(
                        &id,
                        json!({
                            "content": [{ "type": "text", "text": text }],
                            "isError": is_error,
                        }),
                    ));
                });
            }
            other => {
                let _ = out.send(error(&id, -32601, &format!("no method {other}")));
            }
        }
    }
    drop(out);
    writer.await.map_err(std::io::Error::other)?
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
            "description": "Wait until a resource is free and take it (refused at once if waiting would deadlock), or wait for the next message on a topic. Give exactly one of resource and topic.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "resource": string("Wait for this resource and hold it."),
                    "topic": string("Wait for the next message posted on this topic."),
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
    match name {
        "claim" => Ok(CoordRequest::Claim {
            resource: need("resource")?,
        }),
        "release" => Ok(CoordRequest::Release {
            resource: need("resource")?,
        }),
        "wait" => match (arg("resource"), arg("topic")) {
            (Some(resource), None) => Ok(CoordRequest::Wait { resource }),
            (None, Some(topic)) => Ok(CoordRequest::Listen { topic }),
            _ => Err("`wait` needs exactly one of `resource` and `topic`".to_owned()),
        },
        "notify" => Ok(CoordRequest::Notify {
            topic: need("topic")?,
            message: need("message")?,
        }),
        other => Err(format!("no tool `{other}`")),
    }
}

/// Asks the worker; its own connection per call.
async fn ask(endpoint: &WorkerEndpoint, request: CoordRequest) -> Result<CoordOutcome, PortError> {
    let mut stream = LocalIpc.connect(endpoint).await?;
    let mine = WorkerHello {
        schema_hash: WORKER_SCHEMA_HASH,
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
        CoordRequest::Claim { resource }
        | CoordRequest::Release { resource }
        | CoordRequest::Wait { resource } => resource.clone(),
        CoordRequest::Notify { topic, .. } | CoordRequest::Listen { topic } => topic.clone(),
    };
    match outcome {
        Ok(CoordOutcome::Held) => (format!("This session now holds {subject}."), false),
        Ok(CoordOutcome::Released) => (format!("Released {subject}."), false),
        Ok(CoordOutcome::Notified { delivered }) => (
            format!("Posted to {subject}; {delivered} waiting session(s) received it."),
            false,
        ),
        Ok(CoordOutcome::Message { from, message }) => (
            format!("Message on {subject} from session {}: {message}", hex(&from.0)),
            false,
        ),
        Ok(CoordOutcome::Busy { holder }) => (
            format!("{subject} is held by session {}.", hex(&holder.0)),
            true,
        ),
        Ok(CoordOutcome::Deadlock { cycle }) => {
            let cycle: Vec<String> = cycle.iter().map(|s| hex(&s.0)).collect();
            (
                format!(
                    "Refused: waiting for {subject} would deadlock sessions {}.",
                    cycle.join(" → ")
                ),
                true,
            )
        }
        Ok(CoordOutcome::Unavailable) => (
            "Coordination is unavailable right now (the host daemon is not running); try again shortly."
                .to_owned(),
            true,
        ),
        Ok(CoordOutcome::Refused(why)) => (format!("Refused: {why}"), true),
        Err(e) => (format!("The session's worker could not be reached: {e}"), true),
    }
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
            Ok(CoordRequest::Wait {
                resource: "port:8080".to_owned()
            })
        );
        assert_eq!(
            call("wait", json!({ "topic": "build" })),
            Ok(CoordRequest::Listen {
                topic: "build".to_owned()
            })
        );
        assert!(call("wait", json!({ "resource": "a", "topic": "b" })).is_err());
        assert!(call("claim", json!({ "resource": "" })).is_err());
        assert!(call("notify", json!({ "topic": "t" })).is_err());
        assert!(call("steal", json!({})).is_err());
    }
}
