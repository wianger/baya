//! Round J #5. Apply the accompanying testkit.patch at the workspace root.

mod support;

use core_schema::event::{Decision, Event, StopReason};
use core_schema::ids::{DeviceId, FenceEpoch, PromptId, RequestId, Seq, TurnId};
use core_schema::worker::{WorkerReply, WorkerRequest};
use support::{Harness, log, text};
use testkit::acp::{Protocol, Script, Step};

fn ask(tool: &str) -> Step {
    Step::Ask {
        tool: tool.to_owned(),
        options: vec![("allow".into(), "Allow".into(), "allow_once".into())],
    }
}

fn allow(request_id: RequestId, fence_epoch: FenceEpoch) -> WorkerRequest {
    WorkerRequest::Resolve {
        request_id,
        fence_epoch,
        by_device: DeviceId::from_static("d3"),
        decision: Decision::Selected("allow".into()),
    }
}

#[tokio::test]
async fn late_v2_prompt_error_cannot_end_the_next_turn() {
    let dir = tempfile::tempdir().unwrap();
    let script = Script {
        late_first_refusal: true,
        turns: vec![vec![ask("first")], vec![ask("second")]],
        ..Script::default()
    };
    let mut h = Harness::start(Protocol::V2, script, dir.path(), None);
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
        content: text("first"),
    })
    .await
    .unwrap();

    // Permission one holds the first prompt open until the second is queued.
    let first = h
        .event(|e| match e {
            Event::ApprovalRequested(r) => Some(allow(r.request_id, r.fence_epoch)),
            _ => None,
        })
        .await;
    let queued = h
        .ask(WorkerRequest::Prompt {
            id: PromptId([2; 16]),
            content: text("second"),
        })
        .await;
    assert_eq!(
        queued,
        Ok(WorkerReply::PromptQueued {
            turn_target: TurnId(2)
        })
    );
    assert_eq!(h.ask(first).await, Ok(WorkerReply::Resolved));

    // Idle(error) dispatches prompt two. Only on receiving it does the fake
    // send prompt one's JSON-RPC error. Hold turn two open for that response.
    let first_stop = h
        .event(|e| match e {
            Event::TurnEnded {
                turn: TurnId(1),
                stop,
                ..
            } => Some(stop.clone()),
            _ => None,
        })
        .await;
    assert!(
        matches!(first_stop, Some(StopReason::Error(_))),
        "{first_stop:?}"
    );
    let next = h
        .event(|e| match e {
            Event::ApprovalRequested(r) => Some(Ok(allow(r.request_id, r.fence_epoch))),
            Event::TurnEnded {
                turn: TurnId(2),
                stop,
                ..
            } => Some(Err(stop.clone())),
            _ => None,
        })
        .await;
    // Keep every event, including an erroneous end racing our answer.
    h.call(next.expect("the first refusal ended turn two before its permission"));
    let second_stop = h
        .event(|e| match e {
            Event::TurnEnded {
                turn: TurnId(2),
                stop,
                ..
            } => Some(stop.clone()),
            _ => None,
        })
        .await;
    assert_eq!(
        second_stop,
        Some(StopReason::EndTurn),
        "turn two inherited the first refusal"
    );
    let store = h.shutdown().await;
    let turns: Vec<_> = log(&store)
        .await
        .into_iter()
        .filter_map(|e| match e {
            Event::TurnStarted { turn, .. } => Some(turn),
            _ => None,
        })
        .collect();
    assert_eq!(turns, [TurnId(1), TurnId(2)]);
}
