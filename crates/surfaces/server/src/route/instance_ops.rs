//! Admin-only instance overview and global limits management (`/api/v1/instance/{overview,limits}`).
//! Strictly excludes user directories, per-user breakdowns, named sessions, login feeds,
//! per-account quotas, and personal log exports.
use super::instance::actor_ref;
use super::setup::{
    check_rate_limit, check_same_origin, map_config_err, parse_setup_json, require_admin, setup_err,
};
use crate::{
    config::settings::{OWNER_LIMIT_FIELDS, default_limits, hard_limits, projected_limits},
    instance::{
        resources::inspect_readiness,
        runtime::{BusinessAvailability, ManagedRuntime, now_ms},
        store::{SCHEMA_VERSION, receipt_payload_hash},
    },
    manager::dashboard::{Range, Window},
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Query, State, rejection::QueryRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;

pub(super) fn routes() -> Router<Arc<ManagedRuntime>> {
    Router::new()
        .route("/api/v1/instance/overview", get(get_overview))
        .route(
            "/api/v1/instance/limits",
            get(get_limits).post(update_limits),
        )
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct OverviewQuery {
    #[serde(default)]
    range: Range,
    #[serde(default)]
    bucket_starts_ms: Option<String>,
    #[serde(default)]
    today_start_ms: Option<u64>,
}

async fn get_overview(
    State(runtime): State<Arc<ManagedRuntime>>,
    headers: HeaderMap,
    query: Result<Query<OverviewQuery>, QueryRejection>,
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
                "Overview accepts only range, bucket_starts_ms, and today_start_ms",
            );
        }
    };
    let window = match Window::new(
        query.range,
        now_ms().max(0) as u64,
        query.bucket_starts_ms.as_deref(),
        query.today_start_ms,
    ) {
        Ok(w) => w,
        Err(msg) => return setup_err(StatusCode::BAD_REQUEST, "invalid_query", msg),
    };

    let (availability, application, restart_required) = {
        let live = runtime.live.read().unwrap_or_else(|e| e.into_inner());
        (
            live.business_state.clone(),
            live.application.clone(),
            live.restart_required,
        )
    };
    let business_state = match &availability {
        BusinessAvailability::NotReady => "not_ready",
        BusinessAvailability::Ready => "ready",
        BusinessAvailability::Degraded { .. } => "degraded",
    };

    let binding = runtime.store.active_storage_binding().ok().flatten();
    let providers = match runtime.store.list_shared_providers() {
        Ok(v) => v,
        Err(e) => return map_config_err(e),
    };
    let agents = match runtime.store.list_shared_agents() {
        Ok(v) => v,
        Err(e) => return map_config_err(e),
    };
    let readiness = inspect_readiness(
        runtime.store.frontend_dir(),
        &runtime.launch.agent_sources,
        &runtime.launch.profile,
    );

    let unavailable_sessions = json!({
        "available": false,
        "total": null,
        "active": null,
        "archived": null,
    });
    let unavailable_usage = json!({
        "available": false,
        "range": query.range,
        "window": null,
        "coverage": null,
        "kpi": null,
        "series": null,
    });

    let (sessions_json, usage_json) = if matches!(availability, BusinessAvailability::Ready)
        && let Some(app) = application
    {
        match app.manager.instance_dashboard_overview(&window).await {
            Ok(mut agg) => (agg["sessions"].take(), agg["usage"].take()),
            Err(error) => {
                tracing::warn!(error = %error, "Instance aggregate overview unavailable");
                (unavailable_sessions, unavailable_usage)
            }
        }
    } else {
        (unavailable_sessions, unavailable_usage)
    };

    let providers_active = providers.iter().filter(|p| p.status == "active").count();
    let has_default_provider = providers
        .iter()
        .any(|p| p.status == "active" && p.is_default);
    let agents_active = agents.iter().filter(|a| a.status == "active").count();
    let has_default_agent = agents.iter().any(|a| a.status == "active" && a.is_default);

    let web_entry_ready = readiness.resources.iter().any(|r| {
        r.kind == "web_entry" && r.status == crate::instance::resources::ResourceStatus::Verified
    });
    let sandbox_ready = readiness
        .resources
        .iter()
        .filter(|r| r.kind == "sandbox_tier")
        .all(|r| r.status == crate::instance::resources::ResourceStatus::Verified)
        && readiness.resources.iter().any(|r| r.kind == "sandbox_tier");
    let plugins_ready = readiness
        .resources
        .iter()
        .filter(|r| r.kind == "plugin")
        .all(|r| r.status == crate::instance::resources::ResourceStatus::Verified);

    Json(json!({
        "versions": {
            "server_version": env!("CARGO_PKG_VERSION"),
            "instance_schema_version": SCHEMA_VERSION,
        },
        "business_availability": business_state,
        "restart_required": restart_required,
        "storage": {
            "backend": binding.as_ref().map(|b| b.backend_kind.as_str()),
            "bound": binding.is_some(),
        },
        "resources": {
            "providers_total": providers.len(),
            "providers_active": providers_active,
            "has_default_provider": has_default_provider,
            "agents_total": agents.len(),
            "agents_active": agents_active,
            "has_default_agent": has_default_agent,
            "web_entry_ready": web_entry_ready,
            "sandbox_ready": sandbox_ready,
            "plugins_ready": plugins_ready,
        },
        "sessions": sessions_json,
        "usage": usage_json,
    }))
    .into_response()
}

