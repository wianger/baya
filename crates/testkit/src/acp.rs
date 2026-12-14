//! A fake ACP agent: plays one [`Script`] over raw JSON-RPC as either
//! protocol version, so the worker's v1 upgrade can be checked against v2
//! (design §6: the same script, the same materialized state, no gaps).
//!
//! It speaks the wire, not the SDK: newline-delimited JSON-RPC 2.0 written
//! with `serde_json`, the way a real agent in another language would.

use std::collections::VecDeque;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, AsyncWriteExt as _, BufReader};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    V1,
    V2,
}

/// What the agent offers and does, one list of steps per prompt.
#[derive(Clone, Debug, Default)]
pub struct Script {
    /// The current mode and every mode as `(id, name)`.
    pub modes: Option<(String, Vec<(String, String)>)>,
    /// Slash commands as `(name, description)`.
    pub commands: Vec<(String, String)>,
    /// Played in order, one per prompt; a prompt beyond them just ends.
    pub turns: Vec<Vec<Step>>,
    /// Turns played so far, by every connection: an agent started again
    /// goes on with the next turn.
    pub played: Arc<AtomicUsize>,
    /// As v2, it does not advertise stdio MCP servers.
    pub no_stdio_mcp: bool,
    /// It refuses to reopen any session with this JSON-RPC error code,
    /// as many times as the count says, then reopens them.
    pub refuse_reopen: Option<(i64, Arc<AtomicUsize>)>,
    /// The sessions it keeps itself, as `session/list` gives them, two to
    /// a page. With none, a v1 agent does not offer listing.
    pub kept: Vec<Kept>,
    /// Its prompts take only text and links: no images, audio or
    /// embedded files.
    pub text_only: bool,
    /// As v2, how many times it says a replay is complete when it is not
    /// once (as ACP has it): `Some(0)` never, `Some(2)` twice.
    pub replay_marks: Option<u8>,
    /// V2 only. Fail the first prompt before insertion. Report idle now,
    /// but withhold its JSON-RPC error until the next prompt arrives.
    pub late_first_refusal: bool,
}

/// A session the fake keeps itself.
#[derive(Clone, Debug)]
pub struct Kept {
    pub id: String,
    pub cwd: String,
    pub title: Option<String>,
    /// As the agent writes it: any text.
    pub updated: Option<String>,
    /// Its further directories.
    pub dirs: Vec<String>,
    /// What happened in it, replayed when it is loaded (v1) or resumed
    /// from its start (v2).
    pub history: Vec<Step>,
}

#[derive(Clone, Debug)]
pub enum Step {
    /// The user's message, as a history replays it.
    User {
        message: String,
        text: String,
    },
    Think {
        message: String,
        text: String,
    },
    Say {
        message: String,
        text: String,
    },
    Tool {
        id: String,
        title: String,
        kind: String,
    },
    ToolStatus {
        id: String,
        status: String,
    },
    /// Rewrites `file` (relative to the session's cwd). `patch` is the git
    /// patch a v2 agent sends with it.
    Edit {
        tool: String,
        file: String,
        old: Option<String>,
        new: String,
        patch: String,
    },
    /// Asks permission for the tool and waits for the answer.
    Ask {
        tool: String,
        options: Vec<(String, String, String)>,
    },
    /// Asks permission for each tool at once, then waits for every answer
    /// (v1: parallel tool calls).
    AskAtOnce {
        tools: Vec<String>,
        options: Vec<(String, String, String)>,
    },
    /// Entries as `(content, priority, status)`.
    Plan(Vec<(String, String, String)>),
    Title(String),
    Usage {
        used: u64,
        size: u64,
    },
    /// Waits until the client cancels the turn.
    AwaitCancel,
    /// Waits as long. Blocks the thread: only for the fake agent's own
    /// process.
    Pause(std::time::Duration),
    /// Ignores everything until the connection closes.
    Hang,
    /// Calls `tool` on the first stdio MCP server the session was given and
    /// says the result's text as `message`. Blocks the thread: only for the
    /// fake agent's own process.
    Mcp {
        tool: String,
        arguments: Value,
        message: String,
    },
    /// Like [`Step::Mcp`], with the call read from the prompt's text as
    /// `{"tool": …, "arguments": {…}}`; message IDs are numbered per turn.
    McpFromPrompt,
    /// Says `echo: <the prompt's text>`, then shows back each image of
    /// the prompt.
    Echo,
    /// Runs `argv` in a client terminal (v1 `terminal/*`): creates it,
    /// waits for the exit, reads the output and releases it, then says
    /// `exit <code>: <output>` as `message`.
    Terminal {
        argv: Vec<String>,
        message: String,
    },
}

