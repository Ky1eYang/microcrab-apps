//! Authenticated user-scoped workspace Agent WASM listing, dedup upload, toggle, delete, and probe routes.
use super::{
    endpoint::parse_query,
    error::Error,
    guard::{self, EmptyQuery, check_completion_auth},
    provenance,
};
use crate::Application;
use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use futures_util::StreamExt;
use microcrab_session::runtime::wasm::WasmLimits;
use serde::Deserialize;
use std::sync::Arc;

pub(super) fn router() -> Router<Arc<Application>> {
    Router::new()
        .route(
            "/api/v1/users/{user_id}/agents",
            get(list_agents).post(upload_agent),
        )
        .route(
            "/api/v1/users/{user_id}/agents/probe",
            post(probe_all_agents),
        )
        .route(
            "/api/v1/users/{user_id}/agents/{digest}",
            patch(set_enabled).delete(delete_agent),
        )
        .route(
            "/api/v1/users/{user_id}/agents/{digest}/probe",
            post(probe_one_agent),
        )
}

#[expect(
    clippy::result_large_err,
    reason = "Routes propagate Axum responses directly without extra heap boxing"
)]
fn authorize_user(
    state: &Application,
    request: &Request,
    path_user_id: &str,
    check_origin: bool,
) -> Result<crate::auth::Principal, Response> {
    guard::authorize_user_owner(
        state,
        request.headers(),
        request.extensions().get::<provenance::CachedAuth>(),
        path_user_id,
        check_origin,
        None,
    )
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeQuery {
    #[serde(default)]
    project_id: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct UploadQuery {
    #[serde(default)]
    filename: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchEnabledBody {
    enabled: bool,
}

async fn list_agents(
    State(state): State<Arc<Application>>,
    path: Result<Path<String>, axum::extract::rejection::PathRejection>,
    request: Request,
) -> Result<Response, Response> {
    let Path(user_id) = path
        .map_err(|_| Error::path("user_id path parameter must be valid UTF-8").into_response())?;
    let principal = authorize_user(&state, &request, &user_id, false)?;
    let Query(query) = Query::<ScopeQuery>::try_from_uri(request.uri())
        .map_err(|e| Error::query(e).into_response())?;
    let value = state
        .manager
        .user_agents_list(&principal, query.project_id.as_deref())
        .await
        .map_err(|e| Error::from(e).into_response())?;
    check_completion_auth(&state.auth, &principal, false)?;
    Ok(Json(value).into_response())
}

async fn upload_agent(
    State(state): State<Arc<Application>>,
    path: Result<Path<String>, axum::extract::rejection::PathRejection>,
    request: Request,
) -> Result<Response, Response> {
    let Path(user_id) = path
        .map_err(|_| Error::path("user_id path parameter must be valid UTF-8").into_response())?;
    let principal = authorize_user(&state, &request, &user_id, true)?;
    let _permit = state
        .manager
        .library_permit()
        .map_err(|e| Error::from(e).into_response())?;
    let mut types = request.headers().get_all(header::CONTENT_TYPE).iter();
    let content_type = types
        .next()
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .ok_or_else(|| {
            Error::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
                "Agent WASM upload requires Content-Type: application/wasm or application/octet-stream",
            )
            .into_response()
        })?;
    if types.next().is_some() {
        return Err(Error::invalid("Exactly one Content-Type header is required").into_response());
    }
    let mime_base = content_type
        .split(';')
        .next()
        .unwrap_or(&content_type)
        .trim()
        .to_ascii_lowercase();
    if mime_base != "application/wasm" && mime_base != "application/octet-stream" {
        return Err(Error::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
            "Expected application/wasm or application/octet-stream",
        )
        .into_response());
    }
    let Query(query) = Query::<UploadQuery>::try_from_uri(request.uri())
        .map_err(|e| Error::query(e).into_response())?;

    let max_bytes = WasmLimits::default().max_component_bytes;
    if request
        .headers()
        .get(header::CONTENT_LENGTH)
        .is_some_and(|v| {
            v.to_str()
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .is_some_and(|len| len > max_bytes as u64)
        })
    {
        return Err(Error::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request_too_large",
            "Agent WASM upload exceeds 16 MiB component budget",
        )
        .into_response());
    }
    let mut stream = request.into_body().into_data_stream();
    let mut data = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| {
            Error::invalid("Agent WASM upload body could not be read").into_response()
        })?;
        if chunk.len() > max_bytes.saturating_sub(data.len()) {
            return Err(Error::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request_too_large",
                "Agent WASM upload exceeds 16 MiB component budget",
            )
            .into_response());
        }
        data.extend_from_slice(&chunk);
    }
    state
        .auth
        .check_active(&principal)
        .map_err(provenance::auth_error)?;
    let value = state
        .manager
        .user_agents_upload(
            &principal,
            query.filename.as_deref(),
            data,
            query.project_id.as_deref(),
        )
        .await
        .map_err(|e| Error::from(e).into_response())?;
    check_completion_auth(&state.auth, &principal, true)?;
    Ok(Json(value).into_response())
}

