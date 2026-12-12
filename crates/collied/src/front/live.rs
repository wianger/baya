//! Ch1 (design §4): the live tails of the sessions a client watches.
//!
//! Each watch is a connection of its own to the session's worker,
//! subscribed from the client's `after` like any other subscriber: what the
//! log holds past it, `CaughtUp`, then everything as it happens. Watching a
//! session again replaces the watch, and the worker sends a fresh snapshot
//! of the message in flight.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use core_ports::{FrameSink as _, FrameSource as _, WorkerEndpoint, WorkerIpc};
use core_schema::codec;
use core_schema::ids::{Seq, SessionId};
use core_schema::live::{LiveDown, LiveFrame, LiveUp};
use core_schema::worker::{FromWorker, ToWorker, WorkerReply, WorkerRequest};
use ipc_local::presence::{self, Found};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

use super::{Pipe, send};
use crate::link;

/// Serves a client's Ch1 until it ends.
///
/// # Errors
/// The client sent something that is not a [`LiveUp`].
pub(super) async fn serve<I>(ipc: I, workers: PathBuf, mut pipe: Pipe) -> Result<(), String>
where
    I: WorkerIpc + Clone + Send + Sync + 'static,
    I::Stream: 'static,
{
    let mut watches: BTreeMap<SessionId, AbortHandle> = BTreeMap::new();
    let ended = loop {
        let up = match pipe.recv::<LiveUp>().await {
            Ok(Some(up)) => up,
            Ok(None) => break Ok(()),
            Err(why) => break Err(why),
        };
        match up {
            LiveUp::Watch { session, after } => {
                let (ipc, workers, tx) = (ipc.clone(), workers.clone(), pipe.tx.clone());
                let task = tokio::spawn(async move {
                    let why = match follow(&ipc, &workers, session, after, &tx).await {
                        Ok(()) => "the worker closed the connection".to_owned(),
                        Err(why) => why,
                    };
                    send(&tx, &LiveDown::Ended { session, why }).await;
                });
                if let Some(old) = watches.insert(session, task.abort_handle()) {
                    old.abort();
                }
            }
            LiveUp::Unwatch { session } => {
                if let Some(watch) = watches.remove(&session) {
                    watch.abort();
                }
            }
        }
        watches.retain(|_, w| !w.is_finished());
    };
    for watch in watches.into_values() {
        watch.abort();
    }
    ended
}

/// Passes on what `session`'s worker sends a subscriber from `after`,
/// until the connection or the client's channel ends.
async fn follow<I>(
    ipc: &I,
    workers: &Path,
    session: SessionId,
    after: Seq,
    tx: &mpsc::Sender<Vec<u8>>,
) -> Result<(), String>
where
    I: WorkerIpc,
    I::Stream: 'static,
{
    let found = {
        let workers = workers.to_owned();
        tokio::task::spawn_blocking(move || presence::probe(&workers, session))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?
    };
    let Found::Live { record, .. } = found else {
        return Err("the session is not live".to_owned());
    };
    let endpoint = WorkerEndpoint(record.endpoint);
    let (mut sink, mut source) = link::open(ipc, session, &endpoint)
        .await
        .map_err(|e| e.to_string())?;
    let subscribe = ToWorker {
        id: 0,
        request: WorkerRequest::Subscribe {
            after,
            arbiter: false,
            live: true,
        },
    };
    sink.send(codec::encode(&subscribe))
        .await
        .map_err(|e| e.to_string())?;
    loop {
        let Some(frame) = source.recv().await.map_err(|e| e.to_string())? else {
            return Ok(());
        };
        let down = match codec::decode::<FromWorker>(&frame).map_err(|e| e.to_string())? {
            FromWorker::Live(body) => LiveDown::Frame(Box::new(LiveFrame { session, body })),
            FromWorker::Reply {
                id: 0,
                outcome: Ok(WorkerReply::CaughtUp { seq }),
            } => LiveDown::CaughtUp { session, seq },
            FromWorker::Reply {
                id: 0,
                outcome: Err(e),
            } => return Err(format!("the worker refused the subscription: {e:?}")),
            FromWorker::Reply { .. }
            | FromWorker::Coordinate { .. }
            | FromWorker::Withdraw { .. }
            | FromWorker::Holding { .. } => {
                continue;
            }
        };
        if !send(tx, &down).await {
            // The client's channel ended.
            return Ok(());
        }
    }
}
