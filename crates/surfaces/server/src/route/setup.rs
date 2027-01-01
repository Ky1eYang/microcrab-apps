//! Decoupled first-visit setup API (`/api/v1/setup/*`) and managed root router.
//! Runs completely outside `Application.manager`, `provenance::request`,
//! `cors::owner_api` (no `x-microcrab-vault-key`), and `route/http.rs`.
use crate::{
    auth::{
        self, Auth, AuthError,
        groups::{OidcPolicyCandidate, validate_admin_groups, validate_claim_name},
        local::{hash_password, validate_password, validate_username},
    },
    config::{ConfigError, Provider},
    instance::{
        resources::ReadinessReport,
        runtime::{
            DraftOidcPending, JWT_SECRET_REF, ManagedRuntime, OIDC_CLIENT_SECRET_REF,
            ProviderDraftSpec, SETUP_PG_SECRET_REF, SETUP_PROVIDER_SECRET_REF, StorageTargetSpec,
            StoredOidcConfig, default_storage_target_json, generate_jwt_secret, hash_check_input,
            now_ms,
        },
        store::SetupDraftRecord,
    },
    storage::binding::{BusinessTarget, ProbeClassification, TargetReceipt},
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;
use zeroize::Zeroizing;

const MAX_SETUP_BODY_BYTES: usize = 64 * 1024;
const DRAFT_COOKIE: &str = "mc_setup_draft";

#[derive(Clone)]
struct ManagedFallbackState {
    runtime: Arc<ManagedRuntime>,
    frontend: Router,
}

async fn managed_fallback(State(state): State<ManagedFallbackState>, req: Request) -> Response {
    let path = req.uri().path();
    if path.starts_with("/api/auth/") {
        return dispatch_auth(State(state.runtime), req).await;
    }
    if path == "/api" || path.starts_with("/api/") || path == "/v1" || path.starts_with("/v1/") {
        return dispatch_business(State(state.runtime), req).await;
    }
    state
        .frontend
        .oneshot(req)
        .await
        .unwrap_or_else(|err| match err {})
}

pub(crate) fn managed_router(runtime: Arc<ManagedRuntime>) -> Router {
    let setup_routes = Router::new()
        .route("/api/v1/setup/status", get(status))
        .route("/api/v1/setup/identity/local", post(claim_local))
        .route(
            "/api/v1/setup/identity/oidc/discover",
            post(oidc_draft_discover),
        )
        .route(
            "/api/v1/setup/identity/oidc/commit",
            post(oidc_draft_commit),
        )
        .route("/api/v1/setup/storage/test", post(storage_test))
        .route("/api/v1/setup/provider/test", post(provider_test))
        .route("/api/v1/setup/review", get(review))
        .route("/api/v1/setup/apply", post(apply))
        .route(
            "/api/v1/setup/operations/{operation_id}",
            get(get_operation),
        )
        .layer(DefaultBodyLimit::max(MAX_SETUP_BODY_BYTES))
        .layer(middleware::from_fn(setup_security_headers))
        .with_state(runtime.clone());

    Router::new()
        .route("/api/health", get(managed_health))
        .route("/api/v1/health", get(managed_health))
        .with_state(runtime.clone())
        .merge(setup_routes)
        .merge(super::instance::routes(runtime.clone()))
        .fallback_service(Router::new().fallback(managed_fallback).with_state(
            ManagedFallbackState {
                runtime: runtime.clone(),
                frontend: super::static_router(runtime.store.frontend_dir()),
            },
        ))
        .layer(middleware::from_fn(super::normalize_loopback_host))
}

pub(super) async fn setup_security_headers(req: Request, next: middleware::Next) -> Response {
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

pub(super) fn setup_err(
    status: StatusCode,
    code: &'static str,
    message: impl Into<String>,
) -> Response {
    let mut resp = (
        status,
        Json(json!({
            "error": {
                "code": code,
                "message": message.into(),
                "retryable": false
            }
        })),
    )
        .into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    resp
}

pub(super) fn check_rate_limit(runtime: &ManagedRuntime) -> Result<(), Response> {
    if !runtime.check_setup_rate_limit() {
        return Err(setup_err(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many setup requests; retry shortly",
        ));
    }
    Ok(())
}

pub(super) fn check_same_origin(
    runtime: &ManagedRuntime,
    headers: &HeaderMap,
) -> Result<(), Response> {
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let Some(first) = origins.next() else {
        return Err(setup_err(
            StatusCode::FORBIDDEN,
            "origin_not_allowed",
            "Same-origin Origin header is required",
        ));
    };
    if origins.next().is_some() {
        return Err(setup_err(
            StatusCode::FORBIDDEN,
            "origin_not_allowed",
            "Multiple Origin headers are rejected",
        ));
    }
    let origin = first.to_str().map_err(|_| {
        setup_err(
            StatusCode::FORBIDDEN,
            "origin_not_allowed",
            "Invalid Origin header",
        )
    })?;
    let expected = runtime
        .store
        .load_instance_settings()
        .ok()
        .flatten()
        .and_then(|s| s.public_origin)
        .unwrap_or_else(|| runtime.server_origin.clone());
    if origin != expected {
        return Err(setup_err(
            StatusCode::FORBIDDEN,
            "origin_not_allowed",
            "Origin does not match this instance",
        ));
    }
    Ok(())
}

pub(super) async fn parse_setup_json<T: serde::de::DeserializeOwned>(
    headers: &HeaderMap,
    body: Bytes,
) -> Result<T, Response> {
    let mut types = headers.get_all(header::CONTENT_TYPE).iter();
    let is_json = types
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"));
    if !is_json || types.next().is_some() {
        return Err(setup_err(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
            "Expected application/json",
        ));
    }
    if body.len() > MAX_SETUP_BODY_BYTES {
        return Err(setup_err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            "Setup request body exceeds 64 KiB",
        ));
    }
    serde_json::from_slice(&body).map_err(|_| {
        setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "Malformed setup JSON request",
        )
    })
}

fn read_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    for raw in headers.get_all(header::COOKIE) {
        let Ok(s) = raw.to_str() else { continue };
        for pair in s.split(';') {
            let trimmed = pair.trim();
            if let Some(val) = trimmed.strip_prefix(&format!("{name}=")) {
                if !val.is_empty() && val.len() <= 256 {
                    return Some(val.to_owned());
                }
            }
        }
    }
    None
}

