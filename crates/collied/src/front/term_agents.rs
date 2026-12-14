//! Agents run by hand in terminals (design §5): what a terminal's
//! foreground program is, if it is a coding agent's own command. Known by
//! name: the program itself, or the script an interpreter runs (`node
//! …/codex.js`, `node …/claude-code/cli.js`). Terminals Collie's own
//! sessions run in are not counted: those are sessions already.

use core_ports::{Foreground, TermInfo, TermState};
use core_schema::term::TermAgent;

/// The label acp-worker puts on the terminals of a Collie session.
const SESSION_LABEL: &str = "collie.session";

/// Agents' commands, and the names their programs and scripts go by.
const KNOWN: &[(&str, &[&str])] = &[
    ("claude", &["claude", "claude-code"]),
    ("codex", &["codex"]),
    ("gemini", &["gemini", "gemini-cli"]),
    ("opencode", &["opencode"]),
    ("qwen", &["qwen", "qwen-code"]),
    ("crush", &["crush"]),
    ("aider", &["aider"]),
    ("amp", &["amp"]),
    ("cursor-agent", &["cursor-agent"]),
    ("goose", &["goose"]),
    ("pi", &["pi", "pi-coding-agent"]),
    ("droid", &["droid"]),
    ("copilot", &["copilot"]),
    ("kimi", &["kimi"]),
    ("dsh", &["dsh", "dsh-tui"]),
];

/// Programs that run another program's script.
const INTERPRETERS: &[&str] = &["node", "bun", "deno", "python", "python3", "uv", "npx"];

/// Scripts named for what they are, not for their package.
const GENERIC: &[&str] = &["cli", "index", "main", "bin", "run"];

/// The agent in `info`'s foreground, if one runs there by hand.
pub(crate) fn agent(info: &TermInfo) -> Option<TermAgent> {
    if !matches!(info.state, TermState::Live) || info.labels.contains_key(SESSION_LABEL) {
        return None;
    }
    let foreground = info.foreground.as_ref()?;
    let program = program(foreground)?;
    Some(TermAgent {
        program: program.to_owned(),
        cwd: foreground.cwd.clone(),
    })
}

fn program(foreground: &Foreground) -> Option<&'static str> {
    let base = |path: &str| -> String {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let name = name.strip_suffix(".exe").unwrap_or(name);
        name.to_ascii_lowercase()
    };
    let known = |name: &str| {
        KNOWN
            .iter()
            .find(|(_, names)| names.contains(&name))
            .map(|(program, _)| *program)
    };
    let name = base(&foreground.name);
    let first = foreground
        .argv
        .first()
        .map_or_else(String::new, |a| base(a));
    if let Some(program) = known(&name).or_else(|| known(&first)) {
        return Some(program);
    }
    if !(INTERPRETERS.contains(&name.as_str()) || INTERPRETERS.contains(&first.as_str())) {
        return None;
    }
    // The first argument that is not an option: the script.
    let script = foreground
        .argv
        .iter()
        .skip(1)
        .find(|a| !a.starts_with('-'))?;
    let parts: Vec<&str> = script
        .split(['/', '\\'])
        .filter(|p| !p.is_empty())
        .collect();
    let file = parts.last()?;
    let stem = file.split('.').next().unwrap_or(file).to_ascii_lowercase();
    if let Some(program) = known(&stem) {
        return Some(program);
    }
    // `…/claude-code/cli.js`, `…/codex/bin/codex.js`: the package's name.
    if GENERIC.contains(&stem.as_str()) {
        return parts
            .iter()
            .rev()
            .skip(1)
            .map(|p| p.to_ascii_lowercase())
            .find(|p| !GENERIC.contains(&p.as_str()) && p != "dist" && p != "lib")
            .and_then(|p| known(&p));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, argv: &[&str]) -> TermInfo {
        TermInfo {
            id: core_schema::ids::TermId(1),
            name: None,
            argv: vec!["bash".to_owned()],
            cwd: "/".to_owned(),
            title: String::new(),
            labels: std::collections::BTreeMap::new(),
            cols: 80,
            rows: 24,
            status: None,
            state: TermState::Live,
            pid: Some(10),
            foreground: Some(Foreground {
                pid: 11,
                name: name.to_owned(),
                argv: argv.iter().map(|a| (*a).to_owned()).collect(),
                cwd: "/work".to_owned(),
            }),
        }
    }

    fn program_of(name: &str, argv: &[&str]) -> Option<String> {
        agent(&info(name, argv)).map(|a| a.program)
    }

    #[test]
    fn agents_are_known_by_their_program_or_script() {
        assert_eq!(program_of("claude", &["claude"]).as_deref(), Some("claude"));
        assert_eq!(
            program_of("codex", &["/usr/bin/codex", "resume"]).as_deref(),
            Some("codex")
        );
        assert_eq!(
            program_of(
                "node",
                &["node", "/usr/lib/node_modules/@openai/codex/bin/codex.js"]
            )
            .as_deref(),
            Some("codex")
        );
        assert_eq!(
            program_of(
                "node",
                &[
                    "node",
                    "--no-warnings",
                    "/x/@anthropic-ai/claude-code/cli.js"
                ]
            )
            .as_deref(),
            Some("claude")
        );
        assert_eq!(
            program_of("claude.exe", &["C:\\bin\\claude.exe"]).as_deref(),
            Some("claude")
        );
        assert_eq!(program_of("dsh-tui", &["dsh-tui"]).as_deref(), Some("dsh"));
        // Not agents.
        assert_eq!(program_of("bash", &["bash"]), None);
        assert_eq!(program_of("vim", &["vim", "claude.md"]), None);
        assert_eq!(program_of("node", &["node", "/srv/app/index.js"]), None);
        assert_eq!(program_of("node", &["node"]), None);
    }

    #[test]
    fn a_sessions_own_terminal_or_an_ended_one_is_not_counted() {
        let mut labelled = info("claude", &["claude"]);
        labelled
            .labels
            .insert(SESSION_LABEL.to_owned(), "ab".to_owned());
        assert_eq!(agent(&labelled), None);
        let mut ended = info("claude", &["claude"]);
        ended.state = TermState::Finished(core_ports::TermExit {
            code: Some(0),
            signal: None,
            reason: "exited".to_owned(),
        });
        assert_eq!(agent(&ended), None);
        let live = agent(&info("claude", &["claude"])).unwrap();
        assert_eq!(live.cwd, "/work");
    }
}
