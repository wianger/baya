//! Port traits between the pure core and its adapters (design §P2).
//!
//! Async methods return `impl Future + Send`, so adapters are chosen
//! statically by the process crates; every port has an in-memory
//! implementation in `testkit`. Ports exchange core-schema types or raw
//! frames. Nothing here knows about SQLite, the network, herdr or ghostty.

pub mod labels;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::time::Duration;

use core_schema::collab::{SessionRef, SpawnBudget, Workspace};
use core_schema::event::{BlobRef, EventKey, Persisted};
use core_schema::ids::{
    BlobHash, DeviceId, FenceEpoch, ImageKey, MessageId, PromptId, Seq, SessionId, TermId, TurnId,
    UnixMillis,
};
use core_schema::run::RunMember;
use core_schema::term::{RowId, RowsRefused, TermFrame, TermRows, TermSnapshot};

/// Failure of an adapter, reduced to what callers act on.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PortError {
    #[error("closed by the peer or the adapter")]
    Closed,
    #[error("timed out")]
    Timeout,
    #[error("not found")]
    NotFound,
    #[error("refused: {0}")]
    Refused(String),
    #[error("stored or received data is corrupt: {0}")]
    Corrupt(String),
    #[error("I/O failure: {0}")]
    Io(String),
    /// What would serve it is not on this computer: nothing it would hold
    /// exists, unlike a failure of one that is.
    #[error("not installed: {0}")]
    Absent(String),
}

pub type PortResult<T> = Result<T, PortError>;

// ---------------------------------------------------------------- time and entropy

/// Wall clock, monotonic clock and timers. Injected so tests control time.
pub trait Clock: Send + Sync {
    fn now(&self) -> UnixMillis;
    /// Time since an arbitrary fixed origin; never goes backwards.
    fn monotonic(&self) -> Duration;
    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send;
}

/// Cryptographically secure randomness.
pub trait Rng: Send + Sync {
    fn fill(&self, buf: &mut [u8]);
}

// ---------------------------------------------------------------- framed streams

/// One reliable, ordered, bidirectional stream of frames.
pub trait Duplex: Send {
    /// Sends one frame of at most
    /// [`MAX_FRAME_LEN`](core_schema::codec::MAX_FRAME_LEN) bytes; a larger
    /// one is [`PortError::Refused`] and nothing is sent.
    fn send(&mut self, frame: Vec<u8>) -> impl Future<Output = PortResult<()>> + Send;
    /// `None` once the peer finished its side.
    fn recv(&mut self) -> impl Future<Output = PortResult<Option<Vec<u8>>>> + Send;
    /// Finishes the sending side; `recv` keeps working.
    fn finish(&mut self) -> impl Future<Output = PortResult<()>> + Send;
}

/// The sending half of a split [`Duplex`].
pub trait FrameSink: Send {
    /// As [`Duplex::send`].
    fn send(&mut self, frame: Vec<u8>) -> impl Future<Output = PortResult<()>> + Send;
    /// As [`Duplex::finish`].
    fn finish(&mut self) -> impl Future<Output = PortResult<()>> + Send;
}

/// The receiving half of a split [`Duplex`].
pub trait FrameSource: Send {
    /// As [`Duplex::recv`].
    fn recv(&mut self) -> impl Future<Output = PortResult<Option<Vec<u8>>>> + Send;
}

/// A [`Duplex`] whose halves can be driven by different tasks. `recv` is not
/// cancel-safe (a frame read halfway is lost), so a task that must send while
/// it waits for the next frame splits the stream instead of racing the two.
pub trait SplitDuplex: Duplex + Sized {
    type Sink: FrameSink + 'static;
    type Source: FrameSource + 'static;
    fn split(self) -> (Self::Sink, Self::Source);
}

// ---------------------------------------------------------------- transport

pub use core_schema::control::PathKind;
pub use core_schema::net::{Channel, CloseReason};

/// The network path currently carrying a link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathInfo {
    /// `None` where the network does not say: a client learns it from the
    /// host over [`Channel::Control`].
    pub kind: Option<PathKind>,
    /// The last heartbeat's round trip; `None` before the first one.
    pub rtt: Option<Duration>,
}

