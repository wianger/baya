//! Port traits between the pure core and its adapters (design §P2).
//!
//! Async methods return `impl Future + Send`, so adapters are chosen
//! statically by the process crates; every port has an in-memory
//! implementation in `testkit`. Ports exchange core-schema types or raw
//! frames. Nothing here knows about SQLite, iroh, herdr or ghostty.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::time::Duration;

use core_schema::collab::{SessionRef, SpawnBudget, Workspace};
use core_schema::event::{BlobRef, Persisted};
use core_schema::ids::{
    BlobHash, DeviceId, FenceEpoch, MessageId, Seq, SessionId, TermId, TurnId, UnixMillis,
};
use core_schema::term::{TermFrame, TermSnapshot};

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

/// Signs with a key that never leaves hardware (the Admin's Keystore key).
pub trait HardwareSigner: Send + Sync {
    /// Ed25519 public key of the signing key.
    fn public_key(&self) -> [u8; 32];
    fn sign(&self, message: &[u8]) -> impl Future<Output = PortResult<[u8; 64]>> + Send;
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

pub use core_schema::net::{Channel, CloseReason};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathKind {
    Direct,
    Relay,
}

/// The network path currently carrying a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PathInfo {
    pub kind: PathKind,
    pub rtt: Duration,
    /// The peer's address is RFC 1918, IPv6 ULA or link-local.
    pub local_scope: bool,
}

/// An authenticated connection to one peer device.
pub trait Transport: Send + Sync {
    type Stream: SplitDuplex;

    /// The verified device on the other side.
    fn remote(&self) -> DeviceId;
    fn open(&self, channel: Channel) -> impl Future<Output = PortResult<Self::Stream>> + Send;
    /// The next stream the peer opened.
    fn accept(&self) -> impl Future<Output = PortResult<(Channel, Self::Stream)>> + Send;
    /// Sends one unreliable datagram (Ch3); never larger than
    /// [`max_datagram_size`](Self::max_datagram_size).
    ///
    /// # Errors
    /// The datagram is too large, the path carries none, or the connection
    /// is closed.
    fn send_datagram(&self, datagram: Vec<u8>) -> PortResult<()>;
    fn recv_datagram(&self) -> impl Future<Output = PortResult<Vec<u8>>> + Send;
    /// `None` when the path cannot carry datagrams.
    fn max_datagram_size(&self) -> Option<usize>;
    fn path(&self) -> PathInfo;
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
    /// Events with `updated_seq > after`, ascending, at most `limit`.
    fn read_since(
        &self,
        after: Seq,
        limit: u32,
    ) -> impl Future<Output = PortResult<Vec<Persisted>>> + Send;
    fn meta(&self) -> impl Future<Output = PortResult<Option<SessionMeta>>> + Send;
    fn max_updated_seq(&self) -> impl Future<Output = PortResult<Option<Seq>>> + Send;
}

/// What the index knows about a session, rebuilt from its log on drift.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionEntry {
    pub id: SessionId,
    pub title: String,
    pub agent: String,
    pub workspace: Workspace,
    pub parent: Option<SessionRef>,
    pub budget: Option<SpawnBudget>,
    pub max_updated_seq: Seq,
    pub updated_at: UnixMillis,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub session: SessionId,
    pub message: MessageId,
    pub snippet: String,
}

