use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use core_ports::{PortError, PortResult, WorkerEndpoint, WorkerIpc, WorkerListener};
use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};

use crate::duplex::{MemDuplex, duplex_pair};

/// A process-wide registry of in-memory worker endpoints.
#[derive(Clone, Debug, Default)]
pub struct MemWorkerIpc(Arc<Mutex<HashMap<WorkerEndpoint, UnboundedSender<MemDuplex>>>>);

#[derive(Debug)]
pub struct MemListener(UnboundedReceiver<MemDuplex>);

impl WorkerIpc for MemWorkerIpc {
    type Stream = MemDuplex;
    type Listener = MemListener;

    async fn listen(&self, endpoint: &WorkerEndpoint) -> PortResult<MemListener> {
        let mut map = self.0.lock().unwrap();
        if map.get(endpoint).is_some_and(|tx| !tx.is_closed()) {
            return Err(PortError::Refused(format!(
                "{} is already in use",
                endpoint.0
            )));
        }
        let (tx, rx) = unbounded();
        map.insert(endpoint.clone(), tx);
        Ok(MemListener(rx))
    }

    async fn connect(&self, endpoint: &WorkerEndpoint) -> PortResult<MemDuplex> {
        let tx = self
            .0
            .lock()
            .unwrap()
            .get(endpoint)
            .cloned()
            .ok_or(PortError::NotFound)?;
        let (mine, theirs) = duplex_pair();
        tx.unbounded_send(theirs).map_err(|_| PortError::NotFound)?;
        Ok(mine)
    }
}

impl WorkerListener for MemListener {
    type Stream = MemDuplex;

    async fn accept(&mut self) -> PortResult<MemDuplex> {
        self.0.next().await.ok_or(PortError::Closed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_ports::Duplex as _;
    use futures::executor::block_on;

    #[test]
    fn mem_ipc_meets_the_contract() {
        block_on(crate::contract::worker_ipc(
            &MemWorkerIpc::default(),
            &WorkerEndpoint("contract".to_owned()),
        ));
    }

    #[test]
    fn connect_reaches_the_listener_and_dead_endpoints_are_not_found() {
        block_on(async {
            let ipc = MemWorkerIpc::default();
            let endpoint = WorkerEndpoint("worker-1".to_owned());
            assert_eq!(
                ipc.connect(&endpoint).await.err(),
                Some(PortError::NotFound)
            );
            let mut listener = ipc.listen(&endpoint).await.unwrap();
            assert!(
                ipc.listen(&endpoint).await.is_err(),
                "endpoint is exclusive"
            );
            let mut client = ipc.connect(&endpoint).await.unwrap();
            let mut server = listener.accept().await.unwrap();
            client.send(b"hi".to_vec()).await.unwrap();
            assert_eq!(server.recv().await.unwrap(), Some(b"hi".to_vec()));
            drop(listener);
            assert_eq!(
                ipc.connect(&endpoint).await.err(),
                Some(PortError::NotFound)
            );
        });
    }
}