fn new_draft_token() -> Result<String, Response> {
    let mut buf = [0u8; 24];
    getrandom::fill(&mut buf).map_err(|_| {
        setup_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "entropy_unavailable",
            "Secure random generation failed",
        )
    })?;
    use base64::Engine;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf))
}

fn draft_cookie_header(token: &str, secure: bool) -> Result<HeaderValue, Response> {
    let suffix = if secure { "; Secure" } else { "" };
    let val =
        format!("{DRAFT_COOKIE}={token}; Path=/; Max-Age=3600; HttpOnly; SameSite=Lax{suffix}");
    HeaderValue::from_str(&val).map_err(|_| {
        setup_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "cookie_error",
            "Failed to construct setup cookie",
        )
    })
}

pub(super) fn map_config_err(err: ConfigError) -> Response {
    let status = match err.code {
        "already_initialized"
        | "setup_phase_conflict"
        | "stale_draft_revision"
        | "stale_binding_revision"
        | "stale_settings_revision"
        | "stale_policy_revision"
        | "policy_revision_changed"
        | "policy_revision_overflow"
        | "instance_not_ready"
        | "missing_active_policy"
        | "missing_active_binding"
        | "missing_instance_settings"
        | "installation_mismatch"
        | "target_mismatch"
        | "apply_in_progress"
        | "stale_provider_revision"
        | "provider_already_exists"
        | "default_provider_active"
        | "provider_not_active"
        | "provider_status_unchanged"
        | "stale_agent_revision"
        | "agent_already_exists"
        | "replace_confirmation_required"
        | "default_agent_active"
        | "agent_not_active"
        | "agent_status_unchanged"
        | "stale_limits_revision"
        | "operation_id_conflict" => StatusCode::CONFLICT,
        "provider_not_found" | "agent_not_found" | "limits_not_found" => StatusCode::NOT_FOUND,
        "invalid_or_expired_evidence" | "acting_grant_not_admin" | "issuer_change_forbidden" => {
            StatusCode::FORBIDDEN
        }
        "invalid_setup_input"
        | "invalid_storage_target"
        | "postgres_url_required"
        | "invalid_policy_input"
        | "invalid_test_evidence"
        | "unsupported_capability"
        | "secret_replacement_required" => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    setup_err(status, err.code, err.cause)
}

pub(super) async fn require_admin(
    runtime: &ManagedRuntime,
    headers: &HeaderMap,
) -> Result<auth::Principal, Response> {
    let Some(auth) = runtime.auth() else {
        return Err(setup_err(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
            "Administrator authentication required",
        ));
    };
    let headers_bg = headers.clone();
    let (principal, role) =
        tokio::task::spawn_blocking(move || auth.authenticate_with_role(&headers_bg))
            .await
            .map_err(|_| {
                setup_err(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "Auth worker failed",
                )
            })?
            .map_err(|e| match e {
                AuthError::Unauthorized | AuthError::UnauthorizedReason(_) => {
                    setup_err(StatusCode::UNAUTHORIZED, "unauthenticated", e.to_string())
                }
                AuthError::AccessDenied => setup_err(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "Administrator role required",
                ),
                _ => setup_err(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    e.to_string(),
                ),
            })?;
    if role.role != "admin" {
        return Err(setup_err(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Administrator role required",
        ));
    }
    Ok(principal)
}

fn sanitized_draft_json(draft: &SetupDraftRecord) -> Value {
    let storage_target: Value =
        serde_json::from_str(&draft.storage_target_json).unwrap_or(Value::Null);
    let provider_draft: Value = draft
        .provider_draft_json
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or(Value::Null);
    json!({
        "draft_revision": draft.draft_revision,
        "public_origin": draft.public_origin,
        "storage": {
            "backend": draft.storage_backend,
            "target": storage_target,
            "has_secret": draft.storage_secret_ref.is_some(),
            "checked": draft.storage_checked_hash.is_some(),
        },
        "provider": {
            "mode": draft.provider_mode,
            "config": provider_draft,
            "has_api_key": draft.provider_secret_ref.is_some(),
            "checked": draft.provider_checked_hash.is_some(),
        },
        "pending_apply_operation_id": draft.pending_apply_operation_id,
        "pending_binding_id": draft.pending_binding_id,
    })
}

async fn managed_health(State(runtime): State<Arc<ManagedRuntime>>) -> Json<Value> {
    let phase = runtime.phase();
    Json(json!({
        "status": "ok",
        "phase": phase,
        "protocol": microcrab_protocol::application::VERSION,
    }))
}

async fn dispatch_auth(State(runtime): State<Arc<ManagedRuntime>>, req: Request) -> Response {
    let phase = runtime.phase();
    if phase == "draft" {
        // In draft phase, ONLY `/api/auth/callback` for an active browser-bound draft
        // OIDC test is admitted; it never issues a session cookie.
        if req.method() == Method::GET && req.uri().path() == "/api/auth/callback" {
            let draft_cookie = read_cookie(req.headers(), DRAFT_COOKIE);
            let draft_auth = {
                let live = runtime.live.read().unwrap_or_else(|e| e.into_inner());
                live.draft_oidc.as_ref().and_then(|d| {
                    (draft_cookie.as_deref() == Some(d.browser_token.as_str()))
                        .then(|| d.draft_auth.clone())
                })
            };
            let Some(draft_auth) = draft_auth else {
                return setup_err(
                    StatusCode::UNAUTHORIZED,
                    "draft_oidc_unavailable",
                    "No matching active setup OIDC test session",
                );
            };
            return auth::router(draft_auth)
                .oneshot(req)
                .await
                .unwrap_or_else(|_| {
                    setup_err(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "auth_error",
                        "Auth router error",
                    )
                });
        }
        return setup_err(
            StatusCode::CONFLICT,
            "setup_required",
            "Instance setup has not initialized authentication yet",
        );
    }
    let Some(live_auth) = runtime.auth() else {
        return setup_err(
            StatusCode::SERVICE_UNAVAILABLE,
            "auth_unavailable",
            "Authentication authority is not initialized",
        );
    };
    // Re-check that a late draft OIDC callback cannot produce a second login after Local wins.
    auth::router(live_auth)
        .oneshot(req)
        .await
        .unwrap_or_else(|_| {
            setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "auth_error",
                "Auth router error",
            )
        })
}

