//! Who a node of the Tailnet is to Collie (design §4): the only place a
//! stable node ID becomes a [`DeviceId`] and Tailscale identity becomes a
//! [`PeerRole`].

use std::net::IpAddr;

use core_schema::control::PeerRole;
use core_schema::ids::DeviceId;

use crate::localapi::{PeerStatus, WhoIsNode};

/// Who is who on the Tailnet, and where tailscaled answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailnetConfig {
    /// Tailnet user IDs whose untagged devices are clients.
    pub users: Vec<i64>,
    /// Marks the Collie hosts.
    pub host_tag: String,
    /// tailscaled's LocalAPI: a socket path on Unix, a pipe name on Windows.
    pub localapi: String,
}

/// A node of the Tailnet in a Collie role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peer {
    pub id: DeviceId,
    pub role: PeerRole,
    /// Its MagicDNS name without the Tailnet's domain: `desk`.
    pub label: String,
    pub addrs: Vec<IpAddr>,
}

/// What a node is, as the LocalAPI says.
pub(crate) struct NodeFacts<'a> {
    pub(crate) tags: &'a [String],
    pub(crate) user: i64,
    pub(crate) shared_in: bool,
    pub(crate) expired: bool,
}

impl TailnetConfig {
    /// The role `node` plays, or `None` when it plays none: shared in from
    /// another Tailnet, expired, tagged but not as a host, or an untagged
    /// device of a user not listed.
    pub(crate) fn role(&self, node: &NodeFacts<'_>) -> Option<PeerRole> {
        if node.shared_in || node.expired {
            return None;
        }
        if node.tags.contains(&self.host_tag) {
            Some(PeerRole::Host)
        } else if node.tags.is_empty() && self.users.contains(&node.user) {
            Some(PeerRole::Client)
        } else {
            None
        }
    }

    pub(crate) fn peer_of_status(&self, status: &PeerStatus) -> Option<Peer> {
        let tags = status.tags.as_deref().unwrap_or_default();
        let role = self.role(&NodeFacts {
            tags,
            user: status.user_id,
            shared_in: status.sharee_node,
            expired: status.expired,
        })?;
        Some(Peer {
            id: device_id(&status.id)?,
            role,
            label: short_name(&status.dns_name, &status.host_name),
            addrs: status.tailscale_ips.clone().unwrap_or_default(),
        })
    }

    pub(crate) fn peer_of_whois(&self, node: &WhoIsNode) -> Option<Peer> {
        let tags = node.tags.as_deref().unwrap_or_default();
        let role = self.role(&NodeFacts {
            tags,
            user: node.user,
            shared_in: node.sharer != 0,
            expired: node.expired,
        })?;
        Some(Peer {
            id: device_id(&node.stable_id)?,
            role,
            label: short_name(&node.name, ""),
            addrs: node
                .addresses
                .iter()
                .filter_map(|a| a.split('/').next()?.parse().ok())
                .collect(),
        })
    }
}

/// A node's MagicDNS name without the Tailnet's domain: what the
/// Tailnet's devices reach it by. Tailscale renames a node whose host name
/// another node has (`desk-1`), so the host name is only the fallback for
/// a node without one.
pub(crate) fn short_name(dns_name: &str, host_name: &str) -> String {
    match dns_name.split('.').next() {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ => host_name.to_owned(),
    }
}

/// The [`DeviceId`] of a stable node ID; `None` for one that cannot be.
pub(crate) fn device_id(stable_id: &str) -> Option<DeviceId> {
    DeviceId::new(stable_id).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// User 1, hosts tagged as by default.
    fn config() -> TailnetConfig {
        TailnetConfig {
            users: vec![1],
            host_tag: "tag:collie-host".to_owned(),
            localapi: crate::default_endpoint(),
        }
    }

    #[test]
    fn roles_follow_tags_and_users() {
        let c = config();
        assert_eq!(c.host_tag, "tag:collie-host");
        let host = ["tag:collie-host".to_owned()];
        let other = ["tag:server".to_owned()];
        let facts = |tags, user, shared_in, expired| NodeFacts {
            tags,
            user,
            shared_in,
            expired,
        };
        assert_eq!(
            c.role(&facts(&host, 99, false, false)),
            Some(PeerRole::Host)
        );
        assert_eq!(c.role(&facts(&[], 1, false, false)), Some(PeerRole::Client));
        assert_eq!(c.role(&facts(&[], 2, false, false)), None, "another user");
        assert_eq!(c.role(&facts(&other, 1, false, false)), None, "other tag");
        assert_eq!(c.role(&facts(&host, 1, true, false)), None, "shared in");
        assert_eq!(c.role(&facts(&[], 1, true, false)), None, "shared in");
        assert_eq!(c.role(&facts(&host, 1, false, true)), None, "expired");
    }

    #[test]
    fn whois_nodes_map_to_peers() {
        let node = WhoIsNode {
            stable_id: "nPhone1CNTRL".to_owned(),
            name: "pixel.tail1234.ts.net.".to_owned(),
            user: 1,
            addresses: vec![
                "100.64.0.2/32".to_owned(),
                "fd7a:115c:a1e0::2/128".to_owned(),
            ],
            ..WhoIsNode::default()
        };
        let peer = config().peer_of_whois(&node).unwrap();
        assert_eq!(peer.id.as_str(), "nPhone1CNTRL");
        assert_eq!(
            (peer.role, peer.label.as_str()),
            (PeerRole::Client, "pixel")
        );
        assert_eq!(peer.addrs.len(), 2);
        let shared = WhoIsNode {
            sharer: 5,
            ..node.clone()
        };
        assert_eq!(config().peer_of_whois(&shared), None);
        let odd = WhoIsNode {
            stable_id: "not a stable id".to_owned(),
            ..node
        };
        assert_eq!(config().peer_of_whois(&odd), None);
    }

    #[test]
    fn a_node_is_called_what_its_name_resolves_as() {
        // Tailscale named the second "desk" desk-1: both routes say so.
        let status = PeerStatus {
            id: "nDesk2CNTRL".to_owned(),
            host_name: "desk".to_owned(),
            dns_name: "desk-1.tail1234.ts.net.".to_owned(),
            tags: Some(vec!["tag:collie-host".to_owned()]),
            ..PeerStatus::default()
        };
        let whois = WhoIsNode {
            stable_id: "nDesk2CNTRL".to_owned(),
            name: "desk-1.tail1234.ts.net.".to_owned(),
            tags: Some(vec!["tag:collie-host".to_owned()]),
            ..WhoIsNode::default()
        };
        assert_eq!(config().peer_of_status(&status).unwrap().label, "desk-1");
        assert_eq!(config().peer_of_whois(&whois).unwrap().label, "desk-1");
        // Without MagicDNS, the host name.
        let plain = PeerStatus {
            dns_name: String::new(),
            ..status
        };
        assert_eq!(config().peer_of_status(&plain).unwrap().label, "desk");
    }
}
