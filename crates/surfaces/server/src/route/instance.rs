//! Decoupled instance diagnostics and same-target storage repair (`/api/v1/instance/*`).
//! Runs outside `Application.manager`, `provenance::request`, `cors::owner_api`, and
//! `route/http.rs`, never accepting or echoing `x-microcrab-vault-key`.
use super::setup::{
    check_rate_limit, check_same_origin, map_config_err, parse_setup_json, require_admin,
    setup_err, setup_security_headers,
};
use crate::{
    auth::{
        self, AuthError, TokenAuthMethod,
        groups::{OidcPolicyCandidate, validate_admin_groups, validate_claim_name},
    },
    instance::{
        runtime::{
            BusinessAvailability, ManagedRuntime, OIDC_CLIENT_SECRET_REF, StorageTargetSpec,
            StoredOidcConfig, now_ms,
        },
        store::{ActingAdmin, InstanceBindingRecord, receipt_payload_hash},
    },
    storage::binding::{BusinessTarget, ProbeClassification, probe_target},
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Query, State},
    http::{HeaderMap, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use url::Url;
use uuid::Uuid;
use zeroize::Zeroizing;

const MAX_INSTANCE_BODY_BYTES: usize = 64 * 1024;
const INSTANCE_PG_SECRET_REF: &str = "instance:postgres_url";

pub(super) fn routes(runtime: Arc<ManagedRuntime>) -> Router {
    Router::new()
        .route("/api/v1/instance/status", get(status))
        .route(
            "/api/v1/instance/settings",
            get(get_settings).post(update_settings),
        )
        .route("/api/v1/instance/oidc-policy/test", post(test_oidc_policy))
        .route(
            "/api/v1/instance/oidc-policy/replace",
            post(replace_oidc_policy),
        )
        .route("/api/v1/instance/receipts", get(list_receipts))
        .route("/api/v1/instance/storage/retest", post(storage_retest))
        .route("/api/v1/instance/storage/repair", post(storage_repair))
        .merge(super::instance_providers::routes())
        .merge(super::instance_agents::routes())
        .merge(super::instance_ops::routes())
        .layer(DefaultBodyLimit::max(MAX_INSTANCE_BODY_BYTES))
        .layer(middleware::from_fn(setup_security_headers))
        .with_state(runtime.clone())
        .merge(super::instance_agents::upload_routes(runtime))
}

pub(crate) fn actor_ref(owner: &str) -> String {
    owner.chars().take(16).collect()
}

pub(super) async fn require_acting_admin(
    runtime: &ManagedRuntime,
    headers: &HeaderMap,
) -> Result<ActingAdmin, Response> {
    let admin = require_admin(runtime, headers).await?;
    let Ok(grant_id) = Uuid::parse_str(&admin.jti) else {
        return Err(setup_err(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
            "Invalid administrator session grant",
        ));
    };
    let actor = actor_ref(&admin.owner);
    Ok(ActingAdmin {
        grant_id,
        owner: admin.owner,
        subject: admin.subject,
        actor_ref: actor,
    })
}

pub(super) fn finish_live_refresh(
    runtime: &ManagedRuntime,
    result: Result<(), crate::config::ConfigError>,
) -> bool {
    let restart_required = result.is_err();
    if restart_required {
        runtime
            .live
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .restart_required = true;
    }
    restart_required
}

fn pg_target_identity(raw_url: &str) -> Result<(String, u16, String), &'static str> {
    let parsed = Url::parse(raw_url).map_err(|_| "invalid_postgres_url")?;
    if !matches!(parsed.scheme(), "postgres" | "postgresql") {
        return Err("invalid_postgres_url");
    }
    let host = parsed
        .host_str()
        .map(|h| h.to_ascii_lowercase())
        .ok_or("invalid_postgres_url")?;
    if host.contains(',') {
        return Err("invalid_postgres_url");
    }
    for (k, _) in parsed.query_pairs() {
        let lower = k.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host" | "hostaddr" | "port" | "dbname" | "service" | "options"
        ) {
            return Err("target_override_forbidden");
        }
    }
    let port = parsed.port().unwrap_or(5432);
    let db = parsed.path().trim_start_matches('/').to_owned();
    if db.is_empty() {
        return Err("invalid_postgres_url");
    }
    Ok((host, port, db))
}

