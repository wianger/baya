//! What `collie screen setup` needs that is not Windows' own business:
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
pub const USERNAME: &str = "collie";

/// Sunshine's settings Collie relies on: its ports, its web API for this
/// computer only, the host's display layout left alone, and no display
/// named, so that Sunshine captures the main screen as it is. `None` takes
/// a setting out.
#[must_use]
pub fn settings() -> Vec<(&'static str, Option<String>)> {
    vec![
        ("port", Some(SUNSHINE_PORT.to_string())),
        ("origin_web_ui_allowed", Some("pc".to_owned())),
        ("dd_configuration_option", Some("disabled".to_owned())),
        ("output_name", None),
    ]
}

/// `conf` (Sunshine's `key = value` lines) with `settings` in force: an
/// existing line for a key is replaced where it stands, or dropped for a
/// setting taken out; every other line is kept as it is, and missing keys
/// are added at the end.
#[must_use]
pub fn configured(conf: &str, settings: &[(&str, Option<String>)]) -> String {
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
                if let (key, Some(value)) = &settings[i] {
                    let _ = writeln!(out, "{key} = {value}");
                }
            }
            None => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    for (i, (key, value)) in settings.iter().enumerate() {
        if let (false, Some(value)) = (done[i], value) {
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
    use super::{Account, configured, settings};

    #[test]
    fn a_display_named_before_is_forgotten() {
        let out = configured(
            "output_name = {167bd290}\nencoder = quicksync\n",
            &settings(),
        );
        assert_eq!(
            out,
            "encoder = quicksync\nport = 27340\norigin_web_ui_allowed = pc\ndd_configuration_option = disabled\n"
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
