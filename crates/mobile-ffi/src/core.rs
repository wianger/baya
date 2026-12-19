//! `CollieCore` (design §9): the app's one core, process-wide. It owns
//! the async runtime, `hosts.db` and `mirror.db`, and the engine with every
//! link to the Tailnet's hosts. Calls return at once; what follows comes
//! through [`CoreListener`]. A call that starts something returns its
//! ticket, which its answer carries.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use core_schema::collab::{ChangeKind, Entry, FileChange};
use core_schema::control::{ChangesFrom, Integration, NewSession, Place, Reply, SessionCommand};
use core_schema::control::{Refusal, Refused, ShellOutcome};
use core_schema::event::{BlockContent, Decision, ImageRef, MediaRef, Resource, ResourceBody};
use core_schema::hex::{hex, unhex};
use core_schema::ids::{
    BlobHash, DeviceId, FenceEpoch, ImageKey, PromptId, RequestId, RunId, SessionId, TermId, TurnId,
};
use core_schema::prompt::Part;
use core_schema::run::{NewRun, RunAgent};
use core_schema::worker::ConfigValue;
use net_tailscale::{COLLIE_PORT, DialError, DialOptions, LinkConfig, TcpLink};
use store_sqlite::{Mirror, OpenError, PhoneHosts};

use crate::engine::{Ask, DialFailure, Dialer, Engine, PatchOf, RunTerm, Update};
use crate::files::{FileSourceArg, FileView, FilesView, MentionArg};
use crate::runs::{RunAgentArg, RunSummaryView, RunView};
use crate::terminal::{RenderSettings, TerminalError, TerminalListener, TerminalView, Views};
use crate::views::{
    self, ApprovalView, HostView, SessionPatch, SessionRow, TermView, Told, UnreachedView,
};
use core_schema::bulk::FileSource;

/// The core alive in this process, if any: one at a time.
static CORE: Mutex<Weak<CollieCore>> = Mutex::new(Weak::new());

#[uniffi::export(callback_interface)]
pub trait CoreListener: Send + Sync {
    /// Every host, and every address not reached yet.
    /// `me` is this device, once a host has said who it is.
    fn on_hosts(&self, hosts: Vec<HostView>, unreached: Vec<UnreachedView>, me: Option<String>);
    /// A host's sessions changed: `removed` are session IDs.
    fn on_sessions(&self, host: String, upserted: Vec<SessionRow>, removed: Vec<String>);
    /// A host is forgotten: all kept of it goes, its sessions, runs and
    /// terminals. Said once, after the phone's store has it.
    fn on_host_forgotten(&self, host: String);
    /// A host edit saved, or why not: then nothing changed.
    fn on_host_edited(&self, ticket: u64, error: Option<String>);
    /// A host's parallel runs changed: `removed` are run IDs.
    fn on_runs(&self, host: String, upserted: Vec<RunView>, removed: Vec<String>);
    /// Every approval waiting, on every host.
    fn on_approvals(&self, approvals: Vec<ApprovalView>);
    fn on_answer(&self, ticket: u64, answer: Answer);
    /// How deleting `session` from this device came out, its shells and
    /// all, apart from its delete's answer: when the host stopped trying
    /// on its own, or when looked up after the answer was lost with the
    /// link. [`Answer::Deleted`], or [`Answer::Refused`] when the host says
    /// it was not deleted ([`RefusedView::SessionLive`]) or knows no
    /// deletion of it ([`RefusedView::NoSuchSession`]).
    fn on_shell_cleanup(&self, host: String, session: String, outcome: Answer);
    fn on_session(&self, patch: SessionPatch);
    /// A host's terminals, or why they cannot be listed now.
    fn on_terms(&self, host: String, terms: Vec<TermView>, unavailable: Option<String>);
    fn on_term_started(&self, ticket: u64, term: Option<u32>, error: Option<String>);
    /// A terminal kill done, or why not.
    fn on_term_killed(&self, ticket: u64, error: Option<String>);
    fn on_term_detached(&self, host: String, term: u32, why: String);
    /// An upload stored as `blob`, or why not.
    fn on_uploaded(&self, ticket: u64, blob: Option<String>, error: Option<String>);
    /// A blob's bytes, checked against its hash, or why not.
    fn on_blob(&self, ticket: u64, bytes: Option<Vec<u8>>, error: Option<String>);
    /// A file's patch (`cut` when the host cut it short), or why not.
    fn on_patch(&self, ticket: u64, patch: Option<String>, cut: bool, error: Option<String>);
    /// A file read for a viewer, or why not.
    fn on_file(&self, ticket: u64, file: Option<FileView>, error: Option<String>);
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct SearchHitView {
    pub session: String,
    pub message: String,
    pub snippet: String,
}

/// A session an agent keeps itself, which the host could import.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ImportableView {
    /// The agent's own ID for it: what importing names.
    pub id: String,
    pub cwd: String,
    pub title: Option<String>,
    /// Unix milliseconds, if the agent said when it was last active.
    pub updated: Option<u64>,
    /// The Collie session it already is, if it was imported.
    pub imported: Option<String>,
}

/// What a path holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum FileEntryView {
    File,
    Executable,
    Symlink,
    Submodule,
}

impl From<Entry> for FileEntryView {
    fn from(entry: Entry) -> Self {
        match entry {
            Entry::File => Self::File,
            Entry::Executable => Self::Executable,
            Entry::Symlink => Self::Symlink,
            Entry::Submodule => Self::Submodule,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ChangeKindView {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
}

/// One file a session changed.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct FileChangeView {
    pub path: String,
    /// Where it was renamed or copied from.
    pub from: Option<String>,
    pub kind: ChangeKindView,
    pub entry: FileEntryView,
    /// What it held before, when its mode or type changed.
    pub was: Option<FileEntryView>,
    /// Lines added and removed; `None` for a binary file or a submodule.
    pub added: Option<u64>,
    pub removed: Option<u64>,
}

impl From<FileChange> for FileChangeView {
    fn from(f: FileChange) -> Self {
        Self {
            path: f.path,
            from: f.from,
            kind: match f.kind {
                ChangeKind::Added => ChangeKindView::Added,
                ChangeKind::Modified => ChangeKindView::Modified,
                ChangeKind::Deleted => ChangeKindView::Deleted,
                ChangeKind::Renamed => ChangeKindView::Renamed,
                ChangeKind::Copied => ChangeKindView::Copied,
                ChangeKind::TypeChanged => ChangeKindView::TypeChanged,
            },
            entry: f.entry.into(),
            was: f.was.map(Into::into),
            added: f.lines.map(|l| l.0),
            removed: f.lines.map(|l| l.1),
        }
    }
}

/// A page of what a session changed since its base.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ChangesView {
    pub base: String,
    /// The state they were listed at: the next page and each patch name it.
    pub at: String,
    /// Every file's, not this page's only.
    pub total_files: u32,
    pub added: u64,
    pub removed: u64,
    pub files: Vec<FileChangeView>,
    pub more: bool,
}

/// What landing a session's work did.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct LandedView {
    pub commit: String,
    /// The session's own branch it is on; jj's changes are on none.
    pub branch: Option<String>,
    /// The branch it came from.
    pub into: Option<String>,
    pub integration: IntegrationView,
    /// The work is in its branch: the session is closed, its worktree gone.
    pub closed: bool,
}