/// What the client sent, for the test to check.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Log {
    /// The protocol the client initialized with first.
    pub offered: Option<u16>,
    pub prompts: Vec<Value>,
    /// The outcome of each permission request.
    pub answers: Vec<Value>,
    pub cancels: u32,
    /// Session IDs the client asked to resume.
    pub resumed: Vec<String>,
    /// How many new sessions it was asked for.
    pub created: u32,
    /// The MCP servers' names each new or resumed session was given.
    pub mcp_offered: Vec<Vec<String>>,
    /// The further directories each new or resumed session was given.
    pub dirs_offered: Vec<Vec<String>>,
}

/// The session the fake hands out.
pub const SESSION: &str = "fake-session";

/// Serves one connection until the client closes it.
///
/// # Errors
/// I/O failures and malformed JSON-RPC.
pub async fn serve<R, W>(
    protocol: Protocol,
    script: &Script,
    reader: R,
    writer: W,
) -> io::Result<Log>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut agent = Agent {
        protocol,
        script,
        lines: BufReader::new(reader),
        writer,
        later: VecDeque::new(),
        refused: None,
        next_id: 0,
        log: Log::default(),
        cwd: String::new(),
        session: SESSION.to_owned(),
        mcp: Vec::new(),
    };
    agent.run().await?;
    Ok(agent.log)
}

enum Message {
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
    },
    Response {
        id: Value,
        result: Value,
    },
}

struct Agent<'a, R, W> {
    protocol: Protocol,
    script: &'a Script,
    lines: BufReader<R>,
    writer: W,
    /// Read while waiting for something else.
    later: VecDeque<Message>,
    refused: Option<Value>,
    next_id: u64,
    log: Log,
    cwd: String,
    /// The session it serves: its own new one, or one it was asked to
    /// open.
    session: String,
    /// The stdio MCP servers of the session: `(command, args)`.
    mcp: Vec<(String, Vec<String>)>,
}

