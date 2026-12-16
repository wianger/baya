//! The session primitives' work against one target (design §6): starting a
//! spawned session's first turn, sending, checking a wait, reading. Each
//! runs as its own task; the daemon owns the bookkeeping around it.

use std::path::Path;
use std::time::Duration;

use core_schema::collab::{Delivery, EventSummary, ReadOut, ReadView, Waited, Workspace};
use core_schema::event::{Block, BlockContent, ConfigCategory, Event, Persisted, Role, StopReason};
use core_schema::ids::{PromptId, SessionId, TurnId};
use core_schema::prompt::Part;
use core_schema::worker::{ConfigValue, SessionStatus, WorkerReply, WorkerRequest};
use store_sqlite::{Access, SqliteEventStore, StoreRoot, read_all};

use crate::link::{CallError, Link};

/// How long a spawned agent may take to become ready.
pub const READY_TIMEOUT: Duration = Duration::from_secs(60);

/// What a session's turn waits for, resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Until {
    Turn(TurnId),
    /// The turn the prompt runs in has ended, or the prompt was dropped.
    Prompt(PromptId),
    Idle,
}

pub(crate) fn text(prompt: &str) -> Vec<Part> {
    core_schema::prompt::text(prompt)
}

/// # Errors
/// The worker is gone or refused.
pub async fn status(link: &Link) -> Result<SessionStatus, String> {
    match link.call(WorkerRequest::Status).await {
        Ok(WorkerReply::Status(status)) => Ok(status),
        Ok(other) => Err(format!("unexpected reply {other:?}")),
        Err(e) => Err(e.to_string()),
    }
}

/// The mode a spawned session starts in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Asked for: an agent without modes is an error.
    Required(String),
    /// The configured read-only mode of a snapshot: passed on only to an
    /// agent with modes.
    Hint(String),
}

