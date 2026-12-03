//! The fake ACP agent as a process, for tests that run real workers:
//! `fake-acp-agent <v1|v2> <claim|ask|drive|echo>`.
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
        _ => return ExitCode::FAILURE,
    };
    let script = Script {
        turns: vec![turn; TURNS],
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
