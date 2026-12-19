//! The session core: turns, queue, steering, approvals and the fence.

use std::sync::Arc;
use std::time::Duration;

use acp_worker::core::{AgentCommand, Core, Now, SteerPolicy, Steering};
use acp_worker::fold::Changed;
use acp_worker::patch::{AgentApproval, ApprovalChoice, ApprovalPatch, Canonical, ToolCallPatch};
use core_schema::event::{
    Activity, AgentInfo, ApprovalKind, Block, BlockContent, Decision, Event, EventKey, Role,
    StateField, StopReason,
};
use core_schema::ids::{
    DeviceId, FenceEpoch, MessageId, PromptId, RequestId, ToolCallId, TurnId, UnixMillis,
};
use core_schema::worker::{WorkerError, WorkerReply};
use testkit::SeqRng;

const NOW: Now = Now {
    wall: UnixMillis(1_000),
    mono: Duration::from_secs(5),
};

fn core(steering: Steering) -> Core {
    let mut core = Core::start(Vec::new(), None, steering, Arc::new(SeqRng::new(7)), NOW);
    core.agent_ready(info(), "agent-1".to_owned(), steering, NOW);
    core.take_effects();
    core
}

fn info() -> AgentInfo {
    AgentInfo {
        name: "fake".to_owned(),
        title: None,
        version: "1".to_owned(),
        protocol: 2,
        prompt: core_schema::event::PromptSupport::default(),
    }
}

fn text(s: &str) -> Vec<Block> {
    vec![Block {
        id: core_schema::ids::BlockId(0),
        content: BlockContent::Text(s.to_owned()),
    }]
}

fn pid(n: u8) -> PromptId {
    PromptId([n; 16])
}

fn activity(core: &mut Core, a: Activity) {
    core.apply(Canonical::Activity(a), NOW);
}

fn idle(core: &mut Core) {
    activity(
        core,
        Activity::Idle {
            stop: Some(StopReason::EndTurn),
        },
    );
}

fn events(core: &mut Core) -> Vec<Event> {
    let changed = core.take_effects().changed;
    written(core, &changed)
}

/// What `changed` wrote: each entity as it is now.
fn written(core: &Core, changed: &[Changed]) -> Vec<Event> {
    changed
        .iter()
        .map(|c| core.entities().current(&c.key).unwrap().event.clone())
        .collect()
}

fn ask(core: &mut Core, handle: u64) -> (RequestId, FenceEpoch) {
    core.apply(
        Canonical::Approval(ApprovalPatch {
            handle: AgentApproval(handle),
            tool: None,
            tool_call: None,
            command: None,
            title: "Run tests".to_owned(),
            summary: None,
            options: vec![ApprovalChoice {
                id: "allow".to_owned(),
                label: "Allow".to_owned(),
                kind: ApprovalKind::AllowOnce,
            }],
        }),
        NOW,
    );
    events(core)
        .into_iter()
        .find_map(|e| match e {
            Event::ApprovalRequested(r) => Some((r.request_id, r.fence_epoch)),
            _ => None,
        })
        .unwrap()
}

#[test]
fn a_prompt_starts_a_turn_that_ends_when_the_agent_goes_idle() {
    let mut core = core(Steering::Native);
    assert_eq!(
        core.prompt(pid(1), text("hi"), NOW),
        Ok(WorkerReply::PromptAccepted { turn: TurnId(1) })
    );
    let effects = core.take_effects();
    assert_eq!(
        effects.agent,
        vec![AgentCommand::Prompt {
            turn: TurnId(1),
            prompts: vec![(pid(1), text("hi"))],
        }]
    );
    assert!(
        written(&core, &effects.changed).contains(&Event::TurnStarted {
            turn: TurnId(1),
            at: NOW.wall,
        })
    );
    // An idle report before the agent was active is a stale snapshot.
    idle(&mut core);
    assert_eq!(core.running_turn(), Some(TurnId(1)));
    activity(&mut core, Activity::Running);
    idle(&mut core);
    assert_eq!(core.running_turn(), None);
    assert!(events(&mut core).contains(&Event::TurnEnded {
        turn: TurnId(1),
        stop: Some(StopReason::EndTurn),
        at: NOW.wall,
        elapsed_ms: Some(0),
    }));
}

