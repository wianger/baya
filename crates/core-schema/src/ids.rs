//! Identifiers. All of them are plain values; anything random or time-based
//! is produced by the caller and passed in.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

macro_rules! byte_id {
    ($(#[$doc:meta])* $name:ident, $len:literal) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
        pub struct $name(pub [u8; $len]);

        impl core::fmt::Debug for $name {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                write!(f, concat!(stringify!($name), "("))?;
                for b in &self.0 {
                    write!(f, "{b:02x}")?;
                }
                write!(f, ")")
            }
        }
    };
}

byte_id!(
    /// Ed25519 public key of a device: also its iroh node ID.
    DeviceId,
    32
);
byte_id!(
    /// UUID version 7 of a session, built by the caller with [`SessionId::from_v7`].
    SessionId,
    16
);
byte_id!(
    /// BLAKE3 of a blob's uncompressed bytes, independent of the zstd level.
    BlobHash,
    32
);
byte_id!(
    /// 128-bit random certificate identifier. Zero is reserved for the Root.
    CertId,
    16
);
byte_id!(
    /// Random identifier of an approval request.
    RequestId,
    16
);
byte_id!(
    /// Random identifier of a queued prompt.
    PromptId,
    16
);

impl SessionId {
    /// Builds a UUID version 7 (RFC 9562) from a Unix time in milliseconds and 74
    /// random bits taken from `random` (the version and variant bits are
    /// overwritten).
    #[must_use]
    pub const fn from_v7(unix_ms: u64, random: [u8; 10]) -> Self {
        let ms = unix_ms.to_be_bytes();
        Self([
            ms[2],
            ms[3],
            ms[4],
            ms[5],
            ms[6],
            ms[7],
            0x70 | (random[0] & 0x0f),
            random[1],
            0x80 | (random[2] & 0x3f),
            random[3],
            random[4],
            random[5],
            random[6],
            random[7],
            random[8],
            random[9],
        ])
    }

    /// The millisecond timestamp embedded in the UUID version 7.
    #[must_use]
    pub const fn unix_ms(&self) -> u64 {
        let b = self.0;
        u64::from_be_bytes([0, 0, b[0], b[1], b[2], b[3], b[4], b[5]])
    }
}

impl CertId {
    /// The issuer ID that names the Root key in a CRL entry.
    pub const ROOT: Self = Self([0; 16]);
}

macro_rules! number_id {
    ($(#[$doc:meta])* $name:ident($ty:ty)) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
        pub struct $name(pub $ty);
    };
}

number_id!(
    /// Turn number within a session, strictly increasing.
    TurnId(u32)
);
number_id!(
    /// Approval fence. Bumped at worker start and at every turn switch; a
    /// decision for an older epoch is stale.
    FenceEpoch(u32)
);
number_id!(
    /// Per-session sequence number assigned by the session's only writer.
    Seq(u64)
);
number_id!(
    /// Block index within a message.
    BlockId(u32)
);
number_id!(
    /// Terminal identifier within a host.
    TermId(u32)
);
number_id!(
    /// Index into a terminal's style table.
    StyleId(u16)
);
number_id!(
    /// Wall-clock time, milliseconds since the Unix epoch, supplied by a `Clock`.
    UnixMillis(u64)
);

macro_rules! text_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
        pub struct $name(pub String);
    };
}

text_id!(
    /// Message identifier: the agent's own for agent messages, assigned by the
    /// worker for user messages.
    MessageId
);
text_id!(
    /// Tool call identifier assigned by the agent.
    ToolCallId
);
text_id!(
    /// A subagent: the session ID the agent gave its child session.
    SubagentId
);
text_id!(
    /// Plan identifier assigned by the agent (v1 agents without one share a
    /// single plan).
    PlanId
);
text_id!(
    /// A terminal the agent reports on (its own in ACP v2, one Cockpit runs
    /// for it in v1).
    AgentTermId
);
text_id!(
    /// Context compaction identifier assigned by the agent.
    CompactionId
);
number_id!(
    /// Worker-assigned identifier of a notice, unique within a session.
    NoticeId(u64)
);

#[cfg(test)]
mod tests {
    use super::SessionId;

    #[test]
    fn uuid_v7_layout() {
        let id = SessionId::from_v7(0x0123_4567_89ab, [0xff; 10]);
        assert_eq!(id.unix_ms(), 0x0123_4567_89ab);
        assert_eq!(id.0[6] >> 4, 7, "version");
        assert_eq!(id.0[8] >> 6, 0b10, "variant");
        assert!(
            SessionId::from_v7(1, [0; 10]) < SessionId::from_v7(2, [0xff; 10]),
            "time ordered"
        );
    }
}
