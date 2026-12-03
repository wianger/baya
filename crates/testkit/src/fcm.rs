//! A stand-in for Google's OAuth token endpoint and FCM HTTP v1 on
//! loopback (plain HTTP/1.1), for the push relay's tests.
//!
//! `POST /token` takes a JWT bearer grant, hands the assertion to the
//! test's check and issues `access-<n>`. `POST
//! /v1/projects/<project>/messages:send` needs the newest access token;
//! it records the message and answers `UNREGISTERED` for a dead token,
//! 500 for a token named `boom`, success otherwise.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

/// The form body of a JWT bearer grant, up to the assertion.
const GRANT: &str = "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion=";

/// What the stand-in saw, and how it answers.
#[derive(Debug, Default)]
pub struct FcmState {
    pub tokens_issued: usize,
    /// Every message FCM accepted or refused, as sent.
    pub messages: Vec<Value>,
    /// Tokens FCM no longer knows.
    pub dead_tokens: Vec<String>,
    /// The next send is answered 401.
    pub expire_next: bool,
}

/// Checks an assertion: `(assertion, token_uri)`.
type Check = dyn Fn(&str, &str) + Send + Sync;

#[derive(Clone, Debug)]
pub struct FakeFcm {
    /// `http://127.0.0.1:<port>`.
    pub base: String,
    project: String,
    state: Arc<Mutex<FcmState>>,
}

struct Request {
    line: String,
    authorization: Option<String>,
    body: Vec<u8>,
}

async fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut bytes = Vec::new();
    let mut chunk = [0; 4096];
    let end = loop {
        if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            break end;
        }
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        bytes.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8(bytes[..end].to_vec()).ok()?;
    let mut lines = head.split("\r\n");
    let line = lines.next()?.to_owned();
    let mut len = 0;
    let mut authorization = None;
    for header in lines {
        let (name, value) = header.split_once(':')?;
        if name.eq_ignore_ascii_case("content-length") {
            len = value.trim().parse().ok()?;
        } else if name.eq_ignore_ascii_case("authorization") {
            authorization = Some(value.trim().to_owned());
        }
    }
    let mut body = bytes[end + 4..].to_vec();
    while body.len() < len {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Some(Request {
        line,
        authorization,
        body,
    })
}

impl FakeFcm {
    /// Serves `project` on a loopback port; `check` sees every assertion.
    ///
    /// # Panics
    /// If no loopback port is free.
    pub async fn start(project: &str, check: impl Fn(&str, &str) + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port");
        let base = format!("http://{}", listener.local_addr().expect("bound"));
        let fake = Self {
            base,
            project: project.to_owned(),
            state: Arc::default(),
        };
        let check: Arc<Check> = Arc::new(check);
        let serving = fake.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serving.clone().connection(stream, check.clone()));
            }
        });
        fake
    }

    /// What it saw so far.
    pub fn state(&self) -> MutexGuard<'_, FcmState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A service account JSON for this stand-in with `private_key` (PEM).
    #[must_use]
    pub fn account(&self, private_key: &str) -> String {
        json!({
            "type": "service_account",
            "project_id": self.project,
            "private_key_id": "key-1",
            "private_key": private_key,
            "client_email": "relay@test.iam.gserviceaccount.com",
            "client_id": "1",
            "token_uri": self.token_uri(),
        })
        .to_string()
    }

    #[must_use]
    pub fn token_uri(&self) -> String {
        format!("{}/token", self.base)
    }

    async fn connection(self, mut stream: TcpStream, check: Arc<Check>) {
        while let Some(request) = read_request(&mut stream).await {
            let (status, body) = self.answer(&request, check.as_ref());
            let body = body.to_string();
            let response = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            );
            if stream.write_all(response.as_bytes()).await.is_err() {
                return;
            }
        }
    }

    fn answer(&self, request: &Request, check: &Check) -> (u16, Value) {
        if request.line.starts_with("POST /token ") {
            let body = String::from_utf8_lossy(&request.body);
            let Some(assertion) = body.strip_prefix(GRANT) else {
                return (400, json!({ "error": "unsupported_grant_type" }));
            };
            check(assertion, &self.token_uri());
            let mut state = self.state();
            state.tokens_issued += 1;
            let token = format!("access-{}", state.tokens_issued);
            return (
                200,
                json!({ "access_token": token, "expires_in": 3599, "token_type": "Bearer" }),
            );
        }
        let send = format!("POST /v1/projects/{}/messages:send ", self.project);
        if !request.line.starts_with(&send) {
            return (404, json!({ "error": { "status": "NOT_FOUND" } }));
        }
        let mut state = self.state();
        if std::mem::take(&mut state.expire_next) {
            return (401, json!({ "error": { "status": "UNAUTHENTICATED" } }));
        }
        let current = format!("Bearer access-{}", state.tokens_issued);
        if request.authorization.as_deref() != Some(current.as_str()) {
            return (401, json!({ "error": { "status": "UNAUTHENTICATED" } }));
        }
        let Ok(message) = serde_json::from_slice::<Value>(&request.body) else {
            return (400, json!({ "error": { "status": "INVALID_ARGUMENT" } }));
        };
        let token = message["message"]["token"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        state.messages.push(message);
        if state.dead_tokens.contains(&token) {
            return (
                404,
                json!({ "error": { "code": 404, "status": "NOT_FOUND", "details": [
                    { "@type": "type.googleapis.com/google.firebase.fcm.v1.FcmError", "errorCode": "UNREGISTERED" }
                ] } }),
            );
        }
        if token == "boom" {
            return (
                500,
                json!({ "error": { "code": 500, "status": "INTERNAL" } }),
            );
        }
        (
            200,
            json!({ "name": format!("projects/{}/messages/1", self.project) }),
        )
    }
}
