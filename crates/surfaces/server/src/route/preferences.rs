//! Cookie-authenticated account preference management. Relay keys confer no write authority.
use super::{
    endpoint::parse_query,
    error::Error,
    guard::{self, EmptyQuery, check_completion_auth},
    provenance::{self, auth_error},
};
use crate::{
    Application,
    manager::preferences::{PreferencesError, PreferencesSnapshot, PreferencesUpdate},
};
use axum::{
    Json,
    extract::{Path, Request, State, rejection::PathRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use microcrab_storage::ModelSelection;
use serde::Serialize;
use std::sync::Arc;

const MAX_JSON_BYTES: usize = 8192;

#[derive(Serialize)]
struct AccountPreferences {
    #[serde(flatten)]
    preferences: PreferencesSnapshot,
    relay_models: Vec<ModelSelection>,
}

pub(super) async fn read(
    State(state): State<Arc<Application>>,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Response {
    handle(&state, path, request, false)
        .await
        .unwrap_or_else(|error| error)
}

pub(super) async fn update(
    State(state): State<Arc<Application>>,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Response {
    handle(&state, path, request, true)
        .await
        .unwrap_or_else(|error| error)
}

async fn handle(
    state: &Application,
    path: Result<Path<String>, PathRejection>,
    request: Request,
    mutation: bool,
) -> Result<Response, Response> {
    let Path(owner) =
        path.map_err(|_| Error::path("Path user_id must be valid UTF-8").into_response())?;
    let principal = guard::authorize_user_owner(
        state,
        request.headers(),
        request.extensions().get::<provenance::CachedAuth>(),
        &owner,
        mutation,
        Some("Account preferences require browser cookie authentication only"),
    )?;
    parse_query::<EmptyQuery>(request.uri()).map_err(IntoResponse::into_response)?;
    let manager = &state.manager;
    let result = if mutation {
        guard::ensure_json_content_type(
            request.headers(),
            "Expected exactly one application/json Content-Type",
        )?;
        let bytes = guard::read_bounded_body(
            request,
            MAX_JSON_BYTES,
            "Preferences request body could not be read",
            "payload_too_large",
            "Preferences request exceeds the JSON body limit",
        )
        .await?;
        let input =
            PreferencesUpdate::parse(&bytes).map_err(|error| Error::json(error).into_response())?;
        state.auth.check_active(&principal).map_err(auth_error)?;
        manager.update_preferences(&owner, input).await
    } else {
        manager.preferences(&owner).await
    };
    let preferences = result.map_err(|error| preference_error(error).into_response())?;
    let relay_models = manager
        .preference_relay_models(&owner)
        .await
        .map_err(|error| preference_error(error).into_response())?;
    check_completion_auth(&state.auth, &principal, mutation)?;
    Ok(Json(AccountPreferences {
        preferences,
        relay_models,
    })
    .into_response())
}

fn preference_error(error: PreferencesError) -> Error {
    match error {
        PreferencesError::Invalid(reason) => Error::parameters("json", reason),
        PreferencesError::Conflict => Error::new(
            StatusCode::CONFLICT,
            "revision_conflict",
            "Account preferences changed; read the latest revision before saving",
        ),
        PreferencesError::Mutation(source) => {
            tracing::warn!(reason = %source.diagnostic_reason(), "Account preference mutation could not be acknowledged");
            Error::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "outcome_unknown",
                "Account preferences could not be acknowledged; reload to reconcile before saving again",
            )
        }
        PreferencesError::Read(source) => {
            tracing::warn!(reason = %source.diagnostic_reason(), "Account preference read failed");
            Error::internal("Account preferences storage is unavailable")
        }
        PreferencesError::Schema(source) => {
            tracing::warn!(category = ?source.classify(), "Account preference schema could not be decoded");
            Error::internal("Stored account preferences cannot be decoded")
        }
    }
}
