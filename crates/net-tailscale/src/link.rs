//! A link: the connections of one [`ConnEpoch`], one per channel its
//! [`LinkKind`] has, driven as one (design §4).
//!
//! Each connection has a reader and a writer task; a supervisor owns them
//! all. The supervisor sends the heartbeat on [`Channel::Control`], at the
//! pace either side last asked for (see [`Transport::pace`]), and ends
//! the link exactly once: on [`Transport::close`], on the peer's close
//! marker, on any connection failing or ending without one, or on a ping
//! going unanswered. Ending aborts every task, which drops (and so closes)
//! every socket at once. A closing side puts its close marker on every
//! connection first, so the peer reads the reason on whichever it reads
//! first.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use core_ports::{
    Duplex, FrameSink, FrameSource, LinkEnd, PathInfo, PathKind, PortError, PortResult,
    SplitDuplex, Transport,
};
use core_schema::codec::MAX_FRAME_LEN;
use core_schema::ids::DeviceId;
use core_schema::net::{Channel, CloseReason, ConnEpoch, LinkKind};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::wire::{self, Wire};

/// Frames buffered per direction and channel before `send` waits. Small:
/// a frame can be 8 MiB, and the sockets buffer too.
const QUEUE: usize = 2;
/// How long a closing side waits for its close marker to go out.
const CLOSE_GRACE: Duration = Duration::from_secs(1);
/// The slowest heartbeat a link keeps, whoever asks for a slower one: a
/// peer that died is noticed within this and the ping timeout.
pub(crate) const PACE_MAX: Duration = Duration::from_secs(300);

/// Timings of links. The defaults are the design's; tests shorten them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkConfig {
    /// A ping goes out on [`Channel::Control`] this often.
    pub heartbeat: Duration,
    /// A ping not answered within this ends the link as [`LinkEnd::Lost`].
    pub heartbeat_timeout: Duration,
    /// Every connection of a link must be bound within this.
    pub group_timeout: Duration,
    /// Each TCP connect and Hello must finish within this.
    pub connect_timeout: Duration,
}

impl Default for LinkConfig {
    fn default() -> Self {
        Self {
            heartbeat: Duration::from_secs(15),
            heartbeat_timeout: Duration::from_secs(5),
            group_timeout: Duration::from_secs(5),
            connect_timeout: Duration::from_secs(10),
        }
    }
}

pub(crate) fn index(channel: Channel) -> usize {
    match channel {
        Channel::Control => 0,
        Channel::Live => 1,
        Channel::Terminal => 2,
        Channel::Bulk => 3,
    }
}

enum Out {
    Frame(Vec<u8>),
    Finish,
}

enum In {
    Frame(Vec<u8>),
    Finished,
}

enum Ctl {
    Ping,
    Pong,
    Pace(Option<Duration>),
    Close(CloseReason, oneshot::Sender<()>),
}

enum Event {
    Pong,
    Paced(Option<Duration>),
    PeerClosed(CloseReason),
    Lost,
}

/// What a link's handles share with its supervisor.
#[derive(Debug)]
pub(crate) struct Shared {
    remote: DeviceId,
    epoch: ConnEpoch,
    link_kind: LinkKind,
    streams: Mutex<[Option<LinkStream>; 4]>,
    kind: Mutex<Option<PathKind>>,
    rtt: Mutex<Option<Duration>>,
    /// The heartbeat kept now.
    heartbeat: Mutex<Duration>,
    end: watch::Receiver<Option<LinkEnd>>,
    close: mpsc::UnboundedSender<CloseReason>,
    pace: mpsc::UnboundedSender<Option<Duration>>,
}

impl Shared {
    pub(crate) fn close(&self, reason: CloseReason) {
        let _ = self.close.send(reason);
    }

    pub(crate) fn set_kind(&self, kind: Option<PathKind>) {
        *self.kind.lock().unwrap_or_else(PoisonError::into_inner) = kind;
    }

    pub(crate) fn ended(&self) -> bool {
        self.end.borrow().is_some()
    }

    pub(crate) fn remote(&self) -> DeviceId {
        self.remote
    }

