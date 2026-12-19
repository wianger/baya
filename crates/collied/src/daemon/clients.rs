//! What the daemon does for clients over Ch0 (design §7).
//!
//! - The Inbox: every session of the host, whole when a client connects
//!   and then each one again as it changes, at most every
//!   [`INBOX_SETTLE`]. A session's liveness is the daemon's own view of its
//!   worker; its running turn and queue are what the worker reports when
//!   asked; its title and how far its log goes come from its events.
//! - What a person asks of the host: drive a live session, start one,
//!   resume a dead one, delete one that is not live, search every
//!   session's text.
//!
//! A session a person starts is the root of its own collaboration tree:
//! it has no parent and the whole spawn budget below it.

use std::path::PathBuf;
use std::time::Duration;

use core_ports::{EventStore as _, IndexStore as _, PortError, SessionEntry, WorkerIpc};
use core_schema::collab::{Liveness, WorkspaceMode};
use core_schema::control::{
    AgentSession, Control, HostSession, Importable, NewSession, Notice, Place, Refusal, Refused,
    Reply, SearchHit, SessionCommand,
};
use core_schema::event::{Event, Persisted, StateField, Titles};
use core_schema::hex::hex;
use core_schema::ids::{PromptId, Seq, SessionId, TurnId, UnixMillis};
use core_schema::worker::{Listing, SessionStatus, WorkerError, WorkerReply, WorkerRequest};
use tokio::time::Instant;

use super::front::{PeerConn, now_ms};
use super::{Daemon, Member, Msg, Spawning, To, Where, log, random};
use crate::collab;
use crate::launch::{Launch, Plan};
use crate::link::CallError;

/// How long a change waits for others before the Inbox goes out: a
/// session streaming its reply changes many times a second.
pub(super) const INBOX_SETTLE: Duration = Duration::from_millis(250);

/// What the Inbox shows of a session beyond its origin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Row {
    titles: Titles,
    max_seq: Seq,
    updated_at: UnixMillis,
    running: Option<TurnId>,
    ended: Option<TurnId>,
    pub(super) queued: u32,
}

impl Row {
    pub(super) fn from_entry(entry: &SessionEntry) -> Self {
        Self {
            titles: entry.titles.clone(),
            max_seq: entry.max_updated_seq,
            updated_at: entry.updated_at,
            running: None,
            ended: None,
            queued: 0,
        }
    }

    pub(super) fn new(created_at: UnixMillis) -> Self {
        Self {
            titles: Titles::default(),
            max_seq: Seq(0),
            updated_at: created_at,
            running: None,
            ended: None,
            queued: 0,
        }
    }
}

