//! `acp-worker`: one headless process per agent session (design §6).
//!
//! ```text
//! acp-worker run --root <data dir> --session <id> --agent <name> --cwd <dir>
//!                [--workspace direct|worktree|snapshot] [--base <commit>]
//!                [--repo <dir> [--branch <name>]]
//!                [--parent <host>:<session>] [--budget <depth>:<host>:<session>]
//!                [--run <run>:<ordinal>] [--v1-steering queue|merge] [--hc <program>]
//!                -- <agent program> [args…]
//! acp-worker list --cwd <dir> [--only <dir>] -- <agent program> [args…]
//! acp-worker import --root <data dir> --session <id> --agent <name> --cwd <dir>
//!                   --agent-session <id> [--title <title>] [--base <commit>]
//!                   [--dir <dir>]… -- <agent program> [args…]
//! acp-worker mcp <endpoint>
//! ```
//!
//! `run` serves the session until a client shuts it down. With `--hc`, a
//! v1 agent is offered the `terminal` capability, served by that herdr
//! core. `mcp` is the
//! Coordination MCP server `run` gives the agent.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use acp_worker::core::SteerPolicy;
use acp_worker::link::{AgentSpawn, Launch, LinkConfig, McpStdio, Open};
use acp_worker::runtime::{self, Ports, Stopped};
use acp_worker::system::{OsRng, SystemClock};
use acp_worker::terminal::AgentTerminals;
use core_ports::{Clock as _, EventStore as _, SessionOrigin, WorkerEndpoint, WorkerIpc as _};
use core_schema::collab::{SessionRef, SpawnBudget, Workspace, WorkspaceMode, WorkspaceSource};
use core_schema::event::Closed;
use core_schema::hex::unhex;
use core_schema::ids::SessionId;
use core_schema::run::RunMember;
use core_schema::worker::{Listing, WorkerRecord};
use ipc_local::LocalIpc;
use ipc_local::presence::Presence;
use store_sqlite::{Access, FileBlobStore, OpenError, SqliteEventStore, StoreRoot};
use term_herdr::{HcCommand, HerdrRuntime};

const USAGE: &str = "acp-worker runs one session's agent for collied, which starts it;
it is not meant to be run by hand.

usage:
  acp-worker run --root <data dir> --session <id> --agent <name> --cwd <dir> \
[--workspace direct|worktree|snapshot] [--base <commit>] [--repo <dir> [--branch <name>]] \
[--parent <host>:<session>] [--budget <depth>:<host>:<session>] [--run <run>:<ordinal>] \
[--v1-steering queue|merge] [--hc <program>] \
-- <agent program> [args...]
  acp-worker list --cwd <dir> [--only <dir>] -- <agent program> [args...]
  acp-worker import --root <data dir> --session <id> --agent <name> --cwd <dir> \
--agent-session <id> [--title <title>] [--base <commit>] [--dir <dir>]... \
-- <agent program> [args...]
  acp-worker close --root <data dir> --session <id> \
(--ended landed --commit <commit> --into <branch> | --ended discarded [--kept <change>])
  acp-worker retitle --root <data dir> --session <id> [--title <title>]
  acp-worker mcp <endpoint>";

#[expect(clippy::print_stderr, reason = "the worker's log is its stderr")]
fn fail(message: impl std::fmt::Display) -> ExitCode {
    eprintln!("acp-worker: {message}");
    ExitCode::FAILURE
}

/// `--name value` pairs, then what follows `--`.
struct Args {
    named: Vec<(String, String)>,
    rest: Vec<String>,
}

