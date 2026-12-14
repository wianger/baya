//! The phone's links to hosts: one dial loop per target (an address the
//! user added, or a host another host told about), and for each link a
//! reader and a writer per channel. Nothing races a frame read: readers
//! only read, writers only write.

use std::sync::Arc;
use std::time::Duration;

use core_ports::{
    Channel, CloseReason, FrameSink as _, FrameSource as _, PathInfo, PortError, SplitDuplex,
    Transport,
};
use core_schema::bulk::{BulkDown, BulkUp};
use core_schema::codec;
use core_schema::control::Control;
use core_schema::ids::DeviceId;
use core_schema::live::{LiveDown, LiveUp};
use core_schema::term::{TermDown, TermUp};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::{mpsc, oneshot, watch};

use super::{Dialer, Msg, Target, log};

/// The first and the longest wait before dialing again.
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// How often the round trip is read while linked.
const RTT_EVERY: Duration = Duration::from_secs(5);

/// What a host sends, by channel.
#[derive(Debug)]
pub(crate) enum Down {
    Control(Box<Control>),
    Live(LiveDown),
    Term(TermDown),
    Bulk(BulkDown),
}

/// How the engine reaches a linked host.
pub(crate) struct Linked {
    pub(crate) control: mpsc::UnboundedSender<Control>,
    pub(crate) live: mpsc::UnboundedSender<LiveUp>,
    pub(crate) term: mpsc::UnboundedSender<TermUp>,
    pub(crate) bulk: mpsc::UnboundedSender<BulkUp>,
    pub(crate) close: Box<dyn Fn(CloseReason) + Send + Sync>,
    pub(crate) pace: Box<dyn Fn(Option<Duration>) + Send + Sync>,
}

impl std::fmt::Debug for Linked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Linked").finish_non_exhaustive()
    }
}

/// The engine's word on a new link.
#[derive(Debug)]
pub(crate) enum Verdict {
    Keep,
    /// The host is linked already: wait until that link ends.
    Duplicate(oneshot::Receiver<()>),
    /// The target is gone.
    Drop,
}

/// Dials `target` until the engine lets go of it, keeping a link up
/// whenever the host can be reached.
pub(crate) async fn follow<D: Dialer>(
    dialer: Arc<D>,
    target: Target,
    msgs: mpsc::UnboundedSender<Msg>,
) {
    let mut retry = RETRY_FIRST;
    loop {
        let link = match dialer.dial(target.address()).await {
            Ok(link) => link,
            Err(failure) => {
                let _ = msgs.send(Msg::DialFailed {
                    target: target.clone(),
                    failure,
                });
                tokio::time::sleep(retry).await;
                retry = (retry * 2).min(RETRY_MAX);
                continue;
            }
        };
        retry = RETRY_FIRST;
        let link = Arc::new(link);
        let host = link.remote();
        let (decide, verdict) = oneshot::channel();
        let Ok((linked, start)) = open(&link, host, &msgs) else {
            link.close(CloseReason::Protocol);
            tokio::time::sleep(retry).await;
            continue;
        };
        let _ = msgs.send(Msg::Linked {
            target: target.clone(),
            host,
            linked,
            decide,
        });
        match verdict.await {
            // Only now does the host's first frame reach the engine: it has
            // the host by now, so nothing the host says first is lost.
            Ok(Verdict::Keep) => {
                start.send_replace(true);
            }
            Ok(Verdict::Duplicate(free)) => {
                link.close(CloseReason::Normal);
                // Woken when the other link ends; gone with the engine.
                if free.await.is_err() {
                    return;
                }
                continue;
            }
            Ok(Verdict::Drop) | Err(_) => {
                link.close(CloseReason::Normal);
                return;
            }
        }
        let why = watch(&*link, host, &msgs).await;
        let _ = msgs.send(Msg::Unlinked { host, why });
    }
}

/// Reports the round trip until the link ends; why it ended.
async fn watch<T: Transport>(
    link: &T,
    host: DeviceId,
    msgs: &mpsc::UnboundedSender<Msg>,
) -> String {
    let ended = link.ended();
    tokio::pin!(ended);
    let mut rtt = tokio::time::interval(RTT_EVERY);
    loop {
        tokio::select! {
            end = &mut ended => return format!("{end:?}"),
            _ = rtt.tick() => {
                let PathInfo { rtt, .. } = link.path();
                if let Some(rtt) = rtt {
                    let _ = msgs.send(Msg::Rtt { host, rtt });
                }
            }
        }
    }
}