async fn set_enabled(
    State(state): State<Arc<Application>>,
    path: Result<Path<(String, String)>, axum::extract::rejection::PathRejection>,
    request: Request,
) -> Result<Response, Response> {
    let Path((user_id, digest)) = path.map_err(|_| {
        Error::path("user_id and digest path parameters must be valid UTF-8").into_response()
    })?;
    let principal = authorize_user(&state, &request, &user_id, true)?;
    parse_query::<EmptyQuery>(request.uri()).map_err(IntoResponse::into_response)?;
    guard::ensure_json_content_type(request.headers(), "Expected application/json")?;
    let max_frame = state.manager.config.max_frame_bytes;
    let body: PatchEnabledBody = super::body_frames::read_json(request.into_body(), max_frame)
        .await
        .map_err(|error| super::http::body_error(error).into_response())?;
    let value = state
        .manager
        .user_agents_set_enabled(&principal, &digest, body.enabled)
        .await
        .map_err(|e| Error::from(e).into_response())?;
    check_completion_auth(&state.auth, &principal, true)?;
    Ok(Json(value).into_response())
}

async fn delete_agent(
    State(state): State<Arc<Application>>,
    path: Result<Path<(String, String)>, axum::extract::rejection::PathRejection>,
    request: Request,
) -> Result<Response, Response> {
    let Path((user_id, digest)) = path.map_err(|_| {
        Error::path("user_id and digest path parameters must be valid UTF-8").into_response()
    })?;
    let principal = authorize_user(&state, &request, &user_id, true)?;
    parse_query::<EmptyQuery>(request.uri()).map_err(IntoResponse::into_response)?;
    let value = state
        .manager
        .user_agents_delete(&principal, &digest)
        .await
        .map_err(|e| Error::from(e).into_response())?;
    check_completion_auth(&state.auth, &principal, true)?;
    Ok(Json(value).into_response())
}

async fn probe_all_agents(
    State(state): State<Arc<Application>>,
    path: Result<Path<String>, axum::extract::rejection::PathRejection>,
    request: Request,
) -> Result<Response, Response> {
    let Path(user_id) = path
        .map_err(|_| Error::path("user_id path parameter must be valid UTF-8").into_response())?;
    let principal = authorize_user(&state, &request, &user_id, true)?;
    let Query(query) = Query::<ScopeQuery>::try_from_uri(request.uri())
        .map_err(|e| Error::query(e).into_response())?;
    let value = state
        .manager
        .user_agents_probe(&principal, None, query.project_id.as_deref())
        .await
        .map_err(|e| Error::from(e).into_response())?;
    check_completion_auth(&state.auth, &principal, true)?;
    Ok(Json(value).into_response())
}

async fn probe_one_agent(
    State(state): State<Arc<Application>>,
    path: Result<Path<(String, String)>, axum::extract::rejection::PathRejection>,
    request: Request,
) -> Result<Response, Response> {
    let Path((user_id, digest)) = path.map_err(|_| {
        Error::path("user_id and digest path parameters must be valid UTF-8").into_response()
    })?;
    let principal = authorize_user(&state, &request, &user_id, true)?;
    let Query(query) = Query::<ScopeQuery>::try_from_uri(request.uri())
        .map_err(|e| Error::query(e).into_response())?;
    let value = state
        .manager
        .user_agents_probe(&principal, Some(&digest), query.project_id.as_deref())
        .await
        .map_err(|e| Error::from(e).into_response())?;
    check_completion_auth(&state.auth, &principal, true)?;
    Ok(Json(value).into_response())
}
