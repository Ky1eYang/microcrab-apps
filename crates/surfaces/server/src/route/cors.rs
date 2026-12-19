//! Owner-API CORS for explicitly configured cross-origin standalone frontends.
use super::Application;
use crate::auth::AuthError;
use axum::{
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::sync::Arc;

const ALLOW_METHODS: &str = "GET, POST, PUT, PATCH, DELETE, OPTIONS";
const ALLOW_HEADERS: &str = "content-type, accept, x-client-tab-id, x-client-trigger, x-request-id, x-microcrab-executor-lease";

fn is_a2a_cors_path(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    matches!(
        parts.as_slice(),
        ["", "api", "v1", "a2a", "sessions", session] if !session.is_empty()
    ) || matches!(
        parts.as_slice(),
        [
            "",
            "api",
            "v1",
            "a2a",
            "sessions",
            session,
            ".well-known",
            "agent-card.json"
        ] if !session.is_empty()
    )
}

fn single_origin(headers: &HeaderMap) -> Result<Option<&str>, AuthError> {
    let mut values = headers.get_all(header::ORIGIN).iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(AuthError::Forbidden);
    }
    first.to_str().map(Some).map_err(|_| AuthError::Forbidden)
}

fn append_vary_origin(headers: &mut HeaderMap) {
    let has_origin = headers
        .get_all(header::VARY)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| {
            value
                .split(',')
                .any(|item| item.trim().eq_ignore_ascii_case("origin"))
        });
    if !has_origin {
        headers.append(header::VARY, HeaderValue::from_static("Origin"));
    }
}

fn forbidden_with_vary() -> Response {
    let mut response = AuthError::Forbidden.into_response();
    append_vary_origin(response.headers_mut());
    response
}

fn preflight(origin: HeaderValue, headers: &HeaderMap) -> Response {
    let mut method_values = headers
        .get_all(header::ACCESS_CONTROL_REQUEST_METHOD)
        .iter();
    let Some(method) = method_values
        .next()
        .and_then(|value| value.to_str().ok())
        .filter(|_| method_values.next().is_none())
    else {
        return forbidden_with_vary();
    };
    if !matches!(method, "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
        return forbidden_with_vary();
    }
    for requested in headers.get_all(header::ACCESS_CONTROL_REQUEST_HEADERS) {
        let Ok(requested) = requested.to_str() else {
            return forbidden_with_vary();
        };
        if !requested.split(',').all(|header_name| {
            let trimmed = header_name.trim();
            !trimmed.is_empty()
                && ALLOW_HEADERS
                    .split(", ")
                    .any(|allowed| allowed.eq_ignore_ascii_case(trimmed))
        }) {
            return forbidden_with_vary();
        }
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    let out = response.headers_mut();
    out.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    out.insert(
        header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
        HeaderValue::from_static("true"),
    );
    out.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static(ALLOW_METHODS),
    );
    out.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(ALLOW_HEADERS),
    );
    out.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("600"),
    );
    out.insert(
        header::VARY,
        HeaderValue::from_static(
            "Origin, Access-Control-Request-Method, Access-Control-Request-Headers",
        ),
    );
    response
}

pub(crate) async fn owner_api(
    State(state): State<Arc<Application>>,
    request: Request,
    next: Next,
) -> Response {
    if is_a2a_cors_path(request.uri().path()) || !state.auth.has_cross_origin_allowed_origin() {
        return next.run(request).await;
    }

    let origin = single_origin(request.headers());
    if request.method() == Method::OPTIONS {
        return match origin {
            Ok(None) => next.run(request).await,
            Ok(Some(value)) if value == state.auth.server_origin() => next.run(request).await,
            Ok(Some(value)) if state.auth.is_cross_origin_allowed(value) => {
                let Ok(header_value) = HeaderValue::from_str(value) else {
                    return forbidden_with_vary();
                };
                preflight(header_value, request.headers())
            }
            Ok(Some(_)) | Err(_) => forbidden_with_vary(),
        };
    }

    let allow_origin = origin
        .ok()
        .flatten()
        .filter(|value| state.auth.is_cross_origin_allowed(value))
        .and_then(|value| HeaderValue::from_str(value).ok());
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    append_vary_origin(headers);
    if let Some(allow_origin) = allow_origin {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, allow_origin);
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
        headers.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static("x-request-id, x-microcrab-export-truncated"),
        );
    }
    response
}
