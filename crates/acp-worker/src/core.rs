//! The session's control state (design §6): turns, the prompt queue,
//! steering, the approval fence. Pure: the runtime feeds it requests and
//! agent patches, and carries out the [`Effects`] it returns.
//!
//! Turns are the worker's. A turn starts when a prompt is delivered (or
//! the agent starts work on its own) and ends when the agent goes idle
//! after having been active, which in ACP v2 is the agent's
//! `state_update` and in v1 the adapter's rendering of `session/prompt`
//! returning. Every prompt is recorded as a [`PromptQueued`] for the turn
//! it is delivered in, so a retried prompt is recognized and a queue
//! survives a restart.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use core_ports::{Rng, SessionMeta};
use core_schema::event::{
    Activity, AgentInfo, ApprovalContext, ApprovalOption, ApprovalRequested, ApprovalResolved,
    Block, Closed, Decision, Event, EventKey, Notice, NoticeSource, Persisted, PromptQueued,
    PromptSupport, Severity, StateField, StateKey, StopReason, Unopened,
};
use core_schema::ids::{
    DeviceId, FenceEpoch, MessageId, NoticeId, PromptId, RequestId, Seq, ToolCallId, TurnId,
    UnixMillis,
};
use core_schema::live::LiveBody;
use core_schema::worker::{SessionStatus, WorkerError, WorkerReply};

use crate::fold::{Changed, Entities, Folded};
use crate::patch::{AgentApproval, ApprovalPatch, Canonical};

/// How long a device has to answer an approval (the push TTL, design §6).
pub const APPROVAL_TTL: Duration = Duration::from_mins(10);

/// How the agent takes input while a turn runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Steering {
    /// ACP v2: input sent while running joins the running turn.
    Native,
    /// ACP v1: input waits for the next turn, which the policy may bring
    /// forward by cancelling the running one.
    Emulated(SteerPolicy),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SteerPolicy {
    /// Steering input waits for the running turn to end.
    Queue,
    /// Steering input cancels the running turn and starts the next with it.
    CancelAndMerge,
}

/// What the adapter must tell the agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentCommand {
    /// Starts `turn` with these prompts, in order.
    Prompt {
        turn: TurnId,
        prompts: Vec<(PromptId, Vec<Block>)>,
    },
    /// Adds to the running turn (native steering only).
    Steer {
        turn: TurnId,
        content: Vec<Block>,
    },
    Cancel {
        turn: TurnId,
    },
    Resolve {
        handle: AgentApproval,
        decision: Decision,
    },
}

/// Everything a call produced, in order.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Effects {
    /// Entities to persist and send to subscribers, as they are when
    /// that is done: see [`Core::entities`].
    pub changed: Vec<Changed>,
    /// To send to subscribers only.
    pub live: Vec<LiveBody>,
    pub agent: Vec<AgentCommand>,
    /// What the agent did wrong but the worker put right, for its log.
    pub warnings: Vec<String>,
}

impl Effects {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty()
            && self.live.is_empty()
            && self.agent.is_empty()
            && self.warnings.is_empty()
    }
}

/// The time, as the core is told it: the wall clock, for what is written,
/// and the monotonic clock, for how long things take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Now {
    pub wall: UnixMillis,
    pub mono: Duration,
}

#[derive(Debug)]
struct Running {
    turn: TurnId,
    /// When it began by the monotonic clock; `None` for a turn this worker
    /// did not start, left running by the one before.
    began: Option<Duration>,
    /// The agent reported work since the turn started: only then does an
    /// idle report end it.
    active: bool,
    cancelling: bool,
    /// What was written before it began: a message or a tool call from
    /// then is another turn's.
    from: Seq,
    /// IDs the agent reused from an earlier turn, as this turn has them:
    /// gone with it, so nothing after it follows them.
    reused: Reused,
}

/// IDs an agent reused from an earlier turn, as a turn has them: the
/// agent's ID to the one written.
#[derive(Debug, Default)]
struct Reused {
    messages: BTreeMap<MessageId, MessageId>,
    tools: BTreeMap<ToolCallId, ToolCallId>,
}

