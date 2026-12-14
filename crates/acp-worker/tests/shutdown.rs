//! Round J #7. Shutdown during a permission request must settle the log and exit.

mod support;

use std::time::Duration;

use acp_worker::runtime::Stopped;
use core_schema::event::{Decision, Event};
use core_schema::ids::{PromptId, Seq, TurnId};
use core_schema::worker::{WorkerReply, WorkerRequest};
use support::{Harness, log, text};
use testkit::acp::{Protocol, Script, Step};

async fn shutdown_while_waiting(protocol: Protocol) {
    let dir = tempfile::tempdir().unwrap();
    let script = Script {
        turns: vec![vec![Step::Ask {
            tool: "t1".into(),
            options: vec![("allow".into(), "Allow".into(), "allow_once".into())],
        }]],
        ..Script::default()
    };
    let mut h = Harness::start(protocol, script, dir.path(), None);
    let reply = h
        .ask(WorkerRequest::Subscribe {
            after: Seq(0),
            arbiter: false,
            live: true,
        })
        .await;
    assert!(matches!(reply, Ok(WorkerReply::CaughtUp { .. })));
    h.ask(WorkerRequest::Prompt {
        id: PromptId([1; 16]),
        content: text("go"),
    })
    .await
    .unwrap();
    let (request, fence) = h
        .event(|e| match e {
            Event::ApprovalRequested(r) => Some((r.request_id, r.fence_epoch)),
            _ => None,
        })
        .await;

    // The fake waits for the decision or cancellation. It defers session/close
    // while blocked, so waiting synchronously for its close reply can hang.
    assert_eq!(
        h.ask(WorkerRequest::Shutdown).await,
        Ok(WorkerReply::ShuttingDown)
    );
    let acknowledged = log(&h.store).await;
    let (reason, store) = tokio::time::timeout(Duration::from_secs(8), h.stopped())
        .await
        .expect("shutdown hung with an unanswered permission");
    assert_eq!(reason, Stopped::Shutdown);

    // Check the original log, before Core::start could repair an orphaned turn.
    let stopped = log(&store).await;
    for (when, events) in [
        ("at acknowledgement", acknowledged),
        ("after exit", stopped),
    ] {
        let ended = events.iter().any(|e| {
            matches!(
                e,
                Event::TurnEnded {
                    turn: TurnId(1),
                    ..
                }
            )
        });
        let cancelled = events.iter().any(|e| {
            matches!(e, Event::ApprovalResolved(r)
            if r.request_id == request && r.fence_epoch == fence
                && r.by_device.is_none() && r.decision == Decision::Cancelled)
        });
        assert!(
            ended && cancelled,
            "{protocol:?} {when}: turn ended = {ended}, approval cancelled = {cancelled}"
        );
    }
}

#[tokio::test]
async fn shutdown_during_v1_permission() {
    shutdown_while_waiting(Protocol::V1).await;
}

#[tokio::test]
async fn shutdown_during_v2_permission() {
    shutdown_while_waiting(Protocol::V2).await;
}

#[tokio::test]
async fn shutdown_stops_retries_for_a_missing_executable() {
    use acp_worker::core::SteerPolicy;
    use acp_worker::link::{self, AgentSpawn, FromAgent, Launch, LinkConfig, Open, Shared};
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let config = LinkConfig {
        agent: AgentSpawn::Process(Launch {
            program: dir.path().join("no-such-agent"),
            args: vec![],
            env: vec![],
        }),
        cwd: dir.path().to_owned(),
        dirs: vec![],
        open: Open::Serve,
        mcp: vec![],
        v1_steering: SteerPolicy::Queue,
        terminals: None,
        client_name: "collie".into(),
        client_version: "test".into(),
    };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let shared = Arc::new(Shared::new(config, None, tx, &testkit::SeqRng::new(7)));
    let task = tokio::spawn(link::run(shared.clone()));
    // The worker has no Ready sender with which to stop this connection.
    let failed = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("the missing executable should cause a restart");
    assert!(matches!(failed, Some(FromAgent::Restarting { .. })));
    shared.stop();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("shutdown did not stop the restart loop")
        .unwrap();
    assert!(rx.try_recv().is_err(), "restarted despite shutdown");
}
