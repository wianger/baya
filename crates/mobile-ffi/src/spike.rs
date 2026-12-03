//! The P3 real-device spike (design P3): iroh bound on Android, enrollment
//! of a host with a certificate signed by the Keystore's TEE Ed25519 key
//! through a `UniFFI` callback, a connection whose path and stream
//! continuity are reported while the phone changes networks, and the
//! version-mismatch prompt. P7 replaces it with `CockpitCore`.
//!
//! Synchronous calls plus one callback interface (design §9): every call
//! returns at once and reports through [`SpikeListener`].

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use core_ports::{Channel, Duplex as _, HardwareSigner, PathKind, PortError, PortResult, Rng};
use core_schema::frozen::cert::{AdminCert, DeviceRole, Label};
use core_schema::frozen::crl::Crl;
use core_schema::frozen::hello::{BuildVersion, Chain};
use core_schema::ids::UnixMillis;
use core_schema::net::{EnrollOffer, EnrollTicket};
use futures::StreamExt as _;
use net_iroh::{
    EnrollError, HandshakeError, IrohTransport, Network, Node, NodeConfig, PeerRole, RootKey,
    TrustRing, device_id, issue_device, new_cert_id, ticket_addr, ticket_from_text,
};
use tokio::sync::OnceCell;
use tokio::task::JoinHandle;

/// The Admin's signing key in the Android Keystore.
#[uniffi::export(callback_interface)]
pub trait KeystoreSigner: Send + Sync {
    /// Raw 32-byte Ed25519 public key.
    fn public_key(&self) -> Vec<u8>;
    /// Raw 64-byte Ed25519 signature.
    ///
    /// # Errors
    /// The Keystore refuses or fails.
    fn sign(&self, message: Vec<u8>) -> Result<Vec<u8>, SignerError>;
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum SignerError {
    #[error("Keystore signing failed: {reason}")]
    Failed { reason: String },
}

impl From<uniffi::UnexpectedUniFFICallbackError> for SignerError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Failed { reason: e.reason }
    }
}

#[uniffi::export(callback_interface)]
pub trait SpikeListener: Send + Sync {
    fn on_event(&self, event: SpikeEvent);
}

#[derive(Clone, Debug, uniffi::Enum)]
pub enum SpikeEvent {
    Log {
        line: String,
    },
    Enrolled {
        host_label: String,
    },
    Connected {
        host_label: String,
    },
    Path {
        relay: bool,
        rtt_ms: u32,
        local_scope: bool,
    },
    /// One tick from the host's stream. `gaps` counts missing sequence
    /// numbers; `max_stall_ms` is the longest silence so far.
    Tick {
        seq: u64,
        gaps: u64,
        max_stall_ms: u64,
    },
    Disconnected {
        reason: String,
    },
    /// "Host X runs vY, upgrade both sides."
    VersionMismatch {
        host_label: String,
        host_version: String,
    },
    Failed {
        what: String,
        error: String,
    },
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum SpikeError {
    #[error("{reason}")]
    Setup { reason: String },
}

fn setup(reason: &dyn std::fmt::Display) -> SpikeError {
    SpikeError::Setup {
        reason: reason.to_string(),
    }
}

/// Locks, recovering from poisoning: every critical section here leaves
/// its data consistent.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The OS's secure randomness.
struct OsRng;

impl Rng for OsRng {
    fn fill(&self, buf: &mut [u8]) {
        getrandom::fill(buf).expect("the OS provides randomness");
    }
}

fn now() -> UnixMillis {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    UnixMillis(u64::try_from(ms).unwrap_or(u64::MAX))
}

/// [`HardwareSigner`] over the Kotlin callback; signing runs on a blocking
/// thread because it calls into the JVM.
struct Keystore {
    signer: Arc<dyn KeystoreSigner>,
    public: [u8; 32],
}

impl HardwareSigner for Keystore {
    fn public_key(&self) -> [u8; 32] {
        self.public
    }

    async fn sign(&self, message: &[u8]) -> PortResult<[u8; 64]> {
        let signer = self.signer.clone();
        let message = message.to_vec();
        let signature = tokio::task::spawn_blocking(move || signer.sign(message))
            .await
            .map_err(|e| PortError::Io(e.to_string()))?
            .map_err(|e| PortError::Refused(e.to_string()))?;
        signature
            .try_into()
            .map_err(|_| PortError::Corrupt("Keystore signature is not 64 bytes".to_owned()))
    }
}

struct State {
    listener: Box<dyn SpikeListener>,
    keystore: Keystore,
    root: [u8; 32],
    admin: AdminCert,
    secret: [u8; 32],
    node: OnceCell<Node>,
    host: Mutex<Option<EnrollTicket>>,
    session: Mutex<Option<JoinHandle<()>>>,
}

impl State {
    fn emit(&self, event: SpikeEvent) {
        self.listener.on_event(event);
    }