#[derive(Clone, Copy, Debug)]
struct Pending {
    handle: AgentApproval,
    fence: FenceEpoch,
}

pub struct Core {
    entities: Entities,
    fence: FenceEpoch,
    /// The last turn started.
    turn: TurnId,
    acp_version: u16,
    /// The latest time stored in the log's meta: a later write never
    /// goes below it, whatever the host's clock did meanwhile (meta only
    /// goes forward; events keep their own times).
    meta_floor: std::sync::atomic::AtomicU64,
    agent_session: Option<String>,
    steering: Steering,
    ready: bool,
    running: Option<Running>,
    /// Prompts waiting for the next turn, in arrival order.
    queue: Vec<PromptId>,
    approvals: BTreeMap<RequestId, Pending>,
    handles: BTreeMap<AgentApproval, RequestId>,
    next_notice: u64,
    gaps: u64,
    rng: Arc<dyn Rng>,
    effects: Effects,
}

impl std::fmt::Debug for Core {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Core")
            .field("fence", &self.fence)
            .field("turn", &self.turn)
            .field("running", &self.running)
            .field("queue", &self.queue)
            .finish_non_exhaustive()
    }
}

impl Core {
    /// Takes over a session from its log, as the worker does each time it
    /// starts: the fence moves, so every decision made against the previous
    /// worker is stale; a turn the previous worker left running ended with
    /// it; queued prompts wait for the agent.
    #[must_use]
    pub fn start(
        log: Vec<Persisted>,
        meta: Option<SessionMeta>,
        steering: Steering,
        rng: Arc<dyn Rng>,
        now: Now,
    ) -> Self {
        let meta = meta.unwrap_or(SessionMeta {
            fence_epoch: FenceEpoch(0),
            acp_version: 0,
            agent_session: None,
            next_seq: Seq(1),
            turn: TurnId(0),
            updated_at: UnixMillis(0),
        });
        let entities = Entities::load(log, meta.next_seq);
        let mut started = None;
        let mut ended = None;
        let mut notices = 0;
        let mut requests = Vec::new();
        let mut queued = Vec::new();
        for persisted in entities.iter() {
            match &persisted.event {
                Event::TurnStarted { turn, .. } => started = started.max(Some(*turn)),
                Event::TurnEnded { turn, .. } => ended = ended.max(Some(*turn)),
                Event::Notice(n) => notices = notices.max(n.id.0 + 1),
                Event::ApprovalRequested(r) => requests.push((r.request_id, r.fence_epoch)),
                Event::PromptQueued(p) => queued.push((persisted.created_seq, p.id, p.turn_target)),
                _ => {}
            }
        }
        let mut core = Self {
            meta_floor: std::sync::atomic::AtomicU64::new(meta.updated_at.0),
            entities,
            fence: meta.fence_epoch,
            turn: meta.turn.max(started.unwrap_or(TurnId(0))),
            acp_version: meta.acp_version,
            agent_session: meta.agent_session,
            steering,
            ready: false,
            running: None,
            queue: Vec::new(),
            approvals: BTreeMap::new(),
            handles: BTreeMap::new(),
            next_notice: notices,
            gaps: 0,
            rng,
            effects: Effects::default(),
        };
        core.bump_fence();
        if let Some(turn) = started.filter(|s| ended.is_none_or(|e| *s > e)) {
            core.running = Some(Running {
                turn,
                began: None,
                active: true,
                cancelling: false,
                from: core.entities.next_seq(),
                reused: Reused::default(),
            });
            core.end_turn(
                Some(StopReason::Error(Some(
                    "the worker stopped during the turn".to_owned(),
                ))),
                now,
            );
            core.state(StateField::Activity(Activity::Idle { stop: None }));
        }
        // Questions the previous worker asked can no longer be answered.
        for (request_id, fence) in requests {
            if core
                .entities
                .get(&EventKey::ApprovalResolution(request_id))
                .is_none()
            {
                core.write(Event::ApprovalResolved(ApprovalResolved {
                    request_id,
                    fence_epoch: fence,
                    by_device: None,
                    decision: Decision::Cancelled,
                }));
            }
        }
        // In the order they were queued.
        queued.sort_by_key(|(created, ..)| *created);
        core.queue = queued
            .into_iter()
            .filter(|(_, _, target)| *target > core.turn)
            .map(|(_, id, _)| id)
            .collect();
        core
    }