    #[cfg(test)]
    pub(crate) fn heartbeat(&self) -> Duration {
        *self
            .heartbeat
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// One link to a peer: a [`Transport`] whose streams are TCP connections.
/// Dropping it closes the link ([`CloseReason::Normal`]).
#[derive(Debug)]
pub struct TcpLink {
    shared: Arc<Shared>,
}

impl TcpLink {
    /// Starts the tasks of a bound group. `conns` are in the order of
    /// `kind`'s channels, each past its Hello and bind.
    pub(crate) fn start(
        remote: DeviceId,
        epoch: ConnEpoch,
        kind: LinkKind,
        conns: Vec<TcpStream>,
        config: LinkConfig,
    ) -> Self {
        debug_assert_eq!(conns.len(), kind.channels().len());
        let (close_tx, close_rx) = mpsc::unbounded_channel();
        let (pace_tx, pace_rx) = mpsc::unbounded_channel();
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let mut tasks = JoinSet::new();
        let mut ctls = Vec::with_capacity(4);
        let mut streams: [Option<LinkStream>; 4] = Default::default();
        let mut halves = Vec::with_capacity(4);
        for (&channel, conn) in kind.channels().iter().zip(conns) {
            let (ctl_tx, ctl_rx) = mpsc::unbounded_channel();
            ctls.push(ctl_tx);
            halves.push((channel, conn.into_split(), ctl_rx));
        }
        // Control is first, so the supervisor finds it at 0.
        for (n, (channel, (read, write), ctl_rx)) in halves.into_iter().enumerate() {
            let (out_tx, out_rx) = mpsc::channel(QUEUE);
            let (in_tx, in_rx) = mpsc::channel(QUEUE);
            tasks.spawn(reader(
                channel,
                read,
                in_tx,
                ctls[n].clone(),
                events_tx.clone(),
            ));
            tasks.spawn(writer(write, out_rx, ctl_rx, events_tx.clone()));
            streams[index(channel)] = Some(LinkStream {
                sink: LinkSink {
                    tx: out_tx,
                    control: channel == Channel::Control,
                    close: close_tx.clone(),
                    finished: false,
                },
                source: LinkSource {
                    rx: in_rx,
                    finished: false,
                },
            });
        }
        let (end_tx, end_rx) = watch::channel(None);
        let shared = Arc::new(Shared {
            remote,
            epoch,
            link_kind: kind,
            streams: Mutex::new(streams),
            kind: Mutex::new(None),
            rtt: Mutex::new(None),
            heartbeat: Mutex::new(config.heartbeat),
            end: end_rx,
            close: close_tx,
            pace: pace_tx,
        });
        tokio::spawn(supervise(
            Arc::downgrade(&shared),
            end_tx,
            tasks,
            ctls,
            Inbox {
                close: close_rx,
                pace: pace_rx,
                events: events_rx,
            },
            config,
        ));
        Self { shared }
    }

    pub(crate) fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// The link's number on the side that accepted it.
    #[must_use]
    pub fn conn_epoch(&self) -> ConnEpoch {
        self.shared.epoch
    }
}

impl Drop for TcpLink {
    fn drop(&mut self) {
        self.shared.close(CloseReason::Normal);
    }
}

impl Transport for TcpLink {
    type Stream = LinkStream;

    fn remote(&self) -> DeviceId {
        self.shared.remote
    }

    fn take(&self, channel: Channel) -> PortResult<LinkStream> {
        if !self.shared.link_kind.has(channel) {
            return Err(PortError::Refused(format!(
                "a {:?} link has no {channel:?}",
                self.shared.link_kind
            )));
        }
        self.shared
            .streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)[index(channel)]
        .take()
        .ok_or_else(|| PortError::Refused(format!("{channel:?} was taken already")))
    }

    fn path(&self) -> PathInfo {
        PathInfo {
            kind: self
                .shared
                .kind
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
            rtt: *self
                .shared
                .rtt
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        }
    }

    fn close(&self, reason: CloseReason) {
        self.shared.close(reason);
    }

    fn pace(&self, every: Option<Duration>) {
        let _ = self.shared.pace.send(every);
    }

    async fn ended(&self) -> LinkEnd {
        let mut end = self.shared.end.clone();
        let Ok(value) = end.wait_for(Option::is_some).await else {
            return LinkEnd::Lost;
        };
        value.unwrap_or(LinkEnd::Lost)
    }
}

async fn reader(
    channel: Channel,
    mut read: OwnedReadHalf,
    frames: mpsc::Sender<In>,
    ctl: mpsc::UnboundedSender<Ctl>,
    events: mpsc::UnboundedSender<Event>,
) {
    loop {
        let event = match wire::read(&mut read).await {
            Ok(Some(Wire::Frame(frame))) => {
                // An application that dropped the stream gets nothing more,
                // but the connection stays read so the link lives on.
                let _ = frames.send(In::Frame(frame)).await;
                continue;
            }
            Ok(Some(Wire::Ping)) => {
                let _ = ctl.send(Ctl::Pong);
                continue;
            }
            Ok(Some(Wire::Pong)) => {
                let _ = events.send(Event::Pong);
                continue;
            }
            Ok(Some(Wire::Pace(every))) => {
                let _ = events.send(Event::Paced(every));
                continue;
            }
            // The control stream lives as long as the link.
            Ok(Some(Wire::Fin)) if channel != Channel::Control => {
                let _ = frames.send(In::Finished).await;
                continue;
            }
            Ok(Some(Wire::Close(reason))) => Event::PeerClosed(reason),
            Ok(Some(Wire::Fin) | None) | Err(_) => Event::Lost,
        };
        let _ = events.send(event);
        return;
    }
}

async fn writer(
    mut write: OwnedWriteHalf,
    mut frames: mpsc::Receiver<Out>,
    mut ctl: mpsc::UnboundedReceiver<Ctl>,
    events: mpsc::UnboundedSender<Event>,
) {
    let mut finished = false;
    let mut app_gone = false;
    loop {
        let result = tokio::select! {
            biased;
            command = ctl.recv() => match command {
                Some(Ctl::Ping) => wire::write_ping(&mut write).await,
                Some(Ctl::Pong) => wire::write_pong(&mut write).await,
                Some(Ctl::Pace(every)) => wire::write_pace(&mut write, every).await,
                Some(Ctl::Close(reason, done)) => {
                    let _ = wire::write_close(&mut write, reason).await;
                    let _ = done.send(());
                    return;
                }
                None => return,
            },
            out = frames.recv(), if !finished && !app_gone => match out {
                Some(Out::Frame(frame)) => wire::write_frame(&mut write, &frame).await,
                Some(Out::Finish) => {
                    finished = true;
                    wire::write_fin(&mut write).await
                }
                None => {
                    app_gone = true;
                    Ok(())
                }
            },
        };
        if result.is_err() {
            let _ = events.send(Event::Lost);
            return;
        }
    }
}

/// What a supervisor hears: its handles closing or pacing the link, and
/// its tasks' events.
struct Inbox {
    close: mpsc::UnboundedReceiver<CloseReason>,
    pace: mpsc::UnboundedReceiver<Option<Duration>>,
    events: mpsc::UnboundedReceiver<Event>,
}

/// When the next ping goes out.
struct Beat {
    own: Duration,
    every: Duration,
    /// The last ping; `None` before the first, which goes out at once.
    last: Option<Instant>,
}

impl Beat {
    fn new(own: Duration) -> Self {
        Self {
            own,
            every: own,
            last: None,
        }
    }