async fn dispatch_business(State(runtime): State<Arc<ManagedRuntime>>, req: Request) -> Response {
    let (business_router, business_state) = {
        let live = runtime.live.read().unwrap_or_else(|e| e.into_inner());
        (live.business_router.clone(), live.business_state.clone())
    };
    match business_router {
        Some(router) => router.oneshot(req).await.unwrap_or_else(|_| {
            setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "router_error",
                "Business router error",
            )
        }),
        None => match business_state {
            crate::instance::runtime::BusinessAvailability::Degraded {
                code,
                message,
                retryable,
                since_ms,
            } => {
                let mut resp = (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({
                        "error": {
                            "code": code,
                            "message": message,
                            "retryable": retryable,
                            "since_ms": since_ms,
                        }
                    })),
                )
                    .into_response();
                resp.headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                resp.headers_mut().insert(
                    header::REFERRER_POLICY,
                    HeaderValue::from_static("no-referrer"),
                );
                resp
            }
            _ => setup_err(
                StatusCode::SERVICE_UNAVAILABLE,
                "setup_required",
                "Instance setup must complete before business endpoints are available",
            ),
        },
    }
}

async fn status(State(runtime): State<Arc<ManagedRuntime>>, headers: HeaderMap) -> Response {
    let inst = match runtime.store.current_installation() {
        Ok(i) => i,
        Err(e) => return map_config_err(e),
    };
    let mut set_draft_cookie = None;
    if inst.phase == "draft" && read_cookie(&headers, DRAFT_COOKIE).is_none() {
        let token = match new_draft_token() {
            Ok(t) => t,
            Err(r) => return r,
        };
        let secure = runtime.server_origin.starts_with("https://");
        match draft_cookie_header(&token, secure) {
            Ok(hv) => set_draft_cookie = Some(hv),
            Err(r) => return r,
        }
    }
    let is_admin = if inst.phase != "draft" {
        require_admin(&runtime, &headers).await.is_ok()
    } else {
        false
    };
    let is_live_ready = inst.phase == "ready" && {
        let live = runtime.live.read().unwrap_or_else(|e| e.into_inner());
        live.application.is_some()
            && matches!(
                live.business_state,
                crate::instance::runtime::BusinessAvailability::Ready
            )
    };
    let mut body = json!({
        "phase": inst.phase,
        "authority_kind": inst.authority_kind,
        "initialized": inst.phase != "draft",
        "ready": is_live_ready,
        "server_origin": runtime.server_origin,
    });
    if inst.phase == "draft" || is_admin {
        body["data_dir"] = json!(runtime.store.data_dir().to_string_lossy());
    }
    if is_admin && matches!(inst.phase.as_str(), "configuring" | "applying") {
        let draft = runtime
            .store
            .load_setup_draft()
            .ok()
            .flatten()
            .map(|d| sanitized_draft_json(&d));
        let resources = runtime.readiness_report();
        body["draft"] = json!(draft);
        body["resources"] = json!(resources);
    }
    let mut resp = Json(body).into_response();
    if let Some(hv) = set_draft_cookie {
        resp.headers_mut().append(header::SET_COOKIE, hv);
    }
    resp
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalClaimRequest {
    operation_id: Uuid,
    username: String,
    #[serde(default)]
    display_name: Option<String>,
    password: String,
    #[serde(default)]
    public_origin: Option<String>,
    #[serde(default)]
    cookie_secure: Option<bool>,
}

async fn claim_local(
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
    let req: LocalClaimRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let username = match validate_username(&req.username) {
        Ok(u) => u.to_owned(),
        Err(e) => return setup_err(StatusCode::BAD_REQUEST, "invalid_username", e.to_string()),
    };
    if let Err(e) = validate_password(&req.password) {
        return setup_err(StatusCode::BAD_REQUEST, "invalid_password", e.to_string());
    }
    let display_name = req
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .unwrap_or(&username)
        .to_owned();
    let origin = match req.public_origin.as_deref() {
        Some(o) if auth::is_valid_http_origin(o) => {
            if headers.get(header::ORIGIN).and_then(|h| h.to_str().ok()) != Some(o) {
                return setup_err(
                    StatusCode::BAD_REQUEST,
                    "public_origin_mismatch",
                    "public_origin must match the current request origin to prevent locking out setup",
                );
            }
            Some(o.to_owned())
        }
        Some(_) => {
            return setup_err(
                StatusCode::BAD_REQUEST,
                "invalid_public_origin",
                "public_origin must be a valid HTTP(S) origin with no trailing slash",
            );
        }
        None => None,
    };
    let effective_origin = origin.as_deref().unwrap_or(&runtime.server_origin);
    let cookie_secure = req
        .cookie_secure
        .unwrap_or_else(|| effective_origin.starts_with("https://"));
    if cookie_secure && !effective_origin.starts_with("https://") {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_cookie_secure",
            "cookie_secure=true requires an HTTPS origin",
        );
    }

    let _gate = runtime.setup_gate.lock().await;
    if runtime.phase() != "draft" {
        return setup_err(
            StatusCode::CONFLICT,
            "already_initialized",
            "Instance identity has already been established",
        );
    }
    let password = Zeroizing::new(req.password);
    let password_hash = match tokio::task::spawn_blocking(move || {
        hash_password(
            password.as_str(),
            auth::local::LocalPasswordParams::default(),
        )
    })
    .await
    {
        Ok(Ok(h)) => h,
        _ => {
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "hash_failed",
                "Password hashing failed",
            );
        }
    };
    let jwt_secret = match generate_jwt_secret() {
        Ok(s) => s,
        Err(e) => return map_config_err(e),
    };
    let (jwt_nonce, jwt_ct) =
        match runtime
            .keys
            .seal(JWT_SECRET_REF, "jwt_secret", jwt_secret.as_bytes())
        {
            Ok(v) => v,
            Err(e) => return map_config_err(e),
        };
    let default_storage = default_storage_target_json(runtime.store.data_dir());
    let subject = Uuid::new_v4();
    let ts = now_ms();
    let store = runtime.store.clone();
    let op_id = req.operation_id;
    let origin_opt = origin.clone();
    let acct = match tokio::task::spawn_blocking(move || {
        store.claim_setup_local(
            op_id,
            subject,
            &username,
            &display_name,
            &password_hash,
            origin_opt.as_deref(),
            cookie_secure,
            JWT_SECRET_REF,
            &jwt_nonce,
            &jwt_ct,
            &default_storage,
            ts,
        )
    })
    .await
    {
        Ok(Ok(a)) => a,
        Ok(Err(e)) => return map_config_err(e),
        Err(_) => {
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "worker_failed",
                "Setup worker failed",
            );
        }
    };

    // Clear any in-flight draft OIDC state so a late callback can never hijack the instance.
    let auth = match runtime.reconstruct_auth().await {
        Ok(a) => a,
        Err(e) => {
            tracing::warn!(error = %e, "failed to initialize local auth after claim");
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "auth_init_failed",
                "Failed to initialize authentication authority",
            );
        }
    };
    let session_cookie = match auth::routes::issue_local_session_cookie(&auth, &acct) {
        Ok(hv) => hv,
        Err(e) => {
            tracing::warn!(error = %e, "failed to issue initial local session cookie");
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "cookie_error",
                "Failed to issue session cookie",
            );
        }
    };
    {
        let mut live = runtime.live.write().unwrap_or_else(|e| e.into_inner());
        live.draft_oidc = None;
        live.auth = Some(auth);
    }
    let mut resp = Json(json!({
        "phase": "configuring",
        "authority_kind": "local",
        "operation_id": req.operation_id,
        "authenticated": true,
    }))
    .into_response();
    resp.headers_mut()
        .append(header::SET_COOKIE, session_cookie);
    resp
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OidcDraftDiscoverRequest {
    issuer: String,
    client_id: String,
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    token_endpoint_auth_method: auth::TokenAuthMethod,
    #[serde(default)]
    scopes: Option<Vec<String>>,
    #[serde(default)]
    authorization_endpoint: Option<String>,
    #[serde(default)]
    token_endpoint: Option<String>,
    #[serde(default)]
    jwks_uri: Option<String>,
    #[serde(default)]
    allow_http_loopback: bool,
    claim_name: String,
    admin_groups: Vec<String>,
}

