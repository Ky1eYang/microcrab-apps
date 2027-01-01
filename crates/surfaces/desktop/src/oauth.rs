//! RFC 8252 loopback OAuth2 login flow + PKCE S256 for microcrab-server desktop endpoints.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopOAuthStartResult {
    pub authorize_url: String,
    pub redirect_uri: String,
    pub state: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopExchangeResponse {
    pub access_token: String,
    pub token_type: String,
    pub principal: serde_json::Value,
    #[serde(default)]
    pub effective_role: Option<serde_json::Value>,
}

pub fn generate_random_base64url(num_bytes: usize) -> Result<String, String> {
    let mut bytes = vec![0u8; num_bytes];
    getrandom::fill(&mut bytes).map_err(|e| format!("CSPRNG failed: {e}"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub fn pkce_s256_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

pub fn build_desktop_authorize_url(
    server_origin: &str,
    redirect_uri: &str,
    code_challenge: &str,
    state: &str,
    login_hint: Option<&str>,
) -> Result<String, String> {
    let mut url = Url::parse(server_origin)
        .map_err(|_| "invalid server origin".to_owned())?
        .join("/api/auth/desktop/login")
        .map_err(|_| "failed to construct desktop login URL".to_owned())?;
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("redirect_uri", redirect_uri);
        qp.append_pair("code_challenge", code_challenge);
        qp.append_pair("code_challenge_method", "S256");
        qp.append_pair("state", state);
        if let Some(hint) = login_hint {
            qp.append_pair("login_hint", hint);
        }
    }
    Ok(url.into())
}

pub fn parse_loopback_callback_query(http_request_head: &str) -> Result<HashMap<String, String>, String> {
    let first_line = http_request_head
        .lines()
        .next()
        .ok_or_else(|| "empty loopback HTTP request".to_owned())?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    if method != "GET" || !target.starts_with("/callback") {
        return Err("unexpected loopback request path".to_owned());
    }
    let dummy = Url::parse(&format!("http://127.0.0.1{target}"))
        .map_err(|_| "invalid loopback callback URL".to_owned())?;
    Ok(dummy
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect())
}

/// Bind an ephemeral loopback listener on 127.0.0.1:0, wait for a single OAuth callback,
/// and return (code, state) or an error.
pub async fn await_loopback_callback(
    listener: TcpListener,
    expected_state: &str,
) -> Result<String, String> {
    let (mut stream, _) = listener
        .accept()
        .await
        .map_err(|e| format!("loopback accept failed: {e}"))?;
    let mut buf = vec![0u8; 8192];
    let n = stream
        .read(&mut buf)
        .await
        .map_err(|e| format!("loopback read failed: {e}"))?;
    let req = String::from_utf8_lossy(&buf[..n]);
    let params = parse_loopback_callback_query(&req)?;

    let body = "<!doctype html><html><head><meta charset='utf-8'><title>MicroCrab</title></head><body style='font-family:system-ui;padding:32px'><h2>Sign-in complete</h2><p>You can close this browser tab and return to MicroCrab.</p></body></html>";
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.shutdown().await;

    if params.get("state").map(String::as_str) != Some(expected_state) {
        return Err("OAuth state mismatch".to_owned());
    }
    if let Some(err) = params.get("error") {
        return Err(format!("OAuth provider error: {err}"));
    }
    params
        .get("code")
        .cloned()
        .filter(|c| !c.is_empty())
        .ok_or_else(|| "missing authorization code in loopback callback".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_matches_rfc7636_vector() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            pkce_s256_challenge(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn parses_loopback_callback_params() {
        let req = "GET /callback?code=abc123&state=st-9 HTTP/1.1\r\nHost: 127.0.0.1:40000\r\n\r\n";
        let map = parse_loopback_callback_query(req).unwrap();
        assert_eq!(map.get("code").map(String::as_str), Some("abc123"));
        assert_eq!(map.get("state").map(String::as_str), Some("st-9"));
    }
}
