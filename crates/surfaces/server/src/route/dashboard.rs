//! Owner-only dashboard read routes. Relay bearer keys are not browser principals.
use super::{error::Error, guard};
use crate::{
    Application,
    manager::dashboard::{Filter, Window},
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::sync::Arc;

fn prepare(query: Result<Query<Filter>, QueryRejection>) -> Result<(Filter, Window), Error> {
    let Query(filter) = query.map_err(Error::query)?;
    let window = filter
        .window()
        .map_err(|message| Error::parameters("query", message))?;
    Ok((filter, window))
}

fn storage_error(error: microcrab_session::Error) -> Error {
    if matches!(error, microcrab_session::Error::Busy) {
        return Error::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "busy",
            "Dashboard projection is busy; try again",
        );
    }
    // Private storage details and provider metadata are not sent to the browser.
    tracing::warn!("Dashboard read failed");
    Error::internal("Dashboard usage projection is unavailable")
}

async fn read(
    state: Arc<Application>,
    owner: String,
    cached: Option<Extension<super::provenance::CachedAuth>>,
    headers: HeaderMap,
    query: Result<Query<Filter>, QueryRejection>,
    endpoint: Endpoint,
) -> Response {
    let cached = cached.as_ref().map(|Extension(auth)| auth);
    match guard::authorize_user_owner(&state, &headers, cached, &owner, false, None) {
        Ok(_principal) => match prepare(query) {
            Ok((filter, window)) => endpoint.respond(&state, &owner, &filter, &window).await,
            Err(error) => error.into_response(),
        },
        Err(response) => response,
    }
}

enum Endpoint {
    Summary,
    Diagnostics,
    Logs,
    Export,
}
impl Endpoint {
    async fn respond(
        self,
        state: &Application,
        owner: &str,
        filter: &Filter,
        window: &Window,
    ) -> Response {
        let result = match self {
            Self::Summary => state.manager.dashboard_summary(owner, filter, window).await,
            Self::Diagnostics => {
                state
                    .manager
                    .dashboard_diagnostics(owner, filter, window)
                    .await
            }
            Self::Logs => state.manager.dashboard_logs(owner, filter, window).await,
            Self::Export => {
                return match state.manager.dashboard_csv(owner, filter, window).await {
                    Ok((csv, truncated)) => (
                        [
                            (header::CONTENT_TYPE.as_str(), "text/csv; charset=utf-8"),
                            (
                                header::CONTENT_DISPOSITION.as_str(),
                                "attachment; filename=\"microcrab-usage.csv\"",
                            ),
                            (
                                "x-microcrab-export-truncated",
                                if truncated { "true" } else { "false" },
                            ),
                        ],
                        csv,
                    )
                        .into_response(),
                    Err(error) => storage_error(error).into_response(),
                };
            }
        };
        match result {
            Ok(json) => Json(json).into_response(),
            Err(error) => storage_error(error).into_response(),
        }
    }
}

pub(super) async fn summary(
    State(state): State<Arc<Application>>,
    Path(owner): Path<String>,
    cached: Option<Extension<super::provenance::CachedAuth>>,
    headers: HeaderMap,
    query: Result<Query<Filter>, QueryRejection>,
) -> Response {
    read(state, owner, cached, headers, query, Endpoint::Summary).await
}
pub(super) async fn cache_diagnostics(
    State(state): State<Arc<Application>>,
    Path(owner): Path<String>,
    cached: Option<Extension<super::provenance::CachedAuth>>,
    headers: HeaderMap,
    query: Result<Query<Filter>, QueryRejection>,
) -> Response {
    read(state, owner, cached, headers, query, Endpoint::Diagnostics).await
}
pub(super) async fn logs(
    State(state): State<Arc<Application>>,
    Path(owner): Path<String>,
    cached: Option<Extension<super::provenance::CachedAuth>>,
    headers: HeaderMap,
    query: Result<Query<Filter>, QueryRejection>,
) -> Response {
    read(state, owner, cached, headers, query, Endpoint::Logs).await
}
pub(super) async fn export_logs(
    State(state): State<Arc<Application>>,
    Path(owner): Path<String>,
    cached: Option<Extension<super::provenance::CachedAuth>>,
    headers: HeaderMap,
    query: Result<Query<Filter>, QueryRejection>,
) -> Response {
    read(state, owner, cached, headers, query, Endpoint::Export).await
}
