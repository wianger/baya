//! The fake ACP agent as a process, for tests that run real workers:
//! `fake-acp-agent <v1|v2> <claim|ask|drive|echo|tour|stream N [PER_S [HISTORY]]>`.
//!
//! - `claim`: every turn claims the resource `shared` through the
//!   Coordination MCP server and says what it was told.
//! - `ask`: every turn asks permission, then says `done`.
//! - `drive`: every prompt is a Coordination MCP call,
//!   `{"tool": …, "arguments": {…}}`; the turn says what it was told.
//! - `echo`: every turn says `echo: <the prompt>`.
//! - `stream N [PER_S [HISTORY]]`: every turn thinks, then says a long
//!   reply, each in `N` chunks of about a token, `PER_S` chunks a second
//!   (`0`: as fast as it can, as when it is left out): the streaming
//!   benchmark. The first `HISTORY` turns are short and unpaced, to give
//!   the session a history. Turn `t`'s messages are `thought-t`, `reply-t`.
//! - `write N [PER_S]`: every turn writes a reply shaped as agents write
//!   them (headings, paragraphs, a list, a code block, a table), `N`
//!   chunks of about a word, `PER_S` a second: what the phone measures its
//!   timeline with. `stream` stays its worst case, one long paragraph.
//!
//! Each keeps three sessions of its own to list: `kept-1` and `kept-2` in
//! the directory it runs in, `kept-3` in `/elsewhere`. `kept-1` has a
//! history to import: a question, an answer, a tool call that finished and
//! one left running; it works in the system's temporary directory too.

use std::process::ExitCode;

use futures::io::AllowStdIo;
use serde_json::json;
use testkit::acp::{Kept, Protocol, Script, Step, serve};

/// Turns the script plays; a longer session runs past it.
const TURNS: usize = 64;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let protocol = match args.first().map(String::as_str) {
        Some("v1") => Protocol::V1,
        Some("v2") => Protocol::V2,
        _ => return ExitCode::FAILURE,
    };
    let turns = match args.get(1).map(String::as_str) {
        Some("claim") => vec![Step::Mcp {
            tool: "claim".to_owned(),
            arguments: json!({ "resource": "shared" }),
            message: "coordination".to_owned(),
        }],
        Some("ask") => vec![
            Step::Tool {
                id: "t1".to_owned(),
                title: "Run the tests".to_owned(),
                kind: "execute".to_owned(),
            },
            Step::Ask {
                tool: "t1".to_owned(),
                options: vec![(
                    "allow".to_owned(),
                    "Allow".to_owned(),
                    "allow_once".to_owned(),
                )],
            },
            Step::Say {
                message: "done".to_owned(),
                text: "done".to_owned(),
            },
        ],
        Some("drive") => vec![Step::McpFromPrompt],
        Some("echo") => vec![Step::Echo],
        Some("tour") => tour(),
        Some("stream") => {
            let number = |i: usize| args.get(i).map_or(Some(0), |n| n.parse::<u32>().ok());
            let (Some(n), Some(per_s), Some(history)) = (
                args.get(2).and_then(|n| n.parse::<u32>().ok()),
                number(3),
                number(4),
            ) else {
                return ExitCode::FAILURE;
            };
            let pause = (per_s > 0).then(|| std::time::Duration::from_secs(1) / per_s);
            let turns = (1..=history + 64)
                .map(|t| {
                    if t <= history {
                        stream(t, 40, None)
                    } else {
                        stream(t, n, pause)
                    }
                })
                .collect();
            return play(protocol, turns);
        }
        Some("write") => {
            let (Some(n), Some(per_s)) = (
                args.get(2).and_then(|n| n.parse::<usize>().ok()),
                args.get(3).map_or(Some(0), |n| n.parse::<u32>().ok()),
            ) else {
                return ExitCode::FAILURE;
            };
            let pause = (per_s > 0).then(|| std::time::Duration::from_secs(1) / per_s);
            let turns = (1..=TURNS).map(|t| write(t, n, pause)).collect();
            return play(protocol, turns);
        }
        _ => return ExitCode::FAILURE,
    };
    play(protocol, (1..=TURNS).map(|t| numbered(&turns, t)).collect())
}

