//! Clients on the host's own computer (the desktop): one stream each, over
//! the same-user endpoint, for the lifecycle of the host's sessions only.
//! What they show they read themselves, from the logs and the workers, so
//! they are never sent the Inbox or the approvals; they hear the agents
//! and the repository aliases, then [`Notice::Ready`] once the host
//! answers for every session.

use core_ports::{EventStore as _, WorkerIpc};
use core_schema::control::{Control, Notice, Refusal, Refused, Reply, Request};
use core_schema::event::{Persisted, user_title};
use core_schema::hex::hex;
use core_schema::ids::{Seq, SessionId};
use core_schema::worker::{WorkerReply, WorkerRequest};
use ipc_local::presence::{self, Found};
use store_sqlite::{Access, SqliteEventStore};
use tokio::sync::mpsc;

use super::{Daemon, LAUNCH_TIMEOUT, Msg, log};
use crate::launch;
use crate::link::CallError;

/// What a local client's stream reports to the daemon.
#[derive(Debug)]
pub(crate) enum LocalEvent {
    Connected(mpsc::UnboundedSender<Control>),
    Frame(Box<Control>),
    Gone(String),
}

/// The clients on this computer, by connection number (numbered with the
/// network's peers).
#[derive(Debug, Default)]
pub(super) struct Locals {
    pub(super) conns: std::collections::BTreeMap<u64, mpsc::UnboundedSender<Control>>,
    /// They were told the host is ready.
    told_ready: bool,
}

/// Why nothing else of a session may run now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reserved {
    /// It is being landed or discarded.
    Closing,
    /// A title is being written in its log.
    Renaming,
}

impl Reserved {
    pub(super) fn refusal(self) -> Refusal {
        Refusal::new(
            Refused::SessionBusy,
            match self {
                Self::Closing => "it is being landed or discarded",
                Self::Renaming => "it is being renamed",
            },
        )
    }
}

impl<I> Daemon<I>
where
    I: WorkerIpc + Clone + Send + Sync + 'static,
    I::Stream: 'static,
{
    pub(super) async fn local_event(&mut self, id: u64, event: LocalEvent) {
        match event {
            LocalEvent::Connected(tx) => {
                let _ = tx.send(Control::Notice(Notice::Agents(
                    self.config.agents.keys().cloned().collect(),
                )));
                let _ = tx.send(Control::Notice(Notice::Repos(
                    self.config.repos.keys().cloned().collect(),
                )));
                if self.locals.told_ready {
                    let _ = tx.send(Control::Notice(Notice::Ready));
                }
                self.locals.conns.insert(id, tx);
            }
            LocalEvent::Frame(frame) => match *frame {
                Control::Request { id: call, body } => self.local_request((id, call), body).await,
                // A local client answers nothing and tells nothing.
                Control::Reply { .. } | Control::Notice(_) => {}
            },
            LocalEvent::Gone(why) => {
                if self.locals.conns.remove(&id).is_some() && why != "closed" {
                    log(&format!("a local client left: {why}"));
                }
            }
        }
    }

    /// Once the host answers for every session, the local clients hear it.
    pub(super) fn tell_ready(&mut self) {
        if self.locals.told_ready || !self.ready() {
            return;
        }
        self.locals.told_ready = true;
        for tx in self.locals.conns.values() {
            let _ = tx.send(Control::Notice(Notice::Ready));
        }
    }

    async fn local_request(&mut self, (peer, id): (u64, u32), body: Request) {
        match body {
            Request::Create(_)
            | Request::Resume { .. }
            | Request::Delete { .. }
            | Request::RetryShellCleanup { .. }
            | Request::LookUpShellCleanup { .. }
            | Request::Importable { .. }
            | Request::Import { .. }
            | Request::Rename { .. }
            | Request::OpenShell { .. } => {
                // Every one of these is the lifecycle's.
                if let Some(other) = self.lifecycle((peer, id), body).await {
                    debug_assert!(false, "{other:?} is not the lifecycle's");
                }
            }
            _ => self.reply(
                peer,
                id,
                Reply::Refused(Refusal::new(
                    Refused::NotServed,
                    "not served to a client on this computer",
                )),
            ),
        }
    }

    /// A client names a session: its worker writes it if it runs, a
    /// one-shot one if not (also if the worker goes before answering).
    /// [`Reply::Done`] once the log holds it.
    pub(super) fn rename(
        &mut self,
        (peer, id): (u64, u32),
        session: SessionId,
        title: Option<String>,
    ) -> Result<(), Refusal> {
        if let Some(typed) = &title
            && user_title(typed) != Ok(Some(typed.clone()))
        {
            let why = user_title(typed).err().unwrap_or_else(|| {
                "a title is trimmed and not empty; none takes it back".to_owned()
            });
            return Err(Refusal::new(Refused::BadTitle, why));
        }
        if !self.scanned {
            return Err(Refusal::new(
                Refused::HostStarting,
                "the host is still looking for its live workers; retry",
            ));
        }
        if !self.members.contains_key(&session) {
            return Err(Refusal::new(Refused::NoSuchSession, "no such session"));
        }
        if let Some(reserved) = self.reserved.get(&session) {
            return Err(reserved.refusal());
        }
        if self.starting(session) {
            return Err(Refusal::new(
                Refused::SessionStarting,
                "it is starting: rename it once it runs",
            ));
        }
        let link = self.link(session).cloned();
        if link.is_none() && self.conns.contains_key(&session) {
            return Err(Refusal::new(
                Refused::SessionStarting,
                "its worker is being reached: ask again",
            ));
        }
        self.reserved.insert(session, Reserved::Renaming);
        let job = Retitle {
            root: self.root.clone(),
            worker: self.settings.worker.clone(),
            workers: self.workers_dir.clone(),
            session,
            title,
        };
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            let mut wrote = Vec::new();
            let reply = match link {
                Some(link) => match link
                    .call(WorkerRequest::Retitle {
                        title: job.title.clone(),
                    })
                    .await
                {
                    Ok(WorkerReply::Done) => Reply::Done,
                    Ok(other) => {
                        Reply::Refused(Refusal::other(format!("the worker answered {other:?}")))
                    }
                    Err(CallError::Worker(e)) => {
                        Reply::Refused(Refusal::other(format!("the worker refused: {e:?}")))
                    }
                    // Gone before answering: written by then or not, the
                    // one-shot writes it once its presence is free.
                    Err(CallError::Gone) => job.once_free(&mut wrote).await,
                    // Alive but silent: its presence is not free to write.
                    Err(CallError::TimedOut(after)) => Reply::Refused(super::front::silent(after)),
                },
                None => job.once_free(&mut wrote).await,
            };
            let _ = msgs.send(Msg::Renamed { session, wrote });
            let _ = msgs.send(Msg::Replied { peer, id, reply });
        });
        Ok(())
    }

    /// Renaming `session` ended, having written `wrote` in its log.
    pub(super) fn renamed(&mut self, session: SessionId, wrote: &[Persisted]) {
        self.reserved.remove(&session);
        for persisted in wrote {
            self.inbox_event(session, persisted);
        }
    }
}