/// What discarding a worktree would lose, as it is now.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct AtRiskView {
    /// Changed and untracked files, the first of them named.
    pub changed: u32,
    pub paths: Vec<String>,
    /// Commits not in the branch it came from.
    pub unlanded: u32,
    /// Ignored files and directories, the first of them named.
    pub ignored: u32,
    pub ignored_paths: Vec<String>,
    /// jj keeps the workspace's change, this one.
    pub kept: Option<String>,
    /// What discarding accepts to discard just this.
    pub token: String,
}

/// What became of bringing the work into the branch it came from.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum IntegrationView {
    NotAsked,
    Already,
    FastForward,
    Merged { merge: String },
    NoBranch,
    CheckedOut { worktree: String },
    Conflicts { paths: Vec<String> },
    Moved,
    Altered,
}

impl From<Integration> for IntegrationView {
    fn from(integration: Integration) -> Self {
        match integration {
            Integration::NotAsked => Self::NotAsked,
            Integration::Already => Self::Already,
            Integration::FastForward => Self::FastForward,
            Integration::Merged { merge } => Self::Merged { merge },
            Integration::NoBranch => Self::NoBranch,
            Integration::CheckedOut { worktree } => Self::CheckedOut { worktree },
            Integration::Conflicts { paths } => Self::Conflicts { paths },
            Integration::Moved => Self::Moved,
            Integration::Altered => Self::Altered,
        }
    }
}

/// Where a host is with a deleted session's companion shells.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum CleanupPhaseView {
    /// Not all seen to; the host goes on trying on its own.
    InProgress,
    /// Not all seen to, and given up on: only
    /// [`CollieCore::retry_shell_cleanup`] tries again.
    Exhausted,
    Settled,
}

impl From<core_schema::control::CleanupPhase> for CleanupPhaseView {
    fn from(phase: core_schema::control::CleanupPhase) -> Self {
        use core_schema::control::CleanupPhase;
        match phase {
            CleanupPhase::InProgress => Self::InProgress,
            CleanupPhase::Exhausted => Self::Exhausted,
            CleanupPhase::Settled => Self::Settled,
        }
    }
}

/// A host's answer to a call.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Answer {
    /// Done as asked.
    Done,
    Created {
        session: String,
    },
    /// A prompt or steer began turn `turn`, or waits for it.
    Turn {
        turn: u32,
        queued: bool,
    },
    Hits {
        hits: Vec<SearchHitView>,
    },
    /// What an agent keeps, all of it unless `complete` is false.
    Importable {
        sessions: Vec<ImportableView>,
        complete: bool,
    },
    /// An approval that moved on: decided elsewhere or superseded.
    Stale,
    Changes {
        changes: ChangesView,
    },
    Landed {
        landed: LandedView,
    },
    /// What discarding the worktree would lose now.
    AtRisk {
        risk: AtRiskView,
    },
    /// The worktree is gone and the session closed; in jj, its change
    /// `kept` is kept.
    Discarded {
        kept: Option<String>,
    },
    /// The session is deleted. Its shells `kept` run on, as the user's
    /// own; those it could not stop or keep, each with why; `phase`, where
    /// the host is with them.
    Deleted {
        kept: Vec<u32>,
        failed: Vec<String>,
        phase: CleanupPhaseView,
    },
    /// The session's companion shell.
    Shell {
        shell: ShellView,
    },
    /// A run as the host keeps it now.
    Run {
        run: RunView,
    },
    RunSummary {
        summary: RunSummaryView,
    },
    /// A picker's query, answered.
    Files {
        found: FilesView,
    },
    /// The host's streamer serves its screen, `width` by `height`
    /// pixels, at this HTTP port of the host's address.
    Screen {
        port: u16,
        width: u16,
        height: u16,
        /// What pairing and stopping name.
        hold: u64,
    },
    Refused {
        why: RefusedView,
        /// The host's own account, in English: for logs, and for words
        /// when `why` is `Other`.
        detail: String,
    },
}

/// How asking for a session's shell came out.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ShellView {
    /// This terminal; `created`: just started for it.
    Opened {
        term: u32,
        created: bool,
    },
    /// It has several: which to show is the user's.
    Choose {
        terms: Vec<u32>,
    },
    /// One may still be starting: asking again finds it.
    Unknown,
    Failed {
        why: String,
    },
}

impl From<ShellOutcome> for ShellView {
    fn from(outcome: ShellOutcome) -> Self {
        match outcome {
            ShellOutcome::Opened { term, created } => Self::Opened {
                term: term.0,
                created,
            },
            ShellOutcome::Choose(terms) => Self::Choose {
                terms: terms.iter().map(|t| t.0).collect(),
            },
            ShellOutcome::Unknown => Self::Unknown,
            ShellOutcome::Failed(why) => Self::Failed { why },
        }
    }
}

/// Why a request was refused, for the app to say in its own words.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum RefusedView {
    NoSuchAgent {
        agent: String,
    },
    NotADirectory {
        path: String,
    },
    NoSuchRepository {
        repo: String,
    },
    NoSuchSession,
    SessionNotLive,
    SessionLive,
    SessionStarting,
    HostStarting,
    WorkerGone,
    WorkerSilent,
    LaunchFailed,
    NoSuchApproval,
    TurnNotRunning,
    Agent,
    NoListing,
    NoSuchHost {
        host: String,
    },
    UnreachableHost {
        host: String,
    },
    /// The connection to the host ended, or there is none.
    LinkLost,
    DirectPathOnly,
    NoScreen,
    ScreenOff,
    ScreenBusy,
    ScreenFailed,
    BadPin,
    PairingFailed,
    SearchFailed,
    NotARepository,
    NotAWorktree,
    SessionClosed,
    SessionBusy,
    BadTitle,
    SessionDeleted,
    NoShellHere,
    ShellsOpen,
    WorkspaceShared,
    SnapshotInUse,
    TreeFull,
    WorkspaceChanged,
    NoSuchBase {
        base: String,
    },
    NoSuchRun,
    RunDiffers,
    RunSize,
    RunInUse,
    NotServed,
    Other,
}