    /// What the runtime must store next to the events.
    #[must_use]
    pub fn meta(&self, now: UnixMillis) -> SessionMeta {
        SessionMeta {
            fence_epoch: self.fence,
            acp_version: self.acp_version,
            agent_session: self.agent_session.clone(),
            next_seq: self.entities.next_seq(),
            turn: self.turn,
            updated_at: UnixMillis(
                self.meta_floor
                    .fetch_max(now.0, std::sync::atomic::Ordering::Relaxed)
                    .max(now.0),
            ),
        }
    }

    #[must_use]
    pub fn entities(&self) -> &Entities {
        &self.entities
    }

    #[must_use]
    pub fn agent_session(&self) -> Option<&str> {
        self.agent_session.as_deref()
    }

    /// How many agent messages had no mapping so far.
    #[must_use]
    pub fn gaps(&self) -> u64 {
        self.gaps
    }

    #[must_use]
    pub fn running_turn(&self) -> Option<TurnId> {
        self.running.as_ref().map(|r| r.turn)
    }

    #[must_use]
    pub fn fence(&self) -> FenceEpoch {
        self.fence
    }

    pub fn take_effects(&mut self) -> Effects {
        std::mem::take(&mut self.effects)
    }

    // ------------------------------------------------------------ agent

    /// The agent is connected and has the session open.
    pub fn agent_ready(
        &mut self,
        info: AgentInfo,
        agent_session: String,
        steering: Steering,
        now: Now,
    ) {
        self.acp_version = info.protocol;
        self.agent_session = Some(agent_session);
        self.steering = steering;
        self.state(StateField::Agent(info));
        // It opened: whatever kept it from opening before is past.
        let key = EventKey::State(StateKey::Unopened);
        if let Some(Event::StateUpdate(StateField::Unopened(Some(_)))) =
            self.entities.current(&key).map(|p| &p.event)
        {
            self.state(StateField::Unopened(None));
        }
        self.ready = true;
        self.start_queued(now);
    }

    /// The agent would not reopen the bound session, and the worker stops:
    /// the log says why, and the queued prompts wait for a resume.
    pub fn agent_unopened(&mut self, unopened: Unopened, now: Now) {
        self.ready = false;
        let title = if unopened.gone {
            "The agent's session cannot be reopened: start a new session to go on"
        } else {
            "The agent would not reopen its session: resume once it can"
        };
        self.apply(
            Canonical::Notice {
                severity: Severity::Error,
                title: title.to_owned(),
                description: Some(unopened.why.clone()),
            },
            now,
        );
        self.state(StateField::Unopened(Some(unopened)));
    }

    /// The session's work landed or its worktree was discarded, and no
    /// worker runs it again: the prompts waiting are dropped, as they can
    /// never run, and the log says how it ended.
    pub fn close(&mut self, closed: Closed, now: Now) {
        self.ready = false;
        for id in std::mem::take(&mut self.queue) {
            self.write(Event::PromptDropped(id));
        }
        let title = match &closed {
            Closed::Landed { into, .. } => format!("The session's work landed in {into}"),
            Closed::Discarded { .. } => "The session's worktree was discarded".to_owned(),
        };
        let description = match &closed {
            Closed::Landed { commit, .. } => Some(format!("As commit {commit}.")),
            Closed::Discarded { kept: Some(change) } => {
                Some(format!("Its change {change} is kept in the repository."))
            }
            Closed::Discarded { kept: None } => None,
        };
        self.apply(
            Canonical::Notice {
                severity: Severity::Info,
                title,
                description,
            },
            now,
        );
        self.state(StateField::Closed(closed));
    }

