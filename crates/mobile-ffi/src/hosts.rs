//! The phone's light link to a host (design §4, §9): one host at a time,
//! over the Tailnet, showing what the host's welcome says about the others,
//! how the network reaches it, and whether pushes are registered. P7
//! replaces it with `CockpitCore`.
//!
//! Synchronous calls plus one callback interface (design §9): every call
//! returns at once and reports through [`HostListener`].

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use core_ports::{
    Channel, FrameSink as _, FrameSource, PortResult, SplitDuplex as _, Transport as _,
};
use core_schema::codec;
use core_schema::control::{
    Control, KnownPeer, Notice, PathKind, PeerRole, PushRegistration, Reply, Request,
};
use net_tailscale::{COCKPIT_PORT, DialError, DialOptions, LinkConfig, TcpLink};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// How often the round-trip time is reported while linked.
const RTT_EVERY: Duration = Duration::from_secs(5);

/// The request ID of the push registration: the only request this link
/// makes.
const REGISTER: u32 = 1;

#[uniffi::export(callback_interface)]
pub trait HostListener: Send + Sync {
    fn on_event(&self, event: HostEvent);
}

/// Another device the host named in its welcome.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct KnownHost {
    pub id: String,
    pub label: String,
    pub addrs: Vec<String>,
    /// `host` or `relay`.
    pub role: String,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum HostEvent {
    /// Linked to host `host_id`.
    Connected {
        host_id: String,
    },
    /// The other hosts and the push relay of the Tailnet, as the host
    /// knows them; again whenever they change.
    Hosts {
        hosts: Vec<KnownHost>,
    },
    /// How the network reaches this phone from the host: directly, or
    /// through the DERP relay of `relay_region`.
    Path {
        direct: bool,
        relay_region: Option<String>,
    },
    Rtt {
        ms: u32,
    },
    PushRegistered,
    PushRefused {
        reason: String,
    },
    /// The host runs build `peer_build`, which speaks another protocol:
    /// one side needs updating.
    VersionMismatch {
        peer_build: String,
    },
    Disconnected {
        reason: String,
    },
}

struct Linked {
    out: mpsc::UnboundedSender<Control>,
    task: JoinHandle<()>,
}

/// The phone's link to one host.
#[derive(uniffi::Object)]
pub struct HostLink {
    runtime: tokio::runtime::Runtime,
    listener: Arc<dyn HostListener>,
    linked: Mutex<Option<Linked>>,
}

impl std::fmt::Debug for HostLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostLink").finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum HostLinkError {
    #[error("the async runtime cannot start: {reason}")]
    Runtime { reason: String },
    #[error("not linked to a host")]
    NotLinked,
    #[error("{what} must be {len} bytes")]
    BadLength { what: String, len: u32 },
}

fn role_name(role: PeerRole) -> String {
    match role {
        PeerRole::Host => "host",
        PeerRole::Client => "client",
        PeerRole::Relay => "relay",
    }
    .to_owned()
}

fn known(peer: KnownPeer) -> KnownHost {
    KnownHost {
        id: peer.id.to_string(),
        label: peer.label,
        addrs: peer.addrs,
        role: role_name(peer.role),
    }
}

/// What a frame from the host means to the phone, if anything.
fn event_of(frame: Control) -> Option<HostEvent> {
    match frame {
        Control::Notice(Notice::Welcome(welcome)) => Some(HostEvent::Hosts {
            hosts: welcome.hosts.into_iter().map(known).collect(),
        }),
        Control::Notice(Notice::Path(PathKind::Direct)) => Some(HostEvent::Path {
            direct: true,
            relay_region: None,
        }),
        Control::Notice(Notice::Path(PathKind::Relay { region })) => Some(HostEvent::Path {
            direct: false,
            relay_region: Some(region),
        }),
        Control::Reply {
            id: REGISTER,
            body: Reply::Registered,
        } => Some(HostEvent::PushRegistered),
        Control::Reply {
            id: REGISTER,
            body: Reply::Refused(reason),
        } => Some(HostEvent::PushRefused { reason }),
        // Approvals are P7's.
        Control::Notice(_) | Control::Reply { .. } | Control::Request { .. } => None,
    }
}

/// Where `address` (an IP address or a MagicDNS name) is linked to.
async fn resolve(address: &str) -> Result<SocketAddr, String> {
    tokio::net::lookup_host((address, COCKPIT_PORT))
        .await
        .map_err(|e| format!("{address}: {e}"))?
        .next()
        .ok_or_else(|| format!("{address} has no address"))
}

async fn dial(address: &str) -> Result<TcpLink, HostEvent> {
    let disconnected = |reason: String| HostEvent::Disconnected { reason };
    let addr = resolve(address).await.map_err(disconnected)?;
    let options = DialOptions {
        bind: None,
        link: LinkConfig::default(),
    };
    net_tailscale::dial(addr, &options)
        .await
        .map_err(|e| match e {
            DialError::VersionMismatch { peer } => HostEvent::VersionMismatch { peer_build: peer },
            other => disconnected(other.to_string()),
        })
}

/// A stream's frames, read by a task of their own: [`FrameSource::recv`]
/// is not cancel-safe, a channel's is, so a loop that also sends or ticks
/// races this instead. The reader stops once the stream ends or fails
/// (that result is the last item) or when the frames are dropped.
struct Frames {
    rx: mpsc::Receiver<PortResult<Option<Vec<u8>>>>,
    reader: tokio::task::AbortHandle,
}