impl From<Refused> for RefusedView {
    fn from(why: Refused) -> Self {
        match why {
            Refused::NoSuchAgent { agent } => Self::NoSuchAgent { agent },
            Refused::NotADirectory { path } => Self::NotADirectory { path },
            Refused::NoSuchRepository { repo } => Self::NoSuchRepository { repo },
            Refused::NoSuchSession => Self::NoSuchSession,
            Refused::SessionNotLive => Self::SessionNotLive,
            Refused::SessionLive => Self::SessionLive,
            Refused::SessionStarting => Self::SessionStarting,
            Refused::HostStarting => Self::HostStarting,
            Refused::WorkerGone => Self::WorkerGone,
            Refused::WorkerSilent => Self::WorkerSilent,
            Refused::LaunchFailed => Self::LaunchFailed,
            Refused::NoSuchApproval => Self::NoSuchApproval,
            Refused::TurnNotRunning => Self::TurnNotRunning,
            Refused::Agent => Self::Agent,
            Refused::NoListing => Self::NoListing,
            Refused::NoSuchHost { host } => Self::NoSuchHost { host },
            Refused::UnreachableHost { host } => Self::UnreachableHost { host },
            Refused::LinkLost => Self::LinkLost,
            Refused::DirectPathOnly => Self::DirectPathOnly,
            Refused::NoScreen => Self::NoScreen,
            Refused::ScreenOff => Self::ScreenOff,
            Refused::ScreenBusy => Self::ScreenBusy,
            Refused::ScreenFailed => Self::ScreenFailed,
            Refused::BadPin => Self::BadPin,
            Refused::PairingFailed => Self::PairingFailed,
            Refused::SearchFailed => Self::SearchFailed,
            Refused::NotARepository => Self::NotARepository,
            Refused::NotAWorktree => Self::NotAWorktree,
            Refused::SessionClosed => Self::SessionClosed,
            Refused::SessionBusy => Self::SessionBusy,
            Refused::BadTitle => Self::BadTitle,
            Refused::SessionDeleted => Self::SessionDeleted,
            Refused::NoShellHere => Self::NoShellHere,
            Refused::ShellsOpen { .. } => Self::ShellsOpen,
            Refused::WorkspaceShared => Self::WorkspaceShared,
            Refused::SnapshotInUse => Self::SnapshotInUse,
            Refused::TreeFull => Self::TreeFull,
            Refused::WorkspaceChanged => Self::WorkspaceChanged,
            Refused::NoSuchBase { base } => Self::NoSuchBase { base },
            Refused::NoSuchRun => Self::NoSuchRun,
            Refused::RunDiffers => Self::RunDiffers,
            Refused::RunSize => Self::RunSize,
            Refused::RunInUse => Self::RunInUse,
            Refused::NotServed => Self::NotServed,
            Refused::Other => Self::Other,
        }
    }
}

fn refused(refusal: Refusal) -> Answer {
    Answer::Refused {
        why: refusal.why.into(),
        detail: refusal.detail,
    }
}

/// Tells `l` the answer `update` is, if it is one of bytes moved (a blob,
/// a patch, a file or an image read, an upload); any other is given back.
fn transferred(l: &dyn CoreListener, update: Update) -> Option<Update> {
    match update {
        Update::Fetched { ticket, result } => match result {
            Ok(bytes) => l.on_blob(ticket, Some(bytes), None),
            Err(why) => l.on_blob(ticket, None, Some(why)),
        },
        Update::Patched { ticket, result } => match result {
            Ok(patch) => l.on_patch(
                ticket,
                Some(String::from_utf8_lossy(&patch.text).into_owned()),
                patch.cut,
                None,
            ),
            Err(why) => l.on_patch(ticket, None, false, Some(why)),
        },
        Update::FileRead { ticket, result } => match result {
            Ok((bytes, end)) => {
                l.on_file(ticket, Some(crate::files::file_view(bytes, end)), None);
            }
            Err(why) => l.on_file(ticket, None, Some(why)),
        },
        Update::ImageRead { ticket, result } => match result {
            Ok(png) => l.on_file(ticket, Some(crate::files::png_view(png)), None),
            Err(why) => l.on_file(ticket, None, Some(why)),
        },
        Update::Uploaded { ticket, result } => match result {
            Ok(hash) => l.on_uploaded(ticket, Some(hex(&hash.0)), None),
            Err(why) => l.on_uploaded(ticket, None, Some(why)),
        },
        other => return Some(other),
    }
    None
}

/// What came of a deleted session's companion shells: those kept as the
/// user's own, and a line for each not seen to.
fn deleted(cleanup: core_schema::control::ShellCleanup) -> Answer {
    let kept = cleanup.kept.iter().map(|t| t.0).collect();
    let phase = cleanup.phase.into();
    let failed =
        cleanup
            .failed
            .into_iter()
            .map(|(term, why)| format!("{}: {why}", term.0))
            .chain(cleanup.unseen.map(|why| {
                format!("its shells could not be looked at ({why})")
            }))
            .chain(cleanup.uncertain.into_iter().map(|term| {
                format!(
                    "{}: gone after the host restarted while seeing to it; whether it was stopped is not known",
                    term.0
                )
            }))
            .collect();
    Answer::Deleted {
        kept,
        failed,
        phase,
    }
}

