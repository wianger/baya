//! cockpitd's one connection to a worker: subscribed as its arbiter, and
//! the way the daemon and its tasks call it.

use std::collections::BTreeMap;
use std::time::Duration;

use core_ports::{
    FrameSink as _, FrameSource, PortError, PortResult, SplitDuplex, WorkerEndpoint, WorkerIpc,
};
use core_schema::codec;
use core_schema::event::Persisted;
use core_schema::ids::{Seq, SessionId};
use core_schema::live::LiveBody;
use core_schema::worker::{
    CoordRequest, FromWorker, ToWorker, WORKER_SCHEMA_HASH, WorkerError, WorkerHello, WorkerReply,
    WorkerRequest,
};
use tokio::sync::{mpsc, oneshot};

/// How long a worker may take to say hello and report what it holds.
pub const ATTACH_TIMEOUT: Duration = Duration::from_secs(5);

/// What a call to a worker came to.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CallError {
    #[error("the worker is gone")]
    Gone,
    #[error("the worker refused: {0:?}")]
    Worker(WorkerError),
}

enum Out {
    Call {
        request: WorkerRequest,
        reply: oneshot::Sender<Result<WorkerReply, WorkerError>>,
    },
    Tell(WorkerRequest),
}

/// A handle on a connected worker. Clones share the connection.
#[derive(Clone, Debug)]
pub struct Link {
    tx: mpsc::UnboundedSender<Out>,
}

impl std::fmt::Debug for Out {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Call { request, .. } => write!(f, "Call({request:?})"),
            Self::Tell(request) => write!(f, "Tell({request:?})"),
        }
    }
}

impl Link {
    /// Sends `request` and waits for the worker's answer.
    ///
    /// # Errors
    /// The connection ended first, or the worker refused.
    pub async fn call(&self, request: WorkerRequest) -> Result<WorkerReply, CallError> {
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(Out::Call { request, reply })
            .map_err(|_| CallError::Gone)?;
        answer
            .await
            .map_err(|_| CallError::Gone)?
            .map_err(CallError::Worker)
    }

    /// Sends `request`; its answer is not wanted.
    pub fn tell(&self, request: WorkerRequest) {
        let _ = self.tx.send(Out::Tell(request));
    }
}

/// What a connection hears from its worker.
#[derive(Debug)]
pub enum Heard {
    /// Connected; what the session holds follows.
    Connected(Link),
    Holding(Vec<String>),
    Coordinate {
        id: u32,
        request: CoordRequest,
    },
    Event(Persisted),
}

/// A stream's frames, read by a task of their own: [`FrameSource::recv`]
/// is not cancel-safe, a channel's is, so a loop that also sends races
/// this instead. The reader stops once the stream ends or fails (that
/// result is the last item) or when the frames are dropped.
pub(crate) struct Frames {
    rx: mpsc::Receiver<PortResult<Option<Vec<u8>>>>,
    reader: tokio::task::AbortHandle,
}

