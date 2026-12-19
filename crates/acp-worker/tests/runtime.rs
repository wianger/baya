//! The worker runtime with an agent: restarts, the fence and steering
//! (design §6, P5 acceptance).

mod support;

use std::time::Duration;

use core_ports::EventStore as _;
use core_schema::event::{Activity, Closed, Decision, Event, StateField, StopReason};
use core_schema::ids::{DeviceId, FenceEpoch, PromptId, RequestId, Seq, TurnId};
use core_schema::live::LiveBody;
use core_schema::prompt::Part;
use core_schema::worker::{
    CoordOutcome, CoordRequest, FromWorker, ResourceRequest, WorkerError, WorkerReply,
    WorkerRequest,
};
use support::{Harness, log, text};
use testkit::acp::{Protocol, Script, Step};

fn ask() -> Step {
    Step::Ask {
        tool: "t1".to_owned(),
        options: vec![(
            "allow".to_owned(),
            "Allow".to_owned(),
            "allow_once".to_owned(),
        )],
    }
}

fn script(turns: Vec<Vec<Step>>) -> Script {
    Script {
        turns,
        ..Script::default()
    }
}

async fn subscribe(h: &mut Harness) {
    let caught_up = h
        .ask(WorkerRequest::Subscribe {
            after: Seq(0),
            arbiter: false,
            live: true,
        })
        .await;
    assert!(matches!(caught_up, Ok(WorkerReply::CaughtUp { .. })));
}

async fn prompt(h: &mut Harness, n: u8, content: &str) {
    let reply = h
        .ask(WorkerRequest::Prompt {
            id: PromptId([n; 16]),
            content: text(content),
        })
        .await;
    assert!(
        matches!(
            reply,
            Ok(WorkerReply::PromptAccepted { .. } | WorkerReply::PromptQueued { .. })
        ),
        "{reply:?}"
    );
}

async fn asked(h: &mut Harness) -> (RequestId, FenceEpoch) {
    h.event(|e| match e {
        Event::ApprovalRequested(r) => Some((r.request_id, r.fence_epoch)),
        _ => None,
    })
    .await
}

async fn ended(h: &mut Harness, turn: TurnId) -> Option<StopReason> {
    h.event(|e| match e {
        Event::TurnEnded { turn: t, stop, .. } if *t == turn => Some(stop.clone()),
        _ => None,
    })
    .await
}

async fn running(h: &mut Harness, turn: TurnId) {
    h.event(|e| matches!(e, Event::TurnStarted { turn: t, .. } if *t == turn).then_some(()))
        .await;
}