    /// What the agent last said its prompts take, if it has said yet.
    #[must_use]
    pub fn prompt_support(&self) -> Option<PromptSupport> {
        match self
            .entities
            .current(&EventKey::State(StateKey::Agent))
            .map(|p| &p.event)
        {
            Some(Event::StateUpdate(StateField::Agent(info))) => Some(info.prompt),
            _ => None,
        }
    }

    /// How the session ended for good, if it did.
    #[must_use]
    pub fn closed(&self) -> Option<&Closed> {
        match self
            .entities
            .current(&EventKey::State(StateKey::Closed))
            .map(|p| &p.event)
        {
            Some(Event::StateUpdate(StateField::Closed(closed))) => Some(closed),
            _ => None,
        }
    }

    /// The worker shuts down: a running turn ends cancelled, and with it
    /// every question it asked (the agent is told), before anyone hears
    /// the worker is shutting down.
    pub fn shutting_down(&mut self, now: Now) {
        self.ready = false;
        if self.running.is_some() {
            self.end_turn(Some(StopReason::Cancelled), now);
            self.state(StateField::Activity(Activity::Idle {
                stop: Some(StopReason::Cancelled),
            }));
        }
    }

    /// The agent is gone; a running turn ends with it. A turn being
    /// cancelled ends cancelled: replacing an agent that would not stop is
    /// how its cancellation completes.
    pub fn agent_lost(&mut self, why: &str, now: Now) {
        self.ready = false;
        if let Some(cancelling) = self.running.as_ref().map(|r| r.cancelling) {
            let stop = if cancelling {
                StopReason::Cancelled
            } else {
                StopReason::Error(Some(why.to_owned()))
            };
            self.end_turn(Some(stop.clone()), now);
            self.state(StateField::Activity(Activity::Idle { stop: Some(stop) }));
        }
    }

    pub fn apply(&mut self, canonical: Canonical, now: Now) {
        match canonical {
            Canonical::MessageChunk { id, role, content } => {
                let id = self.message_reused(id, true);
                let folded = self.entities.message_chunk(id, role, content);
                self.folded(folded);
            }
            Canonical::MessageContent { id, role, blocks } => {
                let id = self.message_reused(id, false);
                let folded = self.entities.message_content(id, role, blocks);
                self.folded(folded);
            }
            Canonical::ToolCall(mut patch) => {
                patch.id = self.tool_reused(patch.id, patch.announced);
                let p = self.entities.tool_call_patch(patch);
                self.changed(p);
            }
            Canonical::ToolContentChunk { id, content } => {
                let id = self.tool_reused(id, false);
                let p = self.entities.tool_content_chunk(id, content);
                self.changed(p);
            }
            Canonical::Plan { id, body } => {
                let p = self
                    .entities
                    .plan(core_schema::event::PlanUpsert { id, body });
                self.changed(p);
            }
            Canonical::Terminal(patch) => {
                let p = self.entities.terminal_patch(patch);
                self.changed(p);
            }
            Canonical::TerminalOutput { id, data } => {
                let p = self.entities.terminal_output(id, &data);
                self.changed(p);
            }
            Canonical::Compaction(patch) => {
                let p = self.entities.compaction_patch(patch);
                self.changed(p);
            }
            Canonical::CompactionChunk { id, content } => {
                let p = self.entities.compaction_chunk(id, content);
                self.changed(p);
            }
            Canonical::Subagent(patch) => {
                let p = self.entities.subagent_patch(patch);
                self.changed(p);
            }
            Canonical::State(field) => self.state(field),
            Canonical::Activity(activity) => self.activity(activity, now),
            Canonical::Approval(approval) => self.approval(approval, now),
            Canonical::ApprovalWithdrawn(handle) => {
                if let Some(request_id) = self.handles.remove(&handle)
                    && let Some(pending) = self.approvals.remove(&request_id)
                {
                    self.write(Event::ApprovalResolved(ApprovalResolved {
                        request_id,
                        fence_epoch: pending.fence,
                        by_device: None,
                        decision: Decision::Cancelled,
                    }));
                }
            }
            Canonical::TurnFailed { message, turn } => {
                if self.running.as_ref().is_some_and(|r| r.turn == turn) {
                    self.end_turn(Some(StopReason::Error(Some(message))), now);
                    self.state(StateField::Activity(Activity::Idle { stop: None }));
                    self.start_queued(now);
                }
            }
            Canonical::Notice {
                severity,
                title,
                description,
            } => self.notice(severity, title, description, NoticeSource::Agent),
            Canonical::Gap { raw } => {
                self.gaps += 1;
                self.notice(
                    Severity::Warning,
                    "The agent sent something Collie cannot show".to_owned(),
                    None,
                    NoticeSource::AdapterGap { raw },
                );
            }
        }
    }