impl Frames {
    pub(crate) fn read<S: FrameSource + 'static>(mut source: S) -> Self {
        let (tx, rx) = mpsc::channel(1);
        let reader = tokio::spawn(async move {
            loop {
                let next = source.recv().await;
                let last = !matches!(next, Ok(Some(_)));
                if tx.send(next).await.is_err() || last {
                    return;
                }
            }
        })
        .abort_handle();
        Self { rx, reader }
    }

    /// The next frame; `None` once the stream ended. Cancel-safe.
    ///
    /// # Errors
    /// The stream failed.
    pub(crate) async fn recv(&mut self) -> PortResult<Option<Vec<u8>>> {
        self.rx.recv().await.unwrap_or(Ok(None))
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// The two halves of a connection to a worker.
pub type Halves<I> = (
    <<I as WorkerIpc>::Stream as SplitDuplex>::Sink,
    <<I as WorkerIpc>::Stream as SplitDuplex>::Source,
);

/// Connects to `session`'s worker at `endpoint` and exchanges hellos.
///
/// # Errors
/// It cannot be reached, its schema differs, or it serves another session.
pub async fn open<I: WorkerIpc>(
    ipc: &I,
    session: SessionId,
    endpoint: &WorkerEndpoint,
) -> Result<Halves<I>, PortError> {
    let mut stream = ipc.connect(endpoint).await?;
    let mine = WorkerHello {
        schema_hash: WORKER_SCHEMA_HASH,
        build_version: env!("CARGO_PKG_VERSION").to_owned(),
        session: None,
    };
    let theirs = ipc_local::hello(&mut stream, &mine).await?;
    if theirs.session != Some(session) {
        return Err(PortError::Refused(format!(
            "{} is served by another session's worker",
            endpoint.0
        )));
    }
    Ok(stream.split())
}

/// Connects to the worker of `session` and passes on what it hears until
/// the connection ends.
///
/// # Errors
/// Why the connection failed or ended: among others, no hello and
/// holdings within [`ATTACH_TIMEOUT`].
pub async fn run<I: WorkerIpc>(
    ipc: &I,
    session: SessionId,
    endpoint: &WorkerEndpoint,
    heard: impl Fn(Heard) + Send,
) -> Result<(), PortError>
where
    I::Stream: 'static,
{
    let attach = async {
        let (mut sink, mut source) = open(ipc, session, endpoint).await?;
        // Only live updates: the index catches up from the logs themselves.
        let subscribe = ToWorker {
            id: 0,
            request: WorkerRequest::Subscribe {
                after: Seq(u64::MAX),
                arbiter: true,
            },
        };
        sink.send(codec::encode(&subscribe)).await?;
        // The worker reports what it holds right after it caught us up.
        loop {
            let frame = source.recv().await?.ok_or(PortError::Closed)?;
            match codec::decode::<FromWorker>(&frame)
                .map_err(|e| PortError::Corrupt(e.to_string()))?
            {
                FromWorker::Holding { resources } => break Ok((sink, source, resources)),
                FromWorker::Reply {
                    id: 0,
                    outcome: Err(e),
                } => return Err(PortError::Refused(format!("subscribe: {e:?}"))),
                _ => {}
            }
        }
    };
    let (mut sink, source, resources) = tokio::time::timeout(ATTACH_TIMEOUT, attach)
        .await
        .map_err(|_| {
            PortError::Refused(format!("no answer within {} s", ATTACH_TIMEOUT.as_secs()))
        })??;
    let mut frames = Frames::read(source);
    let (tx, mut rx) = mpsc::unbounded_channel::<Out>();
    heard(Heard::Connected(Link { tx }));
    heard(Heard::Holding(resources));
    let mut pending: BTreeMap<u32, oneshot::Sender<Result<WorkerReply, WorkerError>>> =
        BTreeMap::new();
    let mut next_id: u32 = 0;
    loop {
        tokio::select! {
            out = rx.recv() => {
                // Every handle dropped: the daemon let go of this worker.
                let Some(out) = out else { return Ok(()) };
                next_id = next_id.wrapping_add(1).max(1);
                let request = match out {
                    Out::Call { request, reply } => {
                        pending.insert(next_id, reply);
                        request
                    }
                    Out::Tell(request) => request,
                };
                sink.send(codec::encode(&ToWorker { id: next_id, request })).await?;
            }
            frame = frames.recv() => {
                let Some(frame) = frame? else { return Ok(()) };
                match codec::decode::<FromWorker>(&frame)
                    .map_err(|e| PortError::Corrupt(e.to_string()))?
                {
                    FromWorker::Reply { id, outcome } => {
                        if let Some(reply) = pending.remove(&id) {
                            let _ = reply.send(outcome);
                        }
                    }
                    FromWorker::Holding { resources } => heard(Heard::Holding(resources)),
                    FromWorker::Coordinate { id, request } => {
                        heard(Heard::Coordinate { id, request });
                    }
                    FromWorker::Live(LiveBody::Event(event)) => heard(Heard::Event(event)),
                    FromWorker::Live(_) => {}
                }
            }
        }
    }
}
