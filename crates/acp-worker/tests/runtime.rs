//! The worker runtime with an agent: restarts, the fence and steering
//! (design §6, P5 acceptance).

mod support;

use core_schema::event::{Decision, Event, StopReason};
use core_schema::ids::{DeviceId, FenceEpoch, PromptId, RequestId, Seq, TurnId};
use core_schema::worker::{WorkerError, WorkerReply, WorkerRequest};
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
        Event::TurnEnded { turn: t, stop } if *t == turn => Some(stop.clone()),
        _ => None,
    })
    .await
}

async fn running(h: &mut Harness, turn: TurnId) {
    h.event(|e| matches!(e, Event::TurnStarted { turn: t } if *t == turn).then_some(()))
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
    let store = h.shutdown().await;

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
            stop: Some(StopReason::Error(_))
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
