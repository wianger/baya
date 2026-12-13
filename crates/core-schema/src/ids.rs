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
    /// BLAKE3 of a terminal image's width and height (little-endian u32s),
    /// pixel format and pixels: the same picture has the same key on any
    /// host and in any terminal.
    ImageKey,
    32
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
byte_id!(
    /// Random identifier of a parallel run, chosen by the client that asks
    /// for it: asking again with the same one is safe.
    RunId,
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

/// Most bytes in a [`DeviceId`].
pub const MAX_DEVICE_ID_LEN: usize = 64;

/// A device, as the network underneath names it: an opaque, canonical
/// identifier of 1 to [`MAX_DEVICE_ID_LEN`] ASCII letters, digits, `-`,
/// `_` and `.`. Checked when built and when decoded; this layer does not
/// know or care where the name comes from.
///
/// Held inline, so it stays `Copy`. Orders like its text.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId {
    // Zero padded: comparing the padded bytes first orders like the text.
    bytes: [u8; MAX_DEVICE_ID_LEN],
    len: u8,
}

/// The text is not a valid [`DeviceId`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid device ID {0:?}: 1 to 64 ASCII letters, digits, '-', '_' or '.'")]
pub struct InvalidDeviceId(pub String);

impl DeviceId {
    /// # Errors
    /// Empty, too long, or a character outside the allowed set.
    pub fn new(id: &str) -> Result<Self, InvalidDeviceId> {
        let valid = (1..=MAX_DEVICE_ID_LEN).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
        if !valid {
            return Err(InvalidDeviceId(id.to_owned()));
        }
        let mut bytes = [0; MAX_DEVICE_ID_LEN];
        bytes[..id.len()].copy_from_slice(id.as_bytes());
        #[expect(clippy::cast_possible_truncation, reason = "at most 64")]
        Ok(Self {
            bytes,
            len: id.len() as u8,
        })
    }

    /// A fixed ID, checked at compile time where it is a constant.
    ///
    /// # Panics
    /// `id` is not a valid ID.
    #[must_use]
    pub const fn from_static(id: &'static str) -> Self {
        let src = id.as_bytes();
        assert!(
            !src.is_empty() && src.len() <= MAX_DEVICE_ID_LEN,
            "a device ID is 1 to 64 bytes"
        );
        let mut bytes = [0; MAX_DEVICE_ID_LEN];
        let mut i = 0;
        while i < src.len() {
            let b = src[i];
            assert!(
                b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.',
                "a device ID is ASCII letters, digits, '-', '_' and '.'"
            );
            bytes[i] = b;
            i += 1;
        }
        #[expect(clippy::cast_possible_truncation, reason = "at most 64")]
        Self {
            bytes,
            len: src.len() as u8,
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        let bytes = &self.bytes[..usize::from(self.len)];
        // Checked to be ASCII when built.
        core::str::from_utf8(bytes).unwrap_or_default()
    }
}

impl core::fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "DeviceId({})", self.as_str())
    }
}

impl core::fmt::Display for DeviceId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl core::str::FromStr for DeviceId {
    type Err = InvalidDeviceId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl Serialize for DeviceId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_newtype_struct("DeviceId", self.as_str())
    }
}

impl<'de> Deserialize<'de> for DeviceId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename = "DeviceId")]
        struct Text(String);
        let Text(text) = Text::deserialize(deserializer)?;
        Self::new(&text).map_err(serde::de::Error::custom)
    }
}

impl Schema for DeviceId {
    const SCHEMA: &'static postcard_schema::schema::NamedType =
        &postcard_schema::schema::NamedType {
            name: "DeviceId",
            ty: &postcard_schema::schema::DataModelType::NewtypeStruct(<String as Schema>::SCHEMA),
        };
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
    /// A terminal the agent reports on (its own in ACP v2, one Collie runs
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
    use super::{DeviceId, SessionId};

    #[test]
    fn device_ids_are_checked_and_round_trip() {
        let id = DeviceId::new("nAbc123-x_y.z").unwrap();
        assert_eq!(id.as_str(), "nAbc123-x_y.z");
        let bytes = postcard::to_allocvec(&id).unwrap();
        assert_eq!(bytes[0] as usize, id.as_str().len(), "a plain string");
        assert_eq!(postcard::from_bytes::<DeviceId>(&bytes).unwrap(), id);
        for bad in ["", "has space", "ünicode", &"x".repeat(65)] {
            assert!(DeviceId::new(bad).is_err(), "{bad:?}");
            let encoded = postcard::to_allocvec(&bad.to_owned()).unwrap();
            assert!(
                postcard::from_bytes::<DeviceId>(&encoded).is_err(),
                "{bad:?}"
            );
        }
        assert!(DeviceId::new(&"x".repeat(64)).is_ok());
        let fixed = const { DeviceId::from_static("nHost1CNTRL") };
        assert_eq!(fixed, DeviceId::new("nHost1CNTRL").unwrap());
        assert!(DeviceId::new("a").unwrap() < DeviceId::new("ab").unwrap());
        assert!(DeviceId::new("ab").unwrap() < DeviceId::new("b").unwrap());
    }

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