#[test]
fn a_turn_records_when_it_ended_and_how_long_it_ran_by_the_monotonic_clock() {
    let mut core = core(Steering::Native);
    let start = Now {
        wall: UnixMillis(7_200_000),
        ..NOW
    };
    core.prompt(pid(1), text("hi"), start).unwrap();
    core.apply(Canonical::Activity(Activity::Running), start);
    // The wall clock steps back an hour mid-turn; the length does not care.
    let later = Now {
        wall: UnixMillis(start.wall.0 + 12_345 - 3_600_000),
        mono: start.mono + Duration::from_millis(12_345),
    };
    core.apply(
        Canonical::Activity(Activity::Idle {
            stop: Some(StopReason::EndTurn),
        }),
        later,
    );
    assert!(events(&mut core).contains(&Event::TurnEnded {
        turn: TurnId(1),
        stop: Some(StopReason::EndTurn),
        at: later.wall,
        elapsed_ms: Some(12_345),
    }));
}

#[test]
fn prompts_during_a_turn_queue_and_start_the_next_together() {
    let mut core = core(Steering::Native);
    core.prompt(pid(1), text("one"), NOW).unwrap();
    activity(&mut core, Activity::Running);
    assert_eq!(
        core.prompt(pid(2), text("two"), NOW),
        Ok(WorkerReply::PromptQueued {
            turn_target: TurnId(2)
        })
    );
    assert_eq!(
        core.prompt(pid(3), text("three"), NOW),
        Ok(WorkerReply::PromptQueued {
            turn_target: TurnId(2)
        })
    );
    // A retried prompt is recognized.
    assert_eq!(
        core.prompt(pid(2), text("two"), NOW),
        Ok(WorkerReply::PromptQueued {
            turn_target: TurnId(2)
        })
    );
    core.take_effects();
    idle(&mut core);
    let effects = core.take_effects();
    assert_eq!(
        effects.agent,
        vec![AgentCommand::Prompt {
            turn: TurnId(2),
            prompts: vec![(pid(2), text("two")), (pid(3), text("three"))],
        }]
    );
    assert_eq!(
        core.prompt(pid(1), text("one"), NOW),
        Ok(WorkerReply::PromptAccepted { turn: TurnId(1) })
    );
}

#[test]
fn native_steering_joins_the_running_turn() {
    let mut core = core(Steering::Native);
    core.prompt(pid(1), text("go"), NOW).unwrap();
    assert_eq!(
        core.steer(TurnId(2), text("x")),
        Err(WorkerError::NotRunning)
    );
    assert_eq!(
        core.steer(TurnId(1), text("faster")),
        Ok(WorkerReply::SteerAccepted { turn: TurnId(1) })
    );
    assert!(core.take_effects().agent.contains(&AgentCommand::Steer {
        turn: TurnId(1),
        content: text("faster"),
    }));
}

#[test]
fn emulated_steering_cancels_once_and_merges_into_the_next_turn() {
    let steering = Steering::Emulated(SteerPolicy::CancelAndMerge);
    let mut core = core(steering);
    core.prompt(pid(1), text("go"), NOW).unwrap();
    activity(&mut core, Activity::Running);
    core.take_effects();
    assert_eq!(
        core.steer(TurnId(1), text("a")),
        Ok(WorkerReply::SteerQueued {
            turn_target: TurnId(2)
        })
    );
    assert_eq!(
        core.steer(TurnId(1), text("b")),
        Ok(WorkerReply::SteerQueued {
            turn_target: TurnId(2)
        })
    );
    let agent = core.take_effects().agent;
    assert_eq!(agent, vec![AgentCommand::Cancel { turn: TurnId(1) }]);
    activity(
        &mut core,
        Activity::Idle {
            stop: Some(StopReason::Cancelled),
        },
    );
    let agent = core.take_effects().agent;
    let [AgentCommand::Prompt { turn, prompts }] = agent.as_slice() else {
        panic!("{agent:?}");
    };
    assert_eq!(*turn, TurnId(2));
    let merged: Vec<_> = prompts.iter().map(|(_, c)| c.clone()).collect();
    assert_eq!(merged, vec![text("a"), text("b")]);
}

