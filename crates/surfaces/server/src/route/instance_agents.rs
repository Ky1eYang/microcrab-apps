//! Admin-only shared Agent WASM management (`/api/v1/instance/agents*`).
//! Derives compatibility dynamically from each component's actual versioned WIT imports,
//! and persists immutable bytes under `<data_dir>/agents/managed/<sha256>.wasm` before catalog activation,
//! and keeps retired/superseded revisions as `restore_only` for pinned Session recovery.
use super::instance::{finish_live_refresh, require_acting_admin};
use super::setup::{
    check_rate_limit, check_same_origin, map_config_err, parse_setup_json, require_admin,
    setup_err, setup_security_headers,
};
use crate::instance::{
    agents::{MAX_SHARED_AGENT_BYTES, persist_immutable_bytes, probe_agent_component},
    runtime::{ManagedRuntime, now_ms},
    store::{SharedAgentRecord, receipt_payload_hash},
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

pub(super) fn routes() -> Router<Arc<ManagedRuntime>> {
    Router::new()
        .route("/api/v1/instance/agents", get(list_agents))
        .route(
            "/api/v1/instance/agents/{agent_id}/default",
            post(set_default_agent),
        )
        .route(
            "/api/v1/instance/agents/{agent_id}/retire",
            post(retire_agent),
        )
        .route(
            "/api/v1/instance/agents/{agent_id}/restore",
            post(restore_agent),
        )
}

/// Separate router with a 32 MiB body limit scoped strictly to raw WASM Component uploads.
pub(super) fn upload_routes(runtime: Arc<ManagedRuntime>) -> Router {
    Router::new()
        .route("/api/v1/instance/agents/upload", post(upload_agent))
        .layer(DefaultBodyLimit::max(MAX_SHARED_AGENT_BYTES))
        .layer(middleware::from_fn(setup_security_headers))
        .with_state(runtime)
}

fn valid_agent_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

fn agent_view(rec: &SharedAgentRecord) -> Value {
    let declared_imports: Value =
        serde_json::from_str(&rec.declared_imports_json).unwrap_or_else(|_| json!([]));
    let modes: Value = serde_json::from_str(&rec.modes_json).unwrap_or_else(|_| json!([]));
    json!({
        "agent_id": rec.agent_id,
        "revision": rec.revision,
        "status": rec.status,
        "is_default": rec.is_default,
        "source_kind": rec.source_kind,
        "sha256": rec.sha256,
        "display_name": rec.display_name,
        "abi_version": rec.abi_version,
        "declared_imports": declared_imports,
        "modes": modes,
        "updated_at_ms": rec.updated_at_ms,
    })
}

async fn list_agents(State(runtime): State<Arc<ManagedRuntime>>, headers: HeaderMap) -> Response {
    if let Err(r) = require_admin(&runtime, &headers).await {
        return r;
    }
    let rows = match runtime.store.list_shared_agents() {
        Ok(r) => r,
        Err(e) => return map_config_err(e),
    };
    let has_default = rows.iter().any(|r| r.status == "active" && r.is_default);
    let items: Vec<Value> = rows.iter().map(agent_view).collect();
    Json(json!({
        "items": items,
        "has_default": has_default,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct UploadAgentQuery {
    operation_id: Uuid,
    agent_id: String,
    #[serde(default)]
    expected_revision: i64,
    #[serde(default)]
    replace_existing: bool,
    #[serde(default)]
    is_default: bool,
    #[serde(default)]
    allow_clear_default: bool,
    #[serde(default)]
    display_name: Option<String>,
}

async fn upload_agent(
    State(runtime): State<Arc<ManagedRuntime>>,
    Query(query): Query<UploadAgentQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = check_rate_limit(&runtime) {
        return r;
    }
    if let Err(r) = check_same_origin(&runtime, &headers) {
        return r;
    }
    if let Err(r) = require_admin(&runtime, &headers).await {
        return r;
    }
    if query.operation_id.is_nil() || query.expected_revision < 0 {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_setup_input",
            "operation_id must be a non-nil UUID and expected_revision >= 0",
        );
    }
    if !valid_agent_id(&query.agent_id) {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_agent_id",
            "agent_id must be 1..=64 ASCII letters, digits, '-', '_' or '.'",
        );
    }
    if body.is_empty() || body.len() > MAX_SHARED_AGENT_BYTES {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_agent_size",
            "WASM component upload must be between 1 byte and 32 MiB",
        );
    }
    let bytes = body.to_vec();
    let probed = match tokio::task::spawn_blocking(move || {
        let p = probe_agent_component(&bytes)?;
        Ok::<_, crate::config::ConfigError>((p, bytes))
    })
    .await
    {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({
                    "ok": false,
                    "error": { "code": e.code, "message": e.cause },
                })),
            )
                .into_response();
        }
        Err(_) => {
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "worker_failed",
                "Agent probe worker failed",
            );
        }
    };
    let (probed, raw_bytes) = probed;
    let display_name = match query.display_name.as_deref() {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.chars().count() > 128 {
                return setup_err(
                    StatusCode::BAD_REQUEST,
                    "invalid_display_name",
                    "display_name must be 1..=128 characters",
                );
            }
            trimmed.to_owned()
        }
        None => probed.default_display_name.clone(),
    };
    let imports_json = match serde_json::to_string(&probed.declared_imports) {
        Ok(s) => s,
        Err(_) => {
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "encode_failed",
                "Failed to serialize declared WIT imports",
            );
        }
    };
    let modes_json = match serde_json::to_string(&probed.modes) {
        Ok(s) => s,
        Err(_) => {
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "encode_failed",
                "Failed to serialize agent modes",
            );
        }
    };

    let _gate = runtime.setup_gate.lock().await;
    let actor = match require_acting_admin(&runtime, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    // Persist immutable verified bytes BEFORE activating the catalog row.
    let store = runtime.store.clone();
    let data_dir = store.data_dir().to_path_buf();
    let persisted =
        match tokio::task::spawn_blocking(move || persist_immutable_bytes(&data_dir, &raw_bytes))
            .await
        {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => return map_config_err(e),
            Err(_) => {
                return setup_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "worker_failed",
                    "Agent storage worker failed",
                );
            }
        };
    let blob_path_str = persisted.path.to_string_lossy().to_string();
    let payload_hash = receipt_payload_hash(
        "agent.upload",
        &[
            &query.agent_id,
            &query.expected_revision.to_string(),
            if query.replace_existing { "1" } else { "0" },
            if query.is_default { "1" } else { "0" },
            if query.allow_clear_default { "1" } else { "0" },
            &persisted.digest,
            &display_name,
        ],
    );
    let op_id = query.operation_id;
    let agent_id = query.agent_id.clone();
    let expected_rev = query.expected_revision;
    let replace = query.replace_existing;
    let is_default = query.is_default;
    let allow_clear_default = query.allow_clear_default;
    let digest = persisted.digest.clone();
    let abi_version = probed.abi_version.clone();
    let ts = now_ms();
    let saved = match tokio::task::spawn_blocking(move || {
        store.upsert_shared_agent(
            op_id,
            &agent_id,
            expected_rev,
            replace,
            is_default,
            allow_clear_default,
            &digest,
            &blob_path_str,
            &display_name,
            abi_version.as_deref(),
            &imports_json,
            &modes_json,
            &actor,
            &payload_hash,
            ts,
        )
    })
    .await
    {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            if persisted.created_new {
                let _ = std::fs::remove_file(&persisted.path);
            }
            return map_config_err(e);
        }
        Err(_) => {
            if persisted.created_new {
                let _ = std::fs::remove_file(&persisted.path);
            }
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "worker_failed",
                "Shared agent worker failed",
            );
        }
    };
    let restart_required = finish_live_refresh(&runtime, runtime.refresh_live_shared_agents());
    Json(json!({
        "ok": true,
        "operation_id": query.operation_id,
        "agent": agent_view(&saved),
        "restart_required": restart_required,
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentActionRequest {
    operation_id: Uuid,
    expected_revision: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetireAgentRequest {
    operation_id: Uuid,
    expected_revision: i64,
    #[serde(default)]
    allow_clear_default: bool,
}

async fn set_default_agent(
    State(runtime): State<Arc<ManagedRuntime>>,
    Path(agent_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = check_rate_limit(&runtime) {
        return r;
    }
    if let Err(r) = check_same_origin(&runtime, &headers) {
        return r;
    }
    if let Err(r) = require_admin(&runtime, &headers).await {
        return r;
    }
    if !valid_agent_id(&agent_id) {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_agent_id",
            "Invalid agent_id",
        );
    }
    let req: AgentActionRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let _gate = runtime.setup_gate.lock().await;
    let actor = match require_acting_admin(&runtime, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let payload_hash = receipt_payload_hash(
        "agent.set_default",
        &[&agent_id, &req.expected_revision.to_string()],
    );
    let store = runtime.store.clone();
    let op_id = req.operation_id;
    let expected_rev = req.expected_revision;
    let aid = agent_id.clone();
    let ts = now_ms();
    let saved = match tokio::task::spawn_blocking(move || {
        store.set_default_shared_agent(op_id, &aid, expected_rev, &actor, &payload_hash, ts)
    })
    .await
    {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => return map_config_err(e),
        Err(_) => {
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "worker_failed",
                "Shared agent worker failed",
            );
        }
    };
    let restart_required = finish_live_refresh(&runtime, runtime.refresh_live_shared_agents());
    Json(json!({
        "ok": true,
        "operation_id": req.operation_id,
        "agent": agent_view(&saved),
        "restart_required": restart_required,
    }))
    .into_response()
}

async fn retire_agent(
    State(runtime): State<Arc<ManagedRuntime>>,
    Path(agent_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = check_rate_limit(&runtime) {
        return r;
    }
    if let Err(r) = check_same_origin(&runtime, &headers) {
        return r;
    }
    if let Err(r) = require_admin(&runtime, &headers).await {
        return r;
    }
    if !valid_agent_id(&agent_id) {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_agent_id",
            "Invalid agent_id",
        );
    }
    let req: RetireAgentRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    update_agent_status(
        runtime,
        agent_id,
        headers,
        req.operation_id,
        req.expected_revision,
        req.allow_clear_default,
        "retired",
    )
    .await
}

async fn restore_agent(
    State(runtime): State<Arc<ManagedRuntime>>,
    Path(agent_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = check_rate_limit(&runtime) {
        return r;
    }
    if let Err(r) = check_same_origin(&runtime, &headers) {
        return r;
    }
    if let Err(r) = require_admin(&runtime, &headers).await {
        return r;
    }
    if !valid_agent_id(&agent_id) {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_agent_id",
            "Invalid agent_id",
        );
    }
    let req: AgentActionRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    update_agent_status(
        runtime,
        agent_id,
        headers,
        req.operation_id,
        req.expected_revision,
        false,
        "active",
    )
    .await
}

async fn update_agent_status(
    runtime: Arc<ManagedRuntime>,
    agent_id: String,
    headers: HeaderMap,
    op_id: Uuid,
    expected_rev: i64,
    allow_clear: bool,
    target_status: &'static str,
) -> Response {
    let _gate = runtime.setup_gate.lock().await;
    let actor = match require_acting_admin(&runtime, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let action = if target_status == "retired" {
        "agent.retire"
    } else {
        "agent.restore"
    };
    let payload_hash = receipt_payload_hash(
        action,
        &[
            &agent_id,
            &expected_rev.to_string(),
            if allow_clear { "1" } else { "0" },
        ],
    );
    let store = runtime.store.clone();
    let aid = agent_id.clone();
    let ts = now_ms();
    let saved = match tokio::task::spawn_blocking(move || {
        store.set_shared_agent_status(
            op_id,
            &aid,
            expected_rev,
            target_status,
            allow_clear,
            &actor,
            &payload_hash,
            ts,
        )
    })
    .await
    {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => return map_config_err(e),
        Err(_) => {
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "worker_failed",
                "Shared agent worker failed",
            );
        }
    };
    let restart_required = finish_live_refresh(&runtime, runtime.refresh_live_shared_agents());
    Json(json!({
        "ok": true,
        "operation_id": op_id,
        "agent": agent_view(&saved),
        "restart_required": restart_required,
    }))
    .into_response()
}