/// The host's derived, rebuildable index. Only cockpitd writes it.
pub trait IndexStore: Send + Sync {
    fn upsert_session(&self, entry: SessionEntry) -> impl Future<Output = PortResult<()>> + Send;
    fn remove_session(&self, id: SessionId) -> impl Future<Output = PortResult<()>> + Send;
    fn sessions(&self) -> impl Future<Output = PortResult<Vec<SessionEntry>>> + Send;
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
    /// Records that `session` holds `resource`, replacing any holder.
    fn grant_claim(
        &self,
        resource: String,
        session: SessionId,
    ) -> impl Future<Output = PortResult<()>> + Send;
    fn release_claim(&self, resource: String) -> impl Future<Output = PortResult<()>> + Send;
    /// Replaces everything recorded for `session` with `resources`.
    fn replace_claims(
        &self,
        session: SessionId,
        resources: Vec<String>,
    ) -> impl Future<Output = PortResult<()>> + Send;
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermState {
    Live,
    Finished(TermExit),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermInfo {
    pub id: TermId,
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
    /// The terminal has this size now; the output that follows paints the
    /// screen at it.
    Resized { cols: u16, rows: u16 },
}

/// One viewer of a live terminal. Dropping it detaches.
pub trait TermAttachment: Send {
    /// The first event is [`AttachEvent::Resized`] with the current size.
    /// `None` once the stream ended: the terminal finished or the runtime
    /// went away.
    fn next(&mut self) -> impl Future<Output = PortResult<Option<AttachEvent>>> + Send;
    /// Types into the program. Never changes the terminal's size.
    fn input(&mut self, bytes: Vec<u8>) -> impl Future<Output = PortResult<()>> + Send;
    /// Gives the terminal this size; it arrives as [`AttachEvent::Resized`].
    fn resize(&mut self, cols: u16, rows: u16) -> impl Future<Output = PortResult<()>> + Send;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermEvent {
    /// Every terminal, replacing what was known: first, and again whenever
    /// the subscriber fell behind.
    Reset(Vec<TermInfo>),
    /// A terminal appeared or changed.
    Upsert(TermInfo),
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

    /// Every terminal, live and finished.
    fn list(&self) -> impl Future<Output = PortResult<Vec<TermInfo>>> + Send;
    fn run(&self, spec: RunSpec) -> impl Future<Output = PortResult<TermInfo>> + Send;
    fn get(&self, id: TermId) -> impl Future<Output = PortResult<TermInfo>> + Send;
    fn attach(&self, id: TermId) -> impl Future<Output = PortResult<Self::Attachment>> + Send;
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
pub trait VtEngine {
    fn feed(&mut self, bytes: &[u8]);
    /// The next frame is a snapshot.
    fn resize(&mut self, cols: u16, rows: u16);
    /// Advances whenever anything a frame carries changes.
    fn frame_no(&self) -> u64;
    fn snapshot(&mut self) -> TermSnapshot;
    /// What brings a receiver at frame `sent` to the current screen: `None`
    /// when it is current, a diff while every change since `sent` is
    /// known, otherwise a snapshot.
    fn frame_since(&mut self, sent: u64) -> Option<TermFrame>;
}

// ---------------------------------------------------------------- push

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushPriority {
    High,
    Normal,
}

/// An end-to-end encrypted push for one registered device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealedPush {
    pub device: DeviceId,
    /// The device's push-service token: where the push goes.
    pub token: String,
    pub priority: PushPriority,
    pub ttl: Duration,
    /// Identifies the device's push key.
    pub kid: [u8; 8],
    /// HPKE ciphertext.
    pub ct: Vec<u8>,
}

/// What became of a push.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushOutcome {
    /// The push service took it.
    Delivered,
    /// The push service no longer knows the token (FCM `UNREGISTERED`):
    /// the registration is dead.
    TokenInvalidated,
}

pub trait PushSink: Send + Sync {
    fn send(&self, push: SealedPush) -> impl Future<Output = PortResult<PushOutcome>> + Send;
}

// ---------------------------------------------------------------- remote desktop

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenRequest {
    pub width: u16,
    pub height: u16,
    pub fps: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenSession {
    pub id: u32,
    /// Ports the streamer listens on: `GameStream` HTTPS, RTSP and UDP.
    pub https_port: u16,
    pub rtsp_port: u16,
    pub udp_ports: Vec<u16>,
}

pub trait ScreenBackend: Send + Sync {
    fn start(
        &self,
        request: ScreenRequest,
    ) -> impl Future<Output = PortResult<ScreenSession>> + Send;
    fn stop(&self, id: u32) -> impl Future<Output = PortResult<()>> + Send;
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
