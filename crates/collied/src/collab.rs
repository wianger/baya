//! The session primitives' work against one target (design §6): starting a
//! spawned session's first turn, sending, checking a wait, reading. Each
//! runs as its own task; the daemon owns the bookkeeping around it.

use std::path::Path;
use std::time::Duration;

use core_ports::EventStore;
use core_schema::collab::{Delivery, EventSummary, ReadOut, ReadView, Waited, Workspace};
use core_schema::event::{
    Block, BlockContent, ConfigCategory, Event, EventKey, Persisted, Role, StateField, StateKey,
    StopReason,
};
use core_schema::ids::{PromptId, Seq, SessionId, TurnId};
use core_schema::prompt::Part;
use core_schema::worker::{ConfigValue, SessionStatus, WorkerReply, WorkerRequest};
use store_sqlite::{Access, SqliteEventStore, StoreRoot};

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

/// What became of a prompt, as its session's log says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Prompted {
    Taken,
    Dropped,
}

/// A session's log, looked up by key: a check or a read takes the few
/// entities it needs (a turn's start and end, a prompt, the newest), never
/// the whole log.
pub(crate) struct Log<S>(pub S);

impl Log<SqliteEventStore> {
    /// The log of `session`, opened to read.
    ///
    /// # Errors
    /// It cannot be opened.
    pub(crate) fn open(root: &StoreRoot, session: SessionId) -> Result<Self, String> {
        SqliteEventStore::open(root, session, Access::Reader)
            .map(Self)
            .map_err(|e| e.to_string())
    }
}

/// The state field `key` of the log `store`, as last written.
///
/// # Errors
/// The log cannot be read.
pub(crate) async fn state<S: EventStore>(
    store: &S,
    key: StateKey,
) -> Result<Option<StateField>, String> {
    let found = store
        .entity(EventKey::State(key))
        .await
        .map_err(|e| e.to_string())?;
    Ok(found.and_then(|p| match p.event {
        Event::StateUpdate(field) => Some(field),
        _ => None,
    }))
}

impl<S: EventStore> Log<S> {
    async fn get(&self, key: EventKey) -> Result<Option<Persisted>, String> {
        self.0.entity(key).await.map_err(|e| e.to_string())
    }

    /// How `turn` ended, if it has.
    pub(crate) async fn ended(&self, turn: TurnId) -> Result<Option<Waited>, String> {
        Ok(self
            .get(EventKey::TurnEnded(turn))
            .await?
            .and_then(|p| match p.event {
                Event::TurnEnded { stop, .. } => Some(Waited::Ended { turn, stop }),
                _ => None,
            }))
    }

    /// The last turn that ended, and why: the latest turn, or the one
    /// before it while that one runs (a turn starts once the one before
    /// it has ended, and a restart ends one left running).
    pub(crate) async fn last_ended(&self) -> Result<Option<(TurnId, Option<StopReason>)>, String> {
        let Some(meta) = self.0.meta().await.map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        for turn in [meta.turn.0, meta.turn.0.saturating_sub(1)] {
            if turn == 0 {
                break;
            }
            if let Some(Waited::Ended { turn, stop }) = self.ended(TurnId(turn)).await? {
                return Ok(Some((turn, stop)));
            }
        }
        Ok(None)
    }

    /// What the log says of prompt `id`: taken (queued for a turn), dropped
    /// by an abort, or nothing (`None`).
    pub(crate) async fn prompt(&self, id: PromptId) -> Result<Option<Prompted>, String> {
        Ok(
            match self.get(EventKey::Prompt(id)).await?.map(|p| p.event) {
                Some(Event::PromptQueued(_)) => Some(Prompted::Taken),
                Some(Event::PromptDropped(_)) => Some(Prompted::Dropped),
                _ => None,
            },
        )
    }

    /// Whether prompt `id` is done with: dropped, or the turn it started
    /// in has ended. A queued prompt names the turn it expects; once that
    /// turn starts without it, it names the next, so a prompt naming a
    /// turn that started ran in it.
    pub(crate) async fn prompt_over(&self, id: PromptId) -> Result<Option<Waited>, String> {
        let turn = match self.get(EventKey::Prompt(id)).await?.map(|p| p.event) {
            Some(Event::PromptDropped(_)) => return Ok(Some(Waited::Dropped)),
            Some(Event::PromptQueued(q)) => q.turn_target,
            _ => return Ok(None),
        };
        if self.get(EventKey::TurnStarted(turn)).await?.is_none() {
            return Ok(None);
        }
        self.ended(turn).await
    }

