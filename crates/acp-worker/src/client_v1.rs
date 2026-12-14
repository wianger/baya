//! The worker's ACP v1 session: the upgrade layer's I/O. The blocking
//! `session/prompt` runs beside the event loop, at most one at a time
//! under the steering state machine ([`crate::steer`]); `session/load`
//! replays history the worker already has, so it is dropped (an import
//! keeps it: it has none yet); the `fs`
//! capability is served against the session's cwd ([`crate::fs`]), and the
//! `terminal` capability by the host's terminals ([`crate::terminal`]).

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::{ConnectionTo, Responder, schema as v1};
use agent_client_protocol::{Agent, Client, ConnectTo, Error, UntypedMessage};
use core_ports::{PortError, PortResult};
use core_schema::event::{AgentInfo, Decision, PromptSupport, Severity, Unopened};
use core_schema::worker::ConfigValue;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::content::{Blobs, encode};
use crate::core::Steering;
use crate::fs::Workspace;
use crate::link::{Ended, FromAgent, Open, OutBlock, OutPrompt, Shared, ToAgent};
use crate::patch::{AgentApproval, Canonical};
use crate::steer::{self, Action};
use crate::terminal::{AgentTerminals, ExitStatus};
use crate::v1::{Mapper, TermSeen};

#[derive(Debug)]
pub struct Session {
    shared: Arc<Shared>,
}

impl Session {
    #[must_use]
    pub fn new(shared: Arc<Shared>) -> Self {
        Self { shared }
    }
}

enum Inbound {
    Notification {
        message: UntypedMessage,
        replay: bool,
    },
    Permission(
        Box<(
            v1::RequestPermissionRequest,
            Responder<v1::RequestPermissionResponse>,
        )>,
    ),
    Withdrawn(AgentApproval),
    ConfigOptions(Vec<v1::SessionConfigOption>),
    ModeSet(String),
    /// What a call on one of the agent's terminals showed of it.
    Terminal {
        session: v1::SessionId,
        terminal: String,
        seen: TermSeen,
    },
    /// `session/prompt` returned. Through the inbox, so it is handled after
    /// every update the agent sent before it.
    Returned(Result<v1::PromptResponse, String>),
}