/// How a link ended. A link ends exactly once, all four streams together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkEnd {
    /// This side closed it.
    Closed(CloseReason),
    /// The peer closed it.
    ClosedByPeer(CloseReason),
    /// A stream failed, or the heartbeat went unanswered.
    Lost,
}

/// A link to one peer device: exactly one stream per [`Channel`], set up
/// together and torn down together.
pub trait Transport: Send + Sync {
    type Stream: SplitDuplex;

    /// The device on the other side, as the network vouched for it.
    fn remote(&self) -> DeviceId;
    /// Hands out the stream of `channel`; each one once.
    ///
    /// # Errors
    /// [`PortError::Refused`] when it was taken already.
    fn take(&self, channel: Channel) -> PortResult<Self::Stream>;
    fn path(&self) -> PathInfo;
    /// Ends the link: every stream, at once, the peer told `reason`.
    /// Does nothing once the link ended.
    fn close(&self, reason: CloseReason);
    /// How often both sides check that the link is alive from now on;
    /// `None` for each its own heartbeat. A side never checks more often
    /// than its own heartbeat, nor less often than its implementation's
    /// longest. Slower checks let a sleeping device sleep, and notice a
    /// lost link later.
    fn pace(&self, every: Option<Duration>);
    /// Resolves when the link ended, however it did.
    fn ended(&self) -> impl Future<Output = LinkEnd> + Send;
}

// ---------------------------------------------------------------- storage

/// What a session was started as. Written once when its log is created, so
/// the log alone is enough to rebuild the host's index, the collaboration
/// tree's lineage included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionOrigin {
    pub session: SessionId,
    pub agent: String,
    pub workspace: Workspace,
    /// The session that spawned it, possibly on another host.
    pub parent: Option<SessionRef>,
    /// `None` for a root session, whose own budget is
    /// [`SpawnBudget::ROOT_DEPTH`] below itself.
    pub budget: Option<SpawnBudget>,
    /// The parallel run it is a member of.
    pub run: Option<RunMember>,
    pub created_at: UnixMillis,
}

/// Per-session bookkeeping persisted next to the events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionMeta {
    pub fence_epoch: FenceEpoch,
    /// The ACP protocol version negotiated with the agent; 0 before the
    /// first connection.
    pub acp_version: u16,
    /// The agent's own ID for the session, to resume it after a restart.
    pub agent_session: Option<String>,
    /// Every stored `updated_seq` is below it.
    pub next_seq: Seq,
    pub turn: TurnId,
    pub updated_at: UnixMillis,
}

/// One session's event log. Exactly one writer: the session's acp-worker.
pub trait EventStore: Send + Sync {
    fn origin(&self) -> &SessionOrigin;
    /// Atomically upserts `events` by
    /// [`Event::key`](core_schema::event::Event::key) and stores `meta`, or
    /// changes nothing. Refused unless `0 < created_seq <= updated_seq` for
    /// every event, every `updated_seq` is unused in the
    /// log, above the stored version of its entity and below
    /// `meta.next_seq`; a stored `created_seq` never changes; no counter in
    /// `meta` goes backwards.
    fn write(
        &self,
        events: Vec<Persisted>,
        meta: SessionMeta,
    ) -> impl Future<Output = PortResult<()>> + Send;
    /// Events with `updated_seq > after`, ascending: at most `limit`, and
    /// past the first no more than `bytes` of them as stored, so one larger
    /// than that still comes, alone. What it leaves is not read.
    fn read_since(
        &self,
        after: Seq,
        limit: u32,
        bytes: usize,
    ) -> impl Future<Output = PortResult<LogPage>> + Send;
    fn meta(&self) -> impl Future<Output = PortResult<Option<SessionMeta>>> + Send;
    fn max_updated_seq(&self) -> impl Future<Output = PortResult<Option<Seq>>> + Send;
    /// The entity stored under `key`, if any: what a check or a read
    /// looks up (a turn's end, a prompt, a state field) without the rest
    /// of the log.
    fn entity(&self, key: EventKey) -> impl Future<Output = PortResult<Option<Persisted>>> + Send;
    /// The last `limit` events by `updated_seq`, newest first.
    fn latest(&self, limit: u32) -> impl Future<Output = PortResult<Vec<Persisted>>> + Send;
    /// The events that first appeared in `from..=to`, by `created_seq`:
    /// what one turn brought, say.
    fn created_in(
        &self,
        from: Seq,
        to: Seq,
    ) -> impl Future<Output = PortResult<Vec<Persisted>>> + Send;
}

