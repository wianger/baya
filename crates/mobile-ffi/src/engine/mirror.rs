//! The one writer of `mirror.db` (design §3): a thread of its own that
//! carries out what the engine asks in the order it asked, so a batch never
//! lands before an earlier one, and a read sees every write asked before it.
//!
//! How far a session's events reach without a gap moves only past batches
//! that committed after every earlier one: once a write of a session fails,
//! later batches of it are still kept but no longer move it, until the
//! session is read again (the sync then starts from there) or forgotten.
//! A process that dies with writes still queued loses only those, from the
//! end: what committed reaches no further than what was written.

use std::collections::BTreeSet;
use std::sync::mpsc;

use core_schema::event::Persisted;
use core_schema::ids::{DeviceId, Seq, SessionId};
use store_sqlite::Mirror;
use tokio::sync::mpsc::UnboundedSender;

use super::{Msg, log};

/// What the writer is asked to do.
enum Job {
    /// Reads a session: every event held, and how far they reach.
    Load {
        host: DeviceId,
        session: SessionId,
    },
    /// Keeps `events`; every event up to `through` has then been asked to
    /// be kept.
    Save {
        host: DeviceId,
        session: SessionId,
        events: Vec<Persisted>,
        through: Seq,
    },
    Forget {
        host: DeviceId,
        session: SessionId,
    },
    /// Forgets every session of `host` but those in `keep`.
    Retain {
        host: DeviceId,
        keep: BTreeSet<SessionId>,
    },
    /// Says when every earlier job is done.
    #[cfg(test)]
    Done(mpsc::Sender<()>),
}

/// What a read found.
pub(crate) struct Loaded {
    pub host: DeviceId,
    pub session: SessionId,
    /// The events held and how far they reach, or why they cannot be read.
    pub found: Result<(Vec<Persisted>, Seq), String>,
}

/// The engine's handle on the writer; the thread ends when it is dropped.
pub(crate) struct Writer {
    jobs: mpsc::Sender<Job>,
}

impl Writer {
    /// Starts the writer of `mirror`, which reports reads to `msgs`.
    ///
    /// # Panics
    /// The OS cannot start a thread.
    pub(crate) fn start(mirror: Mirror, msgs: UnboundedSender<Msg>) -> Self {
        let (jobs, queue) = mpsc::channel();
        std::thread::Builder::new()
            .name("collie-mirror".to_owned())
            .spawn(move || run(mirror, &queue, &msgs))
            .expect("the OS starts a thread");
        Self { jobs }
    }

    pub(crate) fn load(&self, host: DeviceId, session: SessionId) {
        self.ask(Job::Load { host, session });
    }

    pub(crate) fn save(
        &self,
        host: DeviceId,
        session: SessionId,
        events: Vec<Persisted>,
        through: Seq,
    ) {
        self.ask(Job::Save {
            host,
            session,
            events,
            through,
        });
    }

    pub(crate) fn forget(&self, host: DeviceId, session: SessionId) {
        self.ask(Job::Forget { host, session });
    }

    pub(crate) fn retain(&self, host: DeviceId, keep: BTreeSet<SessionId>) {
        self.ask(Job::Retain { host, keep });
    }

    fn ask(&self, job: Job) {
        // The writer ends only when this handle goes.
        let _ = self.jobs.send(job);
    }
}

fn run(mut mirror: Mirror, queue: &mpsc::Receiver<Job>, msgs: &UnboundedSender<Msg>) {
    // Sessions a write of which failed since they were last read.
    let mut broken: BTreeSet<(DeviceId, SessionId)> = BTreeSet::new();
    while let Ok(job) = queue.recv() {
        match job {
            Job::Load { host, session } => {
                broken.remove(&(host, session));
                let found = mirror
                    .events(host, session)
                    .and_then(|events| Ok((events, mirror.through(host, session)?)))
                    .map_err(|e| e.to_string());
                let _ = msgs.send(Msg::Loaded(Loaded {
                    host,
                    session,
                    found,
                }));
            }
            Job::Save {
                host,
                session,
                events,
                through,
            } => {
                let through = (!broken.contains(&(host, session))).then_some(through);
                if let Err(e) = mirror.apply(host, session, &events, through) {
                    log(&format!("mirroring {session:?}: {e}"));
                    broken.insert((host, session));
                }
            }
            Job::Forget { host, session } => {
                broken.remove(&(host, session));
                if let Err(e) = mirror.forget(host, session) {
                    log(&format!("forgetting {session:?}: {e}"));
                }
            }
            Job::Retain { host, keep } => {
                let held = match mirror.sessions(host) {
                    Ok(held) => held,
                    Err(e) => {
                        log(&format!("the mirror of {host}: {e}"));
                        continue;
                    }
                };
                for session in held.into_iter().filter(|s| !keep.contains(s)) {
                    broken.remove(&(host, session));
                    if let Err(e) = mirror.forget(host, session) {
                        log(&format!("forgetting {session:?}: {e}"));
                    }
                }
            }
            #[cfg(test)]
            Job::Done(done) => {
                let _ = done.send(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use core_schema::event::Event;
    use core_schema::ids::{TurnId, UnixMillis};
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;

    fn started(seq: u64) -> Persisted {
        Persisted {
            created_seq: Seq(seq),
            updated_seq: Seq(seq),
            event: Event::TurnStarted {
                turn: TurnId(u32::try_from(seq).unwrap()),
                at: UnixMillis(0),
            },
        }
    }

    /// What a read of `session` finds, once every earlier job is done.
    fn read(
        writer: &Writer,
        msgs: &mut tokio::sync::mpsc::UnboundedReceiver<Msg>,
        host: DeviceId,
        session: SessionId,
    ) -> (usize, Seq) {
        writer.load(host, session);
        loop {
            if let Some(Msg::Loaded(loaded)) = msgs.blocking_recv() {
                let (events, through) = loaded.found.unwrap();
                return (events.len(), through);
            }
        }
    }

    /// Waits until every job asked of `writer` so far is done.
    fn settled(writer: &Writer) {
        let (done, wait) = mpsc::channel();
        writer.ask(Job::Done(done));
        wait.recv().unwrap();
    }

    #[test]
    fn after_a_failed_write_later_batches_are_kept_but_do_not_move_the_sync() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mirror.db");
        let (tx, mut msgs) = unbounded_channel();
        let writer = Writer::start(Mirror::open(&path).unwrap(), tx);
        let (host, session) = (DeviceId::new("desk").unwrap(), SessionId([9; 16]));
        writer.save(host, session, vec![started(1)], Seq(1));
        assert_eq!(read(&writer, &mut msgs, host, session), (1, Seq(1)));

        // The second batch cannot commit: its table is away for a moment.
        let side = rusqlite::Connection::open(&path).unwrap();
        side.execute_batch("ALTER TABLE synced RENAME TO away")
            .unwrap();
        writer.save(host, session, vec![started(2)], Seq(2));
        settled(&writer);
        side.execute_batch("ALTER TABLE away RENAME TO synced")
            .unwrap();
        // Later batches are kept, but the next sync still starts after 1.
        writer.save(host, session, vec![started(3)], Seq(3));
        assert_eq!(read(&writer, &mut msgs, host, session), (2, Seq(1)));

        // That read ends the spell: the sync refetches from 1, and what
        // follows moves it again.
        writer.save(host, session, vec![started(2), started(4)], Seq(4));
        assert_eq!(read(&writer, &mut msgs, host, session), (4, Seq(4)));
    }
}