/// `steps` as turn `turn` plays them: each message and tool its own ID,
/// as ACP asks (unique in the session); within the turn, the same.
fn numbered(steps: &[Step], turn: usize) -> Vec<Step> {
    let n = |id: &str| format!("{id}-{turn}");
    steps
        .iter()
        .cloned()
        .map(|step| match step {
            Step::User { message, text } => Step::User {
                message: n(&message),
                text,
            },
            Step::Think { message, text } => Step::Think {
                message: n(&message),
                text,
            },
            Step::Say { message, text } => Step::Say {
                message: n(&message),
                text,
            },
            Step::Tool { id, title, kind } => Step::Tool {
                id: n(&id),
                title,
                kind,
            },
            Step::ToolStatus { id, status } => Step::ToolStatus { id: n(&id), status },
            Step::Edit {
                tool,
                file,
                old,
                new,
                patch,
            } => Step::Edit {
                tool: n(&tool),
                file,
                old,
                new,
                patch,
            },
            Step::Ask { tool, options } => Step::Ask {
                tool: n(&tool),
                options,
            },
            Step::AskAtOnce { tools, options } => Step::AskAtOnce {
                tools: tools.iter().map(|t| n(t)).collect(),
                options,
            },
            Step::Mcp {
                tool,
                arguments,
                message,
            } => Step::Mcp {
                tool,
                arguments,
                message: n(&message),
            },
            Step::Terminal { argv, message } => Step::Terminal {
                argv,
                message: n(&message),
            },
            other => other,
        })
        .collect()
}

/// Plays `turns` to the worker on stdio.
fn play(protocol: Protocol, turns: Vec<Vec<Step>>) -> ExitCode {
    let script = Script {
        turns,
        modes: Some((
            "default".to_owned(),
            vec![
                ("default".to_owned(), "Default".to_owned()),
                ("plan".to_owned(), "Plan".to_owned()),
            ],
        )),
        kept: kept(),
        ..Script::default()
    };
    let stdin = AllowStdIo::new(std::io::stdin());
    let stdout = AllowStdIo::new(std::io::stdout());
    match futures::executor::block_on(serve(protocol, &script, stdin, stdout)) {
        Ok(_) => ExitCode::SUCCESS,
        // The worker went away mid-request.
        Err(_) => ExitCode::FAILURE,
    }
}

/// The sessions the fake keeps itself.
fn kept() -> Vec<Kept> {
    let here = std::env::current_dir()
        .map_or_else(|_| String::new(), |d| d.to_string_lossy().into_owned());
    let kept = |n: u8, cwd: &str, updated: &str| Kept {
        id: format!("kept-{n}"),
        cwd: cwd.to_owned(),
        title: Some(format!("Kept session {n}")),
        updated: Some(updated.to_owned()),
        dirs: Vec::new(),
        history: Vec::new(),
    };
    let s = |text: &str| text.to_owned();
    let tool = |id: &str| Step::Tool {
        id: s(id),
        title: format!("Run {id}"),
        kind: s("execute"),
    };
    let first = Kept {
        dirs: vec![std::env::temp_dir().to_string_lossy().into_owned()],
        history: vec![
            Step::User {
                message: s("asked"),
                text: s("What is in this directory?"),
            },
            tool("ls"),
            Step::ToolStatus {
                id: s("ls"),
                status: s("completed"),
            },
            Step::Say {
                message: s("answered"),
                text: s("A Cargo workspace."),
            },
            tool("build"),
        ],
        ..kept(1, &here, "2025-12-13T04:34:56Z")
    };
    vec![
        first,
        kept(2, &here, "2025-12-12T04:34:56Z"),
        kept(3, "/elsewhere", "2025-12-11T04:34:56Z"),
    ]
}

/// One turn with everything a session shows, for working on the clients'
/// screens: a title, thinking, a plan, tool calls (read, edit with a patch,
/// run), a Markdown reply with code, a table and a quote, the context used,
/// and a permission asked.
fn tour() -> Vec<Step> {
    let s = |text: &str| text.to_owned();
    let tool = |id: &str, title: &str, kind: &str| Step::Tool {
        id: s(id),
        title: s(title),
        kind: s(kind),
    };
    let done = |id: &str| Step::ToolStatus {
        id: s(id),
        status: s("completed"),
    };
    vec![
        Step::Title(s("Fix the flaky reconnect test")),
        Step::Think {
            message: s("think"),
            text: s(
                "The test times out only under load. The readers may run before the \
                     engine knows the host, so the first frames could be dropped.",
            ),
        },
        Step::Plan(vec![
            (
                s("Read how the link starts its readers"),
                s("high"),
                s("completed"),
            ),
            (
                s("Hold frames until the link is kept"),
                s("high"),
                s("in_progress"),
            ),
            (
                s("Add a test that fails without it"),
                s("medium"),
                s("pending"),
            ),
        ]),
        tool("read", "Read src/engine/link.rs", "read"),
        done("read"),
        tool("edit", "Edit src/engine/link.rs", "edit"),
        tour_edit(),
        done("edit"),
        tool("test", "cargo test -p mobile-ffi", "execute"),
        done("test"),
        Step::Say {
            message: s("reply"),
            text: s(TOUR_REPLY),
        },
        Step::Usage {
            used: 48_200,
            size: 200_000,
        },
        tool("push", "git push origin main", "execute"),
        Step::Ask {
            tool: s("push"),
            options: vec![
                (s("allow"), s("Allow"), s("allow_once")),
                (s("always"), s("Always allow"), s("allow_always")),
                (s("reject"), s("Reject"), s("reject_once")),
            ],
        },
        done("push"),
        Step::Say {
            message: s("done"),
            text: s("Pushed."),
        },
    ]
}

