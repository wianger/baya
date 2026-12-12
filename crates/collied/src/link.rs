//! collied's one connection to a worker: subscribed as its arbiter, and
//! the way the daemon and its tasks call it.

use std::time::Duration;

use core_ports::{FrameSink as _, FrameSource as _, PortError, WorkerEndpoint, WorkerIpc};
use core_schema::codec;
use core_schema::event::Persisted;
use core_schema::ids::{Seq, SessionId};
use core_schema::live::LiveBody;
use core_schema::worker::{CoordRequest, FromWorker, ToWorker, WorkerRequest};
use ipc_local::worker::{self, decode};
pub use ipc_local::worker::{CallError, Frames, Link, open};

/// How long a worker may take to say hello and report what it holds.
pub const ATTACH_TIMEOUT: Duration = Duration::from_secs(5);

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
    /// The agent no longer waits for coordination request `id`.
    Withdraw(u32),
    Event(Persisted),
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
                live: false,
            },
        };
        sink.send(codec::encode(&subscribe)).await?;
        // The worker reports what it holds right after it caught us up.
        loop {
            let frame = source.recv().await?.ok_or(PortError::Closed)?;
            match decode(&frame)? {
                FromWorker::Holding { resources } => break Ok((sink, source, resources)),
                FromWorker::Reply {
                    id: 0,
                    outcome: Err(e),
                } => return Err(PortError::Refused(format!("subscribe: {e:?}"))),
                _ => {}
            }
        }
    };
    let (sink, source, resources) = tokio::time::timeout(ATTACH_TIMEOUT, attach)
        .await
        .map_err(|_| {
            PortError::Refused(format!("no answer within {} s", ATTACH_TIMEOUT.as_secs()))
        })??;
    let mut holding = Some(resources);
    worker::serve(sink, Frames::read(source), move |said| match said {
        worker::Heard::Connected(link) => {
            heard(Heard::Connected(link));
            if let Some(resources) = holding.take() {
                heard(Heard::Holding(resources));
            }
        }
        worker::Heard::Said(said) => match *said {
            FromWorker::Holding { resources } => heard(Heard::Holding(resources)),
            FromWorker::Coordinate { id, request } => heard(Heard::Coordinate { id, request }),
            FromWorker::Withdraw { id } => heard(Heard::Withdraw(id)),
            FromWorker::Live(LiveBody::Event(event)) => heard(Heard::Event(event)),
            FromWorker::Live(_) | FromWorker::Reply { .. } => {}
        },
    })
    .await
}