async fn a_crash_makes_old_decisions_stale(protocol: Protocol) {
    let worktree = tempfile::tempdir().unwrap();
    let mut h = Harness::start(protocol, script(vec![vec![ask()]]), worktree.path(), None);
    subscribe(&mut h).await;
    prompt(&mut h, 1, "go").await;
    let (request_id, fence_epoch) = asked(&mut h).await;
    let store = h.crash().await;

    let mut h = Harness::start(protocol, script(Vec::new()), worktree.path(), Some(store));
    subscribe(&mut h).await;
    let late = h
        .ask(WorkerRequest::Resolve {
            request_id,
            fence_epoch,
            by_device: DeviceId::from_static("d3"),
            decision: Decision::Selected("allow".to_owned()),
        })
        .await;
    assert_eq!(late, Err(WorkerError::Stale));
    let logs = h.logs.clone();
    // The new agent is up, the session resumed, before the worker stops: a
    // worker shut down sooner never connects at all.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(WorkerReply::Status(status)) = h.ask(WorkerRequest::Status).await
                && status.ready
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the new agent never came up");
    let store = h.shutdown().await;
    // The fake agent tells what it was asked once its connection has ended,
    // which may be a moment after the worker.
    tokio::time::timeout(Duration::from_secs(10), async {
        while logs.lock().unwrap().iter().all(|l| l.resumed.is_empty()) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the new agent never told it resumed the session");

    let events = log(&store).await;
    // The question was withdrawn by nobody, and the turn ended with the worker.
    assert!(events.iter().any(|e| matches!(
        e,
        Event::ApprovalResolved(r)
            if r.request_id == request_id && r.by_device.is_none() && r.decision == Decision::Cancelled
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        Event::TurnEnded {
            turn: TurnId(1),
            stop: Some(StopReason::Error(_)),
            ..
        }
    )));
    // The new agent was asked to resume the session the old one had.
    let resumed: Vec<String> = logs
        .lock()
        .unwrap()
        .iter()
        .flat_map(|l| l.resumed.clone())
        .collect();
    assert_eq!(resumed, vec![testkit::acp::SESSION.to_owned()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_makes_old_decisions_stale_v2() {
    a_crash_makes_old_decisions_stale(Protocol::V2).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_makes_old_decisions_stale_v1() {
    a_crash_makes_old_decisions_stale(Protocol::V1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn v2_steering_joins_the_running_turn() {
    let worktree = tempfile::tempdir().unwrap();
    let mut h = Harness::start(
        Protocol::V2,
        script(vec![vec![ask()]]),
        worktree.path(),
        None,
    );
    subscribe(&mut h).await;
    prompt(&mut h, 1, "go").await;
    let (request_id, fence_epoch) = asked(&mut h).await;
    let steered = h
        .ask(WorkerRequest::Steer {
            turn: TurnId(1),
            content: text("also the docs"),
        })
        .await;
    assert_eq!(steered, Ok(WorkerReply::SteerAccepted { turn: TurnId(1) }));
    let resolved = h
        .ask(WorkerRequest::Resolve {
            request_id,
            fence_epoch,
            by_device: DeviceId::from_static("d3"),
            decision: Decision::Selected("allow".to_owned()),
        })
        .await;
    assert_eq!(resolved, Ok(WorkerReply::Resolved));
    assert_eq!(ended(&mut h, TurnId(1)).await, Some(StopReason::EndTurn));
    let logs = h.logs.clone();
    h.shutdown().await;
    let prompts: usize = logs.lock().unwrap().iter().map(|l| l.prompts.len()).sum();
    assert_eq!(prompts, 2, "the prompt and the steering input");
}

#[tokio::test(flavor = "multi_thread")]
async fn v1_steering_cancels_and_merges() {
    let worktree = tempfile::tempdir().unwrap();
    let mut h = Harness::start(
        Protocol::V1,
        script(vec![vec![Step::AwaitCancel], Vec::new()]),
        worktree.path(),
        None,
    );
    subscribe(&mut h).await;
    prompt(&mut h, 1, "go").await;
    running(&mut h, TurnId(1)).await;
    let steered = h
        .ask(WorkerRequest::Steer {
            turn: TurnId(1),
            content: text("also the docs"),
        })
        .await;
    assert_eq!(
        steered,
        Ok(WorkerReply::SteerQueued {
            turn_target: TurnId(2)
        })
    );
    assert_eq!(ended(&mut h, TurnId(1)).await, Some(StopReason::Cancelled));
    assert_eq!(ended(&mut h, TurnId(2)).await, Some(StopReason::EndTurn));
    let logs = h.logs.clone();
    h.shutdown().await;
    let logs = logs.lock().unwrap();
    assert_eq!(logs.iter().map(|l| l.cancels).sum::<u32>(), 1);
    assert_eq!(logs.iter().map(|l| l.prompts.len()).sum::<usize>(), 2);
}

/// A v1 agent that does not return a cancelled prompt is replaced, its
/// session loaded again, and the steering input goes to the new one.
#[tokio::test(flavor = "multi_thread")]
async fn a_v1_agent_that_does_not_drain_is_replaced() {
    let worktree = tempfile::tempdir().unwrap();
    let mut h = Harness::start(
        Protocol::V1,
        script(vec![vec![Step::Hang], Vec::new()]),
        worktree.path(),
        None,
    );
    subscribe(&mut h).await;
    prompt(&mut h, 1, "go").await;
    running(&mut h, TurnId(1)).await;
    let steered = h
        .ask(WorkerRequest::Steer {
            turn: TurnId(1),
            content: text("stop that"),
        })
        .await;
    assert_eq!(
        steered,
        Ok(WorkerReply::SteerQueued {
            turn_target: TurnId(2)
        })
    );
    assert_eq!(ended(&mut h, TurnId(1)).await, Some(StopReason::Cancelled));
    assert_eq!(ended(&mut h, TurnId(2)).await, Some(StopReason::EndTurn));
    let logs = h.logs.clone();
    h.shutdown().await;
    let resumed: Vec<String> = logs
        .lock()
        .unwrap()
        .iter()
        .flat_map(|l| l.resumed.clone())
        .collect();
    assert_eq!(resumed, vec![testkit::acp::SESSION.to_owned()]);
}

/// What the worker asks the arbiter next: its ask ID and request.
async fn asks_arbiter(h: &mut Harness) -> (u32, CoordRequest) {
    h.until(|f| match f {
        FromWorker::Coordinate { id, request } => Some((*id, request.clone())),
        _ => None,
    })
    .await
}

#[tokio::test]
async fn a_grant_no_one_waits_for_is_given_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(Protocol::V2, script(Vec::new()), dir.path(), None);
    let caught_up = h
        .ask(WorkerRequest::Subscribe {
            after: Seq(0),
            arbiter: true,
            live: false,
        })
        .await;
    assert!(matches!(caught_up, Ok(WorkerReply::CaughtUp { .. })));
    let resource = |r: &str| r.to_owned();
    let grant = |h: &Harness, id| {
        h.call_on(
            1,
            100 + id,
            WorkerRequest::Coordinated {
                id,
                outcome: CoordOutcome::Held,
            },
        );
    };

    // The agent claims `kept` for good.
    let _mcp = h.open(2);
    h.call_on(
        2,
        1,
        WorkerRequest::Coordinate(CoordRequest::Resource(ResourceRequest::Claim {
            resource: resource("kept"),
        })),
    );
    let (id, _) = asks_arbiter(&mut h).await;
    grant(&h, id);

    // It waits for `wanted`, and for `kept` again, then gives up on both
    // (the call cancelled, its connection gone) before they are granted.
    let _waiting = h.open(3);
    for (n, r) in [(1, "wanted"), (2, "kept")] {
        h.call_on(
            3,
            n,
            WorkerRequest::Coordinate(CoordRequest::Resource(ResourceRequest::Wait {
                resource: resource(r),
                limit: None,
            })),
        );
    }
    let (wanted, _) = asks_arbiter(&mut h).await;
    let (kept, _) = asks_arbiter(&mut h).await;
    h.close(3);
    // Both are withdrawn at the arbiter, so they leave its queues.
    let mut withdrawn = Vec::new();
    while withdrawn.len() < 2 {
        withdrawn.push(
            h.until(|frame| match frame {
                FromWorker::Withdraw { id } => Some(*id),
                _ => None,
            })
            .await,
        );
    }
    withdrawn.sort_unstable();
    assert_eq!(withdrawn, [wanted, kept]);
    grant(&h, wanted);
    grant(&h, kept);

    // `wanted` is given back at once; `kept`, held before, stays held.
    let (_, given_back) = asks_arbiter(&mut h).await;
    assert_eq!(
        given_back,
        CoordRequest::Resource(ResourceRequest::Release {
            resource: resource("wanted"),
        })
    );
    // A new arbiter learns what the session holds.
    h.close(1);
    let mut arbiter = h.open(4);
    h.call_on(
        4,
        1,
        WorkerRequest::Subscribe {
            after: Seq(0),
            arbiter: true,
            live: false,
        },
    );
    let holding = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let FromWorker::Holding { resources } = arbiter.recv().await.unwrap() {
                return resources;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(holding, ["kept"]);
}

#[tokio::test]
async fn a_v1_agent_asking_twice_waits_until_both_are_answered() {
    let worktree = tempfile::tempdir().unwrap();
    let both = Step::AskAtOnce {
        tools: vec!["t1".to_owned(), "t2".to_owned()],
        options: vec![(
            "allow".to_owned(),
            "Allow".to_owned(),
            "allow_once".to_owned(),
        )],
    };
    let mut h = Harness::start(
        Protocol::V1,
        script(vec![vec![both]]),
        worktree.path(),
        None,
    );
    subscribe(&mut h).await;
    prompt(&mut h, 1, "go").await;
    let first = asked(&mut h).await;
    let second = asked(&mut h).await;
    let resolve = |(request_id, fence_epoch)| WorkerRequest::Resolve {
        request_id,
        fence_epoch,
        by_device: DeviceId::from_static("d1"),
        decision: Decision::Selected("allow".to_owned()),
    };
    let is_running = |e: &Event| {
        matches!(
            e,
            Event::StateUpdate(StateField::Activity(Activity::Running))
        )
        .then_some(())
    };

    // One answered: the agent still waits on the other.
    h.only_later();
    assert_eq!(h.ask(resolve(first)).await, Ok(WorkerReply::Resolved));
    let early = tokio::time::timeout(Duration::from_millis(500), h.event(is_running)).await;
    assert!(early.is_err(), "running while the second question waits");
    // Both answered: running again.
    assert_eq!(h.ask(resolve(second)).await, Ok(WorkerReply::Resolved));
    h.event(is_running).await;
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_delta_follows_what_a_subscriber_already_has() {
    let worktree = tempfile::tempdir().unwrap();
    // 500 bytes a chunk: the 4 KiB batch fills within one reply.
    let say = Step::Say {
        message: "m".to_owned(),
        text: "x".repeat(500),
    };
    let mut h = Harness::start(
        Protocol::V2,
        script(vec![vec![say; 20]]),
        worktree.path(),
        None,
    );
    subscribe(&mut h).await;
    prompt(&mut h, 1, "go").await;
    // What the subscriber holds of each block: a delta must start where
    // that ends, as the reducer requires, or it asks for a snapshot.
    let mut held = std::collections::BTreeMap::<(String, u32), usize>::new();
    let mut deltas = 0;
    h.until(|frame| {
        let FromWorker::Live(body) = frame else {
            return None;
        };
        match body {
            LiveBody::Event(p) => match &p.event {
                Event::MessageUpsert(m) => {
                    for b in &m.blocks {
                        let len = b.content.text().map_or(0, str::len);
                        held.insert((m.id.0.clone(), b.id.0), len);
                    }
                }
                Event::TurnEnded { .. } => return Some(()),
                _ => {}
            },
            LiveBody::Delta(d) => {
                let key = (d.message_id.0.clone(), d.block_id.0);
                let have = held.get(&key).copied().unwrap_or(0);
                assert_eq!(
                    have, d.byte_offset as usize,
                    "delta {deltas} of {key:?} does not follow what is held"
                );
                held.insert(key, have + d.text.len());
                deltas += 1;
            }
            LiveBody::Snapshot(_) => {}
        }
        None
    })
    .await;
    // Chunks that continue each other may come merged: all of the text
    // came, in order, in no more deltas than chunks.
    assert!((1..=20).contains(&deltas), "{deltas} deltas");
    assert_eq!(
        held.get(&(acp_worker::ids::agent(None, "a:m"), 0)),
        Some(&(20 * 500))
    );
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subscriber_of_events_is_not_sent_what_streams() {
    let worktree = tempfile::tempdir().unwrap();
    let say = Step::Say {
        message: "m".to_owned(),
        text: "x".repeat(500),
    };
    let mut h = Harness::start(
        Protocol::V2,
        script(vec![vec![say; 20]]),
        worktree.path(),
        None,
    );
    let caught_up = h
        .ask(WorkerRequest::Subscribe {
            after: Seq(0),
            arbiter: false,
            live: false,
        })
        .await;
    assert!(matches!(caught_up, Ok(WorkerReply::CaughtUp { .. })));
    prompt(&mut h, 1, "go").await;
    // The reply arrives whole, as events; nothing of it as it streams.
    let mut text = 0;
    h.until(|frame| {
        let FromWorker::Live(body) = frame else {
            return None;
        };
        match body {
            LiveBody::Event(p) => match &p.event {
                Event::MessageUpsert(m) if m.id.0 == acp_worker::ids::agent(None, "a:m") => {
                    text = m
                        .blocks
                        .iter()
                        .filter_map(|b| b.content.text())
                        .map(str::len)
                        .sum();
                }
                Event::TurnEnded { .. } => return Some(()),
                _ => {}
            },
            other => panic!("an events subscriber was sent {other:?}"),
        }
        None
    })
    .await;
    assert_eq!(text, 20 * 500);
    h.shutdown().await;
}

/// A prompt is said to be taken only once the log holds it, and a decision
/// only once it is recorded: a caller told so can rely on it.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_said_carried_out_is_already_written() {
    let worktree = tempfile::tempdir().unwrap();
    let mut h = Harness::start(
        Protocol::V2,
        script(vec![vec![ask()]]),
        worktree.path(),
        None,
    );
    subscribe(&mut h).await;
    prompt(&mut h, 1, "go").await;
    let said = |events: &[Event]| {
        events
            .iter()
            .any(|e| matches!(e, Event::PromptQueued(p) if p.id == PromptId([1; 16])))
    };
    let now = log(&h.store).await;
    assert!(said(&now), "the prompt is not in the log yet: {now:#?}");
    let (request_id, fence_epoch) = asked(&mut h).await;
    let decided = h
        .ask(WorkerRequest::Resolve {
            request_id,
            fence_epoch,
            by_device: DeviceId::from_static("d1"),
            decision: Decision::Selected("allow".to_owned()),
        })
        .await;
    assert_eq!(decided, Ok(WorkerReply::Resolved));
    assert!(
        log(&h.store).await.iter().any(|e| matches!(
            e,
            Event::ApprovalResolved(r) if r.request_id == request_id && r.by_device.is_some()
        )),
        "the decision is not in the log yet"
    );
    h.shutdown().await;
}

/// When the log cannot be written, a prompt is refused, never taken.
#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_that_cannot_be_written_is_refused() {
    let worktree = tempfile::tempdir().unwrap();
    let mut h = Harness::start(
        Protocol::V2,
        script(vec![Vec::new()]),
        worktree.path(),
        None,
    );
    subscribe(&mut h).await;
    // Only the prompt's write fails: what the agent says as it starts is
    // written whenever it comes.
    h.store.fail_writes(Some("the disk is full"), |event| {
        matches!(event, Event::PromptQueued(_))
    });
    let reply = h
        .ask(WorkerRequest::Prompt {
            id: PromptId([1; 16]),
            content: text("go"),
        })
        .await;
    assert!(
        matches!(&reply, Err(WorkerError::Refused(why)) if why.contains("the disk is full")),
        "{reply:?}"
    );
}

/// A prompt whose attachment was swept from the host (an upload left in a
/// draft too long) is refused, not sent without it; one still stored is
/// taken.
#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_whose_attachment_is_gone_is_refused() {
    use core_ports::BlobStore as _;
    use core_schema::event::{BlockContent, ImageRef};

    let worktree = tempfile::tempdir().unwrap();
    let mut h = Harness::start(
        Protocol::V2,
        script(vec![Vec::new()]),
        worktree.path(),
        None,
    );
    subscribe(&mut h).await;
    let stored = h
        .blobs
        .put(vec![1, 2, 3], "image/png".to_owned())
        .await
        .unwrap();
    let image = |hash| {
        vec![Part::Block(BlockContent::Image(ImageRef {
            blob: hash,
            size: 3,
            mime: "image/png".to_owned(),
            pixels: None,
            uri: None,
        }))]
    };
    let reply = h
        .ask(WorkerRequest::Prompt {
            id: PromptId([1; 16]),
            content: image(core_schema::ids::BlobHash([9; 32])),
        })
        .await;
    assert!(
        matches!(&reply, Err(WorkerError::Refused(why)) if why.contains("no longer on the host")),
        "{reply:?}"
    );
    let reply = h
        .ask(WorkerRequest::Prompt {
            id: PromptId([2; 16]),
            content: image(stored.hash),
        })
        .await;
    assert!(
        matches!(
            reply,
            Ok(WorkerReply::PromptAccepted { .. } | WorkerReply::PromptQueued { .. })
        ),
        "{reply:?}"
    );
}

/// A prompt asked again is answered as it was taken, its mentions not
/// read again: a file it named, gone since, refuses nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_asked_again_is_answered_without_reading_its_mentions() {
    let worktree = tempfile::tempdir().unwrap();
    std::fs::write(worktree.path().join("a.rs"), "fn a() {}\n").unwrap();
    let mut h = Harness::start(
        Protocol::V2,
        script(vec![Vec::new()]),
        worktree.path(),
        None,
    );
    subscribe(&mut h).await;
    let ask = WorkerRequest::Prompt {
        id: PromptId([1; 16]),
        content: vec![Part::Mention(core_schema::prompt::FileRef::Workspace {
            root: 0,
            path: "a.rs".to_owned(),
        })],
    };
    let turn = |reply: &Result<WorkerReply, WorkerError>| match reply {
        Ok(
            WorkerReply::PromptAccepted { turn } | WorkerReply::PromptQueued { turn_target: turn },
        ) => Some(*turn),
        _ => None,
    };
    let first = h.ask(ask.clone()).await;
    assert_eq!(turn(&first), Some(TurnId(1)), "{first:?}");
    std::fs::remove_file(worktree.path().join("a.rs")).unwrap();
    let again = h.ask(ask).await;
    assert_eq!(turn(&again), Some(TurnId(1)), "{again:?}");
}

/// A v2 agent that takes no stdio MCP servers is offered none, and the
/// session says it cannot work with other sessions; one that does gets
/// Collie's.
#[tokio::test(flavor = "multi_thread")]
async fn stdio_mcp_servers_go_only_to_an_agent_that_takes_them() {
    for takes in [true, false] {
        let worktree = tempfile::tempdir().unwrap();
        let script = Script {
            no_stdio_mcp: !takes,
            ..script(Vec::new())
        };
        let mut h = Harness::start(Protocol::V2, script, worktree.path(), None);
        subscribe(&mut h).await;
        // A prompt goes after Ready, so once its turn ends the setup is in.
        prompt(&mut h, 1, "go").await;
        ended(&mut h, TurnId(1)).await;
        let logs = h.logs.clone();
        let store = h.shutdown().await;
        let offered: Vec<Vec<String>> = logs
            .lock()
            .unwrap()
            .iter()
            .flat_map(|l| l.mcp_offered.clone())
            .collect();
        let expected = if takes {
            vec![vec!["collie".to_owned()]]
        } else {
            vec![Vec::new()]
        };
        assert_eq!(offered, expected);
        let warned = store_sqlite::read_all(&store).await.unwrap().iter().any(
            |p| matches!(&p.event, Event::Notice(n) if n.title.contains("no stdio MCP servers")),
        );
        assert_eq!(warned, !takes);
    }
}

async fn opened(h: &mut Harness) {
    h.event(|e| matches!(e, Event::StateUpdate(StateField::Agent(_))).then_some(()))
        .await;
}

/// The agent's session is gone when the worker comes back: the worker says
/// so and stops, and never opens a fresh session in its place. Resumed
/// once the agent can reopen it, the session goes on and the mark goes.
async fn a_gone_session_is_never_replaced(protocol: Protocol) {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    let worktree = tempfile::tempdir().unwrap();
    let mut h = Harness::start(protocol, script(Vec::new()), worktree.path(), None);
    subscribe(&mut h).await;
    opened(&mut h).await;
    let store = h.crash().await;

    let refusing = Script {
        refuse_reopen: Some((-32002, Arc::new(AtomicUsize::new(1)))),
        ..script(Vec::new())
    };
    let h = Harness::start(protocol, refusing, worktree.path(), Some(store));
    let logs = h.logs.clone();
    let (stopped, store) = h.stopped().await;
    assert!(
        matches!(&stopped, acp_worker::runtime::Stopped::Unopened(why) if why.contains("refused, as scripted")),
        "{protocol:?}: {stopped:?}"
    );
    assert_eq!(
        logs.lock().unwrap().iter().map(|l| l.created).sum::<u32>(),
        0,
        "{protocol:?}: nothing starts afresh"
    );
    let events = log(&store).await;
    assert!(events.iter().any(|e| matches!(
        e,
        Event::StateUpdate(StateField::Unopened(Some(u))) if u.gone
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        Event::Notice(n) if n.severity == core_schema::event::Severity::Error
    )));

    let mut h = Harness::start(protocol, script(Vec::new()), worktree.path(), Some(store));
    subscribe(&mut h).await;
    h.event(|e| matches!(e, Event::StateUpdate(StateField::Unopened(None))).then_some(()))
        .await;
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_gone_session_is_never_replaced_v2() {
    a_gone_session_is_never_replaced(Protocol::V2).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_gone_session_is_never_replaced_v1() {
    a_gone_session_is_never_replaced(Protocol::V1).await;
}

/// An agent that fails to reopen the session with an error that may pass
/// is asked again: the session opens, with no mark left.
async fn a_passing_failure_to_reopen_is_tried_again(protocol: Protocol) {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    let worktree = tempfile::tempdir().unwrap();
    let mut h = Harness::start(protocol, script(Vec::new()), worktree.path(), None);
    subscribe(&mut h).await;
    opened(&mut h).await;
    let store = h.crash().await;

    let flaky = Script {
        refuse_reopen: Some((-32603, Arc::new(AtomicUsize::new(1)))),
        ..script(Vec::new())
    };
    let mut h = Harness::start(protocol, flaky, worktree.path(), Some(store));
    let logs = h.logs.clone();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !matches!(
            h.ask(WorkerRequest::Status).await,
            Ok(WorkerReply::Status(status)) if status.ready
        ) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the agent reopens the session");
    let store = h.shutdown().await;
    let logs = logs.lock().unwrap().clone();
    assert_eq!(
        logs.iter().map(|l| l.created).sum::<u32>(),
        0,
        "{protocol:?}"
    );
    assert_eq!(
        logs.iter().map(|l| l.resumed.len()).sum::<usize>(),
        2,
        "{protocol:?}: asked twice"
    );
    assert!(
        !log(&store)
            .await
            .iter()
            .any(|e| matches!(e, Event::StateUpdate(StateField::Unopened(_)))),
        "{protocol:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_passing_failure_to_reopen_is_tried_again_v2() {
    a_passing_failure_to_reopen_is_tried_again(Protocol::V2).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_passing_failure_to_reopen_is_tried_again_v1() {
    a_passing_failure_to_reopen_is_tried_again(Protocol::V1).await;
}

/// A closed session: what waited is dropped, the log says how it ended,
/// closing again changes nothing, and no worker runs it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_closed_session_drops_what_waits_and_never_runs_again() {
    let worktree = tempfile::tempdir().unwrap();
    let mut h = Harness::start(
        Protocol::V1,
        script(vec![vec![Step::AwaitCancel]]),
        worktree.path(),
        None,
    );
    subscribe(&mut h).await;
    prompt(&mut h, 1, "go").await;
    running(&mut h, TurnId(1)).await;
    prompt(&mut h, 2, "then this").await;
    let store = h.crash().await;

    let closed = Closed::Landed {
        commit: "c0ffee".to_owned(),
        into: "main".to_owned(),
    };
    let clock = testkit::ManualClock::new(core_schema::ids::UnixMillis(5_000));
    let rng = std::sync::Arc::new(testkit::SeqRng::new(3));
    acp_worker::close::close(&store, closed.clone(), &clock, rng.clone())
        .await
        .unwrap();
    let events = log(&store).await;
    assert!(events.contains(&Event::PromptDropped(PromptId([2; 16]))));
    assert!(events.contains(&Event::StateUpdate(StateField::Closed(closed.clone()))));
    assert!(events.iter().any(|e| matches!(
        e,
        Event::Notice(n) if n.title == "The session's work landed in main"
    )));
    let written = store.max_updated_seq().await.unwrap();

    let other = Closed::Discarded { kept: None };
    acp_worker::close::close(&store, other, &clock, rng)
        .await
        .unwrap();
    assert_eq!(store.max_updated_seq().await.unwrap(), written);

    let h = Harness::start(
        Protocol::V2,
        script(Vec::new()),
        worktree.path(),
        Some(store),
    );
    let (stopped, store) = h.stopped().await;
    assert_eq!(stopped, acp_worker::runtime::Stopped::Closed);
    assert_eq!(store.max_updated_seq().await.unwrap(), written);
}

/// What the fake agent was sent for a prompt mentioning `src/a.rs`, once
/// it is up, when it takes embedded files or (`text_only`) does not.
async fn mentioned(protocol: Protocol, text_only: bool) -> serde_json::Value {
    let worktree = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(worktree.path().join("src")).unwrap();
    std::fs::write(worktree.path().join("src/a.rs"), "fn a() {}\n").unwrap();
    let mut h = Harness::start(
        protocol,
        Script {
            turns: vec![Vec::new(), Vec::new()],
            text_only,
            ..Script::default()
        },
        worktree.path(),
        None,
    );
    subscribe(&mut h).await;
    // The first turn: the agent has said what it takes by its end.
    prompt(&mut h, 1, "go").await;
    ended(&mut h, TurnId(1)).await;
    let missing = h
        .ask(WorkerRequest::Prompt {
            id: PromptId([2; 16]),
            content: vec![Part::Mention(core_schema::prompt::FileRef::Workspace {
                root: 0,
                path: "gone.rs".to_owned(),
            })],
        })
        .await;
    assert_eq!(
        missing,
        Err(WorkerError::Refused(
            "@gone.rs is not on the host".to_owned()
        ))
    );
    let reply = h
        .ask(WorkerRequest::Prompt {
            id: PromptId([3; 16]),
            content: vec![
                Part::Block(core_schema::event::BlockContent::Text(
                    "look at ".to_owned(),
                )),
                Part::Mention(core_schema::prompt::FileRef::Workspace {
                    root: 0,
                    path: "src/a.rs".to_owned(),
                }),
            ],
        })
        .await;
    assert!(
        matches!(reply, Ok(WorkerReply::PromptAccepted { .. })),
        "{reply:?}"
    );
    ended(&mut h, TurnId(2)).await;
    let logs = h.logs.clone();
    h.shutdown().await;
    let logs = logs.lock().unwrap();
    let prompts: Vec<_> = logs.iter().flat_map(|l| l.prompts.clone()).collect();
    assert_eq!(prompts.len(), 2);
    prompts[1].clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mention_is_the_files_text_in_place_or_a_link_to_it() {
    for protocol in [Protocol::V1, Protocol::V2] {
        let sent = mentioned(protocol, false).await;
        assert_eq!(sent[0]["type"], "text", "{protocol:?}: {sent}");
        assert_eq!(sent[0]["text"], "look at ");
        assert_eq!(sent[1]["type"], "resource", "{protocol:?}: {sent}");
        assert_eq!(sent[1]["resource"]["text"], "fn a() {}\n");
        let uri = sent[1]["resource"]["uri"].as_str().unwrap();
        assert!(
            uri.starts_with("file://") && uri.ends_with("/src/a.rs"),
            "{uri}"
        );

        let linked = mentioned(protocol, true).await;
        assert_eq!(linked[1]["type"], "resource_link", "{protocol:?}: {linked}");
        assert_eq!(linked[1]["name"], "src/a.rs");
        assert_eq!(linked[1]["size"], 10);
    }
}

/// A user's title: written by the live worker once asked and persisted;
/// written by `retitle` for a stopped one without touching anything else
/// of it (its fence, its turn, what waits), and taken back as asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_title_is_written_live_or_stopped_and_nothing_else_moves() {
    let worktree = tempfile::tempdir().unwrap();
    let mut h = Harness::start(
        Protocol::V2,
        script(vec![vec![Step::AwaitCancel]]),
        worktree.path(),
        None,
    );
    subscribe(&mut h).await;
    let user = |title: &str| Event::StateUpdate(StateField::UserTitle(Some(title.to_owned())));
    assert_eq!(
        h.ask(WorkerRequest::Retitle {
            title: Some("live".to_owned())
        })
        .await,
        Ok(WorkerReply::Done)
    );
    assert!(log(&h.store).await.contains(&user("live")));
    prompt(&mut h, 1, "go").await;
    running(&mut h, TurnId(1)).await;
    prompt(&mut h, 2, "then this").await;
    let store = h.crash().await;
    let meta = store.meta().await.unwrap().unwrap();
    let before = log(&store).await;

    let now = core_schema::ids::UnixMillis(9_000_000_000_000);
    assert!(
        acp_worker::retitle::retitle(&store, Some("stopped".to_owned()), now)
            .await
            .unwrap()
    );
    let after = log(&store).await;
    let mut expected: Vec<Event> = before.into_iter().filter(|e| e != &user("live")).collect();
    expected.push(user("stopped"));
    assert_eq!(after, expected, "only the title changed");
    let kept = store.meta().await.unwrap().unwrap();
    assert_eq!(
        (kept.fence_epoch, kept.turn, kept.updated_at),
        (meta.fence_epoch, meta.turn, now)
    );
    assert_eq!(kept.next_seq, Seq(meta.next_seq.0 + 1));

    // The same title again, and a title taken back twice: written once.
    assert!(
        !acp_worker::retitle::retitle(&store, Some("stopped".to_owned()), now)
            .await
            .unwrap()
    );
    assert!(
        acp_worker::retitle::retitle(&store, None, now)
            .await
            .unwrap()
    );
    assert!(
        !acp_worker::retitle::retitle(&store, None, now)
            .await
            .unwrap()
    );
    assert!(
        log(&store)
            .await
            .contains(&Event::StateUpdate(StateField::UserTitle(None)))
    );
}
