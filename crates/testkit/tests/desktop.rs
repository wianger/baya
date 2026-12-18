//! The desktop's feed against real processes (design §10, P9 acceptance):
//! it reads the session logs and follows the workers itself, so it keeps
//! refreshing, and approvals keep working, while collied is down.
//!
//! Needs the binaries: run through `cargo xtask e2e`, which builds them and
//! sets `COLLIE_BIN_DIR`.

mod support;

use std::collections::BTreeMap;
use std::time::Duration;

use core_reducer::{Session, TurnStatus};
use core_schema::event::{Decision, Event};
use core_schema::hex::hex;
use core_schema::ids::{DeviceId, PromptId, SessionId};
use core_schema::live::LiveBody;
use core_schema::worker::{WorkerReply, WorkerRequest};
use desktop_tui::feed::{Feed, Update};
use ipc_local::LocalIpc;
use ipc_local::worker::Link;
use support::{Daemon, Logs, fake, session, start_worker, text};
use tokio::sync::mpsc;

const WAIT: Duration = Duration::from_secs(20);

/// What the desktop knows, folded from its feed as the desktop folds it.
struct Desk {
    updates: mpsc::UnboundedReceiver<Update>,
    sessions: BTreeMap<SessionId, Session>,
    links: BTreeMap<SessionId, Link>,
    feed: Feed,
}

impl Desk {
    fn start(root: &std::path::Path) -> Self {
        let (feed, updates) = Feed::start(root.to_owned(), LocalIpc);
        Self {
            updates,
            sessions: BTreeMap::new(),
            links: BTreeMap::new(),
            feed,
        }
    }

    /// Folds updates until `done` holds; `what` names it in a timeout.
    async fn until(&mut self, what: &str, mut done: impl FnMut(&Self) -> bool) {
        let waited = tokio::time::timeout(WAIT, async {
            while !done(self) {
                let update = self.updates.recv().await.expect("the feed stopped");
                self.fold(update);
            }
        })
        .await;
        if waited.is_err() {
            let views: Vec<String> = self
                .sessions
                .iter()
                .map(|(id, s)| format!("{}: {:#?}", hex(&id.0[..2]), s.view()))
                .collect();
            panic!(
                "the desktop never saw {what}; it holds:\n{}",
                views.join("\n")
            );
        }
    }

    fn fold(&mut self, update: Update) {
        match update {
            Update::Loaded(loaded) => {
                self.sessions.insert(loaded.origin.session, loaded.reduced);
            }
            Update::Removed(id) => {
                self.sessions.remove(&id);
                self.links.remove(&id);
            }
            Update::Live { session, link, .. } => {
                self.links.insert(session, link);
            }
            Update::Said { session, body, .. } => {
                let reduced = self.sessions.remove(&session).unwrap_or_default();
                let reduced = match *body {
                    LiveBody::Event(event) => reduced.reduce(event),
                    body => {
                        let (reduced, outcome) = reduced.apply_live(body);
                        if matches!(outcome, core_reducer::LiveOutcome::NeedSnapshot(_)) {
                            self.feed.resync(session);
                        }
                        reduced
                    }
                };
                self.sessions.insert(session, reduced);
            }
            Update::CaughtUp { .. } | Update::Ready | Update::Scanned(_) => {}
            Update::Stopped { session, .. } => {
                self.links.remove(&session);
            }
            Update::Trouble(what) => panic!("the feed is in trouble: {what}"),
        }
    }

    fn link(&self, id: SessionId) -> &Link {
        &self.links[&id]
    }

    fn turns_ended(&self, id: SessionId) -> u64 {
        match self.sessions.get(&id).map(|s| s.view().turn) {
            Some(TurnStatus::Idle {
                last: Some((turn, _)),
            }) => u64::from(turn.0),
            _ => 0,
        }
    }

    fn pending(&self, id: SessionId) -> Option<core_reducer::PendingApproval> {
        self.sessions
            .get(&id)
            .and_then(|s| s.view().pending_approvals.into_iter().next())
    }

    /// How many messages of `id` say just `text`.
    fn times_said(&self, id: SessionId, text: &str) -> usize {
        self.sessions.get(&id).map_or(0, |s| {
            s.view()
                .timeline
                .iter()
                .filter(|item| {
                    matches!(item, core_reducer::TimelineItem::Message(m)
                        if m.blocks.iter().any(|b| matches!(&b.content,
                            core_schema::event::BlockContent::Text(t) if t == text)))
                })
                .count()
        })
    }