#[test]
fn queue_policy_waits_for_the_turn_to_end() {
    let steering = Steering::Emulated(SteerPolicy::Queue);
    let mut core = core(steering);
    core.prompt(pid(1), text("go"), NOW).unwrap();
    core.take_effects();
    core.steer(TurnId(1), text("later")).unwrap();
    assert_eq!(core.take_effects().agent, Vec::new());
}

#[test]
fn approvals_resolve_once_within_their_fence() {
    let mut core = core(Steering::Native);
    core.prompt(pid(1), text("go"), NOW).unwrap();
    activity(&mut core, Activity::Running);
    core.take_effects();
    let (request, fence) = ask(&mut core, 9);
    let device = DeviceId::from_static("d1");
    assert_eq!(
        core.resolve(
            request,
            FenceEpoch(fence.0 - 1),
            device,
            Decision::Cancelled
        ),
        Err(WorkerError::Stale)
    );
    assert_eq!(
        core.resolve(
            request,
            fence,
            device,
            Decision::Selected("nope".to_owned())
        ),
        Err(WorkerError::Refused("no option \"nope\"".to_owned()))
    );
    assert_eq!(
        core.resolve(
            request,
            fence,
            device,
            Decision::Selected("allow".to_owned())
        ),
        Ok(WorkerReply::Resolved)
    );
    assert!(core.take_effects().agent.contains(&AgentCommand::Resolve {
        handle: AgentApproval(9),
        decision: Decision::Selected("allow".to_owned()),
    }));
    assert_eq!(
        core.resolve(request, fence, device, Decision::Cancelled),
        Err(WorkerError::AlreadyResolved)
    );
    assert_eq!(
        core.resolve(RequestId([0; 16]), fence, device, Decision::Cancelled),
        Err(WorkerError::NotFound)
    );
}

#[test]
fn a_turn_ending_withdraws_its_questions_and_moves_the_fence() {
    let mut core = core(Steering::Native);
    core.prompt(pid(1), text("go"), NOW).unwrap();
    activity(&mut core, Activity::Running);
    let (request, fence) = ask(&mut core, 3);
    idle(&mut core);
    let effects = core.take_effects();
    assert!(effects.agent.contains(&AgentCommand::Resolve {
        handle: AgentApproval(3),
        decision: Decision::Cancelled,
    }));
    core.prompt(pid(2), text("again"), NOW).unwrap();
    assert!(core.fence() > fence);
    assert_eq!(
        core.resolve(
            request,
            fence,
            DeviceId::from_static("d1"),
            Decision::Cancelled
        ),
        Err(WorkerError::Stale)
    );
}

#[test]
fn an_agent_asking_while_idle_starts_a_turn() {
    let mut core = core(Steering::Native);
    ask(&mut core, 1);
    assert_eq!(core.running_turn(), Some(TurnId(1)));
}

#[test]
fn restarting_makes_old_decisions_stale_and_ends_the_orphaned_turn() {
    let rng = Arc::new(SeqRng::new(1));
    let mut first = Core::start(Vec::new(), None, Steering::Native, rng.clone(), NOW);
    first.agent_ready(info(), "agent-1".to_owned(), Steering::Native, NOW);
    first.prompt(pid(1), text("go"), NOW).unwrap();
    activity(&mut first, Activity::Running);
    // Queued in the opposite order of their IDs.
    first.prompt(pid(9), text("first"), NOW).unwrap();
    first.prompt(pid(2), text("second"), NOW).unwrap();
    let (request, fence) = ask(&mut first, 1);
    first.take_effects();
    let log = first.entities().since(core_schema::ids::Seq(0));
    let meta = first.meta(NOW.wall);

    let mut second = Core::start(log, Some(meta), Steering::Native, rng, NOW);
    assert!(second.fence() > fence);
    assert_eq!(second.agent_session(), Some("agent-1"));
    let restarted = events(&mut second);
    assert!(restarted.iter().any(|e| matches!(
        e,
        Event::TurnEnded {
            turn: TurnId(1),
            stop: Some(StopReason::Error(_)),
            elapsed_ms: None,
            ..
        }
    )));
    assert_eq!(
        second.resolve(
            request,
            fence,
            DeviceId::from_static("d1"),
            Decision::Cancelled
        ),
        Err(WorkerError::Stale)
    );
    // The queued prompts start once the agent is back, in their order.
    second.agent_ready(info(), "agent-1".to_owned(), Steering::Native, NOW);
    let agent = second.take_effects().agent;
    assert_eq!(
        agent,
        vec![AgentCommand::Prompt {
            turn: TurnId(2),
            prompts: vec![(pid(9), text("first")), (pid(2), text("second"))],
        }]
    );
}

