//! The worker's IPC server: one task per client connection, translating
//! frames to and from the runtime's [`Input`]s.

use core_ports::{FrameSink as _, FrameSource as _, PortError, SplitDuplex, WorkerListener};
use core_schema::codec;
use core_schema::worker::{ToWorker, WorkerHello};
use tokio::sync::mpsc;
use tokio_util::task::TaskTracker;

use std::time::Duration;

use crate::runtime::{ConnId, Input, Outbox};

/// Accepts clients until the listener fails for good.
///
/// What each connection sends goes out on a task of `senders`: the worker
/// waits on them before it exits, so a client is told the last replies
/// (to a shutdown above all) before the connection closes.
pub async fn serve<L>(
    mut listener: L,
    hello: WorkerHello,
    inputs: mpsc::UnboundedSender<Input>,
    senders: TaskTracker,
) where
    L: WorkerListener,
    L::Stream: 'static,
{
    let mut next: ConnId = 0;
    let mut pause = ACCEPT_PAUSE;
    loop {
        let stream = match listener.accept().await {
            Ok(stream) => {
                pause = ACCEPT_PAUSE;
                stream
            }
            Err(PortError::Closed) => return,
            // A peer refused (another user) or a failed accept: the next
            // one may be fine, tried less and less often while they fail.
            Err(_) => {
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(ACCEPT_PAUSE_MAX);
                continue;
            }
        };
        next += 1;
        tokio::spawn(connection(
            stream,
            next,
            hello.clone(),
            inputs.clone(),
            senders.clone(),
        ));
    }
}

/// How long after a failed accept the next is tried, at first and at most.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);
const ACCEPT_PAUSE_MAX: Duration = Duration::from_secs(5);
/// How long a client has to say hello.
pub const HELLO_WAIT: Duration = Duration::from_secs(5);

async fn connection<D: SplitDuplex + 'static>(
    mut stream: D,
    conn: ConnId,
    hello: WorkerHello,
    inputs: mpsc::UnboundedSender<Input>,
    senders: TaskTracker,
) {
    match tokio::time::timeout(HELLO_WAIT, ipc_local::hello(&mut stream, &hello)).await {
        Ok(Ok(_)) => {}
        Ok(Err(_)) | Err(_) => return,
    }
    let (mut sink, mut source) = stream.split();
    let (outbox, mut rx) = Outbox::new();
    let overflowed = outbox.overflowed();
    if inputs.send(Input::Opened { conn, sink: outbox }).is_err() {
        return;
    }
    // Ends when the runtime forgets the connection and drops its sender,
    // or when the client fell too far behind.
    let behind = overflowed.clone();
    senders.spawn(async move {
        loop {
            let frame = tokio::select! {
                frame = rx.recv() => frame,
                () = behind.cancelled() => None,
            };
            let Some(frame) = frame else { break };
            if sink.send(codec::encode(&frame)).await.is_err() {
                break;
            }
        }
        let _ = sink.finish().await;
    });
    loop {
        // `recv` is not cancel-safe, but the connection ends with it.
        let frame = tokio::select! {
            frame = source.recv() => frame,
            () = overflowed.cancelled() => break,
        };
        let Ok(Some(frame)) = frame else { break };
        // A client that sends what does not decode is dropped.
        let Ok(ToWorker { id, request }) = codec::decode(&frame) else {
            break;
        };
        if inputs.send(Input::Call { conn, id, request }).is_err() {
            break;
        }
    }
    let _ = inputs.send(Input::Closed { conn });
}

#[cfg(test)]
mod tests {
    use core_schema::worker::FromWorker;

    use super::*;

    /// A client that takes no frames is let go once its outbox is full,
    /// not kept in memory frame after frame.
    #[test]
    fn a_client_too_far_behind_is_let_go() {
        let (outbox, mut rx) = Outbox::new();
        let overflowed = outbox.overflowed();
        for id in 0..crate::runtime::OUTBOX {
            outbox.send(FromWorker::Withdraw {
                id: u32::try_from(id).unwrap(),
            });
        }
        assert!(!overflowed.is_cancelled(), "full is not over");
        outbox.send(FromWorker::Withdraw { id: u32::MAX });
        assert!(overflowed.is_cancelled());
        assert!(rx.try_recv().is_ok(), "what fit is still there");
    }
}