fn redacted_binding(binding: &InstanceBindingRecord, target: &BusinessTarget) -> Value {
    let details = match target {
        BusinessTarget::Sqlite { db_path } => json!({
            "backend": "sqlite",
            "db_path": db_path.to_string_lossy(),
        }),
        BusinessTarget::File { root } => json!({
            "backend": "file",
            "root": root.to_string_lossy(),
        }),
        BusinessTarget::Postgres {
            url,
            schema,
            max_conns,
            require_tls,
        } => {
            let (host, port, database) = pg_target_identity(url)
                .map(|(h, p, d)| (Value::String(h), Value::Number(p.into()), Value::String(d)))
                .unwrap_or((Value::Null, Value::Null, Value::Null));
            json!({
                "backend": "postgres",
                "host": host,
                "port": port,
                "database": database,
                "schema": schema,
                "max_conns": max_conns,
                "require_tls": require_tls,
            })
        }
    };
    json!({
        "revision": binding.revision,
        "binding_id": binding.binding_id,
        "backend_kind": binding.backend_kind,
        "status": binding.status.as_str(),
        "target": details,
    })
}

fn build_candidate_same_target(
    active: &BusinessTarget,
    postgres_url: Option<&str>,
    postgres_max_conns: Option<usize>,
    require_tls: Option<bool>,
) -> Result<(BusinessTarget, Option<Zeroizing<String>>, StorageTargetSpec), Response> {
    match active {
        BusinessTarget::Sqlite { db_path } => {
            if postgres_url.is_some() {
                return Err(setup_err(
                    StatusCode::CONFLICT,
                    "target_mismatch",
                    "Cannot supply PostgreSQL connection details for a bound SQLite target",
                ));
            }
            Ok((
                active.clone(),
                None,
                StorageTargetSpec::Sqlite {
                    db_path: db_path.to_string_lossy().into_owned(),
                },
            ))
        }
        BusinessTarget::File { root } => {
            if postgres_url.is_some() {
                return Err(setup_err(
                    StatusCode::CONFLICT,
                    "target_mismatch",
                    "Cannot supply PostgreSQL connection details for a bound File target",
                ));
            }
            Ok((
                active.clone(),
                None,
                StorageTargetSpec::File {
                    root: root.to_string_lossy().into_owned(),
                },
            ))
        }
        BusinessTarget::Postgres {
            url: active_url,
            schema,
            max_conns: active_max_conns,
            require_tls: active_tls,
        } => {
            let active_id = pg_target_identity(active_url).map_err(|_| {
                setup_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "invalid_active_binding",
                    "Active PostgreSQL binding URL is invalid",
                )
            })?;
            let (next_url, new_secret) = match postgres_url.filter(|u| !u.is_empty()) {
                Some(raw) => {
                    let cand_id = pg_target_identity(raw).map_err(|code| {
                        setup_err(
                            if code == "target_override_forbidden" {
                                StatusCode::CONFLICT
                            } else {
                                StatusCode::BAD_REQUEST
                            },
                            code,
                            if code == "target_override_forbidden" {
                                "PostgreSQL URI query overrides for host, port, database, service, or options are forbidden"
                            } else {
                                "Candidate PostgreSQL URL is invalid"
                            },
                        )
                    })?;
                    if cand_id != active_id {
                        return Err(setup_err(
                            StatusCode::CONFLICT,
                            "target_mismatch",
                            "Credential repair cannot change the bound PostgreSQL host, port, or database",
                        ));
                    }
                    let z = Zeroizing::new(raw.to_owned());
                    (raw.to_owned(), Some(z))
                }
                None => (active_url.clone(), None),
            };
            let max_conns = postgres_max_conns.unwrap_or(*active_max_conns).clamp(1, 64);
            let tls = require_tls.unwrap_or(*active_tls);
            if *active_tls && !tls {
                return Err(setup_err(
                    StatusCode::CONFLICT,
                    "tls_downgrade_forbidden",
                    "Cannot disable require_tls on an already TLS-bound PostgreSQL target",
                ));
            }
            Ok((
                BusinessTarget::Postgres {
                    url: next_url,
                    schema: schema.clone(),
                    max_conns,
                    require_tls: tls,
                },
                new_secret,
                StorageTargetSpec::Postgres {
                    schema: schema.clone(),
                    max_conns,
                    require_tls: tls,
                },
            ))
        }
    }
}

