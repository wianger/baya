//! A client's connection to a session's acp-worker (design §6): the hello,
//! and calls matched to their replies while whatever else the worker says
//! is passed on. collied and the desktop both talk to workers this way.

use std::collections::BTreeMap;

use core_ports::{
    FrameSink, FrameSource, PortError, PortResult, SplitDuplex, WorkerEndpoint, WorkerIpc,
};
use core_schema::codec;
use core_schema::ids::SessionId;
use core_schema::worker::{
    CoordOutcome, FromWorker, ToWorker, WORKER_HASH, WorkerError, WorkerHello, WorkerReply,
    WorkerRequest,
};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

/// What a call to a worker came to.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CallError {
    #[error("the worker is gone")]
    Gone,
    #[error("the worker refused: {0:?}")]
    Worker(WorkerError),
    /// It did not answer in time: it may still carry the request out.
    #[error("the worker did not answer within {} s", .0.as_secs())]
    TimedOut(Duration),
}

/// How long a worker has to answer a call it answers itself.
pub const CALL_DEADLINE: Duration = Duration::from_secs(5);
/// How long it has for one it answers once the agent has (an option
/// set) or once it has stopped (a shutdown).
pub const AGENT_CALL_DEADLINE: Duration = Duration::from_secs(30);

/// How long the worker has to answer `request`.
#[must_use]
pub const fn deadline(request: &WorkerRequest) -> Duration {
    match request {
        WorkerRequest::SetConfig { .. } | WorkerRequest::Shutdown => AGENT_CALL_DEADLINE,
        _ => CALL_DEADLINE,
    }
}

type Replier = oneshot::Sender<Result<WorkerReply, WorkerError>>;

enum Out {
    Call {
        request: WorkerRequest,
        reply: Replier,
    },
    Tell(WorkerRequest),
}

impl std::fmt::Debug for Out {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Call { request, .. } => write!(f, "Call({request:?})"),
            Self::Tell(request) => write!(f, "Tell({request:?})"),
        }
    }
}

/// A handle on a connected worker. Clones share the connection; it ends
/// once every handle is dropped.
#[derive(Clone, Debug)]
pub struct Link {
    tx: mpsc::UnboundedSender<Out>,
}

impl Link {
    /// A link whose connection has already ended: every call says the
    /// worker is gone.
    #[must_use]
    pub fn closed() -> Self {
        let (tx, _) = mpsc::unbounded_channel();
        Self { tx }
    }

    /// Sends `request` and waits for the worker's answer, at most its
    /// [`deadline`].
    ///
    /// # Errors
    /// The connection ended first, the worker refused, or it did not
    /// answer in time.
    pub async fn call(&self, request: WorkerRequest) -> Result<WorkerReply, CallError> {
        let deadline = deadline(&request);
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(Out::Call { request, reply })
            .map_err(|_| CallError::Gone)?;
        tokio::time::timeout(deadline, answer)
            .await
            .map_err(|_| CallError::TimedOut(deadline))?
            .map_err(|_| CallError::Gone)?
            .map_err(CallError::Worker)
    }

    /// Sends `request`; its answer is not wanted.
    pub fn tell(&self, request: WorkerRequest) {
        let _ = self.tx.send(Out::Tell(request));
    }
}

/// A stream's frames, read by a task of their own: [`FrameSource::recv`]
/// is not cancel-safe, a channel's is, so a loop that also sends races
/// this instead. The reader stops once the stream ends or fails (that
/// result is the last item) or when the frames are dropped.
#[derive(Debug)]
pub struct Frames {
    rx: mpsc::Receiver<PortResult<Option<Vec<u8>>>>,
    reader: tokio::task::AbortHandle,
}