fn invalid(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.into())
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> Agent<'_, R, W> {
    async fn read(&mut self) -> io::Result<Option<Message>> {
        if let Some(m) = self.later.pop_front() {
            return Ok(Some(m));
        }
        let mut line = String::new();
        loop {
            line.clear();
            if self.lines.read_line(&mut line).await? == 0 {
                return Ok(None);
            }
            if !line.trim().is_empty() {
                break;
            }
        }
        let value: Value = serde_json::from_str(&line).map_err(|e| invalid(e.to_string()))?;
        let method = value
            .get("method")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let id = value.get("id").cloned();
        let params = value.get("params").cloned().unwrap_or(Value::Null);
        Ok(Some(match (method, id) {
            (Some(method), Some(id)) => Message::Request { id, method, params },
            (Some(method), None) => Message::Notification { method },
            (None, Some(id)) => Message::Response {
                id,
                result: value
                    .get("result")
                    .cloned()
                    .ok_or_else(|| invalid(format!("error response: {value}")))?,
            },
            (None, None) => return Err(invalid(format!("not JSON-RPC: {value}"))),
        }))
    }

    async fn write(&mut self, value: &Value) -> io::Result<()> {
        let mut line = value.to_string();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await?;
        self.writer.flush().await
    }

    async fn respond(&mut self, id: Value, result: Value) -> io::Result<()> {
        self.write(&json!({ "jsonrpc": "2.0", "id": id, "result": result }))
            .await
    }

    async fn fail(&mut self, id: Value, message: &str) -> io::Result<()> {
        self.fail_with(id, -32601, message).await
    }

    async fn fail_with(&mut self, id: Value, code: i64, message: &str) -> io::Result<()> {
        self.write(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
        }))
        .await
    }

    async fn update(&mut self, update: Value) -> io::Result<()> {
        self.write(&json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": { "sessionId": self.session, "update": update },
        }))
        .await
    }

    async fn state(&mut self, state: Value) -> io::Result<()> {
        if self.protocol == Protocol::V2 {
            let mut update = json!({ "sessionUpdate": "state_update" });
            merge(&mut update, state);
            self.update(update).await?;
        }
        Ok(())
    }

    async fn run(&mut self) -> io::Result<()> {
        while let Some(message) = self.read().await? {
            match message {
                Message::Request { id, method, params } => {
                    self.request(id, &method, params).await?;
                }
                Message::Notification { .. } | Message::Response { .. } => {}
            }
        }
        Ok(())
    }

    async fn request(&mut self, id: Value, method: &str, params: Value) -> io::Result<()> {
        match method {
            "initialize" => {
                let offered = params
                    .get("protocolVersion")
                    .and_then(Value::as_u64)
                    .and_then(|v| u16::try_from(v).ok());
                self.log.offered.get_or_insert(offered.unwrap_or(0));
                let result = match self.protocol {
                    Protocol::V2 => {
                        let mut session = json!({});
                        if !self.script.no_stdio_mcp {
                            session["mcp"] = json!({ "stdio": {} });
                        }
                        if !self.script.text_only {
                            session["prompt"] =
                                json!({ "image": {}, "audio": {}, "embeddedContext": {} });
                        }
                        json!({
                            "protocolVersion": 2,
                            "info": { "name": "fake-agent", "version": "1.0.0" },
                            "capabilities": { "session": session },
                        })
                    }
                    Protocol::V1 => {
                        let mut capabilities = json!({ "loadSession": true });
                        if !self.script.text_only {
                            capabilities["promptCapabilities"] =
                                json!({ "image": true, "audio": true, "embeddedContext": true });
                        }
                        if !self.script.kept.is_empty() {
                            capabilities["sessionCapabilities"] =
                                json!({ "list": {}, "additionalDirectories": {} });
                        }
                        json!({
                            "protocolVersion": 1,
                            "agentCapabilities": capabilities,
                            "agentInfo": { "name": "fake-agent", "version": "1.0.0" },
                        })
                    }
                };
                self.respond(id, result).await
            }
            "session/list" => {
                let result = self.listed(&params);
                self.respond(id, result).await
            }
            "session/new" => {
                params
                    .get("cwd")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .clone_into(&mut self.cwd);
                SESSION.clone_into(&mut self.session);
                self.log.created += 1;
                self.mcp = mcp_servers(&params);
                self.log.mcp_offered.push(mcp_names(&params));
                self.log.dirs_offered.push(dirs(&params));
                let result = self.session_setup();
                self.respond(id, result).await?;
                self.v1_commands().await
            }
            "session/load" | "session/resume" => self.reopen(id, method, &params).await,
            "session/prompt" => self.prompt(id, params).await,
            "session/close" => self.respond(id, json!({})).await,
            "session/set_mode" | "session/set_config_option" => self.fail(id, "not scripted").await,
            other => self.fail(id, &format!("{other} is not scripted")).await,
        }
    }

    /// `session/load` (v1) or `session/resume`: opens a session it keeps
    /// or its own, replaying the history when asked.
    async fn reopen(&mut self, id: Value, method: &str, params: &Value) -> io::Result<()> {
        params
            .get("cwd")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .clone_into(&mut self.cwd);
        let session = params
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.log.resumed.push(session.clone());
        self.mcp = mcp_servers(params);
        self.log.mcp_offered.push(mcp_names(params));
        self.log.dirs_offered.push(dirs(params));
        if let Some((code, left)) = &self.script.refuse_reopen
            && left
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
        {
            return self.fail_with(id, *code, "refused, as scripted").await;
        }
        let kept = self.script.kept.iter().find(|k| k.id == session);
        if session != SESSION && kept.is_none() {
            return self.fail_with(id, -32002, "no such session").await;
        }
        // v1 replays what it loads; v2 only what it is asked for,
        // before it answers, and says when that is all.
        let replay = match self.protocol {
            Protocol::V1 => method == "session/load",
            Protocol::V2 => params.get("replayFrom").is_some(),
        };
        let history = kept.map_or_else(Vec::new, |k| k.history.clone());
        self.session = session;
        if replay {
            for step in history {
                self.step(step).await?;
            }
            if self.protocol == Protocol::V2 {
                for _ in 0..self.script.replay_marks.unwrap_or(1) {
                    self.update(json!({ "sessionUpdate": "replay_complete" }))
                        .await?;
                }
            }
        }
        let mut result = self.session_setup();
        if let Some(o) = result.as_object_mut() {
            o.remove("sessionId");
        }
        self.respond(id, result).await?;
        self.v1_commands().await
    }

    fn session_setup(&self) -> Value {
        let mut result = json!({ "sessionId": self.session });
        match self.protocol {
            Protocol::V2 => {
                if let Some((current, modes)) = &self.script.modes {
                    result["configOptions"] = json!([{
                        "configId": "mode",
                        "name": "Mode",
                        "category": "mode",
                        "type": "select",
                        "currentValue": current,
                        "options": modes
                            .iter()
                            .map(|(id, name)| json!({ "value": id, "name": name }))
                            .collect::<Vec<_>>(),
                    }]);
                }
                if !self.script.commands.is_empty() {
                    result["availableCommands"] = commands(&self.script.commands, true);
                }
            }
            Protocol::V1 => {
                if let Some((current, modes)) = &self.script.modes {
                    result["modes"] = json!({
                        "currentModeId": current,
                        "availableModes": modes
                            .iter()
                            .map(|(id, name)| json!({ "id": id, "name": name }))
                            .collect::<Vec<_>>(),
                    });
                }
            }
        }
        result
    }

    /// One page of `session/list`: two sessions, from the cursor on.
    fn listed(&self, params: &Value) -> Value {
        let only = params.get("cwd").and_then(Value::as_str);
        let from = params
            .get("cursor")
            .and_then(Value::as_str)
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(0);
        let kept: Vec<&Kept> = self
            .script
            .kept
            .iter()
            .filter(|k| only.is_none_or(|only| k.cwd == only))
            .collect();
        let page: Vec<Value> = kept
            .iter()
            .skip(from)
            .take(2)
            .map(|k| {
                json!({
                    "sessionId": k.id,
                    "cwd": k.cwd,
                    "title": k.title,
                    "updatedAt": k.updated,
                    "additionalDirectories": k.dirs,
                })
            })
            .collect();
        let mut result = json!({ "sessions": page });
        if from + 2 < kept.len() {
            result["nextCursor"] = json!((from + 2).to_string());
        }
        result
    }

    async fn v1_commands(&mut self) -> io::Result<()> {
        if self.protocol == Protocol::V1 && !self.script.commands.is_empty() {
            let available = commands(&self.script.commands, false);
            self.update(json!({
                "sessionUpdate": "available_commands_update",
                "availableCommands": available,
            }))
            .await?;
        }
        Ok(())
    }

    async fn prompt(&mut self, id: Value, params: Value) -> io::Result<()> {
        let prompt = params.get("prompt").cloned().unwrap_or(Value::Null);
        self.log.prompts.push(prompt.clone());
        if let Some(first) = self.refused.take() {
            self.fail_with(first, -32603, "first prompt refused")
                .await?;
        }
        if self.protocol == Protocol::V2
            && self.script.late_first_refusal
            && self.log.prompts.len() == 1
        {
            self.refused = Some(id.clone());
            self.state(json!({ "state": "running" })).await?;
        } else if self.protocol == Protocol::V2 {
            let key = params
                .get("idempotencyKey")
                .and_then(Value::as_str)
                .map_or_else(
                    || format!("prompt-{}", self.log.prompts.len()),
                    str::to_owned,
                );
            self.respond(id.clone(), json!({ "messageId": key }))
                .await?;
            self.state(json!({ "state": "running" })).await?;
            self.update(json!({
                "sessionUpdate": "user_message",
                "messageId": key,
                "content": prompt,
            }))
            .await?;
        }
        let turn = self.script.played.fetch_add(1, Ordering::SeqCst);
        let steps = self.script.turns.get(turn).cloned().unwrap_or_default();
        let mut stop = "end_turn";
        for step in steps {
            if !self.step(step).await? {
                stop = "cancelled";
                break;
            }
        }
        match self.protocol {
            Protocol::V2 if self.refused.is_some() => {
                self.state(json!({ "state": "idle", "stopReason": "error",
                    "error": { "code": -32603, "message": "first prompt refused" }
                }))
                .await
            }
            Protocol::V2 => {
                self.state(json!({ "state": "idle", "stopReason": stop }))
                    .await
            }
            Protocol::V1 => self.respond(id, json!({ "stopReason": stop })).await,
        }
    }

    /// Plays one step; `false` when the turn was cancelled.
    #[expect(clippy::too_many_lines, reason = "one arm per step, both versions")]
    async fn step(&mut self, step: Step) -> io::Result<bool> {
        let v2 = self.protocol == Protocol::V2;
        match step {
            Step::User { message, text } => {
                let content = json!({ "type": "text", "text": text });
                let update = if v2 {
                    json!({
                        "sessionUpdate": "user_message",
                        "messageId": message,
                        "content": [content],
                    })
                } else {
                    json!({
                        "sessionUpdate": "user_message_chunk",
                        "messageId": message,
                        "content": content,
                    })
                };
                self.update(update).await?;
            }
            Step::Think { message, text } => {
                self.update(json!({
                    "sessionUpdate": "agent_thought_chunk",
                    "messageId": message,
                    "content": { "type": "text", "text": text },
                }))
                .await?;
            }
            Step::Say { message, text } => {
                self.update(json!({
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": message,
                    "content": { "type": "text", "text": text },
                }))
                .await?;
            }
            Step::Tool { id, title, kind } => {
                let tag = if v2 { "tool_call_update" } else { "tool_call" };
                self.update(json!({
                    "sessionUpdate": tag,
                    "toolCallId": id,
                    "title": title,
                    "kind": kind,
                    "status": "pending",
                }))
                .await?;
            }
            Step::ToolStatus { id, status } => {
                self.update(json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": id,
                    "status": status,
                }))
                .await?;
            }
            Step::Edit {
                tool,
                file,
                old,
                new,
                patch,
            } => {
                let path = format!("{}/{file}", self.cwd.trim_end_matches(['/', '\\']));
                let content = if v2 {
                    json!({
                        "type": "diff",
                        "changes": [{
                            "operation": if old.is_some() { "modify" } else { "add" },
                            "path": path,
                            "fileType": "text",
                        }],
                        "patch": { "format": "git_patch", "text": patch },
                    })
                } else {
                    json!({
                        "type": "diff",
                        "path": path,
                        "oldText": old,
                        "newText": new,
                    })
                };
                self.update(json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": tool,
                    "content": [content],
                }))
                .await?;
            }
            Step::Ask { tool, options } => {
                let options: Vec<Value> = options
                    .iter()
                    .map(|(id, name, kind)| json!({ "optionId": id, "name": name, "kind": kind }))
                    .collect();
                let params = if v2 {
                    self.state(json!({ "state": "requires_action" })).await?;
                    json!({
                        "sessionId": self.session,
                        "title": self.title_of(&tool),
                        "subject": { "type": "tool_call", "toolCall": { "toolCallId": tool } },
                        "options": options,
                    })
                } else {
                    json!({
                        "sessionId": self.session,
                        "toolCall": { "toolCallId": tool },
                        "options": options,
                    })
                };
                let answer = self.ask("session/request_permission", params).await?;
                let Some(answer) = answer else {
                    return Ok(false);
                };
                self.log.answers.push(answer["outcome"].clone());
                self.state(json!({ "state": "running" })).await?;
            }
            Step::AskAtOnce { tools, options } => {
                let options: Vec<Value> = options
                    .iter()
                    .map(|(id, name, kind)| json!({ "optionId": id, "name": name, "kind": kind }))
                    .collect();
                let mut asked = Vec::new();
                for tool in tools {
                    self.next_id += 1;
                    let id = json!(format!("fake-{}", self.next_id));
                    let params = json!({
                        "sessionId": self.session,
                        "toolCall": { "toolCallId": tool },
                        "options": options,
                    });
                    self.write(&json!({
                        "jsonrpc": "2.0", "id": id,
                        "method": "session/request_permission", "params": params,
                    }))
                    .await?;
                    asked.push(id);
                }
                while !asked.is_empty() {
                    let Some(message) = self.read_now().await? else {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    };
                    match message {
                        Message::Response { id, result } if asked.contains(&id) => {
                            asked.retain(|a| *a != id);
                            self.log.answers.push(result["outcome"].clone());
                        }
                        Message::Notification { method, .. } if method == "session/cancel" => {
                            self.log.cancels += 1;
                            return Ok(false);
                        }
                        other => self.later.push_back(other),
                    }
                }
            }
            Step::Plan(entries) => {
                let entries: Vec<Value> = entries
                    .iter()
                    .map(|(content, priority, status)| {
                        json!({ "content": content, "priority": priority, "status": status })
                    })
                    .collect();
                let update = if v2 {
                    json!({
                        "sessionUpdate": "plan_update",
                        "plan": { "type": "items", "planId": "plan", "entries": entries },
                    })
                } else {
                    json!({ "sessionUpdate": "plan", "entries": entries })
                };
                self.update(update).await?;
            }
            Step::Title(title) => {
                self.update(json!({ "sessionUpdate": "session_info_update", "title": title }))
                    .await?;
            }
            Step::Usage { used, size } => {
                self.update(json!({ "sessionUpdate": "usage_update", "used": used, "size": size }))
                    .await?;
            }
            Step::AwaitCancel => {
                self.await_cancel().await?;
                return Ok(false);
            }
            Step::Pause(pause) => std::thread::sleep(pause),
            Step::Hang => {
                while self.read_now().await?.is_some() {}
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            Step::Mcp {
                tool,
                arguments,
                message,
            } => {
                let text = match self.mcp.first() {
                    Some((command, args)) => call_tool(command, args, &tool, &arguments)?,
                    None => "no MCP server".to_owned(),
                };
                self.update(json!({
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": message,
                    "content": { "type": "text", "text": text },
                }))
                .await?;
            }
            Step::McpFromPrompt => {
                let call: Value = serde_json::from_str(&self.prompt_text())
                    .map_err(|e| io::Error::other(format!("the prompt is no tool call: {e}")))?;
                let tool = call.get("tool").and_then(Value::as_str).unwrap_or("");
                let arguments = call.get("arguments").cloned().unwrap_or(Value::Null);
                let text = match self.mcp.first() {
                    Some((command, args)) => call_tool(command, args, tool, &arguments)?,
                    None => "no MCP server".to_owned(),
                };
                let message = format!("reply-{}", self.log.prompts.len());
                self.update(json!({
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": message,
                    "content": { "type": "text", "text": text },
                }))
                .await?;
            }
            Step::Terminal { argv, message } => {
                let Some(text) = self.terminal(&argv).await? else {
                    return Ok(false);
                };
                self.update(json!({
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": message,
                    "content": { "type": "text", "text": text },
                }))
                .await?;
            }
            Step::Echo => {
                let text = format!("echo: {}", self.prompt_text());
                let message = format!("echo-{}", self.log.prompts.len());
                self.update(json!({
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": message,
                    "content": { "type": "text", "text": text },
                }))
                .await?;
                for image in self.prompt_images() {
                    self.update(json!({
                        "sessionUpdate": "agent_message_chunk",
                        "messageId": message,
                        "content": image,
                    }))
                    .await?;
                }
            }
        }
        Ok(true)
    }

    /// The image blocks of the latest prompt, as sent.
    fn prompt_images(&self) -> Vec<Value> {
        self.log
            .prompts
            .last()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("image"))
            .cloned()
            .collect()
    }

    /// The text of the latest prompt.
    fn prompt_text(&self) -> String {
        self.log
            .prompts
            .last()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn title_of(&self, tool: &str) -> String {
        self.script
            .turns
            .iter()
            .flatten()
            .find_map(|s| match s {
                Step::Tool { id, title, .. } if id == tool => Some(title.clone()),
                _ => None,
            })
            .unwrap_or_else(|| "Permission requested".to_owned())
    }

    /// Sends a request and waits for its answer; `None` when the turn is
    /// cancelled first.
    async fn ask(&mut self, method: &str, params: Value) -> io::Result<Option<Value>> {
        self.next_id += 1;
        let asked = json!(format!("fake-{}", self.next_id));
        self.write(&json!({ "jsonrpc": "2.0", "id": asked, "method": method, "params": params }))
            .await?;
        loop {
            let Some(message) = self.read_now().await? else {
                return Err(io::ErrorKind::UnexpectedEof.into());
            };
            match message {
                Message::Response { id, result } if id == asked => return Ok(Some(result)),
                Message::Notification { method, .. } if method == "session/cancel" => {
                    self.log.cancels += 1;
                    return Ok(None);
                }
                Message::Request { id, method, params }
                    if method == "session/prompt" && self.protocol == Protocol::V2 =>
                {
                    self.steer(id, &params).await?;
                }
                other => self.later.push_back(other),
            }
        }
    }

    /// `exit <code>: <output>` of `argv` run in a client terminal; `None`
    /// when the turn was cancelled meanwhile.
    async fn terminal(&mut self, argv: &[String]) -> io::Result<Option<String>> {
        let (command, rest) = argv.split_first().expect("a command");
        let Some(created) = self
            .ask(
                "terminal/create",
                json!({ "sessionId": self.session, "command": command, "args": rest }),
            )
            .await?
        else {
            return Ok(None);
        };
        let term = json!({ "sessionId": self.session, "terminalId": created["terminalId"] });
        let Some(exited) = self.ask("terminal/wait_for_exit", term.clone()).await? else {
            return Ok(None);
        };
        let Some(output) = self.ask("terminal/output", term.clone()).await? else {
            return Ok(None);
        };
        if self.ask("terminal/release", term).await?.is_none() {
            return Ok(None);
        }
        Ok(Some(format!(
            "exit {}: {}",
            exited["exitCode"],
            output["output"].as_str().unwrap_or_default().trim_end()
        )))
    }

    /// A v2 prompt during a turn joins it.
    async fn steer(&mut self, id: Value, params: &Value) -> io::Result<()> {
        let prompt = params.get("prompt").cloned().unwrap_or(Value::Null);
        self.log.prompts.push(prompt.clone());
        let key = format!("steer-{}", self.log.prompts.len());
        self.respond(id, json!({ "messageId": key })).await?;
        self.update(json!({ "sessionUpdate": "user_message", "messageId": key, "content": prompt }))
            .await
    }

    async fn await_cancel(&mut self) -> io::Result<()> {
        loop {
            let Some(message) = self.read_now().await? else {
                return Err(io::ErrorKind::UnexpectedEof.into());
            };
            match message {
                Message::Notification { method, .. } if method == "session/cancel" => {
                    self.log.cancels += 1;
                    return Ok(());
                }
                Message::Request { id, method, params }
                    if method == "session/prompt" && self.protocol == Protocol::V2 =>
                {
                    self.steer(id, &params).await?;
                }
                other => self.later.push_back(other),
            }
        }
    }

    /// Reads the wire, skipping what was set aside for later.
    async fn read_now(&mut self) -> io::Result<Option<Message>> {
        let later = std::mem::take(&mut self.later);
        let message = self.read().await;
        self.later = later;
        message
    }
}