    fn log(&self, line: impl Into<String>) {
        self.emit(SpikeEvent::Log { line: line.into() });
    }

    fn fail(&self, what: &str, error: &dyn std::fmt::Display) {
        self.emit(SpikeEvent::Failed {
            what: what.to_owned(),
            error: error.to_string(),
        });
    }

    async fn node(&self) -> Result<&Node, net_iroh::NodeError> {
        self.node
            .get_or_try_init(|| async {
                let config = NodeConfig {
                    secret_key: self.secret,
                    chain: Chain::Admin(self.admin.clone()),
                    build_version: build_version(),
                    accept: Vec::new(),
                    network: Network::internet(Vec::new()),
                };
                let ring = TrustRing::new(self.root).expect("our own Root key is valid");
                Node::bind(config, ring).await
            })
            .await
    }
}

fn build_version() -> BuildVersion {
    BuildVersion::new(env!("CARGO_PKG_VERSION")).expect("crate versions are printable")
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

#[derive(uniffi::Object)]
pub struct Spike {
    runtime: tokio::runtime::Runtime,
    state: Arc<State>,
}

impl std::fmt::Debug for Spike {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Spike")
            .field("admin", &self.state.admin.cert_id)
            .finish_non_exhaustive()
    }
}

#[uniffi::export]
impl Spike {
    /// Creates a one-off Trust Ring: a Root generated here and dropped at
    /// once (wiped), and this phone's `AdminCert` binding a fresh transport
    /// key and the Keystore key.
    ///
    /// # Errors
    /// The Keystore key is not a raw Ed25519 key, the label is not valid,
    /// or the runtime cannot start.
    #[uniffi::constructor]
    pub fn new(
        label: &str,
        signer: Box<dyn KeystoreSigner>,
        listener: Box<dyn SpikeListener>,
    ) -> Result<Arc<Self>, SpikeError> {
        let signer: Arc<dyn KeystoreSigner> = signer.into();
        let public: [u8; 32] = signer
            .public_key()
            .try_into()
            .map_err(|_| setup(&"the Keystore public key is not 32 bytes"))?;
        let rng = OsRng;
        let mut secret = [0; 32];
        rng.fill(&mut secret);
        let root = RootKey::generate(&rng);
        let admin = root.issue_admin(
            new_cert_id(&rng),
            now(),
            device_id(&secret).0,
            public,
            Label::new(label).map_err(|e| setup(&e))?,
        );
        let root_public = root.public();
        drop(root);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("cockpit-core")
            .enable_all()
            .build()
            .map_err(|e| setup(&e))?;
        Ok(Arc::new(Self {
            runtime,
            state: Arc::new(State {
                listener,
                keystore: Keystore { signer, public },
                root: root_public,
                admin,
                secret,
                node: OnceCell::new(),
                host: Mutex::new(None),
                session: Mutex::new(None),
            }),
        }))
    }

    /// This Admin's identity, for the diagnostics line.
    #[must_use]
    pub fn identity(&self) -> String {
        format!(
            "admin {} node {} signing {}",
            &hex(&self.state.admin.cert_id.0)[..8],
            &hex(&self.state.admin.node_key)[..8],
            &hex(&self.state.admin.signing_key)[..8]
        )
    }

    /// Enrolls the host behind a scanned ticket: issues its certificate
    /// with the Keystore key and sends it.
    pub fn enroll(&self, ticket: String) {
        let state = self.state.clone();
        self.runtime.spawn(async move {
            let ticket = match ticket_from_text(&ticket) {
                Ok(ticket) => ticket,
                Err(e) => return state.fail("ticket", &e),
            };
            if let Err(e) = enroll(&state, &ticket).await {
                match e {
                    EnrollError::VersionMismatch { peer_version } => {
                        state.emit(SpikeEvent::VersionMismatch {
                            host_label: ticket.label.clone(),
                            host_version: peer_version,
                        });
                    }
                    other => state.fail("enroll", &other),
                }
                return;
            }
            state.emit(SpikeEvent::Enrolled {
                host_label: ticket.label.clone(),
            });
            *lock(&state.host) = Some(ticket);
        });
    }

    /// Connects to the enrolled host and follows its tick stream until the
    /// connection ends.
    pub fn connect(&self) {
        let state = self.state.clone();
        let task = self.runtime.spawn(async move { session(&state).await });
        if let Some(old) = lock(&self.state.session).replace(task) {
            old.abort();
        }
    }