async fn status(State(runtime): State<Arc<ManagedRuntime>>, headers: HeaderMap) -> Response {
    if let Err(r) = require_admin(&runtime, &headers).await {
        return r;
    }
    let inst = match runtime.store.current_installation() {
        Ok(i) => i,
        Err(e) => return map_config_err(e),
    };
    let (business_state, has_live_app, pending_restart) = {
        let live = runtime.live.read().unwrap_or_else(|e| e.into_inner());
        (
            live.business_state.clone(),
            live.application.is_some(),
            live.restart_required,
        )
    };
    let degraded = matches!(business_state, BusinessAvailability::Degraded { .. });
    let binding_json = match runtime.active_target_from_binding() {
        Ok((binding, target, _)) => redacted_binding(&binding, &target),
        Err(_) => Value::Null,
    };
    Json(json!({
        "liveness": "ok",
        "setup_phase": inst.phase,
        "authority_kind": inst.authority_kind,
        "ready": has_live_app && matches!(business_state, BusinessAvailability::Ready),
        "degraded": degraded,
        "business_state": business_state,
        "data_dir": runtime.store.data_dir().to_string_lossy(),
        "server_origin": runtime.server_origin,
        "binding": binding_json,
        "restart_required": degraded || pending_restart,
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StorageRetestRequest {
    #[serde(default)]
    postgres_url: Option<String>,
    #[serde(default)]
    postgres_max_conns: Option<usize>,
    #[serde(default)]
    require_tls: Option<bool>,
}

async fn storage_retest(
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
    let req: StorageRetestRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let pg_url = req.postgres_url.map(Zeroizing::new);
    let (binding, active_target, receipt) = match runtime.active_target_from_binding() {
        Ok(v) => v,
        Err(e) => return map_config_err(e),
    };
    let (candidate, _, _) = match build_candidate_same_target(
        &active_target,
        pg_url.as_deref().map(String::as_str),
        req.postgres_max_conns,
        req.require_tls,
    ) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let probe = probe_target(
        &candidate,
        receipt.installation_id,
        Some(&receipt),
        &binding.namespace,
    )
    .await;
    let passed = probe.classification == ProbeClassification::Matching;
    let http_status = if passed {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    (
        http_status,
        Json(json!({
            "ok": passed,
            "binding_revision": binding.revision,
            "classification": probe.classification,
            "reachable": probe.reachable,
            "capabilities": probe.capabilities,
            "reason": (!passed).then_some("Target business store did not match the bound receipt or is unreachable"),
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StorageRepairRequest {
    operation_id: Uuid,
    expected_binding_revision: i64,
    #[serde(default)]
    postgres_url: Option<String>,
    #[serde(default)]
    postgres_max_conns: Option<usize>,
    #[serde(default)]
    require_tls: Option<bool>,
}

async fn storage_repair(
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
    let req: StorageRepairRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let pg_url = req.postgres_url.map(Zeroizing::new);
    if req.operation_id.is_nil() {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_setup_input",
            "operation_id must be a non-nil UUID",
        );
    }
    // Validate target and run read-only network probe BEFORE acquiring setup_gate.
    // Do NOT reject stale binding revision here so idempotent replay and operation_id_conflict
    // checks inside the IMMEDIATE write transaction can execute accurately.
    let (binding, active_target, receipt) = match runtime.active_target_from_binding() {
        Ok(v) => v,
        Err(e) => return map_config_err(e),
    };
    // Reject brand-new operations with a stale binding revision before probing (so outages do not
    // mask 409 stale_binding_revision with 422), while letting existing operation_ids proceed into
    // the IMMEDIATE write transaction for idempotent replay or operation_id_conflict detection.
    if binding.revision != req.expected_binding_revision {
        let existing_receipt = match runtime
            .store
            .has_change_receipt(req.operation_id, "storage.repair")
        {
            Ok(v) => v,
            Err(e) => return map_config_err(e),
        };
        if !existing_receipt {
            return setup_err(
                StatusCode::CONFLICT,
                "stale_binding_revision",
                "Active storage binding changed; reload instance status before repairing",
            );
        }
    }
    let (candidate, new_secret, spec) = match build_candidate_same_target(
        &active_target,
        pg_url.as_deref().map(String::as_str),
        req.postgres_max_conns,
        req.require_tls,
    ) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let probe = probe_target(
        &candidate,
        receipt.installation_id,
        Some(&receipt),
        &binding.namespace,
    )
    .await;
    if probe.classification != ProbeClassification::Matching {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "error": {
                    "code": "target_probe_failed",
                    "message": "Target business store failed read-only verification; previous binding revision preserved",
                    "retryable": true,
                },
                "binding_revision": binding.revision,
                "classification": probe.classification,
                "reachable": probe.reachable,
            })),
        )
            .into_response();
    }
    // Acquire setup_gate and re-verify admin authority immediately before commit (closes TOCTOU).
    let _gate = runtime.setup_gate.lock().await;
    let admin = match require_acting_admin(&runtime, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let sealed = match new_secret.as_deref() {
        Some(secret_str) => {
            let sref = binding
                .secret_ref
                .as_deref()
                .unwrap_or(INSTANCE_PG_SECRET_REF);
            match runtime
                .keys
                .seal(sref, "postgres_url", secret_str.as_bytes())
            {
                Ok((nonce, ct)) => Some((sref.to_owned(), nonce, ct)),
                Err(e) => return map_config_err(e),
            }
        }
        None => None,
    };
    let target_json = match serde_json::to_string(&spec) {
        Ok(s) => s,
        Err(_) => {
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "encode_failed",
                "Failed to serialize storage target specification",
            );
        }
    };
    let secret_fingerprint = new_secret
        .as_deref()
        .map(|s| receipt_payload_hash("pg_secret", &[s]))
        .unwrap_or_default();
    let payload_hash = receipt_payload_hash(
        "storage.repair",
        &[
            &req.expected_binding_revision.to_string(),
            &target_json,
            &secret_fingerprint,
        ],
    );
    let store = runtime.store.clone();
    let op_id = req.operation_id;
    let expected_rev = req.expected_binding_revision;
    let ts = now_ms();
    let updated = match tokio::task::spawn_blocking(move || {
        store.repair_active_storage_binding_secret(
            op_id,
            expected_rev,
            admin.grant_id,
            &admin.owner,
            &admin.subject,
            &admin.actor_ref,
            &payload_hash,
            sealed
                .as_ref()
                .map(|(sref, nonce, ct)| (sref.as_str(), nonce.as_slice(), ct.as_slice())),
            &target_json,
            ts,
        )
    })
    .await
    {
        Ok(Ok(rec)) => rec,
        Ok(Err(e)) => return map_config_err(e),
        Err(_) => {
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "worker_failed",
                "Instance storage worker failed",
            );
        }
    };
    runtime
        .live
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .restart_required = true;
    Json(json!({
        "ok": true,
        "operation_id": req.operation_id,
        "binding_revision": updated.revision,
        "binding": redacted_binding(&updated, &candidate),
        "restart_required": true,
    }))
    .into_response()
}

async fn get_settings(State(runtime): State<Arc<ManagedRuntime>>, headers: HeaderMap) -> Response {
    if let Err(r) = require_admin(&runtime, &headers).await {
        return r;
    }
    let inst = match runtime.store.current_installation() {
        Ok(i) => i,
        Err(e) => return map_config_err(e),
    };
    let settings = match runtime.store.load_instance_settings() {
        Ok(Some(s)) => s,
        Ok(None) => {
            return setup_err(
                StatusCode::CONFLICT,
                "missing_instance_settings",
                "Instance settings are unavailable before identity initialization",
            );
        }
        Err(e) => return map_config_err(e),
    };
    let active_policy = match runtime.store.active_oidc_group_policy() {
        Ok(p) => p,
        Err(e) => return map_config_err(e),
    };
    let oidc_json = match settings.oidc_config_json.as_deref() {
        Some(raw) => {
            let o: StoredOidcConfig = match serde_json::from_str(raw) {
                Ok(v) => v,
                Err(_) => {
                    return setup_err(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "invalid_oidc_config",
                        "Stored OIDC configuration is invalid",
                    );
                }
            };
            let admin_groups: Vec<String> = match active_policy.as_ref() {
                Some(p) => match serde_json::from_str(&p.admin_groups_json) {
                    Ok(g) => g,
                    Err(_) => {
                        return setup_err(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "invalid_oidc_policy",
                            "Stored OIDC group policy is invalid",
                        );
                    }
                },
                None => o.admin_groups,
            };
            Some(json!({
                "issuer": o.issuer,
                "client_id": o.client_id,
                "has_client_secret": settings.oidc_client_secret_ref.is_some(),
                "token_endpoint_auth_method": o.token_endpoint_auth_method,
                "scopes": o.scopes,
                "allow_http_loopback": o.allow_http_loopback,
                "claim_name": active_policy.as_ref().map(|p| p.claim_name.clone()).unwrap_or(o.claim_name),
                "admin_groups": admin_groups,
                "policy_revision": active_policy.as_ref().map(|p| p.revision),
            }))
        }
        None => None,
    };
    let binding_json = match runtime.active_target_from_binding() {
        Ok((binding, target, _)) => redacted_binding(&binding, &target),
        Err(e) if e.code == "missing_active_binding" => Value::Null,
        Err(e) => return map_config_err(e),
    };
    let restart_required = {
        let live = runtime.live.read().unwrap_or_else(|e| e.into_inner());
        live.restart_required
            || matches!(live.business_state, BusinessAvailability::Degraded { .. })
    };
    Json(json!({
        "revision": settings.revision,
        "authority_kind": inst.authority_kind,
        "public_origin": settings.public_origin,
        "server_origin": runtime.server_origin,
        "cookie_secure": settings.cookie_secure,
        "oidc": oidc_json,
        "binding": binding_json,
        "restart_required": restart_required,
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateSettingsRequest {
    operation_id: Uuid,
    expected_revision: i64,
    #[serde(default)]
    public_origin: Option<String>,
    cookie_secure: bool,
    #[serde(default)]
    oidc_client_id: Option<String>,
    #[serde(default)]
    oidc_secret_mode: Option<String>,
    #[serde(default)]
    oidc_client_secret: Option<String>,
}

async fn update_settings(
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
    let req: UpdateSettingsRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let oidc_secret = req.oidc_client_secret.map(Zeroizing::new);
    if req.operation_id.is_nil() {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_setup_input",
            "operation_id must be a non-nil UUID",
        );
    }
    let _gate = runtime.setup_gate.lock().await;
    // Re-verify admin authority after acquiring setup_gate (closes TOCTOU).
    let admin = match require_acting_admin(&runtime, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let current = match runtime.store.load_instance_settings() {
        Ok(Some(s)) => s,
        Ok(None) => {
            return setup_err(
                StatusCode::CONFLICT,
                "missing_instance_settings",
                "Instance settings are unavailable",
            );
        }
        Err(e) => return map_config_err(e),
    };
    let secret_mode = req.oidc_secret_mode.as_deref().unwrap_or("unchanged");
    let next_origin = match req.public_origin.as_deref().filter(|s| !s.is_empty()) {
        Some(o) if auth::is_valid_http_origin(o) => Some(o.to_owned()),
        Some(_) => {
            return setup_err(
                StatusCode::BAD_REQUEST,
                "invalid_public_origin",
                "public_origin must be a valid HTTP(S) origin with no trailing slash",
            );
        }
        None => current.public_origin.clone(),
    };
    let effective_origin = next_origin.as_deref().unwrap_or(&runtime.server_origin);
    if req.cookie_secure && !effective_origin.starts_with("https://") {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_cookie_secure",
            "cookie_secure=true requires an HTTPS origin",
        );
    }
    let (next_oidc_json, oidc_secret_action, replace_secret_fingerprint) = if let Some(raw_oidc) =
        current.oidc_config_json.as_deref()
    {
        let mut oidc: StoredOidcConfig = match serde_json::from_str(raw_oidc) {
            Ok(o) => o,
            Err(_) => {
                return setup_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "invalid_oidc_config",
                    "Stored OIDC configuration is invalid",
                );
            }
        };
        if let Some(cid) = req.oidc_client_id.as_deref() {
            let trimmed = cid.trim();
            if trimmed.is_empty() || trimmed.len() > 256 {
                return setup_err(
                    StatusCode::BAD_REQUEST,
                    "invalid_client_id",
                    "oidc_client_id must be 1..=256 characters",
                );
            }
            oidc.client_id = trimmed.to_owned();
        }
        let mut fp = String::new();
        let secret_action = match secret_mode {
            "unchanged" => {
                if oidc_secret.is_some() {
                    return setup_err(
                        StatusCode::BAD_REQUEST,
                        "invalid_secret_mode",
                        "oidc_client_secret is only permitted when oidc_secret_mode is replace",
                    );
                }
                None
            }
            "remove" => {
                if oidc_secret.is_some() {
                    return setup_err(
                        StatusCode::BAD_REQUEST,
                        "invalid_secret_mode",
                        "oidc_client_secret is only permitted when oidc_secret_mode is replace",
                    );
                }
                if oidc.token_endpoint_auth_method == TokenAuthMethod::ClientSecretBasic {
                    return setup_err(
                        StatusCode::BAD_REQUEST,
                        "oidc_secret_required",
                        "Cannot remove client secret when token_endpoint_auth_method is client_secret_basic",
                    );
                }
                Some(None)
            }
            "replace" => {
                let Some(z) = oidc_secret.filter(|s| !s.is_empty()) else {
                    return setup_err(
                        StatusCode::BAD_REQUEST,
                        "oidc_secret_required",
                        "Provide oidc_client_secret when oidc_secret_mode is replace",
                    );
                };
                if z.len() > 4096 {
                    return setup_err(
                        StatusCode::BAD_REQUEST,
                        "invalid_client_secret",
                        "oidc_client_secret must not exceed 4096 bytes",
                    );
                }
                fp = receipt_payload_hash("oidc_secret", &[z.as_str()]);
                match runtime
                    .keys
                    .seal(OIDC_CLIENT_SECRET_REF, "oidc_client_secret", z.as_bytes())
                {
                    Ok((nonce, ct)) => Some(Some((OIDC_CLIENT_SECRET_REF.to_owned(), nonce, ct))),
                    Err(e) => return map_config_err(e),
                }
            }
            _ => {
                return setup_err(
                    StatusCode::BAD_REQUEST,
                    "invalid_secret_mode",
                    "oidc_secret_mode must be unchanged, replace, or remove",
                );
            }
        };
        let encoded = match serde_json::to_string(&oidc) {
            Ok(s) => Some(s),
            Err(_) => {
                return setup_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "encode_failed",
                    "Failed to serialize OIDC configuration",
                );
            }
        };
        (encoded, secret_action, fp)
    } else {
        if req.oidc_client_id.is_some() || oidc_secret.is_some() || secret_mode != "unchanged" {
            return setup_err(
                StatusCode::BAD_REQUEST,
                "oidc_not_active",
                "OIDC settings cannot be edited on a Local Account instance",
            );
        }
        (None, None, String::new())
    };
    let secret_fingerprint = match &oidc_secret_action {
        None => "unchanged",
        Some(None) => "remove",
        Some(Some(_)) => replace_secret_fingerprint.as_str(),
    };
    let payload_hash = receipt_payload_hash(
        "settings.update",
        &[
            &req.expected_revision.to_string(),
            next_origin.as_deref().unwrap_or(""),
            if req.cookie_secure { "1" } else { "0" },
            next_oidc_json.as_deref().unwrap_or(""),
            secret_mode,
            if secret_mode == "replace" {
                secret_fingerprint
            } else {
                ""
            },
        ],
    );
    let store = runtime.store.clone();
    let ts = now_ms();
    let op_id = req.operation_id;
    let origin_arg = next_origin.clone();
    let oidc_arg = next_oidc_json.clone();
    let expected_rev = req.expected_revision;
    let cookie_sec = req.cookie_secure;
    let updated = match tokio::task::spawn_blocking(move || {
        store.update_instance_settings(
            op_id,
            expected_rev,
            admin.grant_id,
            &admin.owner,
            &admin.subject,
            &admin.actor_ref,
            &payload_hash,
            origin_arg.as_deref(),
            cookie_sec,
            oidc_arg.as_deref(),
            oidc_secret_action.as_ref().map(|opt| {
                opt.as_ref()
                    .map(|(r, n, c)| (r.as_str(), n.as_slice(), c.as_slice()))
            }),
            ts,
        )
    })
    .await
    {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return map_config_err(e),
        Err(_) => {
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "worker_failed",
                "Instance settings worker failed",
            );
        }
    };
    runtime
        .live
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .restart_required = true;
    Json(json!({
        "ok": true,
        "operation_id": req.operation_id,
        "revision": updated.revision,
        "public_origin": updated.public_origin,
        "cookie_secure": updated.cookie_secure,
        "restart_required": true,
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TestOidcPolicyRequest {
    expected_revision: i64,
    claim_name: String,
    admin_groups: Vec<String>,
}

async fn test_oidc_policy(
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
    let req: TestOidcPolicyRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let claim_name = match validate_claim_name(&req.claim_name) {
        Ok(c) => c.to_owned(),
        Err(_) => {
            return setup_err(
                StatusCode::BAD_REQUEST,
                "invalid_claim_name",
                "Invalid OIDC group claim name",
            );
        }
    };
    let admin_groups = match validate_admin_groups(&req.admin_groups) {
        Ok(g) => g,
        Err(_) => {
            return setup_err(
                StatusCode::BAD_REQUEST,
                "invalid_admin_groups",
                "Invalid admin group list",
            );
        }
    };
    let Some(auth) = runtime.auth() else {
        return setup_err(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
            "Administrator authentication required",
        );
    };
    if auth.is_local() {
        return setup_err(
            StatusCode::CONFLICT,
            "oidc_not_active",
            "OIDC group policy is not active on this instance",
        );
    }
    let active = match runtime.store.active_oidc_group_policy() {
        Ok(Some(p)) => p,
        Ok(None) => {
            return setup_err(
                StatusCode::CONFLICT,
                "oidc_not_active",
                "OIDC group policy is not active on this instance",
            );
        }
        Err(e) => return map_config_err(e),
    };
    if active.revision != req.expected_revision {
        return setup_err(
            StatusCode::CONFLICT,
            "stale_policy_revision",
            "Active OIDC group policy changed; reload settings before testing",
        );
    }
    let Ok(candidate) = OidcPolicyCandidate::new(active.issuer.clone(), claim_name, admin_groups)
    else {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_oidc_policy",
            "Invalid OIDC policy candidate",
        );
    };
    let (authorize_url, login_cookie) =
        match auth::routes::begin_oidc_policy_test(&auth, candidate, Some(active.revision)) {
            Ok(v) => v,
            Err(e) => return e.into_response(),
        };
    let mut resp = Json(json!({
        "authorize_url": authorize_url,
        "policy_revision": active.revision,
        "issuer": active.issuer,
    }))
    .into_response();
    resp.headers_mut().append(header::SET_COOKIE, login_cookie);
    resp
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplaceOidcPolicyRequest {
    operation_id: Uuid,
    expected_revision: i64,
    evidence_id: Uuid,
    claim_name: String,
    admin_groups: Vec<String>,
}

async fn replace_oidc_policy(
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
    let admin = match require_admin(&runtime, &headers).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let req: ReplaceOidcPolicyRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if req.operation_id.is_nil() || req.evidence_id.is_nil() || req.expected_revision < 1 {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_policy_input",
            "operation_id, evidence_id must be non-nil UUIDs and expected_revision >= 1",
        );
    }
    let claim_name = match validate_claim_name(&req.claim_name) {
        Ok(c) => c.to_owned(),
        Err(_) => {
            return setup_err(
                StatusCode::BAD_REQUEST,
                "invalid_claim_name",
                "Invalid OIDC group claim name",
            );
        }
    };
    let admin_groups = match validate_admin_groups(&req.admin_groups) {
        Ok(g) => g,
        Err(_) => {
            return setup_err(
                StatusCode::BAD_REQUEST,
                "invalid_admin_groups",
                "Invalid admin group list",
            );
        }
    };
    let Some(auth) = runtime.auth() else {
        return setup_err(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
            "Administrator authentication required",
        );
    };
    let active = match runtime.store.active_oidc_group_policy() {
        Ok(Some(p)) => p,
        Ok(None) => {
            return setup_err(
                StatusCode::CONFLICT,
                "oidc_not_active",
                "OIDC group policy is not active on this instance",
            );
        }
        Err(e) => return map_config_err(e),
    };
    let candidate = match OidcPolicyCandidate::new(active.issuer, claim_name, admin_groups) {
        Ok(c) => c,
        Err(_) => {
            return setup_err(
                StatusCode::BAD_REQUEST,
                "invalid_oidc_policy",
                "Invalid OIDC policy candidate",
            );
        }
    };
    let actor = actor_ref(&admin.owner);
    let op_id = req.operation_id;
    let expected_rev = req.expected_revision;
    let evidence_id = req.evidence_id;
    let updated = match tokio::task::spawn_blocking(move || {
        auth.replace_oidc_policy(&admin, op_id, expected_rev, evidence_id, &candidate, &actor)
    })
    .await
    {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => {
            return match e {
                AuthError::Conflict => setup_err(
                    StatusCode::CONFLICT,
                    "policy_conflict",
                    "OIDC policy revision or operation ID conflicted; reload settings and retry",
                ),
                other => other.into_response(),
            };
        }
        Err(_) => {
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "worker_failed",
                "OIDC policy worker failed",
            );
        }
    };
    Json(json!({
        "ok": true,
        "operation_id": req.operation_id,
        "revision": updated.revision,
        "claim_name": updated.claim_name,
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReceiptsQuery {
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    before_seq: Option<i64>,
}

async fn list_receipts(
    State(runtime): State<Arc<ManagedRuntime>>,
    headers: HeaderMap,
    query: Result<Query<ReceiptsQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    if let Err(r) = require_admin(&runtime, &headers).await {
        return r;
    }
    let Query(query) = match query {
        Ok(q) => q,
        Err(_) => {
            return setup_err(
                StatusCode::BAD_REQUEST,
                "invalid_query",
                "Receipts query accepts only limit and before_seq",
            );
        }
    };
    let limit = query.limit.unwrap_or(50).clamp(1, 100);
    let mut rows = match runtime
        .store
        .list_instance_change_receipts(limit + 1, query.before_seq)
    {
        Ok(r) => r,
        Err(e) => return map_config_err(e),
    };
    let has_more = rows.len() > limit;
    if has_more {
        rows.truncate(limit);
    }
    let next_before_seq = if has_more {
        rows.last().map(|r| r.seq)
    } else {
        None
    };
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "seq": r.seq,
                "operation_id": r.operation_id,
                "action": r.action,
                "object_label": r.object_label,
                "actor_ref": r.actor_ref,
                "outcome": r.outcome,
                "revision": r.revision,
                "created_at_ms": r.created_at_ms,
            })
        })
        .collect();
    Json(json!({
        "items": items,
        "has_more": has_more,
        "next_before_seq": next_before_seq,
    }))
    .into_response()
}
