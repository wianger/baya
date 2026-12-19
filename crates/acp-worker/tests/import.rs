//! `acp-worker import`: an agent's own session, its history replayed as v2
//! and v1 replay it, becomes a new session's first events.

mod support;

use std::sync::{Arc, Mutex};

use acp_worker::core::SteerPolicy;
use acp_worker::import::{Ask, import};
use acp_worker::link::{LinkConfig, Open};
use core_schema::event::{BlockContent, Event, Role, StateField, ToolStatus};
use core_schema::ids::UnixMillis;
use testkit::acp::{Kept, Log, Protocol, Script, Step};
use testkit::{ManualClock, MemBlobStore, SeqRng};

fn s(text: &str) -> String {
    text.to_owned()
}

/// A session with a question, an answer, a finished tool call and one the
/// agent left running.
fn kept() -> Kept {
    let tool = |id: &str| Step::Tool {
        id: s(id),
        title: format!("Run {id}"),
        kind: s("execute"),
    };
    Kept {
        id: s("theirs"),
        cwd: s("/w"),
        title: Some(s("Listed title")),
        updated: None,
        dirs: vec![s("/w/also")],
        history: vec![
            Step::User {
                message: s("asked"),
                text: s("What is here?"),
            },
            tool("ls"),
            Step::ToolStatus {
                id: s("ls"),
                status: s("completed"),
            },
            Step::Say {
                message: s("answered"),
                text: s("A workspace."),
            },
            tool("build"),
        ],
    }
}

fn ask(protocol: Protocol, logs: Arc<Mutex<Vec<Log>>>, agent_session: &str) -> Ask {
    ask_marked(protocol, (logs, Arc::default()), agent_session, None)
}

fn ask_marked(
    protocol: Protocol,
    (logs, agents): (Arc<Mutex<Vec<Log>>>, support::Agents),
    agent_session: &str,
    replay_marks: Option<u8>,
) -> Ask {
    let script = Script {
        kept: vec![kept()],
        replay_marks,
        ..Script::default()
    };
    Ask {
        link: LinkConfig {
            agent: support::connector(protocol, Arc::new(script), logs, agents),
            cwd: std::env::temp_dir(),
            dirs: vec!["/w/also".into()],
            open: Open::Import,
            mcp: Vec::new(),
            v1_steering: SteerPolicy::CancelAndMerge,
            terminals: None,
            client_name: s("collie"),
            client_version: s("test"),
        },
        agent_session: s(agent_session),
        title: Some(s("Listed title")),
    }
}

fn text(blocks: &[core_schema::event::Block]) -> String {
    blocks
        .iter()
        .filter_map(|b| match &b.content {
            BlockContent::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_history_becomes_a_sessions_first_events() {
    for protocol in [Protocol::V2, Protocol::V1] {
        let clock = ManualClock::new(UnixMillis(1_000));
        let blobs = MemBlobStore::new(clock.clone());
        let logs = Arc::default();
        let agents: support::Agents = Arc::default();
        let imported = import(
            ask_marked(
                protocol,
                (Arc::clone(&logs), Arc::clone(&agents)),
                "theirs",
                None,
            ),
            &blobs,
            &clock,
            Arc::new(SeqRng::new(7)),
        )
        .await
        .unwrap_or_else(|e| panic!("{protocol:?}: {e}"));
        assert_eq!(imported.meta.agent_session.as_deref(), Some("theirs"));

        let events: Vec<&Event> = imported.events.iter().map(|p| &p.event).collect();
        let messages: Vec<(Role, String)> = events
            .iter()
            .filter_map(|e| match e {
                Event::MessageUpsert(m) => Some((m.role.clone(), text(&m.blocks))),
                _ => None,
            })
            .collect();
        assert_eq!(
            messages,
            vec![
                (Role::User, s("What is here?")),
                (Role::Agent, s("A workspace.")),
            ],
            "{protocol:?}"
        );
        let tools: Vec<(String, ToolStatus)> = events
            .iter()
            .filter_map(|e| match e {
                Event::ToolCallUpsert(t) => Some((t.id.0.clone(), t.status.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            tools,
            vec![
                (acp_worker::ids::agent(None, "ls"), ToolStatus::Completed),
                (acp_worker::ids::agent(None, "build"), ToolStatus::Cancelled),
            ],
            "{protocol:?}: what the agent left running ended with it"
        );
        assert!(
            events.contains(&&Event::StateUpdate(StateField::Title(s("Listed title")))),
            "{protocol:?}"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Event::TurnStarted { .. } | Event::TurnEnded { .. })),
            "{protocol:?}: nothing ran here"
        );
        // Sequence numbers are the log's: dense, in order.
        let seqs: Vec<u64> = imported.events.iter().map(|p| p.updated_seq.0).collect();
        assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{protocol:?}");
        assert!(imported.meta.next_seq.0 > *seqs.last().unwrap());

        // The last connection's: a v1 agent is probed as v2 first.
        // Each fake agent's log is in once its task is done.
        let done: Vec<_> = std::mem::take(&mut *agents.lock().unwrap());
        for agent in done {
            agent.await.unwrap();
        }
        let logs = logs.lock().unwrap();
        let log = logs.last().unwrap();
        assert_eq!(log.resumed, vec![s("theirs")], "{protocol:?}");
        assert_eq!(log.dirs_offered, vec![vec![s("/w/also")]], "{protocol:?}");
        assert!(log.mcp_offered.iter().all(Vec::is_empty));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_the_agent_cannot_open_is_not_imported() {
    for protocol in [Protocol::V2, Protocol::V1] {
        let clock = ManualClock::new(UnixMillis(1_000));
        let blobs = MemBlobStore::new(clock.clone());
        let failed = import(
            ask(protocol, Arc::default(), "unknown"),
            &blobs,
            &clock,
            Arc::new(SeqRng::new(7)),
        )
        .await;
        let why = failed.expect_err("an import of nothing");
        assert!(why.contains("no such session"), "{protocol:?}: {why}");
    }
}

/// A v2 replay is whole only once the agent says so, once: without the
/// marker, or with two, nothing is imported.
#[tokio::test(flavor = "multi_thread")]
async fn a_replay_not_marked_complete_once_is_not_imported() {
    for marks in [0, 2] {
        let clock = ManualClock::new(UnixMillis(1_000));
        let blobs = MemBlobStore::new(clock.clone());
        let failed = import(
            ask_marked(
                Protocol::V2,
                (Arc::default(), Arc::default()),
                "theirs",
                Some(marks),
            ),
            &blobs,
            &clock,
            Arc::new(SeqRng::new(7)),
        )
        .await;
        let why = failed.expect_err("an unmarked replay imported");
        assert!(why.contains("replay was complete"), "{marks}: {why}");
    }
}