pub(crate) fn answer(reply: Reply) -> Answer {
    match reply {
        Reply::Resolved | Reply::Done => Answer::Done,
        Reply::Deleted(cleanup) => deleted(cleanup),
        Reply::Shell(outcome) => Answer::Shell {
            shell: outcome.into(),
        },
        Reply::Created { session } => Answer::Created {
            session: hex(&session.0),
        },
        Reply::Changes(page) => Answer::Changes {
            changes: ChangesView {
                base: page.base,
                at: page.at,
                total_files: page.total.files,
                added: page.total.added,
                removed: page.total.removed,
                files: page.files.into_iter().map(Into::into).collect(),
                more: page.more,
            },
        },
        Reply::Landed(landed) => Answer::Landed {
            landed: LandedView {
                commit: landed.commit,
                branch: landed.branch,
                into: landed.into,
                integration: landed.integration.into(),
                closed: landed.closed,
            },
        },
        Reply::AtRisk(risk) => Answer::AtRisk {
            risk: AtRiskView {
                changed: risk.changed,
                paths: risk.paths,
                unlanded: risk.unlanded,
                ignored: risk.ignored,
                ignored_paths: risk.ignored_paths,
                kept: risk.kept,
                token: risk.token,
            },
        },
        Reply::Discarded { kept } => Answer::Discarded { kept },
        Reply::Run(run) => Answer::Run {
            run: crate::runs::run_view(&run),
        },
        Reply::RunSummary(summary) => Answer::RunSummary {
            summary: crate::runs::summary_view(summary),
        },
        Reply::Files(found) => Answer::Files {
            found: crate::files::files_view(found),
        },
        Reply::Hits(hits) => Answer::Hits {
            hits: hits
                .into_iter()
                .map(|h| SearchHitView {
                    session: hex(&h.session.0),
                    message: h.message.0,
                    snippet: h.snippet,
                })
                .collect(),
        },
        Reply::Importable { sessions, complete } => Answer::Importable {
            sessions: sessions
                .into_iter()
                .map(|i| ImportableView {
                    id: i.session.id,
                    cwd: i.session.cwd,
                    title: i.session.title,
                    updated: i.session.updated.map(|u| u.0),
                    imported: i.imported.map(|s| hex(&s.0)),
                })
                .collect(),
            complete,
        },
        Reply::Stale => Answer::Stale,
        Reply::Screen {
            port,
            width,
            height,
            hold,
        } => Answer::Screen {
            port,
            width,
            height,
            hold,
        },
        Reply::Turn { turn, queued } => Answer::Turn {
            turn: turn.0,
            queued,
        },
        Reply::Refused(refusal) => refused(refusal),
        other => refused(Refusal::other(format!("unexpected answer {other:?}"))),
    }
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum CoreError {
    #[error("a core runs already")]
    AlreadyRunning,
    #[error("the core cannot start: {reason}")]
    Start { reason: String },
    /// The phone's hosts were stored by another build of the app, which
    /// this one refuses to read; [`reset_hosts`] deletes them.
    #[error("the hosts were stored by another build ({found}; this build uses {expected})")]
    StaleHosts { found: String, expected: String },
    #[error("{what} is not valid: {value}")]
    Invalid { what: String, value: String },
}

fn invalid(what: &str, value: &str) -> CoreError {
    CoreError::Invalid {
        what: what.to_owned(),
        value: value.to_owned(),
    }
}

fn device(id: &str) -> Result<DeviceId, CoreError> {
    DeviceId::new(id).map_err(|_| invalid("host", id))
}

fn run_id(id: &str) -> Result<RunId, CoreError> {
    unhex(id).map(RunId).ok_or_else(|| invalid("run", id))
}

fn session(id: &str) -> Result<SessionId, CoreError> {
    unhex(id)
        .map(SessionId)
        .ok_or_else(|| invalid("session", id))
}

/// A blob uploaded with [`CollieCore::upload`], to send with a prompt.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Attachment {
    pub blob: String,
    pub size: u64,
    pub mime: String,
    /// What the user called it: a file name, say.
    pub name: String,
}

/// A draft's parts: its text with its mentions in place, then each
/// attachment.
fn drafted(
    text: String,
    mentions: Vec<MentionArg>,
    attachments: Vec<Attachment>,
) -> Result<Vec<Part>, CoreError> {
    if mentions.is_empty() {
        return parts(text, attachments);
    }
    let mut out =
        crate::files::draft_parts(&text, mentions).map_err(|why| invalid("mentions", &why))?;
    out.extend(parts(String::new(), attachments)?);
    Ok(out)
}

/// A prompt's parts: its text, if any, then each attachment, an image,
/// audio or an embedded file by its MIME type.
fn parts(text: String, attachments: Vec<Attachment>) -> Result<Vec<Part>, CoreError> {
    let mut parts = Vec::new();
    if !text.trim().is_empty() {
        parts.push(Part::Block(BlockContent::Text(text)));
    }
    for a in attachments {
        let blob = unhex(&a.blob)
            .map(BlobHash)
            .ok_or_else(|| invalid("blob", &a.blob))?;
        parts.push(Part::Block(if a.mime.starts_with("image/") {
            BlockContent::Image(ImageRef {
                blob,
                size: a.size,
                mime: a.mime,
                pixels: None,
                uri: None,
            })
        } else if a.mime.starts_with("audio/") {
            BlockContent::Audio(MediaRef {
                blob,
                size: a.size,
                mime: a.mime,
            })
        } else {
            BlockContent::Resource(Resource {
                uri: a.name.clone(),
                name: Some(a.name),
                mime: Some(a.mime),
                body: ResourceBody::Blob {
                    hash: blob,
                    size: a.size,
                },
            })
        }));
    }
    Ok(parts)
}

/// How long a host's name may take to look up.
const RESOLVE: std::time::Duration = std::time::Duration::from_secs(3);

/// Dials hosts over the Tailnet: the phone's VPN carries plain TCP.
pub(crate) struct Tailnet;

impl Dialer for Tailnet {
    type Link = TcpLink;

    /// Every address `address` names is tried, IPv4 first: an IPv6 one
    /// the phone cannot route keeps it from no host. A name is looked up
    /// anew each time, within [`RESOLVE`].
    async fn dial(&self, address: &str) -> Result<TcpLink, DialFailure> {
        let failed = |why: String| DialFailure::Failed(format!("{address}: {why}"));
        let found = tokio::time::timeout(RESOLVE, tokio::net::lookup_host((address, COLLIE_PORT)))
            .await
            .map_err(|_| failed("no answer to its name".to_owned()))?
            .map_err(|e| failed(e.to_string()))?;
        let mut addrs: Vec<std::net::SocketAddr> = found.collect();
        addrs.sort_by_key(|a| !a.is_ipv4());
        addrs.dedup();
        let options = DialOptions {
            bind: None,
            link: LinkConfig::default(),
        };
        let mut why = "it has no address".to_owned();
        for addr in addrs {
            match net_tailscale::dial(addr, &options).await {
                Ok(link) => return Ok(link),
                Err(DialError::VersionMismatch { peer }) => {
                    return Err(DialFailure::VersionMismatch { peer_build: peer });
                }
                Err(other) => why = other.to_string(),
            }
        }
        Err(failed(why))
    }
}

/// Turns the engine's updates into the listener's calls, and screens into
/// the terminal views showing them.
struct Teller {
    listener: Box<dyn CoreListener>,
    told: Mutex<BTreeMap<(DeviceId, SessionId), Told>>,
    views: Views,
}

impl Teller {
    /// What changed of an open session since it was last told.
    fn patch(&self, open: &crate::engine::OpenSession) -> SessionPatch {
        let mut told = self.told.lock().unwrap_or_else(PoisonError::into_inner);
        views::patch(told.entry((open.host, open.session)).or_default(), open)
    }