    fn activity(&mut self, activity: Activity, now: Now) {
        self.state(StateField::Activity(activity.clone()));
        match activity {
            Activity::Idle { stop } => {
                if self.running.as_ref().is_some_and(|r| r.active) {
                    self.end_turn(stop, now);
                    self.start_queued(now);
                }
            }
            Activity::Running
            | Activity::RequiresAction
            | Activity::Unknown
            | Activity::Other(_) => {
                match &mut self.running {
                    Some(running) => running.active = true,
                    // The agent started work on its own.
                    None => self.start_turn(Vec::new(), true, now),
                }
            }
        }
    }

    fn approval(&mut self, approval: ApprovalPatch, now: Now) {
        let ApprovalPatch {
            handle,
            tool,
            tool_call,
            command,
            title,
            summary,
            options,
        } = approval;
        // Every question belongs to a turn: one the agent asks while idle
        // starts one.
        if self.running.is_none() {
            self.start_turn(Vec::new(), true, now);
        }
        // The tool it is about, as this turn has it: a call announced
        // again under an earlier turn's ID is this turn's own.
        let tool = tool.map(|mut patch| {
            patch.id = self.tool_reused(patch.id, patch.announced);
            patch
        });
        let tool_call = tool_call
            .map(|id| self.tool_reused(id, false))
            .or_else(|| tool.as_ref().map(|t| t.id.clone()));
        if let Some(tool) = tool {
            let p = self.entities.tool_call_patch(tool);
            self.changed(p);
        }
        let request_id = RequestId(self.random());
        let ttl = u64::try_from(APPROVAL_TTL.as_millis()).unwrap_or(u64::MAX);
        self.write(Event::ApprovalRequested(ApprovalRequested {
            request_id,
            fence_epoch: self.fence,
            context: ApprovalContext {
                tool_call,
                command,
                title,
                summary,
                options: options
                    .into_iter()
                    .map(|o| ApprovalOption {
                        id: o.id,
                        label: o.label,
                        kind: o.kind,
                    })
                    .collect(),
                expires_at: UnixMillis(now.wall.0.saturating_add(ttl)),
            },
        }));
        self.approvals.insert(
            request_id,
            Pending {
                handle,
                fence: self.fence,
            },
        );
        self.handles.insert(handle, request_id);
    }

    // ------------------------------------------------------------ requests

    /// The answer to prompt `id` asked again, when it was asked before:
    /// as it was taken, or refused once an abort dropped it. Known before
    /// its content is looked at, so a mention gone since refuses nothing.
    #[must_use]
    pub fn known_prompt(&self, id: PromptId) -> Option<Result<WorkerReply, WorkerError>> {
        match self.entities.get(&EventKey::Prompt(id))? {
            Event::PromptQueued(known) => {
                let target = known.turn_target;
                Some(Ok(if target <= self.turn {
                    WorkerReply::PromptAccepted { turn: target }
                } else {
                    WorkerReply::PromptQueued {
                        turn_target: target,
                    }
                }))
            }
            Event::PromptDropped(_) => Some(Err(WorkerError::Refused(
                "the prompt was dropped by an abort".to_owned(),
            ))),
            _ => None,
        }
    }

