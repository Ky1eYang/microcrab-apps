//! Route-local strict bearer CORS for A2A endpoints; never grants credentials or wildcards.
use super::single;
use crate::{Application, route::error::Error};
use axum::{
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::sync::Arc;

const CARD_ALLOW_HEADERS: &str = "authorization, accept";
const RPC_ALLOW_HEADERS: &str = "authorization, content-type, accept, idempotency-key, last-event-id, a2a-version, x-a2a-extensions";

fn forbidden() -> Error {
    Error::new(
        StatusCode::FORBIDDEN,
        "origin_not_allowed",
        "Origin is not allowed",
    )
}

fn check(state: &Application, headers: &HeaderMap) -> Result<(), Error> {
    if headers.contains_key(header::ORIGIN) {
        let supplied = single(headers, "origin").ok_or_else(forbidden)?;
        let cfg = &state.manager.config;
        if !cfg
            .auth
            .allowed_origins
            .iter()
            .any(|origin| origin == supplied)
            && cfg.advertised_origin().as_deref() != Some(supplied)
        {
            return Err(forbidden());
        }
    }
    Ok(())
}

pub(super) async fn cors(
    State(state): State<Arc<Application>>,
    request: Request,
    next: Next,
) -> Response {
    let origin = if request.headers().contains_key(header::ORIGIN) {
        if let Err(error) = check(&state, request.headers()) {
            return error.into_response();
        }
        request.headers().get(header::ORIGIN).cloned()
    } else {
        None
    };
    let is_options = request.method() == axum::http::Method::OPTIONS;
    let mut response = next.run(request).await;
    let allow = !(is_options && response.status() == StatusCode::FORBIDDEN);
    let headers = response.headers_mut();
    if allow && let Some(origin) = origin {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    }
    if headers.contains_key(super::EXTENSIONS_HEADER) {
        headers.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            header::HeaderValue::from_static("X-A2A-Extensions"),
        );
    }
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    headers.append(
        header::VARY,
        header::HeaderValue::from_static("Origin, X-A2A-Extensions"),
    );
    response
}

fn preflight(
    headers: &HeaderMap,
    allowed_method: &'static str,
    permitted_headers: &'static str,
) -> Result<Response, Error> {
    if !headers.contains_key(header::ORIGIN) {
        return Err(forbidden());
    }
    let method = single(headers, "access-control-request-method").ok_or_else(forbidden)?;
    if method != allowed_method {
        return Err(forbidden());
    }
    for requested in headers.get_all(header::ACCESS_CONTROL_REQUEST_HEADERS) {
        let requested = requested.to_str().map_err(|_| forbidden())?;
        if !requested.split(',').all(|request| {
            let trimmed = request.trim();
            !trimmed.is_empty()
                && permitted_headers
                    .split(", ")
                    .any(|allowed| allowed.eq_ignore_ascii_case(trimmed))
        }) {
            return Err(forbidden());
        }
    }
    Ok((
        StatusCode::NO_CONTENT,
        [
            (header::ACCESS_CONTROL_ALLOW_METHODS, allowed_method),
            (header::ACCESS_CONTROL_ALLOW_HEADERS, permitted_headers),
            (
                header::VARY,
                "Access-Control-Request-Method, Access-Control-Request-Headers",
            ),
        ],
    )
        .into_response())
}

pub(super) async fn card_preflight(headers: HeaderMap) -> Result<Response, Error> {
    preflight(&headers, "GET", CARD_ALLOW_HEADERS)
}

pub(super) async fn rpc_preflight(headers: HeaderMap) -> Result<Response, Error> {
    preflight(&headers, "POST", RPC_ALLOW_HEADERS)
}
