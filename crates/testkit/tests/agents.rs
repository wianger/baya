//! A real agent through a real worker (P5 acceptance): a full turn, an
//! approval and steering, and the ACP version it negotiated.
//!
//! ```text
//! COCKPIT_AGENT="claude-agent-acp" cargo xtask e2e --agent
//! ```
//!
//! `COCKPIT_AGENT` is the agent's command line, split on whitespace;
//! `COCKPIT_AGENT_MODE` the mode that asks before acting, if not `default`;
//! `COCKPIT_AGENT_ASKS=no` for an agent that never asks. Each
//! run prints its transcript, to record in the design's implementation
//! notes.

mod support;

use std::ffi::OsString;
use std::process::Command;
use std::time::Duration;

use core_schema::event::{
    ApprovalKind, BlockContent, ConfigCategory, ConfigKind, Decision, Event, StateField,
};
use core_schema::ids::{DeviceId, TurnId};
use core_schema::live::LiveBody;
use core_schema::worker::{ConfigValue, FromWorker, WorkerReply, WorkerRequest};
use support::{Client, Logs, session, start_worker};

/// Real models think for a while.
const AGENT_WAIT: Duration = Duration::from_secs(300);

#[expect(clippy::print_stderr, reason = "the transcript is the test's record")]
fn note(line: &str) {
    eprintln!("[agent] {line}");
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=cockpit",
            "-c",
            "user.email=cockpit@example.com",
        ])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn text_of(event: &Event) -> Option<String> {
    let Event::MessageUpsert(m) = event else {
        return None;
    };
    if m.role != core_schema::event::Role::Agent {
        return None;
    }
    Some(
        m.blocks
            .iter()
            .filter_map(|b| match &b.content {
                BlockContent::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect(),
    )
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a real agent: run `cargo xtask e2e --agent` with COCKPIT_AGENT set"]
async fn a_real_agent_turns_asks_and_is_steered() {
    let agent: Vec<OsString> = std::env::var("COCKPIT_AGENT")
        .expect("COCKPIT_AGENT names the agent's command line")
        .split_whitespace()
        .map(OsString::from)
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    let _logs = Logs(root.clone());
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(repo.join("README.md"), "# scratch\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "init"]);

    let id = session(1);
    let _worker = start_worker(&root, &repo, id, &agent);
    let mut client = Client::connect(&root, id).await;
    client.wait = AGENT_WAIT;
    asking_mode(&mut client).await;
    // Some agents never ask (pi): the turn must still do the work.
    let asks = std::env::var("COCKPIT_AGENT_ASKS").map_or(true, |v| v != "no");
    let approved = approval_turn(&mut client).await;
    if asks {
        assert!(approved, "the agent never asked to run the command");
        assert_eq!(
            std::fs::read_to_string(repo.join("check.txt"))
                .unwrap()
                .trim(),
            "cockpit-check"
        );
    }
    steering_turn(&mut client).await;
    assert_eq!(client.gaps, Vec::<String>::new(), "adapter gaps");
    client.shutdown().await;
}

/// Records the agent and the modes it offers, and puts it in a mode that
/// asks before it acts: `COCKPIT_AGENT_MODE`, or the one called `default`.
async fn asking_mode(client: &mut Client) {
    let (mut info, mut options) = (None, None);
    while info.is_none() || options.is_none() {
        let field = client
            .event(|e| match e {
                Event::StateUpdate(f @ (StateField::Agent(_) | StateField::ConfigOptions(_))) => {
                    Some(f.clone())
                }
                _ => None,
            })
            .await;
        match field {
            StateField::Agent(i) => info = Some(i),
            StateField::ConfigOptions(o) => options = Some(o),
            _ => {}
        }
    }
    let (info, options) = (info.unwrap(), options.unwrap());
    note(&format!(
        "{} {} ({}) negotiated ACP v{}",
        info.name,
        info.version,
        info.title.as_deref().unwrap_or("-"),
        info.protocol
    ));
    let Some(mode) = options
        .iter()
        .find(|o| o.category == Some(ConfigCategory::Mode))
    else {
        note("no modes");
        return;
    };
    let ConfigKind::Select { current, groups } = &mode.kind else {
        panic!("a mode that is not a choice: {mode:?}");
    };
    let values: Vec<&str> = groups
        .iter()
        .flat_map(|g| &g.choices)
        .map(|c| c.value.as_str())
        .collect();
    note(&format!("modes {values:?}, current {current}"));
    let wanted = std::env::var("COCKPIT_AGENT_MODE").unwrap_or_else(|_| "default".to_owned());
    if *current == wanted || !values.contains(&wanted.as_str()) {
        return;
    }
    let set = client
        .ask(WorkerRequest::SetConfig {
            id: mode.id.clone(),
            value: ConfigValue::Choice(wanted.clone()),
        })
        .await;
    note(&format!("mode {wanted}: {set:?}"));
    assert!(set.is_ok(), "{set:?}");
}

/// A full turn in which the agent asks to run a command and is allowed.
async fn approval_turn(client: &mut Client) -> bool {
    client
        .prompt_text(
            1,
            "Use your shell tool to run exactly this command, which writes a file: \
             echo cockpit-check > check.txt \
             Then reply with the file's contents and nothing else.",
        )
        .await;
    let mut approved = false;
    let mut said = String::new();
    loop {
        let event = client
            .event(|e| match e {
                Event::ApprovalRequested(_)
                | Event::MessageUpsert(_)
                | Event::TurnEnded {
                    turn: TurnId(1), ..
                }
                | Event::Notice(_) => Some(e.clone()),
                _ => None,
            })
            .await;
        match &event {
            Event::ApprovalRequested(r) => {
                note(&format!(
                    "asked: {} {:?} options {:?}",
                    r.context.title,
                    r.context.command,
                    r.context
                        .options
                        .iter()
                        .map(|o| (&o.id, &o.kind))
                        .collect::<Vec<_>>()
                ));
                let allow = r
                    .context
                    .options
                    .iter()
                    .find(|o| o.kind == ApprovalKind::AllowOnce)
                    .or_else(|| {
                        r.context
                            .options
                            .iter()
                            .find(|o| matches!(o.kind, ApprovalKind::AllowAlways))
                    })
                    .expect("an option that allows");
                let resolved = client
                    .ask(WorkerRequest::Resolve {
                        request_id: r.request_id,
                        fence_epoch: r.fence_epoch,
                        by_device: DeviceId::from_static("d3"),
                        decision: Decision::Selected(allow.id.clone()),
                    })
                    .await;
                assert_eq!(resolved, Ok(WorkerReply::Resolved));
                approved = true;
            }
            Event::Notice(n) => note(&format!("notice: {} {:?}", n.title, n.source)),
            Event::TurnEnded { stop, .. } => {
                note(&format!("turn 1 ended: {stop:?}; said {said:?}"));
                break;
            }
            _ => {
                if let Some(text) = text_of(&event) {
                    said = text;
                }
            }
        }
    }
    assert!(said.contains("cockpit-check"), "{said}");
    approved
}

/// New input while the agent works: it changes course.
async fn steering_turn(client: &mut Client) {
    client
        .prompt_text(
            2,
            "Without using any tools, write the numbers from one to two hundred as \
             English words, one per line.",
        )
        .await;
    client
        .until(|f| match f {
            FromWorker::Live(LiveBody::Delta(_)) => Some(()),
            _ => None,
        })
        .await;
    let steered = client
        .ask(WorkerRequest::Steer {
            turn: TurnId(2),
            content: support::text("Stop that now. Reply with only the word STEERED."),
        })
        .await;
    note(&format!("steer: {steered:?}"));
    assert!(matches!(
        steered,
        Ok(WorkerReply::SteerAccepted { .. } | WorkerReply::SteerQueued { .. })
    ));
    let mut reply = String::new();
    loop {
        let event = client
            .event(|e| match e {
                Event::MessageUpsert(_) | Event::TurnEnded { .. } => Some(e.clone()),
                _ => None,
            })
            .await;
        if let Some(text) = text_of(&event) {
            reply = text;
        }
        if let Event::TurnEnded { turn, stop } = &event {
            note(&format!("turn {} ended: {stop:?}", turn.0));
            if reply.contains("STEERED") {
                break;
            }
        }
    }
}
