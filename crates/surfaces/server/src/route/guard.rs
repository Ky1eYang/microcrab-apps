//! Shared HTTP authentication, owner authorization, body parsing, and completion guards.
use super::{endpoint::parse_query, error::Error, provenance};
use crate::{Application, auth::Principal};
use axum::{
    extract::Request,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt as _;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EmptyQuery {}

/// Authenticate the caller using cached middleware results when available and
/// enforce that the principal remains active.
#[expect(
    clippy::result_large_err,
    reason = "Routes propagate Axum responses directly without extra heap boxing"
)]
pub(super) fn authenticate_active(
    state: &Application,
    headers: &HeaderMap,
    cached: Option<&provenance::CachedAuth>,
) -> Result<Principal, Response> {
    let principal = match cached {
        Some(cached) => cached.0.clone(),
        None => state.auth.authenticate(headers),
    }
    .map_err(provenance::auth_error)?;
    state
        .auth
        .check_active(&principal)
        .map_err(provenance::auth_error)?;
    Ok(principal)
}

#[expect(
    clippy::result_large_err,
    reason = "Routes propagate Axum responses directly without extra heap boxing"
)]
pub(super) fn authenticate_active_request(
    state: &Application,
    request: &Request,
) -> Result<Principal, Response> {
    authenticate_active(
        state,
        request.headers(),
        request.extensions().get::<provenance::CachedAuth>(),
    )
}

/// Authenticate a user-scoped endpoint and assert `principal.owner == path_user_id`.
#[expect(
    clippy::result_large_err,
    reason = "Routes propagate Axum responses directly without extra heap boxing"
)]
pub(super) fn authorize_user_owner(
    state: &Application,
    headers: &HeaderMap,
    cached: Option<&provenance::CachedAuth>,
    path_user_id: &str,
    check_origin: bool,
    reject_auth_header: Option<&'static str>,
) -> Result<Principal, Response> {
    if let Some(message) = reject_auth_header
        && headers.contains_key(header::AUTHORIZATION)
    {
        return Err(
            Error::new(StatusCode::UNAUTHORIZED, "unauthenticated", message).into_response(),
        );
    }
    let principal = authenticate_active(state, headers, cached)?;
    if principal.owner != path_user_id {
        return Err(Error::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Path user_id does not match authenticated user",
        )
        .into_response());
    }
    if check_origin {
        state
            .auth
            .check_origin(headers)
            .map_err(provenance::auth_error)?;
    }
    Ok(principal)
}

#[expect(
    clippy::result_large_err,
    reason = "Routes propagate Axum responses directly without extra heap boxing"
)]
pub(super) fn ensure_json_content_type(
    headers: &HeaderMap,
    message: &'static str,
) -> Result<(), Response> {
    let mut types = headers.get_all(header::CONTENT_TYPE).iter();
    let is_json = types
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"));
    if !is_json || types.next().is_some() {
        return Err(Error::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
            message,
        )
        .into_response());
    }
    Ok(())
}

pub(super) async fn read_bounded_body(
    request: Request,
    max_bytes: usize,
    read_error: &'static str,
    too_large_code: &'static str,
    too_large_message: &'static str,
) -> Result<Vec<u8>, Response> {
    let mut body = request.into_body().into_data_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|_| Error::invalid(read_error).into_response())?;
        if chunk.len() > max_bytes.saturating_sub(bytes.len()) {
            return Err(Error::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                too_large_code,
                too_large_message,
            )
            .into_response());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(super) async fn parse_json_body<T: DeserializeOwned>(
    request: Request,
    max_bytes: usize,
    read_error: &'static str,
    too_large_code: &'static str,
    too_large_message: &'static str,
) -> Result<T, Response> {
    parse_query::<EmptyQuery>(request.uri()).map_err(IntoResponse::into_response)?;
    ensure_json_content_type(
        request.headers(),
        "Expected exactly one application/json Content-Type",
    )?;
    let bytes = read_bounded_body(
        request,
        max_bytes,
        read_error,
        too_large_code,
        too_large_message,
    )
    .await?;
    serde_json::from_slice(&bytes).map_err(|error| Error::json(error).into_response())
}

/// Authentication loss after Manager accepted a mutation cannot prove that its
/// effects were rejected. Withhold the result while requiring reconciliation.
#[expect(
    clippy::result_large_err,
    reason = "Routes propagate Axum responses directly without extra heap boxing"
)]
pub(super) fn check_completion_auth(
    auth: &crate::auth::Auth,
    principal: &Principal,
    mutation: bool,
) -> Result<(), Response> {
    auth.check_active(principal).map_err(|error| {
        if mutation {
            Error::new(
                StatusCode::UNAUTHORIZED,
                "outcome_unknown",
                "Authentication changed after operation admission; sign in and reconcile before retrying",
            )
            .into_response()
        } else {
            provenance::auth_error(error)
        }
    })
}
