//! Who a node of the Tailnet is to Cockpit (design §4): the only place a
//! stable node ID becomes a [`DeviceId`] and Tailscale identity becomes a
//! [`PeerRole`].

use std::net::IpAddr;

use core_schema::control::PeerRole;
use core_schema::ids::DeviceId;
use serde::Deserialize;

use crate::localapi::{PeerStatus, WhoIsNode};

/// The `[tailnet]` table of a host's or the push relay's configuration.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TailnetConfig {
    /// Tailnet user IDs whose untagged devices are clients.
    pub users: Vec<i64>,
    /// Marks the Cockpit hosts.
    #[serde(default = "default_host_tag")]
    pub host_tag: String,
    /// Marks the push relay.
    #[serde(default = "default_push_tag")]
    pub push_tag: String,
    /// tailscaled's LocalAPI: a socket path on Unix, a pipe name on Windows.
    #[serde(default = "crate::localapi::http::default_endpoint")]
    pub localapi: String,
}

fn default_host_tag() -> String {
    "tag:cockpit-host".to_owned()
}

fn default_push_tag() -> String {
    "tag:cockpit-push".to_owned()
}

/// A node of the Tailnet in a Cockpit role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peer {
    pub id: DeviceId,
    pub role: PeerRole,
    /// Its host name.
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
    /// another Tailnet, expired, tagged both ways, tagged otherwise, or an
    /// untagged device of a user not listed.
    pub(crate) fn role(&self, node: &NodeFacts<'_>) -> Option<PeerRole> {
        if node.shared_in || node.expired {
            return None;
        }
        let host = node.tags.contains(&self.host_tag);
        let relay = node.tags.contains(&self.push_tag);
        match (host, relay, node.tags.is_empty()) {
            (true, false, _) => Some(PeerRole::Host),
            (false, true, _) => Some(PeerRole::Relay),
            (false, false, true) if self.users.contains(&node.user) => Some(PeerRole::Client),
            _ => None,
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
            label: status.host_name.clone(),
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
            label: node.name.split('.').next().unwrap_or_default().to_owned(),
            addrs: node
                .addresses
                .iter()
                .filter_map(|a| a.split('/').next()?.parse().ok())
                .collect(),
        })
    }
}

/// The [`DeviceId`] of a stable node ID; `None` for one that cannot be.
pub(crate) fn device_id(stable_id: &str) -> Option<DeviceId> {
    DeviceId::new(stable_id).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// User 1, every other field defaulted.
    fn config() -> TailnetConfig {
        serde_json::from_str(r#"{"users":[1]}"#).unwrap()
    }

    #[test]
    fn roles_follow_tags_and_users() {
        let c = config();
        assert_eq!(c.host_tag, "tag:cockpit-host");
        let host = ["tag:cockpit-host".to_owned()];
        let push = ["tag:cockpit-push".to_owned()];
        let both = ["tag:cockpit-host".to_owned(), "tag:cockpit-push".to_owned()];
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
        assert_eq!(
            c.role(&facts(&push, 99, false, false)),
            Some(PeerRole::Relay)
        );
        assert_eq!(c.role(&facts(&[], 1, false, false)), Some(PeerRole::Client));
        assert_eq!(c.role(&facts(&[], 2, false, false)), None, "another user");
        assert_eq!(c.role(&facts(&both, 1, false, false)), None, "ambiguous");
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
}