    /// Starts a turn with the prompt, or queues it for the next one. The
    /// same prompt again gets the same answer and changes nothing.
    ///
    /// # Errors
    /// [`WorkerError::Refused`] for an empty prompt, or one an abort
    /// dropped.
    pub fn prompt(
        &mut self,
        id: PromptId,
        content: Vec<Block>,
        now: Now,
    ) -> Result<WorkerReply, WorkerError> {
        if let Some(known) = self.known_prompt(id) {
            return known;
        }
        if content.is_empty() {
            return Err(WorkerError::Refused("the prompt is empty".to_owned()));
        }
        let turn_target = TurnId(self.turn.0 + 1);
        self.write(Event::PromptQueued(PromptQueued {
            id,
            turn_target,
            content: content.clone(),
        }));
        if self.ready && self.running.is_none() {
            self.start_turn(vec![(id, content)], false, now);
            Ok(WorkerReply::PromptAccepted { turn: turn_target })
        } else {
            self.queue.push(id);
            Ok(WorkerReply::PromptQueued { turn_target })
        }
    }

    /// Adds input to the running `turn`.
    ///
    /// # Errors
    /// [`WorkerError::NotRunning`] unless `turn` is running;
    /// [`WorkerError::Refused`] for empty input.
    pub fn steer(&mut self, turn: TurnId, content: Vec<Block>) -> Result<WorkerReply, WorkerError> {
        let Some(cancelling) = self
            .running
            .as_ref()
            .filter(|r| r.turn == turn)
            .map(|r| r.cancelling)
        else {
            return Err(WorkerError::NotRunning);
        };
        if content.is_empty() {
            return Err(WorkerError::Refused("the input is empty".to_owned()));
        }
        match self.steering {
            Steering::Native => {
                self.effects
                    .agent
                    .push(AgentCommand::Steer { turn, content });
                Ok(WorkerReply::SteerAccepted { turn })
            }
            Steering::Emulated(policy) => {
                let id = PromptId(self.random());
                let turn_target = TurnId(self.turn.0 + 1);
                self.write(Event::PromptQueued(PromptQueued {
                    id,
                    turn_target,
                    content,
                }));
                self.queue.push(id);
                if policy == SteerPolicy::CancelAndMerge && !cancelling {
                    self.cancel_running();
                }
                Ok(WorkerReply::SteerQueued { turn_target })
            }
        }
    }

    /// Stops the running turn, if any, and drops the queue: each queued
    /// prompt is marked dropped, so it stays dropped across a restart.
    pub fn abort(&mut self) -> WorkerReply {
        for id in std::mem::take(&mut self.queue) {
            self.write(Event::PromptDropped(id));
        }
        self.cancel_running();
        WorkerReply::CancelSent
    }

    /// Where the session stands.
    #[must_use]
    pub fn status(&self) -> SessionStatus {
        let mut last_ended = None;
        let mut options = Vec::new();
        for persisted in self.entities.iter() {
            match &persisted.event {
                Event::TurnEnded { turn, .. } => last_ended = last_ended.max(Some(*turn)),
                Event::StateUpdate(StateField::ConfigOptions(o)) => options.clone_from(o),
                _ => {}
            }
        }
        let approvals = self
            .approvals
            .keys()
            .filter_map(
                |id| match self.entities.get(&EventKey::ApprovalRequest(*id)) {
                    Some(Event::ApprovalRequested(r)) => Some((*id, r.context.title.clone())),
                    _ => None,
                },
            )
            .collect();
        SessionStatus {
            ready: self.ready,
            running: self.running.as_ref().map(|r| r.turn),
            queued: u32::try_from(self.queue.len()).unwrap_or(u32::MAX),
            last_ended,
            approvals,
            options,
        }
    }

    /// Stops the running `turn`; queued prompts still start the next.
    ///
    /// # Errors
    /// [`WorkerError::NotRunning`] unless `turn` is running.
    pub fn cancel(&mut self, turn: TurnId) -> Result<WorkerReply, WorkerError> {
        if self.running.as_ref().is_none_or(|r| r.turn != turn) {
            return Err(WorkerError::NotRunning);
        }
        self.cancel_running();
        Ok(WorkerReply::CancelSent)
    }