impl Args {
    /// `known` names may be given once, `many` names any number of times.
    fn parse(args: &[String], known: &[&str], many: &[&str]) -> Result<Self, String> {
        let mut named = Vec::new();
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            if arg == "--" {
                return Ok(Self {
                    named,
                    rest: it.cloned().collect(),
                });
            }
            let Some(name) = arg
                .strip_prefix("--")
                .filter(|n| known.contains(n) || many.contains(n))
            else {
                return Err(format!("unexpected argument {arg}"));
            };
            if !many.contains(&name) && named.iter().any(|(n, _)| n == name) {
                return Err(format!("--{name} given twice"));
            }
            let value = it.next().ok_or_else(|| format!("--{name} needs a value"))?;
            named.push((name.to_owned(), value.clone()));
        }
        Ok(Self {
            named,
            rest: Vec::new(),
        })
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.named
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        self.named
            .iter()
            .filter(move |(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    fn need(&self, name: &str) -> Result<&str, String> {
        self.get(name)
            .ok_or_else(|| format!("--{name} is required"))
    }
}

fn main() -> ExitCode {
    // Its programs stay while it runs (design §7, `collie update`).
    let _pinned = collie_config::install::pin_self();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((command, args)) = args.split_first() else {
        return fail(USAGE);
    };
    let outcome = match command.as_str() {
        "--version" if args.is_empty() => {
            let mut out = std::io::stdout();
            let _ = writeln!(out, "acp-worker {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        "-h" | "--help" if args.is_empty() => {
            let _ = writeln!(std::io::stdout(), "{USAGE}");
            return ExitCode::SUCCESS;
        }
        "run" => run(args),
        "list" => list(args),
        "import" => import(args),
        "close" => close(args),
        "retitle" => retitle(args),
        "mcp" => mcp(args),
        _ => Err(USAGE.to_owned()),
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => fail(message),
    }
}

/// Takes `session` as a worker would, for a one-shot writer of its log:
/// refused while a worker runs it, and no worker starts on it while held.
fn claim(root: &StoreRoot, session: SessionId) -> Result<Presence, String> {
    let workers = root.path().join("run").join("workers");
    Presence::claim(&workers, session).map_err(|e| e.to_string())
}

fn retitle(args: &[String]) -> Result<(), String> {
    let args = Args::parse(args, &["root", "session", "title"], &[])?;
    let root = StoreRoot::new(PathBuf::from(args.need("root")?));
    let session = unhex::<16>(args.need("session")?)
        .map(SessionId)
        .ok_or("--session must be 32 lowercase hex digits")?;
    let title = match args.get("title") {
        Some(typed) => Some(
            core_schema::event::user_title(typed)?
                .filter(|kept| kept == typed)
                .ok_or("--title must be trimmed and not empty; leave it out to take it back")?,
        ),
        None => None,
    };
    let _held = claim(&root, session)?;
    let store =
        SqliteEventStore::open(&root, session, Access::Writer).map_err(|e| e.to_string())?;
    let now = SystemClock::default().now();
    runtime()?
        .block_on(acp_worker::retitle::retitle(&store, title, now))
        .map(drop)
        .map_err(|e| e.to_string())
}

/// One thread: a worker serves one session, and a thread per core only
/// costs it waking and parking them for each chunk (a third of its CPU
/// while an agent streams). Blocking work goes to the blocking pool.
fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the async runtime: {e}"))
}

/// Serves clients of `session`'s worker on `listener`; the server, and
/// what each connection's sending runs on.
fn start_serving(
    listener: ipc_local::LocalListener,
    session: SessionId,
    inputs: tokio::sync::mpsc::UnboundedSender<runtime::Input>,
) -> (tokio::task::JoinHandle<()>, tokio_util::task::TaskTracker) {
    let senders = tokio_util::task::TaskTracker::new();
    let server = tokio::spawn(acp_worker::serve::serve(
        listener,
        runtime::hello(session),
        inputs,
        senders.clone(),
    ));
    (server, senders)
}

/// Takes no more clients, and lets the connections send what they still
/// hold (the runtime let go of them all), unless a client stopped reading.
async fn stop_serving(server: tokio::task::JoinHandle<()>, senders: tokio_util::task::TaskTracker) {
    server.abort();
    senders.close();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), senders.wait()).await;
}

/// The session's workspace, its place in its collaboration tree, and its
/// run.
type Lineage = (
    Workspace,
    Option<SessionRef>,
    Option<SpawnBudget>,
    Option<RunMember>,
);

