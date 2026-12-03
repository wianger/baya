//! The worker's IPC server: one task per client connection, translating
//! frames to and from the runtime's [`Input`]s.

use core_ports::{FrameSink as _, FrameSource as _, PortError, SplitDuplex, WorkerListener};
use core_schema::codec;
use core_schema::worker::{ToWorker, WorkerHello};
use tokio::sync::mpsc;

use crate::runtime::{ConnId, Input};

/// Accepts clients until the listener fails for good.
pub async fn serve<L>(mut listener: L, hello: WorkerHello, inputs: mpsc::UnboundedSender<Input>)
where
    L: WorkerListener,
    L::Stream: 'static,
{
    let mut next: ConnId = 0;
    loop {
        let stream = match listener.accept().await {
            Ok(stream) => stream,
            Err(PortError::Closed) => return,
            // A peer refused (another user) or a failed accept: the next
            // one may be fine.
            Err(_) => continue,
        };
        next += 1;
        tokio::spawn(connection(stream, next, hello.clone(), inputs.clone()));
    }
}

async fn connection<D: SplitDuplex + 'static>(
    mut stream: D,
    conn: ConnId,
    hello: WorkerHello,
    inputs: mpsc::UnboundedSender<Input>,
) {
    if ipc_local::hello(&mut stream, &hello).await.is_err() {
        return;
    }
    let (mut sink, mut source) = stream.split();
    let (tx, mut rx) = mpsc::unbounded_channel();
    if inputs.send(Input::Opened { conn, sink: tx }).is_err() {
        return;
    }
    // Ends when the runtime forgets the connection and drops its sender.
    tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            if sink.send(codec::encode(&frame)).await.is_err() {
                break;
            }
        }
        let _ = sink.finish().await;
    });
    while let Ok(Some(frame)) = source.recv().await {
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