/// A new session's first turn: once its agent is ready, its mode, then the
/// prompt, if there is one; the turn it started or was queued for.
///
/// # Errors
/// The agent never became ready, has no modes for a required one, refused
/// the mode, or the prompt failed.
pub async fn start(
    link: &Link,
    mode: Option<Mode>,
    prompt: Vec<Part>,
    id: PromptId,
) -> Result<Option<TurnId>, String> {
    let ready = async {
        loop {
            let status = status(link).await?;
            if status.ready {
                return Ok::<_, String>(status);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let status = tokio::time::timeout(READY_TIMEOUT, ready)
        .await
        .map_err(|_| {
            format!(
                "the agent was not ready within {} s",
                READY_TIMEOUT.as_secs()
            )
        })??;
    let option = status
        .options
        .iter()
        .find(|o| o.category == Some(ConfigCategory::Mode));
    let wanted = match (mode, option) {
        (Some(Mode::Required(mode)), None) => {
            return Err(format!("the agent has no modes to set {mode}"));
        }
        (Some(Mode::Required(mode) | Mode::Hint(mode)), Some(option)) => Some((option, mode)),
        (Some(Mode::Hint(_)) | None, _) => None,
    };
    if let Some((option, mode)) = wanted {
        link.call(WorkerRequest::SetConfig {
            id: option.id.clone(),
            value: ConfigValue::Choice(mode.clone()),
        })
        .await
        .map_err(|e| format!("cannot set mode {mode}: {e}"))?;
    }
    if prompt.is_empty() {
        return Ok(None);
    }
    match send(link, prompt, false, id).await? {
        Delivery::Started(turn) | Delivery::Queued(turn) => Ok(Some(turn)),
        other => Err(format!("unexpected delivery {other:?}")),
    }
}

/// Delivers a prompt: a steer when `steering` and a turn runs.
///
/// # Errors
/// The worker is gone or refused.
pub async fn send(
    link: &Link,
    prompt: Vec<Part>,
    steering: bool,
    id: PromptId,
) -> Result<Delivery, String> {
    let running = if steering {
        status(link).await?.running
    } else {
        None
    };
    let request = match running {
        Some(turn) => WorkerRequest::Steer {
            turn,
            content: prompt.clone(),
        },
        None => WorkerRequest::Prompt {
            id,
            content: prompt.clone(),
        },
    };
    match link.call(request).await {
        Ok(WorkerReply::PromptAccepted { turn }) => Ok(Delivery::Started(turn)),
        Ok(WorkerReply::PromptQueued { turn_target }) => Ok(Delivery::Queued(turn_target)),
        Ok(WorkerReply::SteerAccepted { turn }) => Ok(Delivery::Steered(turn)),
        Ok(WorkerReply::SteerQueued { turn_target }) => Ok(Delivery::SteerQueued(turn_target)),
        Ok(other) => Err(format!("unexpected reply {other:?}")),
        // The turn ended between the status and the steer: a prompt then.
        Err(CallError::Worker(core_schema::worker::WorkerError::NotRunning)) => {
            Box::pin(send(link, prompt, false, id)).await
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Stops the running turn and drops the queue.
///
/// # Errors
/// The worker is gone or refused.
pub async fn abort(link: &Link) -> Result<(), String> {
    link.call(WorkerRequest::Abort)
        .await
        .map(drop)
        .map_err(|e| e.to_string())
}

/// The session's log, read whole.
async fn events(root: &StoreRoot, session: SessionId) -> Result<Vec<Persisted>, String> {
    let store = SqliteEventStore::open(root, session, Access::Reader).map_err(|e| e.to_string())?;
    read_all(&store).await.map_err(|e| e.to_string())
}

/// How `turn` ended, if it has.
fn ended(events: &[Persisted], turn: TurnId) -> Option<Waited> {
    events.iter().find_map(|p| match &p.event {
        Event::TurnEnded { turn: t, stop, .. } if *t == turn => Some(Waited::Ended {
            turn,
            stop: stop.clone(),
        }),
        _ => None,
    })
}

pub(crate) fn last_ended(events: &[Persisted]) -> Option<(TurnId, Option<StopReason>)> {
    events
        .iter()
        .filter_map(|p| match &p.event {
            Event::TurnEnded { turn, stop, .. } => Some((*turn, stop.clone())),
            _ => None,
        })
        .max_by_key(|(turn, _)| *turn)
}

/// Where a wait stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checked {
    Over(Waited),
    /// Not yet: what ends it will be heard of.
    Pending,
    /// The target's state could not be read: why.
    Unreadable(String),
}

/// Whether a wait is over, and how. `link` is `None` when the target's
/// worker is not connected: its log alone decides, and a turn that has not
/// ended there never will unless the worker comes back.
pub async fn check(
    root: &StoreRoot,
    target: SessionId,
    link: Option<&Link>,
    until: Until,
    wake_on_blocked: bool,
    dead: bool,
) -> Checked {
    let status = match link {
        Some(link) => match status(link).await {
            Ok(status) => Some(status),
            Err(e) => return Checked::Unreadable(format!("its worker did not answer: {e}")),
        },
        None => None,
    };
    if wake_on_blocked
        && let Some((request_id, title)) = status.as_ref().and_then(|s| s.approvals.first())
    {
        return Checked::Over(Waited::Blocked {
            request_id: *request_id,
            title: title.clone(),
        });
    }
    let log = match events(root, target).await {
        Ok(log) => log,
        Err(e) => return Checked::Unreadable(format!("its log cannot be read: {e}")),
    };
    match until {
        Until::Turn(turn) => {
            if let Some(ended) = ended(&log, turn) {
                return Checked::Over(ended);
            }
        }
        Until::Prompt(id) => {
            if let Some(over) = prompt_over(&log, id) {
                return Checked::Over(over);
            }
        }
        Until::Idle => {
            if let Some(status) = &status
                && status.running.is_none()
                && status.queued == 0
            {
                let (turn, stop) = last_ended(&log).unwrap_or((TurnId(0), None));
                return Checked::Over(Waited::Ended { turn, stop });
            }
        }
    }
    if dead {
        Checked::Over(Waited::Lost)
    } else {
        Checked::Pending
    }
}

/// Whether prompt `id` is done with: dropped, or the turn it started in
/// has ended. A queued prompt names the turn it expects; once that turn
/// starts without it, it names the next, so a prompt naming a turn that
/// started ran in it.
fn prompt_over(log: &[Persisted], id: PromptId) -> Option<Waited> {
    let turn = log.iter().rev().find_map(|p| match &p.event {
        Event::PromptDropped(dropped) if *dropped == id => Some(None),
        Event::PromptQueued(q) if q.id == id => Some(Some(q.turn_target)),
        _ => None,
    })?;
    let Some(turn) = turn else {
        return Some(Waited::Dropped);
    };
    let started = log
        .iter()
        .any(|p| matches!(p.event, Event::TurnStarted { turn: t, .. } if t == turn));
    if started { ended(log, turn) } else { None }
}

/// The text of a message's text blocks.
fn message_text(blocks: &[Block]) -> String {
    blocks
        .iter()
        .filter_map(|b| match &b.content {
            BlockContent::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The agent's last message in the last ended turn: the last agent message
/// that first appeared between that turn's start and its end.
pub(crate) fn final_reply(log: &[Persisted]) -> Option<String> {
    let (turn, _) = last_ended(log)?;
    let seq_of = |wanted: &dyn Fn(&Event) -> bool| {
        log.iter().find(|p| wanted(&p.event)).map(|p| p.created_seq)
    };
    let started = seq_of(&|e| matches!(e, Event::TurnStarted { turn: t, .. } if *t == turn))?;
    let ended = seq_of(&|e| matches!(e, Event::TurnEnded { turn: t, .. } if *t == turn))?;
    log.iter()
        .filter(|p| p.created_seq > started && p.created_seq < ended)
        .filter_map(|p| match &p.event {
            Event::MessageUpsert(m) if m.role == Role::Agent => Some((p.created_seq, &m.blocks)),
            _ => None,
        })
        .max_by_key(|(seq, _)| *seq)
        .map(|(_, blocks)| message_text(blocks))
}

fn clip(text: &str) -> String {
    const MAX: usize = 200;
    let line = text.replace('\n', " ");
    match line.char_indices().nth(MAX) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line,
    }
}

/// One line about an event.
fn summary(event: &Event) -> String {
    match event {
        Event::MessageUpsert(m) => {
            let who = match &m.role {
                Role::User => "user",
                Role::Agent => "agent",
                Role::Session { .. } => "session",
            };
            format!("{who}: {}", clip(&message_text(&m.blocks)))
        }
        Event::ToolCallUpsert(t) => format!("tool {} ({:?})", clip(&t.title), t.status),
        Event::PlanUpsert(_) => "plan".to_owned(),
        Event::TerminalUpsert(_) => "terminal".to_owned(),
        Event::CompactionUpsert(_) => "context compacted".to_owned(),
        Event::StateUpdate(field) => format!("state {:?}", field.key()),
        Event::TurnStarted { turn, .. } => format!("turn {} started", turn.0),
        Event::TurnEnded { turn, stop, .. } => format!("turn {} ended ({stop:?})", turn.0),
        Event::PromptQueued(p) => format!(
            "prompt for turn {}: {}",
            p.turn_target.0,
            clip(&message_text(&p.content))
        ),
        Event::PromptDropped(_) => "prompt dropped".to_owned(),
        Event::ApprovalRequested(a) => format!("approval asked: {}", clip(&a.context.title)),
        Event::ApprovalResolved(a) => format!("approval answered: {:?}", a.decision),
        Event::SubagentUpdate(_) => "subagent".to_owned(),
        Event::Notice(n) => format!("notice: {}", clip(&n.title)),
        Event::BlobRef(b) => format!("blob {} ({} bytes)", b.mime, b.size),
    }
}

/// A session's reply, diff or latest events.
///
/// # Errors
/// The log or the workspace cannot be read.
pub async fn read(
    root: &StoreRoot,
    target: SessionId,
    workspace: &Workspace,
    view: ReadView,
) -> Result<ReadOut, String> {
    match view {
        ReadView::FinalReply => Ok(ReadOut::FinalReply(final_reply(
            &events(root, target).await?,
        ))),
        ReadView::Diff => {
            let base = workspace
                .base
                .clone()
                .ok_or("the session does not work in a repository")?;
            let path = workspace.path.clone();
            let diff = tokio::task::spawn_blocking(move || {
                vcs::diff(Path::new(&path), &base, core_schema::collab::PATCH_BYTES)
            })
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
            Ok(ReadOut::Diff(diff))
        }
        ReadView::Events { last } => {
            let mut log = events(root, target).await?;
            log.sort_by_key(|p| p.updated_seq);
            let skip = log.len().saturating_sub(last as usize);
            Ok(ReadOut::Events(
                log[skip..]
                    .iter()
                    .map(|p| EventSummary {
                        seq: p.updated_seq,
                        line: summary(&p.event),
                    })
                    .collect(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_schema::event::MessageUpsert;
    use core_schema::ids::{MessageId, Seq, UnixMillis};

    /// A log that cannot be read says so: neither over nor waiting on,
    /// even for a target that is gone.
    #[tokio::test]
    async fn an_unreadable_log_is_not_a_pending_wait() {
        let dir = tempfile::tempdir().unwrap();
        let root = StoreRoot::new(dir.path());
        let checked = check(
            &root,
            SessionId([5; 16]),
            None,
            Until::Turn(TurnId(1)),
            false,
            true,
        )
        .await;
        assert!(matches!(checked, Checked::Unreadable(_)), "{checked:?}");
    }

    fn at(seq: u64, event: Event) -> Persisted {
        Persisted {
            created_seq: Seq(seq),
            updated_seq: Seq(seq),
            event,
        }
    }

    /// A queued prompt is waited for by its ID: the turn it named is a
    /// guess the worker moves on while turns start without it, and an
    /// abort that drops it ends the wait.
    #[test]
    fn a_queued_prompt_is_followed_to_the_turn_it_runs_in() {
        let id = PromptId([3; 16]);
        let queued = |seq, turn| {
            at(
                seq,
                Event::PromptQueued(core_schema::event::PromptQueued {
                    id,
                    turn_target: TurnId(turn),
                    content: Vec::new(),
                }),
            )
        };
        let started = |seq, turn| {
            at(
                seq,
                Event::TurnStarted {
                    turn: TurnId(turn),
                    at: UnixMillis(0),
                },
            )
        };
        let ended = |seq, turn| {
            at(
                seq,
                Event::TurnEnded {
                    turn: TurnId(turn),
                    stop: None,
                    at: UnixMillis(0),
                    elapsed_ms: None,
                },
            )
        };
        // Queued for turn 2, which the agent began on its own: moved to 3.
        let mut log = vec![started(1, 1), queued(2, 2), ended(3, 1), started(4, 2)];
        assert_eq!(prompt_over(&log, id), None, "turn 2 is not its turn");
        log.extend([queued(5, 3), ended(6, 2)]);
        assert_eq!(prompt_over(&log, id), None, "turn 2 ended without it");
        log.extend([started(7, 3), queued(8, 3)]);
        assert_eq!(prompt_over(&log, id), None, "its turn runs");
        log.push(ended(9, 3));
        assert_eq!(
            prompt_over(&log, id),
            Some(Waited::Ended {
                turn: TurnId(3),
                stop: None
            })
        );
        let dropped = vec![started(1, 1), queued(2, 2), at(3, Event::PromptDropped(id))];
        assert_eq!(prompt_over(&dropped, id), Some(Waited::Dropped));
        assert_eq!(prompt_over(&[started(1, 1)], id), None, "not yet heard of");
    }

    fn message(id: &str, role: Role, text: &str) -> Event {
        Event::MessageUpsert(MessageUpsert {
            id: MessageId(id.to_owned()),
            role,
            blocks: vec![
                Block {
                    id: core_schema::ids::BlockId(0),
                    content: BlockContent::Thinking("hmm".to_owned()),
                },
                Block {
                    id: core_schema::ids::BlockId(1),
                    content: BlockContent::Text(text.to_owned()),
                },
            ],
        })
    }

    #[test]
    fn the_final_reply_is_the_last_agent_message_of_the_last_ended_turn() {
        let log = vec![
            at(
                1,
                Event::TurnStarted {
                    turn: TurnId(1),
                    at: UnixMillis(0),
                },
            ),
            at(2, message("a", Role::Agent, "first turn")),
            at(
                3,
                Event::TurnEnded {
                    turn: TurnId(1),
                    stop: None,
                    at: UnixMillis(0),
                    elapsed_ms: None,
                },
            ),
            at(
                4,
                Event::TurnStarted {
                    turn: TurnId(2),
                    at: UnixMillis(0),
                },
            ),
            at(5, message("b", Role::Agent, "draft")),
            at(6, message("c", Role::User, "not the agent")),
            at(7, message("d", Role::Agent, "the answer")),
            at(
                8,
                Event::TurnEnded {
                    turn: TurnId(2),
                    stop: Some(StopReason::EndTurn),
                    at: UnixMillis(0),
                    elapsed_ms: None,
                },
            ),
            // Turn 3 runs and has not ended.
            at(
                9,
                Event::TurnStarted {
                    turn: TurnId(3),
                    at: UnixMillis(0),
                },
            ),
            at(10, message("e", Role::Agent, "still going")),
        ];
        assert_eq!(final_reply(&log).as_deref(), Some("the answer"));
        assert_eq!(final_reply(&log[..2]), None);
    }
}
