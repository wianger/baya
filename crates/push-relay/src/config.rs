//! The relay's configuration, `<root>/push-relay.toml`:
//!
//! ```toml
//! service_account = "/etc/cockpit/fcm.json"   # the Firebase service account
//! fcm_url = "https://fcm.googleapis.com"      # optional
//!
//! [tailnet]
//! users = [123456789]          # Tailnet users whose devices are clients
//! host_tag = "tag:cockpit-host"   # optional
//! push_tag = "tag:cockpit-push"   # optional
//! ```
//!
//! Parsed strictly: an unknown key is an error.

use std::path::{Path, PathBuf};

use net_tailscale::TailnetConfig;
use serde::Deserialize;

/// Where FCM's HTTP v1 API lives.
pub const FCM_URL: &str = "https://fcm.googleapis.com";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    service_account: PathBuf,
    fcm_url: Option<String>,
    tailnet: TailnetConfig,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub service_account: PathBuf,
    pub fcm_url: String,
    pub tailnet: TailnetConfig,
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
        Ok(Self {
            service_account: file.service_account,
            fcm_url: file
                .fcm_url
                .unwrap_or_else(|| FCM_URL.to_owned())
                .trim_end_matches('/')
                .to_owned(),
            tailnet: file.tailnet,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_parses_strictly() {
        let config =
            Config::parse("service_account = \"/etc/fcm.json\"\n[tailnet]\nusers = [7]\n").unwrap();
        assert_eq!(config.fcm_url, FCM_URL);
        assert_eq!(config.tailnet.users, [7]);
        assert_eq!(config.tailnet.push_tag, "tag:cockpit-push");
        let config = Config::parse(
            "service_account = \"a.json\"\nfcm_url = \"http://127.0.0.1:9/\"\n\
             [tailnet]\nusers = []\npush_tag = \"tag:push\"\nlocalapi = \"/tmp/l.sock\"\n",
        )
        .unwrap();
        assert_eq!(config.fcm_url, "http://127.0.0.1:9");
        assert_eq!(config.tailnet.push_tag, "tag:push");
        assert_eq!(config.tailnet.localapi, "/tmp/l.sock");
        for bad in [
            "service_account = \"a.json\"\n",
            "[tailnet]\nusers = []\n",
            "service_account = \"a.json\"\nport = 1\n[tailnet]\nusers = []\n",
            "service_account = \"a.json\"\n[tailnet]\nusers = []\nroot_key = \"ab\"\n",
        ] {
            assert!(Config::parse(bad).is_err(), "{bad}");
        }
    }
}
