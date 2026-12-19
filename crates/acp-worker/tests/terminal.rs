//! The v1 `terminal` capability (design §6): an agent's commands run in
//! the host's terminal runtime, straight from the worker.

mod support;

#[path = "../../term-herdr/tests/common/isolated.rs"]
mod isolated;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use acp_worker::terminal::{AgentTerminals, ExitStatus};
use core_ports::{PortError, TermExit, TermState, TerminalRuntime as _};
use core_schema::event::{BlockContent, Event};
use core_schema::ids::{PromptId, Seq};
use core_schema::worker::{WorkerReply, WorkerRequest};
use support::{Harness, text};
use term_herdr::HerdrRuntime;
use testkit::FakeTerminalRuntime;
use testkit::acp::{Protocol, Script, Step};

fn labels() -> BTreeMap<String, String> {
    BTreeMap::from([("collie.session".to_owned(), "01".to_owned())])
}

#[tokio::test(flavor = "multi_thread")]
async fn a_v1_agent_runs_a_command_in_a_host_terminal() {
    let worktree = tempfile::tempdir().unwrap();
    let runtime = FakeTerminalRuntime::default();
    let terminals = AgentTerminals::new(Arc::new(runtime.clone()), labels());
    let script = Script {
        turns: vec![vec![Step::Terminal {
            argv: vec!["make".to_owned(), "test".to_owned()],
            message: "term".to_owned(),
        }]],
        ..Script::default()
    };
    let mut h = Harness::with_terminals(
        Protocol::V1,
        script,
        worktree.path(),
        None,
        Some(Arc::new(terminals)),
    );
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
            id: PromptId([1; 16]),
            content: text("test it"),
        })
        .await;
    assert!(
        matches!(
            accepted,
            Ok(WorkerReply::PromptAccepted { .. } | WorkerReply::PromptQueued { .. })
        ),
        "{accepted:?}"
    );

    // The command shows up in the host's terminals, in the session's cwd.
    let term = loop {
        if let Some(term) = runtime.list().await.unwrap().pop() {
            break term;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(term.argv, ["make", "test"]);
    assert_eq!(term.cwd, worktree.path().to_string_lossy());
    assert_eq!(term.labels, labels());
    runtime.set_screen(term.id, "3 passed\n");
    runtime.exit(
        term.id,
        TermExit {
            code: Some(3),
            signal: None,
            reason: String::new(),
        },
    );

    let said = h
        .event(|e| match e {
            Event::MessageUpsert(m) if m.id.0 == acp_worker::ids::agent(None, "a:term") => {
                m.blocks.iter().find_map(|b| match &b.content {
                    BlockContent::Text(t) => Some(t.clone()),
                    _ => None,
                })
            }
            _ => None,
        })
        .await;
    assert_eq!(said, "exit 3: 3 passed");
    // Released: the runtime forgot it.
    assert_eq!(runtime.list().await.unwrap(), Vec::new());
    let store = h.shutdown().await;

    // The session's log keeps it: the command, where, what it wrote and
    // how it ended, and the host terminal it ran in.
    let recorded = support::log(&store)
        .await
        .into_iter()
        .find_map(|e| match e {
            Event::TerminalUpsert(t) => Some(t),
            _ => None,
        })
        .expect("the terminal is recorded");
    assert_eq!(recorded.term, Some(term.id));
    assert_eq!(recorded.command.as_deref(), Some("make test"));
    assert_eq!(
        recorded.cwd.as_deref(),
        Some(worktree.path().to_string_lossy().as_ref())
    );
    assert!(
        recorded.output.contains("3 passed"),
        "{:?}",
        recorded.output
    );
    assert_eq!(recorded.exit.and_then(|e| e.code), Some(3));
}

#[cfg(unix)]
fn shell(script: &str) -> Vec<String> {
    vec!["/bin/sh".to_owned(), "-c".to_owned(), script.to_owned()]
}

#[cfg(windows)]
fn shell(script: &str) -> Vec<String> {
    vec!["cmd.exe".to_owned(), "/c".to_owned(), script.to_owned()]
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_terminals_run_in_herdr() {
    let core = isolated::Isolated::start("agentterm");
    let runtime = Arc::new(HerdrRuntime::new(core.command.clone()));
    let terminals = AgentTerminals::new(runtime.clone(), labels());
    let cwd = core.root().to_string_lossy().into_owned();
    let env = BTreeMap::from([("COLLIE_GREETING".to_owned(), "hello".to_owned())]);

    #[cfg(unix)]
    let script = "echo \"$COLLIE_GREETING from $(pwd)\"; exit 3";
    #[cfg(windows)]
    let script = "echo %COLLIE_GREETING% from %CD% & exit 3";
    let id = terminals
        .create(shell(script), cwd.clone(), env, None)
        .await
        .unwrap();
    assert_eq!(
        terminals.wait_for_exit(&id).await.unwrap(),
        ExitStatus {
            code: Some(3),
            signal: None
        }
    );
    let out = terminals.output(&id).await.unwrap();
    assert!(out.text.contains(&format!("hello from {cwd}")), "{out:?}");
    assert!(!out.truncated);
    assert_eq!(out.exit.and_then(|e| e.code), Some(3));
    // The terminal is the user's to see, labelled with its session.
    let listed = runtime.list().await.unwrap();
    let mine = listed
        .iter()
        .find(|t| t.id.0.to_string() == id)
        .expect("listed");
    assert_eq!(
        mine.labels.get("collie.session").map(String::as_str),
        Some("01")
    );

    // A limit keeps the end of the output.
    let id = terminals
        .create(
            shell("echo 0123456789"),
            cwd.clone(),
            BTreeMap::new(),
            Some(4),
        )
        .await
        .unwrap();
    terminals.wait_for_exit(&id).await.unwrap();
    let out = terminals.output(&id).await.unwrap();
    assert!(out.truncated, "{out:?}");
    assert!(out.text.len() <= 4, "{out:?}");

    // Releasing a running command kills it and forgets the terminal.
    #[cfg(unix)]
    let sleeper = shell("sleep 600");
    #[cfg(windows)]
    let sleeper = shell("ping -n 600 127.0.0.1 > nul");
    let id = terminals
        .create(sleeper, cwd, BTreeMap::new(), None)
        .await
        .unwrap();
    let term = core_schema::ids::TermId(id.parse().unwrap());
    assert_eq!(runtime.get(term).await.unwrap().state, TermState::Live);
    terminals.release(&id).await.unwrap();
    assert_eq!(runtime.get(term).await, Err(PortError::NotFound));
    assert_eq!(terminals.output(&id).await, Err(PortError::NotFound));

    // Only the agent's own terminals are known to it.
    assert_eq!(terminals.output("999").await, Err(PortError::NotFound));
    assert_eq!(
        terminals.kill("not a number").await,
        Err(PortError::NotFound)
    );
    runtime.stop_server().await.unwrap();
}