    /// A device's answer to an approval.
    ///
    /// # Errors
    /// [`WorkerError::NotFound`] for an unknown request;
    /// [`WorkerError::Stale`] when it was asked under another fence or the
    /// fence moved since; [`WorkerError::AlreadyResolved`];
    /// [`WorkerError::Refused`] for an option the question did not offer.
    pub fn resolve(
        &mut self,
        request_id: RequestId,
        fence_epoch: FenceEpoch,
        by_device: DeviceId,
        decision: Decision,
    ) -> Result<WorkerReply, WorkerError> {
        let Some(Event::ApprovalRequested(request)) =
            self.entities.get(&EventKey::ApprovalRequest(request_id))
        else {
            return Err(WorkerError::NotFound);
        };
        if request.fence_epoch != fence_epoch || fence_epoch != self.fence {
            return Err(WorkerError::Stale);
        }
        if let Decision::Selected(option) = &decision
            && !request.context.options.iter().any(|o| &o.id == option)
        {
            return Err(WorkerError::Refused(format!("no option {option:?}")));
        }
        let Some(pending) = self.approvals.remove(&request_id) else {
            return Err(WorkerError::AlreadyResolved);
        };
        self.handles.remove(&pending.handle);
        self.write(Event::ApprovalResolved(ApprovalResolved {
            request_id,
            fence_epoch,
            by_device: Some(by_device),
            decision: decision.clone(),
        }));
        self.effects.agent.push(AgentCommand::Resolve {
            handle: pending.handle,
            decision,
        });
        Ok(WorkerReply::Resolved)
    }

    // ------------------------------------------------------------ internals

    fn random(&self) -> [u8; 16] {
        let mut bytes = [0; 16];
        self.rng.fill(&mut bytes);
        bytes
    }

    fn cancel_running(&mut self) {
        if let Some(running) = &mut self.running {
            running.cancelling = true;
            let turn = running.turn;
            self.effects.agent.push(AgentCommand::Cancel { turn });
        }
    }

    fn start_queued(&mut self, now: Now) {
        if !self.ready || self.running.is_some() || self.queue.is_empty() {
            return;
        }
        let prompts = std::mem::take(&mut self.queue)
            .into_iter()
            .filter_map(|id| match self.entities.get(&EventKey::Prompt(id)) {
                Some(Event::PromptQueued(p)) => Some((id, p.content.clone())),
                _ => None,
            })
            .collect();
        self.start_turn(prompts, false, now);
    }

    fn start_turn(&mut self, prompts: Vec<(PromptId, Vec<Block>)>, active: bool, now: Now) {
        self.turn = TurnId(self.turn.0 + 1);
        let turn = self.turn;
        self.bump_fence();
        self.write(Event::TurnStarted { turn, at: now.wall });
        // Prompts still waiting are not this turn's (the agent began it on
        // its own, or they came after it was given its own): the next one's.
        for id in self.queue.clone() {
            if let Some(Event::PromptQueued(p)) = self.entities.get(&EventKey::Prompt(id))
                && p.turn_target <= turn
            {
                let content = p.content.clone();
                self.write(Event::PromptQueued(PromptQueued {
                    id,
                    turn_target: TurnId(turn.0 + 1),
                    content,
                }));
            }
        }
        // Queued prompts now belong to this turn, whatever they targeted.
        for (id, content) in &prompts {
            if let Some(Event::PromptQueued(p)) = self.entities.get(&EventKey::Prompt(*id))
                && p.turn_target != turn
            {
                self.write(Event::PromptQueued(PromptQueued {
                    id: *id,
                    turn_target: turn,
                    content: content.clone(),
                }));
            }
        }
        self.running = Some(Running {
            turn,
            began: Some(now.mono),
            active,
            cancelling: false,
            from: self.entities.next_seq(),
            reused: Reused::default(),
        });
        if !prompts.is_empty() {
            self.effects
                .agent
                .push(AgentCommand::Prompt { turn, prompts });
        }
    }

