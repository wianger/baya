//! The backend against a fake Sunshine on this computer, over real TLS:
//! the pinned certificate, Collie's account, pairing by the phone's
//! address, the main screen's size, and the stream ended on stop.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use core_ports::{PortError, PortResult, ScreenBackend as _};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use screen_sunshine::{Account, Display, Files, SunshineScreen};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const CERT: &[u8] = include_bytes!("fixtures/test-cert.pem");
const KEY: &[u8] = include_bytes!("fixtures/test-key.pem");
const OTHER_CERT: &[u8] = include_bytes!("fixtures/other-cert.pem");
const OTHER_KEY: &[u8] = include_bytes!("fixtures/other-key.pem");

const PHONE: &str = "100.64.0.7";

/// A main screen of 2560x1440.
#[derive(Clone, Copy, Debug, Default)]
struct Panel;

impl Display for Panel {
    fn size(&self) -> PortResult<(u16, u16)> {
        Ok((2560, 1440))
    }
}

/// A request as the fake Sunshine read it.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    authorization: Option<String>,
    body: String,
}

type Answer = Box<dyn Fn(&Seen) -> (u16, String) + Send + Sync>;

/// Sunshine's web API on a port of this computer, answering with `answer`.
struct FakeSunshine {
    base: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
}

async fn fake_sunshine(cert: &[u8], key: &[u8], answer: Answer) -> FakeSunshine {
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from_pem_slice(cert).unwrap()],
        PrivateKeyDer::from_pem_slice(key).unwrap(),
    )
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    // The web API is one above the base port.
    let base = listener.local_addr().unwrap().port() - 1;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let answer = Arc::new(answer);
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let (acceptor, log, answer) = (acceptor.clone(), log.clone(), answer.clone());
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                let request = loop {
                    let n = tls.read(&mut chunk).await.unwrap();
                    raw.extend_from_slice(&chunk[..n]);
                    if let Some(request) = parse_request(&raw) {
                        break request;
                    }
                    assert!(n != 0, "the request ended early");
                };
                let (status, body) = answer(&request);
                log.lock().unwrap().push(request);
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                tls.write_all(response.as_bytes()).await.unwrap();
                let _ = tls.shutdown().await;
            });
        }
    });
    FakeSunshine { base, seen }
}

fn parse_request(raw: &[u8]) -> Option<Seen> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..end]).unwrap();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap().split(' ');
    let (method, path) = (first.next().unwrap(), first.next().unwrap());
    let mut length = 0;
    let mut authorization = None;
    for line in lines {
        let (name, value) = line.split_once(": ").unwrap();
        if name.eq_ignore_ascii_case("content-length") {
            length = value.parse().unwrap();
        }
        if name.eq_ignore_ascii_case("authorization") {
            authorization = Some(value.to_owned());
        }
        assert!(
            !name.eq_ignore_ascii_case("origin") && !name.eq_ignore_ascii_case("referer"),
            "a program's request carries no Origin or Referer, so Sunshine wants no CSRF token"
        );
    }
    let body = raw.get(end + 4..end + 4 + length)?;
    Some(Seen {
        method: method.to_owned(),
        path: path.to_owned(),
        authorization,
        body: String::from_utf8(body.to_vec()).unwrap(),
    })
}

/// `Basic` for Collie's test account.
const AUTH: &str = "Basic Y29sbGllOmh1bnRlcjI=";

/// Set up as `collie screen setup` would: Sunshine's certificate and the
/// account, under a fresh data directory.
fn set_up(root: &std::path::Path, cert: &[u8]) -> Files {
    let files = Files::new(root);
    std::fs::create_dir_all(files.dir()).unwrap();
    std::fs::write(files.cert(), cert).unwrap();
    files
        .write_account(&Account {
            username: "collie".to_owned(),
            password: "hunter2".to_owned(),
        })
        .unwrap();
    files
}

fn authorized(seen: &Seen) -> bool {
    seen.authorization.as_deref() == Some(AUTH)
}

fn refused_with(result: Result<impl std::fmt::Debug, PortError>, needle: &str) {
    match result {
        Err(PortError::Refused(why)) => assert!(why.contains(needle), "{why}"),
        other => panic!("expected a refusal about {needle:?}, got {other:?}"),
    }
}