impl Frames {
    pub fn read<S: FrameSource + 'static>(mut source: S) -> Self {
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
    pub async fn recv(&mut self) -> PortResult<Option<Vec<u8>>> {
        self.rx.recv().await.unwrap_or(Ok(None))
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// `to` encoded, if it fits a frame. An answer to a coordination request
/// that does not is sent as a refusal saying so, for the agent waiting on
/// it; anything else is not sent, and why is returned.
fn fitted(to: &ToWorker) -> Result<Vec<u8>, String> {
    let frame = codec::encode(to);
    if frame.len() <= codec::MAX_FRAME_LEN {
        return Ok(frame);
    }
    let why = format!(
        "the answer is {} bytes, more than one frame carries",
        frame.len()
    );
    match &to.request {
        WorkerRequest::Coordinated { id, .. } => Ok(codec::encode(&ToWorker {
            id: to.id,
            request: WorkerRequest::Coordinated {
                id: *id,
                outcome: CoordOutcome::Refused(why),
            },
        })),
        _ => Err(why),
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
        schema_hash: WORKER_HASH,
        build_version: env!("CARGO_PKG_VERSION").to_owned(),
        session: None,
    };
    let theirs = crate::hello(&mut stream, &mine).await?;
    if theirs.session != Some(session) {
        return Err(PortError::Refused(format!(
            "{} is served by another session's worker",
            endpoint.0
        )));
    }
    Ok(stream.split())
}

/// Decodes a frame from a worker.
///
/// # Errors
/// It is not one.
pub fn decode(frame: &[u8]) -> PortResult<FromWorker> {
    codec::decode::<FromWorker>(frame).map_err(|e| PortError::Corrupt(e.to_string()))
}

/// Serves a connection whose subscription is under way: hands `heard` a
/// [`Link`] first, then sends what the link's holders ask and passes on
/// everything the worker says but the replies to them. Calls are numbered
/// from 1; a reply with any other number is passed on too.
///
/// Returns once the worker ends the connection or every [`Link`] is
/// dropped.
///
/// # Errors
/// The connection failed, or the worker sent something undecodable.
pub async fn serve<K: FrameSink>(
    mut sink: K,
    mut frames: Frames,
    mut heard: impl FnMut(Heard) + Send,
) -> PortResult<()> {
    let (tx, mut rx) = mpsc::unbounded_channel::<Out>();
    heard(Heard::Connected(Link { tx }));
    // Each call's callers: more than one only for a status asked while
    // one is out (`status`), which shares its answer.
    let mut pending: BTreeMap<u32, Vec<Replier>> = BTreeMap::new();
    let mut status: Option<u32> = None;
    let mut next_id: u32 = 0;
    loop {
        tokio::select! {
            out = rx.recv() => {
                let Some(out) = out else { return Ok(()) };
                // Calls given up on (out of time) wait no more.
                pending.retain(|_, callers| {
                    callers.retain(|c| !c.is_closed());
                    !callers.is_empty()
                });
                let (request, reply) = match out {
                    Out::Call { request, reply } => (request, Some(reply)),
                    Out::Tell(request) => (request, None),
                };
                let asking = matches!(request, WorkerRequest::Status);
                let out = status.and_then(|asked| pending.get_mut(&asked));
                let reply = match (reply, out) {
                    (Some(reply), Some(callers)) if asking => {
                        callers.push(reply);
                        continue;
                    }
                    (reply, _) => reply,
                };
                next_id = next_id.wrapping_add(1).max(1);
                // Measured first: a frame too big would end the connection.
                let frame = match fitted(&ToWorker { id: next_id, request }) {
                    Ok(frame) => frame,
                    Err(too_big) => {
                        if let Some(reply) = reply {
                            let _ = reply.send(Err(WorkerError::Refused(too_big)));
                        }
                        continue;
                    }
                };
                if let Some(reply) = reply {
                    pending.insert(next_id, vec![reply]);
                    if asking {
                        status = Some(next_id);
                    }
                }
                sink.send(frame).await?;
            }
            frame = frames.recv() => {
                let Some(frame) = frame? else { return Ok(()) };
                match decode(&frame)? {
                    FromWorker::Reply { id, outcome } if pending.contains_key(&id) => {
                        for caller in pending.remove(&id).unwrap_or_default() {
                            let _ = caller.send(outcome.clone());
                        }
                    }
                    other => heard(Heard::Said(Box::new(other))),
                }
            }
        }
    }
}

/// What [`serve`] passes on.
#[derive(Debug)]
pub enum Heard {
    /// Connected: the way to call the worker.
    Connected(Link),
    /// Anything the worker said but a reply to a [`Link`] call.
    Said(Box<FromWorker>),
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_schema::ids::PromptId;

    /// An answer too big for a frame reaches the agent as a refusal; any
    /// other request too big is not sent, its caller told why.
    #[test]
    fn a_frame_too_big_is_never_sent() {
        let big = "x".repeat(codec::MAX_FRAME_LEN);
        let answer = ToWorker {
            id: 4,
            request: WorkerRequest::Coordinated {
                id: 9,
                outcome: CoordOutcome::Refused(big.clone()),
            },
        };
        let sent: ToWorker = codec::decode(&fitted(&answer).unwrap()).unwrap();
        let WorkerRequest::Coordinated {
            id: 9,
            outcome: CoordOutcome::Refused(why),
        } = sent.request
        else {
            panic!("not a refusal: {sent:?}");
        };
        assert_eq!(sent.id, 4);
        assert!(why.contains("more than one frame carries"), "{why}");

        let prompt = ToWorker {
            id: 5,
            request: WorkerRequest::Prompt {
                id: PromptId([1; 16]),
                content: core_schema::prompt::text(&big),
            },
        };
        assert!(fitted(&prompt).is_err());
        let small = ToWorker {
            id: 6,
            request: WorkerRequest::Prompt {
                id: PromptId([1; 16]),
                content: core_schema::prompt::text("hi"),
            },
        };
        assert_eq!(fitted(&small), Ok(codec::encode(&small)));
    }

    struct Sink(mpsc::UnboundedSender<Vec<u8>>);

    impl FrameSink for Sink {
        fn send(&mut self, frame: Vec<u8>) -> impl Future<Output = PortResult<()>> + Send {
            std::future::ready(self.0.send(frame).map_err(|_| PortError::Closed))
        }
        fn finish(&mut self) -> impl Future<Output = PortResult<()>> + Send {
            std::future::ready(Ok(()))
        }
    }

    struct Source(mpsc::UnboundedReceiver<Vec<u8>>);

    impl FrameSource for Source {
        async fn recv(&mut self) -> PortResult<Option<Vec<u8>>> {
            Ok(self.0.recv().await)
        }
    }

    /// A status asked while one is out shares its answer; a call the
    /// worker does not answer ends at its deadline, and is not waited on
    /// after: the next status is asked anew.
    #[tokio::test(start_paused = true)]
    async fn calls_end_at_their_deadline_and_a_status_is_asked_once() {
        let (to_worker, mut sent) = mpsc::unbounded_channel();
        let (said, from_worker) = mpsc::unbounded_channel();
        let (links, mut link) = mpsc::unbounded_channel();
        tokio::spawn(serve(
            Sink(to_worker),
            Frames::read(Source(from_worker)),
            move |heard| {
                if let Heard::Connected(link) = heard {
                    let _ = links.send(link);
                }
            },
        ));
        let link = link.recv().await.unwrap();
        let asked = |link: &Link| {
            let link = link.clone();
            tokio::spawn(async move { link.call(WorkerRequest::Status).await })
        };
        let (one, two) = (asked(&link), asked(&link));
        let frame: ToWorker = codec::decode(&sent.recv().await.unwrap()).unwrap();
        assert_eq!(frame.request, WorkerRequest::Status);
        let reply = FromWorker::Reply {
            id: frame.id,
            outcome: Ok(WorkerReply::Done),
        };
        said.send(codec::encode(&reply)).unwrap();
        assert_eq!(one.await.unwrap(), Ok(WorkerReply::Done));
        assert_eq!(two.await.unwrap(), Ok(WorkerReply::Done));
        assert!(sent.try_recv().is_err(), "asked once");

        let silent = asked(&link);
        let frame: ToWorker = codec::decode(&sent.recv().await.unwrap()).unwrap();
        assert_eq!(
            silent.await.unwrap(),
            Err(CallError::TimedOut(CALL_DEADLINE))
        );
        let again = asked(&link);
        let next: ToWorker = codec::decode(&sent.recv().await.unwrap()).unwrap();
        assert_ne!(
            next.id, frame.id,
            "asked anew, not joined to the one given up on"
        );
        let reply = FromWorker::Reply {
            id: next.id,
            outcome: Ok(WorkerReply::Done),
        };
        said.send(codec::encode(&reply)).unwrap();
        assert_eq!(again.await.unwrap(), Ok(WorkerReply::Done));
    }
}