    fn tell(&self, update: Update) {
        let l = &self.listener;
        let Some(update) = transferred(&**l, update) else {
            return;
        };
        match update {
            Update::Hosts {
                hosts,
                unreached,
                me,
            } => l.on_hosts(
                hosts.iter().map(views::host).collect(),
                unreached.iter().map(views::unreached).collect(),
                me.map(|d| d.to_string()),
            ),
            Update::Sessions {
                host,
                upserted,
                removed,
            } => {
                let id = host.to_string();
                l.on_sessions(
                    id.clone(),
                    upserted
                        .iter()
                        .map(|s| views::session_row(&id, s))
                        .collect(),
                    removed.iter().map(|s| hex(&s.0)).collect(),
                );
            }
            Update::Runs {
                host,
                upserted,
                removed,
            } => l.on_runs(
                host.to_string(),
                upserted.iter().map(crate::runs::run_view).collect(),
                removed.iter().map(|r| hex(&r.0)).collect(),
            ),
            Update::HostForgotten { host } => l.on_host_forgotten(host.to_string()),
            Update::Edited { ticket, error } => l.on_host_edited(ticket, error),
            Update::Approvals(all) => l.on_approvals(all.iter().map(views::approval).collect()),
            Update::Answer { ticket, reply } => l.on_answer(ticket, answer(reply)),
            Update::ShellCleanup {
                host,
                session,
                cleanup,
            } => l.on_shell_cleanup(
                host.to_string(),
                hex(&session.0),
                cleanup.map_or_else(refused, deleted),
            ),
            Update::Session(open) => l.on_session(self.patch(&open)),
            Update::Terms { host, terms } => match terms {
                Ok(terms) => l.on_terms(
                    host.to_string(),
                    terms.iter().map(views::term).collect(),
                    None,
                ),
                Err(why) => l.on_terms(host.to_string(), Vec::new(), Some(why)),
            },
            Update::Ran { ticket, result } => match result {
                Ok(term) => l.on_term_started(ticket, Some(term.0), None),
                Err(why) => l.on_term_started(ticket, None, Some(why)),
            },
            Update::Killed { ticket, result } => l.on_term_killed(ticket, result.err()),
            Update::Screen { host, term, screen } => self.views.screen(host, term, screen),
            Update::Backlog {
                host,
                term,
                backlog,
            } => self.views.backlog(host, term, backlog),
            Update::Detached { host, term, why } => {
                l.on_term_detached(host.to_string(), term.0, why);
            }
            Update::TermLive { host, term, live } => self.views.live(host, term, live),
            Update::Unsent { host, term } => self.views.unsent(host, term),
            Update::Image {
                host,
                term,
                key,
                image,
            } => self.views.image(host, term, key, image),
            // Told by `transferred`.
            Update::Fetched { .. }
            | Update::Patched { .. }
            | Update::FileRead { .. }
            | Update::ImageRead { .. }
            | Update::Uploaded { .. } => {}
        }
    }

    /// Forgets what was told of a closed session: opening it again tells
    /// it whole.
    fn forget(&self, host: DeviceId, session: SessionId) {
        self.told
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&(host, session));
    }
}

#[derive(uniffi::Object)]
pub struct CollieCore {
    engine: Engine,
    teller: Arc<Teller>,
    tickets: AtomicU64,
    // Last: the engine's tasks stop before the runtime goes.
    _runtime: tokio::runtime::Runtime,
}

impl CollieCore {
    pub(crate) fn engine(&self) -> &Engine {
        &self.engine
    }

    pub(crate) fn views(&self) -> &Views {
        &self.teller.views
    }
}

impl std::fmt::Debug for CollieCore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CollieCore").finish_non_exhaustive()
    }
}

impl CollieCore {
    fn ticket(&self) -> u64 {
        self.tickets.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn ask(&self, host: &str, ask: Ask) -> Result<u64, CoreError> {
        let host = device(host)?;
        let ticket = self.ticket();
        self.engine.ask(host, ticket, ask);
        Ok(ticket)
    }

    fn command(&self, host: &str, id: &str, command: SessionCommand) -> Result<u64, CoreError> {
        let session = session(id)?;
        self.ask(host, Ask::Command { session, command })
    }
}

pub(crate) const HOSTS_DB: &str = "hosts.db";

fn open_hosts(dir: &Path) -> Result<PhoneHosts, CoreError> {
    PhoneHosts::open(&dir.join(HOSTS_DB)).map_err(|e| match e {
        OpenError::VersionMismatch {
            found, expected, ..
        } => CoreError::StaleHosts { found, expected },
        e => CoreError::Start {
            reason: e.to_string(),
        },
    })
}

/// Deletes the hosts the phone stored: what
/// [`CoreError::StaleHosts`] asks for. Hosts are added again by hand.
///
/// # Errors
/// A core runs, or the store cannot be deleted.
#[uniffi::export]
pub fn reset_hosts(data_dir: String) -> Result<(), CoreError> {
    let slot = CORE.lock().unwrap_or_else(PoisonError::into_inner);
    if slot.upgrade().is_some() {
        return Err(CoreError::AlreadyRunning);
    }
    PhoneHosts::remove(&PathBuf::from(data_dir).join(HOSTS_DB)).map_err(|e| CoreError::Start {
        reason: e.to_string(),
    })
}

#[uniffi::export]
impl CollieCore {
    /// Starts the process's core on the stores in `data_dir`.
    ///
    /// # Errors
    /// A core runs already, or the stores or the runtime cannot be opened.
    #[uniffi::constructor]
    pub fn start(
        data_dir: String,
        listener: Box<dyn CoreListener>,
    ) -> Result<Arc<Self>, CoreError> {
        let mut slot = CORE.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.upgrade().is_some() {
            return Err(CoreError::AlreadyRunning);
        }
        let start = |reason: String| CoreError::Start { reason };
        let dir = PathBuf::from(data_dir);
        let hosts = open_hosts(&dir)?;
        let mirror = Mirror::open(&dir.join("mirror.db")).map_err(|e| start(e.to_string()))?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("collie-core")
            .enable_all()
            .build()
            .map_err(|e| start(e.to_string()))?;
        let teller = Arc::new(Teller {
            listener,
            told: Mutex::new(BTreeMap::new()),
            views: Views::default(),
        });
        let engine = {
            let _entered = runtime.enter();
            let teller = teller.clone();
            Engine::start(Tailnet, hosts, mirror, move |u| teller.tell(u)).map_err(start)?
        };
        let core = Arc::new(Self {
            engine,
            teller,
            tickets: AtomicU64::new(0),
            _runtime: runtime,
        });
        *slot = Arc::downgrade(&core);
        Ok(core)
    }

    /// Links to `address`, an IP address or a MagicDNS name, from now on;
    /// answered by [`CoreListener::on_host_edited`] under the ticket.
    pub fn add_host(&self, address: String) -> u64 {
        let ticket = self.ticket();
        self.engine.add_host(address, ticket);
        ticket
    }

    /// Stops trying `address`, one the user added that was not reached;
    /// answered by [`CoreListener::on_host_edited`] under the ticket.
    pub fn forget_address(&self, address: String) -> u64 {
        let ticket = self.ticket();
        self.engine.forget_address(address, ticket);
        ticket
    }

    /// Forgets `host` and all this phone keeps of it; answered by
    /// [`CoreListener::on_host_edited`] under the ticket. A host still on
    /// the Tailnet comes back when another host next says so; while
    /// another host is linked, a linked one is kept.
    ///
    /// # Errors
    /// `host` is no host ID.
    pub fn forget_host(&self, host: &str) -> Result<u64, CoreError> {
        let host = device(host)?;
        let ticket = self.ticket();
        self.engine.forget_host(host, ticket);
        Ok(ticket)
    }

    /// Whether the app is on screen: links are checked less often while
    /// it is not, so the phone sleeps.
    pub fn set_foreground(&self, foreground: bool) {
        self.engine.set_away(!foreground);
    }

