//! Headless E2E harness driving the real microcrab-desktop Rust OAuth2 + TransportManager
//! against a live microcrab-server (auth.dev_oidc = true). Requires Node.js to obtain the
//! descriptor from the same browser host implementation used by the WebView.

use base64::{Engine, engine::general_purpose::STANDARD};
use microcrab_desktop_lib::oauth::{
    DesktopExchangeResponse, await_loopback_callback, build_desktop_authorize_url,
    generate_random_base64url, pkce_s256_challenge,
};
use microcrab_desktop_lib::state::{DesktopState, ServerProfile};
use microcrab_desktop_lib::transport::{
    HttpRequestPayload, TransportManager, WsEvent, WsOpenPayload, WsOutboundFrame,
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
const CONV: &str = "00000000-0000-4000-8000-000000000099";

struct Ws {
    tm: Arc<TransportManager>,
    id: u64,
    rx: mpsc::UnboundedReceiver<Value>,
    fragments: String,
}

impl Ws {
    async fn open(tm: &Arc<TransportManager>, state: &DesktopState, path: &str) -> Result<Self> {
        let (tx, rx) = mpsc::unbounded_channel();
        let channel = tauri::ipc::Channel::<WsEvent>::new(move |body| {
            let value = match body {
                tauri::ipc::InvokeResponseBody::Json(s) => serde_json::from_str(&s).unwrap(),
                tauri::ipc::InvokeResponseBody::Raw(b) => serde_json::from_slice(&b).unwrap(),
            };
            let _ = tx.send(value);
            Ok(())
        });
        let server = state.get_server(Some("e2e")).ok_or("missing server")?;
        let base = server
            .origin
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1);
        let id = tm
            .open_ws(
                WsOpenPayload {
                    url: format!("{base}{path}"),
                    protocols: vec![],
                    server_id: Some("e2e".into()),
                },
                channel,
                state,
            )
            .await?;
        Ok(Self {
            tm: tm.clone(),
            id,
            rx,
            fragments: String::new(),
        })
    }
    fn send(&self, v: Value) -> Result {
        self.tm.send_ws(
            self.id,
            WsOutboundFrame::Text {
                data: v.to_string(),
            },
        )?;
        Ok(())
    }
    fn command(&self, id: &str, method: &str, params: Value) -> Result {
        self.send(json!({"v":1,"type":"command","request_id":id,"method":method,"params":params}))
    }
    async fn next(&mut self) -> Result<Value> {
        loop {
            let e = tokio::time::timeout(Duration::from_secs(75), self.rx.recv())
                .await?
                .ok_or("WebSocket channel ended")?;
            match e["kind"].as_str().unwrap_or("") {
                "text" => {
                    let v: Value = serde_json::from_str(e["data"].as_str().unwrap())?;
                    if v["type"] == "wire.part" {
                        self.fragments.push_str(v["text"].as_str().unwrap());
                        if v["last"] == true {
                            return Ok(serde_json::from_str(&std::mem::take(&mut self.fragments))?);
                        }
                        continue;
                    }
                    return Ok(v);
                }
                "close" => return Err(format!("WebSocket closed: {e}").into()),
                "error" => return Err(format!("WebSocket error: {e}").into()),
                _ => {}
            }
        }
    }
}
impl Drop for Ws {
    fn drop(&mut self) {
        let _ = self.tm.close_ws(self.id, 1000, String::new());
    }
}

