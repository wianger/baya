//! The client data plane (design §4, §5, §7): for each client's link, Ch1
//! with the live tails of the sessions it watches, Bulk with history pages
//! and blobs, and Ch2 with the host's terminals. The daemon keeps Ch0; this
//! side holds no daemon state and talks to workers, logs, blobs and
//! terminals directly, so a slow client never holds up the daemon.
//!
//! The daemon's [`Handle`](crate::daemon::Handle) hands each client's three
//! channels over as [`Pipe`]s: bounded, so a client that stops reading
//! stops what feeds it, and plain, so nothing here knows the transport.

mod bulk;
pub mod images;
mod live;
pub mod terms;
pub mod vt;

use std::sync::Arc;

use core_ports::{CloseReason, TerminalRuntime, WorkerIpc};
use core_schema::codec;
use core_schema::ids::DeviceId;
use serde::Serialize;
use serde::de::DeserializeOwned;
use store_sqlite::{FileBlobStore, StoreRoot};
use tokio::sync::mpsc;

use crate::daemon::log;

/// Frames a pipe holds in each direction before its writer waits.
pub const PIPE_DEPTH: usize = 16;

/// One channel of a client's link, as frames.
#[derive(Debug)]
pub struct Pipe {
    pub tx: mpsc::Sender<Vec<u8>>,
    pub rx: mpsc::Receiver<Vec<u8>>,
}

impl Pipe {
    /// The next frame, decoded; `None` once the channel ended.
    ///
    /// # Errors
    /// The frame is not a `T`.
    async fn recv<T: DeserializeOwned>(&mut self) -> Result<Option<T>, String> {
        match self.rx.recv().await {
            Some(frame) => codec::decode(&frame).map(Some).map_err(|e| e.to_string()),
            None => Ok(None),
        }
    }
}

/// Sends `frame` on a pipe's sending side: false once the channel ended.
async fn send(tx: &mpsc::Sender<Vec<u8>>, frame: &impl Serialize) -> bool {
    tx.send(codec::encode(frame)).await.is_ok()
}

/// A client's link, past Ch0.
pub struct ClientLink {
    pub device: DeviceId,
    pub live: Pipe,
    pub terminal: Pipe,
    pub bulk: Pipe,
    /// Ends the whole link, the peer told why.
    pub close: Box<dyn Fn(CloseReason) + Send + Sync>,
}

impl std::fmt::Debug for ClientLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientLink")
            .field("device", &self.device)
            .finish_non_exhaustive()
    }
}

/// What serves a client's link; installed on the daemon's handle.
pub type Serve = Arc<dyn Fn(ClientLink) + Send + Sync>;

/// The data plane of one host.
pub struct Front<I, R: TerminalRuntime> {
    ipc: I,
    root: StoreRoot,
    blobs: Arc<FileBlobStore>,
    terms: terms::Terms<R>,
}

impl<I, R> Front<I, R>
where
    I: WorkerIpc + Clone + Send + Sync + 'static,
    I::Stream: 'static,
    R: TerminalRuntime + 'static,
    R::Attachment: 'static,
    R::Events: 'static,
{
    /// Serves workers through `ipc`, logs and blobs under `root`, and the
    /// terminals of `runtime`, each rendered by an engine of `engines`.
    pub fn new(ipc: I, root: StoreRoot, runtime: R, engines: vt::Engines) -> Arc<Self> {
        let blobs = Arc::new(FileBlobStore::new(root.blobs_dir()));
        let terms =
            terms::Terms::start(runtime, engines, root.path().to_string_lossy().into_owned());
        Arc::new(Self {
            ipc,
            root,
            blobs,
            terms,
        })
    }

    /// The [`Serve`] to install on the daemon's handle.
    pub fn serve(self: &Arc<Self>) -> Serve {
        let front = self.clone();
        Arc::new(move |link| front.clone().link(link))
    }

    fn link(self: Arc<Self>, link: ClientLink) {
        let ClientLink {
            device,
            live,
            terminal,
            bulk,
            close,
        } = link;
        let close: Arc<dyn Fn(CloseReason) + Send + Sync> = Arc::from(close);
        let broke = move |what: &str, why: String| {
            log(&format!("{device}'s {what} broke the protocol: {why}"));
            close(CloseReason::Protocol);
        };
        let broke = Arc::new(broke);
        let workers = self.root.path().join("run").join("workers");
        {
            let (ipc, broke) = (self.ipc.clone(), broke.clone());
            tokio::spawn(async move {
                if let Err(why) = live::serve(ipc, workers, live).await {
                    broke("Ch1", why);
                }
            });
        }
        {
            let (root, blobs, broke) = (self.root.clone(), self.blobs.clone(), broke.clone());
            let terms = self.terms.clone();
            tokio::spawn(async move {
                if let Err(why) = bulk::serve(&root, &blobs, &terms, bulk).await {
                    broke("Bulk", why);
                }
            });
        }
        let terms = self.terms.clone();
        tokio::spawn(async move {
            if let Err(why) = terms.serve(terminal).await {
                broke("Ch2", why);
            }
        });
    }
}

impl<I, R: TerminalRuntime> std::fmt::Debug for Front<I, R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Front")
            .field("root", &self.root.path())
            .finish_non_exhaustive()
    }
}
