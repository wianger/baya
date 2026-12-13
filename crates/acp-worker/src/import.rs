//! `acp-worker import`: an agent's own session, with its history, as the
//! first events of a new session (design §7). One agent process opens the
//! session with its whole history replayed ([`Open::Import`]); what it
//! says is folded as a worker folds it, but without turns or approvals:
//! nothing of it ran here. A tool call the history leaves unfinished ended
//! with the agent that ran it, so it is cancelled, never left running.

use std::sync::Arc;
use std::time::Duration;

use core_ports::{BlobStore, Clock, Rng, SessionMeta};
use core_schema::event::{Event, Persisted, Severity, StateField, ToolStatus};
use tokio::sync::mpsc;

use crate::core::{Core, Now, Steering};
use crate::link::{self, Closed, FromAgent, LinkConfig, Open, Shared, ToAgent};
use crate::patch::{Canonical, ToolCallPatch};

/// How long the agent has to close the session once its history is in.
const CLOSING: Duration = Duration::from_secs(5);

/// The new session's first events, and its meta: bound to the agent's
/// session, which its worker resumes from then on.
#[derive(Debug)]
pub struct Imported {
    pub events: Vec<Persisted>,
    pub meta: SessionMeta,
}

/// Which session to import, and what its agent's listing said of it.
#[derive(Clone, Debug)]
pub struct Ask {
    /// How to reach the agent; its `open` must be [`Open::Import`].
    pub link: LinkConfig,
    pub agent_session: String,
    /// The title the agent listed, until the history says otherwise.
    pub title: Option<String>,
}

/// Replays the session's history into a new session's first events.
///
/// # Errors
/// The agent cannot be started, refuses to open the session with its
/// history, or goes away before it is in; a blob cannot be stored.
pub async fn import<B: BlobStore, C: Clock>(
    ask: Ask,
    blobs: &B,
    clock: &C,
    rng: Arc<dyn Rng>,
) -> Result<Imported, String> {
    let Ask {
        link,
        agent_session,
        title,
    } = ask;
    if link.open != Open::Import {
        return Err("an import opens the agent's session with Open::Import".to_owned());
    }
    let now = || Now {
        wall: clock.now(),
        mono: clock.monotonic(),
    };
    let steering = Steering::Emulated(link.v1_steering);
    let mut core = Core::start(Vec::new(), None, steering, rng.clone(), now());
    core.apply(
        Canonical::Notice {
            severity: Severity::Info,
            title: "Imported from the agent's own session".to_owned(),
            description: Some(agent_session.clone()),
        },
        now(),
    );
    if let Some(title) = title {
        core.apply(Canonical::State(StateField::Title(title)), now());
    }
    let (to_agent, commands) = mpsc::unbounded_channel::<ToAgent>();
    let (events, mut from_agent) = mpsc::unbounded_channel();
    let shared = Arc::new(Shared::new(
        link,
        Some(agent_session),
        commands,
        events,
        rng.as_ref(),
    ));
    let session = shared.clone();
    let mut agent = tokio::spawn(async move { link::connect(&session).await });
    loop {
        tokio::select! {
            biased;
            heard = from_agent.recv() => match heard {
                Some(FromAgent::Events { events, blobs: new }) => {
                    for blob in new {
                        let stored = blobs
                            .put(blob.bytes, blob.mime)
                            .await
                            .map_err(|e| format!("cannot store a blob: {e}"))?;
                        if stored.hash != blob.hash {
                            return Err("the blob store hashed a blob differently".to_owned());
                        }
                    }
                    for event in events.into_iter().filter(happened) {
                        core.apply(event, now());
                    }
                }
                Some(FromAgent::Ready { info, agent_session, steering }) => {
                    core.agent_ready(info, agent_session, steering, now());
                    break;
                }
                // One connection: it is never replaced, nor stopped.
                Some(FromAgent::Restarting { why }) => return Err(why),
                Some(FromAgent::Unopened(unopened)) => return Err(unopened.why),
                None => return Err("the link went away".to_owned()),
            },
            ended = &mut agent => {
                return Err(match ended {
                    Ok(Closed::Lost(why)) => why,
                    Ok(Closed::Unopened(unopened)) => unopened.why,
                    Ok(Closed::Shutdown | Closed::Replace) => {
                        "the agent ended the session before its history was in".to_owned()
                    }
                    Err(e) => format!("the link failed: {e}"),
                });
            }
        }
    }
    // The history is in: the agent closes the session.
    drop(to_agent);
    if tokio::time::timeout(CLOSING, &mut agent).await.is_err() {
        agent.abort();
    }
    cancel_unfinished(&mut core, now());
    let mut events: Vec<Persisted> = core.entities().iter().cloned().collect();
    events.sort_by_key(|p| p.updated_seq);
    Ok(Imported {
        events,
        meta: core.meta(clock.now()),
    })
}

/// What a history holds: not its turns' running, nor what was asked of
/// someone then, which nobody here can answer.
fn happened(event: &Canonical) -> bool {
    !matches!(
        event,
        Canonical::Activity(_)
            | Canonical::Approval(_)
            | Canonical::ApprovalWithdrawn(_)
            | Canonical::TurnFailed { .. }
    )
}

/// Cancels each tool call the history leaves unfinished.
fn cancel_unfinished(core: &mut Core, now: Now) {
    let unfinished: Vec<_> = core
        .entities()
        .iter()
        .filter_map(|p| match &p.event {
            Event::ToolCallUpsert(tool)
                if matches!(
                    tool.status,
                    ToolStatus::Pending | ToolStatus::InProgress | ToolStatus::Paused
                ) =>
            {
                Some(tool.id.clone())
            }
            _ => None,
        })
        .collect();
    for id in unfinished {
        let mut patch = ToolCallPatch::new(id);
        patch.status = Some(ToolStatus::Cancelled);
        core.apply(Canonical::ToolCall(patch), now);
    }
}
