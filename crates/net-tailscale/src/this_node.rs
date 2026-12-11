//! What `collie init` and `collie doctor` ask of tailscaled: how this node
//! stands, what it is called, and whose devices it sees.

use crate::localapi::http::HttpApi;
use crate::localapi::{ApiError, LocalApi as _, Status};

/// This node, as tailscaled says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThisNode {
    /// `Running` once it is on the Tailnet.
    pub state: String,
    /// Its MagicDNS name without the Tailnet's domain.
    pub name: String,
    pub tags: Vec<String>,
    /// The people whose own devices (untagged, not shared in) this node
    /// sees, itself included, by ID: who `[tailnet] users` may name.
    pub people: Vec<Person>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub id: i64,
    /// Their login, `me@example.com`; empty when not said.
    pub login: String,
}

/// Asks the tailscaled at `endpoint`.
///
/// # Errors
/// It cannot be reached or does not make sense.
pub async fn this_node(endpoint: &str) -> Result<ThisNode, ApiError> {
    let status = HttpApi::new(endpoint.to_owned()).status().await?;
    Ok(summarize(&status))
}

fn summarize(status: &Status) -> ThisNode {
    let me = status.self_.clone().unwrap_or_default();
    let mut ids: Vec<i64> = std::iter::once(&me)
        .chain(status.peer.iter().flat_map(|p| p.values()))
        .filter(|n| n.tags.as_ref().is_none_or(Vec::is_empty) && !n.sharee_node)
        .map(|n| n.user_id)
        .filter(|id| *id != 0)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    let login = |id: i64| {
        status
            .user
            .as_ref()
            .and_then(|users| users.get(&id.to_string()))
            .map_or_else(String::new, |u| u.login_name.clone())
    };
    ThisNode {
        state: status.backend_state.clone(),
        name: crate::identity::short_name(&me.dns_name, &me.host_name),
        tags: me.tags.unwrap_or_default(),
        people: ids
            .into_iter()
            .map(|id| Person {
                id,
                login: login(id),
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_people_are_whose_own_devices_are_seen() {
        let status: Status = serde_json::from_str(
            r#"{"BackendState":"Running",
            "Self":{"ID":"nDesk1CNTRL","HostName":"desk","DNSName":"desk.tail.ts.net.",
                    "UserID":1000,"Tags":["tag:collie-host"]},
            "Peer":{"a":{"ID":"nPhone1CNTRL","HostName":"pixel","UserID":7},
                    "b":{"ID":"nLaptop1CNTRL","HostName":"laptop","UserID":7},
                    "c":{"ID":"nServer1CNTRL","HostName":"server","UserID":1000,"Tags":["tag:server"]},
                    "d":{"ID":"nGuest1CNTRL","HostName":"guest","UserID":9,"ShareeNode":true},
                    "e":{"ID":"nTab1CNTRL","HostName":"tab","UserID":8}},
            "User":{"7":{"ID":7,"LoginName":"me@example.com"},"1000":{"ID":1000,"LoginName":"tagged-devices"},
                    "9":{"ID":9,"LoginName":"guest@example.com"}}}"#,
        )
        .unwrap();
        assert_eq!(
            summarize(&status),
            ThisNode {
                state: "Running".to_owned(),
                name: "desk".to_owned(),
                tags: vec!["tag:collie-host".to_owned()],
                people: vec![
                    Person {
                        id: 7,
                        login: "me@example.com".to_owned()
                    },
                    Person {
                        id: 8,
                        login: String::new()
                    },
                ],
            }
        );
    }
}