    /// The ID a live message of this turn is written under. A piece
    /// streamed (`appended`) under an ID an earlier turn wrote is reuse the
    /// agent should not make: it gets an ID of this turn's, said once, and
    /// what follows under it in the turn goes there too. A whole message
    /// under an old ID replaces it, as ACP allows; nothing is remapped
    /// outside a turn (a history replayed).
    fn message_reused(&mut self, id: MessageId, appended: bool) -> MessageId {
        let Some(running) = &self.running else {
            return id;
        };
        if let Some(mapped) = running.reused.messages.get(&id) {
            return mapped.clone();
        }
        let before = self
            .entities
            .created(&EventKey::Message(id.clone()))
            .is_some_and(|created| created < running.from);
        if !(appended && before) {
            return id;
        }
        let turn = running.turn;
        let mapped = MessageId(crate::ids::generated(turn.0, &id.0));
        self.effects.warnings.push(format!(
            "the agent streamed into message {} again in turn {}: kept as a message of its own",
            id.0, turn.0
        ));
        if let Some(running) = &mut self.running {
            running.reused.messages.insert(id, mapped.clone());
        }
        mapped
    }

    /// The ID a live tool call of this turn is written under: one
    /// announced as new under an ID an earlier turn had gets one of this
    /// turn's, said once; its updates in the turn follow it.
    fn tool_reused(&mut self, id: ToolCallId, announced: bool) -> ToolCallId {
        let Some(running) = &self.running else {
            return id;
        };
        if let Some(mapped) = running.reused.tools.get(&id) {
            return mapped.clone();
        }
        let before = self
            .entities
            .created(&EventKey::ToolCall(id.clone()))
            .is_some_and(|created| created < running.from);
        if !(announced && before) {
            return id;
        }
        let turn = running.turn;
        let mapped = ToolCallId(crate::ids::generated(turn.0, &id.0));
        self.effects.warnings.push(format!(
            "the agent announced tool call {} again in turn {}: kept as a call of its own",
            id.0, turn.0
        ));
        if let Some(running) = &mut self.running {
            running.reused.tools.insert(id, mapped.clone());
        }
        mapped
    }

    fn end_turn(&mut self, stop: Option<StopReason>, now: Now) {
        let Some(running) = self.running.take() else {
            return;
        };
        let elapsed = running.began.map(|began| now.mono.saturating_sub(began));
        self.write(Event::TurnEnded {
            turn: running.turn,
            stop,
            at: now.wall,
            elapsed_ms: elapsed.map(|e| u64::try_from(e.as_millis()).unwrap_or(u64::MAX)),
        });
        // A question outlives neither its turn nor its fence.
        for (request_id, pending) in std::mem::take(&mut self.approvals) {
            self.handles.remove(&pending.handle);
            self.write(Event::ApprovalResolved(ApprovalResolved {
                request_id,
                fence_epoch: pending.fence,
                by_device: None,
                decision: Decision::Cancelled,
            }));
            self.effects.agent.push(AgentCommand::Resolve {
                handle: pending.handle,
                decision: Decision::Cancelled,
            });
        }
        // Prompts queued for this turn's successor still target it.
    }

    fn bump_fence(&mut self) {
        self.fence = FenceEpoch(self.fence.0 + 1);
        self.state(StateField::FenceEpoch(self.fence));
    }

    fn notice(
        &mut self,
        severity: Severity,
        title: String,
        description: Option<String>,
        source: NoticeSource,
    ) {
        let id = NoticeId(self.next_notice);
        self.next_notice += 1;
        self.write(Event::Notice(Notice {
            id,
            severity,
            title,
            description,
            source,
        }));
    }

    fn state(&mut self, field: StateField) {
        self.write(Event::StateUpdate(field));
    }

    fn write(&mut self, event: Event) {
        let p = self.entities.upsert(event);
        self.changed(p);
    }

    fn changed(&mut self, changed: Option<Changed>) {
        self.effects.changed.extend(changed);
    }

    fn folded(&mut self, folded: Folded) {
        self.changed(folded.changed);
        self.effects.live.extend(folded.live);
    }
}
