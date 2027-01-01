//! TLS leaf-certificate SHA-256 fingerprint pinning for desktop HTTP and WebSocket transports.

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, Error as TlsError, OtherError, SignatureScheme};
use sha2::{Digest, Sha256};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug)]
struct PinMismatchError {
    expected: String,
    actual: String,
}

impl fmt::Display for PinMismatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "TLS certificate SHA-256 pin mismatch (expected {}, got {})",
            self.expected, self.actual
        )
    }
}

impl std::error::Error for PinMismatchError {}

/// Parse a user-supplied SHA-256 certificate fingerprint.
/// Accepts optional `sha256:` prefix and optional `:`, `-`, or whitespace separators.
pub fn parse_sha256_pin(raw: &str) -> Result<[u8; 32], String> {
    let trimmed = raw.trim();
    let without_prefix = trimmed
        .strip_prefix("sha256:")
        .or_else(|| trimmed.strip_prefix("SHA256:"))
        .unwrap_or(trimmed);
    let hex: String = without_prefix
        .chars()
        .filter(|c| !matches!(c, ':' | '-' | ' ' | '\t'))
        .collect();
    if hex.len() != 64 {
        return Err(format!(
            "invalid SHA-256 certificate pin: expected 64 hex characters, got {}",
            hex.len()
        ));
    }
    let mut out = [0u8; 32];
    for (i, chunk) in hex.as_bytes().chunks_exact(2).enumerate() {
        let hi = decode_hex_nibble(chunk[0])
            .ok_or_else(|| "invalid hex character in SHA-256 certificate pin".to_owned())?;
        let lo = decode_hex_nibble(chunk[1])
            .ok_or_else(|| "invalid hex character in SHA-256 certificate pin".to_owned())?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn decode_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn encode_hex(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn constant_time_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Debug)]
struct PinnedCertVerifier {
    expected: [u8; 32],
    provider: Arc<CryptoProvider>,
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
        let actual_digest = Sha256::digest(end_entity.as_ref());
        let mut actual = [0u8; 32];
        actual.copy_from_slice(&actual_digest);
        if constant_time_eq(&self.expected, &actual) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(TlsError::InvalidCertificate(CertificateError::Other(
                OtherError(Arc::new(PinMismatchError {
                    expected: encode_hex(&self.expected),
                    actual: encode_hex(&actual),
                })),
            )))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Normalize an optional pin string; blank strings are treated as None.
pub fn normalize_optional_pin(pin: Option<&str>) -> Option<&str> {
    pin.map(str::trim).filter(|s| !s.is_empty())
}

/// Build a rustls ClientConfig enforcing a leaf-certificate SHA-256 fingerprint pin.
pub fn build_pinned_tls_config(pin: &str) -> Result<ClientConfig, String> {
    let expected = parse_sha256_pin(pin)?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = Arc::new(PinnedCertVerifier {
        expected,
        provider: provider.clone(),
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("failed to configure TLS versions: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(config)
}

/// Build a reqwest HTTP client with optional SHA-256 certificate pinning and timeout.
pub fn build_http_client(
    cert_sha256_pin: Option<&str>,
    timeout: Option<Duration>,
) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
    if let Some(t) = timeout {
        builder = builder.timeout(t);
    }
    if let Some(pin) = normalize_optional_pin(cert_sha256_pin) {
        let tls = build_pinned_tls_config(pin)?;
        builder = builder.use_preconfigured_tls(tls);
    }
    builder
        .build()
        .map_err(|e| format!("failed to build HTTP client: {e}"))
}

/// Build an optional tokio-tungstenite TLS connector enforcing a SHA-256 certificate pin.
pub fn build_ws_connector(
    cert_sha256_pin: Option<&str>,
) -> Result<Option<tokio_tungstenite::Connector>, String> {
    match normalize_optional_pin(cert_sha256_pin) {
        Some(pin) => {
            let tls = build_pinned_tls_config(pin)?;
            Ok(Some(tokio_tungstenite::Connector::Rustls(Arc::new(tls))))
        }
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use rustls::pki_types::PrivateKeyDer;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    fn generate_test_cert() -> (Vec<u8>, Vec<u8>, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let key_path = dir.path().join("key.pem");
        let cert_path = dir.path().join("cert.pem");
        let status = std::process::Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:prime256v1",
                "-keyout",
                key_path.to_str().unwrap(),
                "-out",
                cert_path.to_str().unwrap(),
                "-days",
                "1",
                "-nodes",
                "-subj",
                "/CN=127.0.0.1",
                "-addext",
                "subjectAltName=IP:127.0.0.1,DNS:localhost",
            ])
            .output()
            .expect("openssl req");
        assert!(
            status.status.success(),
            "openssl failed: {}",
            String::from_utf8_lossy(&status.stderr)
        );
        let cert_der = std::process::Command::new("openssl")
            .args(["x509", "-in", cert_path.to_str().unwrap(), "-outform", "DER"])
            .output()
            .expect("openssl x509")
            .stdout;
        let key_der = std::process::Command::new("openssl")
            .args(["pkcs8", "-topk8", "-nocrypt", "-in", key_path.to_str().unwrap(), "-outform", "DER"])
            .output()
            .expect("openssl pkcs8")
            .stdout;
        let digest = Sha256::digest(&cert_der);
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&digest);
        (cert_der, key_der, encode_hex(&arr))
    }

    fn make_acceptor(cert_der: Vec<u8>, key_der: Vec<u8>) -> TlsAcceptor {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(cert_der)],
                PrivateKeyDer::Pkcs8(key_der.into()),
            )
            .unwrap();
        TlsAcceptor::from(Arc::new(cfg))
    }

    #[test]
    fn parse_sha256_pin_accepts_common_formats_and_rejects_bad_input() {
        let raw = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let a = parse_sha256_pin(raw).unwrap();
        let b = parse_sha256_pin(
            "sha256:01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF",
        )
        .unwrap();
        assert_eq!(a, b);
        assert!(parse_sha256_pin("abcd").is_err());
        assert!(parse_sha256_pin(&"z".repeat(64)).is_err());
    }

    #[tokio::test]
    async fn https_pin_matching_succeeds_and_mismatch_fails() {
        let (cert_der, key_der, pin) = generate_test_cert();
        let acceptor = make_acceptor(cert_der, key_der);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (tcp, _) = listener.accept().await.unwrap();
                let acc = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(mut tls) = acc.accept(tcp).await {
                        let mut buf = [0u8; 1024];
                        let _ = tls.read(&mut buf).await;
                        let _ = tls
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                            .await;
                        let _ = tls.shutdown().await;
                    }
                });
            }
        });

        let url = format!("https://127.0.0.1:{port}/api/health");

        // Matching pin succeeds
        let ok_client = build_http_client(Some(&pin), Some(Duration::from_secs(5))).unwrap();
        let resp = ok_client.get(&url).send().await.expect("matching pin should succeed");
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(resp.text().await.unwrap(), "ok");

        // Mismatched pin fails
        let wrong_pin = "0".repeat(64);
        let bad_client = build_http_client(Some(&wrong_pin), Some(Duration::from_secs(5))).unwrap();
        let err = bad_client.get(&url).send().await.expect_err("mismatched pin must fail");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("pin mismatch") || msg.contains("InvalidCertificate") || msg.contains("certificate"),
            "unexpected error: {msg}"
        );

        server.abort();
    }

    #[tokio::test]
    async fn wss_pin_matching_succeeds_and_mismatch_fails() {
        let (cert_der, key_der, pin) = generate_test_cert();
        let acceptor = make_acceptor(cert_der, key_der);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (tcp, _) = listener.accept().await.unwrap();
                let acc = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(tls) = acc.accept(tcp).await {
                        if let Ok(mut ws) = tokio_tungstenite::accept_async(tls).await {
                            if let Some(Ok(msg)) = ws.next().await {
                                let _ = ws.send(msg).await;
                            }
                        }
                    }
                });
            }
        });

        let url = format!("wss://127.0.0.1:{port}/ws");

        // Matching pin succeeds
        let ok_conn = build_ws_connector(Some(&pin)).unwrap();
        let (mut ws, _) = tokio_tungstenite::connect_async_tls_with_config(&url, None, false, ok_conn)
            .await
            .expect("matching WSS pin should succeed");
        ws.send(tokio_tungstenite::tungstenite::Message::Text("ping-pin".into()))
            .await
            .unwrap();
        let reply = ws.next().await.unwrap().unwrap();
        assert_eq!(reply.into_text().unwrap(), "ping-pin");

        // Mismatched pin fails
        let wrong_pin = "f".repeat(64);
        let bad_conn = build_ws_connector(Some(&wrong_pin)).unwrap();
        let err = tokio_tungstenite::connect_async_tls_with_config(&url, None, false, bad_conn)
            .await
            .expect_err("mismatched WSS pin must fail");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("pin mismatch") || msg.contains("InvalidCertificate") || msg.contains("certificate"),
            "unexpected WSS error: {msg}"
        );

        server.abort();
    }
}