fn lineage(args: &Args, cwd: &std::path::Path) -> Result<Lineage, String> {
    let workspace = Workspace {
        mode: match args.get("workspace").unwrap_or("direct") {
            "direct" => WorkspaceMode::Direct,
            "worktree" => WorkspaceMode::Worktree,
            "snapshot" => WorkspaceMode::Snapshot,
            other => {
                return Err(format!(
                    "--workspace {other}: expected direct, worktree or snapshot"
                ));
            }
        },
        path: cwd.to_string_lossy().into_owned(),
        base: args.get("base").map(str::to_owned),
        dirs: args.all("dir").map(str::to_owned).collect(),
        source: match (args.get("repo"), args.get("branch")) {
            (Some(repo), branch) => Some(WorkspaceSource {
                repo: repo.to_owned(),
                branch: branch.map(str::to_owned),
            }),
            (None, None) => None,
            (None, Some(_)) => return Err("--branch needs --repo".to_owned()),
        },
    };
    let parent = args
        .get("parent")
        .map(|text| {
            SessionRef::parse(text).ok_or(format!("--parent {text}: expected <host>:<session>"))
        })
        .transpose()?;
    let budget = args
        .get("budget")
        .map(|text| {
            let bad = || format!("--budget {text}: expected <depth>:<host>:<session>");
            let (depth, root) = text.split_once(':').ok_or_else(bad)?;
            Ok::<_, String>(SpawnBudget {
                remaining_depth: depth.parse().map_err(|_| bad())?,
                root: SessionRef::parse(root).ok_or_else(bad)?,
            })
        })
        .transpose()?;
    let run = args
        .get("run")
        .map(|text| RunMember::parse(text).ok_or(format!("--run {text}: expected <run>:<ordinal>")))
        .transpose()?;
    Ok((workspace, parent, budget, run))
}

/// The named arguments of `run`.
/// Writes the agent's own sessions on stdout, a postcard [`Listing`]
/// (`--only`: those of one directory). The agent runs in `--cwd`.
fn list(args: &[String]) -> Result<(), String> {
    let args = Args::parse(args, &["cwd", "only"], &[])?;
    let cwd = PathBuf::from(args.need("cwd")?);
    let (program, agent_args) = args
        .rest
        .split_first()
        .ok_or("the agent's command follows --")?;
    let ask = acp_worker::list::Ask {
        agent: AgentSpawn::Process(Launch {
            program: PathBuf::from(program),
            args: agent_args.to_vec(),
            env: Vec::new(),
        }),
        cwd,
        only: args.get("only").map(PathBuf::from),
        client_name: "collie".to_owned(),
        client_version: env!("CARGO_PKG_VERSION").to_owned(),
    };
    let listing: Listing = runtime()?.block_on(acp_worker::list::list(ask));
    let bytes = core_schema::codec::encode(&listing);
    let mut out = std::io::stdout().lock();
    out.write_all(&bytes)
        .and_then(|()| out.flush())
        .map_err(|e| format!("cannot write the listing: {e}"))
}

/// Makes session `--session` of the agent's own `--agent-session`, with its
/// history: its log appears whole once the history is in, or not at all.
/// Writes in a stopped session's log that it ended for good.
fn close(args: &[String]) -> Result<(), String> {
    let args = Args::parse(
        args,
        &["root", "session", "ended", "commit", "into", "kept"],
        &[],
    )?;
    let root = StoreRoot::new(PathBuf::from(args.need("root")?));
    let session = unhex::<16>(args.need("session")?)
        .map(SessionId)
        .ok_or("--session must be 32 lowercase hex digits")?;
    let closed = match args.need("ended")? {
        "landed" => Closed::Landed {
            commit: args.need("commit")?.to_owned(),
            into: args.need("into")?.to_owned(),
        },
        "discarded" => Closed::Discarded {
            kept: args.get("kept").map(str::to_owned),
        },
        other => return Err(format!("--ended {other}: expected landed or discarded")),
    };
    let _held = claim(&root, session)?;
    let store =
        SqliteEventStore::open(&root, session, Access::Writer).map_err(|e| e.to_string())?;
    let clock = SystemClock::default();
    runtime()?
        .block_on(acp_worker::close::close(
            &store,
            closed,
            &clock,
            Arc::new(OsRng),
        ))
        .map_err(|e| e.to_string())
}