/// Writing a stopped session's title, off the daemon's loop.
struct Retitle {
    root: store_sqlite::StoreRoot,
    worker: std::path::PathBuf,
    workers: std::path::PathBuf,
    session: SessionId,
    title: Option<String>,
}

impl Retitle {
    /// Waits for no worker to hold the session (one that went is let go
    /// by the OS at once; one exiting, soon), then writes the title with
    /// `acp-worker retitle`, which claims the session itself: the events
    /// written go in `wrote`.
    async fn once_free(&self, wrote: &mut Vec<Persisted>) -> Reply {
        let deadline = tokio::time::Instant::now() + LAUNCH_TIMEOUT;
        loop {
            let (dir, session) = (self.workers.clone(), self.session);
            let found = tokio::task::spawn_blocking(move || presence::probe(&dir, session)).await;
            match found {
                Ok(Ok(Found::Dead { .. })) => break,
                Ok(Ok(_)) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
                Ok(Ok(_)) => {
                    return Reply::Refused(Refusal::new(
                        Refused::SessionLive,
                        "a worker holds it: rename it there, or stop it first",
                    ));
                }
                Ok(Err(e)) => return Reply::Refused(Refusal::other(e.to_string())),
                Err(e) => return Reply::Refused(Refusal::other(e.to_string())),
            }
        }
        match self.write(wrote).await {
            Ok(()) => Reply::Done,
            Err(why) => {
                log(&format!("renaming {}: {why}", hex(&self.session.0)));
                Reply::Refused(Refusal::other(why))
            }
        }
    }

    async fn write(&self, wrote: &mut Vec<Persisted>) -> Result<(), String> {
        let store = SqliteEventStore::open(&self.root, self.session, Access::Reader)
            .map_err(|e| format!("its log cannot be opened: {e}"))?;
        let before = store
            .max_updated_seq()
            .await
            .map_err(|e| format!("its log cannot be read: {e}"))?;
        launch::retitle(
            &self.worker,
            self.root.path(),
            self.session,
            self.title.as_deref(),
        )
        .await?;
        let log = store_sqlite::read_after(&store, before.unwrap_or(Seq(0)))
            .await
            .map_err(|e| format!("its log cannot be read: {e}"))?;
        wrote.extend(log);
        Ok(())
    }
}
