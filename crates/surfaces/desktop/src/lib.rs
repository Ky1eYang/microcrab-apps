//! MicroCrab Desktop (Tauri 2) host library.

pub mod daemon;
pub mod daemon_commands;
pub mod keychain;
pub mod oauth;
pub mod state;
pub mod stdio_frame;
pub mod tls;
pub mod transport;
pub mod window_state;

use serde::Serialize;
use state::{DesktopSnapshot, DesktopState, ServerAuthState, ServerProfile, WorkMode};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tauri::{Manager, State, ipc::Channel};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use transport::{
    HttpRequestPayload, HttpResponsePayload, TransportManager, WsEvent, WsOpenPayload,
    WsOutboundFrame,
};

#[derive(Default)]
struct OAuthCancels {
    inner: Mutex<HashMap<String, oneshot::Sender<()>>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ConnectionTestResult {
    reachable: bool,
    status: Option<u16>,
    latency_ms: u64,
    error_kind: Option<String>,
    message: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct OAuthStartPayload {
    authorize_url: String,
    redirect_uri: String,
    started_at_ms: u64,
    expires_at_ms: u64,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn open_system_browser(url: &str) {
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
}

#[tauri::command]
fn desktop_get_snapshot(
    state: State<'_, DesktopState>,
    daemon: State<'_, std::sync::Arc<daemon::DaemonSupervisor>>,
) -> DesktopSnapshot {
    daemon_commands::snapshot(&state, &daemon)
}

#[tauri::command]
fn desktop_get_work_mode(state: State<'_, DesktopState>) -> WorkMode {
    state.work_mode()
}

#[tauri::command]
async fn desktop_set_work_mode(
    state: State<'_, DesktopState>,
    daemon: State<'_, std::sync::Arc<daemon::DaemonSupervisor>>,
    transport: State<'_, TransportManager>,
    mode: WorkMode,
    confirmed: Option<bool>,
) -> Result<(), String> {
    let _guard = daemon.mode_lock.lock().await;
    let previous = state.work_mode();
    let retry = previous == mode;
    let running = daemon.info().running_tasks;
    if !retry && running > 0 && confirmed != Some(true) {
        return Err("confirmation_required".into());
    }
    if previous == WorkMode::LocalDaemon && !retry {
        daemon.stop().await;
    }
    if mode == WorkMode::LocalDaemon {
        if previous == WorkMode::RemoteServer {
            transport.close_all();
        }
        state.set_work_mode(mode.clone());
        daemon.persist(&mode)?;
        daemon.start().await?;
    } else {
        state.set_work_mode(mode.clone());
        daemon.persist(&mode)?;
        if let Some(server) = state.get_server(None) {
            let result = desktop_test_server_connection(server.origin, server.cert_sha256_pin).await;
            if !result.reachable {
                return Err(format!("could not connect to server: {}", result.message));
            }
        }
    }
    Ok(())
}

#[tauri::command]
fn desktop_set_active_server(state: State<'_, DesktopState>, server_id: Option<String>) {
    state.set_active_server(server_id);
}

#[tauri::command]
fn desktop_list_servers(state: State<'_, DesktopState>) -> Vec<ServerProfile> {
    state.list_servers()
}

#[tauri::command]
fn desktop_upsert_server(state: State<'_, DesktopState>, profile: ServerProfile) {
    state.upsert_server(profile);
}

#[tauri::command]
fn desktop_delete_server(state: State<'_, DesktopState>, server_id: String) {
    state.delete_server(&server_id);
}

#[tauri::command]
fn desktop_accept_memory_only_secrets(state: State<'_, DesktopState>) -> DesktopSnapshot {
    state.secret_store().accept_memory_only_consent();
    state.snapshot()
}

#[tauri::command]
async fn desktop_test_server_connection(
    origin: String,
    cert_sha256_pin: Option<String>,
) -> ConnectionTestResult {
    let start = Instant::now();
    let health_url = format!("{}/api/health", origin.trim_end_matches('/'));
    let client = match tls::build_http_client(
        cert_sha256_pin.as_deref(),
        Some(std::time::Duration::from_secs(6)),
    ) {
        Ok(c) => c,
        Err(e) => {
            let kind = if e.to_ascii_lowercase().contains("pin")
                || e.to_ascii_lowercase().contains("tls")
            {
                "certificate"
            } else {
                "network"
            };
            return ConnectionTestResult {
                reachable: false,
                status: None,
                latency_ms: start.elapsed().as_millis() as u64,
                error_kind: Some(kind.into()),
                message: e,
            };
        }
    };
    match client.get(&health_url).header("Origin", &origin).send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            ConnectionTestResult {
                reachable: resp.status().is_success(),
                status: Some(status),
                latency_ms: start.elapsed().as_millis() as u64,
                error_kind: if resp.status().is_success() {
                    None
                } else if status == 401 || status == 403 {
                    Some("permission".into())
                } else {
                    Some("network".into())
                },
                message: if resp.status().is_success() {
                    "ok".into()
                } else {
                    format!("HTTP {status}")
                },
            }
        }
        Err(err) => {
            let msg = err.to_string();
            let lower = msg.to_ascii_lowercase();
            let kind = if lower.contains("certificate") || lower.contains("tls") || lower.contains("ssl") {
                "certificate"
            } else {
                "network"
            };
            ConnectionTestResult {
                reachable: false,
                status: None,
                latency_ms: start.elapsed().as_millis() as u64,
                error_kind: Some(kind.into()),
                message: msg,
            }
        }
    }
}

#[tauri::command]
async fn desktop_oauth_start(
    server_id: String,
    open_browser: bool,
    state: State<'_, DesktopState>,
    cancels: State<'_, OAuthCancels>,
) -> Result<OAuthStartPayload, String> {
    let profile = state
        .get_server(Some(&server_id))
        .ok_or_else(|| "server profile not found".to_owned())?;
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("failed to bind loopback listener: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("failed to read loopback port: {e}"))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let code_verifier = oauth::generate_random_base64url(32)?;
    let code_challenge = oauth::pkce_s256_challenge(&code_verifier);
    let oauth_state = oauth::generate_random_base64url(24)?;
    let authorize_url = oauth::build_desktop_authorize_url(
        &profile.origin,
        &redirect_uri,
        &code_challenge,
        &oauth_state,
        None,
    )?;

    let started = now_ms();
    let expires = started + 300_000;
    state.set_auth_state(
        &server_id,
        ServerAuthState::WaitingBrowser {
            authorize_url: authorize_url.clone(),
            started_at_ms: started,
            expires_at_ms: expires,
        },
    );

    if open_browser {
        open_system_browser(&authorize_url);
    }

    let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
    if let Ok(mut map) = cancels.inner.lock() {
        if let Some(prev) = map.insert(server_id.clone(), cancel_tx) {
            let _ = prev.send(());
        }
    }

    let state_bg = state.inner().clone();
    let server_origin = profile.origin.clone();
    let server_pin = profile.cert_sha256_pin.clone();
    let sid_bg = server_id.clone();
    let redirect_bg = redirect_uri.clone();
    tokio::spawn(async move {
        let outcome = tokio::select! {
            _ = cancel_rx => {
                state_bg.set_auth_state(&sid_bg, ServerAuthState::SignedOut);
                return;
            }
            res = tokio::time::timeout(
                std::time::Duration::from_secs(300),
                oauth::await_loopback_callback(listener, &oauth_state),
            ) => res,
        };
        let code = match outcome {
            Ok(Ok(code)) => code,
            Ok(Err(reason)) => {
                state_bg.set_auth_state(&sid_bg, ServerAuthState::Failed { reason });
                return;
            }
            Err(_) => {
                state_bg.set_auth_state(
                    &sid_bg,
                    ServerAuthState::Failed {
                        reason: "Sign-in timed out waiting for browser callback".into(),
                    },
                );
                return;
            }
        };

        let exchange_url = format!("{}/api/auth/desktop/exchange", server_origin.trim_end_matches('/'));
        let client = tls::build_http_client(
            server_pin.as_deref(),
            Some(std::time::Duration::from_secs(15)),
        );
        let client = match client {
            Ok(c) => c,
            Err(e) => {
                state_bg.set_auth_state(&sid_bg, ServerAuthState::Failed { reason: e.to_string() });
                return;
            }
        };
        let resp = client
            .post(&exchange_url)
            .header("Origin", &server_origin)
            .json(&serde_json::json!({
                "code": code,
                "code_verifier": code_verifier,
                "redirect_uri": redirect_bg,
            }))
            .send()
            .await;
        match resp {
            Ok(r) if r.status().is_success() => {
                match r.json::<oauth::DesktopExchangeResponse>().await {
                    Ok(ex) => {
                        let owner = ex.principal["owner"].as_str().unwrap_or("").to_owned();
                        let display_name = ex.principal["display_name"]
                            .as_str()
                            .unwrap_or("User")
                            .to_owned();
                        let expires_at = ex.principal["expires_at"].as_u64().unwrap_or(0);
                        if let Err(err) = state_bg.persist_bearer_token(&sid_bg, &ex.access_token) {
                            state_bg.set_auth_state(
                                &sid_bg,
                                ServerAuthState::Failed {
                                    reason: err.to_string(),
                                },
                            );
                            return;
                        }
                        let _ = state_bg.ensure_vault_key(&sid_bg, &owner);
                        state_bg.set_auth_state(
                            &sid_bg,
                            ServerAuthState::SignedIn {
                                display_name,
                                owner,
                                expires_at,
                            },
                        );
                    }
                    Err(e) => {
                        state_bg.set_auth_state(
                            &sid_bg,
                            ServerAuthState::Failed {
                                reason: format!("invalid token exchange payload: {e}"),
                            },
                        );
                    }
                }
            }
            Ok(r) => {
                state_bg.set_auth_state(
                    &sid_bg,
                    ServerAuthState::Failed {
                        reason: format!("token exchange failed (HTTP {})", r.status().as_u16()),
                    },
                );
            }
            Err(e) => {
                state_bg.set_auth_state(&sid_bg, ServerAuthState::Failed { reason: e.to_string() });
            }
        }
    });

    Ok(OAuthStartPayload {
        authorize_url,
        redirect_uri,
        started_at_ms: started,
        expires_at_ms: expires,
    })
}

#[tauri::command]
fn desktop_oauth_cancel(
    server_id: String,
    state: State<'_, DesktopState>,
    cancels: State<'_, OAuthCancels>,
) {
    if let Ok(mut map) = cancels.inner.lock() {
        if let Some(tx) = map.remove(&server_id) {
            let _ = tx.send(());
        }
    }
    state.set_auth_state(&server_id, ServerAuthState::SignedOut);
}

#[tauri::command]
async fn desktop_oauth_logout(
    server_id: String,
    state: State<'_, DesktopState>,
    transport: State<'_, TransportManager>,
) -> Result<(), String> {
    let _ = transport
        .execute_http(
            HttpRequestPayload {
                url: "/api/auth/logout".into(),
                method: "POST".into(),
                headers: vec![],
                body_base64: None,
                server_id: Some(server_id.clone()),
            },
            &state,
        )
        .await;
    state.set_bearer_token(&server_id, None);
    state.set_auth_state(&server_id, ServerAuthState::SignedOut);
    Ok(())
}

#[tauri::command]
async fn transport_http(
    request: HttpRequestPayload,
    state: State<'_, DesktopState>,
    transport: State<'_, TransportManager>,
    daemon: State<'_, std::sync::Arc<daemon::DaemonSupervisor>>,
) -> Result<HttpResponsePayload, String> {
    if state.work_mode() == WorkMode::LocalDaemon {
        return daemon.execute_http(request, state.local_vault_key()).await;
    }
    let resp = transport.execute_http(request, &state).await?;
    Ok(resp)
}

#[tauri::command]
async fn transport_ws_open(
    request: WsOpenPayload,
    on_event: Channel<WsEvent>,
    state: State<'_, DesktopState>,
    transport: State<'_, TransportManager>,
    daemon: State<'_, std::sync::Arc<daemon::DaemonSupervisor>>,
) -> Result<u64, String> {
    if state.work_mode() == WorkMode::LocalDaemon {
        return daemon.open_ws(&request.url, std::sync::Arc::new(move |e| { let _ = on_event.send(e); })).await;
    }
    transport.open_ws(request, on_event, &state).await
}

#[tauri::command]
fn transport_ws_send(
    id: u64,
    frame: WsOutboundFrame,
    transport: State<'_, TransportManager>,
    daemon: State<'_, std::sync::Arc<daemon::DaemonSupervisor>>,
) -> Result<(), String> {
    if daemon::is_local_ws(id) { return daemon.send_ws(id, frame); }
    transport.send_ws(id, frame)
}

#[tauri::command]
fn transport_ws_close(
    id: u64,
    code: u16,
    reason: String,
    transport: State<'_, TransportManager>,
    daemon: State<'_, std::sync::Arc<daemon::DaemonSupervisor>>,
) -> Result<(), String> {
    if daemon::is_local_ws(id) { return daemon.close_ws(id, code, reason); }
    transport.close_ws(id, code, reason)
}

pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .try_init();

    tauri::Builder::default()
        .manage(DesktopState::default())
        .manage(TransportManager::new())
        .manage(OAuthCancels::default())
        .manage(std::sync::Arc::new(daemon::DaemonSupervisor::default()))
        .manage(window_state::WindowStateStore::default())
        .setup(|app| {
            daemon_commands::setup(app.handle())?;
            if let Ok(hash) = std::env::var("MICROCRAB_DESKTOP_INITIAL_HASH") {
                if let Some(win) = app.get_webview_window("main") {
                    let js = format!(
                        "window.location.hash = {};",
                        serde_json::to_string(&hash).unwrap_or_else(|_| String::from("\"\""))
                    );
                    let _ = win.eval(&js);
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            desktop_get_snapshot,
            daemon_commands::desktop_daemon_start,
            daemon_commands::desktop_daemon_stop,
            daemon_commands::desktop_daemon_restart,
            daemon_commands::desktop_daemon_logs,
            daemon_commands::desktop_daemon_check_executable,
            daemon_commands::desktop_daemon_configure,
            daemon_commands::desktop_daemon_dismiss_notification,
            daemon_commands::desktop_exit,
            daemon_commands::desktop_focus_window,
            daemon_commands::desktop_notify_event,
            window_state::desktop_get_layout_state,
            window_state::desktop_save_layout_state,
            desktop_get_work_mode,
            desktop_set_work_mode,
            desktop_set_active_server,
            desktop_list_servers,
            desktop_upsert_server,
            desktop_delete_server,
            desktop_accept_memory_only_secrets,
            desktop_test_server_connection,
            desktop_oauth_start,
            desktop_oauth_cancel,
            desktop_oauth_logout,
            transport_http,
            transport_ws_open,
            transport_ws_send,
            transport_ws_close,
        ])
        .run(tauri::generate_context!())
        .expect("error while running MicroCrab Desktop");
}