    /// The agent's last message in the last ended turn: the last agent
    /// message that first appeared between that turn's start and its end.
    pub(crate) async fn final_reply(&self) -> Result<Option<String>, String> {
        let Some((turn, _)) = self.last_ended().await? else {
            return Ok(None);
        };
        let seq_of = async |key| Ok::<_, String>(self.get(key).await?.map(|p| p.created_seq));
        let (Some(started), Some(ended)) = (
            seq_of(EventKey::TurnStarted(turn)).await?,
            seq_of(EventKey::TurnEnded(turn)).await?,
        ) else {
            return Ok(None);
        };
        let brought = self
            .0
            .created_in(Seq(started.0 + 1), Seq(ended.0.saturating_sub(1)))
            .await
            .map_err(|e| e.to_string())?;
        Ok(brought.iter().rev().find_map(|p| match &p.event {
            Event::MessageUpsert(m) if m.role == Role::Agent => Some(message_text(&m.blocks)),
            _ => None,
        }))
    }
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
    let log = match Log::open(root, target) {
        Ok(log) => log,
        Err(e) => return Checked::Unreadable(format!("its log cannot be read: {e}")),
    };
    let over = match until {
        Until::Turn(turn) => log.ended(turn).await,
        Until::Prompt(id) => log.prompt_over(id).await,
        Until::Idle => match &status {
            Some(status) if status.running.is_none() && status.queued == 0 => {
                log.last_ended().await.map(|last| {
                    let (turn, stop) = last.unwrap_or((TurnId(0), None));
                    Some(Waited::Ended { turn, stop })
                })
            }
            _ => Ok(None),
        },
    };
    match over {
        Ok(Some(over)) => return Checked::Over(over),
        Ok(None) => {}
        Err(e) => return Checked::Unreadable(format!("its log cannot be read: {e}")),
    }
    if dead {
        Checked::Over(Waited::Lost)
    } else {
        Checked::Pending
    }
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
        ReadView::FinalReply => Ok(ReadOut::FinalReply(
            Log::open(root, target)?.final_reply().await?,
        )),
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
            let mut log = Log::open(root, target)?
                .0
                .latest(last)
                .await
                .map_err(|e| e.to_string())?;
            log.reverse();
            Ok(ReadOut::Events(
                log.iter()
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

    /// The log of these events, written as a worker writes them: each
    /// entity's last version, the latest turn in the meta.
    async fn log_of(events: &[Persisted]) -> Log<testkit::MemEventStore> {
        let store = testkit::MemEventStore::new(testkit::contract::origin(SessionId([1; 16])));
        let mut last = std::collections::BTreeMap::<EventKey, Persisted>::new();
        for p in events {
            let mut p = p.clone();
            if let Some(before) = last.get(&p.event.key()) {
                p.created_seq = before.created_seq;
            }
            last.insert(p.event.key(), p);
        }
        let turn = events
            .iter()
            .filter_map(|p| match p.event {
                Event::TurnStarted { turn, .. } => Some(turn),
                _ => None,
            })
            .max()
            .unwrap_or(TurnId(0));
        let next = events.iter().map(|p| p.updated_seq.0).max().unwrap_or(0) + 1;
        store
            .write(
                last.into_values().collect(),
                core_ports::SessionMeta {
                    fence_epoch: core_schema::ids::FenceEpoch(0),
                    acp_version: 0,
                    agent_session: None,
                    next_seq: Seq(next),
                    turn,
                    updated_at: UnixMillis(0),
                },
            )
            .await
            .unwrap();
        Log(store)
    }

    /// A queued prompt is waited for by its ID: the turn it named is a
    /// guess the worker moves on while turns start without it, and an
    /// abort that drops it ends the wait.
    #[tokio::test]
    async fn a_queued_prompt_is_followed_to_the_turn_it_runs_in() {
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
        assert_eq!(
            log_of(&log).await.prompt_over(id).await.unwrap(),
            None,
            "turn 2 is not its turn"
        );
        log.extend([queued(5, 3), ended(6, 2)]);
        assert_eq!(
            log_of(&log).await.prompt_over(id).await.unwrap(),
            None,
            "turn 2 ended without it"
        );
        log.extend([started(7, 3), queued(8, 3)]);
        assert_eq!(
            log_of(&log).await.prompt_over(id).await.unwrap(),
            None,
            "its turn runs"
        );
        log.push(ended(9, 3));
        assert_eq!(
            log_of(&log).await.prompt_over(id).await.unwrap(),
            Some(Waited::Ended {
                turn: TurnId(3),
                stop: None
            })
        );
        let dropped = vec![started(1, 1), queued(2, 2), at(3, Event::PromptDropped(id))];
        assert_eq!(
            log_of(&dropped).await.prompt_over(id).await.unwrap(),
            Some(Waited::Dropped)
        );
        assert_eq!(
            log_of(&[started(1, 1)])
                .await
                .prompt_over(id)
                .await
                .unwrap(),
            None,
            "not yet heard of"
        );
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

    #[tokio::test]
    async fn the_final_reply_is_the_last_agent_message_of_the_last_ended_turn() {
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
        let reply = log_of(&log).await.final_reply().await.unwrap();
        assert_eq!(reply.as_deref(), Some("the answer"));
        assert_eq!(log_of(&log[..2]).await.final_reply().await.unwrap(), None);
    }
}
