//! Authenticated Teamwork configuration and dialogue management HTTP routes.
use super::{
    body_frames,
    endpoint::parse_query,
    error::Error,
    guard::{self, EmptyQuery, check_completion_auth},
};
use crate::Application;
use crate::manager::teamwork::{broker, crud};
use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use serde::Deserialize;
use std::sync::Arc;

pub(super) fn router() -> Router<Arc<Application>> {
    Router::new()
        .route("/api/v1/teamworks", get(list).post(create))
        .route(
            "/api/v1/teamworks/{teamwork_id}",
            get(get_one).patch(update).delete(remove),
        )
        .route(
            "/api/v1/teamworks/{teamwork_id}/members",
            put(replace_members),
        )
        .route(
            "/api/v1/teamworks/{teamwork_id}/dialogues/{dialogue_id}/close",
            post(close_dialogue),
        )
}

async fn read_json<T: serde::de::DeserializeOwned + Send + 'static>(
    state: &Application,
    request: Request,
) -> Result<T, Response> {
    state
        .auth
        .check_origin(request.headers())
        .map_err(super::provenance::auth_error)?;
    guard::ensure_json_content_type(request.headers(), "Expected application/json")?;
    let max_frame_bytes = state.manager.config.max_frame_bytes;
    body_frames::read_json(request.into_body(), max_frame_bytes)
        .await
        .map_err(|error| super::http::body_error(error).into_response())
}

async fn list(
    State(state): State<Arc<Application>>,
    request: Request,
) -> Result<Response, Response> {
    let principal = guard::authenticate_active_request(&state, &request)?;
    parse_query::<EmptyQuery>(request.uri()).map_err(IntoResponse::into_response)?;
    let value = crud::list_teamworks(&state.manager, &principal.owner)
        .await
        .map_err(|e| Error::from(e).into_response())?;
    check_completion_auth(&state.auth, &principal, false)?;
    Ok(Json(value).into_response())
}

async fn create(
    State(state): State<Arc<Application>>,
    request: Request,
) -> Result<Response, Response> {
    let principal = guard::authenticate_active_request(&state, &request)?;
    parse_query::<EmptyQuery>(request.uri()).map_err(IntoResponse::into_response)?;
    let payload: crud::CreateTeamworkRequest = read_json(&state, request).await?;
    let view = crud::create_teamwork(&state.manager, &principal.owner, payload)
        .await
        .map_err(|e| Error::from(e).into_response())?;
    check_completion_auth(&state.auth, &principal, true)?;
    Ok((StatusCode::CREATED, Json(view)).into_response())
}

async fn get_one(
    State(state): State<Arc<Application>>,
    path: Result<Path<String>, axum::extract::rejection::PathRejection>,
    request: Request,
) -> Result<Response, Response> {
    let Path(teamwork_id) = path.map_err(|_| {
        Error::path("teamwork_id path parameter must be valid UTF-8").into_response()
    })?;
    let principal = guard::authenticate_active_request(&state, &request)?;
    parse_query::<EmptyQuery>(request.uri()).map_err(IntoResponse::into_response)?;
    let view = crud::get_teamwork(&state.manager, &principal.owner, &teamwork_id)
        .await
        .map_err(|e| Error::from(e).into_response())?;
    check_completion_auth(&state.auth, &principal, false)?;
    Ok(Json(view).into_response())
}

async fn update(
    State(state): State<Arc<Application>>,
    path: Result<Path<String>, axum::extract::rejection::PathRejection>,
    request: Request,
) -> Result<Response, Response> {
    let Path(teamwork_id) = path.map_err(|_| {
        Error::path("teamwork_id path parameter must be valid UTF-8").into_response()
    })?;
    let principal = guard::authenticate_active_request(&state, &request)?;
    parse_query::<EmptyQuery>(request.uri()).map_err(IntoResponse::into_response)?;
    let payload: crud::UpdateTeamworkRequest = read_json(&state, request).await?;
    let view = crud::update_teamwork(&state.manager, &principal.owner, &teamwork_id, payload)
        .await
        .map_err(|e| Error::from(e).into_response())?;
    check_completion_auth(&state.auth, &principal, true)?;
    Ok(Json(view).into_response())
}

async fn replace_members(
    State(state): State<Arc<Application>>,
    path: Result<Path<String>, axum::extract::rejection::PathRejection>,
    request: Request,
) -> Result<Response, Response> {
    let Path(teamwork_id) = path.map_err(|_| {
        Error::path("teamwork_id path parameter must be valid UTF-8").into_response()
    })?;
    let principal = guard::authenticate_active_request(&state, &request)?;
    parse_query::<EmptyQuery>(request.uri()).map_err(IntoResponse::into_response)?;
    let payload: crud::ReplaceMembersRequest = read_json(&state, request).await?;
    let view =
        crud::replace_teamwork_members(&state.manager, &principal.owner, &teamwork_id, payload)
            .await
            .map_err(|e| Error::from(e).into_response())?;
    check_completion_auth(&state.auth, &principal, true)?;
    Ok(Json(view).into_response())
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteQuery {
    #[serde(default)]
    delete_session: bool,
    #[serde(default)]
    operation_id: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct CloseDialogueBody {
    #[serde(default)]
    alias: Option<String>,
}

async fn close_dialogue(
    State(state): State<Arc<Application>>,
    path: Result<Path<(String, String)>, axum::extract::rejection::PathRejection>,
    request: Request,
) -> Result<Response, Response> {
    let Path((teamwork_id, dialogue_id)) = path.map_err(|_| {
        Error::path("teamwork_id and dialogue_id path parameters must be valid UTF-8")
            .into_response()
    })?;
    let principal = guard::authenticate_active_request(&state, &request)?;
    parse_query::<EmptyQuery>(request.uri()).map_err(IntoResponse::into_response)?;
    state
        .auth
        .check_origin(request.headers())
        .map_err(super::provenance::auth_error)?;
    let body: CloseDialogueBody = if request.headers().contains_key(header::CONTENT_TYPE) {
        read_json(&state, request).await?
    } else {
        CloseDialogueBody::default()
    };
    let value = broker::close_dialogue(
        &state.manager,
        &principal.owner,
        &teamwork_id,
        body.alias.as_deref(),
        &dialogue_id,
    )
    .await
    .map_err(|e| Error::from(e).into_response())?;
    check_completion_auth(&state.auth, &principal, true)?;
    Ok(Json(value).into_response())
}

async fn remove(
    State(state): State<Arc<Application>>,
    path: Result<Path<String>, axum::extract::rejection::PathRejection>,
    query: Result<Query<DeleteQuery>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Result<Response, Response> {
    let Path(teamwork_id) = path.map_err(|_| {
        Error::path("teamwork_id path parameter must be valid UTF-8").into_response()
    })?;
    let Query(query) = query.map_err(|e| Error::query(e).into_response())?;
    let principal = guard::authenticate_active_request(&state, &request)?;
    state
        .auth
        .check_origin(request.headers())
        .map_err(super::provenance::auth_error)?;
    let value = crud::delete_teamwork_with_op(
        &state.manager,
        &principal.owner,
        &teamwork_id,
        query.delete_session,
        query.operation_id.as_deref(),
    )
    .await
    .map_err(|e| Error::from(e).into_response())?;
    check_completion_auth(&state.auth, &principal, true)?;
    Ok(Json(value).into_response())
}
