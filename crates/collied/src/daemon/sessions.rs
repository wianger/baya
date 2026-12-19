//! The session primitives (design §6), for this host's agents and, over
//! Ch0, for agents of other hosts.
//!
//! A primitive is carried out on the host of the session it acts on: one
//! that names another host is forwarded there, with the caller and its
//! `SpawnBudget`, and that host's answer is the caller's. Every primitive
//! acts within the caller's collaboration tree only, the tree its
//! budget's root names.
//!
//! The host whose session would wait checks the new edge: through this
//! host's wait graph, and through every other host the chain of waits
//! leads to, with probes ([`super::hosts`]). A cycle is `Deadlock`, and
//! the wait is not made.

use std::path::PathBuf;

use core_ports::WorkerIpc;
use core_schema::collab::{
    Delivery, Liveness, SessionRef, SessionRequest, SessionSummary, Spawn, SpawnBudget, WaitLimit,
    WaitUntil, WorkspaceMode,
};
use core_schema::control::{PeerRole, Reply};
use core_schema::control::{Refusal, Refused};
use core_schema::ids::{DeviceId, PromptId, SessionId};
use core_schema::worker::CoordOutcome;
use tokio::time::Instant;

use super::{Daemon, Member, Msg, Spawning, TREE_QUOTA, Then, To, Wait, random};
use crate::arbiter::{Answer, Chase, Ticket, Waits};
use crate::collab::{self, Until};

/// How much longer than a forwarded wait's limit this host waits for the
/// other host's answer before it ends the wait itself.
/// How much sooner than this host a host given a wait ends it: its
/// answer is on its way when this host's own deadline comes.
const FORWARD_MARGIN: std::time::Duration = std::time::Duration::from_millis(50);
/// How soon a wait whose target could not be read is checked again.
const RECHECK_UNREAD: std::time::Duration = std::time::Duration::from_secs(1);
use crate::launch::{Launch, Plan};
use crate::link::Link;

/// Who asked for a primitive, and where the answer goes.
#[derive(Clone, Copy, Debug)]
pub(super) struct Caller {
    pub(super) who: SessionRef,
    /// Its own budget; a root's is the whole depth.
    pub(super) budget: SpawnBudget,
    pub(super) to: To,
}

impl Caller {
    fn root(&self) -> SessionRef {
        self.budget.root
    }
}

/// A primitive's outcome, and the turn a prompt reached its target in.
type Worked = (CoordOutcome, Option<(SessionId, core_ports::Reached)>);

