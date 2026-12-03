//! The relay's configuration, `<root>/push-relay.toml`:
//!
//! ```toml
//! root_key = "…64 hex digits…"   # the Trust Ring's Root public key
//! service_account = "/etc/cockpit/fcm.json"   # the Firebase service account
//! fcm_url = "https://fcm.googleapis.com"      # optional
//!
//! [network]                      # optional, as cockpitd's
//! relays = ["https://relay.example.com"]
//! bind = "0.0.0.0:7778"
//! ```
//!
//! Parsed strictly: an unknown key is an error.

use std::path::{Path, PathBuf};

use core_schema::hex::unhex;
use serde::Deserialize;

/// Where FCM's HTTP v1 API lives.
pub const FCM_URL: &str = "https://fcm.googleapis.com";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    root_key: String,
    service_account: PathBuf,
    fcm_url: Option<String>,
    #[serde(default)]
    network: net_iroh::Network,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub root_key: [u8; 32],
    pub service_account: PathBuf,
    pub fcm_url: String,
    pub network: net_iroh::Network,
}

impl Config {
    /// # Errors
    /// The file is missing, unreadable or invalid.
    pub fn load(root: &Path) -> Result<Self, String> {
        let path = root.join("push-relay.toml");
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn parse(text: &str) -> Result<Self, String> {
        let file: File = toml::from_str(text).map_err(|e| e.to_string())?;
        let root_key = unhex::<32>(&file.root_key).ok_or("root_key must be 64 hex digits")?;
        Ok(Self {
            root_key,
            service_account: file.service_account,
            fcm_url: file
                .fcm_url
                .unwrap_or_else(|| FCM_URL.to_owned())
                .trim_end_matches('/')
                .to_owned(),
            network: file.network,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_parses_strictly() {
        let key = "ab".repeat(32);
        let config = Config::parse(&format!(
            "root_key = \"{key}\"\nservice_account = \"/etc/fcm.json\"\n"
        ))
        .unwrap();
        assert_eq!(config.root_key, [0xab; 32]);
        assert_eq!(config.fcm_url, FCM_URL);
        assert_eq!(config.network, net_iroh::Network::default());
        let config = Config::parse(&format!(
            "root_key = \"{key}\"\nservice_account = \"a.json\"\nfcm_url = \"http://127.0.0.1:9/\"\n\
             [network]\npublic_relays = false\n"
        ))
        .unwrap();
        assert_eq!(config.fcm_url, "http://127.0.0.1:9");
        assert!(!config.network.public_relays);
        for bad in [
            "service_account = \"a.json\"\n".to_owned(),
            format!(
                "root_key = \"{}\"\nservice_account = \"a.json\"\n",
                "ab".repeat(31)
            ),
            format!("root_key = \"{key}\"\nservice_account = \"a.json\"\nport = 1\n"),
        ] {
            assert!(Config::parse(&bad).is_err(), "{bad}");
        }
    }
}