async fn get_limits(State(runtime): State<Arc<ManagedRuntime>>, headers: HeaderMap) -> Response {
    if let Err(r) = require_admin(&runtime, &headers).await {
        return r;
    }
    let rec = match runtime.store.load_instance_limits() {
        Ok(r) => r,
        Err(e) => return map_config_err(e),
    };
    let effective = match ManagedRuntime::decode_effective_limits(rec.as_ref()) {
        Ok(l) => l,
        Err(e) => return map_config_err(e),
    };
    let Ok(limits_json) = projected_limits(&effective) else {
        return setup_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "encode_failed",
            "Failed to encode limits",
        );
    };
    let Ok(defaults_json) = projected_limits(&default_limits()) else {
        return setup_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "encode_failed",
            "Failed to encode defaults",
        );
    };
    let Ok(hard_json) = projected_limits(&hard_limits()) else {
        return setup_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "encode_failed",
            "Failed to encode hard limits",
        );
    };
    Json(json!({
        "revision": rec.as_ref().map(|r| r.revision).unwrap_or(0),
        "updated_at_ms": rec.as_ref().map(|r| r.updated_at_ms),
        "applies_to": "new_sessions_and_turns",
        "limits": limits_json,
        "defaults": defaults_json,
        "hard_limits": hard_json,
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateLimitsRequest {
    operation_id: Uuid,
    expected_revision: i64,
    limits: BTreeMap<String, u64>,
}

fn normalize_limit_ceilings(
    input: &BTreeMap<String, u64>,
) -> Result<BTreeMap<String, u64>, String> {
    let hard = crate::config::settings::encoded_limits(&hard_limits())
        .map_err(|_| "cannot encode hard limits".to_owned())?;
    let mut normalized = BTreeMap::new();
    for &key in OWNER_LIMIT_FIELDS {
        let max = hard[key]
            .as_u64()
            .ok_or_else(|| format!("missing hard ceiling for {key}"))?;
        let val = input.get(key).copied().unwrap_or(max);
        let allows_zero = matches!(
            key,
            "max_retained_processes" | "max_consecutive_agent_wakes"
        );
        let capped_max = if key == "sleep_max_ms" {
            max.min(3_600_000)
        } else {
            max
        };
        if (val == 0 && !allows_zero) || val > capped_max {
            return Err(format!(
                "limits.{key} must be {}..={capped_max}",
                if allows_zero { 0 } else { 1 }
            ));
        }
        normalized.insert(key.to_owned(), val);
    }
    for key in input.keys() {
        if !OWNER_LIMIT_FIELDS.contains(&key.as_str()) {
            return Err(format!("unsupported limit field: {key}"));
        }
    }
    Ok(normalized)
}

async fn update_limits(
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
    let req: UpdateLimitsRequest = match parse_setup_json(&headers, body).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if req.operation_id.is_nil() || req.expected_revision < 0 {
        return setup_err(
            StatusCode::BAD_REQUEST,
            "invalid_setup_input",
            "operation_id must be non-nil and expected_revision >= 0",
        );
    }
    let normalized = match normalize_limit_ceilings(&req.limits) {
        Ok(v) => v,
        Err(msg) => return setup_err(StatusCode::BAD_REQUEST, "invalid_limits", msg),
    };
    let limits_json = match serde_json::to_string(&normalized) {
        Ok(s) => s,
        Err(_) => {
            return setup_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "encode_failed",
                "Failed to serialize limits",
            );
        }
    };

    let _gate = runtime.setup_gate.lock().await;
    let admin = match require_admin(&runtime, &headers).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let Ok(acting_grant_id) = Uuid::parse_str(&admin.jti) else {
        return setup_err(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
            "Invalid administrator session grant",
        );
    };
    let rev_str = req.expected_revision.to_string();
    let payload_hash = receipt_payload_hash("limits.update", &[&rev_str, &limits_json]);
    let store = runtime.store.clone();
    let op_id = req.operation_id;
    let expected_rev = req.expected_revision;
    let json_for_tx = limits_json.clone();
    let acting_owner = admin.owner.clone();
    let acting_subject = admin.subject.clone();
    let actor = actor_ref(&admin.owner);
    let ts = now_ms();
    let saved = match tokio::task::spawn_blocking(move || {
        store.update_instance_limits(
            op_id,
            expected_rev,
            &json_for_tx,
            acting_grant_id,
            &acting_owner,
            &acting_subject,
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
                "Instance limits worker failed",
            );
        }
    };
    let restart_required = runtime.refresh_live_limit_ceilings().is_err();
    if restart_required {
        runtime
            .live
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .restart_required = true;
    }
    let effective = match ManagedRuntime::decode_effective_limits(Some(&saved)) {
        Ok(l) => l,
        Err(e) => return map_config_err(e),
    };
    let limits_out: Value = projected_limits(&effective).unwrap_or_else(|_| json!({}));
    Json(json!({
        "ok": true,
        "operation_id": req.operation_id,
        "revision": saved.revision,
        "updated_at_ms": saved.updated_at_ms,
        "applies_to": "new_sessions_and_turns",
        "limits": limits_out,
        "restart_required": restart_required,
    }))
    .into_response()
}
