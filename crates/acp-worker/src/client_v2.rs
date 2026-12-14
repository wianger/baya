//! The worker's ACP v2 session. v2 needs no adaptation: prompts and
//! steering are both `session/prompt`, the agent reports its own state, and
//! every update maps one to one ([`crate::v2`]).

use core_schema::ids::TurnId;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v2::{ConnectionTo, Responder, schema as v2};
use agent_client_protocol::{Agent, Client, ConnectTo, Error, UntypedMessage};
use core_schema::event::{AgentInfo, Decision, PromptSupport, Severity};
use core_schema::worker::ConfigValue;
use tokio::sync::mpsc;

use crate::content::{Blobs, encode};
use crate::core::Steering;
use crate::link::{Ended, FromAgent, Open, OutBlock, OutPrompt, Shared, ToAgent};
use crate::patch::{AgentApproval, Canonical};
use crate::v1::prompt_key;
use crate::v2::{Mapper, config_options};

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
    Notification(UntypedMessage),
    Permission(
        Box<(
            v2::RequestPermissionRequest,
            Responder<v2::RequestPermissionResponse>,
        )>,
    ),
    Withdrawn(AgentApproval),
    /// What a response said. Through the inbox, so it is applied after
    /// every update the agent sent before it.
    Answered(Vec<Canonical>),
}