/// The tour's Markdown reply.
const TOUR_REPLY: &str = "## Found it\n\n\
The link's readers started **before** the engine had the host, so `Welcome` \
could arrive first and be dropped.\n\n\
- Readers now wait at a gate\n\
- The gate opens once the link is kept\n\
- A dropped link delivers nothing\n\n\
```rust\nif gate.wait_for(|open| *open).await.is_err() {\n    return;\n}\n```\n\n\
| Test | Before | After |\n|---|---|---|\n| kept | flaky | passes |\n| dropped | n/a | passes |\n\n\
> Two tests fail without the gate.\n";

/// The tour's edit, with the patch a v2 agent sends.
fn tour_edit() -> Step {
    Step::Edit {
        tool: "edit".to_owned(),
        file: "src/engine/link.rs".to_owned(),
        old: Some("fn open(link: &Link) {\n    spawn(read(link));\n}\n".to_owned()),
        new: "fn open(link: &Link, gate: Gate) {\n    spawn(read(link, gate));\n}\n".to_owned(),
        patch: "diff --git a/src/engine/link.rs b/src/engine/link.rs\n\
                --- a/src/engine/link.rs\n+++ b/src/engine/link.rs\n\
                @@ -1,3 +1,3 @@\n-fn open(link: &Link) {\n-    spawn(read(link));\n\
                +fn open(link: &Link, gate: Gate) {\n+    spawn(read(link, gate));\n }\n"
            .to_owned(),
    }
}

/// Turn `turn`'s thinking and reply, each `n` chunks of a word or so,
/// `pause` apart: the shape of a model's output, and its pace when paused.
fn stream(turn: u32, n: u32, pause: Option<std::time::Duration>) -> Vec<Step> {
    const WORDS: [&str; 8] = [
        "the ", "worker ", "folds ", "each ", "chunk ", "into ", "a\n", "`block` ",
    ];
    let word = |i: u32| WORDS[i as usize % WORDS.len()].to_owned();
    let paced = |step: Step| std::iter::once(step).chain(pause.map(Step::Pause));
    let thought = (0..n).flat_map(|i| {
        paced(Step::Think {
            message: format!("thought-{turn}"),
            text: word(i),
        })
    });
    let reply = (0..n).flat_map(|i| {
        paced(Step::Say {
            message: format!("reply-{turn}"),
            text: word(i),
        })
    });
    thought.chain(reply).collect()
}

/// A reply as an agent writes one, repeated as long as it takes.
const REPLY: &str = r"## What changed

The worker now folds each chunk into the block it belongs to, so a reader that joins late sees whole blocks rather than fragments. Nothing about the wire format changes; only where the folding happens.

- `fold` takes the block and the chunk, and returns the block.
- A block closes when its message ends, never on a timer.
- Readers that joined early keep receiving chunks as before.

```rust
pub fn fold(block: &mut Block, chunk: &Chunk) -> Result<(), FoldError> {
    if block.message != chunk.message {
        return Err(FoldError::Mismatch {
            block: block.message,
            chunk: chunk.message,
        });
    }
    block.text.push_str(&chunk.text);
    block.seq = chunk.seq;
    Ok(())
}
```

| Case | Before | After |
| --- | --- | --- |
| Late join | fragments | whole blocks |
| Early join | chunks | chunks |

Next I would run the full suite, then measure how long a late join takes on a session with a long history, since that is where the change should show.

";

/// Turn `turn`'s reply, `REPLY` over and over, in `n` chunks of about a word.
fn write(turn: usize, n: usize, pause: Option<std::time::Duration>) -> Vec<Step> {
    let words = REPLY.split_inclusive([' ', '\n']).cycle().take(n);
    words
        .flat_map(|text| {
            std::iter::once(Step::Say {
                message: format!("reply-{turn}"),
                text: text.to_owned(),
            })
            .chain(pause.map(Step::Pause))
        })
        .collect()
}
