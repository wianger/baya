//! What `cockpit screen setup` needs that is not Windows' own business:
//! Sunshine's settings, a fresh account, and knowing when Sunshine has
//! come up with them.

use std::fmt::Write as _;
use std::time::Duration;

use base64::Engine as _;
use core_ports::{PortError, PortResult};

use crate::{Account, Files, SUNSHINE_PORT, api, http, web_port};

/// The Tailnet's addresses: Sunshine is reached from these only.
pub const TAILNET_RANGES: &str = "100.64.0.0/10,fd7a:115c:a1e0::/48";

/// The web account's name.
pub const USERNAME: &str = "cockpit";

/// Sunshine's settings Cockpit relies on: its ports, its web API for this
/// computer only, and the host's display layout left alone (Cockpit puts
/// the virtual screen beside the host's own; Sunshine must not rearrange
/// them).
#[must_use]
pub fn settings() -> Vec<(&'static str, String)> {
    vec![
        ("port", SUNSHINE_PORT.to_string()),
        ("origin_web_ui_allowed", "pc".to_owned()),
        ("dd_configuration_option", "disabled".to_owned()),
    ]
}

/// The setting that has Sunshine capture the display `device_id` alone.
#[must_use]
pub fn capturing(device_id: &str) -> (&'static str, String) {
    ("output_name", device_id.to_owned())
}

/// Sunshine's log (`config/sunshine.log`), which it starts afresh each
/// time: the id Sunshine gives the display whose EDID names `manufacturer`,
/// from the list of displays it writes as it starts.
#[must_use]
pub fn display_id(log: &str, manufacturer: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Display {
        device_id: String,
        edid: Option<Edid>,
    }
    #[derive(serde::Deserialize)]
    struct Edid {
        manufacturer_id: String,
    }
    let start = log.rfind("Currently available display devices:")?;
    let rest = &log[start..];
    let json: String = rest
        .lines()
        .skip(1)
        // Until Sunshine's next log line, `[2026-12-10 02:55:59.797]: …`.
        .take_while(|line| !(line.starts_with("[2") && line.contains("]: ")))
        .collect::<Vec<_>>()
        .join("\n");
    serde_json::from_str::<Vec<Display>>(&json)
        .ok()?
        .into_iter()
        .find(|d| {
            d.edid
                .as_ref()
                .is_some_and(|e| e.manufacturer_id == manufacturer)
        })
        .map(|d| d.device_id)
}

