//! MicroCrab Desktop (Tauri 2) host library.

pub mod oauth;
pub mod state;
pub mod stdio_frame;
pub mod transport;

use state::{DesktopState, ServerProfile, WorkMode};
use tauri::{State, ipc::Channel};
use transport::{
    HttpRequestPayload, HttpResponsePayload, TransportManager, WsEvent, WsOpenPayload,
    WsOutboundFrame,
};

#[tauri::command]
fn desktop_get_work_mode(state: State<'_, DesktopState>) -> WorkMode {
    state.work_mode()
}

#[tauri::command]
fn desktop_set_work_mode(state: State<'_, DesktopState>, mode: WorkMode) {
    state.set_work_mode(mode);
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
async fn transport_http(
    request: HttpRequestPayload,
    state: State<'_, DesktopState>,
    transport: State<'_, TransportManager>,
) -> Result<HttpResponsePayload, String> {
    transport.execute_http(request, &state).await
}

#[tauri::command]
async fn transport_ws_open(
    request: WsOpenPayload,
    on_event: Channel<WsEvent>,
    state: State<'_, DesktopState>,
    transport: State<'_, TransportManager>,
) -> Result<u64, String> {
    transport.open_ws(request, on_event, &state).await
}

#[tauri::command]
fn transport_ws_send(
    id: u64,
    frame: WsOutboundFrame,
    transport: State<'_, TransportManager>,
) -> Result<(), String> {
    transport.send_ws(id, frame)
}

#[tauri::command]
fn transport_ws_close(
    id: u64,
    code: u16,
    reason: String,
    transport: State<'_, TransportManager>,
) -> Result<(), String> {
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
        .invoke_handler(tauri::generate_handler![
            desktop_get_work_mode,
            desktop_set_work_mode,
            desktop_list_servers,
            desktop_upsert_server,
            transport_http,
            transport_ws_open,
            transport_ws_send,
            transport_ws_close,
        ])
        .run(tauri::generate_context!())
        .expect("error while running MicroCrab Desktop");
}
