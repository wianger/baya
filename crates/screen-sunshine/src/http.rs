//! HTTP/1.1 over TLS to Sunshine's web API on this computer: one request
//! per connection, the server's certificate pinned.
//!
//! Sunshine's certificate is its own, self-signed and named for no host,
//! so no CA or name check could pass. Instead the connection is accepted
//! only when the server presents exactly the certificate `collie screen
//! setup` copied from Sunshine's configuration, and proves it holds its
//! key: anything else on the port is refused.

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use core_ports::{PortError, PortResult};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// How long one request may take, connection and all.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(10);
/// The most a response may carry.
const MAX_RESPONSE: usize = 1 << 20;

/// Accepts exactly one certificate.
#[derive(Debug)]
struct Pinned {
    cert: CertificateDer<'static>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if end_entity.as_ref() == self.cert.as_ref() && intermediates.is_empty() {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "not the certificate Sunshine was set up with".to_owned(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// The aws-lc-rs provider, the only one built in.
pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// A server's answer.
#[derive(Debug)]
pub(crate) struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Speaks to `127.0.0.1:port`, which must present `cert`.
#[derive(Clone)]
pub(crate) struct Client {
    port: u16,
    tls: tokio_rustls::TlsConnector,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// # Errors
    /// The provider offers no TLS version this client speaks.
    pub(crate) fn new(port: u16, cert: CertificateDer<'static>) -> PortResult<Self> {
        let provider = provider();
        let verifier = Pinned {
            cert,
            algorithms: provider.signature_verification_algorithms,
        };
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| PortError::Io(e.to_string()))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth();
        Ok(Self {
            port,
            tls: tokio_rustls::TlsConnector::from(Arc::new(config)),
        })
    }

    /// Sends one request within `within`: `authorization` is the header's
    /// value, `json` the body.
    ///
    /// # Errors
    /// Not reachable, not the pinned server, too slow, or an answer that
    /// is not HTTP.
    pub(crate) async fn call(
        &self,
        (method, path): (&str, &str),
        authorization: Option<&str>,
        json: Option<&[u8]>,
        within: Duration,
    ) -> PortResult<Response> {
        tokio::time::timeout(within, self.exchange(method, path, authorization, json))
            .await
            .map_err(|_| PortError::Timeout)?
    }

    async fn exchange(
        &self,
        method: &str,
        path: &str,
        authorization: Option<&str>,
        json: Option<&[u8]>,
    ) -> PortResult<Response> {
        let io = |e: std::io::Error| PortError::Io(e.to_string());
        let tcp = tokio::net::TcpStream::connect(("127.0.0.1", self.port))
            .await
            .map_err(|e| PortError::Refused(format!("Sunshine is not answering: {e}")))?;
        let name = ServerName::IpAddress(std::net::Ipv4Addr::LOCALHOST.into());
        let mut tls = self
            .tls
            .connect(name, tcp)
            .await
            .map_err(|e| PortError::Refused(format!("Sunshine's TLS: {e}")))?;
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nAccept: application/json\r\n",
            self.port
        );
        if let Some(value) = authorization {
            head.push_str("Authorization: ");
            head.push_str(value);
            head.push_str("\r\n");
        }
        if let Some(body) = json {
            let _ = write!(
                head,
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                body.len()
            );
        }
        head.push_str("\r\n");
        tls.write_all(head.as_bytes()).await.map_err(io)?;
        if let Some(body) = json {
            tls.write_all(body).await.map_err(io)?;
        }
        tls.flush().await.map_err(io)?;
        let mut raw = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let ended = match tls.read(&mut chunk).await {
                Ok(0) => true,
                Ok(n) => {
                    raw.extend_from_slice(&chunk[..n]);
                    if raw.len() > MAX_RESPONSE {
                        return Err(PortError::Corrupt(
                            "Sunshine's answer is too long".to_owned(),
                        ));
                    }
                    false
                }
                // Servers that close without TLS's goodbye: the answer is
                // whole when its own framing says so.
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => true,
                Err(e) => return Err(io(e)),
            };
            // Whole as soon as its framing says so, not when it closes.
            if let Some(response) = parse(&raw, ended)? {
                return Ok(response);
            }
        }
    }
}

