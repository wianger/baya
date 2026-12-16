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
use tokio::sync::{mpsc, oneshot};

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
    let mut pending: BTreeMap<u32, oneshot::Sender<Result<WorkerReply, WorkerError>>> =
        BTreeMap::new();
    let mut next_id: u32 = 0;
    loop {
        tokio::select! {
            out = rx.recv() => {
                let Some(out) = out else { return Ok(()) };
                next_id = next_id.wrapping_add(1).max(1);
                // Measured first: a frame too big would end the connection.
                let (request, reply) = match out {
                    Out::Call { request, reply } => (request, Some(reply)),
                    Out::Tell(request) => (request, None),
                };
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
                    pending.insert(next_id, reply);
                }
                sink.send(frame).await?;
            }
            frame = frames.recv() => {
                let Some(frame) = frame? else { return Ok(()) };
                match decode(&frame)? {
                    FromWorker::Reply { id, outcome } if pending.contains_key(&id) => {
                        if let Some(reply) = pending.remove(&id) {
                            let _ = reply.send(outcome);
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
}