#[test]
fn unmapped_messages_become_visible_notices() {
    let mut core = core(Steering::Native);
    core.apply(
        Canonical::Gap {
            raw: "{\"sessionUpdate\":\"x\"}".to_owned(),
        },
        NOW,
    );
    assert_eq!(core.gaps(), 1);
    let notice = events(&mut core)
        .into_iter()
        .find(|e| matches!(e, Event::Notice(_)))
        .unwrap();
    assert!(matches!(notice.key(), EventKey::Notice(_)));
    core.apply(
        Canonical::MessageChunk {
            id: MessageId("m".to_owned()),
            role: Role::Agent,
            content: BlockContent::Text("x".to_owned()),
        },
        NOW,
    );
    core.apply(Canonical::State(StateField::Title("t".to_owned())), NOW);
    assert_eq!(core.take_effects().changed.len(), 2);
}

#[test]
fn an_abort_drops_the_queue_and_ends_only_the_running_turn() {
    let rng = Arc::new(SeqRng::new(3));
    let mut first = Core::start(Vec::new(), None, Steering::Native, rng.clone(), NOW);
    first.agent_ready(info(), "agent-1".to_owned(), Steering::Native, NOW);
    first.prompt(pid(1), text("go"), NOW).unwrap();
    activity(&mut first, Activity::Running);
    first.prompt(pid(2), text("later"), NOW).unwrap();
    first.take_effects();

    assert_eq!(first.abort(), WorkerReply::CancelSent);
    let aborted = events(&mut first);
    assert!(
        aborted.contains(&Event::PromptDropped(pid(2))),
        "{aborted:?}"
    );
    assert!(
        !aborted.iter().any(|e| matches!(e, Event::TurnEnded { .. })),
        "{aborted:?}"
    );
    // Turn 1 runs until the agent stops it, then ends as itself.
    assert_eq!(first.running_turn(), Some(TurnId(1)));
    activity(
        &mut first,
        Activity::Idle {
            stop: Some(StopReason::Cancelled),
        },
    );
    assert_eq!(first.running_turn(), None);
    assert!(events(&mut first).contains(&Event::TurnEnded {
        turn: TurnId(1),
        stop: Some(StopReason::Cancelled),
        at: NOW.wall,
        elapsed_ms: Some(0),
    }));
    // The dropped prompt is not taken again, and no turn number was spent.
    assert!(matches!(
        first.prompt(pid(2), text("later"), NOW),
        Err(WorkerError::Refused(_))
    ));
    assert_eq!(
        first.prompt(pid(3), text("next"), NOW),
        Ok(WorkerReply::PromptAccepted { turn: TurnId(2) })
    );
    first.take_effects();

    // It stays dropped across a restart.
    let log = first.entities().since(core_schema::ids::Seq(0));
    let meta = first.meta(NOW.wall);
    let mut second = Core::start(log, Some(meta), Steering::Native, rng, NOW);
    second.agent_ready(info(), "agent-1".to_owned(), Steering::Native, NOW);
    let agent = second.take_effects().agent;
    assert!(
        !agent.iter().any(|c| matches!(
            c,
            AgentCommand::Prompt { prompts, .. } if prompts.iter().any(|(id, _)| *id == pid(2))
        )),
        "{agent:?}"
    );
}

#[test]
fn an_abort_before_the_agent_is_ready_writes_no_turn() {
    let mut core = Core::start(
        Vec::new(),
        None,
        Steering::Native,
        Arc::new(SeqRng::new(4)),
        NOW,
    );
    core.prompt(pid(1), text("early"), NOW).unwrap();
    core.take_effects();
    core.abort();
    let aborted = events(&mut core);
    assert_eq!(aborted, vec![Event::PromptDropped(pid(1))]);
    core.agent_ready(info(), "agent-1".to_owned(), Steering::Native, NOW);
    assert_eq!(core.take_effects().agent, Vec::new());
}

