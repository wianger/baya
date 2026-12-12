//! Connection-level wire types: what follows the frozen Hello on each of
//! the connections that make up a link between two devices (design §4).
//!
//! A link is a group of exactly four connections, one per [`Channel`]. The
//! dialer opens [`Channel::Control`] first and sends
//! [`ChannelBind::Primary`]; the acceptor answers [`PrimaryReady`] with the
//! group's [`ConnEpoch`]. Each of the other three connections then opens
//! with [`ChannelBind::Secondary`] naming that epoch. The group lives and
//! ends as one.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::ids::DeviceId;

/// One of the four connections of a link.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Schema,
)]
pub enum Channel {
    /// Ch0: control, approvals, discovery, screen start and stop. Also
    /// carries the link's heartbeat.
    Control,
    /// Ch1-Live: tails of subscribed sessions plus live text.
    Live,
    /// Ch2: every terminal's frames and input, each message naming its
    /// terminal.
    Terminal,
    /// Cold history pages and blobs, one request after another.
    Bulk,
}

impl Channel {
    /// Every channel, in the order a link opens them.
    pub const ALL: [Self; 4] = [Self::Control, Self::Live, Self::Terminal, Self::Bulk];

    /// Whether small writes go out at once (`TCP_NODELAY`): everything but
    /// bulk transfers.
    #[must_use]
    pub const fn interactive(self) -> bool {
        !matches!(self, Self::Bulk)
    }
}

/// Identifies a link on the side that accepted it; unique for the life of
/// that process.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Schema,
)]
pub struct ConnEpoch(pub u64);

/// The first frame the dialer sends on each connection of a link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum ChannelBind {
    /// On the [`Channel::Control`] connection: starts a new link.
    Primary,
    /// On each other connection: joins the link the acceptor numbered.
    Secondary {
        conn_epoch: ConnEpoch,
        channel: Channel,
    },
}

/// Who a link joins, which fixes the channels it has. The acceptor decides
/// from the dialer's identity and names it in [`PrimaryReady`]; the dialer
/// opens exactly those.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum LinkKind {
    /// A phone or desktop and a host: every channel.
    ClientHost,
    /// Two hosts: they only collaborate, over [`Channel::Control`].
    HostHost,
}

impl LinkKind {
    /// The link's channels, in the order it opens them; always
    /// [`Channel::Control`] first.
    #[must_use]
    pub const fn channels(self) -> &'static [Channel] {
        match self {
            Self::ClientHost => &Channel::ALL,
            Self::HostHost => &[Channel::Control],
        }
    }

    /// Whether the link has `channel`.
    #[must_use]
    pub fn has(self, channel: Channel) -> bool {
        self.channels().contains(&channel)
    }
}

/// The acceptor's answer to [`ChannelBind::Primary`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct PrimaryReady {
    pub conn_epoch: ConnEpoch,
    /// The acceptor itself: how a dialer that cannot ask the network
    /// learns whom it reached.
    pub acceptor: DeviceId,
    /// The channels to open, from who the dialer is.
    pub kind: LinkKind,
}

/// Why a link was closed on purpose, sent in a close marker before the
/// connections go down. Renaming or reordering variants changes
/// `WIRE_HASH`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub enum CloseReason {
    /// Orderly shutdown.
    Normal,
    /// The schema hashes differ; a Reject frame was sent first.
    VersionMismatch,
    /// The peer is not allowed in, or not in the role it was dialed for.
    Unauthorized,
    /// The peer lost its authorization while connected.
    Removed,
    /// The peer broke the protocol: malformed frames, a bad bind, a group
    /// that did not complete in time.
    Protocol,
}

impl CloseReason {
    const ALL: [Self; 5] = [
        Self::Normal,
        Self::VersionMismatch,
        Self::Unauthorized,
        Self::Removed,
        Self::Protocol,
    ];

    /// Fails to compile when a variant is added, as a reminder to extend
    /// [`ALL`](Self::ALL).
    const fn _all_is_complete(self) {
        match self {
            Self::Normal
            | Self::VersionMismatch
            | Self::Unauthorized
            | Self::Removed
            | Self::Protocol => {}
        }
    }

    /// The one byte that carries the reason.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// `None` for codes this build does not know.
    #[must_use]
    pub fn from_code(code: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.code() == code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_codes_round_trip_and_unknown_codes_are_none() {
        for reason in CloseReason::ALL {
            assert_eq!(CloseReason::from_code(reason.code()), Some(reason));
        }
        assert_eq!(CloseReason::from_code(5), None);
        assert_eq!(CloseReason::Removed.code(), 3);
    }

    #[test]
    fn every_link_starts_with_control_and_hosts_have_nothing_else() {
        for kind in [LinkKind::ClientHost, LinkKind::HostHost] {
            assert_eq!(kind.channels()[0], Channel::Control);
        }
        assert_eq!(LinkKind::HostHost.channels(), [Channel::Control]);
        assert!(!LinkKind::HostHost.has(Channel::Bulk));
        assert_eq!(LinkKind::ClientHost.channels(), Channel::ALL);
    }

    #[test]
    fn only_bulk_is_not_interactive() {
        let interactive: Vec<_> = Channel::ALL
            .into_iter()
            .filter(|c| c.interactive())
            .collect();
        assert_eq!(
            interactive,
            [Channel::Control, Channel::Live, Channel::Terminal]
        );
    }
}