    /// Starts a session on `host`: in `directory` as it is, or in a
    /// worktree of `repo` (an alias or a path) from `base`.
    ///
    /// # Errors
    /// Neither or both of `directory` and `repo`, or an unknown host.
    #[expect(
        clippy::too_many_arguments,
        reason = "a UniFFI call takes no records it needn't"
    )]
    pub fn create_session(
        &self,
        host: &str,
        agent: String,
        directory: Option<String>,
        repo: Option<String>,
        base: Option<String>,
        mode: Option<String>,
        prompt: String,
        attachments: Vec<Attachment>,
    ) -> Result<u64, CoreError> {
        let place = match (directory, repo) {
            (Some(path), None) => Place::Directory { path },
            (None, Some(repo)) => Place::Worktree { repo, base },
            _ => return Err(invalid("place", "give a directory or a repository")),
        };
        let prompt = parts(prompt, attachments)?;
        let session = new_session_id();
        self.ask(
            host,
            Ask::Create(NewSession {
                session,
                agent,
                place,
                mode,
                prompt,
                // Its session's own: new with it, the same if it is asked
                // again.
                prompt_id: PromptId(session.0),
                // The phone measures its terminal view only once shown.
                shell: None,
            }),
        )
    }

    /// Prompts a live session: a turn, or queued behind the running one.
    /// `prompt` is the prompt's ID (32 hex digits, made by
    /// [`new_prompt_id`]): sent again with the same one, a prompt the host
    /// took already is not taken twice.
    ///
    /// # Errors
    /// An unknown host or session, or a malformed ID.
    pub fn prompt(
        &self,
        host: &str,
        session: &str,
        prompt: &str,
        text: String,
        mentions: Vec<MentionArg>,
        attachments: Vec<Attachment>,
    ) -> Result<u64, CoreError> {
        let content = drafted(text, mentions, attachments)?;
        let id = unhex(prompt)
            .map(PromptId)
            .ok_or_else(|| invalid("prompt", prompt))?;
        self.command(host, session, SessionCommand::Prompt { id, content })
    }

    /// Adds to the running turn `turn`.
    ///
    /// # Errors
    /// An unknown host or session.
    pub fn steer(
        &self,
        host: &str,
        session: &str,
        turn: u32,
        text: String,
        mentions: Vec<MentionArg>,
        attachments: Vec<Attachment>,
    ) -> Result<u64, CoreError> {
        let content = drafted(text, mentions, attachments)?;
        self.command(
            host,
            session,
            SessionCommand::Steer {
                turn: TurnId(turn),
                content,
            },
        )
    }

    /// Cancels the running turn `turn`.
    ///
    /// # Errors
    /// An unknown host or session.
    pub fn cancel(&self, host: &str, session: &str, turn: u32) -> Result<u64, CoreError> {
        self.command(host, session, SessionCommand::Cancel { turn: TurnId(turn) })
    }

    /// Cancels whatever runs and drops the queue.
    ///
    /// # Errors
    /// An unknown host or session.
    pub fn abort(&self, host: &str, session: &str) -> Result<u64, CoreError> {
        self.command(host, session, SessionCommand::Abort)
    }

    /// Sets a choice of the agent's configuration.
    ///
    /// # Errors
    /// An unknown host or session.
    pub fn set_choice(
        &self,
        host: &str,
        session: &str,
        option: String,
        value: String,
    ) -> Result<u64, CoreError> {
        self.command(
            host,
            session,
            SessionCommand::SetConfig {
                id: option,
                value: ConfigValue::Choice(value),
            },
        )
    }

    /// Sets a switch of the agent's configuration.
    ///
    /// # Errors
    /// An unknown host or session.
    pub fn set_switch(
        &self,
        host: &str,
        session: &str,
        option: String,
        value: bool,
    ) -> Result<u64, CoreError> {
        self.command(
            host,
            session,
            SessionCommand::SetConfig {
                id: option,
                value: ConfigValue::Boolean(value),
            },
        )
    }

    /// Ends the session's agent; the session stays, to resume or delete.
    ///
    /// # Errors
    /// An unknown host or session.
    pub fn shut_down(&self, host: &str, session: &str) -> Result<u64, CoreError> {
        self.command(host, session, SessionCommand::Shutdown)
    }

    /// # Errors
    /// An unknown host or session.
    pub fn resume(&self, host: &str, session: &str) -> Result<u64, CoreError> {
        let session = self::session(session)?;
        self.ask(host, Ask::Resume { session })
    }

    /// Deletes a session that is not running, for good.
    ///
    /// # Errors
    /// An unknown host or session.
    pub fn delete(
        &self,
        host: &str,
        session: &str,
        stop_shells: Vec<String>,
    ) -> Result<u64, CoreError> {
        let session = self::session(session)?;
        self.ask(
            host,
            Ask::Delete {
                session,
                stop_shells,
            },
        )
    }

    /// Asks `host` to see to the shells of `session`, deleted from here
    /// and given up on, again: [`Answer::Deleted`] as the try ends.
    ///
    /// # Errors
    /// An unknown host or session.
    pub fn retry_shell_cleanup(&self, host: &str, session: &str) -> Result<u64, CoreError> {
        let session = self::session(session)?;
        self.ask(host, Ask::RetryShellCleanup { session })
    }

    /// Asks `host` for the session's companion shell: [`Answer::Shell`].
    ///
    /// # Errors
    /// An unknown host or session.
    pub fn open_shell(&self, host: &str, session: &str) -> Result<u64, CoreError> {
        let session = self::session(session)?;
        self.ask(host, Ask::OpenShell { session })
    }

    /// Asks `host` for its desktop, its main screen as it is:
    /// [`Answer::Screen`] once its streamer is ready.
    ///
    /// # Errors
    /// An unknown host.
    pub fn screen_start(&self, host: &str) -> Result<u64, CoreError> {
        self.ask(host, Ask::ScreenStart)
    }

    /// Has `host` enter `pin` for this phone's pairing with its streamer,
    /// under the `hold` its start gave.
    ///
    /// # Errors
    /// An unknown host.
    pub fn screen_pair(
        &self,
        host: &str,
        hold: u64,
        pin: String,
        attempt: u64,
    ) -> Result<u64, CoreError> {
        self.ask(host, Ask::ScreenPair { hold, pin, attempt })
    }

    /// Done with `host`'s desktop held by `hold`: a later start's stream
    /// goes on.
    ///
    /// # Errors
    /// An unknown host.
    pub fn screen_stop(&self, host: &str, hold: u64) -> Result<u64, CoreError> {
        self.ask(host, Ask::ScreenStop { hold })
    }

    /// Searches `host`'s sessions' text.
    ///
    /// # Errors
    /// An unknown host.
    pub fn search(&self, host: &str, query: String, limit: u32) -> Result<u64, CoreError> {
        self.ask(host, Ask::Search { query, limit })
    }

    /// Lists the sessions `agent` keeps itself on `host` (`only`: those of
    /// one directory), each with the session it already is there.
    ///
    /// # Errors
    /// An unknown host.
    pub fn importable(
        &self,
        host: &str,
        agent: String,
        only: Option<String>,
    ) -> Result<u64, CoreError> {
        self.ask(host, Ask::Importable { agent, only })
    }

    /// Makes a session of `host`'s of one `agent` keeps, with its history
    /// (`only`: the directory its listing was narrowed to); answered with
    /// the session, once it is live.
    ///
    /// # Errors
    /// An unknown host.
    pub fn import(
        &self,
        host: &str,
        agent: String,
        agent_session: String,
        only: Option<String>,
    ) -> Result<u64, CoreError> {
        self.ask(
            host,
            Ask::Import {
                agent,
                agent_session,
                only,
            },
        )
    }

    /// Decides an approval: `option` is one of its options' IDs, `None`
    /// cancels it.
    ///
    /// # Errors
    /// An unknown host, session or request.
    pub fn resolve(
        &self,
        host: &str,
        session: &str,
        request_id: &str,
        fence_epoch: u32,
        option: Option<String>,
    ) -> Result<u64, CoreError> {
        let ask = Ask::Resolve {
            session: self::session(session)?,
            request_id: unhex(request_id)
                .map(RequestId)
                .ok_or_else(|| invalid("request", request_id))?,
            fence_epoch: FenceEpoch(fence_epoch),
            decision: option.map_or(Decision::Cancelled, Decision::Selected),
        };
        self.ask(host, ask)
    }

    /// Shows a session: [`CoreListener::on_session`] until closed.
    ///
    /// # Errors
    /// An unknown host or session.
    pub fn open_session(&self, host: &str, session: &str) -> Result<(), CoreError> {
        self.engine.open(device(host)?, self::session(session)?);
        Ok(())
    }

    /// # Errors
    /// An unknown host or session.
    pub fn close_session(&self, host: &str, session: &str) -> Result<(), CoreError> {
        let (host, session) = (device(host)?, self::session(session)?);
        self.engine.close(host, session);
        self.teller.forget(host, session);
        Ok(())
    }

    /// Stores an attachment on `host`.
    ///
    /// # Errors
    /// An unknown host.
    pub fn upload(&self, host: &str, mime: String, bytes: Vec<u8>) -> Result<u64, CoreError> {
        let host = device(host)?;
        let ticket = self.ticket();
        self.engine.upload(host, ticket, mime, bytes);
        Ok(ticket)
    }

    /// Pulls a blob a view names, with its size; it comes through
    /// [`CoreListener::on_blob`] with the ticket returned.
    ///
    /// # Errors
    /// An unknown host or a malformed blob ID.
    pub fn fetch_blob(&self, host: &str, blob: &str, size: u64) -> Result<u64, CoreError> {
        let host = device(host)?;
        let hash = unhex(blob)
            .map(BlobHash)
            .ok_or_else(|| invalid("blob", blob))?;
        let ticket = self.ticket();
        self.engine.fetch(host, ticket, hash, size);
        Ok(ticket)
    }

    /// Lists what `session` changed in its workspace since its base, a page
    /// at a time: the first page with `at` none and `after` 0, the next
    /// with the `at` it gave and the files already had.
    ///
    /// # Errors
    /// An unknown host or session.
    pub fn changes(
        &self,
        host: &str,
        session: &str,
        at: Option<String>,
        after: u32,
    ) -> Result<u64, CoreError> {
        let session = self::session(session)?;
        let more_of = at.map(|at| ChangesFrom { at, after });
        self.ask(host, Ask::Changes { session, more_of })
    }

    /// Lands what stopped `session`'s worktree holds, which must still be
    /// the state `at` its changes were listed at: committed with `message`
    /// on its own branch and, with `integrate`, brought into the branch it
    /// came from. Answered with [`Answer::Landed`].
    ///
    /// # Errors
    /// An unknown host or session.
    pub fn land(
        &self,
        host: &str,
        session: &str,
        at: String,
        message: String,
        integrate: bool,
    ) -> Result<u64, CoreError> {
        let session = self::session(session)?;
        self.ask(
            host,
            Ask::Land {
                session,
                at,
                message,
                integrate,
            },
        )
    }

    /// What throwing stopped `session`'s worktree away would lose
    /// ([`Answer::AtRisk`]) with `accept` none; with the token that gave,
    /// throws it away and closes the session while it still holds just
    /// that ([`Answer::Discarded`]).
    ///
    /// # Errors
    /// An unknown host or session.
    pub fn discard(
        &self,
        host: &str,
        session: &str,
        accept: Option<String>,
    ) -> Result<u64, CoreError> {
        let session = self::session(session)?;
        self.ask(host, Ask::Discard { session, accept })
    }

    /// Gives `prompt` to several of the host's agents at once, each in a
    /// new worktree of `repo` from `base`. `run` is the client's own ID
    /// for it, 32 hex digits: asking again with it is safe. Answered with
    /// [`Answer::Run`] once the host keeps the run.
    ///
    /// # Errors
    /// An unknown host, a run ID that is not one, or an attachment.
    #[expect(
        clippy::too_many_arguments,
        reason = "a UniFFI call takes no records it needn't"
    )]
    pub fn create_run(
        &self,
        host: &str,
        run: &str,
        agents: Vec<RunAgentArg>,
        repo: String,
        base: Option<String>,
        prompt: String,
        attachments: Vec<Attachment>,
    ) -> Result<u64, CoreError> {
        let new = NewRun {
            run: run_id(run)?,
            agents: agents
                .into_iter()
                .map(|a| RunAgent {
                    agent: a.agent,
                    count: a.count,
                    mode: a.mode,
                })
                .collect(),
            repo,
            base,
            prompt: parts(prompt, attachments)?,
        };
        self.ask(host, Ask::CreateRun(new))
    }

    /// No more of the run's members start ([`Answer::Run`]).
    ///
    /// # Errors
    /// An unknown host or run.
    pub fn cancel_run(&self, host: &str, run: &str) -> Result<u64, CoreError> {
        let run = run_id(run)?;
        self.ask(host, Ask::CancelRun { run })
    }

    /// Forgets a run none of whose members has a session ([`Answer::Done`]).
    ///
    /// # Errors
    /// An unknown host or run.
    pub fn forget_run(&self, host: &str, run: &str) -> Result<u64, CoreError> {
        let run = run_id(run)?;
        self.ask(host, Ask::ForgetRun { run })
    }

    /// The session's files that best match `query`, at most `limit`
    /// ([`Answer::Files`]): what a picker shows as the user types.
    ///
    /// # Errors
    /// An unknown host or session.
    pub fn find_files(
        &self,
        host: &str,
        session: &str,
        query: String,
        limit: u16,
    ) -> Result<u64, CoreError> {
        let session = self::session(session)?;
        self.ask(
            host,
            Ask::Files {
                session,
                query,
                limit,
            },
        )
    }

    /// The run's members compared as they are now ([`Answer::RunSummary`]).
    ///
    /// # Errors
    /// An unknown host or run.
    pub fn run_summary(&self, host: &str, run: &str) -> Result<u64, CoreError> {
        let run = run_id(run)?;
        self.ask(host, Ask::RunSummary { run })
    }

    /// Pulls one file's patch from a listing of `session`'s changes at
    /// `at`; it comes through [`CoreListener::on_patch`] with the ticket
    /// returned, and [`CollieCore::cancel_fetch`] stops it.
    ///
    /// # Errors
    /// An unknown host or session.
    pub fn fetch_patch(
        &self,
        host: &str,
        session: &str,
        at: String,
        path: String,
        from: Option<String>,
    ) -> Result<u64, CoreError> {
        let host = device(host)?;
        let session = self::session(session)?;
        let ticket = self.ticket();
        let of = PatchOf {
            session,
            at,
            path,
            from,
        };
        self.engine.fetch_patch(host, ticket, of);
        Ok(ticket)
    }

    /// Reads a file of `host` for a viewer: all of an image, a window of a
    /// text's lines (holding line `around`, when given), or what a binary
    /// is. It comes through [`CoreListener::on_file`] with the ticket
    /// returned; [`CollieCore::cancel_fetch`] stops it.
    ///
    /// # Errors
    /// An unknown host, or a malformed session.
    pub fn read_file(
        &self,
        host: &str,
        source: FileSourceArg,
        around: Option<u32>,
    ) -> Result<u64, CoreError> {
        let host = device(host)?;
        let source = match source {
            FileSourceArg::Workspace {
                session,
                root,
                path,
            } => FileSource::Workspace {
                session: self::session(&session)?,
                root,
                path,
            },
            FileSourceArg::Absolute { path } => FileSource::Absolute { path },
            FileSourceArg::Revision { session, at, path } => FileSource::Revision {
                session: self::session(&session)?,
                at,
                path,
            },
        };
        let ticket = self.ticket();
        self.engine.read_file(host, ticket, source, around);
        Ok(ticket)
    }

    /// Reads image `key` (as [`TerminalView::image_at`] names it) of
    /// terminal `term` of `host`, as the host has it, for the image
    /// viewer: a PNG through [`CoreListener::on_file`] with the ticket
    /// returned; [`CollieCore::cancel_fetch`] stops it.
    ///
    /// # Errors
    /// An unknown host, or a malformed key.
    pub fn read_term_image(&self, host: &str, term: u32, key: &str) -> Result<u64, CoreError> {
        let host = device(host)?;
        let key = unhex(key)
            .map(ImageKey)
            .ok_or_else(|| invalid("image", key))?;
        let ticket = self.ticket();
        self.engine.read_image(host, TermId(term), key, ticket);
        Ok(ticket)
    }

    /// No one waits for the blob [`CollieCore::fetch_blob`], the patch
    /// [`CollieCore::fetch_patch`], the file [`CollieCore::read_file`] or
    /// the image [`CollieCore::read_term_image`] returned `ticket` for any
    /// more: the host stops sending it, and nothing is called for it.
    pub fn cancel_fetch(&self, ticket: u64) {
        self.engine.cancel_fetch(ticket);
    }

    /// Follows `host`'s terminal list.
    ///
    /// # Errors
    /// An unknown host.
    pub fn list_terminals(&self, host: &str) -> Result<(), CoreError> {
        self.engine.list_terms(device(host)?);
        Ok(())
    }

    /// No longer follows `host`'s terminal list, for one that did: it is
    /// followed while any still does.
    ///
    /// # Errors
    /// An unknown host.
    pub fn unlist_terminals(&self, host: &str) -> Result<(), CoreError> {
        self.engine.unlist_terms(device(host)?);
        Ok(())
    }

    /// Starts a terminal on `host`.
    ///
    /// # Errors
    /// An unknown host.
    pub fn run_terminal(
        &self,
        host: &str,
        cwd: String,
        argv: Vec<String>,
        cols: u16,
        rows: u16,
    ) -> Result<u64, CoreError> {
        let host = device(host)?;
        let ticket = self.ticket();
        self.engine.run_term(
            host,
            ticket,
            RunTerm {
                cwd,
                argv,
                cols,
                rows,
            },
        );
        Ok(ticket)
    }

    /// Ends a terminal's program: [`Listener::on_term_killed`] with the
    /// ticket returned says how it went.
    ///
    /// # Errors
    /// An unknown host.
    pub fn kill_terminal(&self, host: &str, term: u32) -> Result<u64, CoreError> {
        let host = device(host)?;
        let ticket = self.ticket();
        self.engine.kill(host, ticket, TermId(term));
        Ok(ticket)
    }

    /// Opens `term` on `host` for drawing: it is attached, and every
    /// screen goes to the view's renderer. `locales` (BCP 47, comma
    /// separated) pick the system fonts for text the bundled ones lack.
    ///
    /// # Errors
    /// An unknown host, or the bundled fonts not set or unreadable.
    pub fn open_terminal(
        self: Arc<Self>,
        host: &str,
        term: u32,
        settings: RenderSettings,
        locales: &str,
        listener: Box<dyn TerminalListener>,
    ) -> Result<Arc<TerminalView>, TerminalError> {
        let host = device(host).map_err(|_| TerminalError::UnknownHost)?;
        TerminalView::open(self, (host, TermId(term)), settings, locales, listener)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_from_another_build_are_reported_and_reset() {
        let dir = tempfile::tempdir().unwrap();
        drop(open_hosts(dir.path()).unwrap());
        let conn = rusqlite::Connection::open(dir.path().join(HOSTS_DB)).unwrap();
        conn.pragma_update(None, "user_version", 99).unwrap();
        drop(conn);
        assert!(matches!(
            open_hosts(dir.path()),
            Err(CoreError::StaleHosts { found, .. }) if found == "layout 99"
        ));
        reset_hosts(dir.path().to_string_lossy().into_owned()).unwrap();
        open_hosts(dir.path()).unwrap();
    }
}

/// A new session's ID, named by this client: a v7 ID of its clock.
fn new_session_id() -> SessionId {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    let mut random = [0; 10];
    getrandom::fill(&mut random).expect("the OS provides randomness");
    SessionId::from_v7(ms, random)
}

/// A new prompt's ID, for [`CollieCore::prompt`]: kept with a prompt not
/// known to be taken, so sending it again is not a second prompt.
///
/// # Panics
/// The OS has no randomness.
#[uniffi::export]
#[must_use]
pub fn new_prompt_id() -> String {
    let mut id = [0; 16];
    getrandom::fill(&mut id).expect("the OS provides randomness");
    hex(&id)
}
