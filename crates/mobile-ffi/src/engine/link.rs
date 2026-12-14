//! The phone's links to hosts: one dial loop per target (an address the
//! user added, or a host another host told about), and for each link a
//! reader and a writer per channel. Nothing races a frame read: readers
//! only read, writers only write.
//!
//! - Each dial loop has a lifetime of its own, and each link the engine
//!   keeps a number: everything they say carries them, so nothing said of
//!   a loop let go, or a link gone, reaches the engine as if of the one
//!   after it.
//! - A target's addresses are tried in turn, the last that answered first.
//! - A link that ends soon after it was kept counts as a dial that failed:
//!   a host that takes links and drops them is not dialed without pause.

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

use super::{DialFailure, Dialer, Msg, Target, log};

/// The first and the longest wait before dialing again.
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// How long a link must have lasted for the next dial not to wait.
const STABLE: Duration = Duration::from_secs(10);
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
    /// Kept, as link `conn`.
    Keep(u64),
    /// The host is linked already: wait until that link ends.
    Duplicate(oneshot::Receiver<()>),
    /// The target is gone.
    Drop,
}

/// Dials `target` until the engine lets go of it, keeping a link up
/// whenever the host can be reached. `lifetime` is this loop's, told with
/// all it says.
pub(crate) async fn follow<D: Dialer>(
    dialer: Arc<D>,
    target: Target,
    addresses: watch::Receiver<Vec<String>>,
    lifetime: u64,
    msgs: mpsc::UnboundedSender<Msg>,
) {
    let mut retry = RETRY_FIRST;
    let mut last_good = None;
    let backoff = async |retry: &mut Duration| {
        tokio::time::sleep(jittered(*retry)).await;
        *retry = (*retry * 2).min(RETRY_MAX);
    };
    loop {
        let now = addresses.borrow().clone();
        let (link, address) = match dial(&*dialer, &now, &mut last_good).await {
            Ok(reached) => reached,
            Err(failure) => {
                let _ = msgs.send(Msg::DialFailed {
                    target: target.clone(),
                    lifetime,
                    failure,
                });
                backoff(&mut retry).await;
                continue;
            }
        };
        let link = Arc::new(link);
        let host = link.remote();
        let (decide, verdict) = oneshot::channel();
        let Ok((linked, start)) = open(&link, host, &msgs) else {
            link.close(CloseReason::Protocol);
            backoff(&mut retry).await;
            continue;
        };
        let _ = msgs.send(Msg::Linked {
            target: target.clone(),
            lifetime,
            address,
            host,
            linked,
            decide,
        });
        let conn = match verdict.await {
            // Only now does the host's first frame reach the engine: it has
            // the host by now, so nothing the host says first is lost.
            Ok(Verdict::Keep(conn)) => {
                start.send_replace(Some(conn));
                conn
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
        };
        let kept = tokio::time::Instant::now();
        let why = watch(&*link, (host, conn), &msgs).await;
        let _ = msgs.send(Msg::Unlinked { host, conn, why });
        if kept.elapsed() < STABLE {
            backoff(&mut retry).await;
        } else {
            retry = RETRY_FIRST;
        }
    }
}

/// Links to the first of `addresses` that answers, from the one that last
/// did (`last_good`, kept up to date), and the address. A host of another
/// build answers for all of them.
async fn dial<D: Dialer>(
    dialer: &D,
    addresses: &[String],
    last_good: &mut Option<String>,
) -> Result<(D::Link, String), DialFailure> {
    let good = last_good.as_ref();
    let order = addresses
        .iter()
        .filter(|a| Some(*a) == good)
        .chain(addresses.iter().filter(|a| Some(*a) != good));
    let mut failed = Vec::new();
    for address in order {
        match dialer.dial(address).await {
            Ok(link) => {
                *last_good = Some(address.clone());
                return Ok((link, address.clone()));
            }
            Err(DialFailure::Failed(why)) => failed.push(why),
            Err(mismatch) => return Err(mismatch),
        }
    }
    Err(DialFailure::Failed(if failed.is_empty() {
        "no address to dial".to_owned()
    } else {
        failed.join("; ")
    }))
}

/// `wait`, give or take a fifth, so phones that lost the same host do not
/// dial it again all at once.
fn jittered(wait: Duration) -> Duration {
    let mut bytes = [0; 2];
    let spread = if getrandom::fill(&mut bytes).is_ok() {
        f64::from(u16::from_le_bytes(bytes)) / f64::from(u16::MAX)
    } else {
        0.5
    };
    wait.mul_f64(0.8 + 0.4 * spread)
}

/// Reports the round trip until the link ends; why it ended.
async fn watch<T: Transport>(
    link: &T,
    (host, conn): (DeviceId, u64),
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
                    let _ = msgs.send(Msg::Rtt { host, conn, rtt });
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
) -> Result<(Linked, watch::Sender<Option<u64>>), PortError> {
    let (start, gate) = watch::channel(None);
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
    mut gate: watch::Receiver<Option<u64>>,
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
        let Ok(conn) = gate
            .wait_for(Option::is_some)
            .await
            .map(|c| c.unwrap_or_default())
        else {
            return;
        };
        while let Ok(Some(frame)) = source.recv().await {
            match codec::decode::<D>(&frame) {
                Ok(frame) => {
                    let down = down(frame);
                    if msgs.send(Msg::Down { host, conn, down }).is_err() {
                        return;
                    }
                }
                Err(_) => return close(CloseReason::Protocol),
            }
        }
    });
    tx
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Mutex;

    use core_ports::Duplex as _;
    use core_schema::control::Notice;
    use core_schema::net::LinkKind;
    use testkit::MemTransport;
    use tokio::time::Instant;

    use super::*;

    const PHONE: DeviceId = DeviceId::from_static("phone");
    const HOST: DeviceId = DeviceId::from_static("host");

    /// Hands the host's end of each link to the test; the addresses in
    /// `down` are not reached. Every address dialed is noted.
    struct Net {
        links: mpsc::UnboundedSender<MemTransport>,
        down: BTreeSet<String>,
        dialed: Mutex<Vec<String>>,
    }

    impl Net {
        fn new(down: &[&str]) -> (Self, mpsc::UnboundedReceiver<MemTransport>) {
            let (links, far) = mpsc::unbounded_channel();
            let down = down.iter().map(|a| (*a).to_owned()).collect();
            let dialed = Mutex::default();
            (
                Self {
                    links,
                    down,
                    dialed,
                },
                far,
            )
        }
    }

    impl Dialer for Net {
        type Link = MemTransport;

        fn dial(
            &self,
            address: &str,
        ) -> impl Future<Output = Result<MemTransport, DialFailure>> + Send {
            self.dialed.lock().unwrap().push(address.to_owned());
            std::future::ready(if self.down.contains(address) {
                Err(DialFailure::Failed(format!("{address} is down")))
            } else {
                let (ours, theirs) = MemTransport::pair(PHONE, HOST, LinkKind::ClientHost);
                let _ = self.links.send(theirs);
                Ok(ours)
            })
        }
    }

    #[tokio::test]
    async fn every_address_is_tried_the_last_that_answered_first() {
        let addresses = ["fd7a::1", "100.64.0.1", "100.64.0.2"].map(str::to_owned);
        let (net, _far) = Net::new(&["fd7a::1"]);
        let mut good = None;
        let (_, first) = dial(&net, &addresses, &mut good).await.unwrap();
        let (_, again) = dial(&net, &addresses, &mut good).await.unwrap();
        assert_eq!(
            (first.as_str(), again.as_str()),
            ("100.64.0.1", "100.64.0.1")
        );
        assert_eq!(
            *net.dialed.lock().unwrap(),
            ["fd7a::1", "100.64.0.1", "100.64.0.1"]
        );

        // None answers: why, for each.
        let (none, _far) = Net::new(&addresses.each_ref().map(String::as_str));
        let Err(DialFailure::Failed(why)) = dial(&none, &addresses, &mut None).await else {
            panic!("dialed an address that is down");
        };
        assert_eq!(why.matches("is down").count(), 3, "{why}");
    }

    async fn next_linked(inbox: &mut mpsc::UnboundedReceiver<Msg>) -> oneshot::Sender<Verdict> {
        loop {
            if let Msg::Linked { decide, .. } = inbox.recv().await.unwrap() {
                return decide;
            }
        }
    }

    async fn next_unlinked(inbox: &mut mpsc::UnboundedReceiver<Msg>) {
        while !matches!(inbox.recv().await.unwrap(), Msg::Unlinked { .. }) {}
    }

    /// A host that takes each link and drops it at once is dialed ever
    /// more slowly; one whose link lasted is dialed again at once.
    #[tokio::test(start_paused = true)]
    async fn a_link_that_ends_soon_after_it_was_kept_is_waited_on_like_a_failed_dial() {
        let (net, mut far) = Net::new(&[]);
        let (msgs, mut inbox) = mpsc::unbounded_channel();
        let (_addresses, watched) = watch::channel(vec!["desk".to_owned()]);
        let target = Target::Seed("desk".to_owned());
        tokio::spawn(follow(Arc::new(net), target, watched, 1, msgs));
        let mut ended = Instant::now();
        let mut waits = Vec::new();
        for conn in 1..=4 {
            let decide = next_linked(&mut inbox).await;
            waits.push(ended.elapsed());
            decide.send(Verdict::Keep(conn)).unwrap();
            let host = far.recv().await.unwrap();
            if conn == 3 {
                tokio::time::sleep(STABLE).await;
            }
            host.close(CloseReason::Normal);
            next_unlinked(&mut inbox).await;
            ended = Instant::now();
        }
        let ms: Vec<u128> = waits.iter().map(Duration::as_millis).collect();
        assert!(ms[0] < 100, "{ms:?}");
        assert!((800..=1200).contains(&ms[1]), "{ms:?}");
        assert!((1600..=2400).contains(&ms[2]), "{ms:?}");
        assert!(ms[3] < 100, "a link that lasted was waited on: {ms:?}");
    }

    /// The host's side of a link whose host has already spoken on Ch0, as
    /// collied does the moment a link is up.
    async fn spoken() -> (Arc<MemTransport>, MemTransport, DeviceId) {
        let phone = DeviceId::from_static("phone");
        let host = DeviceId::from_static("host");
        let (ours, theirs) = MemTransport::pair(phone, host, LinkKind::ClientHost);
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

        start.send_replace(Some(7));
        let first = tokio::time::timeout(Duration::from_secs(5), inbox.recv())
            .await
            .expect("the frame once the link is kept")
            .unwrap();
        let Msg::Down {
            host: from,
            conn: 7,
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