async fn oidc_draft_discover(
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
    let Some(browser_token) = read_cookie(&headers, DRAFT_COOKIE) else {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "draft_cookie_required",
            "Fetch GET /api/v1/setup/status before starting OIDC setup test",
        );
    };
    let req: OidcDraftDiscoverRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Err(e) = validate_claim_name(&req.claim_name) {
        return setup_err(StatusCode::BAD_REQUEST, "invalid_claim_name", e.to_string());
    }
    let admin_groups = match validate_admin_groups(&req.admin_groups) {
        Ok(g) => g,
        Err(e) => {
            return setup_err(
                StatusCode::BAD_REQUEST,
                "invalid_admin_groups",
                e.to_string(),
            );
        }
    };
    let candidate =
        match OidcPolicyCandidate::new(&req.issuer, &req.claim_name, admin_groups.clone()) {
            Ok(c) => c,
            Err(e) => {
                return setup_err(
                    StatusCode::BAD_REQUEST,
                    "invalid_oidc_policy",
                    e.to_string(),
                );
            }
        };
    let _gate = runtime.setup_gate.lock().await;
    if runtime.phase() != "draft" {
        return setup_err(
            StatusCode::CONFLICT,
            "already_initialized",
            "Instance identity has already been established",
        );
    }
    let oidc_cfg = StoredOidcConfig {
        issuer: req.issuer,
        client_id: req.client_id,
        token_endpoint_auth_method: req.token_endpoint_auth_method,
        scopes: req
            .scopes
            .unwrap_or_else(|| vec!["openid".into(), "profile".into(), "email".into()]),
        authorization_endpoint: req.authorization_endpoint,
        token_endpoint: req.token_endpoint,
        jwks_uri: req.jwks_uri,
        allow_http_loopback: req.allow_http_loopback,
        claim_name: req.claim_name,
        admin_groups,
    };
    let tmp_jwt = match generate_jwt_secret() {
        Ok(s) => s,
        Err(e) => return map_config_err(e),
    };
    let cookie_secure = runtime.server_origin.starts_with("https://");
    let auth_cfg = runtime.build_oidc_auth_config(
        &runtime.server_origin,
        cookie_secure,
        &tmp_jwt,
        &oidc_cfg,
        req.client_secret.clone(),
    );
    let draft_auth = match Auth::connect_managed_oidc(auth_cfg, runtime.store.clone()).await {
        Ok(a) => a,
        Err(e) => {
            tracing::warn!(error = %e, "draft OIDC discovery failed");
            return setup_err(
                StatusCode::BAD_GATEWAY,
                "oidc_discovery_failed",
                "OIDC discovery failed for the supplied issuer",
            );
        }
    };
    let (authorize_url, login_cookie) =
        match auth::routes::begin_draft_oidc_test(&draft_auth, candidate.clone()) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "failed to initiate draft OIDC test login");
                return setup_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "oidc_draft_failed",
                    "Failed to initiate OIDC test login",
                );
            }
        };
    runtime
        .live
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .draft_oidc = Some(DraftOidcPending {
        browser_token,
        draft_auth,
        config: oidc_cfg,
        client_secret: req.client_secret.map(Zeroizing::new),
        candidate,
    });
    let mut resp = Json(json!({
        "authorize_url": authorize_url,
    }))
    .into_response();
    resp.headers_mut().append(header::SET_COOKIE, login_cookie);
    resp
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OidcDraftCommitRequest {
    operation_id: Uuid,
    evidence_id: Uuid,
    #[serde(default)]
    public_origin: Option<String>,
    #[serde(default)]
    cookie_secure: Option<bool>,
}