    fn said(&self, id: SessionId, text: &str) -> bool {
        self.sessions.get(&id).is_some_and(|s| {
            s.view().timeline.iter().any(|item| {
                matches!(item, core_reducer::TimelineItem::Message(m)
                    if m.blocks.iter().any(|b| matches!(&b.content,
                        core_schema::event::BlockContent::Text(t) if t == text)))
            })
        })
    }

    /// Prompts through the desktop and approves what the agent asks: turn
    /// `n` of the session. The fake agent says "done" in one message that
    /// every turn extends.
    async fn prompt_and_approve(&mut self, id: SessionId, n: u8) {
        let reply = self
            .link(id)
            .call(WorkerRequest::Prompt {
                id: PromptId([n; 16]),
                content: text("go"),
            })
            .await;
        // Queued when it arrives before the agent is ready.
        assert!(
            matches!(
                reply,
                Ok(WorkerReply::PromptAccepted { .. } | WorkerReply::PromptQueued { .. })
            ),
            "{reply:?}"
        );
        self.until("the approval request", |d| d.pending(id).is_some())
            .await;
        let asked = self.pending(id).unwrap();
        let reply = self
            .link(id)
            .call(WorkerRequest::Resolve {
                request_id: asked.request_id,
                fence_epoch: asked.fence_epoch,
                by_device: DeviceId::from_static("host1"),
                decision: Decision::Selected("allow".to_owned()),
            })
            .await;
        assert!(matches!(reply, Ok(WorkerReply::Resolved)), "{reply:?}");
        self.until("the turn end and what the agent said", |d| {
            // Each turn's answer a message of its own.
            d.turns_ended(id) >= u64::from(n)
                && d.pending(id).is_none()
                && d.times_said(id, "done") >= usize::from(n)
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn the_desktop_carries_on_while_collied_restarts() {
    let dir = support::scratch();
    let root = dir.path();
    let _logs = Logs(root.to_owned());
    let cwd = tempfile::tempdir().unwrap();
    let (a, b) = (session(0xa), session(0xb));

    let mut daemon = Daemon::start(root);
    let _worker_a = start_worker(root, cwd.path(), a, &fake("v2", "ask"));
    daemon.expect(&format!("live {}", hex(&a.0)));
    let mut desk = Desk::start(root);
    desk.until("session A live", |d| d.links.contains_key(&a))
        .await;
    desk.prompt_and_approve(a, 1).await;

    // collied goes away; the desktop does not notice.
    daemon.process.kill();
    desk.prompt_and_approve(a, 2).await;
    // A session started meanwhile shows up, live.
    let mut worker_b = start_worker(root, cwd.path(), b, &fake("v1", "ask"));
    desk.until("session B live", |d| d.links.contains_key(&b))
        .await;
    desk.prompt_and_approve(b, 1).await;

    // collied comes back and takes up the same workers; the desktop is
    // still following them.
    let daemon = Daemon::start(root);
    daemon.expect(&format!("live {}", hex(&a.0)));
    daemon.expect(&format!("live {}", hex(&b.0)));
    desk.prompt_and_approve(a, 3).await;
    // The desktop searches the index collied keeps, without asking it.
    let store = store_sqlite::StoreRoot::new(root);
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        // The third turn's answer, its own message.
        let hits = store_sqlite::search_index(&store, "done", 10);
        if hits.as_ref().is_ok_and(|hits| {
            hits.iter()
                .any(|hit| hit.session == a && hit.message.0.ends_with("done-3"))
        }) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the third answer was never found: {hits:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // A worker that dies leaves its history behind.
    worker_b.kill();
    desk.until("session B stopped", |d| !d.links.contains_key(&b))
        .await;
    assert!(desk.said(b, "done"));
    assert_eq!(desk.turns_ended(b), 1);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn the_desktop_reads_history_without_any_worker() {
    let dir = support::scratch();
    let root = dir.path();
    let _logs = Logs(root.to_owned());
    let cwd = tempfile::tempdir().unwrap();
    let a = session(0xa);

    let mut worker = start_worker(root, cwd.path(), a, &fake("v2", "ask"));
    {
        let mut desk = Desk::start(root);
        desk.until("session A live", |d| d.links.contains_key(&a))
            .await;
        desk.prompt_and_approve(a, 1).await;
    }
    worker.kill();

    // Neither collied nor a worker: the log is all there is.
    let mut desk = Desk::start(root);
    desk.until("session A's history", |d| d.turns_ended(a) == 1)
        .await;
    assert!(desk.said(a, "done"));
    let resolved = desk.sessions[&a]
        .view()
        .timeline
        .iter()
        .filter(|item| {
            matches!(
                item,
                core_reducer::TimelineItem::Event(Event::ApprovalResolved(_))
            )
        })
        .count();
    assert_eq!(resolved, 1);
    assert!(desk.links.is_empty());
}