    pub fn disconnect(&self) {
        if let Some(task) = lock(&self.state.session).take() {
            task.abort();
        }
    }

    /// Android's connectivity callback: the default network changed.
    pub fn network_changed(&self) {
        let state = self.state.clone();
        self.runtime.spawn(async move {
            if let Some(node) = state.node.get() {
                node.network_changed().await;
                state.log("network change reported to iroh");
            }
        });
    }
}

async fn enroll(state: &State, ticket: &EnrollTicket) -> Result<(), EnrollError> {
    let rng = OsRng;
    state.log(format!("signing a host certificate for {}", ticket.label));
    let started = Instant::now();
    let host_cert = issue_device(
        &state.keystore,
        &state.admin,
        new_cert_id(&rng),
        DeviceRole::Host,
        now(),
        ticket.host,
        Label::new(&ticket.label).map_err(|e| EnrollError::Ticket(e.to_string()))?,
    )
    .await
    .map_err(|e| EnrollError::Connection(format!("Keystore: {e}")))?;
    state.log(format!(
        "TEE signature verified in {} ms",
        started.elapsed().as_millis()
    ));
    let offer = EnrollOffer {
        token: ticket.token,
        root_key: state.root,
        host_cert: host_cert.encode(),
        crl: Crl::default().encode(),
        issuers: Vec::new(),
    };
    let node = state
        .node()
        .await
        .map_err(|e| EnrollError::Connection(e.to_string()))?;
    node.enroll(ticket, &offer).await
}

async fn session(state: &State) {
    let Some(ticket) = lock(&state.host).clone() else {
        return state.fail("connect", &"enroll a host first");
    };
    let node = match state.node().await {
        Ok(node) => node,
        Err(e) => return state.fail("bind", &e),
    };
    let addr = match ticket_addr(&ticket) {
        Ok(addr) => addr,
        Err(e) => return state.fail("ticket", &e),
    };
    state.log(format!("dialing {}", ticket.label));
    let transport = match node.connect(&addr, &[PeerRole::Host]).await {
        Ok(t) => Arc::new(t),
        Err(HandshakeError::VersionMismatch { peer_version }) => {
            return state.emit(SpikeEvent::VersionMismatch {
                host_label: ticket.label,
                host_version: peer_version,
            });
        }
        Err(e) => return state.fail("connect", &e),
    };
    state.emit(SpikeEvent::Connected {
        host_label: transport.peer().label.clone(),
    });
    let paths = {
        let mut changes = transport.path_changes();
        let listener: &State = state;
        async move {
            while let Some(path) = changes.next().await {
                listener.emit(SpikeEvent::Path {
                    relay: path.kind == PathKind::Relay,
                    rtt_ms: u32::try_from(path.rtt.as_millis()).unwrap_or(u32::MAX),
                    local_scope: path.local_scope,
                });
            }
        }
    };
    let ticks = follow_ticks(state, &transport);
    tokio::join!(paths, ticks);
}

/// Reads the host's ticks: `[seq u64 BE][host time ms u64 BE]`, ten per
/// second, and acknowledges every tenth with `[seq u64 BE]`.
async fn follow_ticks(state: &State, transport: &IrohTransport) {
    use core_ports::Transport as _;
    let mut stream = match transport.accept().await {
        Ok((Channel::Live, stream)) => stream,
        Ok((other, _)) => return state.fail("ticks", &format!("unexpected channel {other:?}")),
        Err(e) => return state.fail("ticks", &e),
    };
    let mut last: Option<u64> = None;
    let mut gaps = 0;
    let mut max_stall = Duration::ZERO;
    let mut previous = Instant::now();
    loop {
        match stream.recv().await {
            Ok(Some(frame)) if frame.len() == 16 => {
                let seq = u64::from_be_bytes(frame[..8].try_into().expect("16 bytes"));
                let now = Instant::now();
                max_stall = max_stall.max(now - previous);
                previous = now;
                if let Some(last) = last {
                    gaps += seq.saturating_sub(last + 1);
                }
                last = Some(seq);
                state.emit(SpikeEvent::Tick {
                    seq,
                    gaps,
                    max_stall_ms: u64::try_from(max_stall.as_millis()).unwrap_or(u64::MAX),
                });
                if seq % 10 == 0 && stream.send(seq.to_be_bytes().to_vec()).await.is_err() {
                    break;
                }
            }
            Ok(Some(_)) => return state.fail("ticks", &"malformed tick"),
            Ok(None) | Err(_) => break,
        }
    }
    let ended = transport.closed().await;
    state.emit(SpikeEvent::Disconnected {
        reason: format!("{ended:?}"),
    });
}