/// An HTTP/1.1 response from what was read of it so far: `None` while
/// more is to come, the response once its framing (a length, the last
/// chunk) says it is whole, or, framed by neither, once the connection
/// has `ended`.
///
/// # Errors
/// Not an HTTP response, or one the connection cut short.
pub(crate) fn parse(raw: &[u8], ended: bool) -> PortResult<Option<Response>> {
    let corrupt = |why: &str| PortError::Corrupt(format!("Sunshine's answer: {why}"));
    let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return if ended {
            Err(corrupt("no end of headers"))
        } else {
            Ok(None)
        };
    };
    let head = std::str::from_utf8(&raw[..end]).map_err(|_| corrupt("headers are not text"))?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let mut words = status_line.split(' ');
    if !words.next().is_some_and(|v| v.starts_with("HTTP/1.")) {
        return Err(corrupt("no status line"));
    }
    let status = words
        .next()
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| corrupt("no status code"))?;
    let mut length = None;
    let mut chunked = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            return Err(corrupt("a header without a colon"));
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            length = Some(
                value
                    .parse::<usize>()
                    .map_err(|_| corrupt("a bad Content-Length"))?,
            );
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            chunked = value.eq_ignore_ascii_case("chunked");
        }
    }
    let rest = &raw[end + 4..];
    let body = if chunked {
        dechunk(rest).map_err(|()| corrupt("bad chunks"))?
    } else if let Some(length) = length {
        rest.get(..length).map(<[u8]>::to_vec)
    } else if ended {
        Some(rest.to_vec())
    } else {
        None
    };
    match body {
        Some(body) => Ok(Some(Response { status, body })),
        None if ended => Err(corrupt("cut short")),
        None => Ok(None),
    }
}

/// A chunked body: `None` until its last chunk has come.
///
/// # Errors
/// A chunk's size is not a hexadecimal number, or a chunk does not end
/// where its size says.
fn dechunk(mut rest: &[u8]) -> Result<Option<Vec<u8>>, ()> {
    let mut body = Vec::new();
    loop {
        let Some(line_end) = rest.windows(2).position(|w| w == b"\r\n") else {
            return Ok(None);
        };
        let size_text = std::str::from_utf8(&rest[..line_end]).map_err(drop)?;
        let size_text = size_text.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_text, 16).map_err(drop)?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            // The trailers' end: what a whole body ends with.
            return Ok(rest.windows(2).any(|w| w == b"\r\n").then_some(body));
        }
        let Some(data) = rest.get(..size) else {
            return Ok(None);
        };
        body.extend_from_slice(data);
        rest = &rest[size..];
        match rest.get(..2) {
            None | Some(b"\r") => return Ok(None),
            Some(b"\r\n") => rest = &rest[2..],
            Some(_) => return Err(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    fn whole(raw: &[u8]) -> super::Response {
        parse(raw, true).unwrap().unwrap()
    }

    #[test]
    fn a_response_with_a_length() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nX: y\r\n\r\n{}trailing";
        let r = whole(raw);
        assert_eq!((r.status, r.body.as_slice()), (200, &b"{}"[..]));
        // Whole once its length has come, without waiting for the close.
        assert!(parse(raw, false).unwrap().is_some());
        assert!(parse(&raw[..raw.len() - 9], false).unwrap().is_none());
    }

    #[test]
    fn a_chunked_response() {
        let raw = b"HTTP/1.1 401 Unauthorized\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;x=1\r\nde\r\n0\r\n\r\n";
        let r = whole(raw);
        assert_eq!((r.status, r.body.as_slice()), (401, &b"abcde"[..]));
        assert!(parse(raw, false).unwrap().is_some());
        // Every prefix short of the end is waited on, or cut short if the
        // connection ended there.
        let headers = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        for cut in headers..raw.len() {
            assert!(parse(&raw[..cut], false).unwrap().is_none(), "{cut}");
            assert!(parse(&raw[..cut], true).is_err(), "{cut}");
        }
    }

    #[test]
    fn a_response_until_close() {
        let raw = b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /welcome\r\n\r\n";
        assert!(
            parse(raw, false).unwrap().is_none(),
            "unframed: until it closes"
        );
        let r = whole(raw);
        assert_eq!((r.status, r.body.len()), (307, 0));
    }

    #[test]
    fn broken_responses_are_refused() {
        assert!(parse(b"HTTP/1.1 200 OK\r\n", true).is_err());
        assert!(parse(b"SSH-2.0\r\n\r\n", true).is_err());
        assert!(parse(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nshort", true).is_err());
        let bad = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n";
        assert!(parse(bad, false).is_err(), "refused before the close");
        let overrun = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nabc\r\n";
        assert!(
            parse(overrun, false).is_err(),
            "a chunk longer than it said"
        );
        assert!(parse(b"HTTP/1.1 200 OK\r\nno colon\r\n\r\n", true).is_err());
    }
}