impl<I> Daemon<I>
where
    I: WorkerIpc + Clone + Send + Sync + 'static,
    I::Stream: 'static,
{
    pub(super) fn clients(&self) -> impl Iterator<Item = &PeerConn> {
        self.peers.values().filter(|c| c.is_client())
    }

    pub(super) fn liveness(&self, session: SessionId) -> Liveness {
        if self.link(session).is_some() {
            Liveness::Live
        } else if self.unresponsive.contains_key(&session) {
            Liveness::Unresponsive
        } else {
            Liveness::Dead
        }
    }

    fn host_session(&self, session: SessionId) -> Option<HostSession> {
        let member = self.members.get(&session)?;
        let row = self.rows.get(&session)?;
        let approvals = self.approvals.waiting(session);
        Some(HostSession {
            id: session,
            title: row.titles.shown().unwrap_or_default().to_owned(),
            agent: member.agent.clone(),
            workspace: member.workspace.clone(),
            parent: member.parent,
            run: member.run,
            liveness: self.liveness(session),
            running: row.running,
            ended: row.ended,
            queued: row.queued,
            approvals: u32::try_from(approvals).unwrap_or(u32::MAX),
            max_seq: row.max_seq,
            updated_at: row.updated_at,
        })
    }

    /// What a client hears after the welcome and the path: what the host
    /// can start, where, and every session it has.
    pub(super) fn greet_client(&mut self, conn: &PeerConn) {
        conn.send(Control::Notice(Notice::Agents(
            self.config.agents.keys().cloned().collect(),
        )));
        conn.send(Control::Notice(Notice::Repos(
            self.config.repos.keys().cloned().collect(),
        )));
        let sessions: Vec<HostSession> = self
            .members
            .keys()
            .filter_map(|s| self.host_session(*s))
            .collect();
        self.greeted.extend(sessions.iter().map(|s| s.id));
        send_pages(conn, sessions, |part, page, last| Notice::Sessions {
            part,
            page,
            last,
        });
        send_pages(conn, self.runs_known(), |part, page, last| Notice::Runs {
            part,
            page,
            last,
        });
    }

    /// `session` may look different now: the clients hear of it once
    /// changes settle.
    pub(super) fn touch(&mut self, session: SessionId) {
        self.dirty.insert(session);
        if !std::mem::replace(&mut self.flushing, true) {
            let msgs = self.msgs.clone();
            tokio::spawn(async move {
                tokio::time::sleep(INBOX_SETTLE).await;
                let _ = msgs.send(Msg::FlushInbox);
            });
        }
    }

    /// Tells the clients of every session that changed since they last
    /// heard, and of every one that is gone.
    pub(super) fn flush_inbox(&mut self) {
        self.flushing = false;
        for session in std::mem::take(&mut self.dirty) {
            let notice = match self.host_session(session) {
                Some(now) if self.sent.get(&session) != Some(&now) => {
                    self.greeted.remove(&session);
                    self.sent.insert(session, now.clone());
                    Notice::Session(now)
                }
                None if self.sent.remove(&session).is_some() | self.greeted.remove(&session) => {
                    Notice::SessionGone(session)
                }
                // As the clients last heard.
                Some(_) | None => continue,
            };
            for conn in self.clients() {
                conn.send(Control::Notice(notice.clone()));
            }
        }
    }

    /// A session appeared: started here, found alive, or read at start.
    pub(super) fn appeared(&mut self, session: SessionId, created_at: UnixMillis) {
        self.rows
            .entry(session)
            .or_insert_with(|| Row::new(created_at));
        self.touch(session);
    }

    /// One of `session`'s events, as it was persisted.
    pub(super) fn inbox_event(&mut self, session: SessionId, persisted: &Persisted) {
        let Some(row) = self.rows.get_mut(&session) else {
            return;
        };
        row.max_seq = row.max_seq.max(persisted.updated_seq);
        row.updated_at = UnixMillis(now_ms());
        match &persisted.event {
            // Indexed now: a restarted host shows the name its clients saw.
            Event::StateUpdate(field) if row.titles.take(field) => self.index_session(session),
            // The worker has the agent's session open, and its log says
            // which: indexed now, so no import makes a second session of
            // it, rather than once a turn has ended.
            Event::StateUpdate(StateField::Agent(_)) => self.index_session(session),
            Event::TurnStarted { .. }
            | Event::TurnEnded { .. }
            | Event::PromptQueued(_)
            | Event::PromptDropped(_) => {
                self.ask_status(session);
            }
            _ => {}
        }
        if let Event::TurnEnded { .. } = persisted.event {
            self.index_session(session);
            self.files_changed(session);
        }
        self.touch(session);
    }

    /// Asks `session`'s worker where it stands; [`Msg::Status`] answers.
    pub(super) fn ask_status(&mut self, session: SessionId) {
        let Some(link) = self.link(session).cloned() else {
            return;
        };
        let Some(conn) = self.conns.get_mut(&session) else {
            return;
        };
        conn.statuses.0 += 1;
        let (generation, asked) = (conn.generation, conn.statuses.0);
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            if let Ok(status) = collab::status(&link).await {
                let _ = msgs.send(Msg::Status {
                    session,
                    generation,
                    asked,
                    status,
                });
            }
        });
    }

    /// Where `session` stands, as connection `generation`'s worker answered
    /// ask number `asked`: an answer from a worker since gone, or behind
    /// one taken, is dropped.
    pub(super) fn status_heard(
        &mut self,
        (session, generation, asked): (SessionId, u64, u64),
        status: &SessionStatus,
    ) {
        let Some(conn) = self
            .conns
            .get_mut(&session)
            .filter(|c| c.generation == generation && c.statuses.1 < asked)
        else {
            return;
        };
        conn.statuses.1 = asked;
        if let Some(row) = self.rows.get_mut(&session) {
            row.running = status.running;
            row.ended = status.last_ended;
            row.queued = status.queued;
            self.touch(session);
        }
    }

    /// `session`'s worker is gone: nothing runs or waits in it any more.
    pub(super) fn stopped(&mut self, session: SessionId) {
        if let Some(row) = self.rows.get_mut(&session) {
            row.running = None;
            row.queued = 0;
        }
        self.touch(session);
    }

    /// Brings `session`'s index entry and searchable text up to its log.
    /// One update of a session runs at a time: one asked for meanwhile
    /// runs after it.
    pub(super) fn index_session(&mut self, session: SessionId) {
        if self.deleted.contains(&session) {
            return;
        }
        if let Some(indexing) = self.indexing.get_mut(&session) {
            indexing.again = true;
            return;
        }
        let (root, index, msgs) = (self.root.clone(), self.index.clone(), self.msgs.clone());
        let task = tokio::spawn(async move {
            let updated = async {
                let store = store_sqlite::SqliteEventStore::open(
                    &root,
                    session,
                    store_sqlite::Access::Reader,
                )
                .map_err(|e| e.to_string())?;
                store_sqlite::update_session(&store, &*index)
                    .await
                    .map_err(|e| e.to_string())
            };
            if let Err(e) = updated.await {
                log(&format!("indexing {}: {e}", hex(&session.0)));
            }
            let _ = msgs.send(Msg::Indexed(session));
        });
        self.indexing
            .insert(session, Indexing { again: false, task });
    }

    /// An update of `session`'s index finished.
    pub(super) fn indexed(&mut self, session: SessionId) {
        if self.indexing.remove(&session).is_some_and(|i| i.again) {
            self.index_session(session);
        }
    }

    // ------------------------------------------------------------ requests

    /// A client drives a live session.
    pub(super) fn command(
        &self,
        (peer, id): (u64, u32),
        session: SessionId,
        command: SessionCommand,
    ) {
        let Some(link) = self.link(session).cloned() else {
            return self.replied(
                peer,
                id,
                Reply::Refused(Refusal::new(
                    Refused::SessionNotLive,
                    "the session is not live",
                )),
            );
        };
        let request = match command {
            SessionCommand::Prompt { id, content } => WorkerRequest::Prompt { id, content },
            SessionCommand::Steer { turn, content } => WorkerRequest::Steer { turn, content },
            SessionCommand::Cancel { turn } => WorkerRequest::Cancel { turn },
            SessionCommand::Abort => WorkerRequest::Abort,
            SessionCommand::SetConfig { id, value } => WorkerRequest::SetConfig { id, value },
            SessionCommand::Shutdown => WorkerRequest::Shutdown,
        };
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            let reply = match link.call(request).await {
                Ok(reply) => commanded(reply),
                Err(CallError::Worker(e)) => Reply::Refused(refusal(e)),
                Err(CallError::Gone) => Reply::Refused(Refusal::new(
                    Refused::WorkerGone,
                    "the session's worker is gone",
                )),
                Err(CallError::TimedOut(after)) => Reply::Refused(super::front::silent(after)),
            };
            let _ = msgs.send(Msg::Replied { peer, id, reply });
        });
    }

    /// The command line of the host's agent `name`.
    pub(super) fn agent_command(&self, name: &str) -> Result<Vec<String>, Refusal> {
        if let Some(agent) = self.config.agents.get(name) {
            return Ok(agent.command.clone());
        }
        let known: Vec<&str> = self.config.agents.keys().map(String::as_str).collect();
        Err(Refusal::new(
            Refused::NoSuchAgent {
                agent: name.to_owned(),
            },
            format!("no agent {name}; this host has: {}", known.join(", ")),
        ))
    }

    /// Lists the sessions the agent keeps itself, each with the session
    /// it already is here if it was imported.
    pub(super) fn importable(
        &self,
        (peer, id): (u64, u32),
        agent: String,
        only: Option<String>,
    ) -> Result<(), Refusal> {
        let command = self.agent_command(&agent)?;
        if let Some(path) = &only {
            let dir = PathBuf::from(path);
            if !dir.is_absolute() || !dir.is_dir() {
                let detail = format!("{path} is not a directory of this host");
                return Err(Refusal::new(
                    Refused::NotADirectory { path: path.clone() },
                    detail,
                ));
            }
        }
        let (index, msgs) = (self.index.clone(), self.msgs.clone());
        let worker = self.settings.worker.clone();
        let root = self.root.path().to_owned();
        tokio::spawn(async move {
            let listed = crate::launch::list(&worker, &root, only.as_deref(), &command).await;
            let reply = match listed {
                Ok(Listing::Listed { sessions, complete }) => match index.sessions().await {
                    Ok(entries) => Reply::Importable {
                        sessions: importable(&agent, sessions, &entries),
                        complete,
                    },
                    Err(e) => Reply::Refused(Refusal::other(format!(
                        "the host's index cannot be read: {e}"
                    ))),
                },
                Ok(Listing::Unsupported) => Reply::Refused(Refusal::new(
                    Refused::NoListing,
                    format!("{agent} does not list the sessions it keeps"),
                )),
                Ok(Listing::Failed(why)) | Err(why) => {
                    Reply::Refused(Refusal::new(Refused::Agent, why))
                }
            };
            let _ = msgs.send(Msg::Replied { peer, id, reply });
        });
        Ok(())
    }

    /// A client imports a session its agent keeps: [`Reply::Created`] once
    /// it is live, or at once with the session it already is. One import
    /// of a session runs at a time, and the index's binding, written
    /// before the import ends, turns away any later one.
    pub(super) fn import(
        &mut self,
        (peer, id): (u64, u32),
        agent: String,
        agent_session: String,
        only: Option<String>,
    ) -> Result<(), Refusal> {
        // A new session, as one a client creates: it needs no scan of the
        // live workers first.
        let command = self.agent_command(&agent)?;
        let key = (agent.clone(), agent_session.clone());
        if let Some(&session) = self.imported.get(&key) {
            self.reply(peer, id, Reply::Created { session });
            return Ok(());
        }
        if !self.importing.insert(key.clone()) {
            return Err(Refusal::new(
                Refused::SessionStarting,
                "it is being imported already",
            ));
        }
        let launch = Launch {
            root: self.root.path().to_owned(),
            worker: self.settings.worker.clone(),
            session: SessionId::from_v7(now_ms(), random()),
            agent,
            command,
            parent: None,
            budget: None,
            run: None,
            hc: self.config.terminal.hc.clone(),
        };
        let (root, index, msgs) = (self.root.clone(), self.index.clone(), self.msgs.clone());
        tokio::spawn(async move {
            let found = find(&launch, (&agent_session, only), &root, &index).await;
            let _ = msgs.send(Msg::ImportFound(Box::new(ImportFound {
                to: (peer, id),
                key,
                launch,
                found,
            })));
        });
        Ok(())
    }

    /// The agent's session to import was found: where it works is
    /// reserved against a land or discard, then admitted (refused if one
    /// under way holds it), and only then imported.
    pub(super) fn import_found(&mut self, found: ImportFound) {
        let ImportFound {
            to: (peer, id),
            key,
            launch,
            found,
        } = found;
        let listed = match found {
            Ok(Found::Listed(listed)) => listed,
            Ok(Found::Already(session)) => {
                self.importing.remove(&key);
                return self.reply(peer, id, Reply::Created { session });
            }
            Err(why) => {
                self.importing.remove(&key);
                return self.reply(peer, id, Reply::Refused(why));
            }
        };
        let uses = self.admit_import(launch.session, &listed);
        let (root, index, msgs) = (self.root.clone(), self.index.clone(), self.msgs.clone());
        let closing = self.closing_dirs.clone();
        tokio::spawn(async move {
            let admitted =
                tokio::task::spawn_blocking(move || super::admit_present(&closing, &uses))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|admitted| admitted)
                    .map_err(|why| Refusal::new(Refused::WorkspaceShared, why));
            let done = match admitted {
                Ok(()) => import(&launch, &listed, &root, &index).await,
                Err(why) => Err(why),
            };
            let _ = msgs.send(Msg::Imported(Box::new(ImportEnded {
                to: (peer, id),
                key,
                launch,
                done,
            })));
        });
    }

    /// Reserves where the agent's session `listed` works for the import
    /// making `session`: what to admit.
    fn admit_import(&mut self, session: SessionId, listed: &AgentSession) -> Vec<PathBuf> {
        let uses: Vec<PathBuf> = std::iter::once(&listed.cwd)
            .chain(&listed.dirs)
            .map(PathBuf::from)
            .collect();
        self.admitted.insert(session, uses.clone());
        uses
    }

    /// An import ended: the session it made starts, as a resumed one does,
    /// its reservation passing to it in the same step.
    pub(super) fn imported(&mut self, ended: ImportEnded) {
        let ImportEnded {
            to: (peer, id),
            key,
            launch,
            done,
        } = ended;
        self.importing.remove(&key);
        self.admitted.remove(&launch.session);
        let origin = match done {
            Ok(origin) => origin,
            Err(why) => return self.reply(peer, id, Reply::Refused(why)),
        };
        let session = launch.session;
        self.imported.insert(key, session);
        self.members.insert(session, Member::from_origin(&origin));
        self.appeared(session, origin.created_at);
        let me = self.me(session);
        self.spawning.insert(
            session,
            Spawning {
                to: To::Client {
                    peer,
                    id,
                    resume: false,
                },
                caller: me,
                prompt: Vec::new(),
                mode: None,
                prompt_id: PromptId(random()),
                root: me,
                deadline: Instant::now() + self.settings.launch_timeout,
                attempt: super::Attempt::default(),
                shell: super::companions::ShellPlan::Skip,
            },
        );
        self.launch(launch, Where::Ready(origin.workspace));
    }

    /// A client starts a session: [`Reply::Created`] once it is live and
    /// its prompt sent.
    ///
    /// Unlike an agent's spawn it need not wait for the start's barrier: a
    /// root session holds nothing and counts against no tree.
    pub(super) fn create(
        &mut self,
        (peer, id): (u64, u32),
        new: NewSession,
    ) -> Result<(), Refusal> {
        let session = new.session;
        if self.starting(session) {
            return Err(Refusal::new(
                Refused::SessionStarting,
                "it is starting already: it shows once it runs",
            ));
        }
        if self.members.contains_key(&session) || self.root.session_path(session).exists() {
            // Asked again by a client that lost the answer, or whose start
            // failed after the session was made: made once, and its first
            // prompt, under the client's ID, taken at most once.
            if new.prompt.is_empty() {
                self.replied(peer, id, Reply::Created { session });
                return Ok(());
            }
            let link = self.link(session).cloned();
            // A worker that may still write its log: whether the prompt is
            // in it is not settled by reading it now.
            let writing = link.is_none()
                && (self.conns.contains_key(&session) || self.unresponsive.contains_key(&session));
            let (root, msgs) = (self.root.clone(), self.msgs.clone());
            tokio::spawn(async move {
                let reply = created_again(&root, link, writing, new).await;
                let _ = msgs.send(Msg::Replied { peer, id, reply });
            });
            return Ok(());
        }
        let command = self.agent_command(&new.agent)?;
        let (mode, source, base) = match new.place {
            Place::Directory { path } => {
                let dir = PathBuf::from(&path);
                if !dir.is_absolute() || !dir.is_dir() {
                    let detail = format!("{path} is not a directory of this host");
                    return Err(Refusal::new(Refused::NotADirectory { path }, detail));
                }
                (WorkspaceMode::Direct, dir, None)
            }
            Place::Worktree { repo, base } => {
                let source = self.config.repo(&repo).ok_or_else(|| {
                    let detail =
                        format!("no repository {repo}: not an alias here, nor an absolute path");
                    Refusal::new(Refused::NoSuchRepository { repo: repo.clone() }, detail)
                })?;
                (WorkspaceMode::Worktree, source, base)
            }
        };
        let launch = Launch {
            root: self.root.path().to_owned(),
            worker: self.settings.worker.clone(),
            session,
            agent: new.agent,
            command,
            parent: None,
            budget: None,
            run: None,
            hc: self.config.terminal.hc.clone(),
        };
        let me = self.me(session);
        self.spawning.insert(
            session,
            Spawning {
                to: To::Client {
                    peer,
                    id,
                    resume: false,
                },
                caller: me,
                prompt: new.prompt,
                mode: new.mode.map(collab::Mode::Required),
                prompt_id: new.prompt_id,
                root: me,
                deadline: Instant::now() + self.settings.launch_timeout,
                attempt: super::Attempt::default(),
                shell: super::companions::ShellPlan::Provide(new.shell),
            },
        );
        self.launch(
            launch,
            Where::Plan(Plan {
                session,
                mode,
                source,
                base,
            }),
        );
        Ok(())
    }

    /// A client starts a dead session's worker again, in the workspace it
    /// had: [`Reply::Done`] once it is live.
    pub(super) fn resume(
        &mut self,
        (peer, id): (u64, u32),
        session: SessionId,
    ) -> Result<(), Refusal> {
        if !self.scanned {
            return Err(Refusal::new(
                Refused::HostStarting,
                "the host is still looking for its live workers; retry",
            ));
        }
        let member = self
            .members
            .get(&session)
            .ok_or_else(|| Refusal::new(Refused::NoSuchSession, "no such session"))?;
        if let Some(reserved) = self.reserved.get(&session) {
            return Err(reserved.refusal());
        }
        if self.starting(session) {
            return Err(Refusal::new(
                Refused::SessionStarting,
                "it is starting already",
            ));
        }
        if self.liveness(session) != Liveness::Dead || self.conns.contains_key(&session) {
            return Err(Refusal::new(Refused::SessionLive, "its worker is alive"));
        }
        if let Some(root) = self.root_of(session)
            && !self.admits(root)
        {
            return Err(Refusal::new(
                Refused::TreeFull,
                format!(
                    "its collaboration tree already has {} live sessions on this host",
                    super::TREE_QUOTA
                ),
            ));
        }
        let agent = self.config.agents.get(&member.agent).ok_or_else(|| {
            Refusal::new(
                Refused::NoSuchAgent {
                    agent: member.agent.clone(),
                },
                format!("its agent {} is no longer configured here", member.agent),
            )
        })?;
        let launch = Launch {
            root: self.root.path().to_owned(),
            worker: self.settings.worker.clone(),
            session,
            agent: member.agent.clone(),
            command: agent.command.clone(),
            parent: member.parent,
            budget: member.budget,
            run: member.run,
            hc: self.config.terminal.hc.clone(),
        };
        let workspace = member.workspace.clone();
        let root = self.root_of(session).unwrap_or(self.me(session));
        self.spawning.insert(
            session,
            Spawning {
                to: To::Client {
                    peer,
                    id,
                    resume: true,
                },
                caller: self.me(session),
                prompt: Vec::new(),
                mode: None,
                prompt_id: PromptId(random()),
                root,
                deadline: Instant::now() + self.settings.launch_timeout,
                attempt: super::Attempt::default(),
                shell: super::companions::ShellPlan::Skip,
            },
        );
        self.launch(launch, Where::Ready(workspace));
        Ok(())
    }

    /// A client deletes a session whose worker is dead: its log, its
    /// worker's log and a snapshot's directory. A worktree may hold the
    /// user's work and stays. Its blobs go with the next collection.
    pub(super) async fn delete(&mut self, session: SessionId) -> Reply {
        let Some(member) = self.members.get(&session) else {
            return Reply::Refused(Refusal::new(Refused::NoSuchSession, "no such session"));
        };
        if let Some(reserved) = self.reserved.get(&session) {
            return Reply::Refused(reserved.refusal());
        }
        // Until the workers alive have been found, any session may have one.
        if !self.ready() {
            return Reply::Refused(Refusal::new(
                Refused::SessionStarting,
                "the host is still finding its workers: ask again",
            ));
        }
        if self.starting(session) {
            return Reply::Refused(Refusal::new(
                Refused::SessionStarting,
                "a worker is starting on it: ask again once it runs",
            ));
        }
        if self.liveness(session) != Liveness::Dead || self.conns.contains_key(&session) {
            return Reply::Refused(Refusal::new(
                Refused::SessionLive,
                "it is live: shut it down first",
            ));
        }
        // Held while its files go: a worker takes it before opening the
        // log, so none starts on it meanwhile, and one starting is seen.
        let dir = self.workers_dir.clone();
        let claimed = tokio::task::spawn_blocking(move || {
            ipc_local::presence::Presence::claim(&dir, session)
        })
        .await;
        let Ok(Ok(_held)) = claimed else {
            return Reply::Refused(Refusal::new(
                Refused::SessionStarting,
                "a worker is starting on it: ask again once it runs",
            ));
        };
        // Its snapshot goes with it: not while another session, running
        // or not, works inside it, or a launch reads or works in it. It is
        // reserved first, where an import or a launch admitted after sees
        // it, until its directory is gone; one admitted before is among
        // its users.
        let snapshot = (member.workspace.mode == WorkspaceMode::Snapshot)
            .then(|| PathBuf::from(&member.workspace.path));
        if let Some(path) = &snapshot {
            self.closing_dirs
                .lock()
                .expect("closing dirs")
                .insert(session, path.clone());
            let refused = match self.users_of(session, &member.workspace.path).await {
                Ok(users) if users.is_empty() => None,
                Ok(users) => {
                    let named: Vec<String> = users.iter().map(|s| self.me(*s).text()).collect();
                    Some(Refusal::new(
                        Refused::SnapshotInUse,
                        format!(
                            "{} work inside its snapshot: delete them first",
                            named.join(", ")
                        ),
                    ))
                }
                Err(why) => Some(Refusal::other(why)),
            };
            if let Some(refused) = refused {
                self.unreserve_snapshot(session);
                return Reply::Refused(refused);
            }
        }
        match self.delete_files(session).await {
            Ok(()) => {}
            Err(refused) => {
                self.unreserve_snapshot(session);
                return Reply::Refused(refused);
            }
        }
        let worker_log = self
            .root
            .path()
            .join("logs")
            .join("workers")
            .join(format!("{}.log", hex(&session.0)));
        let _ = std::fs::remove_file(crate::launch::previous_log(&worker_log));
        let _ = std::fs::remove_file(worker_log);
        // Off the daemon's loop: no session works in it any more (see
        // `SnapshotInUse`), and its path is the deleted session's alone.
        // Reserved until it is gone.
        if let Some(path) = snapshot {
            let closing = self.closing_dirs.clone();
            tokio::task::spawn_blocking(move || {
                remove_snapshot(&path);
                closing.lock().expect("closing dirs").remove(&session);
            });
        }
        let run = self.members.remove(&session).and_then(|m| m.run);
        self.rows.remove(&session);
        self.dead.remove(&session);
        self.touch(session);
        self.collect_garbage();
        if let Some(run) = run {
            self.member_deleted(run).await;
        }
        Reply::Done
    }

    /// A deletion refused after its snapshot was reserved lets go of it.
    fn unreserve_snapshot(&self, session: SessionId) {
        self.closing_dirs
            .lock()
            .expect("closing dirs")
            .remove(&session);
    }

    /// A deleted session's index entry and log go, in that order: if the
    /// index cannot let go of it, nothing is deleted.
    async fn delete_files(&mut self, session: SessionId) -> Result<(), Refusal> {
        // An update of its index under way finishes first, so that it
        // cannot put the session back once it is gone.
        if let Some(indexing) = self.indexing.remove(&session) {
            let _ = indexing.task.await;
        }
        // Out of the index first: if that fails, nothing is deleted.
        match self.index.remove_session(session).await {
            Ok(()) | Err(PortError::NotFound) => {}
            Err(e) => {
                return Err(Refusal::other(format!(
                    "its index entry cannot be removed: {e}"
                )));
            }
        }
        self.deleted.insert(session);
        self.imported.retain(|_, s| *s != session);
        self.delivered
            .retain(|(caller, target), _| caller.session != session && *target != session);
        // A reader (a client being sent its events) holds the log a moment;
        // on Windows it cannot be removed until it lets go.
        let tried = Instant::now();
        while let Err(e) = self.root.remove_session(session) {
            if tried.elapsed() >= LOG_HELD {
                // At the next start the index is caught up with the log kept.
                return Err(Refusal::other(format!("its log cannot be removed: {e}")));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(())
    }

    /// The sessions other than `session` working in `dir` or inside it:
    /// those known, running or not, and launches reading or working there.
    async fn users_of(&self, session: SessionId, dir: &str) -> Result<Vec<SessionId>, String> {
        let paths = self.workers_besides(session);
        let dir = PathBuf::from(dir);
        let mut users = tokio::task::spawn_blocking(move || collie_config::inside(&dir, &paths))
            .await
            .map_err(|e| e.to_string())
            .and_then(|found| found)
            .map_err(|e| format!("its snapshot's users could not be found: {e}"))?;
        users.sort_unstable();
        users.dedup();
        Ok(users)
    }

    /// A client searches the host's sessions.
    pub(super) fn search(&self, (peer, id): (u64, u32), query: String, limit: u32) {
        let (index, msgs) = (self.index.clone(), self.msgs.clone());
        tokio::spawn(async move {
            let reply = match index.search(&query, limit.min(200)).await {
                Ok(hits) => Reply::Hits(
                    hits.into_iter()
                        .map(|h| SearchHit {
                            session: h.session,
                            message: h.message,
                            snippet: h.snippet,
                        })
                        .collect(),
                ),
                Err(e) => Reply::Refused(Refusal::new(
                    Refused::SearchFailed,
                    format!("the search failed: {e}"),
                )),
            };
            let _ = msgs.send(Msg::Replied { peer, id, reply });
        });
    }
}

/// Sends `items` to `conn` in parts, as `notice` makes each.
fn send_pages<T: serde::Serialize>(
    conn: &PeerConn,
    items: Vec<T>,
    notice: impl Fn(u32, Vec<T>, bool) -> Notice,
) {
    let pages = core_schema::control::pages(items);
    let count = pages.len();
    for (part, page) in (0_u32..).zip(pages) {
        let last = part as usize + 1 == count;
        conn.send(Control::Notice(notice(part, page, last)));
    }
}

/// How long a delete waits for readers of a session's log to let go.
const LOG_HELD: Duration = Duration::from_secs(3);

/// An update of a session's index under way.
pub(super) struct Indexing {
    /// Another is asked for once it is done.
    pub(super) again: bool,
    pub(super) task: tokio::task::JoinHandle<()>,
}

/// Removes a snapshot's worktree, or at least its directory.
pub(super) fn remove_snapshot(path: &std::path::Path) {
    match vcs::discard(path) {
        Ok(None) => {}
        Ok(Some(refused)) => log(&format!(
            "removing snapshot {}: {refused}; its directory was deleted",
            path.display()
        )),
        Err(e) => log(&format!("removing snapshot {}: {e}", path.display())),
    }
}

/// What a client is told of the worker's answer to its command: the wire
/// carries only what a command can come to, never the worker's own IPC.
fn commanded(reply: WorkerReply) -> Reply {
    match reply {
        WorkerReply::PromptAccepted { turn } | WorkerReply::SteerAccepted { turn } => Reply::Turn {
            turn,
            queued: false,
        },
        WorkerReply::PromptQueued { turn_target } | WorkerReply::SteerQueued { turn_target } => {
            Reply::Turn {
                turn: turn_target,
                queued: true,
            }
        }
        WorkerReply::CancelSent
        | WorkerReply::ConfigSet
        | WorkerReply::ShuttingDown
        | WorkerReply::Done => Reply::Done,
        other @ (WorkerReply::CaughtUp { .. }
        | WorkerReply::Resolved
        | WorkerReply::Coordination(_)
        | WorkerReply::Status(_)) => Reply::Refused(Refusal::other(format!(
            "the worker answered a command with {other:?}"
        ))),
    }
}

/// A worker's refusal of a command, as a client is told it.
fn refusal(error: WorkerError) -> Refusal {
    match error {
        WorkerError::NotRunning => {
            Refusal::new(Refused::TurnNotRunning, "that turn is not running")
        }
        WorkerError::Agent(detail) => Refusal::new(Refused::Agent, detail),
        WorkerError::Refused(detail) => Refusal::other(detail),
        // Only an approval's decision comes to these, never a command.
        other @ (WorkerError::Stale | WorkerError::AlreadyResolved | WorkerError::NotFound) => {
            Refusal::other(format!("the worker refused a command with {other:?}"))
        }
    }
}

/// What a client asks to import, found: `key` is the agent and its
/// session, `to` the client's request, and `launch` makes the session.
#[derive(Debug)]
pub(super) struct ImportFound {
    to: (u64, u32),
    key: (String, String),
    launch: Launch,
    found: Result<Found, Refusal>,
}

/// What an agent's session to import is here.
#[derive(Debug)]
pub(super) enum Found {
    /// The session already made of it.
    Already(SessionId),
    /// Not made yet: as the agent lists it.
    Listed(AgentSession),
}

/// An import that ended: on success, the log of the session it made,
/// now in the store and the index; `launch` starts it.
#[derive(Debug)]
pub(super) struct ImportEnded {
    to: (u64, u32),
    key: (String, String),
    launch: Launch,
    done: Result<Box<core_ports::SessionOrigin>, Refusal>,
}

/// Makes `launch.session` of the agent's session `agent_session`, as the
/// agent lists it on this host: where it works, what it is called and its
/// further directories are the listing's, never a client's.
/// What the agent keeps as `agent_session`: the session already made of
/// it here, or its listing.
async fn find(
    launch: &Launch,
    (agent_session, only): (&str, Option<String>),
    root: &store_sqlite::StoreRoot,
    index: &store_sqlite::SqliteIndexStore,
) -> Result<Found, Refusal> {
    let unreadable = |e: PortError| Refusal::other(format!("the host's index cannot be read: {e}"));
    let entries = index.sessions().await.map_err(unreadable)?;
    if let Some(entry) = entries
        .iter()
        .find(|e| e.agent == launch.agent && e.agent_session.as_deref() == Some(agent_session))
    {
        return Ok(Found::Already(entry.id));
    }
    let agent = &launch.agent;
    // Checked against the agent's own listing, narrowed as the client's
    // was: a session past a whole listing's cap is in its directory's.
    let listed = match crate::launch::list(
        &launch.worker,
        root.path(),
        only.as_deref(),
        &launch.command,
    )
    .await
    {
        Ok(Listing::Listed { sessions, complete }) => sessions
            .into_iter()
            .find(|s| s.id == agent_session)
            .ok_or_else(|| {
                let detail = if complete {
                    format!("{agent} keeps no session {agent_session}")
                } else {
                    format!("{agent} keeps too many sessions to find {agent_session} among them")
                };
                Refusal::new(Refused::NoSuchSession, detail)
            })?,
        Ok(Listing::Unsupported) => {
            return Err(Refusal::new(
                Refused::NoListing,
                format!("{agent} does not list the sessions it keeps"),
            ));
        }
        Ok(Listing::Failed(why)) | Err(why) => return Err(Refusal::new(Refused::Agent, why)),
    };
    if !PathBuf::from(&listed.cwd).is_dir() {
        let detail = format!("{} is not a directory of this host", listed.cwd);
        return Err(Refusal::new(
            Refused::NotADirectory { path: listed.cwd },
            detail,
        ));
    }
    Ok(Found::Listed(listed))
}

/// Imports the agent's session `listed`, admitted, as `launch`'s session.
async fn import(
    launch: &Launch,
    listed: &AgentSession,
    root: &store_sqlite::StoreRoot,
    index: &store_sqlite::SqliteIndexStore,
) -> Result<Box<core_ports::SessionOrigin>, Refusal> {
    crate::launch::import(launch, listed)
        .await
        .map_err(|why| Refusal::new(Refused::Agent, why))?;
    let store =
        store_sqlite::SqliteEventStore::open(root, launch.session, store_sqlite::Access::Reader)
            .map_err(|e| Refusal::other(format!("the imported log cannot be read: {e}")))?;
    // Indexed before the answer, so a second import finds it bound.
    if let Err(e) = store_sqlite::update_session(&store, index).await {
        log(&format!("indexing {}: {e}", hex(&launch.session.0)));
    }
    Ok(Box::new(store.origin().clone()))
}

/// `agent`'s listed sessions, each with the session here bound to it.
fn importable(agent: &str, listed: Vec<AgentSession>, entries: &[SessionEntry]) -> Vec<Importable> {
    let bound: std::collections::BTreeMap<&str, SessionId> = entries
        .iter()
        .filter(|e| e.agent == agent)
        .filter_map(|e| Some((e.agent_session.as_deref()?, e.id)))
        .collect();
    listed
        .into_iter()
        .map(|session| Importable {
            imported: bound.get(session.id.as_str()).copied(),
            session,
        })
        .collect()
}

/// The answer to a Create asked again of a session made already, as its
/// log says of its first prompt: taken, it was created; dropped by an
/// abort, refused, its text to be sent anew; not there, sent now through
/// `link`, the agent ready and in the mode asked for, else refused,
/// saying whether a worker (`writing`) may yet take it.
async fn created_again(
    root: &store_sqlite::StoreRoot,
    link: Option<crate::link::Link>,
    writing: bool,
    new: NewSession,
) -> Reply {
    let session = new.session;
    let refused = |detail: String| Reply::Refused(Refusal::new(Refused::LaunchFailed, detail));
    let logged = match collab::Log::open(root, session) {
        Ok(log) => log.prompt(new.prompt_id).await,
        Err(why) => Err(why),
    };
    match logged {
        Ok(Some(collab::Prompted::Taken)) => Reply::Created { session },
        Ok(Some(collab::Prompted::Dropped)) => refused(
            "it was made, and an abort dropped its first prompt: edit it as new to send it"
                .to_owned(),
        ),
        Ok(None) => match link {
            Some(link) => {
                let mode = new.mode.map(collab::Mode::Required);
                match collab::start(&link, mode, new.prompt, new.prompt_id).await {
                    Ok(_) => Reply::Created { session },
                    Err(why) => refused(format!(
                        "it runs, but its first prompt was not taken: {why}"
                    )),
                }
            }
            None if writing => refused(
                "its worker does not answer: whether its first prompt was taken is not known \
                 yet; try again later"
                    .to_owned(),
            ),
            None => refused(
                "it was made, but no worker runs it and its first prompt was never taken: \
                 resume it, or edit it as new"
                    .to_owned(),
            ),
        },
        Err(why) => refused(format!(
            "whether its first prompt was taken cannot be read ({why}); try again later"
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use core_schema::collab::WorkspaceMode;
    use core_schema::control::AgentSession;
    use core_schema::ids::{DeviceId, SessionId};

    use core_schema::control::{Refused, Reply};

    use super::super::{Member, Settings, admit, admit_present, open};

    /// Whichever of an import and a discard of the worktree it works in
    /// is admitted first, the other is refused: an import reserves where
    /// it works before it begins, its other folders too.
    #[tokio::test]
    async fn an_import_and_a_close_of_where_it_works_never_both_go() {
        let dir = tempfile::tempdir().unwrap();
        let (reports, _heard) = tokio::sync::mpsc::unbounded_channel();
        let settings = Settings {
            host: DeviceId::from_static("d1"),
            root: dir.path().join("data"),
            scan_every: Duration::from_secs(3600),
            worker: PathBuf::from("acp-worker"),
            launch_timeout: Duration::from_secs(1),
        };
        let mut daemon = open(testkit::MemWorkerIpc::default(), settings, reports)
            .await
            .unwrap();
        let tree = dir.path().join("tree");
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        std::fs::create_dir(&elsewhere).unwrap();
        let closing = SessionId([1; 16]);
        let mut origin = testkit::contract::origin(closing);
        origin.workspace.mode = WorkspaceMode::Worktree;
        origin.workspace.path = tree.to_string_lossy().into_owned();
        daemon.members.insert(closing, Member::from_origin(&origin));
        // It works elsewhere, and in the worktree as another folder.
        let listed = AgentSession {
            id: "a".to_owned(),
            cwd: elsewhere.to_string_lossy().into_owned(),
            title: None,
            updated: None,
            dirs: vec![tree.join("sub").to_string_lossy().into_owned()],
        };

        // The import first: a close begun after finds it working there.
        let first = SessionId([2; 16]);
        let uses = daemon.admit_import(first, &listed);
        assert_eq!(admit(&daemon.closing_dirs, &uses), Ok(()));
        let others = daemon.workers_besides(closing);
        assert_eq!(collie_config::inside(&tree, &others), Ok(vec![first]));
        daemon.admitted.remove(&first);
        assert_eq!(
            collie_config::inside(&tree, &daemon.workers_besides(closing)),
            Ok(Vec::new())
        );

        // The close first: an import admitted after is refused.
        daemon
            .closing_dirs
            .lock()
            .unwrap()
            .insert(closing, tree.clone());
        let uses = daemon.admit_import(SessionId([3; 16]), &listed);
        assert!(admit(&daemon.closing_dirs, &uses).is_err());
        let only_elsewhere = [elsewhere];
        assert_eq!(admit(&daemon.closing_dirs, &only_elsewhere), Ok(()));
    }

    /// A snapshot being deleted is reserved where imports see it, until
    /// its directory is gone; a deletion refused lets go of it at once;
    /// an import listed before the snapshot went finds it gone.
    #[tokio::test]
    async fn a_snapshot_deleted_is_reserved_until_it_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let (reports, _heard) = tokio::sync::mpsc::unbounded_channel();
        let settings = Settings {
            host: DeviceId::from_static("d1"),
            root: dir.path().join("data"),
            scan_every: Duration::from_secs(3600),
            worker: PathBuf::from("acp-worker"),
            launch_timeout: Duration::from_secs(1),
        };
        let mut daemon = open(testkit::MemWorkerIpc::default(), settings, reports)
            .await
            .unwrap();
        daemon.scanned = true;
        let snapshot = dir.path().join("snapshot");
        std::fs::create_dir_all(snapshot.join("sub")).unwrap();
        let session = SessionId([1; 16]);
        let mut origin = testkit::contract::origin(session);
        origin.workspace.mode = WorkspaceMode::Snapshot;
        origin.workspace.path = snapshot.to_string_lossy().into_owned();
        daemon.members.insert(session, Member::from_origin(&origin));
        let listed = AgentSession {
            id: "a".to_owned(),
            cwd: snapshot.join("sub").to_string_lossy().into_owned(),
            title: None,
            updated: None,
            dirs: Vec::new(),
        };

        // An import admitted first works inside it: refused, and the
        // snapshot is not left reserved.
        let importing = SessionId([2; 16]);
        let uses = daemon.admit_import(importing, &listed);
        let Reply::Refused(why) = daemon.delete(session).await else {
            panic!("deleted under an import");
        };
        assert_eq!(why.why, Refused::SnapshotInUse, "{}", why.detail);
        assert!(daemon.closing_dirs.lock().unwrap().is_empty());
        daemon.admitted.remove(&importing);

        // Deleted: reserved until its directory is gone, then let go.
        assert_eq!(daemon.delete(session).await, Reply::Done);
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while !daemon.closing_dirs.lock().unwrap().is_empty() {
            assert!(snapshot.exists(), "let go of before its directory was gone");
            assert!(std::time::Instant::now() < until, "never let go of");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!snapshot.exists());
        // The import listed before it went: no reservation stops it, and
        // the folder it would work in is gone.
        let refused = admit_present(&daemon.closing_dirs, &uses).unwrap_err();
        assert!(refused.contains("no longer there"), "{refused}");
    }

    /// A log for a session made, holding `events` as its first.
    async fn logged(
        root: &store_sqlite::StoreRoot,
        session: SessionId,
        events: Vec<core_schema::event::Event>,
    ) {
        let log = store_sqlite::SqliteEventStore::create(root, &testkit::contract::origin(session))
            .unwrap();
        let n = events.len() as u64;
        let written = events
            .into_iter()
            .zip(1..)
            .map(|(event, seq)| core_schema::event::Persisted {
                created_seq: core_schema::ids::Seq(seq),
                updated_seq: core_schema::ids::Seq(seq),
                event,
            })
            .collect();
        let meta = core_ports::SessionMeta {
            fence_epoch: core_schema::ids::FenceEpoch(1),
            acp_version: 2,
            agent_session: None,
            next_seq: core_schema::ids::Seq(n + 1),
            turn: core_schema::ids::TurnId(0),
            updated_at: core_schema::ids::UnixMillis(1),
        };
        core_ports::EventStore::write(&log, written, meta)
            .await
            .unwrap();
    }

    /// A Create asked again of a session made, its worker not there, is
    /// answered as its log says of the first prompt: taken, created;
    /// dropped, refused; not there, refused, as never taken or (a worker
    /// may still write it) not known yet; never created unless taken.
    #[tokio::test]
    async fn a_create_asked_again_is_answered_as_the_log_says() {
        use core_schema::control::{NewSession, Place};
        use core_schema::event::{Event, PromptQueued};
        use core_schema::ids::{PromptId, TurnId};

        let dir = tempfile::tempdir().unwrap();
        let root = store_sqlite::StoreRoot::new(dir.path().to_owned());
        let id = PromptId([7; 16]);
        let new = |session| NewSession {
            session,
            agent: "echo".to_owned(),
            place: Place::Directory {
                path: "/".to_owned(),
            },
            mode: None,
            prompt: crate::collab::text("hello"),
            prompt_id: id,
            shell: None,
        };
        let (taken, dropped, absent) = (SessionId([1; 16]), SessionId([2; 16]), SessionId([3; 16]));
        logged(
            &root,
            taken,
            vec![Event::PromptQueued(PromptQueued {
                id,
                turn_target: TurnId(1),
                content: Vec::new(),
            })],
        )
        .await;
        logged(&root, dropped, vec![Event::PromptDropped(id)]).await;
        logged(&root, absent, Vec::new()).await;
        let detail = |reply: Reply| match reply {
            Reply::Refused(r) => r.detail,
            other => panic!("not refused: {other:?}"),
        };

        assert_eq!(
            super::created_again(&root, None, false, new(taken)).await,
            Reply::Created { session: taken }
        );
        assert!(
            detail(super::created_again(&root, None, false, new(dropped)).await)
                .contains("dropped")
        );
        assert!(
            detail(super::created_again(&root, None, false, new(absent)).await)
                .contains("never taken")
        );
        assert!(
            detail(super::created_again(&root, None, true, new(absent)).await)
                .contains("not known yet")
        );
        // A log that cannot be read settles nothing.
        assert!(
            detail(super::created_again(&root, None, false, new(SessionId([4; 16]))).await)
                .contains("cannot be read")
        );
    }

    /// While a session's first turn is set up, a Create asked again is
    /// refused as starting, never sent alongside it; once set up, it is
    /// answered.
    #[tokio::test]
    async fn a_create_asked_again_while_its_first_turn_is_set_up_waits() {
        use core_schema::control::{NewSession, Place};

        let dir = tempfile::tempdir().unwrap();
        let (reports, _heard) = tokio::sync::mpsc::unbounded_channel();
        let settings = Settings {
            host: DeviceId::from_static("d1"),
            root: dir.path().join("data"),
            scan_every: Duration::from_secs(3600),
            worker: PathBuf::from("acp-worker"),
            launch_timeout: Duration::from_secs(1),
        };
        let mut daemon = open(testkit::MemWorkerIpc::default(), settings, reports)
            .await
            .unwrap();
        let session = SessionId([5; 16]);
        let new = NewSession {
            session,
            agent: "echo".to_owned(),
            place: Place::Directory {
                path: "/".to_owned(),
            },
            mode: None,
            prompt: Vec::new(),
            prompt_id: core_schema::ids::PromptId([1; 16]),
            shell: None,
        };
        daemon.setting_up.insert(session);
        let refused = daemon.create((7, 1), new.clone()).unwrap_err();
        assert_eq!(refused.why, Refused::SessionStarting);
        daemon.handle(super::super::Msg::SetUp(session)).await;
        assert!(!daemon.starting(session));
    }
}