/// A run of a log's events, ascending, and whether more follow it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogPage {
    pub events: Vec<Persisted>,
    pub more: bool,
}

/// What the index knows about a session, rebuilt from its log on drift.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionEntry {
    pub id: SessionId,
    /// The agent's title and its user's; what shows is
    /// [`Titles::shown`](core_schema::event::Titles::shown).
    pub titles: core_schema::event::Titles,
    pub agent: String,
    pub workspace: Workspace,
    pub parent: Option<SessionRef>,
    pub budget: Option<SpawnBudget>,
    pub run: Option<RunMember>,
    /// The agent's own ID for the session, once it has one
    /// ([`SessionMeta::agent_session`]): one Collie session per agent
    /// session.
    pub agent_session: Option<String>,
    pub max_updated_seq: Seq,
    pub updated_at: UnixMillis,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub session: SessionId,
    pub message: MessageId,
    pub snippet: String,
}

/// The host's derived, rebuildable index. Only collied writes it.
pub trait IndexStore: Send + Sync {
    fn upsert_session(&self, entry: SessionEntry) -> impl Future<Output = PortResult<()>> + Send;
    fn remove_session(&self, id: SessionId) -> impl Future<Output = PortResult<()>> + Send;
    fn sessions(&self) -> impl Future<Output = PortResult<Vec<SessionEntry>>> + Send;
    fn session(
        &self,
        id: SessionId,
    ) -> impl Future<Output = PortResult<Option<SessionEntry>>> + Send;
    /// Replaces the indexed text of `messages` (final text after a turn).
    fn index_text(
        &self,
        session: SessionId,
        messages: Vec<(MessageId, String)>,
    ) -> impl Future<Output = PortResult<()>> + Send;
    fn search(
        &self,
        query: &str,
        limit: u32,
    ) -> impl Future<Output = PortResult<Vec<SearchHit>>> + Send;
    /// Every recorded coordination claim: resource and holder.
    fn claims(&self) -> impl Future<Output = PortResult<Vec<(String, SessionId)>>> + Send;
    /// What each caller's last prompt reached in each target.
    fn deliveries(
        &self,
    ) -> impl Future<Output = PortResult<Vec<(SessionRef, SessionId, Reached)>>> + Send;
    /// Records what `caller`'s prompt reached in `target`, in place of
    /// what an earlier one did. Removed with either session.
    fn record_delivery(
        &self,
        caller: SessionRef,
        target: SessionId,
        reached: Reached,
    ) -> impl Future<Output = PortResult<()>> + Send;
    /// Records changes of who holds what, in order and all or none: a
    /// resource with a holder is held by it (replacing any other), one
    /// with none is free.
    fn apply_claims(
        &self,
        changes: Vec<(String, Option<SessionId>)>,
    ) -> impl Future<Output = PortResult<()>> + Send;
    /// Replaces everything recorded for `session` with `resources`.
    fn replace_claims(
        &self,
        session: SessionId,
        resources: Vec<String>,
    ) -> impl Future<Output = PortResult<()>> + Send;
}

/// What a prompt sent to a session reached there: the turn it started or
/// was steered into, or, queued, the prompt itself (the turn it will run
/// in is not known until it starts).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reached {
    Turn(TurnId),
    Prompt(PromptId),
}

/// Content-addressed blobs.
pub trait BlobStore: Send + Sync {
    /// Stores `bytes` and returns its reference; storing the same bytes twice
    /// is a no-op.
    fn put(&self, bytes: Vec<u8>, mime: String)
    -> impl Future<Output = PortResult<BlobRef>> + Send;
    /// Reads a blob, failing with [`PortError::Corrupt`] when it would exceed
    /// `size` bytes or does not hash to `hash`.
    fn get(&self, hash: BlobHash, size: u64) -> impl Future<Output = PortResult<Vec<u8>>> + Send;
    /// Refreshes the age of blob `hash` as storing it again would, if it
    /// is there: whether it is. A blob kept so is safe from a sweep for its
    /// grace, the time to persist a reference to it.
    fn keep(&self, hash: BlobHash) -> impl Future<Output = PortResult<bool>> + Send;
    /// Deletes every blob that is not in `marked` and was last stored more
    /// than `grace` ago, and returns how many it deleted. A `put` racing the
    /// sweep is never lost: storing refreshes a blob's age, and `grace`
    /// covers the time between storing a blob and persisting its reference.
    fn sweep(
        &self,
        marked: BTreeSet<BlobHash>,
        grace: Duration,
    ) -> impl Future<Output = PortResult<u32>> + Send;
}