impl Frames {
    fn read<S: FrameSource + 'static>(mut source: S) -> Self {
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
    async fn recv(&mut self) -> PortResult<Option<Vec<u8>>> {
        self.rx.recv().await.unwrap_or(Ok(None))
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// Carries the link until it ends; why it ended.
async fn run(
    link: TcpLink,
    mut out: mpsc::UnboundedReceiver<Control>,
    listener: &dyn HostListener,
) -> String {
    let (mut sink, source) = match link.take(Channel::Control) {
        Ok(stream) => stream.split(),
        Err(e) => return e.to_string(),
    };
    let mut frames = Frames::read(source);
    let mut rtt = tokio::time::interval(RTT_EVERY);
    loop {
        tokio::select! {
            frame = out.recv() => {
                let Some(frame) = frame else { return "disconnected".to_owned() };
                if let Err(e) = sink.send(codec::encode(&frame)).await {
                    return e.to_string();
                }
            }
            frame = frames.recv() => {
                let frame = match frame {
                    Ok(Some(frame)) => frame,
                    Ok(None) => return "the host ended the link".to_owned(),
                    Err(e) => return format!("{e} ({:?})", link.ended().await),
                };
                match codec::decode::<Control>(&frame) {
                    Ok(frame) => {
                        if let Some(event) = event_of(frame) {
                            listener.on_event(event);
                        }
                    }
                    Err(e) => return format!("the host sent a broken frame: {e}"),
                }
            }
            _ = rtt.tick() => {
                if let Some(rtt) = link.path().rtt {
                    let ms = u32::try_from(rtt.as_millis()).unwrap_or(u32::MAX);
                    listener.on_event(HostEvent::Rtt { ms });
                }
            }
        }
    }
}

#[uniffi::export]
impl HostLink {
    /// # Errors
    /// The async runtime cannot start.
    #[uniffi::constructor]
    pub fn new(listener: Box<dyn HostListener>) -> Result<Arc<Self>, HostLinkError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| HostLinkError::Runtime {
                reason: e.to_string(),
            })?;
        Ok(Arc::new(Self {
            runtime,
            listener: Arc::from(listener),
            linked: Mutex::new(None),
        }))
    }

    /// Links to the host at `address`, an IP address or a MagicDNS name,
    /// dropping any link there was.
    pub fn connect(&self, address: String) {
        self.disconnect();
        let (tx, rx) = mpsc::unbounded_channel();
        let listener = self.listener.clone();
        let task = self.runtime.spawn(async move {
            let link = match dial(&address).await {
                Ok(link) => link,
                Err(event) => return listener.on_event(event),
            };
            listener.on_event(HostEvent::Connected {
                host_id: link.remote().to_string(),
            });
            let reason = run(link, rx, listener.as_ref()).await;
            listener.on_event(HostEvent::Disconnected { reason });
        });
        *self.lock() = Some(Linked { out: tx, task });
    }

    /// Registers this phone's pushes with the linked host.
    ///
    /// # Errors
    /// Not linked, or a key of the wrong length.
    pub fn register_push(
        &self,
        token: String,
        push_key: Vec<u8>,
        kid: Vec<u8>,
    ) -> Result<(), HostLinkError> {
        let bad = |what: &str, len: u32| HostLinkError::BadLength {
            what: what.to_owned(),
            len,
        };
        let registration = PushRegistration {
            token,
            push_key: push_key.try_into().map_err(|_| bad("push_key", 32))?,
            kid: kid.try_into().map_err(|_| bad("kid", 8))?,
        };
        let linked = self.lock();
        let linked = linked.as_ref().ok_or(HostLinkError::NotLinked)?;
        linked
            .out
            .send(Control::Request {
                id: REGISTER,
                body: Request::RegisterPush(registration),
            })
            .map_err(|_| HostLinkError::NotLinked)
    }

    /// Ends the link, if there is one.
    pub fn disconnect(&self) {
        if let Some(linked) = self.lock().take() {
            linked.task.abort();
        }
    }
}

impl HostLink {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Linked>> {
        self.linked.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for HostLink {
    fn drop(&mut self) {
        self.disconnect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_schema::control::PeerWelcome;
    use core_schema::ids::DeviceId;

    #[test]
    fn the_hosts_frames_become_events() {
        let welcome = Control::Notice(Notice::Welcome(PeerWelcome {
            device_id: DeviceId::from_static("h1"),
            hosts: vec![KnownPeer {
                id: DeviceId::from_static("r1"),
                label: "relay".to_owned(),
                addrs: vec!["100.64.0.3".to_owned()],
                role: PeerRole::Relay,
            }],
        }));
        assert_eq!(
            event_of(welcome),
            Some(HostEvent::Hosts {
                hosts: vec![KnownHost {
                    id: "r1".to_owned(),
                    label: "relay".to_owned(),
                    addrs: vec!["100.64.0.3".to_owned()],
                    role: "relay".to_owned(),
                }]
            })
        );
        assert_eq!(
            event_of(Control::Notice(Notice::Path(PathKind::Relay {
                region: "fra".to_owned()
            }))),
            Some(HostEvent::Path {
                direct: false,
                relay_region: Some("fra".to_owned())
            })
        );
        assert_eq!(
            event_of(Control::Reply {
                id: REGISTER,
                body: Reply::Refused("no".to_owned())
            }),
            Some(HostEvent::PushRefused {
                reason: "no".to_owned()
            })
        );
        assert_eq!(
            event_of(Control::Reply {
                id: 9,
                body: Reply::Registered
            }),
            None
        );
    }
}
