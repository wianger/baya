//! The v1 upgrade is lossless (design §6, P5 acceptance): the testkit's
//! fake agent plays one script as v2 and as v1, and the session logs the
//! worker writes are equal field by field, with no adapter gap.

mod support;

use std::collections::BTreeMap;
use std::time::Duration;

use core_schema::event::{Decision, Event, EventKey, NoticeSource, StateField, StopReason};
use core_schema::ids::{DeviceId, PromptId, Seq, TurnId};
use core_schema::worker::{WorkerReply, WorkerRequest};
use support::{Harness, text};
use testkit::acp::{Log, Protocol, Script, Step};

const PATCH: &str = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n one\n-two\n+2\n";

fn s(text: &str) -> String {
    text.to_owned()
}

fn script() -> Script {
    Script {
        modes: Some((s("ask"), vec![(s("ask"), s("Ask")), (s("code"), s("Code"))])),
        commands: vec![(s("review"), s("Review the diff"))],
        turns: vec![vec![
            Step::Think {
                message: s("m1"),
                text: s("Let me look."),
            },
            Step::Say {
                message: s("m2"),
                text: s("I'll fix "),
            },
            Step::Say {
                message: s("m2"),
                text: s("the bug."),
            },
            Step::Tool {
                id: s("t1"),
                title: s("Edit src/lib.rs"),
                kind: s("edit"),
            },
            Step::Edit {
                tool: s("t1"),
                file: s("src/lib.rs"),
                old: Some(s("one\ntwo\n")),
                new: s("one\n2\n"),
                patch: s(PATCH),
            },
            Step::Ask {
                tool: s("t1"),
                options: vec![
                    (s("allow"), s("Allow"), s("allow_once")),
                    (s("reject"), s("Reject"), s("reject_once")),
                ],
            },
            Step::ToolStatus {
                id: s("t1"),
                status: s("completed"),
            },
            Step::Plan(vec![
                (s("Fix the bug"), s("high"), s("completed")),
                (s("Run the tests"), s("medium"), s("pending")),
            ]),
            Step::Title(s("Fix the bug")),
            Step::Usage {
                used: 1_200,
                size: 200_000,
            },
            Step::Say {
                message: s("m3"),
                text: s("Done."),
            },
        ]],
        ..Script::default()
    }
}

struct Run {
    events: Vec<Event>,
    logs: Vec<Log>,
}

async fn play(protocol: Protocol, worktree: &std::path::Path) -> Run {
    let mut h = Harness::start(protocol, script(), worktree, None);
    let caught_up = h
        .ask(WorkerRequest::Subscribe {
            after: Seq(0),
            arbiter: false,
            live: true,
        })
        .await;
    assert!(matches!(caught_up, Ok(WorkerReply::CaughtUp { .. })));
    let accepted = h
        .ask(WorkerRequest::Prompt {
            id: PromptId([9; 16]),
            content: text("Fix the bug in src/lib.rs"),
        })
        .await;
    // Accepted at once, or queued until the agent is up: turn 1 either way.
    assert!(matches!(
        accepted,
        Ok(WorkerReply::PromptAccepted { turn: TurnId(1) }
            | WorkerReply::PromptQueued {
                turn_target: TurnId(1)
            })
    ));
    let (request_id, fence_epoch) = h
        .event(|e| match e {
            Event::ApprovalRequested(r) => Some((r.request_id, r.fence_epoch)),
            _ => None,
        })
        .await;
    let resolved = h
        .ask(WorkerRequest::Resolve {
            request_id,
            fence_epoch,
            by_device: DeviceId::from_static("d3"),
            decision: Decision::Selected(s("allow")),
        })
        .await;
    assert_eq!(resolved, Ok(WorkerReply::Resolved));
    h.event(|e| matches!(e, Event::TurnEnded { .. }).then_some(()))
        .await;
    let logs = h.logs.clone();
    let store = h.shutdown().await;
    let events = support::log(&store).await;
    // The agent's connection ends with the worker.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let logs = logs.lock().unwrap().clone();
    Run { events, logs }
}

/// The log by entity, without what differs by design: the negotiated
/// protocol.
fn materialized(events: &[Event]) -> BTreeMap<EventKey, Event> {
    events
        .iter()
        .filter(|e| !matches!(e, Event::StateUpdate(StateField::Agent(_))))
        .map(|e| (e.key(), e.clone()))
        .collect()
}

fn gaps(events: &[Event]) -> Vec<&Event> {
    events
        .iter()
        .filter(|e| matches!(e, Event::Notice(n) if matches!(n.source, NoticeSource::AdapterGap { .. })))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn v1_upgrades_to_exactly_what_v2_says() {
    // One worktree: file changes name it.
    let worktree = tempfile::tempdir().unwrap();
    let v2 = play(Protocol::V2, worktree.path()).await;
    let v1 = play(Protocol::V1, worktree.path()).await;

    assert_eq!(gaps(&v2.events), Vec::<&Event>::new(), "v2 gaps");
    assert_eq!(gaps(&v1.events), Vec::<&Event>::new(), "v1 gaps");
    // v2 is offered first; the v1 agent is then started afresh and
    // initialized as v1.
    let offered = |logs: &[Log]| {
        let mut offered: Vec<_> = logs.iter().map(|l| l.offered).collect();
        offered.sort_unstable();
        offered
    };
    assert_eq!(offered(&v2.logs), vec![Some(2)]);
    assert_eq!(offered(&v1.logs), vec![Some(1), Some(2)]);
    assert_eq!(
        v1.logs.iter().map(|l| l.answers.len()).sum::<usize>(),
        1,
        "the v1 agent got its answer"
    );

    let (v2, v1) = (materialized(&v2.events), materialized(&v1.events));
    for (key, event) in &v2 {
        assert_eq!(v1.get(key), Some(event), "v1 differs at {key:?}");
    }
    for key in v1.keys() {
        assert!(v2.contains_key(key), "v1 has {key:?}, v2 does not");
    }
    let ended = v2.values().find_map(|e| match e {
        Event::TurnEnded { stop, .. } => Some(stop.clone()),
        _ => None,
    });
    assert_eq!(ended, Some(Some(StopReason::EndTurn)));
}