// ---------------------------------------------------------------- terminals

/// How a terminal's program ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermExit {
    /// `None` when a signal ended it.
    pub code: Option<i32>,
    pub signal: Option<i32>,
    /// The runtime's word for why: `exited`, `killed`, `holder_lost` …
    pub reason: String,
}

impl TermExit {
    /// How it ended, as the clients say it: `exited (1)`, `killed (signal 9)`.
    #[must_use]
    pub fn describe(&self) -> String {
        match (self.code, self.signal) {
            (Some(code), _) => format!("{} ({code})", self.reason),
            (None, Some(signal)) => format!("{} (signal {signal})", self.reason),
            (None, None) => self.reason.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermState {
    Live,
    Finished(TermExit),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermInfo {
    pub id: TermId,
    /// When the runtime made it: with its number, which terminal it is.
    /// A number names one terminal for as long as the runtime runs; a
    /// runtime started again may give it to another, made later.
    pub created_ms: u64,
    /// Unique among live terminals when set.
    pub name: Option<String>,
    pub argv: Vec<String>,
    pub cwd: String,
    /// Set by the program (OSC 0/2).
    pub title: String,
    /// Free-form, never interpreted by the runtime.
    pub labels: BTreeMap<String, String>,
    pub cols: u16,
    pub rows: u16,
    /// The program's own word for what it is doing (`working`, `idle` …),
    /// if it reports one.
    pub status: Option<String>,
    pub state: TermState,
    /// The process the terminal started, while it runs.
    pub pid: Option<u32>,
    /// What runs in it right now (a shell's program, or the shell), while
    /// it runs and the runtime can tell.
    pub foreground: Option<Foreground>,
}

/// The program in a terminal's foreground.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Foreground {
    /// The leader of the foreground process group.
    pub pid: u32,
    /// Its name as the OS has it (`node`, `vim`, `bash`).
    pub name: String,
    pub argv: Vec<String>,
    /// Its working directory now; empty when it cannot be read.
    pub cwd: String,
}

/// What a terminal runtime's terminals are like, for an engine to read
/// their output as they do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TermProfile {
    /// The cell size programs are told (CSI 16t), which they size their
    /// images by.
    pub cell_px: core_schema::term::CellPx,
    /// Whether a grapheme cluster is one character (mode 2027) when a
    /// terminal starts and after a full reset.
    pub grapheme_clusters: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunSpec {
    /// Program and arguments; empty runs the host's shell.
    pub argv: Vec<String>,
    pub cwd: String,
    /// Added to the runtime's environment.
    pub env: BTreeMap<String, String>,
    pub labels: BTreeMap<String, String>,
    pub cols: u16,
    pub rows: u16,
}

/// Why [`TerminalRuntime::wait`] returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermWait {
    Exited(TermExit),
    /// The program reported a status other than `working`.
    Status(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachEvent {
    /// Program output, for a [`VtEngine`].
    Output(Vec<u8>),
    /// Output that draws the whole screen again (the runtime repaints after
    /// a resize, or after a viewer fell behind and output was dropped):
    /// what it replaces is not history. The first one may bring history
    /// with it, which is.
    Repaint(Vec<u8>),
    /// The terminal has this size now; the output that follows paints the
    /// screen at it.
    Resized { cols: u16, rows: u16 },
    /// The last event: every output before it was given.
    Ended(AttachEnd),
}

/// Why an attachment ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachEnd {
    /// The terminal's process ended, for good.
    Exited(TermExit),
    /// It can no longer be watched this way, though the terminal may run
    /// on (the way to the runtime went, or the runtime stopped keeping it
    /// to start it again): a new attachment may find it.
    Lost(String),
}

/// One viewer of a live terminal. Dropping it detaches.
pub trait TermAttachment: Send {
    /// When the terminal watched was made ([`TermInfo::created_ms`]).
    fn created_ms(&self) -> u64;
    /// The first event is [`AttachEvent::Resized`] with the current size;
    /// the last [`AttachEvent::Ended`], after which there is `None`.
    fn next(&mut self) -> impl Future<Output = PortResult<Option<AttachEvent>>> + Send;
    /// Types into the program. Never changes the terminal's size.
    fn input(&mut self, bytes: Vec<u8>) -> impl Future<Output = PortResult<()>> + Send;
    /// Gives the terminal this size; it arrives as [`AttachEvent::Resized`].
    fn resize(&mut self, cols: u16, rows: u16) -> impl Future<Output = PortResult<()>> + Send;
    /// Waits, for at most `within`, until everything typed so far has left
    /// this process for the runtime: dropped after, the attachment loses
    /// none of it. [`PortError::Timeout`] past `within`.
    fn flush(&mut self, within: Duration) -> impl Future<Output = PortResult<()>> + Send;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermEvent {
    /// Every terminal, replacing what was known: first, and again whenever
    /// the subscriber fell behind.
    Reset(Vec<TermInfo>),
    /// A terminal appeared or changed.
    Upsert(Box<TermInfo>),
    Removed(TermId),
}

pub trait TermEvents: Send {
    /// `None` once the runtime went away.
    fn next(&mut self) -> impl Future<Output = PortResult<Option<TermEvent>>> + Send;
}

/// Interactive terminals (shells, dev servers) hosted by herdr. Terminals
/// outlive this process and every viewer.
pub trait TerminalRuntime: Send + Sync {
    type Attachment: TermAttachment;
    type Events: TermEvents;

    /// What its terminals are like.
    fn profile(&self) -> TermProfile;
    /// Every terminal, live and finished.
    fn list(&self) -> impl Future<Output = PortResult<Vec<TermInfo>>> + Send;
    fn run(&self, spec: RunSpec) -> impl Future<Output = PortResult<TermInfo>> + Send;
    fn get(&self, id: TermId) -> impl Future<Output = PortResult<TermInfo>> + Send;
    /// Watches a terminal. Its first [`AttachEvent::Repaint`] brings up to
    /// `history` lines of what scrolled off before, as output.
    fn attach(
        &self,
        id: TermId,
        history: u32,
    ) -> impl Future<Output = PortResult<Self::Attachment>> + Send;
    fn events(&self) -> impl Future<Output = PortResult<Self::Events>> + Send;
    /// Pastes `text` and presses Enter once the program is ready for it.
    fn send(&self, id: TermId, text: String) -> impl Future<Output = PortResult<()>> + Send;
    /// Presses named keys (`enter`, `ctrl+c`, `up` …), encoded for the
    /// program's current keyboard modes.
    fn keys(&self, id: TermId, keys: Vec<String>) -> impl Future<Output = PortResult<()>> + Send;
    /// The screen and `history` lines above it, as plain text.
    fn read(&self, id: TermId, history: u32) -> impl Future<Output = PortResult<String>> + Send;
    /// Sets labels; an empty value removes one.
    fn label(
        &self,
        id: TermId,
        labels: BTreeMap<String, String>,
    ) -> impl Future<Output = PortResult<()>> + Send;
    /// Waits until the program exits or stops working.
    fn wait(&self, id: TermId) -> impl Future<Output = PortResult<TermWait>> + Send;
    fn kill(&self, id: TermId) -> impl Future<Output = PortResult<()>> + Send;
    /// Forgets a finished terminal.
    fn remove(&self, id: TermId) -> impl Future<Output = PortResult<()>> + Send;
}

/// The host's terminal state machine for one terminal, fed with
/// [`AttachEvent`]s. Synchronous and not `Send`: it lives on one thread.
/// Query replies are the runtime's business (herdr answers them), so an
/// engine never writes back to the program.
///
/// An engine takes in every byte of its terminal for as long as the
/// terminal lives, keeping its history; it builds frames only while
/// [`VtEngine::watch`]ed, so a terminal nobody watches costs parsing only.
pub trait VtEngine {
    /// Program output.
    fn feed(&mut self, bytes: &[u8]);
    /// Output that draws the whole screen again ([`AttachEvent::Repaint`]):
    /// the screen it replaces does not go into history.
    fn repaint(&mut self, bytes: &[u8]);
    /// The next frame is a snapshot, of a new history generation.
    fn resize(&mut self, cols: u16, rows: u16);
    /// Whether frames are wanted. Frame numbers keep counting while not:
    /// the first frame after is a snapshot.
    fn watch(&mut self, watched: bool);
    /// Advances whenever anything a frame carries changes, while watched.
    fn frame_no(&self) -> u64;
    fn snapshot(&mut self) -> TermSnapshot;
    /// What brings a receiver at frame `sent` to the current screen: `None`
    /// when it is current, a diff while every change since `sent` is
    /// known, otherwise a snapshot.
    fn frame_since(&mut self, sent: u64) -> Option<TermFrame>;
    /// History rows from `from`, at most `count` and
    /// [`core_schema::term::MAX_PAGE_ROWS`], stopping once they take about
    /// [`core_schema::term::PAGE_ROW_BYTES`] (at least one row).
    ///
    /// # Errors
    /// The rows were numbered in another generation, are not history, or
    /// the alternate screen is shown.
    fn rows(&mut self, generation: u64, from: RowId, count: u16) -> Result<TermRows, RowsRefused>;
    /// The pixels of the image a draw list names `key`, while the terminal
    /// still has it.
    fn image(&mut self, key: ImageKey) -> Option<TermPixels>;
    /// The images keyed since this was last asked, their pixels as they
    /// were then: a fetch racing the image's removal still finds them.
    fn captured(&mut self) -> Vec<(ImageKey, TermPixels)>;
}

/// How a terminal image's pixels are laid out, 8 bits a channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    Gray,
    GrayAlpha,
    Rgb,
    Rgba,
}

impl PixelFormat {
    #[must_use]
    pub const fn channels(self) -> usize {
        match self {
            Self::Gray => 1,
            Self::GrayAlpha => 2,
            Self::Rgb => 3,
            Self::Rgba => 4,
        }
    }
}

/// A terminal image's pixels, rows top to bottom, shared as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermPixels {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub pixels: std::sync::Arc<[u8]>,
}

// ---------------------------------------------------------------- remote desktop

/// The host's screen, ready to stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Screen {
    /// The streamer's HTTP port: a client pairs and streams through it.
    pub port: u16,
    /// The screen's size in pixels, so the client streams it at its shape.
    pub width: u16,
    pub height: u16,
}

/// A client's pairing with the host's streamer: the PIN it made up, for
/// the pairing it asked the streamer for a moment ago from one of `addrs`,
/// under the random `attempt` it named that pairing by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenPairing {
    pub pin: String,
    pub attempt: u64,
    /// The device pairing, as the network knows it: the streamer keeps
    /// one pairing per device, the last.
    pub device: DeviceId,
    /// Its name on the network, to show.
    pub label: String,
    pub addrs: Vec<String>,
}