impl ConnectTo<Agent> for Session {
    #[expect(clippy::too_many_lines, reason = "a handler for each client method")]
    async fn connect_to(self, agent: impl ConnectTo<Client>) -> Result<(), Error> {
        let shared = self.shared;
        let workspace = Arc::new(Workspace::new(&shared.config.cwd));
        let replaying = Arc::new(AtomicBool::new(false));
        let (inbound, inbox) = mpsc::unbounded_channel();
        let notes = inbound.clone();
        let asks = inbound.clone();
        let tagged = replaying.clone();
        let reads = workspace.clone();
        let writes = workspace.clone();
        let terms = Terms {
            terminals: shared.config.terminals.clone(),
            cwd: shared.config.cwd.clone(),
            seen: inbound.clone(),
        };
        let (creates, outputs, waits, kills, releases) = (
            terms.clone(),
            terms.clone(),
            terms.clone(),
            terms.clone(),
            terms,
        );
        Client
            .v1()
            .name(shared.config.client_name.clone())
            .on_receive_notification(
                async move |message: UntypedMessage, _cx: ConnectionTo<Agent>| {
                    let replay = tagged.load(Ordering::SeqCst);
                    let _ = notes.send(Inbound::Notification { message, replay });
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                async move |request: v1::RequestPermissionRequest,
                            responder: Responder<v1::RequestPermissionResponse>,
                            _cx: ConnectionTo<Agent>| {
                    let _ = asks.send(Inbound::Permission(Box::new((request, responder))));
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: v1::ReadTextFileRequest,
                            responder: Responder<v1::ReadTextFileResponse>,
                            _cx: ConnectionTo<Agent>| {
                    let ws = reads.clone();
                    tokio::task::spawn_blocking(move || {
                        let _ = match ws.read(&request.path, request.line, request.limit) {
                            Ok(text) => responder.respond(v1::ReadTextFileResponse::new(text)),
                            Err(e) => responder
                                .respond_with_error(Error::invalid_params().data(e.to_string())),
                        };
                    });
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: v1::WriteTextFileRequest,
                            responder: Responder<v1::WriteTextFileResponse>,
                            _cx: ConnectionTo<Agent>| {
                    let ws = writes.clone();
                    tokio::task::spawn_blocking(move || {
                        let _ = match ws.write(&request.path, &request.content) {
                            Ok(()) => responder.respond(v1::WriteTextFileResponse::new()),
                            Err(e) => responder
                                .respond_with_error(Error::invalid_params().data(e.to_string())),
                        };
                    });
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: v1::CreateTerminalRequest,
                            responder: Responder<v1::CreateTerminalResponse>,
                            _cx: ConnectionTo<Agent>| {
                    let terms = creates.clone();
                    answer(responder, async move {
                        let id = terms.create(request).await?;
                        Ok(v1::CreateTerminalResponse::new(id))
                    });
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: v1::TerminalOutputRequest,
                            responder: Responder<v1::TerminalOutputResponse>,
                            _cx: ConnectionTo<Agent>| {
                    let terms = outputs.clone();
                    answer(responder, async move {
                        let out = terms.get()?.output(&request.terminal_id.0).await?;
                        terms.saw(
                            &request.session_id,
                            &request.terminal_id.0,
                            TermSeen::Output {
                                text: out.text.clone(),
                                exit: out.exit.clone(),
                            },
                        );
                        Ok(v1::TerminalOutputResponse::new(out.text, out.truncated)
                            .exit_status(out.exit.as_ref().map(exit_status)))
                    });
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: v1::WaitForTerminalExitRequest,
                            responder: Responder<v1::WaitForTerminalExitResponse>,
                            _cx: ConnectionTo<Agent>| {
                    let terms = waits.clone();
                    answer(responder, async move {
                        let exit = terms.get()?.wait_for_exit(&request.terminal_id.0).await?;
                        let seen = TermSeen::Exited(exit.clone());
                        terms.saw(&request.session_id, &request.terminal_id.0, seen);
                        Ok(v1::WaitForTerminalExitResponse::new(exit_status(&exit)))
                    });
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: v1::KillTerminalRequest,
                            responder: Responder<v1::KillTerminalResponse>,
                            _cx: ConnectionTo<Agent>| {
                    let terms = kills.clone();
                    answer(responder, async move {
                        terms.get()?.kill(&request.terminal_id.0).await?;
                        Ok(v1::KillTerminalResponse::new())
                    });
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: v1::ReleaseTerminalRequest,
                            responder: Responder<v1::ReleaseTerminalResponse>,
                            _cx: ConnectionTo<Agent>| {
                    let terms = releases.clone();
                    answer(responder, async move {
                        terms.get()?.release(&request.terminal_id.0).await?;
                        Ok(v1::ReleaseTerminalResponse::new())
                    });
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_with(agent, async move |cx| {
                run(shared, cx, replaying, inbound, inbox).await
            })
            .await
    }
}

/// The agent's terminals, as every `terminal/*` handler sees them.
#[derive(Clone)]
struct Terms {
    terminals: Option<Arc<AgentTerminals>>,
    cwd: PathBuf,
    /// Where what a call showed of a terminal goes, to be recorded.
    seen: mpsc::UnboundedSender<Inbound>,
}

impl Terms {
    /// An agent that calls `terminal/*` although it was not offered gets
    /// a refusal, not a crash.
    fn get(&self) -> PortResult<&AgentTerminals> {
        self.terminals
            .as_deref()
            .ok_or_else(|| PortError::Refused("terminals are not offered".to_owned()))
    }

    fn saw(&self, session: &v1::SessionId, terminal: &str, seen: TermSeen) {
        let _ = self.seen.send(Inbound::Terminal {
            session: session.clone(),
            terminal: terminal.to_owned(),
            seen,
        });
    }

    async fn create(&self, request: v1::CreateTerminalRequest) -> PortResult<String> {
        let session = request.session_id;
        let mut argv = vec![request.command];
        argv.extend(request.args);
        let command = argv.join(" ");
        // Relative to the session's cwd, like every path the agent names.
        let cwd = request
            .cwd
            .map_or_else(|| self.cwd.clone(), |dir| self.cwd.join(dir));
        let env = request
            .env
            .into_iter()
            .map(|var| (var.name, var.value))
            .collect();
        let cwd = cwd.to_string_lossy().into_owned();
        let id = self
            .get()?
            .create(argv, cwd.clone(), env, request.output_byte_limit)
            .await?;
        if let Ok(term) = id.parse().map(core_schema::ids::TermId) {
            self.saw(&session, &id, TermSeen::Created { term, command, cwd });
        }
        Ok(id)
    }
}

/// Answers on a task of its own: a terminal call may wait as long as the
/// command runs.
fn answer<T, F>(responder: Responder<T>, work: F)
where
    T: agent_client_protocol::JsonRpcResponse + Send + 'static,
    F: Future<Output = PortResult<T>> + Send + 'static,
{
    tokio::spawn(async move {
        let _ = match work.await {
            Ok(reply) => responder.respond(reply),
            Err(PortError::NotFound) => {
                responder.respond_with_error(Error::invalid_params().data("unknown terminal"))
            }
            Err(e) => responder.respond_with_error(Error::internal_error().data(e.to_string())),
        };
    });
}

fn exit_status(exit: &ExitStatus) -> v1::TerminalExitStatus {
    v1::TerminalExitStatus::new()
        .exit_code(exit.code)
        .signal(exit.signal.clone())
}

fn out_block(block: OutBlock) -> v1::ContentBlock {
    match block {
        OutBlock::Text(text) => v1::ContentBlock::Text(v1::TextContent::new(text)),
        OutBlock::Image { data, mime, uri } => {
            v1::ContentBlock::Image(v1::ImageContent::new(encode(&data), mime).uri(uri))
        }
        OutBlock::Audio { data, mime } => {
            v1::ContentBlock::Audio(v1::AudioContent::new(encode(&data), mime))
        }
        OutBlock::Link(link) => v1::ContentBlock::ResourceLink(
            v1::ResourceLink::new(link.name, link.uri)
                .title(link.title)
                .description(link.description)
                .mime_type(link.mime)
                .size(link.size.and_then(|s| i64::try_from(s).ok())),
        ),
        OutBlock::TextResource { uri, mime, text } => v1::ContentBlock::Resource(
            v1::EmbeddedResource::new(v1::EmbeddedResourceResource::TextResourceContents(
                v1::TextResourceContents::new(text, uri).mime_type(mime),
            )),
        ),
        OutBlock::BlobResource { uri, mime, data } => v1::ContentBlock::Resource(
            v1::EmbeddedResource::new(v1::EmbeddedResourceResource::BlobResourceContents(
                v1::BlobResourceContents::new(encode(&data), uri).mime_type(mime),
            )),
        ),
        // v1 has no skill content: a skill is invoked as its slash command.
        OutBlock::Skill(name) => v1::ContentBlock::Text(v1::TextContent::new(format!("/{name}"))),
    }
}

fn outcome(decision: Decision) -> v1::RequestPermissionResponse {
    v1::RequestPermissionResponse::new(match decision {
        Decision::Selected(option) => {
            v1::RequestPermissionOutcome::Selected(v1::SelectedPermissionOutcome::new(option))
        }
        Decision::Cancelled => v1::RequestPermissionOutcome::Cancelled,
    })
}

fn capabilities(terminal: bool) -> v1::ClientCapabilities {
    v1::ClientCapabilities::new()
        .terminal(terminal)
        .fs(v1::FileSystemCapabilities::new()
            .read_text_file(true)
            .write_text_file(true))
        .subagents(v1::SubagentCapabilities::new())
        .plan(v1::PlanCapabilities::new())
        .session(
            v1::ClientSessionCapabilities::new()
                .compaction(v1::CompactionCapabilities::new())
                .config_options(v1::SessionConfigOptionsCapabilities::new())
                .notices(v1::NoticeCapabilities::new()),
        )
}

#[expect(clippy::too_many_lines, reason = "the session's whole event loop")]
async fn run(
    shared: Arc<Shared>,
    cx: ConnectionTo<Agent>,
    replaying: Arc<AtomicBool>,
    inbound: mpsc::UnboundedSender<Inbound>,
    mut inbox: mpsc::UnboundedReceiver<Inbound>,
) -> Result<(), Error> {
    let config = &shared.config;
    let initialized = cx
        .send_request(
            v1::InitializeRequest::new(ProtocolVersion::V1)
                .client_info(v1::Implementation::new(
                    config.client_name.clone(),
                    config.client_version.clone(),
                ))
                .client_capabilities(capabilities(config.terminals.is_some())),
        )
        .block_task()
        .await?;
    let cwd: PathBuf = config.cwd.clone();
    let mcp: Vec<v1::McpServer> = config
        .mcp
        .iter()
        .map(|m| {
            v1::McpServer::Stdio(
                v1::McpServerStdio::new(m.name.clone(), m.command.clone()).args(m.args.clone()),
            )
        })
        .collect();
    let resume = shared
        .agent_session
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let mut notices = Vec::new();
    let importing = config.open == Open::Import;
    // A v1 agent takes further directories only when it says so.
    let dirs = if initialized
        .agent_capabilities
        .session_capabilities
        .additional_directories
        .is_some()
    {
        config.dirs.clone()
    } else {
        if !config.dirs.is_empty() {
            notices.push(Canonical::Notice {
                severity: Severity::Warning,
                title: "The agent takes no further directories: it works in its own only"
                    .to_owned(),
                description: Some(
                    config
                        .dirs
                        .iter()
                        .map(|d| d.display().to_string())
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
            });
        }
        Vec::new()
    };
    let mut opened = None;
    if let Some(id) = resume {
        let can = &initialized.agent_capabilities;
        // A worker reopens without the history it has (`session/resume`)
        // when the agent can; an import needs it (`session/load`).
        let reopened = if !importing && can.session_capabilities.resume.is_some() {
            cx.send_request(
                v1::ResumeSessionRequest::new(id.clone(), cwd.clone())
                    .additional_directories(dirs.clone())
                    .mcp_servers(mcp.clone()),
            )
            .block_task()
            .await
            .map(|r| (r.modes, r.config_options))
        } else if can.load_session {
            replaying.store(true, Ordering::SeqCst);
            let loaded = cx
                .send_request(
                    v1::LoadSessionRequest::new(id.clone(), cwd.clone())
                        .additional_directories(dirs.clone())
                        .mcp_servers(mcp.clone()),
                )
                .block_task()
                .await;
            replaying.store(false, Ordering::SeqCst);
            loaded.map(|r| (r.modes, r.config_options))
        } else {
            let why = "the agent cannot reopen sessions";
            if importing {
                return Err(Error::internal_error().data(why));
            }
            shared.end(Ended::Unopened(Unopened {
                why: why.to_owned(),
                gone: true,
            }));
            return Ok(());
        };
        match reopened {
            Ok((modes, options)) => opened = Some((v1::SessionId::new(id), modes, options)),
            // Never a fresh session in its place: the log is bound to this
            // one (an import is of its history or nothing). A final
            // refusal stops a worker's link; anything else is tried again.
            Err(e) => {
                if !importing && let Some(unopened) = crate::link::unopened(&e) {
                    shared.end(Ended::Unopened(unopened));
                    return Ok(());
                }
                return Err(e);
            }
        }
    }
    if importing && opened.is_none() {
        return Err(Error::internal_error().data("an import needs the agent's session"));
    }
    let (session, modes, options) = if let Some(opened) = opened {
        opened
    } else {
        let created = cx
            .send_request(
                v1::NewSessionRequest::new(cwd.clone())
                    .additional_directories(dirs)
                    .mcp_servers(mcp),
            )
            .block_task()
            .await?;
        (created.session_id, created.modes, created.config_options)
    };
    *shared
        .agent_session
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(session.0.to_string());
    let mut mapper = Mapper::new(session.clone(), cwd, shared.mint());
    let mut setup = mapper.setup(modes, options);
    setup.extend(notices);
    shared.emit(setup, Vec::new());
    let info = initialized.agent_info.as_ref();
    // What the agent said while the session was opened (an import's whole
    // history) comes first: Ready goes once it is folded, and no command
    // is taken before.
    // This connection's commands: they end with it.
    let (to_me, mut commands) = mpsc::unbounded_channel();
    let mut ready = Some(FromAgent::Ready {
        info: AgentInfo {
            name: info.map_or_else(|| "unknown".to_owned(), |i| i.name.clone()),
            title: info.and_then(|i| i.title.clone()),
            version: info.map_or_else(String::new, |i| i.version.clone()),
            protocol: 1,
            prompt: {
                let can = &initialized.agent_capabilities.prompt_capabilities;
                PromptSupport {
                    image: can.image,
                    audio: can.audio,
                    embedded: can.embedded_context,
                }
            },
        },
        agent_session: session.0.to_string(),
        steering: Steering::Emulated(config.v1_steering),
        commands: to_me,
    });

    let epoch = Instant::now();
    let mut steering: steer::Steering<Vec<OutPrompt>> = steer::Steering::default();
    let mut held: BTreeMap<AgentApproval, Responder<v1::RequestPermissionResponse>> =
        BTreeMap::new();
    let mut stop = shared.stopping.subscribe();
    loop {
        if inbox.is_empty()
            && let Some(ready) = ready.take()
        {
            shared.send(ready);
        }
        let mut actions = Vec::new();
        let deadline = steering.deadline().map(|d| epoch + d);
        tokio::select! {
            () = async { drop(stop.wait_for(|s| *s).await) } => {
                shared.end(Ended::Shutdown);
                return Ok(());
            }
            command = commands.recv(), if ready.is_none() => {
                let Some(command) = command else {
                    shared.end(Ended::Shutdown);
                    return Ok(());
                };
                match command {
                    ToAgent::Prompt { turn, prompts } => actions = steering.prompt(turn, prompts),
                    ToAgent::Cancel { turn } => actions = steering.cancel(turn),
                    // The core emulates steering for v1: it never steers.
                    ToAgent::Steer { .. } => {}
                    ToAgent::Resolve { handle, decision } => {
                        if let Some(responder) = held.remove(&handle) {
                            let _ = responder.respond(outcome(decision));
                            // Running again only once nothing else is asked.
                            if held.is_empty() && steering.in_flight().is_some() {
                                shared.emit(mapper.permission_settled(), Vec::new());
                            }
                        }
                    }
                    ToAgent::SetConfig { id, value, reply } => {
                        set_config(&cx, &mapper, &session, id, value, reply, inbound.clone());
                    }
                }
            }
            () = async { tokio::time::sleep_until(deadline.expect("guarded")).await }, if deadline.is_some() => {
                // The core ends the cancelled turn when the link reports
                // the replacement; nothing reaches the dying agent before.
                if steering.tick(epoch.elapsed()).contains(&Action::Restart) {
                    shared.end(Ended::Replace);
                    return Ok(());
                }
            }
            message = inbox.recv() => {
                let Some(message) = message else { continue };
                let mut blobs = Blobs::default();
                let events = match message {
                    // History the worker already has; what the session is
                    // now (its commands, mode, options, title, usage) is
                    // taken, whether it came amid the history or after.
                    // An import keeps all of it.
                    Inbound::Notification { message, replay: true } => {
                        if importing || says_how_it_stands(&message) {
                            notification(&mut mapper, &message, &mut blobs)
                        } else {
                            Vec::new()
                        }
                    }
                    Inbound::Notification { message, replay: false } => {
                        notification(&mut mapper, &message, &mut blobs)
                    }
                    Inbound::Permission(asked) => {
                        let (request, responder) = *asked;
                        let handle = shared.handle();
                        let cancellation = responder.cancellation();
                        let withdrawn = inbound.clone();
                        tokio::spawn(async move {
                            cancellation.cancelled().await;
                            let _ = withdrawn.send(Inbound::Withdrawn(handle));
                        });
                        held.insert(handle, responder);
                        mapper.permission(request, handle, &mut blobs)
                    }
                    Inbound::Withdrawn(handle) => match held.remove(&handle) {
                        Some(responder) => {
                            let _ = responder.respond(outcome(Decision::Cancelled));
                            let mut events = vec![Canonical::ApprovalWithdrawn(handle)];
                            if held.is_empty() && steering.in_flight().is_some() {
                                events.extend(mapper.permission_settled());
                            }
                            events
                        }
                        None => Vec::new(),
                    },
                    Inbound::Terminal { session, terminal, seen } => {
                        mapper.terminal(&session, &terminal, seen, &mut blobs)
                    }
                    Inbound::ConfigOptions(options) => mapper.config_options_set(options),
                    Inbound::ModeSet(mode) => mapper.mode_set(mode),
                    Inbound::Returned(result) => {
                        actions = steering.returned();
                        mapper.prompt_returned(result)
                    }
                };
                shared.emit(events, blobs.take());
            }
            () = cx.incoming_closed() => {
                shared.end(Ended::Lost("the agent exited".to_owned()));
                return Ok(());
            }
        }
        for action in actions {
            match action {
                Action::SendPrompt { turn, prompt } => {
                    let shown: Vec<_> = prompt.iter().map(|p| (p.id, p.content.clone())).collect();
                    shared.emit(mapper.prompt_sent(turn, &shown), Vec::new());
                    let blocks = prompt
                        .into_iter()
                        .flat_map(|p| p.blocks)
                        .map(out_block)
                        .collect();
                    let sent = cx.send_request(v1::PromptRequest::new(session.clone(), blocks));
                    let returned = inbound.clone();
                    tokio::spawn(async move {
                        let result = sent.block_task().await.map_err(|e| e.to_string());
                        let _ = returned.send(Inbound::Returned(result));
                    });
                }
                Action::SendCancel => {
                    cx.send_notification(v1::CancelNotification::new(session.clone()))?;
                    steering.cancel_sent(epoch.elapsed());
                }
                Action::Restart => unreachable!("only a tick restarts"),
            }
        }
    }
}

fn set_config(
    cx: &ConnectionTo<Agent>,
    mapper: &Mapper,
    session: &v1::SessionId,
    id: String,
    value: ConfigValue,
    reply: tokio::sync::oneshot::Sender<Result<(), String>>,
    loopback: mpsc::UnboundedSender<Inbound>,
) {
    if mapper.is_mode_option(&id) {
        let ConfigValue::Choice(mode) = value else {
            let _ = reply.send(Err("modes are chosen, not switched".to_owned()));
            return;
        };
        let sent = cx.send_request(v1::SetSessionModeRequest::new(
            session.clone(),
            mode.clone(),
        ));
        tokio::spawn(async move {
            match sent.block_task().await {
                Ok(_) => {
                    let _ = loopback.send(Inbound::ModeSet(mode));
                    let _ = reply.send(Ok(()));
                }
                Err(e) => {
                    let _ = reply.send(Err(e.to_string()));
                }
            }
        });
        return;
    }
    let value = match value {
        ConfigValue::Choice(choice) => {
            v1::SessionConfigOptionValue::from(v1::SessionConfigValueId::new(choice))
        }
        ConfigValue::Boolean(b) => v1::SessionConfigOptionValue::from(b),
    };
    let sent = cx.send_request(v1::SetSessionConfigOptionRequest::new(
        session.clone(),
        id,
        value,
    ));
    tokio::spawn(async move {
        match sent.block_task().await {
            Ok(response) => {
                let _ = loopback.send(Inbound::ConfigOptions(response.config_options));
                let _ = reply.send(Ok(()));
            }
            Err(e) => {
                let _ = reply.send(Err(e.to_string()));
            }
        }
    });
}

/// Whether `n` says how the session stands rather than what happened in
/// it: replaying such a notice repeats no history.
fn says_how_it_stands(n: &UntypedMessage) -> bool {
    n.method == "session/update"
        && serde_json::from_value::<v1::SessionNotification>(n.params.clone()).is_ok_and(|n| {
            matches!(
                n.update,
                v1::SessionUpdate::AvailableCommandsUpdate(_)
                    | v1::SessionUpdate::CurrentModeUpdate(_)
                    | v1::SessionUpdate::ConfigOptionUpdate(_)
                    | v1::SessionUpdate::SessionInfoUpdate(_)
                    | v1::SessionUpdate::UsageUpdate(_)
            )
        })
}

fn notification(mapper: &mut Mapper, n: &UntypedMessage, blobs: &mut Blobs) -> Vec<Canonical> {
    let raw = || serde_json::json!({ "method": n.method, "params": n.params }).to_string();
    if n.method != "session/update" {
        return crate::beyond::notification(n)
            .unwrap_or_else(|| vec![Canonical::Gap { raw: raw() }]);
    }
    match serde_json::from_value::<v1::SessionNotification>(n.params.clone()) {
        Ok(update) => mapper.update(update, blobs),
        Err(e) => vec![Canonical::Gap {
            raw: format!("{e}: {}", raw()),
        }],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(update: &serde_json::Value) -> UntypedMessage {
        UntypedMessage {
            method: "session/update".to_owned(),
            params: serde_json::json!({ "sessionId": "s", "update": update }),
        }
    }

    #[test]
    fn replayed_state_is_taken_and_replayed_history_is_not() {
        let commands = update(&serde_json::json!({
            "sessionUpdate": "available_commands_update",
            "availableCommands": [{ "name": "review", "description": "Review" }],
        }));
        let title = update(&serde_json::json!({
            "sessionUpdate": "session_info_update", "title": "Fix the bug",
        }));
        let said = update(&serde_json::json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "hello" },
        }));
        assert!(says_how_it_stands(&commands));
        assert!(says_how_it_stands(&title));
        assert!(!says_how_it_stands(&said));
    }
}