fn dirs(params: &Value) -> Vec<String> {
    params
        .get("additionalDirectories")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|d| d.as_str().map(str::to_owned))
        .collect()
}

fn mcp_names(params: &Value) -> Vec<String> {
    params
        .get("mcpServers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| s.get("name").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

fn mcp_servers(params: &Value) -> Vec<(String, Vec<String>)> {
    params
        .get("mcpServers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|server| {
            let command = server.get("command")?.as_str()?.to_owned();
            let args = server
                .get("args")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|a| a.as_str().map(str::to_owned))
                .collect();
            Some((command, args))
        })
        .collect()
}

/// Starts the MCP server, calls one tool, and returns the result's text
/// (prefixed `error: ` when the tool failed).
fn call_tool(command: &str, args: &[String], tool: &str, arguments: &Value) -> io::Result<String> {
    use std::io::{BufRead as _, BufReader, Write as _};
    let mut server = std::process::Command::new(command)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    let mut stdin = server.stdin.take().expect("piped");
    let mut stdout = BufReader::new(server.stdout.take().expect("piped"));
    let mut send = |message: Value| writeln!(stdin, "{message}");
    let mut answer = |id: u64| -> io::Result<Value> {
        let mut line = String::new();
        loop {
            line.clear();
            if stdout.read_line(&mut line)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let message: Value = serde_json::from_str(&line).map_err(|e| invalid(e.to_string()))?;
            if message.get("id").and_then(Value::as_u64) == Some(id) {
                return Ok(message);
            }
        }
    };
    send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "fake-agent", "version": "1.0.0" },
        },
    }))?;
    answer(1)?;
    send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))?;
    send(json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": { "name": tool, "arguments": arguments },
    }))?;
    let called = answer(2)?;
    drop(send);
    let result = &called["result"];
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    let _ = server.kill();
    let _ = server.wait();
    Ok(if result["isError"].as_bool() == Some(true) {
        format!("error: {text}")
    } else {
        text.to_owned()
    })
}

fn commands(commands: &[(String, String)], v2: bool) -> Value {
    commands
        .iter()
        .map(|(name, description)| {
            let mut c = json!({ "name": name, "description": description });
            if v2 {
                c["type"] = json!("command");
            }
            c
        })
        .collect()
}

fn merge(into: &mut Value, from: Value) {
    if let (Some(into), Value::Object(from)) = (into.as_object_mut(), from) {
        into.extend(from);
    }
}
