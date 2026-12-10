//! The fake ACP agent as a process, for tests that run real workers:
//! `fake-acp-agent <v1|v2> <claim|ask|drive|echo|tour>`.
//!
//! - `claim`: every turn claims the resource `shared` through the
//!   Coordination MCP server and says what it was told.
//! - `ask`: every turn asks permission, then says `done`.
//! - `drive`: every prompt is a Coordination MCP call,
//!   `{"tool": …, "arguments": {…}}`; the turn says what it was told.
//! - `echo`: every turn says `echo: <the prompt>`.

use std::process::ExitCode;

use futures::io::AllowStdIo;
use serde_json::json;
use testkit::acp::{Protocol, Script, Step, serve};

/// Turns the script plays; a longer session runs past it.
const TURNS: usize = 64;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let protocol = match args.first().map(String::as_str) {
        Some("v1") => Protocol::V1,
        Some("v2") => Protocol::V2,
        _ => return ExitCode::FAILURE,
    };
    let turn = match args.get(1).map(String::as_str) {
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
        _ => return ExitCode::FAILURE,
    };
    let script = Script {
        turns: vec![turn; TURNS],
        modes: Some((
            "default".to_owned(),
            vec![
                ("default".to_owned(), "Default".to_owned()),
                ("plan".to_owned(), "Plan".to_owned()),
            ],
        )),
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