/// Starts the readers and writers of a new link's four channels.
/// The link's four channels. Their readers hold every frame until the
/// returned gate opens, which the caller does once the engine keeps the
/// link: a host speaks first (Welcome, Path, Agents, …) and the engine must
/// know the host before any of it arrives. A link that is not kept drops
/// the gate unopened, and its readers end without a frame.
fn open<T: Transport + 'static>(
    link: &Arc<T>,
    host: DeviceId,
    msgs: &mpsc::UnboundedSender<Msg>,
) -> Result<(Linked, watch::Sender<bool>), PortError> {
    let (start, gate) = watch::channel(false);
    let close = {
        let link = link.clone();
        Arc::new(move |reason| link.close(reason))
    };
    let control = duplex(
        link.take(Channel::Control)?,
        host,
        msgs.clone(),
        close.clone(),
        gate.clone(),
        |c| Down::Control(Box::new(c)),
    );
    let live = duplex(
        link.take(Channel::Live)?,
        host,
        msgs.clone(),
        close.clone(),
        gate.clone(),
        Down::Live,
    );
    let term = duplex(
        link.take(Channel::Terminal)?,
        host,
        msgs.clone(),
        close.clone(),
        gate.clone(),
        Down::Term,
    );
    let bulk = duplex(
        link.take(Channel::Bulk)?,
        host,
        msgs.clone(),
        close.clone(),
        gate.clone(),
        Down::Bulk,
    );
    let pace = {
        let link = link.clone();
        Box::new(move |every| link.pace(every))
    };
    Ok((
        Linked {
            control,
            live,
            term,
            bulk,
            close: Box::new(move |reason| close(reason)),
            pace,
        },
        start,
    ))
}

/// A channel's writer and reader: what the engine sends goes out, what
/// comes in goes to the engine as `down`. A frame that does not decode
/// breaks the protocol and ends the link.
fn duplex<S, U, D>(
    stream: S,
    host: DeviceId,
    msgs: mpsc::UnboundedSender<Msg>,
    close: Arc<dyn Fn(CloseReason) + Send + Sync>,
    mut gate: watch::Receiver<bool>,
    down: fn(D) -> Down,
) -> mpsc::UnboundedSender<U>
where
    S: SplitDuplex + 'static,
    U: Serialize + Send + 'static,
    D: DeserializeOwned + Send + 'static,
{
    let (mut sink, mut source) = stream.split();
    let (tx, mut outbox) = mpsc::unbounded_channel::<U>();
    let refused = close.clone();
    tokio::spawn(async move {
        while let Some(frame) = outbox.recv().await {
            match sink.send(codec::encode(&frame)).await {
                Ok(()) => {}
                Err(PortError::Closed) => return,
                // A frame the link will not carry ends the link, not this
                // stream alone: what waits on it fails as the link goes.
                Err(e) => {
                    log(&format!("{host}: a frame the link would not carry: {e}"));
                    return refused(CloseReason::Protocol);
                }
            }
        }
        let _ = sink.finish().await;
    });
    tokio::spawn(async move {
        if gate.wait_for(|open| *open).await.is_err() {
            return;
        }
        while let Ok(Some(frame)) = source.recv().await {
            match codec::decode::<D>(&frame) {
                Ok(frame) => {
                    if msgs
                        .send(Msg::Down {
                            host,
                            down: down(frame),
                        })
                        .is_err()
                    {
                        return;
                    }
                }
                Err(_) => return close(CloseReason::Protocol),
            }
        }
    });
    tx
}

impl Target {
    fn address(&self) -> &str {
        match self {
            Self::Seed(address) | Self::Known { address, .. } => address,
        }
    }
}

#[cfg(test)]
mod tests {
    use core_ports::Duplex as _;
    use core_schema::control::Notice;
    use testkit::MemTransport;

    use super::*;

    /// The host's side of a link whose host has already spoken on Ch0, as
    /// collied does the moment a link is up.
    async fn spoken() -> (Arc<MemTransport>, MemTransport, DeviceId) {
        let phone = DeviceId::from_static("phone");
        let host = DeviceId::from_static("host");
        let (ours, theirs) =
            MemTransport::pair(phone, host, core_schema::net::LinkKind::ClientHost);
        let mut control = theirs.take(Channel::Control).unwrap();
        let notice = Control::Notice(Notice::Agents(vec!["echo".to_owned()]));
        control.send(codec::encode(&notice)).await.unwrap();
        (Arc::new(ours), theirs, host)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn nothing_the_host_says_reaches_the_engine_before_the_link_is_kept() {
        let (link, _theirs, host) = spoken().await;
        let (msgs, mut inbox) = mpsc::unbounded_channel();
        let (_linked, start) = open(&link, host, &msgs).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            inbox.try_recv().is_err(),
            "a frame came before the engine knew the host"
        );

        start.send_replace(true);
        let first = tokio::time::timeout(Duration::from_secs(5), inbox.recv())
            .await
            .expect("the frame once the link is kept")
            .unwrap();
        let Msg::Down {
            host: from,
            down: Down::Control(control),
        } = first
        else {
            panic!("expected the host's Ch0 frame");
        };
        assert_eq!(from, host);
        assert!(matches!(*control, Control::Notice(Notice::Agents(_))));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_link_that_is_not_kept_delivers_nothing() {
        let (link, _theirs, host) = spoken().await;
        let (msgs, mut inbox) = mpsc::unbounded_channel();
        let (_linked, start) = open(&link, host, &msgs).unwrap();
        drop(start);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(inbox.try_recv().is_err());
    }
}
