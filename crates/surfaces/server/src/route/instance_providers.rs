//! Admin-only shared provider management (`/api/v1/instance/providers*`).
//! Runs outside `Application.manager` and personal `user:*` provider storage;
//! commits atomically to `instance.sqlite` and refreshes the single live
//! `ResolvedCatalog` handle shared with `Config`/`Manager`.
use super::instance::{finish_live_refresh, require_acting_admin};
use super::setup::{
    check_rate_limit, check_same_origin, map_config_err, parse_setup_json, require_admin, setup_err,
};
use crate::{
    config::{Provider, ProviderProtocol},
    instance::{
        runtime::{ManagedRuntime, ProviderDraftSpec, now_ms},
        store::{SharedProviderRecord, receipt_payload_hash},
    },
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use microcrab_generate_transport::AuthMode;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;
use zeroize::Zeroizing;

pub(super) fn routes() -> Router<Arc<ManagedRuntime>> {
    Router::new()
        .route(
            "/api/v1/instance/providers",
            get(list_providers).post(upsert_provider),
        )
        .route("/api/v1/instance/providers/test", post(test_provider))
        .route(
            "/api/v1/instance/providers/{provider_id}/default",
            post(set_default_provider),
        )
        .route(
            "/api/v1/instance/providers/{provider_id}/retire",
            post(retire_provider),
        )
        .route(
            "/api/v1/instance/providers/{provider_id}/restore",
            post(restore_provider),
        )
}

fn valid_shared_provider_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with("user:")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn shared_secret_ref(provider_id: &str) -> String {
    format!("shared_provider:{provider_id}")
}

fn redacted_provider(rec: &SharedProviderRecord) -> Result<Value, Response> {
    let spec: ProviderDraftSpec = serde_json::from_str(&rec.config_json).map_err(|_| {
        setup_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "invalid_shared_provider",
            "Stored shared provider configuration is invalid",
        )
    })?;
    let header_names: Vec<String> = spec.headers.keys().cloned().collect();
    Ok(json!({
        "provider_id": rec.provider_id,
        "revision": rec.revision,
        "status": rec.status,
        "is_default": rec.is_default,
        "protocol": spec.protocol,
        "auth": spec.auth,
        "endpoint": spec.endpoint,
        "model": spec.model,
        "timeout_ms": spec.timeout_ms,
        "max_request_bytes": spec.max_request_bytes,
        "google_function_response_media": spec.google_function_response_media,
        "has_api_key": rec.api_key_secret_ref.is_some(),
        "header_names": header_names,
        "updated_at_ms": rec.updated_at_ms,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderSpecInput {
    protocol: ProviderProtocol,
    #[serde(default)]
    auth: AuthMode,
    endpoint: String,
    model: String,
    #[serde(default = "default_timeout_ms")]
    timeout_ms: u64,
    #[serde(default)]
    max_request_bytes: Option<u64>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    google_function_response_media: bool,
}

fn default_timeout_ms() -> u64 {
    60_000
}

fn validate_spec_input(
    provider_id: &str,
    input: ProviderSpecInput,
    is_default: bool,
) -> Result<ProviderDraftSpec, Response> {
    if !valid_shared_provider_id(provider_id) {
        return Err(setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_provider_id",
            "Shared provider_id must be 1..=64 ASCII letters, digits, '-' or '_' and must not start with user:",
        ));
    }
    if input.model.trim().is_empty() || input.model.len() > 256 {
        return Err(setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_model",
            "model must be 1..=256 characters",
        ));
    }
    if is_default && input.protocol.is_decision() {
        return Err(setup_err(
            StatusCode::BAD_REQUEST,
            "unsupported_capability",
            "Native Decision provider cannot be the default shared provider",
        ));
    }
    Ok(ProviderDraftSpec {
        provider_id: provider_id.to_owned(),
        protocol: input.protocol,
        auth: input.auth,
        endpoint: input.endpoint.trim().to_owned(),
        model: input.model.trim().to_owned(),
        timeout_ms: input.timeout_ms,
        max_request_bytes: input.max_request_bytes,
        headers: input.headers,
        google_function_response_media: input.google_function_response_media,
    })
}

async fn list_providers(
    State(runtime): State<Arc<ManagedRuntime>>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = require_admin(&runtime, &headers).await {
        return r;
    }
    let rows = match runtime.store.list_shared_providers() {
        Ok(r) => r,
        Err(e) => return map_config_err(e),
    };
    let mut items = Vec::with_capacity(rows.len());
    for rec in &rows {
        match redacted_provider(rec) {
            Ok(v) => items.push(v),
            Err(r) => return r,
        }
    }
    let has_default = rows.iter().any(|r| r.status == "active" && r.is_default);
    Json(json!({
        "items": items,
        "has_default": has_default,
        "restart_required": false,
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TestProviderRequest {
    provider_id: String,
    spec: ProviderSpecInput,
    #[serde(default)]
    api_key_mode: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
}

async fn test_provider(
    State(runtime): State<Arc<ManagedRuntime>>,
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
    let req: TestProviderRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let api_key = req.api_key.filter(|s| !s.is_empty()).map(Zeroizing::new);
    let spec = match validate_spec_input(&req.provider_id, req.spec, false) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let mode = req.api_key_mode.as_deref().unwrap_or(if api_key.is_some() {
        "replace"
    } else {
        "unchanged"
    });
    if mode != "replace" && api_key.is_some() {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_secret_mode",
            "api_key is only permitted when api_key_mode is replace",
        );
    }
    let effective_key = match mode {
        "replace" => {
            let Some(z) = api_key else {
                return setup_err(
                    StatusCode::BAD_REQUEST,
                    "api_key_required",
                    "Provide api_key when api_key_mode is replace",
                );
            };
            Some(z)
        }
        "remove" => None,
        "unchanged" => match runtime.store.get_latest_shared_provider(&spec.provider_id) {
            Ok(Some(existing)) => {
                let stored_spec: Option<ProviderDraftSpec> =
                    serde_json::from_str(&existing.config_json).ok();
                if existing.api_key_secret_ref.is_some()
                    && stored_spec.as_ref().map(|s| s.endpoint.as_str())
                        != Some(spec.endpoint.as_str())
                {
                    return setup_err(
                        StatusCode::BAD_REQUEST,
                        "secret_replacement_required",
                        "Changing a provider endpoint requires explicitly replacing or removing the stored API key",
                    );
                }
                match existing.api_key_secret_ref.as_deref() {
                    Some(sref) => {
                        match runtime.open_secret_string(sref, "shared_provider_api_key") {
                            Ok(z) => Some(z),
                            Err(e) => return map_config_err(e),
                        }
                    }
                    None => None,
                }
            }
            Ok(None) => None,
            Err(e) => return map_config_err(e),
        },
        _ => {
            return setup_err(
                StatusCode::BAD_REQUEST,
                "invalid_secret_mode",
                "api_key_mode must be unchanged, replace, or remove",
            );
        }
    };
    let candidate = Provider {
        protocol: spec.protocol,
        auth: spec.auth,
        endpoint: spec.endpoint,
        model: spec.model,
        api_key: effective_key.as_ref().map(|s| s.as_str().to_owned()),
        timeout_ms: spec.timeout_ms,
        max_request_bytes: spec.max_request_bytes,
        headers: spec.headers,
        google_function_response_media: spec.google_function_response_media,
    };
    if let Err(err) = candidate.validate_transport_route() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "ok": false,
                "error": { "code": err.code, "message": err.cause },
            })),
        )
            .into_response();
    }
    Json(json!({
        "ok": true,
        "provider_id": spec.provider_id,
        "validated": true,
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpsertProviderRequest {
    operation_id: Uuid,
    provider_id: String,
    expected_revision: i64,
    spec: ProviderSpecInput,
    #[serde(default)]
    preserve_headers: bool,
    #[serde(default)]
    api_key_mode: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    is_default: bool,
}

async fn upsert_provider(
    State(runtime): State<Arc<ManagedRuntime>>,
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
    let req: UpsertProviderRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let api_key = req.api_key.filter(|s| !s.is_empty()).map(Zeroizing::new);
    if req.operation_id.is_nil() || req.expected_revision < 0 {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_setup_input",
            "operation_id must be a non-nil UUID and expected_revision >= 0",
        );
    }
    let mut spec = match validate_spec_input(&req.provider_id, req.spec, req.is_default) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let mode = req.api_key_mode.as_deref().unwrap_or(if api_key.is_some() {
        "replace"
    } else {
        "unchanged"
    });
    if mode != "replace" && api_key.is_some() {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_secret_mode",
            "api_key is only permitted when api_key_mode is replace",
        );
    }
    if !matches!(mode, "unchanged" | "replace" | "remove") {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_secret_mode",
            "api_key_mode must be unchanged, replace, or remove",
        );
    }
    let _gate = runtime.setup_gate.lock().await;
    let actor = match require_acting_admin(&runtime, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    // Fail closed on DB errors when checking existing provider for endpoint-change guard,
    // header preservation, and retained-key validation.
    let existing = match runtime.store.get_latest_shared_provider(&spec.provider_id) {
        Ok(v) => v,
        Err(e) => return map_config_err(e),
    };
    let mut retained_key: Option<Zeroizing<String>> = None;
    if let Some(ex) = existing.as_ref() {
        let stored_spec: ProviderDraftSpec = match serde_json::from_str(&ex.config_json) {
            Ok(s) => s,
            Err(_) => {
                return setup_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "invalid_shared_provider",
                    "Stored shared provider configuration is invalid",
                );
            }
        };
        if req.preserve_headers {
            spec.headers = stored_spec.headers;
        }
        if mode == "unchanged" && ex.api_key_secret_ref.is_some() {
            if stored_spec.endpoint != spec.endpoint {
                return setup_err(
                    StatusCode::BAD_REQUEST,
                    "secret_replacement_required",
                    "Changing a provider endpoint requires explicitly replacing or removing the stored API key",
                );
            }
            if let Some(sref) = ex.api_key_secret_ref.as_deref() {
                match runtime.open_secret_string(sref, "shared_provider_api_key") {
                    Ok(z) => retained_key = Some(z),
                    Err(e) => return map_config_err(e),
                }
            }
        }
    }
    let effective_key_ref = match mode {
        "replace" => api_key.as_ref(),
        "unchanged" => retained_key.as_ref(),
        _ => None,
    };
    let candidate = Provider {
        protocol: spec.protocol,
        auth: spec.auth,
        endpoint: spec.endpoint.clone(),
        model: spec.model.clone(),
        api_key: effective_key_ref.map(|s| s.as_str().to_owned()),
        timeout_ms: spec.timeout_ms,
        max_request_bytes: spec.max_request_bytes,
        headers: spec.headers.clone(),
        google_function_response_media: spec.google_function_response_media,
    };
    if let Err(err) = candidate.validate_transport_route() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "ok": false,
                "error": { "code": err.code, "message": err.cause },
            })),
        )
            .into_response();
    }
    let mut secret_fp = String::new();
    let api_key_action = match mode {
        "unchanged" => None,
        "remove" => Some(None),
        "replace" => {
            let Some(z) = api_key else {
                return setup_err(
                    StatusCode::BAD_REQUEST,
                    "api_key_required",
                    "Provide api_key when api_key_mode is replace",
                );
            };
            if z.len() > 4096 {
                return setup_err(
                    StatusCode::BAD_REQUEST,
                    "invalid_api_key",
                    "api_key must not exceed 4096 bytes",
                );
            }
            secret_fp = receipt_payload_hash("provider_api_key", &[z.as_str()]);
            let sref = shared_secret_ref(&spec.provider_id);
            match runtime
                .keys
                .seal(&sref, "shared_provider_api_key", z.as_bytes())
            {
                Ok((nonce, ct)) => Some(Some((sref, nonce, ct))),
                Err(e) => return map_config_err(e),
            }
        }
        _ => unreachable!(),
    };
    let config_json = match serde_json::to_string(&spec) {
        Ok(s) => s,
        Err(_) => {
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "encode_failed",
                "Failed to serialize shared provider configuration",
            );
        }
    };
    let payload_hash = receipt_payload_hash(
        "provider.upsert",
        &[
            &spec.provider_id,
            &req.expected_revision.to_string(),
            &config_json,
            if req.is_default { "1" } else { "0" },
            mode,
            &secret_fp,
        ],
    );
    let store = runtime.store.clone();
    let op_id = req.operation_id;
    let pid = spec.provider_id.clone();
    let expected_rev = req.expected_revision;
    let is_default = req.is_default;
    let ts = now_ms();
    let saved = match tokio::task::spawn_blocking(move || {
        store.upsert_shared_provider(
            op_id,
            &pid,
            expected_rev,
            &actor,
            &payload_hash,
            &config_json,
            is_default,
            api_key_action.as_ref().map(|o| {
                o.as_ref()
                    .map(|(r, n, c)| (r.as_str(), n.as_slice(), c.as_slice()))
            }),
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
                "Shared provider worker failed",
            );
        }
    };
    let restart_required = finish_live_refresh(&runtime, runtime.refresh_live_shared_providers());
    let item = match redacted_provider(&saved) {
        Ok(v) => v,
        Err(r) => return r,
    };
    Json(json!({
        "ok": true,
        "operation_id": req.operation_id,
        "provider": item,
        "restart_required": restart_required,
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderActionRequest {
    operation_id: Uuid,
    expected_revision: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetireProviderRequest {
    operation_id: Uuid,
    expected_revision: i64,
    #[serde(default)]
    allow_clear_default: bool,
}

async fn set_default_provider(
    State(runtime): State<Arc<ManagedRuntime>>,
    Path(provider_id): Path<String>,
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
    if !valid_shared_provider_id(&provider_id) {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_provider_id",
            "Invalid shared provider_id",
        );
    }
    let req: ProviderActionRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Ok(Some(existing)) = runtime.store.get_latest_shared_provider(&provider_id)
        && let Ok(spec) = serde_json::from_str::<ProviderDraftSpec>(&existing.config_json)
        && spec.protocol.is_decision()
    {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "unsupported_capability",
            "Native Decision provider cannot be the default shared provider",
        );
    }
    let _gate = runtime.setup_gate.lock().await;
    let actor = match require_acting_admin(&runtime, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let payload_hash = receipt_payload_hash(
        "provider.set_default",
        &[&provider_id, &req.expected_revision.to_string()],
    );
    let store = runtime.store.clone();
    let op_id = req.operation_id;
    let expected_rev = req.expected_revision;
    let pid = provider_id.clone();
    let ts = now_ms();
    let saved = match tokio::task::spawn_blocking(move || {
        store.set_default_shared_provider(op_id, &pid, expected_rev, &actor, &payload_hash, ts)
    })
    .await
    {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => return map_config_err(e),
        Err(_) => {
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "worker_failed",
                "Shared provider worker failed",
            );
        }
    };
    let restart_required = finish_live_refresh(&runtime, runtime.refresh_live_shared_providers());
    let item = match redacted_provider(&saved) {
        Ok(v) => v,
        Err(r) => return r,
    };
    Json(json!({
        "ok": true,
        "operation_id": req.operation_id,
        "provider": item,
        "restart_required": restart_required,
    }))
    .into_response()
}

async fn retire_provider(
    State(runtime): State<Arc<ManagedRuntime>>,
    Path(provider_id): Path<String>,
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
    if !valid_shared_provider_id(&provider_id) {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_provider_id",
            "Invalid shared provider_id",
        );
    }
    let req: RetireProviderRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    update_provider_status(
        runtime,
        provider_id,
        headers,
        req.operation_id,
        req.expected_revision,
        req.allow_clear_default,
        "disabled",
    )
    .await
}

async fn restore_provider(
    State(runtime): State<Arc<ManagedRuntime>>,
    Path(provider_id): Path<String>,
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
    if !valid_shared_provider_id(&provider_id) {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_provider_id",
            "Invalid shared provider_id",
        );
    }
    let req: ProviderActionRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    update_provider_status(
        runtime,
        provider_id,
        headers,
        req.operation_id,
        req.expected_revision,
        false,
        "active",
    )
    .await
}

async fn update_provider_status(
    runtime: Arc<ManagedRuntime>,
    provider_id: String,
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
    let action = if target_status == "disabled" {
        "provider.retire"
    } else {
        "provider.restore"
    };
    let payload_hash = receipt_payload_hash(
        action,
        &[
            &provider_id,
            &expected_rev.to_string(),
            if allow_clear { "1" } else { "0" },
        ],
    );
    let store = runtime.store.clone();
    let pid = provider_id.clone();
    let ts = now_ms();
    let saved = match tokio::task::spawn_blocking(move || {
        store.set_shared_provider_status(
            op_id,
            &pid,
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
                "Shared provider worker failed",
            );
        }
    };
    let restart_required = finish_live_refresh(&runtime, runtime.refresh_live_shared_providers());
    let item = match redacted_provider(&saved) {
        Ok(v) => v,
        Err(r) => return r,
    };
    Json(json!({
        "ok": true,
        "operation_id": op_id,
        "provider": item,
        "restart_required": restart_required,
    }))
    .into_response()
}
