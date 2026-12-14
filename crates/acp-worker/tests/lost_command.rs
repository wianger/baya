//! Round J #1. A command racing the loss of one agent cannot reach its successor.

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_worker::core::SteerPolicy;
use acp_worker::link::{self, FromAgent, LinkConfig, Open, OutBlock, OutPrompt, Shared, ToAgent};
use acp_worker::patch::Canonical;
use core_schema::event::{Activity, BlockContent};
use core_schema::ids::{PromptId, TurnId};
use testkit::SeqRng;
use testkit::acp::{Protocol, Script};
use tokio::sync::mpsc;

fn prompt(turn: u8, text: &str) -> ToAgent {
    ToAgent::Prompt {
        turn: TurnId(u32::from(turn)),
        prompts: vec![OutPrompt {
            id: PromptId([turn; 16]),
            blocks: vec![OutBlock::Text(text.to_owned())],
            content: vec![BlockContent::Text(text.to_owned())],
        }],
    }
}

async fn ready(rx: &mut mpsc::UnboundedReceiver<FromAgent>) -> mpsc::UnboundedSender<ToAgent> {
    loop {
        match rx.recv().await {
            Some(FromAgent::Ready { commands, .. }) => return commands,
            Some(FromAgent::Events { .. }) => {}
            other => panic!("expected Ready, got {other:?}"),
        }
    }
}

async fn replace(protocol: Protocol) {
    let dir = tempfile::tempdir().unwrap();
    let logs = Arc::new(Mutex::new(Vec::new()));
    let agents = support::Agents::default();
    let config = LinkConfig {
        agent: support::connector(
            protocol,
            Arc::new(Script::default()),
            logs.clone(),
            agents.clone(),
        ),
        cwd: dir.path().to_owned(),
        dirs: vec![],
        open: Open::Serve,
        mcp: vec![],
        v1_steering: SteerPolicy::Queue,
        terminals: None,
        client_name: "collie".into(),
        client_version: "test".into(),
    };
    let (tx, mut rx) = mpsc::unbounded_channel();
    let shared = Arc::new(Shared::new(config, None, tx, &SeqRng::new(7)));
    let link = tokio::spawn(link::run(shared.clone()));
    let old = ready(&mut rx).await;
    agents.lock().unwrap().last().unwrap().abort();

    // Hold Restarting at the runtime boundary. Its select can process a client
    // input before that event, while it still has the first Ready's sender.
    loop {
        match rx.recv().await {
            Some(FromAgent::Restarting { .. }) => break,
            Some(FromAgent::Events { .. }) => {}
            other => panic!("expected loss of agent A, got {other:?}"),
        }
    }
    let stale = old.send(prompt(1, "stale"));
    let current = ready(&mut rx).await;
    current.send(prompt(2, "fresh")).unwrap();
    loop {
        match rx.recv().await {
            Some(FromAgent::Events { events, .. }) => {
                if events
                    .iter()
                    .any(|e| matches!(e, Canonical::Activity(Activity::Idle { .. })))
                {
                    break;
                }
            }
            other => panic!("expected the replacement to finish, got {other:?}"),
        }
    }
    shared.stop();
    link.await.unwrap();
    let tasks = std::mem::take(&mut *agents.lock().unwrap());
    for task in tasks {
        if let Err(e) = task.await {
            assert!(e.is_cancelled(), "{e}");
        }
    }
    // V1 negotiation can produce extra connections with no prompts.
    let logs = logs.lock().unwrap();
    let prompts: Vec<_> = logs.iter().flat_map(|log| &log.prompts).collect();
    assert_eq!(
        prompts,
        [&serde_json::json!([{"type":"text","text":"fresh"}])],
        "{protocol:?}"
    );
    assert!(
        stale.is_err(),
        "{protocol:?} accepted a command on a dead connection"
    );
}

#[tokio::test]
async fn stale_commands_cannot_cross_a_restart() {
    for protocol in [Protocol::V1, Protocol::V2] {
        tokio::time::timeout(Duration::from_secs(10), replace(protocol))
            .await
            .expect("the replacement should run a fresh prompt and stop");
    }
}
