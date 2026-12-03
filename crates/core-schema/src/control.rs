//! Ch0, the control channel (design §4, §6): one long stream per
//! connection, opened by the side that dialed, carrying [`Control`] frames
//! both ways.
//!
//! - Between a host and its clients: approvals and their cancellation,
//!   resolutions, push registrations, CRL and `PeerDirectory` gossip.
//! - Between two hosts of one Trust Ring: the same gossip, session
//!   collaboration (§6) on behalf of an agent, and the probes of the
//!   edge-chasing deadlock detection.
//!
//! A [`Request`] is answered by exactly one [`Reply`] with its ID; a
//! [`Notice`] is never answered.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::collab::{SessionRef, SessionRequest, SpawnBudget};
use crate::event::{ApprovalContext, Decision};
use crate::ids::{DeviceId, FenceEpoch, RequestId, SessionId, UnixMillis};
use crate::worker::CoordOutcome;

/// Most hops a probe travels before it is taken for "no cycle".
pub const PROBE_HOPS: u8 = 16;

/// An Ed25519 signature, in two halves (serde arrays end at 32).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Signature(pub [u8; 32], pub [u8; 32]);

impl Signature {
    #[must_use]
    pub fn from_bytes(bytes: [u8; 64]) -> Self {
        let mut r = [0; 32];
        let mut s = [0; 32];
        r.copy_from_slice(&bytes[..32]);
        s.copy_from_slice(&bytes[32..]);
        Self(r, s)
    }

    #[must_use]
    pub fn to_bytes(&self) -> [u8; 64] {
        let mut bytes = [0; 64];
        bytes[..32].copy_from_slice(&self.0);
        bytes[32..].copy_from_slice(&self.1);
        bytes
    }
}

/// One Ch0 frame.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Control {
    Request { id: u32, body: Request },
    Reply { id: u32, body: Reply },
    Notice(Notice),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Request {
    /// A client decides an approval of one of the host's sessions.
    Resolve {
        session: SessionId,
        request_id: RequestId,
        fence_epoch: FenceEpoch,
        decision: Decision,
    },
    /// A client asks for pushes; replaces its earlier registration.
    RegisterPush(PushRegistration),
    /// A host carries out a session primitive for an agent on another
    /// host: `caller` asked, within the tree `budget.root` names.
    Session {
        caller: SessionRef,
        budget: SpawnBudget,
        request: SessionRequest,
    },
    /// A host follows a wait edge into this host (design §6).
    Probe(Probe),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Reply {
    /// The decision took effect.
    Resolved,
    /// The approval was decided already, or its fence epoch has passed.
    Stale,
    Registered,
    /// What the session primitive came to.
    Session(CoordOutcome),
    Probed(Probed),
    /// The request cannot be carried out here, and why.
    Refused(String),
}

/// What a host tells its peers without being asked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Notice {
    /// An approval waits for a decision, sent to every client when asked
    /// and to each that connects while it waits.
    Approval(PendingApproval),
    /// An approval no longer needs deciding: decided elsewhere, expired or
    /// withdrawn.
    Cancel {
        host: DeviceId,
        request_id: RequestId,
    },
    /// The sender's merged CRL, and the `AdminCert`s (frozen format) that
    /// signed its entries.
    Crl { crl: Vec<u8>, issuers: Vec<Vec<u8>> },
    /// `PeerDirectory` gossip: the newest card the sender has of each
    /// host.
    Cards(Vec<SignedHostCard>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct PendingApproval {
    pub host: DeviceId,
    pub session: SessionId,
    pub request_id: RequestId,
    pub fence_epoch: FenceEpoch,
    pub context: ApprovalContext,
}

/// A client's push registration (design §6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct PushRegistration {
    /// The FCM token.
    pub token: String,
    /// X25519 public key the pushes are sealed to.
    pub push_key: [u8; 32],
    /// Names `push_key` in each push.
    pub kid: [u8; 8],
    /// The client's device key over [`PushRegistration::signed_bytes`].
    pub binding: Signature,
}

impl PushRegistration {
    /// What the binding signs: the device, the token and the key.
    #[must_use]
    pub fn signed_bytes(
        device: &DeviceId,
        token: &str,
        push_key: &[u8; 32],
        kid: &[u8; 8],
    ) -> Vec<u8> {
        let mut bytes = b"cockpit-push-binding-v1".to_vec();
        bytes.extend_from_slice(&device.0);
        bytes.extend_from_slice(push_key);
        bytes.extend_from_slice(kid);
        bytes.extend_from_slice(token.as_bytes());
        bytes
    }
}

/// A host as the `PeerDirectory` knows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct HostCard {
    pub host: DeviceId,
    pub label: String,
    /// Relay URLs it is reachable through.
    pub relays: Vec<String>,
    /// Direct socket addresses, as `ip:port`.
    pub direct: Vec<String>,
    /// The names of its repository aliases; never their paths.
    pub repos: Vec<String>,
    pub updated_at: UnixMillis,
}

/// A [`HostCard`] signed by its host, with the host's chain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct SignedHostCard {
    pub card: HostCard,
    /// The issuing `AdminCert`, then the host's `DeviceCert` (frozen).
    pub admin_cert: Vec<u8>,
    pub host_cert: Vec<u8>,
    /// The host's key over [`HostCard::signed_bytes`].
    pub signature: Signature,
}

impl HostCard {
    /// What its host signs.
    #[must_use]
    pub fn signed_bytes(&self) -> Vec<u8> {
        let mut bytes = b"cockpit-host-card-v1".to_vec();
        bytes.extend_from_slice(&crate::codec::encode(self));
        bytes
    }
}

/// A probe of the edge-chasing deadlock detection: `origin` waits, and the
/// chain of waits from it has reached `target` on the receiving host by
/// way of `path`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Probe {
    pub origin: SessionRef,
    pub target: SessionRef,
    /// Every session the chain went through, `origin` first.
    pub path: Vec<SessionRef>,
    pub hops_left: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Probed {
    /// The chain comes back to the origin: the cycle, origin first and
    /// last.
    Cycle(Vec<SessionRef>),
    /// No cycle found, or the search gave up (hops, time): never a false
    /// deadlock.
    Clear,
}

/// The plaintext of a push (design §6), sealed to the device's push key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum PushMessage {
    Approval {
        approval: PendingApproval,
        /// Seconds left when sent: the phone's deadline is its monotonic
        /// clock at receipt plus these, never its wall clock.
        ttl_secs: u32,
    },
    Cancel {
        host: DeviceId,
        request_id: RequestId,
    },
}
