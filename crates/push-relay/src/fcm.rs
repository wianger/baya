//! FCM HTTP v1 (design §6): data-only messages `{kid, ct}`, authorized by
//! a service account through OAuth 2's JWT bearer grant (RS256).
//!
//! `kid` and `ct` travel as unpadded URL-safe base64. A token FCM reports
//! `UNREGISTERED` is [`PushOutcome::TokenInvalidated`]; every other
//! failure is an error. Nothing is logged here: a token identifies a
//! device.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use core_schema::push::{PushOutcome, PushPriority, SealedPush};
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use serde::Deserialize;
use serde_json::json;

use crate::relay::Service;

/// The scope FCM requires.
const SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
/// How long an assertion is valid; Google's maximum.
const ASSERTION_LIFETIME: u64 = 3600;
/// An access token is renewed this long before it expires.
const RENEW_EARLY: Duration = Duration::from_mins(1);
/// Bound on one HTTP exchange.
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

/// What the relay needs of a service account's JSON file.
#[derive(Deserialize)]
struct Account {
    project_id: String,
    private_key_id: String,
    private_key: String,
    client_email: String,
    token_uri: String,
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
    expires_in: u64,
}

#[derive(Deserialize)]
struct Failure {
    error: FailureBody,
}

#[derive(Deserialize)]
struct FailureBody {
    #[serde(default)]
    status: String,
    #[serde(default)]
    details: Vec<Detail>,
}

#[derive(Deserialize)]
struct Detail {
    #[serde(rename = "errorCode")]
    error_code: Option<String>,
}

pub struct Fcm {
    http: reqwest::Client,
    project_id: String,
    key_id: String,
    email: String,
    token_uri: String,
    key: RsaKeyPair,
    random: SystemRandom,
    send_url: String,
    /// The access token and when to renew it.
    token: tokio::sync::Mutex<Option<(String, Instant)>>,
}

impl std::fmt::Debug for Fcm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fcm")
            .field("project_id", &self.project_id)
            .field("send_url", &self.send_url)
            .finish_non_exhaustive()
    }
}

/// An HTTPS client on rustls with ring and the Mozilla roots.
fn https() -> Result<reqwest::Client, String> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| e.to_string())?
    .with_root_certificates(roots)
    .with_no_client_auth();
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(|e| e.to_string())
}

/// The DER inside a PEM `PRIVATE KEY` block.
fn pem_pkcs8(pem: &str) -> Result<Vec<u8>, String> {
    let body: String = pem
        .lines()
        .map(str::trim)
        .skip_while(|l| *l != "-----BEGIN PRIVATE KEY-----")
        .skip(1)
        .take_while(|l| *l != "-----END PRIVATE KEY-----")
        .collect();
    if body.is_empty() {
        return Err("private_key is not a PEM PRIVATE KEY".to_owned());
    }
    STANDARD
        .decode(body)
        .map_err(|e| format!("private_key: {e}"))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn b64(value: &serde_json::Value) -> String {
    URL_SAFE_NO_PAD.encode(value.to_string())
}

/// FCM's error codes in a failure's body.
fn error_codes(failure: Option<&Failure>) -> Vec<&str> {
    failure.map_or_else(Vec::new, |f| {
        f.error
            .details
            .iter()
            .filter_map(|d| d.error_code.as_deref())
            .collect()
    })
}

impl Fcm {
    /// # Errors
    /// The service account is not valid JSON or its key is not RSA, or
    /// the HTTP client cannot be built.
    pub fn new(service_account: &str, fcm_url: &str) -> Result<Self, String> {
        let account: Account =
            serde_json::from_str(service_account).map_err(|e| format!("service account: {e}"))?;
        let key = RsaKeyPair::from_pkcs8(&pem_pkcs8(&account.private_key)?)
            .map_err(|e| format!("service account key: {e}"))?;
        Ok(Self {
            http: https()?,
            send_url: format!(
                "{}/v1/projects/{}/messages:send",
                fcm_url.trim_end_matches('/'),
                account.project_id
            ),
            project_id: account.project_id,
            key_id: account.private_key_id,
            email: account.client_email,
            token_uri: account.token_uri,
            key,
            random: SystemRandom::new(),
            token: tokio::sync::Mutex::new(None),
        })
    }

    /// A signed JWT asserting the service account, issued at `now`.
    fn assertion(&self, now: u64) -> Result<String, String> {
        let header = json!({ "alg": "RS256", "typ": "JWT", "kid": self.key_id });
        let claims = json!({
            "iss": self.email,
            "scope": SCOPE,
            "aud": self.token_uri,
            "iat": now,
            "exp": now + ASSERTION_LIFETIME,
        });
        let signed = format!("{}.{}", b64(&header), b64(&claims));
        let mut signature = vec![0; self.key.public().modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &self.random,
                signed.as_bytes(),
                &mut signature,
            )
            .map_err(|_| "signing the assertion failed".to_owned())?;
        Ok(format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature)))
    }

    /// The current access token, renewed when it is about to expire.
    async fn access_token(&self) -> Result<String, String> {
        let mut token = self.token.lock().await;
        if let Some((value, renew)) = token.as_ref()
            && Instant::now() < *renew
        {
            return Ok(value.clone());
        }
        let body = format!(
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion={}",
            self.assertion(now_secs())?
        );
        let response = self
            .http
            .post(&self.token_uri)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|e| format!("token request: {e}"))?;
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|e| format!("token response: {e}"))?;
        if !status.is_success() {
            return Err(format!("the token endpoint answered {status}"));
        }
        let fresh: Token =
            serde_json::from_slice(&bytes).map_err(|e| format!("token response: {e}"))?;
        let renew =
            Instant::now() + Duration::from_secs(fresh.expires_in).saturating_sub(RENEW_EARLY);
        *token = Some((fresh.access_token.clone(), renew));
        Ok(fresh.access_token)
    }

    fn message(push: &SealedPush) -> serde_json::Value {
        json!({
            "message": {
                "token": push.token,
                "data": {
                    "kid": URL_SAFE_NO_PAD.encode(push.kid),
                    "ct": URL_SAFE_NO_PAD.encode(&push.ct),
                },
                "android": {
                    "priority": match push.priority {
                        PushPriority::High => "HIGH",
                        PushPriority::Normal => "NORMAL",
                    },
                    "ttl": format!("{}s", push.ttl_secs),
                },
            }
        })
    }

    async fn deliver(&self, push: &SealedPush) -> Result<PushOutcome, String> {
        let token = self.access_token().await?;
        let response = self
            .http
            .post(&self.send_url)
            .bearer_auth(token)
            .header("content-type", "application/json")
            .body(Self::message(push).to_string())
            .send()
            .await
            .map_err(|e| format!("send: {e}"))?;
        let status = response.status();
        if status.is_success() {
            return Ok(PushOutcome::Delivered);
        }
        if status == reqwest::StatusCode::UNAUTHORIZED {
            *self.token.lock().await = None;
        }
        let bytes = response.bytes().await.unwrap_or_default();
        let failure: Option<Failure> = serde_json::from_slice(&bytes).ok();
        let codes = error_codes(failure.as_ref());
        if codes.contains(&"UNREGISTERED") {
            return Ok(PushOutcome::TokenInvalidated);
        }
        let what = failure.as_ref().map_or_else(String::new, |f| {
            format!(" {} {}", f.error.status, codes.join(","))
        });
        Err(format!("FCM answered {status}{}", what.trim_end()))
    }
}

impl Service for Fcm {
    fn send(&self, push: &SealedPush) -> impl Future<Output = Result<PushOutcome, String>> + Send {
        self.deliver(push)
    }
}
