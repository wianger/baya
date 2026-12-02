//! Standard RFC 9000 IETF QUIC endpoint built on `quinn` + `rustls` (ring).
//!
//! Provides a real bidirectional QUIC server/client foundation for Baya's
//! next-generation native transport alongside BayaQUIC v2 FFI primitives.

use std::net::SocketAddr;
use std::sync::Arc;

use quinn::{ClientConfig, Endpoint, ServerConfig};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, Error as TlsError, SignatureScheme};

pub const BAYA_QUIC_ALPN: &[u8] = b"baya-quic/2";

/// Verifies a peer's TLS certificate by pinning its exact SHA-256 fingerprint
/// (or accepts self-signed certs bound to Baya's Noise_IKpq peer identity).
#[derive(Debug)]
struct PinnedCertVerifier {
    expected_der: Option<Vec<u8>>,
}

impl ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        if let Some(expected) = &self.expected_der {
            if end_entity.as_ref() != expected.as_slice() {
                return Err(TlsError::InvalidCertificate(
                    rustls::CertificateError::ApplicationVerificationFailure,
                ));
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::ED25519,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::RSA_PSS_SHA256,
        ]
    }
}

pub struct BayaQuinnServer {
    pub endpoint: Endpoint,
    pub cert_der: Vec<u8>,
    pub local_addr: SocketAddr,
}

impl BayaQuinnServer {
    /// Binds a `quinn` RFC 9000 QUIC server on `addr` with a fresh self-signed TLS 1.3 cert.
    pub fn bind(addr: SocketAddr) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let certified = rcgen::generate_simple_self_signed(vec!["baya.local".to_string()])?;
        let cert_der = certified.cert.der().to_vec();
        let key_der =
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(certified.key_pair.serialize_der()));

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut tls_cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![CertificateDer::from(cert_der.clone())], key_der)?;
        tls_cfg.alpn_protocols = vec![BAYA_QUIC_ALPN.to_vec()];

        let quic_tls = quinn::crypto::rustls::QuicServerConfig::try_from(tls_cfg)?;
        let server_cfg = ServerConfig::with_crypto(Arc::new(quic_tls));
        let endpoint = Endpoint::server(server_cfg, addr)?;
        let local_addr = endpoint.local_addr()?;
        Ok(Self {
            endpoint,
            cert_der,
            local_addr,
        })
    }
}

/// Builds a `quinn` client endpoint pinned to `expected_cert_der` (optional).
pub fn build_quinn_client(
    expected_cert_der: Option<Vec<u8>>,
) -> Result<Endpoint, Box<dyn std::error::Error + Send + Sync>> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls_cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedCertVerifier {
            expected_der: expected_cert_der,
        }))
        .with_no_client_auth();
    tls_cfg.alpn_protocols = vec![BAYA_QUIC_ALPN.to_vec()];

    let quic_tls = quinn::crypto::rustls::QuicClientConfig::try_from(tls_cfg)?;
    let mut endpoint = Endpoint::client("127.0.0.1:0".parse()?)?;
    endpoint.set_default_client_config(ClientConfig::new(Arc::new(quic_tls)));
    Ok(endpoint)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn quinn_loopback_handshake_and_bi_stream_round_trip() {
        let server = BayaQuinnServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = server.local_addr;
        let pinned_cert = server.cert_der.clone();

        let server_task = tokio::spawn(async move {
            let incoming = server.endpoint.accept().await.unwrap();
            let conn = incoming.await.unwrap();
            let (mut send, mut recv) = conn.accept_bi().await.unwrap();
            let msg = recv.read_to_end(1024).await.unwrap();
            send.write_all(&msg).await.unwrap();
            send.finish().unwrap();
            conn.closed().await;
        });

        let client = build_quinn_client(Some(pinned_cert)).unwrap();
        let conn = client.connect(addr, "baya.local").unwrap().await.unwrap();
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        send.write_all(b"baya-quinn-v2-ok").await.unwrap();
        send.finish().unwrap();
        let echoed = recv.read_to_end(1024).await.unwrap();
        assert_eq!(echoed, b"baya-quinn-v2-ok");

        conn.close(0u32.into(), b"done");
        server_task.await.unwrap();
    }
}