/// A host clock set back never makes the log's meta go backwards: it
/// stays at the latest time it had, so the store takes every write.
#[test]
fn the_meta_time_never_goes_backwards() {
    let rng = Arc::new(SeqRng::new(3));
    let first = Core::start(Vec::new(), None, Steering::Native, rng.clone(), NOW);
    let ahead = first.meta(UnixMillis(20_000));
    assert_eq!(ahead.updated_at, UnixMillis(20_000));
    let again = Core::start(Vec::new(), Some(ahead), Steering::Native, rng, NOW);
    assert_eq!(
        again.meta(UnixMillis(19_999)).updated_at,
        UnixMillis(20_000)
    );
    assert_eq!(
        again.meta(UnixMillis(25_000)).updated_at,
        UnixMillis(25_000)
    );
    assert_eq!(again.meta(UnixMillis(1)).updated_at, UnixMillis(25_000));
}

/// Messages as they are written now, by ID: each with its text.
fn messages(core: &Core) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for persisted in core.entities().iter() {
        if let Event::MessageUpsert(m) = &persisted.event {
            let text = m
                .blocks
                .iter()
                .filter_map(|b| b.content.text())
                .collect::<String>();
            out.push((m.id.0.clone(), text));
        }
    }
    out
}

fn chunk(core: &mut Core, id: &str, text: &str) {
    core.apply(
        Canonical::MessageChunk {
            id: MessageId(id.to_owned()),
            role: Role::Agent,
            content: BlockContent::Text(text.to_owned()),
        },
        NOW,
    );
}

/// A message ID an agent streams into again in a later turn is kept
/// apart, said once, all of that turn's pieces in one message of its own;
/// a whole message under an old ID replaces it; nothing replayed outside a
/// turn is remapped.
#[test]
fn a_message_id_reused_in_a_later_turn_is_a_message_of_its_own() {
    let mut core = core(Steering::Native);
    // Replayed before any turn: one message, however often its ID comes.
    chunk(&mut core, "old", "a");
    chunk(&mut core, "old", "b");
    core.prompt(pid(1), text("one"), NOW).unwrap();
    activity(&mut core, Activity::Running);
    chunk(&mut core, "done", "done");
    idle(&mut core);
    core.take_effects();
    core.prompt(pid(2), text("two"), NOW).unwrap();
    activity(&mut core, Activity::Running);
    for piece in ["do", "n", "e", " ag", "ain"] {
        chunk(&mut core, "done", piece);
    }
    let warnings = core.take_effects().warnings;
    assert_eq!(warnings.len(), 1, "said once: {warnings:?}");
    idle(&mut core);
    let mut seen = messages(&core);
    seen.sort();
    assert_eq!(
        seen,
        [
            ("done".to_owned(), "done".to_owned()),
            ("g:2:done".to_owned(), "done again".to_owned()),
            ("old".to_owned(), "ab".to_owned()),
        ]
    );
    // A whole message under an old ID replaces it, as ACP lets it.
    core.prompt(pid(3), text("three"), NOW).unwrap();
    activity(&mut core, Activity::Running);
    core.apply(
        Canonical::MessageContent {
            id: MessageId("old".to_owned()),
            role: Role::Agent,
            blocks: Some(vec![BlockContent::Text("replaced".to_owned())]),
        },
        NOW,
    );
    assert_eq!(core.take_effects().warnings, Vec::<String>::new());
    assert!(messages(&core).contains(&("old".to_owned(), "replaced".to_owned())));
}

/// Tool `id` as the agent names it, written as the adapters write it.
fn agents(id: &str) -> ToolCallId {
    ToolCallId(acp_worker::ids::agent(None, id))
}

fn tool(core: &mut Core, id: &ToolCallId, announced: bool, title: &str) {
    let mut patch = ToolCallPatch::new(id.clone());
    patch.announced = announced;
    patch.title = Some(title.to_owned());
    core.apply(Canonical::ToolCall(patch), NOW);
}