fn import(args: &[String]) -> Result<(), String> {
    let args = Args::parse(
        args,
        &[
            "root",
            "session",
            "agent",
            "cwd",
            "agent-session",
            "title",
            "base",
        ],
        &["dir"],
    )?;
    let root = StoreRoot::new(PathBuf::from(args.need("root")?));
    let session = unhex::<16>(args.need("session")?)
        .map(SessionId)
        .ok_or("--session must be 32 lowercase hex digits")?;
    let cwd = dunce::canonicalize(args.need("cwd")?)
        .map_err(|e| format!("--cwd {}: {e}", args.need("cwd").unwrap_or_default()))?;
    let (workspace, parent, budget, run) = lineage(&args, &cwd)?;
    let (program, agent_args) = args
        .rest
        .split_first()
        .ok_or("the agent's command follows --")?;
    let clock = SystemClock::default();
    let origin = SessionOrigin {
        session,
        agent: args.need("agent")?.to_owned(),
        workspace,
        parent,
        budget,
        run,
        created_at: clock.now(),
    };
    let ask = acp_worker::import::Ask {
        link: LinkConfig {
            agent: AgentSpawn::Process(Launch {
                program: PathBuf::from(program),
                args: agent_args.to_vec(),
                env: Vec::new(),
            }),
            cwd,
            dirs: args.all("dir").map(PathBuf::from).collect(),
            open: Open::Import,
            // Nothing runs in it: it needs no other sessions, nor terminals.
            mcp: Vec::new(),
            v1_steering: SteerPolicy::CancelAndMerge,
            terminals: None,
            client_name: "collie".to_owned(),
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
        },
        agent_session: args.need("agent-session")?.to_owned(),
        title: args.get("title").map(str::to_owned),
    };
    let blobs = FileBlobStore::new(root.blobs_dir());
    let imported = runtime()?.block_on(acp_worker::import::import(
        ask,
        &blobs,
        &clock,
        Arc::new(OsRng),
    ))?;
    // Held while the log is written, as by every writer: a draft left by
    // a crash is then known abandoned once nothing holds its session.
    let _held = claim(&root, session)?;
    SqliteEventStore::import(&root, &origin, &imported.events, &imported.meta)
        .map(drop)
        .map_err(|e| e.to_string())
}

const RUN_ARGS: &[&str] = &[
    "root",
    "session",
    "agent",
    "cwd",
    "workspace",
    "base",
    "repo",
    "branch",
    "parent",
    "budget",
    "run",
    "v1-steering",
    "hc",
];

/// The host's terminals through herdr core `hc`, each labelled with the
/// data directory and the session it runs for.
fn terminals(hc: &str, root: &StoreRoot, session: SessionId, agent: &str) -> Arc<AgentTerminals> {
    let runtime = HerdrRuntime::new(HcCommand {
        program: PathBuf::from(hc),
        ..HcCommand::default()
    });
    let labels = core_ports::labels::agent(&root.path().to_string_lossy(), session, agent);
    Arc::new(AgentTerminals::new(Arc::new(runtime), labels))
}