async fn oidc_draft_commit(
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
    let Some(browser_token) = read_cookie(&headers, DRAFT_COOKIE) else {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "draft_cookie_required",
            "Missing setup draft cookie",
        );
    };
    let req: OidcDraftCommitRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let origin = match req.public_origin.as_deref() {
        Some(o) if auth::is_valid_http_origin(o) => {
            if headers.get(header::ORIGIN).and_then(|h| h.to_str().ok()) != Some(o) {
                return setup_err(
                    StatusCode::BAD_REQUEST,
                    "public_origin_mismatch",
                    "public_origin must match the current request origin to prevent locking out setup",
                );
            }
            Some(o.to_owned())
        }
        Some(_) => {
            return setup_err(
                StatusCode::BAD_REQUEST,
                "invalid_public_origin",
                "public_origin must be a valid HTTP(S) origin with no trailing slash",
            );
        }
        None => None,
    };
    let effective_origin = origin.as_deref().unwrap_or(&runtime.server_origin);
    let cookie_secure = req
        .cookie_secure
        .unwrap_or_else(|| effective_origin.starts_with("https://"));
    if cookie_secure && !effective_origin.starts_with("https://") {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_cookie_secure",
            "cookie_secure=true requires an HTTPS origin",
        );
    }

    let _gate = runtime.setup_gate.lock().await;
    if runtime.phase() != "draft" {
        return setup_err(
            StatusCode::CONFLICT,
            "already_initialized",
            "Instance identity has already been established",
        );
    }
    let (oidc_cfg, oidc_secret, candidate) = {
        let live = runtime.live.read().unwrap_or_else(|e| e.into_inner());
        let Some(pending) = live.draft_oidc.as_ref() else {
            return setup_err(
                StatusCode::CONFLICT,
                "draft_oidc_missing",
                "Start OIDC discovery test before committing",
            );
        };
        if pending.browser_token != browser_token {
            return setup_err(
                StatusCode::FORBIDDEN,
                "draft_cookie_mismatch",
                "OIDC test belongs to another browser session",
            );
        }
        (
            pending.config.clone(),
            pending.client_secret.clone(),
            pending.candidate.clone(),
        )
    };
    let jwt_secret = match generate_jwt_secret() {
        Ok(s) => s,
        Err(e) => return map_config_err(e),
    };
    let (jwt_nonce, jwt_ct) =
        match runtime
            .keys
            .seal(JWT_SECRET_REF, "jwt_secret", jwt_secret.as_bytes())
        {
            Ok(v) => v,
            Err(e) => return map_config_err(e),
        };
    let oidc_secret_sealed = match oidc_secret.as_deref() {
        Some(sec) => {
            match runtime
                .keys
                .seal(OIDC_CLIENT_SECRET_REF, "oidc_client_secret", sec.as_bytes())
            {
                Ok((n, ct)) => Some((n, ct)),
                Err(e) => return map_config_err(e),
            }
        }
        None => None,
    };
    let oidc_config_json = match serde_json::to_string(&oidc_cfg) {
        Ok(s) => s,
        Err(_) => {
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "serialize_failed",
                "Failed to encode OIDC configuration",
            );
        }
    };
    let default_storage = default_storage_target_json(runtime.store.data_dir());
    let store = runtime.store.clone();
    let op_id = req.operation_id;
    let ev_id = req.evidence_id;
    let origin_opt = origin.clone();
    let ts = now_ms();
    let res = tokio::task::spawn_blocking(move || {
        store.claim_setup_oidc(
            op_id,
            ev_id,
            &candidate.issuer,
            &candidate.claim_name,
            &candidate.admin_groups_json,
            origin_opt.as_deref(),
            cookie_secure,
            JWT_SECRET_REF,
            &jwt_nonce,
            &jwt_ct,
            &oidc_config_json,
            oidc_secret_sealed
                .as_ref()
                .map(|(n, ct)| (OIDC_CLIENT_SECRET_REF, n.as_slice(), ct.as_slice())),
            &default_storage,
            ts,
        )
    })
    .await;
    match res {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => return map_config_err(e),
        Err(_) => {
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "worker_failed",
                "Setup worker failed",
            );
        }
    }
    let auth = match runtime.reconstruct_auth().await {
        Ok(a) => a,
        Err(e) => {
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "auth_init_failed",
                e.to_string(),
            );
        }
    };
    {
        let mut live = runtime.live.write().unwrap_or_else(|e| e.into_inner());
        live.draft_oidc = None;
        live.auth = Some(auth);
    }
    // No transient local OIDC administrator: caller must sign in through normal OIDC flow.
    Json(json!({
        "phase": "configuring",
        "authority_kind": "oidc",
        "operation_id": req.operation_id,
        "requires_login": true,
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StorageTestRequest {
    expected_draft_revision: i64,
    backend: String,
    #[serde(default)]
    postgres_url: Option<String>,
    #[serde(default)]
    postgres_schema: Option<String>,
    #[serde(default)]
    postgres_max_conns: Option<usize>,
    #[serde(default)]
    require_tls: bool,
}

async fn storage_test(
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
    let req: StorageTestRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let _gate = runtime.setup_gate.lock().await;
    if runtime.phase() != "configuring" {
        return setup_err(
            StatusCode::CONFLICT,
            "setup_phase_conflict",
            "Storage draft can only be modified in configuring phase",
        );
    }
    let (spec, target, pg_secret_bytes, clear_secret) = match req.backend.as_str() {
        "sqlite" => {
            let db_path = runtime.store.data_dir().join("storage.sqlite");
            (
                StorageTargetSpec::Sqlite {
                    db_path: db_path.to_string_lossy().into_owned(),
                },
                BusinessTarget::Sqlite { db_path },
                None,
                true,
            )
        }
        "file" => {
            let root = runtime.store.data_dir().join("storage");
            (
                StorageTargetSpec::File {
                    root: root.to_string_lossy().into_owned(),
                },
                BusinessTarget::File { root },
                None,
                true,
            )
        }
        "postgres" => {
            let Some(url) = req.postgres_url.filter(|u| !u.trim().is_empty()) else {
                return setup_err(
                    StatusCode::BAD_REQUEST,
                    "postgres_url_required",
                    "PostgreSQL URL is required",
                );
            };
            let schema = req.postgres_schema.unwrap_or_else(|| "microcrab".into());
            let max_conns = req.postgres_max_conns.unwrap_or(8).clamp(1, 256);
            (
                StorageTargetSpec::Postgres {
                    schema: schema.clone(),
                    max_conns,
                    require_tls: req.require_tls,
                },
                BusinessTarget::Postgres {
                    url: url.clone(),
                    schema,
                    max_conns,
                    require_tls: req.require_tls,
                },
                Some(Zeroizing::new(url.into_bytes())),
                false,
            )
        }
        _ => {
            return setup_err(
                StatusCode::BAD_REQUEST,
                "invalid_storage_backend",
                "Expected sqlite, file, or postgres",
            );
        }
    };
    let target_json = serde_json::to_string(&spec).expect("StorageTargetSpec serializable");
    let check_hash = hash_check_input(
        "storage",
        &target_json,
        pg_secret_bytes.as_deref().map(|b| b.as_slice()),
    );
    let probe = crate::storage::binding::probe_target(
        &target,
        runtime.store.installation_id(),
        None,
        &runtime.store.data_dir().to_string_lossy(),
    )
    .await;
    let passed = matches!(
        probe.classification,
        ProbeClassification::Empty | ProbeClassification::Matching
    );
    let sealed = match pg_secret_bytes.as_deref() {
        Some(bytes) => {
            match runtime
                .keys
                .seal(SETUP_PG_SECRET_REF, "postgres_url", bytes.as_slice())
            {
                Ok(v) => Some(v),
                Err(e) => return map_config_err(e),
            }
        }
        None => None,
    };
    let store = runtime.store.clone();
    let backend = req.backend.clone();
    let tj = target_json.clone();
    let ch = passed.then_some(check_hash);
    let ts = now_ms();
    let next_rev = match tokio::task::spawn_blocking(move || {
        store.update_setup_draft_storage(
            req.expected_draft_revision,
            &backend,
            &tj,
            sealed
                .as_ref()
                .map(|(n, ct)| (SETUP_PG_SECRET_REF, n.as_slice(), ct.as_slice())),
            clear_secret,
            ch.as_deref(),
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
                "Setup worker failed",
            );
        }
    };
    let status = if passed {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    (
        status,
        Json(json!({
            "draft_revision": next_rev,
            "ok": passed,
            "probe": probe,
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderTestRequest {
    expected_draft_revision: i64,
    mode: String,
    #[serde(default)]
    provider: Option<ProviderDraftSpec>,
    #[serde(default)]
    api_key: Option<String>,
}

async fn provider_test(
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
    let req: ProviderTestRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let _gate = runtime.setup_gate.lock().await;
    if runtime.phase() != "configuring" {
        return setup_err(
            StatusCode::CONFLICT,
            "setup_phase_conflict",
            "Provider draft can only be modified in configuring phase",
        );
    }
    match req.mode.as_str() {
        "skip" => {
            let check_hash = hash_check_input("provider_skip", "{}", None);
            let store = runtime.store.clone();
            let ts = now_ms();
            let next_rev = match tokio::task::spawn_blocking(move || {
                store.update_setup_draft_provider(
                    req.expected_draft_revision,
                    "skip",
                    None,
                    None,
                    true,
                    Some(&check_hash),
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
                        "Setup worker failed",
                    );
                }
            };
            Json(json!({
                "draft_revision": next_rev,
                "ok": true,
                "mode": "skip",
            }))
            .into_response()
        }
        "configured" => {
            let Some(spec) = req.provider else {
                return setup_err(
                    StatusCode::BAD_REQUEST,
                    "provider_required",
                    "provider configuration is required when mode=configured",
                );
            };
            if spec.provider_id.trim().is_empty() || spec.provider_id.starts_with("user:") {
                return setup_err(
                    StatusCode::BAD_REQUEST,
                    "invalid_provider_id",
                    "Shared provider_id must be non-empty and must not start with user:",
                );
            }
            if spec.model.trim().is_empty() {
                return setup_err(
                    StatusCode::BAD_REQUEST,
                    "invalid_model",
                    "model must not be empty",
                );
            }
            if spec.protocol.is_decision() {
                return setup_err(
                    StatusCode::BAD_REQUEST,
                    "unsupported_capability",
                    "Native Decision provider cannot be the default shared provider",
                );
            }
            let api_key = req.api_key.filter(|k| !k.is_empty()).map(Zeroizing::new);
            let candidate = Provider {
                protocol: spec.protocol,
                auth: spec.auth,
                endpoint: spec.endpoint.clone(),
                model: spec.model.clone(),
                api_key: api_key.as_ref().map(|s| s.as_str().to_owned()),
                timeout_ms: spec.timeout_ms,
                max_request_bytes: spec.max_request_bytes,
                headers: spec.headers.clone(),
                google_function_response_media: spec.google_function_response_media,
            };
            let valid_err = candidate.validate_transport_route().err();
            let draft_json = serde_json::to_string(&spec).expect("ProviderDraftSpec serializable");
            let passed = valid_err.is_none();
            let check_hash = hash_check_input(
                "provider_configured",
                &draft_json,
                api_key.as_deref().map(|s| s.as_bytes()),
            );
            let sealed = match api_key.as_deref() {
                Some(key) => match runtime.keys.seal(
                    SETUP_PROVIDER_SECRET_REF,
                    "shared_provider_api_key",
                    key.as_bytes(),
                ) {
                    Ok(v) => Some(v),
                    Err(e) => return map_config_err(e),
                },
                None => None,
            };
            let clear_secret = api_key.is_none();
            let store = runtime.store.clone();
            let ch = passed.then_some(check_hash);
            let dj = draft_json.clone();
            let ts = now_ms();
            let next_rev = match tokio::task::spawn_blocking(move || {
                store.update_setup_draft_provider(
                    req.expected_draft_revision,
                    "configured",
                    Some(&dj),
                    sealed
                        .as_ref()
                        .map(|(n, ct)| (SETUP_PROVIDER_SECRET_REF, n.as_slice(), ct.as_slice())),
                    clear_secret,
                    ch.as_deref(),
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
                        "Setup worker failed",
                    );
                }
            };
            if let Some(err) = valid_err {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({
                        "draft_revision": next_rev,
                        "ok": false,
                        "error": { "code": err.code, "message": err.cause },
                    })),
                )
                    .into_response();
            }
            Json(json!({
                "draft_revision": next_rev,
                "ok": true,
                "mode": "configured",
            }))
            .into_response()
        }
        _ => setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_provider_mode",
            "Expected skip or configured",
        ),
    }
}

fn evaluate_apply_blockers(draft: &SetupDraftRecord, readiness: &ReadinessReport) -> Vec<String> {
    let mut blockers = readiness.blocking_reasons.clone();
    if draft.storage_checked_hash.is_none() {
        blockers.push("storage target check has not passed for the current draft".into());
    }
    if draft.provider_mode == "configured" && draft.provider_checked_hash.is_none() {
        blockers.push("shared provider check has not passed for the current draft".into());
    }
    blockers
}

async fn review(State(runtime): State<Arc<ManagedRuntime>>, headers: HeaderMap) -> Response {
    if let Err(r) = require_admin(&runtime, &headers).await {
        return r;
    }
    let inst = match runtime.store.current_installation() {
        Ok(i) => i,
        Err(e) => return map_config_err(e),
    };
    let draft = match runtime.store.load_setup_draft() {
        Ok(Some(d)) => d,
        Ok(None) => {
            return setup_err(
                StatusCode::CONFLICT,
                "setup_draft_missing",
                "Setup draft is unavailable",
            );
        }
        Err(e) => return map_config_err(e),
    };
    let readiness = runtime.readiness_report();
    let blocking_reasons = if inst.phase == "applying" {
        Vec::new()
    } else {
        evaluate_apply_blockers(&draft, &readiness)
    };
    Json(json!({
        "phase": inst.phase,
        "can_apply": matches!(inst.phase.as_str(), "configuring" | "applying") && blocking_reasons.is_empty(),
        "blocking_reasons": blocking_reasons,
        "warnings": readiness.warnings,
        "draft": sanitized_draft_json(&draft),
        "resources": readiness.resources,
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyRequest {
    operation_id: Uuid,
    #[serde(default)]
    expected_draft_revision: Option<i64>,
}

async fn apply(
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
    let req: ApplyRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let _gate = runtime.setup_gate.lock().await;
    let inst = match runtime.store.current_installation() {
        Ok(i) => i,
        Err(e) => return map_config_err(e),
    };
    if inst.phase == "ready" {
        if inst.operation_id == Some(req.operation_id) {
            let needs_assembly = runtime
                .live
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .business_router
                .is_none();
            if needs_assembly {
                let Some(live_auth) = runtime.auth() else {
                    return setup_err(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "auth_unavailable",
                        "Authentication authority unavailable after activation",
                    );
                };
                match runtime.assemble_ready_application(live_auth).await {
                    Ok((application, business_router)) => {
                        let mut live = runtime.live.write().unwrap_or_else(|e| e.into_inner());
                        live.application = Some(application);
                        live.business_router = Some(business_router);
                        live.business_state = crate::instance::runtime::BusinessAvailability::Ready;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "failed to assemble ready application on idempotent retry");
                        return setup_err(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "activation_failed",
                            "Failed to activate business runtime; retry apply with the same operation_id",
                        );
                    }
                }
            }
            return Json(json!({
                "phase": "ready",
                "operation_id": req.operation_id,
                "binding_id": inst.binding_id,
                "status": "completed",
            }))
            .into_response();
        }
        return setup_err(
            StatusCode::CONFLICT,
            "already_initialized",
            "Instance setup is already complete",
        );
    }
    if inst.phase == "draft" {
        return setup_err(
            StatusCode::CONFLICT,
            "setup_phase_conflict",
            "Identity must be established before apply",
        );
    }
    let draft = match runtime.store.load_setup_draft() {
        Ok(Some(d)) => d,
        Ok(None) => {
            return setup_err(
                StatusCode::CONFLICT,
                "setup_draft_missing",
                "Setup draft is unavailable",
            );
        }
        Err(e) => return map_config_err(e),
    };
    if inst.phase == "configuring" {
        if req
            .expected_draft_revision
            .is_some_and(|exp| exp != draft.draft_revision)
        {
            return setup_err(
                StatusCode::CONFLICT,
                "stale_draft_revision",
                "Setup draft changed; reload review before applying",
            );
        }
        let readiness = runtime.readiness_report();
        let blockers = evaluate_apply_blockers(&draft, &readiness);
        if !blockers.is_empty() {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({
                    "error": {
                        "code": "required_resources_unverified",
                        "message": blockers.join("; "),
                        "retryable": false,
                    },
                    "blocking_reasons": blockers,
                    "warnings": readiness.warnings,
                    "resources": readiness.resources,
                })),
            )
                .into_response();
        }
    }
    let target = match runtime.draft_target_from_record(&draft) {
        Ok(t) => t,
        Err(e) => return map_config_err(e),
    };
    let namespace = runtime.store.data_dir().to_string_lossy().into_owned();
    let binding_id = draft.pending_binding_id.unwrap_or_else(Uuid::new_v4);
    let staged_provider = if draft.provider_mode == "configured" {
        let Some(raw_json) = draft.provider_draft_json.as_deref() else {
            return setup_err(
                StatusCode::CONFLICT,
                "invalid_staged_provider",
                "Configured shared provider draft is missing",
            );
        };
        let parsed = match serde_json::from_str::<ProviderDraftSpec>(raw_json) {
            Ok(p) => p,
            Err(_) => {
                return setup_err(
                    StatusCode::CONFLICT,
                    "invalid_staged_provider",
                    "Configured shared provider draft is invalid",
                );
            }
        };
        // Recompute check hash against current draft JSON + decrypted secret to reject tampered drafts.
        let secret_bytes = match draft.provider_secret_ref.as_deref() {
            Some(sref) => match runtime.open_secret_string(sref, "shared_provider_api_key") {
                Ok(s) => Some(s),
                Err(e) => return map_config_err(e),
            },
            None => None,
        };
        let expected_hash = hash_check_input(
            "provider_configured",
            raw_json,
            secret_bytes.as_deref().map(|s| s.as_bytes()),
        );
        if draft.provider_checked_hash.as_deref() != Some(expected_hash.as_str()) {
            return setup_err(
                StatusCode::UNPROCESSABLE_ENTITY,
                "required_resources_unverified",
                "Shared provider check does not match the current draft; re-run provider test",
            );
        }
        Some((
            parsed.provider_id,
            raw_json.to_owned(),
            draft.provider_secret_ref.clone(),
        ))
    } else {
        None
    };

    // Recompute storage check hash against current draft JSON + decrypted secret.
    if inst.phase == "configuring" {
        let storage_secret = match draft.storage_secret_ref.as_deref() {
            Some(sref) => match runtime.open_secret_string(sref, "postgres_url") {
                Ok(s) => Some(s),
                Err(e) => return map_config_err(e),
            },
            None => None,
        };
        let expected_storage_hash = hash_check_input(
            "storage",
            &draft.storage_target_json,
            storage_secret.as_deref().map(|s| s.as_bytes()),
        );
        if draft.storage_checked_hash.as_deref() != Some(expected_storage_hash.as_str()) {
            return setup_err(
                StatusCode::UNPROCESSABLE_ENTITY,
                "required_resources_unverified",
                "Storage check does not match the current draft; re-run storage test",
            );
        }
    }

    // 1. Durable transition to `applying` BEFORE any external bind I/O.
    let (op_id, binding_id) = match runtime.store.begin_setup_apply(
        req.operation_id,
        binding_id,
        &draft.storage_backend,
        &draft.storage_target_json,
        draft.storage_secret_ref.as_deref(),
        &namespace,
        staged_provider
            .as_ref()
            .map(|(id, cfg, sref)| (id.as_str(), cfg.as_str(), sref.as_deref())),
        now_ms(),
    ) {
        Ok(pair) => pair,
        Err(e) => return map_config_err(e),
    };

    #[cfg(test)]
    if runtime
        .hit_crash_point(crate::instance::runtime::CrashPoint::BeforeExternalBind)
        .is_err()
    {
        return setup_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "injected_crash",
            "Injected crash before external target bind",
        );
    }

    // 2. Observe target first so an interrupted bind is reconciled, never blindly replayed.
    let receipt = TargetReceipt {
        installation_id: runtime.store.installation_id(),
        binding_id,
        operation_id: op_id,
    };
    let observed =
        crate::storage::binding::observe_target_binding(&target, &receipt, &namespace).await;
    let already_bound = match observed.classification {
        ProbeClassification::Matching => true,
        ProbeClassification::Foreign => {
            let msg = observed.reason.unwrap_or_else(|| {
                "Target business store carries a conflicting binding receipt".into()
            });
            let _ = runtime.store.record_setup_apply_failure(
                op_id,
                &json!({"code": "foreign_binding", "message": msg}).to_string(),
                now_ms(),
            );
            return setup_err(StatusCode::CONFLICT, "foreign_binding", msg);
        }
        ProbeClassification::Empty => false,
        ProbeClassification::Inaccessible | ProbeClassification::Incompatible => {
            if let Some(reason) = observed.reason.as_deref() {
                tracing::warn!(reason = %reason, "target business store observation failed");
            }
            let msg = "Target business store could not be observed";
            let _ = runtime.store.record_setup_apply_failure(
                op_id,
                &json!({"code": "target_observe_failed", "message": msg}).to_string(),
                now_ms(),
            );
            return setup_err(StatusCode::BAD_GATEWAY, "target_observe_failed", msg);
        }
    };

    if !already_bound {
        // Recheck required resources on resume after BeforeExternalBind too.
        if inst.phase == "applying" {
            let readiness = runtime.readiness_report();
            let blockers = evaluate_apply_blockers(&draft, &readiness);
            if !blockers.is_empty() {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({
                        "error": {
                            "code": "required_resources_unverified",
                            "message": blockers.join("; "),
                            "retryable": false,
                        },
                        "blocking_reasons": blockers,
                        "warnings": readiness.warnings,
                        "resources": readiness.resources,
                    })),
                )
                    .into_response();
            }
        }
        // Pin `.host-namespace` before creating `storage.sqlite` or `storage/` so
        // `deployment::publish_namespace` never misclassifies the fresh bind as legacy storage.
        if let Err(err) = runtime.store.pin_namespace() {
            let msg = "Failed to pin host storage namespace";
            tracing::warn!(error = %err, "host namespace pin failed");
            let _ = runtime.store.record_setup_apply_failure(
                op_id,
                &json!({"code": "host_namespace_pin_failed", "message": msg}).to_string(),
                now_ms(),
            );
            return map_config_err(err);
        }
        if let Err(err) = crate::storage::binding::bind_target(
            &target,
            &receipt,
            &namespace,
            microcrab_protocol::application::MAX_FRAME_BYTES,
        )
        .await
        {
            tracing::warn!(error = %err, "target business store bind failed");
            let msg = "Target business store bind failed";
            let _ = runtime.store.record_setup_apply_failure(
                op_id,
                &json!({"code": "target_bind_failed", "message": msg}).to_string(),
                now_ms(),
            );
            return setup_err(StatusCode::BAD_GATEWAY, "target_bind_failed", msg);
        }
        // Verify durable target receipt after bind before committing local ready state.
        let after =
            crate::storage::binding::observe_target_binding(&target, &receipt, &namespace).await;
        if after.classification != ProbeClassification::Matching {
            if let Some(reason) = after.reason.as_deref() {
                tracing::warn!(reason = %reason, "post-bind target receipt verification failed");
            }
            let msg = "Target binding receipt could not be verified after bind";
            let _ = runtime.store.record_setup_apply_failure(
                op_id,
                &json!({"code": "binding_receipt_unverified", "message": msg}).to_string(),
                now_ms(),
            );
            return setup_err(StatusCode::BAD_GATEWAY, "binding_receipt_unverified", msg);
        }
    }

    #[cfg(test)]
    if runtime
        .hit_crash_point(crate::instance::runtime::CrashPoint::AfterExternalBindBeforeReady)
        .is_err()
    {
        return setup_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "injected_crash",
            "Injected crash after external target bind",
        );
    }

    // 3. Commit active binding, staged provider, completed receipt, and `ready` in one TX.
    let result_json = json!({
        "phase": "ready",
        "backend": draft.storage_backend,
        "provider_mode": draft.provider_mode,
        "binding_id": binding_id,
    })
    .to_string();
    if let Err(e) = runtime
        .store
        .complete_setup_apply(op_id, binding_id, &result_json, now_ms())
    {
        return map_config_err(e);
    }

    // 4. Activate live business Manager + router in-process while keeping `.server.lock` held.
    let Some(live_auth) = runtime.auth() else {
        return setup_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "auth_unavailable",
            "Authentication authority unavailable after activation",
        );
    };
    match runtime.assemble_ready_application(live_auth).await {
        Ok((application, business_router)) => {
            let mut live = runtime.live.write().unwrap_or_else(|e| e.into_inner());
            live.application = Some(application);
            live.business_router = Some(business_router);
            live.business_state = crate::instance::runtime::BusinessAvailability::Ready;
        }
        Err(e) => {
            tracing::warn!(error = %e, "failed to assemble ready application");
            runtime
                .live
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .business_state = crate::instance::runtime::BusinessAvailability::Degraded {
                code: "business_storage_unavailable".into(),
                message:
                    "Failed to activate business runtime; retry apply with the same operation_id"
                        .into(),
                retryable: true,
                since_ms: now_ms(),
            };
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "activation_failed",
                "Failed to activate business runtime; retry apply with the same operation_id",
            );
        }
    }

    Json(json!({
        "phase": "ready",
        "status": "completed",
        "operation_id": op_id,
        "binding_id": binding_id,
        "backend": draft.storage_backend,
        "provider_mode": draft.provider_mode,
    }))
    .into_response()
}

async fn get_operation(
    State(runtime): State<Arc<ManagedRuntime>>,
    headers: HeaderMap,
    Path(op_id): Path<Uuid>,
) -> Response {
    if let Err(r) = require_admin(&runtime, &headers).await {
        return r;
    }
    match runtime.store.load_setup_operation(op_id) {
        Ok(Some(op)) => {
            let result: Value = op
                .result_json
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or(Value::Null);
            Json(json!({
                "operation_id": op.operation_id,
                "kind": op.kind,
                "status": op.status,
                "binding_id": op.binding_id,
                "result": result,
                "created_at_ms": op.created_at_ms,
                "updated_at_ms": op.updated_at_ms,
            }))
            .into_response()
        }
        Ok(None) => setup_err(
            StatusCode::NOT_FOUND,
            "not_found",
            "Setup operation not found",
        ),
        Err(e) => map_config_err(e),
    }
}
