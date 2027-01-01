//! Cookie-free multi-server HTTP and WebSocket transport layer for microcrab-desktop.
//! Injects Authorization: Bearer, exact server Origin, and X-MicroCrab-Vault-Key.

use crate::state::DesktopState;
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use reqwest::header::{AUTHORIZATION, COOKIE, HeaderMap, HeaderName, HeaderValue, ORIGIN};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use tauri::ipc::Channel;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use url::Url;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpRequestPayload {
    pub url: String,
    pub method: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub body_base64: Option<String>,
    #[serde(default)]
    pub server_id: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpResponsePayload {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body_base64: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WsOpenPayload {
    pub url: String,
    #[serde(default)]
    pub protocols: Vec<String>,
    #[serde(default)]
    pub server_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum WsOutboundFrame {
    Text { data: String },
    Binary {
        #[serde(rename = "dataBase64")]
        data_base64: String,
    },
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum WsEvent {
    Open {
        #[serde(skip_serializing_if = "Option::is_none")]
        protocol: Option<String>,
    },
    Text { data: String },
    Binary {
        #[serde(rename = "dataBase64")]
        data_base64: String,
    },
    Error { message: String },
    Close {
        code: u16,
        reason: String,
        #[serde(rename = "wasClean")]
        was_clean: bool,
    },
}

enum WsCommand {
    Send(Message),
    Close(u16, String),
}

pub struct TransportManager {
    http: reqwest::Client,
    next_ws_id: AtomicU64,
    sockets: Arc<Mutex<HashMap<u64, mpsc::UnboundedSender<WsCommand>>>>,
}

impl Default for TransportManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TransportManager {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("failed to build reqwest client");
        Self {
            http,
            next_ws_id: AtomicU64::new(1),
            sockets: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Derive canonical http(s) origin from a URL (mapping ws->http, wss->https).
    pub fn derive_origin(url: &Url) -> Result<String, String> {
        let scheme = match url.scheme() {
            "http" | "ws" => "http",
            "https" | "wss" => "https",
            other => return Err(format!("unsupported scheme: {other}")),
        };
        let host = url
            .host_str()
            .ok_or_else(|| "URL missing host".to_owned())?;
        match url.port() {
            Some(port) => Ok(format!("{scheme}://{host}:{port}")),
            None => Ok(format!("{scheme}://{host}")),
        }
    }

    /// Resolve relative URLs against the selected server profile origin.
    pub fn resolve_target_url(
        raw_url: &str,
        state: &DesktopState,
        server_id: Option<&str>,
    ) -> Result<(Url, String), String> {
        if let Ok(parsed) = Url::parse(raw_url) {
            let origin = Self::derive_origin(&parsed)?;
            return Ok((parsed, origin));
        }
        let server = state
            .get_server(server_id)
            .ok_or_else(|| "no active server profile configured".to_owned())?;
        let base = Url::parse(&server.origin)
            .map_err(|_| "invalid configured server origin".to_owned())?;
        let joined = base
            .join(raw_url)
            .map_err(|_| "failed to resolve relative URL against server origin".to_owned())?;
        let origin = Self::derive_origin(&joined)?;
        Ok((joined, origin))
    }

    /// Build sanitized headers: strip Cookie, inject exact server Origin, Bearer token, and Vault key.
    pub fn build_headers(
        input_headers: &[(String, String)],
        origin: &str,
        bearer_token: Option<&str>,
        vault_key: Option<&str>,
    ) -> Result<HeaderMap, String> {
        let mut map = HeaderMap::new();
        for (k, v) in input_headers {
            if k.eq_ignore_ascii_case("cookie")
                || k.eq_ignore_ascii_case("origin")
                || k.eq_ignore_ascii_case("authorization")
            {
                continue;
            }
            let name = HeaderName::from_bytes(k.as_bytes())
                .map_err(|_| format!("invalid header name: {k}"))?;
            let val = HeaderValue::from_str(v)
                .map_err(|_| format!("invalid header value for {k}"))?;
            map.append(name, val);
        }
        map.remove(COOKIE);
        map.insert(
            ORIGIN,
            HeaderValue::from_str(origin).map_err(|_| "invalid origin header".to_owned())?,
        );
        if let Some(token) = bearer_token {
            let val = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| "invalid bearer token header".to_owned())?;
            map.insert(AUTHORIZATION, val);
        }
        if let Some(vkey) = vault_key {
            let name = HeaderName::from_static("x-microcrab-vault-key");
            let val = HeaderValue::from_str(vkey)
                .map_err(|_| "invalid vault key header".to_owned())?;
            map.insert(name, val);
        }
        Ok(map)
    }

    pub async fn execute_http(
        &self,
        req: HttpRequestPayload,
        state: &DesktopState,
    ) -> Result<HttpResponsePayload, String> {
        let (target_url, origin) =
            Self::resolve_target_url(&req.url, state, req.server_id.as_deref())?;
        let secrets = state.get_secrets(req.server_id.as_deref());
        let headers = Self::build_headers(
            &req.headers,
            &origin,
            secrets.as_ref().and_then(|s| s.bearer_token.as_deref()),
            secrets.as_ref().and_then(|s| s.vault_key.as_deref()),
        )?;
        let method = reqwest::Method::from_bytes(req.method.as_bytes())
            .map_err(|_| format!("invalid HTTP method: {}", req.method))?;

        let pin = state
            .get_server(req.server_id.as_deref())
            .and_then(|s| s.cert_sha256_pin);
        let client = if crate::tls::normalize_optional_pin(pin.as_deref()).is_some() {
            crate::tls::build_http_client(pin.as_deref(), None)?
        } else {
            self.http.clone()
        };
        let mut builder = client.request(method, target_url).headers(headers);
        if let Some(body_b64) = req.body_base64 {
            let bytes = STANDARD
                .decode(body_b64)
                .map_err(|_| "invalid request body base64".to_owned())?;
            builder = builder.body(bytes);
        }

        let resp = builder
            .send()
            .await
            .map_err(|e| format!("HTTP transport error: {e}"))?;
        let status = resp.status().as_u16();
        let resp_headers: Vec<(String, String)> = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| {
                v.to_str()
                    .ok()
                    .map(|val| (k.as_str().to_owned(), val.to_owned()))
            })
            .collect();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("HTTP body read error: {e}"))?;
        Ok(HttpResponsePayload {
            status,
            headers: resp_headers,
            body_base64: STANDARD.encode(&bytes),
        })
    }

    pub async fn open_ws(
        &self,
        req: WsOpenPayload,
        on_event: Channel<WsEvent>,
        state: &DesktopState,
    ) -> Result<u64, String> {
        let (target_url, origin) =
            Self::resolve_target_url(&req.url, state, req.server_id.as_deref())?;
        let secrets = state.get_secrets(req.server_id.as_deref());

        let mut ws_req = target_url
            .as_str()
            .into_client_request()
            .map_err(|e| format!("invalid WS request: {e}"))?;
        ws_req.headers_mut().insert(
            ORIGIN,
            HeaderValue::from_str(&origin).map_err(|_| "invalid WS Origin".to_owned())?,
        );
        if let Some(token) = secrets.as_ref().and_then(|s| s.bearer_token.as_deref()) {
            ws_req.headers_mut().insert(
                AUTHORIZATION,
                HeaderValue::from_str(&format!("Bearer {token}"))
                    .map_err(|_| "invalid WS Bearer token".to_owned())?,
            );
        }
        if !req.protocols.is_empty() {
            let joined = req.protocols.join(", ");
            if let Ok(val) = HeaderValue::from_str(&joined) {
                ws_req.headers_mut().insert("Sec-WebSocket-Protocol", val);
            }
        }

        let pin = state
            .get_server(req.server_id.as_deref())
            .and_then(|s| s.cert_sha256_pin);
        let connector = crate::tls::build_ws_connector(pin.as_deref())?;
        let (ws_stream, response) =
            tokio_tungstenite::connect_async_tls_with_config(ws_req, None, false, connector)
                .await
                .map_err(|e| format!("WebSocket connect failed: {e}"))?;

        let negotiated_protocol = response
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);

        let id = self.next_ws_id.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = mpsc::unbounded_channel::<WsCommand>();
        if let Ok(mut guard) = self.sockets.lock() {
            guard.insert(id, tx);
        }

        let _ = on_event.send(WsEvent::Open {
            protocol: negotiated_protocol,
        });

        let sockets = self.sockets.clone();
        tokio::spawn(async move {
            let (mut write, mut read) = ws_stream.split();
            let writer = tokio::spawn(async move {
                while let Some(cmd) = rx.recv().await {
                    match cmd {
                        WsCommand::Send(msg) => {
                            if write.send(msg).await.is_err() {
                                break;
                            }
                        }
                        WsCommand::Close(code, reason) => {
                            let frame = tokio_tungstenite::tungstenite::protocol::CloseFrame {
                                code: tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode::from(code),
                                reason: reason.into(),
                            };
                            let _ = write.send(Message::Close(Some(frame))).await;
                            break;
                        }
                    }
                }
            });

            let mut close_code = 1006u16;
            let mut close_reason = String::new();
            let mut was_clean = false;

            while let Some(next) = read.next().await {
                match next {
                    Ok(Message::Text(text)) => {
                        let _ = on_event.send(WsEvent::Text {
                            data: text.to_string(),
                        });
                    }
                    Ok(Message::Binary(bin)) => {
                        let _ = on_event.send(WsEvent::Binary {
                            data_base64: STANDARD.encode(&bin),
                        });
                    }
                    Ok(Message::Close(frame)) => {
                        was_clean = true;
                        if let Some(f) = frame {
                            close_code = f.code.into();
                            close_reason = f.reason.to_string();
                        } else {
                            close_code = 1000;
                        }
                        break;
                    }
                    Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {}
                    Err(err) => {
                        let _ = on_event.send(WsEvent::Error {
                            message: err.to_string(),
                        });
                        close_reason = err.to_string();
                        break;
                    }
                }
            }

            writer.abort();
            if let Ok(mut guard) = sockets.lock() {
                guard.remove(&id);
            }
            let _ = on_event.send(WsEvent::Close {
                code: close_code,
                reason: close_reason,
                was_clean,
            });
        });

        Ok(id)
    }

    pub fn send_ws(&self, id: u64, frame: WsOutboundFrame) -> Result<(), String> {
        let tx = self
            .sockets
            .lock()
            .map_err(|_| "socket table lock poisoned".to_owned())?
            .get(&id)
            .cloned()
            .ok_or_else(|| "WebSocket not found".to_owned())?;
        let msg = match frame {
            WsOutboundFrame::Text { data } => Message::Text(data.into()),
            WsOutboundFrame::Binary { data_base64 } => {
                let bytes = STANDARD
                    .decode(data_base64)
                    .map_err(|_| "invalid WS binary base64".to_owned())?;
                Message::Binary(bytes.into())
            }
        };
        tx.send(WsCommand::Send(msg))
            .map_err(|_| "WebSocket writer closed".to_owned())
    }

    pub fn close_all(&self) {
        let ids: Vec<u64> = self.sockets.lock().map(|s| s.keys().copied().collect()).unwrap_or_default();
        for id in ids {
            let _ = self.close_ws(id, 1000, "work mode changed".into());
        }
    }

    pub fn close_ws(&self, id: u64, code: u16, reason: String) -> Result<(), String> {
        let tx = self
            .sockets
            .lock()
            .map_err(|_| "socket table lock poisoned".to_owned())?
            .remove(&id);
        if let Some(tx) = tx {
            let _ = tx.send(WsCommand::Close(code, reason));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ServerProfile;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn headers_strip_cookie_and_inject_origin_bearer_vault() {
        let input = vec![
            ("Cookie".into(), "microcrab_session=bad".into()),
            ("Origin".into(), "http://tauri.localhost".into()),
            ("Authorization".into(), "Bearer spoofed".into()),
            ("Accept".into(), "application/json".into()),
        ];
        let headers = TransportManager::build_headers(
            &input,
            "https://mc.example.com",
            Some("real-jwt"),
            Some("vault-key-1"),
        )
        .unwrap();
        assert!(headers.get(COOKIE).is_none());
        assert_eq!(headers.get(ORIGIN).unwrap(), "https://mc.example.com");
        assert_eq!(headers.get(AUTHORIZATION).unwrap(), "Bearer real-jwt");
        assert_eq!(
            headers.get("x-microcrab-vault-key").unwrap(),
            "vault-key-1"
        );
        assert_eq!(headers.get("accept").unwrap(), "application/json");
    }

    #[tokio::test]
    async fn execute_http_sends_bearer_and_exact_origin_without_cookies() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let origin = format!("http://127.0.0.1:{}", addr.port());

        let server_task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = r#"{"ok":true}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            req
        });

        let state = DesktopState::default();
        state.upsert_server(ServerProfile {
            id: "s1".into(),
            label: "Local Test".into(),
            origin: origin.clone(),
            custom_origin: None,
            cert_sha256_pin: None,
        });
        state.set_bearer_token("s1", Some("jwt-123".into()));
        state.set_vault_key("s1", Some("vk-abc".into()));

        let tm = TransportManager::new();
        let resp = tm
            .execute_http(
                HttpRequestPayload {
                    url: "/api/health".into(),
                    method: "GET".into(),
                    headers: vec![("Cookie".into(), "should_drop=1".into())],
                    body_base64: None,
                    server_id: Some("s1".into()),
                },
                &state,
            )
            .await
            .unwrap();
        assert_eq!(resp.status, 200);
        let decoded_body = String::from_utf8(STANDARD.decode(resp.body_base64).unwrap()).unwrap();
        assert_eq!(decoded_body, r#"{"ok":true}"#);

        let raw_req = server_task.await.unwrap();
        let lower = raw_req.to_ascii_lowercase();
        assert!(lower.contains(&format!("origin: {}", origin.to_ascii_lowercase())));
        assert!(raw_req.contains("Bearer jwt-123"));
        assert!(raw_req.contains("vk-abc"));
        assert!(!lower.contains("cookie:"));
    }
}