    fn next(&self) -> Instant {
        self.last
            .map_or_else(Instant::now, |last| last + self.every)
    }

    /// Keeps the pace asked for: never faster than this side's own, never
    /// slower than [`PACE_MAX`]. What it came to.
    fn pace(&mut self, asked: Option<Duration>) -> Duration {
        self.every = asked.map_or(self.own, |e| e.clamp(self.own, PACE_MAX.max(self.own)));
        self.every
    }
}

async fn supervise(
    shared: std::sync::Weak<Shared>,
    end: watch::Sender<Option<LinkEnd>>,
    tasks: JoinSet<()>,
    ctls: Vec<mpsc::UnboundedSender<Ctl>>,
    mut inbox: Inbox,
    config: LinkConfig,
) {
    let mut beat = Beat::new(config.heartbeat);
    let mut outstanding: Option<Instant> = None;
    let repace = |beat: &mut Beat, asked| {
        let every = beat.pace(asked);
        if let Some(shared) = shared.upgrade() {
            *shared
                .heartbeat
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = every;
        }
    };
    let outcome = loop {
        let deadline = outstanding.map_or(beat.next(), |sent| sent + config.heartbeat_timeout);
        tokio::select! {
            reason = inbox.close.recv() => {
                // Every handle is gone when `None`: nobody can use the link.
                let reason = reason.unwrap_or(CloseReason::Normal);
                let mut sent = Vec::with_capacity(ctls.len());
                for ctl in &ctls {
                    let (done, written) = oneshot::channel();
                    if ctl.send(Ctl::Close(reason, done)).is_ok() {
                        sent.push(written);
                    }
                }
                let _ = tokio::time::timeout(CLOSE_GRACE, async {
                    for written in sent {
                        let _ = written.await;
                    }
                })
                .await;
                break LinkEnd::Closed(reason);
            }
            Some(asked) = inbox.pace.recv() => {
                // The peer keeps the same pace, within its own bounds.
                if ctls[0].send(Ctl::Pace(asked)).is_err() {
                    break LinkEnd::Lost;
                }
                repace(&mut beat, asked);
            }
            event = inbox.events.recv() => match event {
                Some(Event::Pong) => {
                    if let Some(sent) = outstanding.take()
                        && let Some(shared) = shared.upgrade()
                    {
                        *shared.rtt.lock().unwrap_or_else(PoisonError::into_inner) =
                            Some(sent.elapsed());
                    }
                }
                Some(Event::Paced(asked)) => repace(&mut beat, asked),
                Some(Event::PeerClosed(reason)) => break LinkEnd::ClosedByPeer(reason),
                Some(Event::Lost) | None => break LinkEnd::Lost,
            },
            () = tokio::time::sleep_until(deadline) => {
                if outstanding.is_some() {
                    break LinkEnd::Lost;
                }
                if ctls[0].send(Ctl::Ping).is_err() {
                    break LinkEnd::Lost;
                }
                let now = Instant::now();
                beat.last = Some(now);
                outstanding = Some(now);
            }
        }
    };
    // Aborts every reader and writer: every socket closes at once.
    drop(tasks);
    end.send_replace(Some(outcome));
}

/// One of a link's streams.
#[derive(Debug)]
pub struct LinkStream {
    sink: LinkSink,
    source: LinkSource,
}

/// The sending half of a [`LinkStream`].
#[derive(Debug)]
pub struct LinkSink {
    tx: mpsc::Sender<Out>,
    /// Finishing the control stream closes the link.
    control: bool,
    close: mpsc::UnboundedSender<CloseReason>,
    /// Finished: nothing more goes out.
    finished: bool,
}

/// The receiving half of a [`LinkStream`].
#[derive(Debug)]
pub struct LinkSource {
    rx: mpsc::Receiver<In>,
    finished: bool,
}

impl FrameSink for LinkSink {
    async fn send(&mut self, frame: Vec<u8>) -> PortResult<()> {
        if self.finished {
            return Err(PortError::Closed);
        }
        if frame.len() > MAX_FRAME_LEN {
            return Err(PortError::Refused(format!(
                "a frame of {} bytes",
                frame.len()
            )));
        }
        self.tx
            .send(Out::Frame(frame))
            .await
            .map_err(|_| PortError::Closed)
    }

