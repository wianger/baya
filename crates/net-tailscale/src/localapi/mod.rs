//! The Tailscale LocalAPI, the one place this crate learns who is who
//! (design §4): `status`, `whois` and the IPN bus.
//!
//! Every call goes through [`LocalApi`], implemented over HTTP/1.0 on the
//! local tailscaled socket or pipe ([`http`]) and, for tests, in memory
//! (`fake`).

pub(crate) mod http;

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};

use serde::{Deserialize, Serialize};

/// The part of `/localapi/v0/status` Collie reads.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct Status {
    /// `Running` once the node is up.
    pub(crate) backend_state: String,
    #[serde(rename = "Self")]
    pub(crate) self_: Option<PeerStatus>,
    /// Keyed by node key; Collie only reads the values.
    #[serde(default)]
    pub(crate) peer: Option<BTreeMap<String, PeerStatus>>,
    /// The users of the nodes above, keyed by their ID.
    #[serde(default)]
    pub(crate) user: Option<BTreeMap<String, UserProfile>>,
}

/// A user, as `status` names them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct UserProfile {
    #[serde(rename = "ID")]
    pub(crate) id: i64,
    #[serde(default)]
    pub(crate) login_name: String,
}

/// One node as `status` reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct PeerStatus {
    /// The stable node ID.
    #[serde(rename = "ID")]
    pub(crate) id: String,
    pub(crate) host_name: String,
    /// The MagicDNS name, `desk.tail1234.ts.net.`: unlike the host name,
    /// unique in the Tailnet.
    #[serde(default, rename = "DNSName")]
    pub(crate) dns_name: String,
    #[serde(default, rename = "TailscaleIPs")]
    pub(crate) tailscale_ips: Option<Vec<IpAddr>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tags: Option<Vec<String>>,
    #[serde(default, rename = "UserID")]
    pub(crate) user_id: i64,
    /// Shared into this Tailnet from another one.
    #[serde(default, skip_serializing_if = "is_false")]
    pub(crate) sharee_node: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub(crate) expired: bool,
    /// The direct endpoint in use; empty when traffic goes through a relay.
    #[serde(default)]
    pub(crate) cur_addr: String,
    /// The home relay region's code.
    #[serde(default)]
    pub(crate) relay: String,
}

/// `/localapi/v0/whois`: the node behind an address.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct WhoIs {
    pub(crate) node: WhoIsNode,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct WhoIsNode {
    #[serde(rename = "StableID")]
    pub(crate) stable_id: String,
    /// The node's MagicDNS name.
    pub(crate) name: String,
    pub(crate) user: i64,
    /// The user who shared the node into this Tailnet; 0 for its own.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) sharer: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub(crate) expired: bool,
    #[serde(default)]
    pub(crate) addresses: Vec<String>,
}

#[expect(clippy::trivially_copy_pass_by_ref, reason = "serde's signature")]
fn is_false(b: &bool) -> bool {
    !*b
}

#[expect(clippy::trivially_copy_pass_by_ref, reason = "serde's signature")]
fn is_zero(n: &i64) -> bool {
    *n == 0
}

/// A LocalAPI call that failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ApiError {
    #[error("the Tailscale LocalAPI is unreachable: {0}")]
    Unreachable(String),
    #[error("the Tailscale LocalAPI answered {0}")]
    Status(String),
    #[error("the Tailscale LocalAPI sent something unreadable: {0}")]
    Malformed(String),
}

/// Something on the IPN bus changed; what is for `status` to say.
pub(crate) trait Bus: Send {
    /// Resolves on the next change.
    ///
    /// # Errors
    /// The bus ended.
    fn changed(&mut self) -> impl Future<Output = Result<(), ApiError>> + Send;
}

pub(crate) trait LocalApi: Send + Sync + 'static {
    type Bus: Bus;

    fn status(&self) -> impl Future<Output = Result<Status, ApiError>> + Send;
    /// `None` when no node of the Tailnet has the address.
    fn whois(
        &self,
        addr: SocketAddr,
    ) -> impl Future<Output = Result<Option<WhoIs>, ApiError>> + Send;
    /// Subscribes to the IPN bus. The first change comes at once.
    fn watch(&self) -> impl Future<Output = Result<Self::Bus, ApiError>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shapes tailscaled 1.104 sends (values made up).
    #[test]
    fn reads_tailscaled_json() {
        let status: Status = serde_json::from_str(
            r#"{"Version":"1.104.5","BackendState":"Running","TailscaleIPs":["100.64.0.1"],
            "Self":{"ID":"nSelf1CNTRL","HostName":"ws","DNSName":"ws-1.tail.ts.net.","TailscaleIPs":["100.64.0.1","fd7a:115c:a1e0::1"],
                    "UserID":7,"Tags":["tag:collie-host"],"CurAddr":"","Relay":"tok","Online":true},
            "Peer":{"nodekey:ab":{"ID":"nPhone1CNTRL","HostName":"pixel","TailscaleIPs":["100.64.0.2"],
                    "UserID":7,"CurAddr":"192.168.1.9:41641","Relay":"tok","PeerRelay":""},
                    "nodekey:cd":{"ID":"nGuest1CNTRL","HostName":"guest","UserID":9,"ShareeNode":true,
                    "Expired":true}},
            "User":{"7":{"ID":7}}}"#,
        )
        .unwrap();
        assert_eq!(status.backend_state, "Running");
        let me = status.self_.unwrap();
        assert_eq!(me.dns_name, "ws-1.tail.ts.net.");
        assert_eq!(me.tags.unwrap(), ["tag:collie-host"]);
        assert_eq!(me.tailscale_ips.unwrap().len(), 2);
        let peers = status.peer.unwrap();
        assert_eq!(peers["nodekey:ab"].cur_addr, "192.168.1.9:41641");
        assert!(peers["nodekey:cd"].sharee_node && peers["nodekey:cd"].expired);
        assert_eq!(peers["nodekey:cd"].tailscale_ips, None);

        let whois: WhoIs = serde_json::from_str(
            r#"{"Node":{"ID":5,"StableID":"nPhone1CNTRL","Name":"pixel.tail.ts.net.","User":7,
            "Key":"nodekey:ab","Addresses":["100.64.0.2/32"],"Hostinfo":{}},
            "UserProfile":{"ID":7},"CapMap":{}}"#,
        )
        .unwrap();
        assert_eq!(whois.node.stable_id, "nPhone1CNTRL");
        assert_eq!((whois.node.user, whois.node.sharer), (7, 0));
        assert_eq!(whois.node.tags, None);
    }
}
