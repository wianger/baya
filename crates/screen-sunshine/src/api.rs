//! Sunshine's web API, as far as Collie uses it: whether its account is
//! the one Collie keeps, the pairings waiting for a PIN, entering one,
//! and the clients Sunshine keeps.

use std::net::IpAddr;
use std::time::Duration;

use base64::Engine as _;
use core_ports::{PortError, PortResult};
use serde::{Deserialize, Serialize};

use crate::http::{Client, Response, TIMEOUT};

/// How long Sunshine may take over a PIN: it answers once the device has
/// paired, or failed to, over the Tailnet.
const PIN_TIMEOUT: Duration = Duration::from_secs(30);

/// The web account Collie set on Sunshine.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account")
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

impl Account {
    fn authorization(&self) -> String {
        let pair = format!("{}:{}", self.username, self.password);
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(pair)
        )
    }
}

/// A client that asked Sunshine to pair and waits for its PIN.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct Pairing {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub address: String,
}

#[derive(Deserialize)]
struct Pairings {
    pairings: Vec<Pairing>,
}

/// A client Sunshine keeps: it may stream.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct Kept {
    pub name: String,
    pub uuid: String,
}

#[derive(Deserialize)]
struct KeptList {
    named_certs: Vec<Kept>,
}

#[derive(Deserialize)]
struct Status {
    status: bool,
}

/// Sunshine's web API with Collie's account.
#[derive(Debug)]
pub(crate) struct Api {
    client: Client,
    account: Account,
}

/// Why Sunshine answered a status it should not have.
fn refused(response: &Response, what: &str) -> PortError {
    match response.status {
        // A fresh Sunshine sends everything to its welcome page.
        301 | 302 | 303 | 307 | 308 => PortError::Refused(format!(
            "Sunshine has no web account: run `collie screen setup` ({what})"
        )),
        401 => PortError::Refused(format!(
            "Sunshine's web account is not the one Collie set: run `collie screen setup` ({what})"
        )),
        403 => PortError::Refused(format!("Sunshine does not let this computer in ({what})")),
        status => PortError::Refused(format!(
            "Sunshine answered {status}: {} ({what})",
            String::from_utf8_lossy(&response.body)
        )),
    }
}

fn json<T: for<'de> Deserialize<'de>>(response: &Response, what: &str) -> PortResult<T> {
    serde_json::from_slice(&response.body)
        .map_err(|e| PortError::Corrupt(format!("Sunshine's answer to {what}: {e}")))
}

impl Api {
    pub(crate) fn new(client: Client, account: Account) -> Self {
        Self { client, account }
    }

    async fn call(&self, method: &str, path: &str, body: Option<&[u8]>) -> PortResult<Response> {
        self.call_within(method, path, body, TIMEOUT).await
    }

    async fn call_within(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        within: Duration,
    ) -> PortResult<Response> {
        self.client
            .call(
                (method, path),
                Some(&self.account.authorization()),
                body,
                within,
            )
            .await
    }

    /// The pairings waiting for a PIN; also proves the account works.
    pub(crate) async fn pending(&self) -> PortResult<Vec<Pairing>> {
        let response = self.call("GET", "/api/pin", None).await?;
        if response.status != 200 {
            return Err(refused(&response, "listing pairings"));
        }
        Ok(json::<Pairings>(&response, "listing pairings")?.pairings)
    }

    /// Enters `pin` for pairing `id`, keeping the client under `name`:
    /// true once the device has paired and Sunshine keeps it; false when
    /// it no longer waits for it, or the pairing failed.
    pub(crate) async fn pin(&self, id: &str, pin: &str, name: &str) -> PortResult<bool> {
        let body = serde_json::json!({ "pairing_id": id, "pin": pin, "name": name });
        let response = self
            .call_within(
                "POST",
                "/api/pin",
                Some(body.to_string().as_bytes()),
                PIN_TIMEOUT,
            )
            .await?;
        if response.status != 200 {
            return Err(refused(&response, "entering the PIN"));
        }
        Ok(json::<Status>(&response, "entering the PIN")?.status)
    }

    /// The clients Sunshine keeps.
    pub(crate) async fn kept(&self) -> PortResult<Vec<Kept>> {
        let response = self.call("GET", "/api/clients/list", None).await?;
        if response.status != 200 {
            return Err(refused(&response, "listing clients"));
        }
        Ok(json::<KeptList>(&response, "listing clients")?.named_certs)
    }

    /// Lets go of the client `uuid`: it may not stream any more. False
    /// when Sunshine did not keep it.
    pub(crate) async fn forget(&self, uuid: &str) -> PortResult<bool> {
        let body = serde_json::json!({ "uuid": uuid });
        let response = self
            .call(
                "POST",
                "/api/clients/unpair",
                Some(body.to_string().as_bytes()),
            )
            .await?;
        if response.status != 200 {
            return Err(refused(&response, "forgetting a client"));
        }
        Ok(json::<Status>(&response, "forgetting a client")?.status)
    }

    /// Ends what Sunshine streams: with no app left, Sunshine tells its
    /// clients the stream is over.
    pub(crate) async fn close(&self) -> PortResult<()> {
        let response = self.call("POST", "/api/apps/close", None).await?;
        if response.status != 200 {
            return Err(refused(&response, "ending the stream"));
        }
        Ok(())
    }
}

/// Whether `address`, as Sunshine writes a client's, is one of `addrs`.
pub(crate) fn same_address(address: &str, addrs: &[String]) -> bool {
    let unmapped = |ip: IpAddr| match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 @ IpAddr::V4(_) => v4,
    };
    let Ok(address) = address.parse::<IpAddr>().map(unmapped) else {
        return false;
    };
    addrs
        .iter()
        .filter_map(|a| a.parse::<IpAddr>().ok())
        .any(|a| unmapped(a) == address)
}

#[cfg(test)]
mod tests {
    use super::{Account, same_address};

    #[test]
    fn addresses_match_however_written() {
        let addrs = ["100.64.0.7".to_owned(), "fd7a:115c:a1e0::7".to_owned()];
        assert!(same_address("100.64.0.7", &addrs));
        assert!(same_address("::ffff:100.64.0.7", &addrs));
        assert!(same_address("fd7a:115c:a1e0:0::7", &addrs));
        assert!(!same_address("100.64.0.8", &addrs));
        assert!(!same_address("phone", &addrs));
    }

    #[test]
    fn the_password_stays_out_of_logs() {
        let account = Account {
            username: "collie".to_owned(),
            password: "secret".to_owned(),
        };
        assert!(!format!("{account:?}").contains("secret"));
    }
}