/// How a v1 agent is steered: `--v1-steering`, merging by default.
fn steering(args: &Args) -> Result<SteerPolicy, String> {
    match args.get("v1-steering").unwrap_or("merge") {
        "queue" => Ok(SteerPolicy::Queue),
        "merge" => Ok(SteerPolicy::CancelAndMerge),
        other => Err(format!("--v1-steering {other}: expected queue or merge")),
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let args = Args::parse(args, RUN_ARGS, &["dir"])?;
    let root = StoreRoot::new(PathBuf::from(args.need("root")?));
    let session = unhex::<16>(args.need("session")?)
        .map(SessionId)
        .ok_or("--session must be 32 lowercase hex digits")?;
    let agent = args.need("agent")?.to_owned();
    // Not Windows' verbatim `\\?\C:\…`, which the agent would be given and
    // many programs cannot take; dunce keeps it only where it is needed.
    let cwd = dunce::canonicalize(args.need("cwd")?)
        .map_err(|e| format!("--cwd {}: {e}", args.need("cwd").unwrap_or_default()))?;
    let (workspace, parent, budget, run) = lineage(&args, &cwd)?;
    let v1_steering = steering(&args)?;
    let (program, agent_args) = args
        .rest
        .split_first()
        .ok_or("the agent's command follows --")?;

    acp_worker::detach::detach().map_err(|e| format!("cannot detach: {e}"))?;
    let clock = SystemClock::default();
    let workers = root.path().join("run").join("workers");
    // The session's lock before its log is touched: only its one worker
    // opens the log, and nothing deletes it while that worker holds it.
    let presence = Presence::claim(&workers, session).map_err(|e| e.to_string())?;
    let store = match SqliteEventStore::open(&root, session, Access::Writer) {
        Ok(store) => store,
        Err(OpenError::Missing(_)) => SqliteEventStore::create(
            &root,
            &SessionOrigin {
                session,
                agent: agent.clone(),
                workspace,
                parent,
                budget,
                run,
                created_at: clock.now(),
            },
        )
        .map_err(|e| e.to_string())?,
        Err(e) => return Err(e.to_string()),
    };
    let endpoint = ipc_local::worker_endpoint(&workers, session);
    let record = WorkerRecord {
        endpoint: endpoint.0.clone(),
        pid: std::process::id(),
        started_at: clock.now(),
    };
    let exe = std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
    let config = LinkConfig {
        agent: AgentSpawn::Process(Launch {
            program: PathBuf::from(program),
            args: agent_args.to_vec(),
            env: Vec::new(),
        }),
        cwd,
        dirs: store
            .origin()
            .workspace
            .dirs
            .iter()
            .map(PathBuf::from)
            .collect(),
        open: Open::Serve,
        mcp: vec![McpStdio {
            name: "collie".to_owned(),
            command: exe,
            args: vec!["mcp".to_owned(), endpoint.0.clone()],
        }],
        v1_steering,
        terminals: args
            .get("hc")
            .map(|hc| terminals(hc, &root, session, &agent)),
        client_name: "collie".to_owned(),
        client_version: env!("CARGO_PKG_VERSION").to_owned(),
    };
    let claim = &presence;
    let stopped = runtime()?.block_on(async move {
        let listener = LocalIpc
            .listen(&endpoint)
            .await
            .map_err(|e| e.to_string())?;
        // Found only once it can be reached.
        claim.publish(&record).map_err(|e| e.to_string())?;
        let (inputs, rx) = tokio::sync::mpsc::unbounded_channel();
        let (server, senders) = start_serving(listener, session, inputs);
        let ports = Ports {
            store,
            blobs: FileBlobStore::new(root.blobs_dir()),
            clock,
            rng: Arc::new(OsRng),
        };
        let stopped = runtime::run(ports, config, rx).await;
        stop_serving(server, senders).await;
        stopped.map_err(|e| e.to_string())
    })?;
    drop(presence);
    match stopped {
        Stopped::Shutdown | Stopped::Orphaned => Ok(()),
        Stopped::LinkFailed(why) => Err(format!("the agent link ended: {why}")),
        Stopped::Unopened(why) => Err(format!("the agent would not reopen the session: {why}")),
        Stopped::Closed => {
            Err("the session is closed: its work landed or its worktree was discarded".to_owned())
        }
    }
}

fn mcp(args: &[String]) -> Result<(), String> {
    let [endpoint] = args else {
        return Err(USAGE.to_owned());
    };
    let endpoint = WorkerEndpoint(endpoint.clone());
    runtime()?
        .block_on(acp_worker::mcp::run(endpoint))
        .map_err(|e| e.to_string())
}