impl<I> Daemon<I>
where
    I: WorkerIpc + Clone + Send + Sync + 'static,
    I::Stream: 'static,
{
    /// Answers whoever asked.
    /// The last word on what `to` asked: what it still owned goes (see
    /// [`Daemon::finish`]).
    pub(super) fn answer(&mut self, to: To, outcome: CoordOutcome) {
        if let To::Peer { .. } = to {
            self.finish(to);
        }
        match to {
            To::Worker(ticket) => self.deliver(vec![Answer {
                to: ticket,
                outcome,
            }]),
            To::Peer { peer, id, .. } => self.replied(peer, id, Reply::Session(outcome)),
            // Only a failure to start comes this way; a start is answered in
            // `started`.
            To::Client { peer, id, .. } => self.replied(
                peer,
                id,
                Reply::Refused(Refusal::new(
                    Refused::LaunchFailed,
                    match outcome {
                        CoordOutcome::Refused(why) => why,
                        other => format!("unexpected {other:?}"),
                    },
                )),
            ),
            // A member's failure goes to its run in `spawn_failed`.
            To::Run { run, ordinal } => super::log(&format!(
                "run {} member {ordinal}: unexpected {outcome:?}",
                core_schema::hex::hex(&run.0)
            )),
        }
    }

    /// Runs `work` as a task whose outcome answers `to`, for `caller`.
    fn task<F>(&self, to: To, caller: SessionRef, work: F)
    where
        F: Future<Output = Worked> + Send + 'static,
    {
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            let (outcome, delivered) = work.await;
            let _ = msgs.send(Msg::Answer {
                to,
                caller,
                outcome,
                delivered,
            });
        });
    }

    /// A primitive from one of this host's agents, `passed` as far as
    /// it has: a wait for a session here is checked against its log first
    /// (one already over is answered so, never an edge of the graph), then
    /// the probes it needs are sent.
    pub(super) fn session(&mut self, ticket: Ticket, request: SessionRequest, passed: Passed) {
        let Some(member) = self.members.get(&ticket.session) else {
            self.answer(
                To::Worker(ticket),
                CoordOutcome::Refused("this session's origin is not known yet; retry".to_owned()),
            );
            return;
        };
        let who = self.me(ticket.session);
        let caller = Caller {
            who,
            budget: member.budget.unwrap_or(SpawnBudget {
                remaining_depth: SpawnBudget::ROOT_DEPTH,
                root: who,
            }),
            to: To::Worker(ticket),
        };
        let host = match self.host_of(&request) {
            Ok(host) => host,
            Err(why) => return self.answer(caller.to, CoordOutcome::Refused(why)),
        };
        if let SessionRequest::Wait {
            target,
            until,
            wake_on_blocked,
            ..
        } = &request
            && passed == Passed::Nothing
            && host == self.host
        {
            match self.wait_on(caller.who, caller.root(), *target, *until) {
                Ok((target, until)) => {
                    let wake = *wake_on_blocked;
                    self.precheck(ticket, request, (target, until, wake));
                }
                Err(why) => self.answer(caller.to, CoordOutcome::Refused(why)),
            }
            return;
        }
        if let SessionRequest::Wait { target, .. } = &request
            && passed != Passed::Chased
            && self.chased_first(who, *target, Then::Session(ticket, request.clone()))
        {
            return;
        }
        let served = if host == self.host {
            self.serve(caller, request)
        } else if let SessionRequest::Spawn(Spawn {
            repo: Some(repo), ..
        }) = &request
            && let Err(why) = self.repo_known(host, repo)
        {
            Err(why)
        } else {
            // By its ID: the other host does not name it again.
            self.forward(caller, host, by_id(request, host));
            Ok(())
        };
        if let Err(why) = served {
            self.answer(caller.to, CoordOutcome::Refused(why));
        }
    }

    /// A primitive another host forwards for one of its agents.
    pub(super) fn remote_session(
        &mut self,
        (peer, id, asked): (u64, u32, u64),
        who: SessionRef,
        budget: SpawnBudget,
        request: SessionRequest,
    ) {
        let caller = Caller {
            who,
            budget,
            to: To::Peer { peer, id, asked },
        };
        if !self.ready() {
            return self.answer(caller.to, CoordOutcome::Unavailable);
        }
        let served = match self.host_of(&request) {
            Ok(host) if host == self.host => self.serve(caller, request),
            Ok(_) => Err("that is not this host's to carry out".to_owned()),
            Err(why) => Err(why),
        };
        if let Err(why) = served {
            self.answer(caller.to, CoordOutcome::Refused(why));
        }
    }

    /// The host a primitive is for.
    fn host_of(&self, request: &SessionRequest) -> Result<DeviceId, String> {
        match request {
            SessionRequest::Spawn(Spawn {
                target_host: Some(name),
                ..
            })
            | SessionRequest::List { host: Some(name) } => self.host_named(name),
            SessionRequest::Spawn(_) | SessionRequest::List { host: None } => Ok(self.host),
            SessionRequest::Send { target, .. }
            | SessionRequest::Wait { target, .. }
            | SessionRequest::Read { target, .. }
            | SessionRequest::Cancel { target } => Ok(target.host),
        }
    }

    /// Follows the waits from `target` off this host before `origin` may
    /// wait for it: true if probes went out, and `then` is carried on when
    /// they come back.
    pub(super) fn chased_first(
        &mut self,
        origin: SessionRef,
        target: SessionRef,
        then: Then,
    ) -> bool {
        match self.arbiter.chase(target, origin, &[], Waits::All) {
            Chase::Open(paths) if !paths.is_empty() => {
                // Proposed while the probes run, so a wait closing the same
                // cycle at the same moment meets this one in its own chase.
                self.arbiter.propose(then.ticket(), target);
                let probes = self.probe(
                    origin,
                    &[origin],
                    paths,
                    core_schema::control::PROBE_HOPS,
                    Waits::All,
                );
                let msgs = self.msgs.clone();
                tokio::spawn(async move {
                    let cycle = probes.await;
                    let _ = msgs.send(Msg::Chased { then, cycle });
                });
                true
            }
            // A cycle here is the arbiter's to refuse.
            Chase::Open(_) | Chase::Cycle(_) => false,
        }
    }

    /// Hands a primitive to the host it is for. A wait is an edge of this
    /// host's graph while it lasts: it leaves from one of its sessions.
    fn forward(&mut self, caller: Caller, host: DeviceId, request: SessionRequest) {
        let To::Worker(ticket) = caller.to else {
            unreachable!("only this host's agents are forwarded for");
        };
        self.next_asked += 1;
        let asked = self.next_asked;
        let mut request = request;
        let wait = if let SessionRequest::Wait { target, limit, .. } = &mut request {
            if let Err(deadlock) = self.arbiter.wait_for_session(ticket, *target) {
                return self.answer(caller.to, deadlock);
            }
            self.forwards.insert(ticket, super::Forward { host, asked });
            // The other host is given what is left of the limit, a little
            // less: this host's deadline stands, armed as it was asked.
            if let Some(left) = self.left(caller.to) {
                *limit = WaitLimit::left(
                    left.saturating_sub(FORWARD_MARGIN)
                        .max(std::time::Duration::from_millis(1)),
                );
            }
            Some(ticket)
        } else {
            None
        };
        let reply = self.call_host(
            host,
            core_schema::control::Request::Session {
                caller: caller.who,
                budget: caller.budget,
                request,
                asked,
            },
        );
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            let reply = reply.await;
            let _ = msgs.send(Msg::Forwarded {
                to: caller.to,
                wait,
                reply,
            });
        });
    }

    /// What another host answered to a forwarded primitive.
    pub(super) fn forwarded(&mut self, to: To, wait: Option<Ticket>, reply: Reply) {
        if let Some(ticket) = wait {
            // Answered already: it timed out here, or its worker is gone.
            if self.forwards.remove(&ticket).is_none() {
                return;
            }
            self.arbiter.session_waited(ticket);
        }
        let outcome = match reply {
            Reply::Session(outcome) => outcome,
            Reply::Refused(why) => CoordOutcome::Refused(why.detail),
            other => CoordOutcome::Refused(format!("the other host answered {other:?}")),
        };
        self.answer(to, outcome);
    }

    /// Carries out a primitive on this host.
    fn serve(&mut self, caller: Caller, request: SessionRequest) -> Result<(), String> {
        match request {
            SessionRequest::Spawn(spawn) => self.spawn(caller, &spawn),
            SessionRequest::Send {
                target,
                prompt,
                steering,
            } => self.send(caller, target, prompt, steering),
            SessionRequest::Wait {
                target,
                until,
                wake_on_blocked,
                limit,
            } => self.wait(caller, target, until, wake_on_blocked, limit),
            SessionRequest::Read { target, view } => {
                let (target, m) = self.target(caller.root(), target)?;
                let (store, workspace) = (self.root.clone(), m.workspace.clone());
                self.task(caller.to, caller.who, async move {
                    let outcome = match collab::read(&store, target, &workspace, view).await {
                        Ok(read) => CoordOutcome::Read(read),
                        Err(why) => CoordOutcome::Refused(why),
                    };
                    (outcome, None)
                });
                Ok(())
            }
            SessionRequest::List { .. } => {
                self.list(caller);
                Ok(())
            }
            SessionRequest::Cancel { target } => {
                let (target, _) = self.target(caller.root(), target)?;
                let link = self
                    .link(target)
                    .cloned()
                    .ok_or("the session is not running")?;
                self.task(caller.to, caller.who, async move {
                    let outcome = match collab::abort(&link).await {
                        Ok(()) => CoordOutcome::Cancelled,
                        Err(why) => CoordOutcome::Refused(why),
                    };
                    (outcome, None)
                });
                Ok(())
            }
        }
    }

    /// A session of the tree `root` on this host.
    fn target(&self, root: SessionRef, target: SessionRef) -> Result<(SessionId, &Member), String> {
        if target.host != self.host {
            return Err(format!("{} is on another host", target.text()));
        }
        self.members
            .get(&target.session)
            .filter(|_| self.root_of(target.session) == Some(root))
            .map(|m| (target.session, m))
            .ok_or_else(|| format!("no session {} in your collaboration tree", target.text()))
    }

    /// Whether one more session of `root`'s tree may come alive here, by
    /// a spawn or a resume alike.
    pub(super) fn admits(&self, root: SessionRef) -> bool {
        self.alive_in_tree(root) < TREE_QUOTA
    }

    /// Sessions of the tree alive here, or about to be.
    fn alive_in_tree(&self, root: SessionRef) -> usize {
        let alive = |s: &SessionId| {
            self.conns.contains_key(s) || self.unresponsive.contains_key(s) || self.starting(*s)
        };
        let members = self
            .members
            .keys()
            .filter(|s| alive(s) && self.root_of(**s) == Some(root));
        let unknown = self
            .spawning
            .iter()
            .filter(|(s, p)| !self.members.contains_key(s) && p.root == root);
        members.count() + unknown.count()
    }

    fn spawn(&mut self, caller: Caller, spawn: &Spawn) -> Result<(), String> {
        let remaining = caller.budget.remaining_depth;
        if remaining == 0 {
            return Err(format!(
                "the spawn budget is used up: a tree is at most {} levels deep",
                SpawnBudget::ROOT_DEPTH
            ));
        }
        let root = caller.root();
        if !self.admits(root) {
            return Err(format!(
                "your collaboration tree already has {TREE_QUOTA} live sessions on this host"
            ));
        }
        let agent = self.config.agents.get(&spawn.agent).ok_or_else(|| {
            let known: Vec<&str> = self.config.agents.keys().map(String::as_str).collect();
            format!(
                "no agent {} on this host; it has: {}",
                spawn.agent,
                known.join(", ")
            )
        })?;
        let source = self.source(caller, spawn)?;
        let mode = match (&spawn.mode, spawn.workspace) {
            (Some(mode), _) => Some(collab::Mode::Required(mode.clone())),
            (None, WorkspaceMode::Snapshot) => agent.read_only_mode.clone().map(collab::Mode::Hint),
            (None, _) => None,
        };
        let now_ms = u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        )
        .unwrap_or(u64::MAX);
        let session = SessionId::from_v7(now_ms, random());
        let launch = Launch {
            root: self.root.path().to_owned(),
            worker: self.settings.worker.clone(),
            session,
            agent: spawn.agent.clone(),
            command: agent.command.clone(),
            parent: Some(caller.who),
            budget: Some(SpawnBudget {
                remaining_depth: remaining - 1,
                root,
            }),
            run: None,
            hc: self.config.terminal.hc.clone(),
        };
        let plan = Plan {
            session,
            mode: spawn.workspace,
            source,
            base: spawn.base.clone(),
        };
        self.spawning.insert(
            session,
            Spawning {
                to: caller.to,
                caller: caller.who,
                prompt: collab::text(&spawn.prompt),
                mode,
                prompt_id: PromptId(random()),
                root,
                deadline: Instant::now() + self.settings.launch_timeout,
                attempt: super::Attempt::default(),
                // An agent's own: its run's, not a person's.
                shell: super::companions::ShellPlan::Skip,
            },
        );
        self.launch(launch, super::Where::Plan(plan));
        Ok(())
    }

    /// Where a spawn's workspace comes from: a worktree's repository, else
    /// the parent's workspace, which only the parent's host has.
    fn source(&self, caller: Caller, spawn: &Spawn) -> Result<PathBuf, String> {
        let parent = (caller.who.host == self.host)
            .then(|| self.members.get(&caller.who.session))
            .flatten()
            .map(|m| PathBuf::from(&m.workspace.path));
        let away = "a session started for another host's agent works in a worktree of \
                    one of this host's repositories: name it with repo";
        match spawn.workspace {
            WorkspaceMode::Worktree => match &spawn.repo {
                Some(name) => self.config.repo(name).ok_or_else(|| {
                    format!("no repository {name}: not an alias here, nor an absolute path")
                }),
                None => parent.ok_or_else(|| away.to_owned()),
            },
            WorkspaceMode::Direct | WorkspaceMode::Snapshot => {
                if spawn.repo.is_some() || spawn.base.is_some() {
                    return Err("repo and base go with a worktree".to_owned());
                }
                parent.ok_or_else(|| away.to_owned())
            }
        }
    }

    pub(super) fn spawn_failed(&mut self, session: SessionId, why: &str) {
        let Some(spawning) = self.spawning.remove(&session) else {
            return;
        };
        self.tell_spawn_failed(session, spawning.to, why);
    }

    /// The launch of `session` is given up on: whoever asked is told now
    /// (a run's member once its attempt reports, as its worktree may
    /// still be in the making), its worker is stopped, and it stays
    /// reserved until its attempt reports.
    pub(super) fn abandon(&mut self, session: SessionId, why: String) {
        let Some(spawning) = self.spawning.get_mut(&session) else {
            return;
        };
        if let Some(stop) = spawning.attempt.stop.take() {
            let _ = stop.send(());
        }
        let to = spawning.to;
        if !matches!(to, To::Run { .. }) {
            self.tell_spawn_failed(session, to, &why);
        }
        if let Some(spawning) = self.spawning.get_mut(&session) {
            spawning.attempt.abandoned = Some(why);
        }
    }

    /// Attempt `attempt` of `session`'s launch failed or its worker
    /// ended: the launch fails with `why`, or, given up on already, its
    /// reservation goes (a run's member told now). Another attempt's word
    /// is not this one's.
    /// Attempt `attempt`'s worker exited with `status`: the attempt ends
    /// with it unless the worker was heard from (it then ends as a session
    /// does) and not given up on.
    pub(super) fn attempt_exited(&mut self, session: SessionId, attempt: u64, status: &str) {
        let heard = self.conns.get(&session).is_some_and(|c| c.heard);
        let abandoned = self
            .spawning
            .get(&session)
            .is_some_and(|s| s.attempt.abandoned.is_some());
        if !heard || abandoned {
            let why = format!(
                "the worker exited ({status}); see logs/workers/{}.log",
                core_schema::hex::hex(&session.0)
            );
            self.attempt_ended(session, attempt, &why);
        }
    }

    pub(super) fn attempt_ended(&mut self, session: SessionId, attempt: u64, why: &str) {
        let Some(spawning) = self
            .spawning
            .get(&session)
            .filter(|s| s.attempt.number == attempt)
        else {
            return;
        };
        let Some(given_up) = spawning.attempt.abandoned.clone() else {
            return self.spawn_failed(session, why);
        };
        let Some(spawning) = self.spawning.remove(&session) else {
            return;
        };
        if matches!(spawning.to, To::Run { .. }) {
            self.tell_spawn_failed(session, spawning.to, &given_up);
        }
    }

    fn tell_spawn_failed(&mut self, session: SessionId, to: To, why: &str) {
        let why = format!("could not start {}: {why}", self.me(session).text());
        if let To::Run { run, ordinal } = to {
            return self.member_failed((run, ordinal), session, why);
        }
        if let To::Client {
            peer,
            id,
            resume: true,
        } = to
        {
            // A worker does not run a closed session: the log says why.
            let (root, msgs) = (self.root.clone(), self.msgs.clone());
            tokio::spawn(async move {
                let refusal = match super::close::ended(&root, session).await {
                    Ok(Some(_)) => super::close::closed_already(),
                    _ => Refusal::new(Refused::LaunchFailed, why),
                };
                let reply = Reply::Refused(refusal);
                let _ = msgs.send(Msg::Replied { peer, id, reply });
            });
            return;
        }
        self.answer(to, CoordOutcome::Refused(why));
    }

    /// `session`'s first turn, set up through `link`: the session is
    /// starting until it is, whatever it comes to.
    pub(super) fn first_turn(
        &mut self,
        session: SessionId,
        link: Link,
        spawning: &Spawning,
    ) -> impl Future<Output = Result<Option<core_schema::ids::TurnId>, String>> + Send + 'static
    {
        self.setups += 1;
        let setup = self.setups;
        self.setting_up.insert(session, setup);
        let msgs = self.msgs.clone();
        let (mode, prompt, id) = (
            spawning.mode.clone(),
            spawning.prompt.clone(),
            spawning.prompt_id,
        );
        async move {
            let started = collab::start(&link, mode, prompt, id).await;
            // Said before what it came to: by the time the client hears,
            // it is no longer starting.
            let _ = msgs.send(Msg::SetUp(super::SetUpEnded {
                session,
                setup,
                failed: started.as_ref().err().cloned(),
            }));
            started
        }
    }

    /// Setup `setup` of `session` ended: the session is no longer starting,
    /// and every wait on it is checked again (one checked while it was
    /// starting found it neither live nor gone). An older setup's end
    /// changes nothing.
    pub(super) fn set_up_ended(&mut self, ended: super::SetUpEnded) {
        let super::SetUpEnded {
            session,
            setup,
            failed,
        } = ended;
        if self.setting_up.get(&session) != Some(&setup) {
            return;
        }
        self.setting_up.remove(&session);
        self.set_up.insert(
            session,
            failed.map_or(super::SetUp::Done, super::SetUp::Failed),
        );
        self.recheck(session);
    }

    /// A spawned worker is up: its first turn.
    pub(super) fn started(&mut self, session: SessionId) {
        // Given up on before it came up: it is being stopped, and goes on
        // being reserved until it is.
        if self
            .spawning
            .get(&session)
            .is_some_and(|s| s.attempt.abandoned.is_some())
        {
            return;
        }
        let Some(spawning) = self.spawning.remove(&session) else {
            return;
        };
        let Some(link) = self.link(session).cloned() else {
            return;
        };
        // Its shell, whatever its first prompt comes to.
        let creator = match spawning.to {
            To::Client { peer, .. } => Some(peer),
            _ => None,
        };
        self.provide_shell(session, spawning.shell, creator);
        let me = self.me(session);
        let first = self.first_turn(session, link, &spawning);
        if let To::Run { run, ordinal } = spawning.to {
            return self.member_started((run, ordinal), first);
        }
        if let To::Client { peer, id, resume } = spawning.to {
            let msgs = self.msgs.clone();
            let root = self.root.clone();
            tokio::spawn(async move {
                let started = first.await;
                let reply = match started {
                    Ok(_) if resume => Reply::Done,
                    Ok(_) => Reply::Created { session },
                    // The worker stopped because the agent would not reopen
                    // the session: its words, as the log keeps them.
                    Err(why) => Reply::Refused(match unopened(&root, session).await {
                        Some(unopened) => Refusal::new(
                            Refused::Agent,
                            format!("the agent would not reopen the session: {}", unopened.why),
                        ),
                        None => Refusal::new(
                            Refused::LaunchFailed,
                            format!("{} started, but {why}", me.text()),
                        ),
                    }),
                };
                let _ = msgs.send(Msg::Replied { peer, id, reply });
            });
            return;
        }
        self.task(spawning.to, spawning.caller, async move {
            match first.await {
                Ok(Some(turn)) => (
                    CoordOutcome::Spawned { session: me, turn },
                    Some((session, core_ports::Reached::Turn(turn))),
                ),
                Ok(None) => (
                    CoordOutcome::Refused(format!("{} started without a prompt", me.text())),
                    None,
                ),
                Err(why) => (
                    CoordOutcome::Refused(format!("{} started, but {why}", me.text())),
                    None,
                ),
            }
        });
    }

    fn send(
        &self,
        caller: Caller,
        target: SessionRef,
        prompt: String,
        steering: bool,
    ) -> Result<(), String> {
        let (target, _) = self.target(caller.root(), target)?;
        let link = self
            .link(target)
            .cloned()
            .ok_or("the session is not running")?;
        let id = PromptId(random());
        self.task(caller.to, caller.who, async move {
            match collab::send(&link, collab::text(&prompt), steering, id).await {
                Ok(delivery) => {
                    // A queued prompt's turn is a guess until it starts:
                    // waited for by its ID. A steer queued (emulated) has
                    // an ID only the worker knows: its turn is the guess.
                    let reached = match delivery {
                        Delivery::Queued(_) => core_ports::Reached::Prompt(id),
                        Delivery::Started(t) | Delivery::Steered(t) | Delivery::SteerQueued(t) => {
                            core_ports::Reached::Turn(t)
                        }
                    };
                    (CoordOutcome::Sent(delivery), Some((target, reached)))
                }
                Err(why) => (CoordOutcome::Refused(why), None),
            }
        });
        Ok(())
    }

    fn wait(
        &mut self,
        caller: Caller,
        target: SessionRef,
        until: WaitUntil,
        wake_on_blocked: bool,
        limit: Option<WaitLimit>,
    ) -> Result<(), String> {
        let target_ref = target;
        let (target, until) = self.wait_on(caller.who, caller.root(), target, until)?;
        // A wait from another host is that host's edge, checked there.
        if let To::Worker(ticket) = caller.to
            && let Err(deadlock) = self.arbiter.wait_for_session(ticket, target_ref)
        {
            self.answer(caller.to, deadlock);
            return Ok(());
        }
        self.waits.insert(
            caller.to,
            Wait {
                caller: caller.who,
                target,
                until,
                wake_on_blocked,
            },
        );
        // Another host's: its limit, what was left of it there, is armed
        // as it comes. An agent's here was armed as it was asked.
        if let Some(limit) = limit
            && !matches!(caller.to, To::Worker(_))
        {
            self.arm(caller.to, limit.duration());
        }
        self.check(caller.to);
        Ok(())
    }

    /// The session a wait of `who`'s (in `root`'s tree) is for, and what
    /// it waits for there.
    fn wait_on(
        &self,
        who: SessionRef,
        root: SessionRef,
        target: SessionRef,
        until: WaitUntil,
    ) -> Result<(SessionId, Until), String> {
        let (target, _) = self.target(root, target)?;
        let until = match until {
            WaitUntil::Turn(Some(turn)) => Until::Turn(turn),
            WaitUntil::Turn(None) => match self
                .delivered
                .get(&(who, target))
                .ok_or("you have sent it nothing yet; name the turn to wait for")?
            {
                core_ports::Reached::Turn(turn) => Until::Turn(*turn),
                core_ports::Reached::Prompt(id) => Until::Prompt(*id),
            },
            WaitUntil::Idle => Until::Idle,
        };
        Ok((target, until))
    }

    /// Checks a wait for `target` before it is one: [`Msg::Prechecked`]
    /// carries `request` on.
    fn precheck(
        &mut self,
        ticket: Ticket,
        request: SessionRequest,
        (target, until, wake): (SessionId, Until, bool),
    ) {
        self.prechecking.insert(ticket);
        let link = self.link(target).cloned();
        let gone = !self.conns.contains_key(&target)
            && !self.unresponsive.contains_key(&target)
            && !self.starting(target);
        let (root, msgs) = (self.root.clone(), self.msgs.clone());
        tokio::spawn(async move {
            let checked = collab::check(&root, target, link.as_ref(), until, wake, gone).await;
            let _ = msgs.send(Msg::Prechecked {
                ticket,
                request: Box::new(request),
                checked,
            });
        });
    }

    /// A wait checked before it is one: answered if over, else carried on
    /// (a later check finds what changes meanwhile). Not if withdrawn, or
    /// its worker is gone.
    pub(super) fn prechecked(
        &mut self,
        ticket: Ticket,
        request: SessionRequest,
        checked: collab::Checked,
    ) {
        if !self.prechecking.remove(&ticket) || !self.asks(ticket) {
            return;
        }
        match checked {
            collab::Checked::Over(waited) => {
                self.answer(To::Worker(ticket), CoordOutcome::Waited(waited));
            }
            collab::Checked::Pending | collab::Checked::Unreadable(_) => {
                self.session(ticket, request, Passed::Checked);
            }
        }
    }

    /// Checks one wait against its target's state.
    pub(super) fn check(&self, to: To) {
        let Some(wait) = self.waits.get(&to) else {
            return;
        };
        let link = self.link(wait.target).cloned();
        let gone = !self.conns.contains_key(&wait.target)
            && !self.unresponsive.contains_key(&wait.target)
            && !self.starting(wait.target);
        let (root, target, until, wake) = (
            self.root.clone(),
            wait.target,
            wait.until,
            wait.wake_on_blocked,
        );
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            let checked = collab::check(&root, target, link.as_ref(), until, wake, gone).await;
            let _ = msgs.send(Msg::WaitChecked { to, checked });
        });
    }

    /// Checks every wait on `target`.
    pub(super) fn recheck(&self, target: SessionId) {
        for (to, wait) in &self.waits {
            if wait.target == target {
                self.check(*to);
            }
        }
    }

    /// Where a wait stands, checked: over, still waiting, or unread. One
    /// whose target could not be read is checked again in a moment while
    /// the target lives (nothing else may come to wake it); once the
    /// target is gone, it ends, refused.
    pub(super) fn wait_checked(&mut self, to: To, checked: collab::Checked) {
        let outcome = match checked {
            collab::Checked::Pending => return,
            collab::Checked::Over(waited) => CoordOutcome::Waited(waited),
            collab::Checked::Unreadable(why) => {
                let Some(wait) = self.waits.get(&to) else {
                    return;
                };
                let lives = self.conns.contains_key(&wait.target)
                    || self.unresponsive.contains_key(&wait.target)
                    || self.starting(wait.target);
                if lives {
                    let msgs = self.msgs.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(RECHECK_UNREAD).await;
                        let _ = msgs.send(Msg::Recheck(to));
                    });
                    return;
                }
                CoordOutcome::Refused(format!("the session it waits for is gone, and {why}"))
            }
        };
        if self.waits.remove(&to).is_some() {
            if let To::Worker(ticket) = to {
                self.arbiter.session_waited(ticket);
            }
            self.answer(to, outcome);
        }
    }

    fn list(&self, caller: Caller) {
        let root = caller.root();
        let members: Vec<(SessionId, Member, Liveness, Option<Link>)> = self
            .members
            .iter()
            .filter(|(s, _)| self.root_of(**s) == Some(root))
            .map(|(s, m)| {
                let liveness = if self.conns.get(s).is_some_and(|c| c.heard) {
                    Liveness::Live
                } else if self.unresponsive.contains_key(s) {
                    Liveness::Unresponsive
                } else {
                    Liveness::Dead
                };
                (*s, m.clone(), liveness, self.link(*s).cloned())
            })
            .collect();
        let host = self.host;
        // Asked all at once (a tree has at most `TREE_QUOTA` alive here),
        // each worker within its call's deadline: one that does not answer
        // is listed as not answering, and holds up no other.
        self.task(caller.to, caller.who, async move {
            let asked = members
                .into_iter()
                .map(|(session, member, liveness, link)| async move {
                    let status = match &link {
                        Some(link) => Some(collab::status(link).await),
                        None => None,
                    };
                    (session, member, liveness, status)
                });
            let mut sessions = Vec::new();
            for (session, member, liveness, status) in futures::future::join_all(asked).await {
                let (liveness, status) = match status {
                    Some(Ok(status)) => (liveness, Some(status)),
                    Some(Err(_)) if liveness == Liveness::Live => (Liveness::Unresponsive, None),
                    Some(Err(_)) | None => (liveness, None),
                };
                sessions.push(SessionSummary {
                    session: SessionRef { host, session },
                    parent: member.parent,
                    agent: member.agent,
                    liveness,
                    running: status.as_ref().and_then(|s| s.running),
                    approvals: status
                        .as_ref()
                        .map_or(0, |s| u32::try_from(s.approvals.len()).unwrap_or(u32::MAX)),
                });
            }
            (CoordOutcome::Sessions(sessions), None)
        });
    }

    /// Who `name` is: this host, or a host of the Tailnet, by its ID, or
    /// else by its label if no other host, this one included, has it.
    pub(super) fn host_named(&self, name: &str) -> Result<DeviceId, String> {
        if name == self.host.as_str() {
            return Ok(self.host);
        }
        let hosts = || self.roster.values().filter(|p| p.role == PeerRole::Host);
        if let Some(host) = hosts().find(|p| p.id.as_str() == name) {
            return Ok(host.id);
        }
        let mine = (self.label.as_deref() == Some(name)).then_some(self.host);
        let mut named = mine.into_iter().chain(
            hosts()
                .filter(|p| p.label == name && p.id != self.host)
                .map(|p| p.id),
        );
        match (named.next(), named.next()) {
            (Some(id), None) => Ok(id),
            (Some(_), Some(_)) => Err(format!(
                "more than one host is labelled {name}: name it by its ID"
            )),
            (None, _) => Err(format!("no Collie host {name} in the Tailnet")),
        }
    }
}

/// `request` with the host it names named by `host`'s ID.
fn by_id(request: SessionRequest, host: DeviceId) -> SessionRequest {
    match request {
        SessionRequest::Spawn(spawn) => SessionRequest::Spawn(Spawn {
            target_host: spawn.target_host.map(|_| host.as_str().to_owned()),
            ..spawn
        }),
        SessionRequest::List { host: Some(_) } => SessionRequest::List {
            host: Some(host.as_str().to_owned()),
        },
        other => other,
    }
}

/// Why the agent last would not reopen `session`'s agent session, if that
/// still stands.
async fn unopened(
    root: &store_sqlite::StoreRoot,
    session: SessionId,
) -> Option<core_schema::event::Unopened> {
    let store =
        store_sqlite::SqliteEventStore::open(root, session, store_sqlite::Access::Reader).ok()?;
    match collab::state(&store, core_schema::event::StateKey::Unopened).await {
        Ok(Some(core_schema::event::StateField::Unopened(u))) => u,
        _ => None,
    }
}

/// How far a primitive from an agent has come (see [`Daemon::session`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Passed {
    Nothing,
    /// Its wait was not over when checked.
    Checked,
    /// The probes its wait needed came back clear.
    Chased,
}