impl ConnectTo<Agent> for Session {
    async fn connect_to(self, agent: impl ConnectTo<Client>) -> Result<(), Error> {
        let shared = self.shared;
        let (inbound, inbox) = mpsc::unbounded_channel();
        let notes = inbound.clone();
        let asks = inbound.clone();
        Client
            .v2()
            .name(shared.config.client_name.clone())
            .on_receive_notification(
                async move |n: UntypedMessage, _cx: ConnectionTo<Agent>| {
                    // Never blocks: handlers run in the dispatch loop.
                    let _ = notes.send(Inbound::Notification(n));
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                async move |request: v2::RequestPermissionRequest,
                            responder: Responder<v2::RequestPermissionResponse>,
                            _cx: ConnectionTo<Agent>| {
                    let _ = asks.send(Inbound::Permission(Box::new((request, responder))));
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_with(agent, async move |cx| run(shared, cx, inbound, inbox).await)
            .await
    }
}

fn out_block(block: OutBlock) -> v2::ContentBlock {
    match block {
        OutBlock::Text(text) => v2::ContentBlock::Text(v2::TextContent::new(text)),
        OutBlock::Image { data, mime, uri } => {
            v2::ContentBlock::Image(v2::ImageContent::new(encode(&data), mime).uri(uri))
        }
        OutBlock::Audio { data, mime } => {
            v2::ContentBlock::Audio(v2::AudioContent::new(encode(&data), mime))
        }
        OutBlock::Link(link) => v2::ContentBlock::ResourceLink(
            v2::ResourceLink::new(link.name, link.uri)
                .title(link.title)
                .description(link.description)
                .mime_type(link.mime.map(v2::MediaType::from))
                .size(link.size),
        ),
        OutBlock::TextResource { uri, mime, text } => v2::ContentBlock::Resource(
            v2::EmbeddedResource::new(v2::EmbeddedResourceResource::TextResourceContents(
                v2::TextResourceContents::new(text, uri).mime_type(mime.map(v2::MediaType::from)),
            )),
        ),
        OutBlock::BlobResource { uri, mime, data } => v2::ContentBlock::Resource(
            v2::EmbeddedResource::new(v2::EmbeddedResourceResource::BlobResourceContents(
                v2::BlobResourceContents::new(encode(&data), uri)
                    .mime_type(mime.map(v2::MediaType::from)),
            )),
        ),
        OutBlock::Skill(name) => v2::ContentBlock::Skill(v2::SkillReference::new(name)),
    }
}

fn outcome(decision: Decision) -> v2::RequestPermissionResponse {
    v2::RequestPermissionResponse::new(match decision {
        Decision::Selected(option) => {
            v2::RequestPermissionOutcome::Selected(v2::SelectedPermissionOutcome::new(option))
        }
        Decision::Cancelled => v2::CancelledPermissionOutcome::new().into(),
    })
}

#[expect(clippy::too_many_lines, reason = "the session's whole event loop")]
async fn run(
    shared: Arc<Shared>,
    cx: ConnectionTo<Agent>,
    inbound: mpsc::UnboundedSender<Inbound>,
    mut inbox: mpsc::UnboundedReceiver<Inbound>,
) -> Result<(), Error> {
    let config = &shared.config;
    let initialized = cx
        .send_request(
            v2::InitializeRequest::new(
                ProtocolVersion::V2,
                v2::Implementation::new(config.client_name.clone(), config.client_version.clone()),
            )
            .capabilities(v2::ClientCapabilities::new().session(
                v2::ClientSessionCapabilities::new().commands(v2::CommandsCapabilities::new()),
            )),
        )
        .block_task()
        .await?;
    let cwd = config.cwd.clone();
    let mut notices = Vec::new();
    // A v2 agent may take no stdio MCP servers: it is offered none then.
    let stdio = initialized
        .capabilities
        .session
        .as_ref()
        .and_then(|s| s.mcp.as_ref())
        .is_some_and(|m| m.stdio.is_some());
    let mcp: Vec<v2::McpServer> = if stdio {
        config
            .mcp
            .iter()
            .map(|m| {
                v2::McpServer::Stdio(
                    v2::McpServerStdio::new(m.name.clone(), m.command.clone()).args(m.args.clone()),
                )
            })
            .collect()
    } else {
        if !config.mcp.is_empty() {
            notices.push(Canonical::Notice {
                severity: Severity::Warning,
                title: "The agent takes no stdio MCP servers: it cannot work with other sessions"
                    .to_owned(),
                description: None,
            });
        }
        Vec::new()
    };
    let resume = shared
        .agent_session
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let dirs = config.dirs.iter().map(PathBuf::as_path);
    let importing = config.open == Open::Import;
    let resumed = match resume {
        Some(id) => {
            let request = v2::ResumeSessionRequest::new(id.clone(), cwd.as_path())
                .additional_directories(dirs.clone())
                .mcp_servers(mcp.clone())
                .replay_from(importing.then(|| v2::ReplayFrom::Start(v2::ReplayFromStart::new())));
            match cx
                .resume_session_from(request)
                .start_session()
                .block_task()
                .await
            {
                Ok(setup) => Some((
                    setup.session,
                    setup.response.config_options,
                    setup.response.available_commands,
                )),
                // Never a fresh session in its place: the log is bound to
                // this one (an import is of its history or nothing). A
                // final refusal stops a worker's link; anything else is
                // tried again.
                Err(e) => {
                    if !importing && let Some(unopened) = crate::link::unopened(&e) {
                        shared.end(Ended::Unopened(unopened));
                        return Ok(());
                    }
                    return Err(e);
                }
            }
        }
        None if importing => {
            return Err(Error::internal_error().data("an import needs the agent's session"));
        }
        None => None,
    };
    let (session, options, commands) = if let Some(resumed) = resumed {
        resumed
    } else {
        let setup = cx
            .build_session_from(
                v2::NewSessionRequest::new(cwd.as_path())
                    .additional_directories(dirs)
                    .mcp_servers(mcp),
            )
            .start_session()
            .block_task()
            .await?;
        (
            setup.session,
            setup.response.config_options,
            setup.response.available_commands,
        )
    };
    let session_id = session.session_id().0.to_string();
    *shared
        .agent_session
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(session_id.clone());
    let mapper = Mapper::new(session.session_id().clone());
    let mut setup = mapper.setup(options, commands);
    setup.extend(notices);
    shared.emit(setup, Vec::new());
    // What the agent said while the session was set up comes first: Ready
    // goes once it is folded, and no command is taken before.
    // This connection's commands: they end with it.
    let (to_me, mut commands) = mpsc::unbounded_channel();
    let mut ready = Some(FromAgent::Ready {
        info: AgentInfo {
            name: initialized.info.name.clone(),
            title: initialized.info.title.clone(),
            version: initialized.info.version.clone(),
            protocol: 2,
            prompt: {
                let can = initialized
                    .capabilities
                    .session
                    .as_ref()
                    .and_then(|s| s.prompt.as_ref());
                PromptSupport {
                    image: can.is_some_and(|p| p.image.is_some()),
                    audio: can.is_some_and(|p| p.audio.is_some()),
                    embedded: can.is_some_and(|p| p.embedded_context.is_some()),
                }
            },
        },
        agent_session: session_id,
        steering: Steering::Native,
        commands: to_me,
    });

    let mut held: BTreeMap<AgentApproval, Responder<v2::RequestPermissionResponse>> =
        BTreeMap::new();
    let mut stop = shared.stopping.subscribe();
    // An import's history ends with exactly one replay marker: without it
    // the replay may be cut short, and nothing is made of it.
    let mut replays = 0u32;
    loop {
        if inbox.is_empty()
            && let Some(ready) = ready.take()
        {
            if importing && replays != 1 {
                let why = if replays == 0 {
                    "the agent did not say its replay was complete"
                } else {
                    "the agent said its replay was complete more than once"
                };
                return Err(Error::internal_error().data(why));
            }
            shared.send(ready);
        }
        tokio::select! {
            () = async { drop(stop.wait_for(|s| *s).await) } => {
                shared.end(Ended::Shutdown);
                    let _ = session.close().block_task().await;
                return Ok(());
            }
            command = commands.recv(), if ready.is_none() => {
                let Some(command) = command else {
                    shared.end(Ended::Shutdown);
                    let _ = session.close().block_task().await;
                    return Ok(());
                };
                match command {
                    ToAgent::Prompt { turn, prompts } => {
                        let sent: Vec<_> = prompts
                            .into_iter()
                            .map(|OutPrompt { id, blocks, .. }| {
                                let blocks = blocks.into_iter().map(out_block).collect();
                                // A UUID is always a valid key.
                                match v2::IdempotencyKey::new(prompt_key(id)) {
                                    Ok(key) => session.send_prompt_blocks_with_key(blocks, key),
                                    Err(_) => session.send_prompt_blocks(blocks),
                                }
                                .block_task()
                            })
                            .collect();
                        let answered = inbound.clone();
                        tokio::spawn(async move {
                            // Of this turn: a refusal heard late ends no later one.
                            let refused = refusals(turn, futures::future::join_all(sent).await);
                            if !refused.is_empty() {
                                let _ = answered.send(Inbound::Answered(refused));
                            }
                        });
                    }
                    ToAgent::Steer { blocks } => {
                        let sent = session.send_prompt_blocks(blocks.into_iter().map(out_block).collect());
                        let answered = inbound.clone();
                        tokio::spawn(async move {
                            if let Err(e) = sent.block_task().await {
                                let refused = Canonical::Notice {
                                    severity: Severity::Warning,
                                    title: "The agent refused the steering input".to_owned(),
                                    description: Some(e.to_string()),
                                };
                                let _ = answered.send(Inbound::Answered(vec![refused]));
                            }
                        });
                    }
                    ToAgent::Cancel { .. } => {
                        session.cancel_active_work()?;
                    }
                    ToAgent::Resolve { handle, decision } => {
                        if let Some(responder) = held.remove(&handle) {
                            // The agent may have stopped waiting meanwhile.
                            let _ = responder.respond(outcome(decision));
                        }
                    }
                    ToAgent::SetConfig { id, value, reply } => {
                        let value = match value {
                            ConfigValue::Choice(choice) => v2::SessionConfigOptionValue::Id {
                                value: v2::SessionConfigValueId::new(choice),
                            },
                            ConfigValue::Boolean(b) => v2::SessionConfigOptionValue::Boolean { value: b },
                        };
                        let sent = session.set_config_option(id, value);
                        let answered = inbound.clone();
                        tokio::spawn(async move {
                            match sent.block_task().await {
                                Ok(response) => {
                                    let (options, gaps) = config_options(response.config_options);
                                    let mut events = vec![Canonical::State(
                                        core_schema::event::StateField::ConfigOptions(options),
                                    )];
                                    events.extend(gaps.into_iter().map(|raw| Canonical::Gap { raw }));
                                    let _ = answered.send(Inbound::Answered(events));
                                    let _ = reply.send(Ok(()));
                                }
                                Err(e) => {
                                    let _ = reply.send(Err(e.to_string()));
                                }
                            }
                        });
                    }
                }
            }
            message = inbox.recv() => {
                let Some(message) = message else { continue };
                let mut blobs = Blobs::default();
                let events = match message {
                    // Importing, what comes after the replay is not history.
                    Inbound::Notification(n) if importing && ready.is_some() && replays > 0 => {
                        replays += u32::from(replay_complete(&n));
                        Vec::new()
                    }
                    Inbound::Notification(n) => {
                        replays += u32::from(replay_complete(&n));
                        notification(&mapper, &n, &mut blobs)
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
                    Inbound::Answered(events) => events,
                    Inbound::Withdrawn(handle) => match held.remove(&handle) {
                        Some(responder) => {
                            let _ = responder.respond(outcome(Decision::Cancelled));
                            vec![Canonical::ApprovalWithdrawn(handle)]
                        }
                        None => Vec::new(),
                    },
                };
                shared.emit(events, blobs.take());
            }
            () = cx.incoming_closed() => {
                shared.end(Ended::Lost("the agent exited".to_owned()));
                return Ok(());
            }
        }
    }
}

/// Whether `n` says the agent's replay of a session's history is done.
fn replay_complete(n: &UntypedMessage) -> bool {
    n.method == "session/update"
        && n.params
            .pointer("/update/sessionUpdate")
            .and_then(|v| v.as_str())
            == Some("replay_complete")
}

fn notification(mapper: &Mapper, n: &UntypedMessage, blobs: &mut Blobs) -> Vec<Canonical> {
    let raw = || serde_json::json!({ "method": n.method, "params": n.params }).to_string();
    if n.method != "session/update" {
        return crate::beyond::notification(n)
            .unwrap_or_else(|| vec![Canonical::Gap { raw: raw() }]);
    }
    match serde_json::from_value::<v2::UpdateSessionNotification>(n.params.clone()) {
        Ok(update) => mapper.update(update, blobs),
        Err(e) => vec![Canonical::Gap {
            raw: format!("{e}: {}", raw()),
        }],
    }
}

/// What the turn becomes when some of the prompts sent for it together
/// were refused: it failed if all were, and goes on with a warning for
/// each one refused otherwise.
fn refusals<T, E: std::fmt::Display>(turn: TurnId, answers: Vec<Result<T, E>>) -> Vec<Canonical> {
    let sent = answers.len();
    let refused: Vec<String> = answers
        .into_iter()
        .filter_map(|a| a.err().map(|e| e.to_string()))
        .collect();
    if refused.len() == sent {
        return refused
            .into_iter()
            .next()
            .map(|message| Canonical::TurnFailed { message, turn })
            .into_iter()
            .collect();
    }
    refused
        .into_iter()
        .map(|why| Canonical::Notice {
            severity: Severity::Warning,
            title: "The agent refused one of the prompts".to_owned(),
            description: Some(why),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(message: &str) -> Canonical {
        Canonical::TurnFailed {
            message: message.to_owned(),
            turn: TurnId(1),
        }
    }

    #[test]
    fn a_turn_fails_only_when_every_prompt_of_it_was_refused() {
        let ok = || Ok::<(), String>(());
        let no = |why: &str| Err::<(), String>(why.to_owned());
        assert_eq!(refusals(TurnId(1), vec![ok(), ok()]), Vec::new());
        assert_eq!(refusals(TurnId(1), vec![no("busy")]), vec![failed("busy")]);
        assert_eq!(
            refusals(TurnId(1), vec![no("a"), no("b")]),
            vec![failed("a")]
        );
        assert!(matches!(
            refusals(TurnId(1), vec![ok(), no("too large")]).as_slice(),
            [Canonical::Notice { severity: Severity::Warning, description: Some(d), .. }] if d == "too large"
        ));
    }
}