fn tools(core: &Core) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = core
        .entities()
        .iter()
        .filter_map(|p| match &p.event {
            Event::ToolCallUpsert(t) => Some((t.id.0.clone(), t.title.clone())),
            _ => None,
        })
        .collect();
    out.sort();
    out
}

/// The tool each question asked is about.
fn asked_about(core: &Core) -> Vec<Option<String>> {
    core.entities()
        .iter()
        .filter_map(|p| match &p.event {
            Event::ApprovalRequested(r) => Some(r.context.tool_call.as_ref().map(|t| t.0.clone())),
            _ => None,
        })
        .collect()
}

fn approval(handle: u64, tool: Option<ToolCallPatch>, tool_call: Option<ToolCallId>) -> Canonical {
    Canonical::Approval(ApprovalPatch {
        handle: AgentApproval(handle),
        tool,
        tool_call,
        command: None,
        title: "Run it".to_owned(),
        summary: None,
        options: Vec::new(),
    })
}

/// A question about a call the agent announced again in a later turn is
/// about that turn's call: what it carries of the call goes there, and an
/// earlier turn's call is left as it was. A question that itself announces
/// the call again does the same.
#[test]
fn a_question_about_a_call_announced_again_is_about_this_turns_call() {
    let mut core = core(Steering::Native);
    let t = agents("t");
    core.prompt(pid(1), text("one"), NOW).unwrap();
    activity(&mut core, Activity::Running);
    tool(&mut core, &t, true, "first");
    idle(&mut core);
    core.prompt(pid(2), text("two"), NOW).unwrap();
    activity(&mut core, Activity::Running);
    tool(&mut core, &t, true, "second");
    let mut carried = ToolCallPatch::new(t.clone());
    carried.title = Some("second, asked".to_owned());
    core.apply(approval(1, Some(carried), Some(t.clone())), NOW);
    let again = acp_worker::ids::generated(2, &t.0);
    assert_eq!(asked_about(&core), [Some(again.clone())]);
    assert_eq!(
        tools(&core),
        [
            (t.0.clone(), "first".to_owned()),
            (again.clone(), "second, asked".to_owned()),
        ]
    );
    idle(&mut core);
    // Turn three: the question is what announces it again.
    core.prompt(pid(3), text("three"), NOW).unwrap();
    activity(&mut core, Activity::Running);
    let mut announced = ToolCallPatch::new(t.clone());
    announced.announced = true;
    announced.title = Some("third".to_owned());
    core.apply(approval(2, Some(announced), None), NOW);
    let third = acp_worker::ids::generated(3, &t.0);
    let mut asked = asked_about(&core);
    asked.sort();
    assert_eq!(asked, [Some(again), Some(third.clone())]);
    assert!(tools(&core).contains(&(third, "third".to_owned())));
    assert!(tools(&core).contains(&(t.0.clone(), "first".to_owned())));
}

/// What the worker names a reused call can never be what an agent named
/// one, however it spells it; and once the turn that renamed a call is
/// over, an update under the agent's ID goes to the agent's call.
#[test]
fn a_renamed_call_is_its_turns_alone_and_never_an_agents_name() {
    let mut core = core(Steering::Native);
    let t = agents("t");
    let given = acp_worker::ids::generated(2, &t.0);
    // The agent names a call exactly as the worker would name the reuse.
    let lookalike = agents(&given);
    core.prompt(pid(1), text("one"), NOW).unwrap();
    activity(&mut core, Activity::Running);
    tool(&mut core, &t, true, "first");
    tool(&mut core, &lookalike, true, "lookalike");
    idle(&mut core);
    core.prompt(pid(2), text("two"), NOW).unwrap();
    activity(&mut core, Activity::Running);
    tool(&mut core, &t, true, "second");
    idle(&mut core);
    // After the turn: the agent's own call, not turn two's.
    tool(&mut core, &t, false, "first, updated");
    assert_eq!(
        tools(&core),
        [
            (lookalike.0.clone(), "lookalike".to_owned()),
            (t.0.clone(), "first, updated".to_owned()),
            (given, "second".to_owned()),
        ]
    );
}