/// The host's remote desktop (design §8): the host's own main screen, as
/// it is, served by a streamer the client speaks to directly. One client
/// at a time; calls never overlap, but a pairing the caller gave up on
/// may still finish what it changed on the streamer.
pub trait ScreenBackend: Send + Sync {
    /// Readies the streamer and says how to reach it.
    fn start(&self) -> impl Future<Output = PortResult<Screen>> + Send;
    /// Pairs the client: done once the streamer keeps this pairing and no
    /// other of the device's.
    fn pair(&self, pairing: &ScreenPairing) -> impl Future<Output = PortResult<()>> + Send;
    /// Ends the stream, if there is one.
    fn stop(&self) -> impl Future<Output = PortResult<()>> + Send;
}

// ---------------------------------------------------------------- worker IPC

/// Where a worker listens: a Unix socket path or a Windows pipe name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WorkerEndpoint(pub String);

/// Local, same-user IPC between acp-worker and its clients.
pub trait WorkerIpc: Send + Sync {
    type Stream: SplitDuplex;
    type Listener: WorkerListener<Stream = Self::Stream>;

    fn listen(
        &self,
        endpoint: &WorkerEndpoint,
    ) -> impl Future<Output = PortResult<Self::Listener>> + Send;
    fn connect(
        &self,
        endpoint: &WorkerEndpoint,
    ) -> impl Future<Output = PortResult<Self::Stream>> + Send;
}

pub trait WorkerListener: Send {
    type Stream: SplitDuplex;
    fn accept(&mut self) -> impl Future<Output = PortResult<Self::Stream>> + Send;
}