async fn http(
    tm: &TransportManager,
    state: &DesktopState,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<(u16, Value)> {
    let r = tm
        .execute_http(
            HttpRequestPayload {
                url: path.into(),
                method: method.into(),
                headers: vec![
                    ("Content-Type".into(), "application/json".into()),
                    ("Accept".into(), "application/json".into()),
                ],
                body_base64: body.map(|b| STANDARD.encode(b.to_string())),
                server_id: Some("e2e".into()),
            },
            state,
        )
        .await?;
    let bytes = STANDARD.decode(r.body_base64)?;
    Ok((
        r.status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

// Stand-in for the WebView browser host, limited to a fresh empty workspace.
// Unsupported operations fail explicitly instead of pretending to execute tools.
fn host_reply(v: &Value) -> Option<Value> {
    let f = &v["frame"];
    let reply = match f["kind"].as_str().unwrap_or("") {
        "ping" => json!({"kind":"pong","lease_generation":f["lease_generation"]}),
        "status" => json!({"kind":"receipt","request_id":f["request_id"],"receipt":null}),
        "request" => {
            let method = f["method"]["method"].as_str().unwrap_or("");
            println!("[E2E] host request: {method}");
            let result = match method {
                "recovery" | "process_inventory" => json!({"Ok":[]}),
                _ => {
                    json!({"Err":{"code":"unsupported","message":"Headless E2E host has no tool execution"}})
                }
            };
            json!({"kind":"response","request_id":f["request_id"],"operation_id":f["operation_id"],"result":result})
        }
        _ => return None,
    };
    Some(
        json!({"lane":"conversation_host","conversation_id":v["conversation_id"],"connection_generation":v["connection_generation"],"frame":reply}),
    )
}

async fn global_result(ws: &mut Ws, id: &str) -> Result<Value> {
    loop {
        let v = ws.next().await?;
        if v["lane"] == "conversation_host" {
            if let Some(reply) = host_reply(&v) {
                ws.send(reply)?;
            }
        } else if v["type"] == "result" && v["request_id"] == id {
            if v["ok"] != true {
                return Err(format!("{id} failed: {}", v["error"]).into());
            }
            return Ok(v["data"].clone());
        }
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

#[tokio::main]
async fn main() -> Result {
    let origin = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "http://127.0.0.1:18580".into());
    println!("[E2E] Target server: {origin}");

    // Step 1: Bind real RFC 8252 loopback listener + PKCE S256
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let code_verifier = generate_random_base64url(32)?;
    let code_challenge = pkce_s256_challenge(&code_verifier);
    let state_param = generate_random_base64url(24)?;
    let authorize_url =
        build_desktop_authorize_url(&origin, &redirect_uri, &code_challenge, &state_param, None)?;

    let expected_state = state_param.clone();
    let loopback_task =
        tokio::spawn(async move { await_loopback_callback(listener, &expected_state).await });

    // Step 2: Simulate system browser visiting authorize_url -> dev-oidc -> /api/auth/callback -> loopback
    let browser = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let r1 = browser.get(&authorize_url).send().await?;
    assert_eq!(
        r1.status().as_u16(),
        307,
        "desktop/login should 307 redirect to IdP"
    );
    let login_cookie = r1
        .headers()
        .get("set-cookie")
        .expect("LOGIN_COOKIE set")
        .to_str()?
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let idp_url = r1.headers().get("location").unwrap().to_str()?.to_owned();

    let r2 = browser.get(&idp_url).send().await?;
    assert!(r2.status().is_redirection());
    let cb_url = r2.headers().get("location").unwrap().to_str()?.to_owned();

    let r3 = browser
        .get(&cb_url)
        .header("Cookie", &login_cookie)
        .send()
        .await?;
    assert!(r3.status().is_redirection());
    let loopback_url = r3.headers().get("location").unwrap().to_str()?.to_owned();
    assert!(loopback_url.starts_with(&redirect_uri));

    let r4 = browser.get(&loopback_url).send().await?;
    assert_eq!(r4.status().as_u16(), 200);

    let desktop_code = loopback_task.await??;
    println!("[E2E] Step 1-2 PASS: loopback received single-use desktop_code");

    // Step 3: Exchange desktop_code + PKCE verifier at POST /api/auth/desktop/exchange
    let desktop_http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let ex_resp = desktop_http
        .post(format!("{origin}/api/auth/desktop/exchange"))
        .header("Origin", &origin)
        .json(&json!({
            "code": desktop_code,
            "code_verifier": code_verifier,
            "redirect_uri": redirect_uri,
        }))
        .send()
        .await?;
    assert_eq!(ex_resp.status().as_u16(), 200);
    let ex: DesktopExchangeResponse = ex_resp.json().await?;
    assert_eq!(ex.token_type, "Bearer");
    let owner = ex.principal["owner"].as_str().unwrap().to_owned();
    println!("[E2E] Step 3 PASS: exchanged Bearer token for owner={owner}");

    // Step 4: Persist Bearer token & 32-byte Vault seed in DesktopState
    let desk_state = DesktopState::new();
    desk_state.secret_store().accept_memory_only_consent();
    desk_state.upsert_server(ServerProfile {
        id: "e2e".into(),
        label: "E2E Dev Server".into(),
        origin: origin.clone(),
        custom_origin: None,
        cert_sha256_pin: None,
    });
    desk_state.persist_bearer_token("e2e", &ex.access_token)?;
    let vault_seed_b64 = desk_state.ensure_vault_key("e2e", &owner)?;
    let vault_key_hex = hex_encode(&STANDARD.decode(&vault_seed_b64)?);
    desk_state.set_vault_key("e2e", Some(vault_key_hex.clone()));
    let tm = TransportManager::new();

    // Verify GET /api/auth/session via cookie-free TransportManager
    let sess_probe = tm
        .execute_http(
            HttpRequestPayload {
                url: "/api/auth/session".into(),
                method: "GET".into(),
                headers: vec![],
                body_base64: None,
                server_id: Some("e2e".into()),
            },
            &desk_state,
        )
        .await?;
    assert_eq!(sess_probe.status, 200);
    let sess_json: Value = serde_json::from_slice(&STANDARD.decode(&sess_probe.body_base64)?)?;
    assert_eq!(sess_json["authenticated"], true);
    println!("[E2E] Step 4 PASS: cookie-free Bearer /api/auth/session authenticated=true");

    // Step 4b: verify the server actually receives and validates the injected vault header.
    let (bad_status, bad_body) = {
        desk_state.set_vault_key("e2e", Some("invalid".into()));
        let r = http(&tm, &desk_state, "GET", "/api/v1/sessions", None).await;
        desk_state.set_vault_key("e2e", Some(vault_key_hex.clone()));
        r?
    };
    assert_eq!(bad_status, 400, "invalid injected vault header: {bad_body}");
    let (ok_status, ok_body) = http(&tm, &desk_state, "GET", "/api/v1/sessions", None).await?;
    assert_eq!(ok_status, 200, "valid injected vault header: {ok_body}");
    println!(
        "[E2E] Vault header PASS: invalid injected key rejected (400), valid key accepted (200)"
    );

    let tm = Arc::new(tm);
    let headers = TransportManager::build_headers(
        &[],
        &origin,
        Some(&ex.access_token),
        Some(&vault_key_hex),
    )?;
    assert_eq!(headers.get("origin").unwrap().to_str()?, origin);
    assert!(headers.contains_key("authorization"));
    assert!(headers.contains_key("x-microcrab-vault-key"));
    assert!(!headers.contains_key("cookie"));

    // Step 5: use the existing browser-host descriptor constructor used by the WebView.
    let mut global = Ws::open(&tm, &desk_state, "/api/v1/ws").await?;
    let browser_id = "00000000-0000-4000-8000-000000000077";
    let workspace_id = "00000000-0000-4000-8000-000000000066";
    let binding = {
        global.command(
            "c-bind",
            "conversation.binding",
            json!({
                "conversation_id":CONV,"browser_id":browser_id,"workspace_id":workspace_id,
                "host_flavor":"browser_sandbox"
            }),
        )?;
        global_result(&mut global, "c-bind").await?
    };
    let module = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../hosts/browser/browser/supervisor.mjs")
        .canonicalize()?;
    let output = std::process::Command::new("node").args([
        "--input-type=module", "-e",
        "import {pathToFileURL} from 'node:url'; const [p,b,w]=process.argv.slice(1); const {BrowserHost}=await import(pathToFileURL(p).href); console.log(JSON.stringify(await BrowserHost.prototype.descriptor.call({options:{browserId:b,workspaceId:w},instance:'00000000-0000-4000-8000-000000000055'})));",
    ]).arg(module).arg(browser_id).arg(workspace_id).output()?;
    if !output.status.success() {
        return Err(format!(
            "browser descriptor failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    let descriptor: Value = serde_json::from_slice(&output.stdout)?;
    global.command(
        "c-attach",
        "conversation.attach",
        json!({
            "conversation_id":CONV,"descriptor":descriptor,"lease_generation":"1",
            "host_flavor":"browser_sandbox","force_takeover":false
        }),
    )?;
    let attached = global_result(&mut global, "c-attach").await?;
    assert_eq!(attached["ready"], true, "host not ready: {attached}");
    assert_eq!(attached["scope"]["binding_id"], binding["binding_id"]);
    println!("[E2E] Browser host PASS: actual BrowserHost descriptor attached and ready");

    let host_task = tokio::spawn(async move {
        while let Ok(v) = global.next().await {
            if v["lane"] == "conversation_host" {
                if let Some(reply) = host_reply(&v) {
                    if global.send(reply).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let (status, created) = http(
        &tm,
        &desk_state,
        "POST",
        "/api/v1/sessions",
        Some(json!({
            "project_id":null,
            "operation_id":"00000000-0000-4000-8000-000000000001",
            "conversation_id":CONV,
            "agent":"coding"
        })),
    )
    .await?;
    assert!(
        status == 200 || status == 201,
        "create session: {status} {created}"
    );
    let session_id = created["id"]
        .as_str()
        .or_else(|| created["session"]["id"].as_str())
        .ok_or_else(|| format!("missing session id: {created}"))?
        .to_owned();
    println!("[E2E] Step 5 PASS: created session_id={session_id}");

    let mut session = Ws::open(
        &tm,
        &desk_state,
        &format!("/api/v1/sessions/{session_id}/ws?protocol=2&delivery_progress=true"),
    )
    .await?;
    let subscription = loop {
        let v = session.next().await?;
        if v["type"] == "error" {
            return Err(format!("subscription failed: {}", v["error"]).into());
        }
        if v["type"] == "subscribed" {
            break v;
        }
    };
    fn find_field<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
        match v {
            Value::Object(m) => m
                .get(key)
                .filter(|x| !x.is_null())
                .or_else(|| m.values().find_map(|x| find_field(x, key))),
            Value::Array(a) => a.iter().find_map(|x| find_field(x, key)),
            _ => None,
        }
    }
    if let Some(digest) = find_field(&subscription, "catalog_digest").and_then(Value::as_str) {
        session.command(
            "cmd-client-bind",
            "client_tools.bind",
            json!({"client_id":"00000000-0000-4000-8000-000000000044","catalog_digest":digest}),
        )?;
        loop {
            let v = session.next().await?;
            if v["type"] == "result" && v["request_id"] == "cmd-client-bind" {
                assert_eq!(v["ok"], true, "client tools bind failed: {}", v["error"]);
                break;
            }
        }
    }
    let (opened, open_body) = http(
        &tm,
        &desk_state,
        "PUT",
        &format!("/api/v1/sessions/{session_id}/runtime"),
        Some(json!({})),
    )
    .await?;
    assert!(
        opened == 200 || opened == 201 || opened == 204,
        "open runtime: {opened} {open_body}"
    );
    println!("[E2E] Session runtime PASS: executor bound and runtime opened");

    // No key in the body: the server must use the key delivered by the desktop HTTP header.
    let (vault_status, vault_body) = http(
        &tm,
        &desk_state,
        "PUT",
        &format!("/api/v1/sessions/{session_id}/vault/unlock"),
        Some(json!({})),
    )
    .await?;
    assert_eq!(vault_status, 200, "header vault unlock: {vault_body}");
    assert_eq!(vault_body["vault_status"], "unlocked");
    println!("[E2E] HTTP vault unlock via X-MicroCrab-Vault-Key PASS");

    session.command(
        "cmd-unlock",
        "vault.unlock",
        json!({"key_hex":vault_key_hex}),
    )?;
    loop {
        let v = session.next().await?;
        if v["type"] == "result" && v["request_id"] == "cmd-unlock" {
            assert_eq!(v["ok"], true, "vault unlock failed: {}", v["error"]);
            println!(
                "[E2E] Vault unlock PASS: status={}",
                v["data"]["vault_status"]
            );
            break;
        }
    }

    // The prompt deliberately does not contain the expected response text.
    session.command("cmd-turn", "turn.submit", json!({
        "operation_id":"00000000-0000-4000-8000-000000000002",
        "input":{"parts":[{"type":"text","text":"Do not use any tools. Reply only with the uppercase word formed by joining the letters P, I, N and K, then replacing K with G. No explanation."}],"variables":{}}
    }))?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    let mut accepted = false;
    let mut response = false;
    let mut completed = false;
    let mut frames = 0;
    while !(accepted && response && completed) {
        let v = tokio::time::timeout_at(deadline, session.next()).await??;
        frames += 1;
        let event = v["event"].as_str().unwrap_or("");
        println!(
            "[E2E] session frame: type={} event={}",
            v["type"].as_str().unwrap_or(""),
            event
        );
        if v["type"] == "result" && v["request_id"] == "cmd-turn" {
            assert_eq!(v["ok"], true, "turn submit failed: {}", v["error"]);
            accepted = true;
        }
        if v["type"] == "error" {
            return Err(format!("session error: {}", v["error"]).into());
        }
        if (event == "blocks.upsert" || event == "blocks.page" || event == "model_observation")
            && v["data"].to_string().contains("PING")
        {
            response = true;
        }
        if event == "turn" {
            let d = &v["data"];
            let status = d["status"]
                .as_str()
                .or_else(|| d["state"].as_str())
                .or_else(|| d["turn"]["status"].as_str())
                .unwrap_or("");
            println!(
                "[E2E] turn status: {status}; data keys: {:?}",
                d.as_object().map(|o| o.keys().collect::<Vec<_>>())
            );
            if matches!(status, "completed" | "succeeded" | "success") {
                completed = true;
            }
            if matches!(status, "failed" | "error" | "cancelled" | "interrupted") {
                return Err(format!(
                    "turn ended unsuccessfully: {}",
                    d.to_string().chars().take(1500).collect::<String>()
                )
                .into());
            }
        }
    }
    println!(
        "[E2E] Step 6 PASS: desktop TransportManager streamed completed model response over {frames} frames"
    );

    drop(session);
    host_task.abort();
    let _ = host_task.await;
    let (logout, _) = http(&tm, &desk_state, "POST", "/api/auth/logout", None).await?;
    assert!(logout == 204 || logout == 200, "logout status: {logout}");
    let (after, _) = http(&tm, &desk_state, "GET", "/api/auth/session", None).await?;
    assert_eq!(after, 401);
    println!("[E2E] Step 7 PASS: logout revoked Bearer token (401 confirmed)");
    println!("[E2E] ALL 7 STEPS PASSED!");
    Ok(())
}
