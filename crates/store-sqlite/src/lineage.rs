//! A session's workspace and place in its collaboration tree as SQL
//! columns, the same in a session's `info` table and in the index.

use core_ports::{PortError, PortResult};
use core_schema::collab::{SessionRef, SpawnBudget, Workspace, WorkspaceMode, WorkspaceSource};
use core_schema::ids::{DeviceId, RunId, SessionId};
use core_schema::run::RunMember;
use rusqlite::Row;
use rusqlite::types::Value;

/// The column definitions, for a `CREATE TABLE`.
pub(crate) const COLUMNS: &str = "
    workspace_mode TEXT NOT NULL CHECK (workspace_mode IN ('direct', 'worktree', 'snapshot')),
    workspace_path TEXT NOT NULL,
    workspace_base TEXT,
    workspace_dirs BLOB NOT NULL,
    workspace_repo TEXT,
    workspace_branch TEXT,
    parent_host TEXT CHECK (length(parent_host) BETWEEN 1 AND 64),
    parent_session BLOB CHECK (length(parent_session) = 16),
    budget_depth INTEGER CHECK (budget_depth BETWEEN 0 AND 255),
    root_host TEXT CHECK (length(root_host) BETWEEN 1 AND 64),
    root_session BLOB CHECK (length(root_session) = 16),
    run BLOB CHECK (length(run) = 16),
    run_ordinal INTEGER CHECK (run_ordinal BETWEEN 0 AND 255),
    CHECK ((run IS NULL) = (run_ordinal IS NULL)),
    CHECK (workspace_repo IS NOT NULL OR workspace_branch IS NULL),
    CHECK ((parent_host IS NULL) = (parent_session IS NULL)),
    CHECK ((budget_depth IS NULL) = (root_host IS NULL)
        AND (root_host IS NULL) = (root_session IS NULL))";

/// The column names in [`values`] order.
pub(crate) const NAMES: &str = "workspace_mode, workspace_path, workspace_base, workspace_dirs, \
    workspace_repo, workspace_branch, parent_host, parent_session, budget_depth, root_host, root_session, run, run_ordinal";

/// How many columns.
pub(crate) const COUNT: usize = 13;

fn mode_text(mode: WorkspaceMode) -> &'static str {
    match mode {
        WorkspaceMode::Direct => "direct",
        WorkspaceMode::Worktree => "worktree",
        WorkspaceMode::Snapshot => "snapshot",
    }
}

/// A session's workspace, its place in its collaboration tree, and its
/// run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Lineage {
    pub(crate) workspace: Workspace,
    pub(crate) parent: Option<SessionRef>,
    pub(crate) budget: Option<SpawnBudget>,
    pub(crate) run: Option<RunMember>,
}

/// The values for [`NAMES`].
pub(crate) fn values(lineage: &Lineage) -> [Value; COUNT] {
    let Lineage {
        workspace,
        parent,
        budget,
        run,
    } = lineage;
    let (parent, budget) = (*parent, *budget);
    let blob = |bytes: &[u8]| Value::Blob(bytes.to_vec());
    let text = |id: DeviceId| Value::Text(id.as_str().to_owned());
    let opt = |v: Option<Value>| v.unwrap_or(Value::Null);
    [
        Value::Text(mode_text(workspace.mode).to_owned()),
        Value::Text(workspace.path.clone()),
        opt(workspace.base.clone().map(Value::Text)),
        blob(&core_schema::codec::encode(&workspace.dirs)),
        opt(workspace
            .source
            .as_ref()
            .map(|s| Value::Text(s.repo.clone()))),
        opt(workspace
            .source
            .as_ref()
            .and_then(|s| s.branch.clone())
            .map(Value::Text)),
        opt(parent.map(|p| text(p.host))),
        opt(parent.map(|p| blob(&p.session.0))),
        opt(budget.map(|b| Value::Integer(i64::from(b.remaining_depth)))),
        opt(budget.map(|b| text(b.root.host))),
        opt(budget.map(|b| blob(&b.root.session.0))),
        opt(run.map(|r| blob(&r.run.0))),
        opt(run.map(|r| Value::Integer(i64::from(r.ordinal)))),
    ]
}

/// The raw columns, read inside a row closure.
pub(crate) type Raw = (
    String,
    String,
    Option<String>,
    Vec<u8>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<Vec<u8>>,
    Option<i64>,
    Option<String>,
    Option<Vec<u8>>,
    Option<Vec<u8>>,
    Option<i64>,
);

/// The columns starting at column `at` of `row`.
pub(crate) fn raw(row: &Row<'_>, at: usize) -> rusqlite::Result<Raw> {
    Ok((
        row.get(at)?,
        row.get(at + 1)?,
        row.get(at + 2)?,
        row.get(at + 3)?,
        row.get(at + 4)?,
        row.get(at + 5)?,
        row.get(at + 6)?,
        row.get(at + 7)?,
        row.get(at + 8)?,
        row.get(at + 9)?,
        row.get(at + 10)?,
        row.get(at + 11)?,
        row.get(at + 12)?,
    ))
}

pub(crate) fn decode(raw: Raw) -> PortResult<Lineage> {
    let (
        mode,
        path,
        base,
        dirs,
        repo,
        branch,
        parent_host,
        parent_session,
        depth,
        root_host,
        root_session,
        run,
        ordinal,
    ) = raw;
    let corrupt = |what: &str| PortError::Corrupt(format!("lineage: {what}"));
    let mode = match mode.as_str() {
        "direct" => WorkspaceMode::Direct,
        "worktree" => WorkspaceMode::Worktree,
        "snapshot" => WorkspaceMode::Snapshot,
        _ => return Err(corrupt("unknown workspace mode")),
    };
    let session_ref = |host: Option<String>, session: Option<Vec<u8>>| -> PortResult<_> {
        match (host, session) {
            (None, None) => Ok(None),
            (Some(host), Some(session)) => Ok(Some(SessionRef {
                host: DeviceId::new(&host).map_err(|_| corrupt("host id"))?,
                session: SessionId(
                    session
                        .try_into()
                        .map_err(|_| corrupt("session id length"))?,
                ),
            })),
            _ => Err(corrupt("half a session reference")),
        }
    };
    let parent = session_ref(parent_host, parent_session)?;
    let budget = match (depth, session_ref(root_host, root_session)?) {
        (None, None) => None,
        (Some(depth), Some(root)) => Some(SpawnBudget {
            remaining_depth: u8::try_from(depth).map_err(|_| corrupt("budget depth"))?,
            root,
        }),
        _ => return Err(corrupt("half a budget")),
    };
    let run = match (run, ordinal) {
        (None, None) => None,
        (Some(run), Some(ordinal)) => Some(RunMember {
            run: RunId(run.try_into().map_err(|_| corrupt("run id length"))?),
            ordinal: u8::try_from(ordinal).map_err(|_| corrupt("run ordinal"))?,
        }),
        _ => return Err(corrupt("half a run")),
    };
    let dirs = core_schema::codec::decode(&dirs).map_err(|_| corrupt("workspace dirs"))?;
    Ok(Lineage {
        workspace: Workspace {
            mode,
            path,
            base,
            dirs,
            source: match (repo, branch) {
                (Some(repo), branch) => Some(WorkspaceSource { repo, branch }),
                (None, None) => None,
                (None, Some(_)) => return Err(corrupt("a branch without its repository")),
            },
        },
        parent,
        budget,
        run,
    })
}

/// `?1, ?2, …, ?n`.
pub(crate) fn placeholders(n: usize) -> String {
    (1..=n)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ")
}