/// `conf` (Sunshine's `key = value` lines) with `settings` in force: an
/// existing line for a key is replaced where it stands, every other line
/// kept as it is, missing keys added at the end.
#[must_use]
pub fn configured(conf: &str, settings: &[(&str, String)]) -> String {
    let key_of = |line: &str| {
        let line = line.trim_start();
        if line.starts_with('#') {
            return None;
        }
        line.split_once('=').map(|(k, _)| k.trim().to_owned())
    };
    let mut done = vec![false; settings.len()];
    let mut out = String::new();
    for line in conf.lines() {
        match key_of(line).and_then(|k| settings.iter().position(|(s, _)| *s == k)) {
            Some(i) if done[i] => {}
            Some(i) => {
                done[i] = true;
                let _ = writeln!(out, "{} = {}", settings[i].0, settings[i].1);
            }
            None => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    for (i, (key, value)) in settings.iter().enumerate() {
        if !done[i] {
            let _ = writeln!(out, "{key} = {value}");
        }
    }
    out
}

impl Account {
    /// A new account with a random password.
    ///
    /// # Errors
    /// The system has no randomness to give.
    pub fn generate() -> PortResult<Self> {
        let mut secret = [0u8; 24];
        http::provider()
            .secure_random
            .fill(&mut secret)
            .map_err(|_| PortError::Io("no randomness for a password".to_owned()))?;
        Ok(Self {
            username: USERNAME.to_owned(),
            password: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(secret),
        })
    }
}

/// Waits until Sunshine answers at `port` with the certificate and account
/// in `files`, for as long as `wait`.
///
/// # Errors
/// It did not, and the last reason why.
pub async fn ready(files: &Files, port: u16, wait: Duration) -> PortResult<()> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let tried = async {
            let client = http::Client::new(web_port(port), files.read_cert()?)?;
            api::Api::new(client, files.read_account()?).pending().await
        }
        .await;
        match tried {
            Ok(_) => return Ok(()),
            Err(e) if tokio::time::Instant::now() >= deadline => return Err(e),
            Err(_) => tokio::time::sleep(Duration::from_secs(2)).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Account, capturing, configured, display_id, settings};

    const LOG: &str = r#"[2026-12-10 02:55:51.569]: Info: config: 'port' = 27340
[2026-12-10 02:55:59.557]: Info: Currently available display devices:
[
  {
    "device_id": "{167bd290-cc76-5bfa-a15a-fc816e56a034}",
    "display_name": "\\\\.\\DISPLAY1",
    "edid": {
      "manufacturer_id": "BOE",
      "product_code": "0B7D",
      "serial_number": 0
    },
    "friendly_name": "",
    "info": null
  },
  {
    "device_id": "{00000000-1111-2222-3333-444444444444}",
    "display_name": "",
    "edid": {
      "manufacturer_id": "MTT",
      "product_code": "1337",
      "serial_number": 0
    },
    "friendly_name": "VDD by MTT",
    "info": null
  }
]
[2026-12-10 02:55:59.797]: Info: nvprefs: No need to modify application profile settings
"#;

    #[test]
    fn the_virtual_displays_id_comes_from_sunshines_list() {
        assert_eq!(
            display_id(LOG, "MTT").as_deref(),
            Some("{00000000-1111-2222-3333-444444444444}")
        );
        assert_eq!(
            display_id(LOG, "BOE").as_deref(),
            Some("{167bd290-cc76-5bfa-a15a-fc816e56a034}")
        );
        assert_eq!(display_id(LOG, "XYZ"), None);
        // Not written yet, or cut off mid-list.
        assert_eq!(
            display_id("[2026-12-10 02:55:51.569]: Info: starting\n", "MTT"),
            None
        );
        assert_eq!(display_id(&LOG[..LOG.find("MTT").unwrap()], "MTT"), None);
    }

    #[test]
    fn capturing_a_display_is_one_more_setting() {
        let mut all = settings();
        all.push(capturing("{x}"));
        let out = configured("output_name = \\\\.\\DISPLAY1\n", &all);
        assert_eq!(
            out,
            "output_name = {x}\nport = 27340\norigin_web_ui_allowed = pc\ndd_configuration_option = disabled\n"
        );
    }

    #[test]
    fn settings_replace_in_place_and_keep_the_rest() {
        let conf = "# mine\nsunshine_name = Desk\nport = 47989\n  port=1\nencoder = quicksync\n";
        let out = configured(conf, &settings());
        assert_eq!(
            out,
            "# mine\nsunshine_name = Desk\nport = 27340\nencoder = quicksync\norigin_web_ui_allowed = pc\ndd_configuration_option = disabled\n"
        );
        // Again: nothing more changes.
        assert_eq!(configured(&out, &settings()), out);
    }

    #[test]
    fn an_empty_configuration_gets_the_settings() {
        assert_eq!(
            configured("", &settings()),
            "port = 27340\norigin_web_ui_allowed = pc\ndd_configuration_option = disabled\n"
        );
    }

    #[test]
    fn comments_naming_a_key_stay() {
        let out = configured("# port = 1\n", &settings());
        assert!(out.starts_with("# port = 1\nport = 27340\n"), "{out}");
    }

    #[test]
    fn passwords_differ() {
        let (a, b) = (Account::generate().unwrap(), Account::generate().unwrap());
        assert_ne!(a.password, b.password);
        assert_eq!(a.password.len(), 32);
        assert!(
            a.password
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        );
    }
}