    /// On [`Channel::Control`], closes the whole link
    /// ([`CloseReason::Normal`]): the control stream lives as long as it.
    async fn finish(&mut self) -> PortResult<()> {
        if std::mem::replace(&mut self.finished, true) {
            return Err(PortError::Closed);
        }
        if self.control {
            return self
                .close
                .send(CloseReason::Normal)
                .map_err(|_| PortError::Closed);
        }
        self.tx
            .send(Out::Finish)
            .await
            .map_err(|_| PortError::Closed)
    }
}

impl FrameSource for LinkSource {
    async fn recv(&mut self) -> PortResult<Option<Vec<u8>>> {
        if self.finished {
            return Ok(None);
        }
        match self.rx.recv().await {
            Some(In::Frame(frame)) => Ok(Some(frame)),
            Some(In::Finished) => {
                self.finished = true;
                Ok(None)
            }
            None => Err(PortError::Closed),
        }
    }
}

impl Duplex for LinkStream {
    async fn send(&mut self, frame: Vec<u8>) -> PortResult<()> {
        self.sink.send(frame).await
    }

    async fn recv(&mut self) -> PortResult<Option<Vec<u8>>> {
        self.source.recv().await
    }

    async fn finish(&mut self) -> PortResult<()> {
        self.sink.finish().await
    }
}

impl SplitDuplex for LinkStream {
    type Sink = LinkSink;
    type Source = LinkSource;

    fn split(self) -> (LinkSink, LinkSource) {
        (self.sink, self.source)
    }
}
