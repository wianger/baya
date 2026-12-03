//! Connection-level wire types: what follows the frozen Hello on a
//! connection, and the enrollment exchange.
//!
//! Every stream after the handshake starts with one frame holding its
//! [`Channel`]. Frames are length prefixed (see
//! [`codec::frame_len`](crate::codec::frame_len)). A connection that ends
//! on purpose carries a [`CloseReason`] as its QUIC application error code.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::ids::TermId;

/// ALPN of a Cockpit connection. Never changes: versions are told apart by
/// the Hello, not by the ALPN.
pub const ALPN: &[u8] = b"cockpit";
/// ALPN of the one-shot enrollment of a host by an Admin.
pub const ENROLL_ALPN: &[u8] = b"cockpit-enroll";

/// The kind of a stream, announced in its first frame by the side that
/// opens it (design §4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub enum Channel {
    /// Ch0: control, approvals, CRL gossip, screen start and stop.
    Control,
    /// Ch1-Live: tails of subscribed sessions plus live text.
    Live,
    /// Ch2: one terminal's frames and input.
    Terminal(TermId),
    /// Ch1-Sync: one page of cold history.
    Sync,
    /// One blob pull or upload.
    Blob,
}

impl Channel {
    /// Send priority (design §4): higher is sent first.
    #[must_use]
    pub const fn priority(self) -> i32 {
        match self {
            Self::Control => 3,
            Self::Live | Self::Terminal(_) => 2,
            Self::Sync => 1,
            Self::Blob => 0,
        }
    }
}

/// Why a connection was closed on purpose. The QUIC application error code
/// is [`code`](Self::code), the variant's index, so renaming or reordering
/// variants changes `SCHEMA_HASH`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub enum CloseReason {
    /// Orderly shutdown.
    Normal,
    /// The schema hashes differ; a Reject frame was sent first.
    VersionMismatch,
    /// The certificate chain failed verification.
    Untrusted,
    /// A certificate in the chain was revoked while connected.
    Revoked,
    /// The peer broke the protocol: malformed frames, unknown channels,
    /// handshake timeout.
    Protocol,
}

impl CloseReason {
    const ALL: [Self; 5] = [
        Self::Normal,
        Self::VersionMismatch,
        Self::Untrusted,
        Self::Revoked,
        Self::Protocol,
    ];

    /// Fails to compile when a variant is added, as a reminder to extend
    /// [`ALL`](Self::ALL).
    const fn _all_is_complete(self) {
        match self {
            Self::Normal
            | Self::VersionMismatch
            | Self::Untrusted
            | Self::Revoked
            | Self::Protocol => {}
        }
    }

    #[must_use]
    pub const fn code(self) -> u32 {
        self as u32
    }

    /// `None` for codes this build does not know.
    #[must_use]
    pub fn from_code(code: u64) -> Option<Self> {
        Self::ALL.into_iter().find(|r| u64::from(r.code()) == code)
    }
}

/// What a host shows (as a QR code) while it waits to be enrolled: where to
/// reach it and the one-time token that proves the scanner stood in front
/// of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct EnrollTicket {
    /// The host's transport key: the device key its certificate will bind.
    pub host: [u8; 32],
    /// The host's suggested label, e.g. its hostname.
    pub label: String,
    /// Relay URLs the host is reachable through.
    pub relays: Vec<String>,
    /// Direct socket addresses, as `ip:port`.
    pub direct: Vec<String>,
    pub token: [u8; 32],
}

/// What an Admin sends a host it enrolls, after its Hello on
/// [`ENROLL_ALPN`]. Certificates and the CRL are in their frozen formats.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct EnrollOffer {
    /// The one-time token from the host's enrollment ticket.
    pub token: [u8; 32],
    /// The Root public key: the host's trust anchor from now on.
    pub root_key: [u8; 32],
    /// The host's `DeviceCert`, issued by the enrolling Admin.
    pub host_cert: Vec<u8>,
    /// The current CRL.
    pub crl: Vec<u8>,
    /// The `AdminCert` of every Admin that signed an entry of `crl`.
    pub issuers: Vec<Vec<u8>>,
}

/// The host's answer to an [`EnrollOffer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum EnrollReply {
    Accepted,
    /// The token is wrong or already used.
    BadToken,
    /// The Admin's chain does not verify against the offered Root key, or
    /// the Admin is revoked.
    UntrustedAdmin,
    /// The host certificate is not a host certificate for this host issued
    /// by the enrolling Admin.
    BadHostCert,
    /// The CRL is malformed or holds an entry whose signature does not
    /// verify.
    BadCrl,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_codes_round_trip_and_unknown_codes_are_none() {
        for reason in CloseReason::ALL {
            assert_eq!(CloseReason::from_code(reason.code().into()), Some(reason));
        }
        assert_eq!(CloseReason::from_code(5), None);
        assert_eq!(CloseReason::Revoked.code(), 3);
    }

    #[test]
    fn priorities_follow_the_design() {
        assert!(Channel::Control.priority() > Channel::Live.priority());
        assert_eq!(
            Channel::Live.priority(),
            Channel::Terminal(TermId(1)).priority()
        );
        assert!(Channel::Sync.priority() > Channel::Blob.priority());
    }
}