#[tokio::test]
async fn a_sunshine_that_takes_the_account_streams_the_main_screen_until_stopped() {
    let sunshine = fake_sunshine(
        CERT,
        KEY,
        Box::new(|seen| match (authorized(seen), seen.method.as_str()) {
            (false, _) => (401, String::new()),
            (true, "GET") => (200, r#"{"pairings":[]}"#.to_owned()),
            (true, _) => (200, r#"{"status":true}"#.to_owned()),
        }),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let backend = SunshineScreen::new(set_up(root.path(), CERT), sunshine.base, Panel);
    let screen = backend.start().await.unwrap();
    assert_eq!(
        (screen.port, screen.width, screen.height),
        (sunshine.base, 2560, 1440)
    );
    backend.stop().await.unwrap();
    let seen = sunshine.seen.lock().unwrap();
    let calls: Vec<(&str, &str)> = seen
        .iter()
        .map(|s| (s.method.as_str(), s.path.as_str()))
        .collect();
    assert_eq!(calls, [("GET", "/api/pin"), ("POST", "/api/apps/close")]);
}

#[tokio::test]
async fn another_certificate_on_the_port_is_refused() {
    let sunshine = fake_sunshine(
        OTHER_CERT,
        OTHER_KEY,
        Box::new(|_| (200, r#"{"pairings":[]}"#.to_owned())),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let backend = SunshineScreen::new(set_up(root.path(), CERT), sunshine.base, Panel);
    refused_with(backend.start().await, "TLS");
    assert!(
        sunshine.seen.lock().unwrap().is_empty(),
        "nothing sent to a stranger"
    );
}

#[tokio::test]
async fn a_sunshine_without_collies_account_asks_for_setup() {
    for (status, needle) in [(401, "not the one Collie set"), (307, "no web account")] {
        let sunshine = fake_sunshine(CERT, KEY, Box::new(move |_| (status, String::new()))).await;
        let root = tempfile::tempdir().unwrap();
        let backend = SunshineScreen::new(set_up(root.path(), CERT), sunshine.base, Panel);
        refused_with(backend.start().await, needle);
    }
}

#[tokio::test]
async fn without_setup_nothing_is_tried() {
    let root = tempfile::tempdir().unwrap();
    let backend = SunshineScreen::new(Files::new(root.path()), 1, Panel);
    refused_with(backend.start().await, "collie screen setup");
    refused_with(backend.stop().await, "collie screen setup");
}

#[tokio::test]
async fn the_pin_goes_to_the_pairing_from_the_phones_address() {
    let polls = Arc::new(Mutex::new(0u32));
    let counted = polls.clone();
    let sunshine = fake_sunshine(
        CERT,
        KEY,
        Box::new(move |seen| {
            assert!(authorized(seen));
            match seen.method.as_str() {
                // The phone's request shows up on the third look, beside
                // another device's.
                "GET" => {
                    let mut polls = counted.lock().unwrap();
                    *polls += 1;
                    let mine = format!(
                        r#"{{"id":"0123456789abcdef0123456789abcdef","name":"Pixel","address":"::ffff:{PHONE}"}}"#
                    );
                    let other = r#"{"id":"ffffffffffffffffffffffffffffffff","name":"TV","address":"100.64.0.9"}"#;
                    let pairings = if *polls >= 3 {
                        format!("[{mine},{other}]")
                    } else {
                        format!("[{other}]")
                    };
                    (200, format!(r#"{{"pairings":{pairings}}}"#))
                }
                _ => (200, r#"{"status":true}"#.to_owned()),
            }
        }),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let backend = SunshineScreen::new(set_up(root.path(), CERT), sunshine.base, Panel);
    backend
        .pair(
            "0042",
            "pixel-flclash",
            &[PHONE.to_owned(), "fd7a:115c:a1e0::7".to_owned()],
        )
        .await
        .unwrap();
    let seen = sunshine.seen.lock().unwrap();
    let post = seen.last().unwrap();
    assert_eq!(
        (post.method.as_str(), post.path.as_str()),
        ("POST", "/api/pin")
    );
    let body: serde_json::Value = serde_json::from_str(&post.body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({
            "pairing_id": "0123456789abcdef0123456789abcdef",
            "pin": "0042",
            "name": "pixel-flclash",
        })
    );
}

#[tokio::test]
async fn a_pairing_that_never_comes_or_is_refused_fails() {
    let sunshine = fake_sunshine(
        CERT,
        KEY,
        Box::new(|seen| match seen.method.as_str() {
            "GET" => (
                200,
                r#"{"pairings":[{"id":"ffffffffffffffffffffffffffffffff","name":"TV","address":"100.64.0.9"}]}"#
                    .to_owned(),
            ),
            _ => (200, r#"{"status":false}"#.to_owned()),
        }),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let files = set_up(root.path(), CERT);
    let backend = SunshineScreen::new(files.clone(), sunshine.base, Panel)
        .pairing_wait(Duration::from_millis(600));
    refused_with(
        backend.pair("0042", "pixel", &[PHONE.to_owned()]).await,
        "did not reach Sunshine",
    );
    assert!(
        sunshine
            .seen
            .lock()
            .unwrap()
            .iter()
            .all(|s| s.method == "GET"),
        "another device's pairing is left alone"
    );
    // The TV's own request: Sunshine says no to the PIN.
    refused_with(
        backend.pair("0042", "tv", &["100.64.0.9".to_owned()]).await,
        "did not take the PIN",
    );
}
