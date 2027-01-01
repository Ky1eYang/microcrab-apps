//! Central transport assembly. Business effects stay owned by Manager; routes own
//! HTTP authentication and socket delivery, with one API fallback/error vocabulary.
mod a2a;
mod attachment;
mod body_frames;
mod children;
mod citations;
mod cors;
mod dashboard;
mod endpoint;
pub(crate) mod error;
mod external_speakers;
mod guard;
mod host;
mod http;
mod images;
#[cfg(feature = "storage-sqlite")]
pub(crate) mod instance;
#[cfg(feature = "storage-sqlite")]
mod instance_agents;
#[cfg(feature = "storage-sqlite")]
mod instance_ops;
#[cfg(feature = "storage-sqlite")]
mod instance_providers;
mod library;
mod preferences;
pub(crate) mod project;
mod prompt_history;
mod provenance;
mod question_images;
pub(crate) mod relay;
mod relay_keys;
pub(crate) mod session;
mod settings;
#[cfg(feature = "storage-sqlite")]
pub(crate) mod setup;
mod skills;
mod socket;
pub(crate) mod system;
mod teamwork;
#[cfg(all(test, feature = "storage-file"))]
mod tests;
mod user_agents;

use crate::{Application, auth};
use axum::{Router, middleware, routing::get};
use std::{path::Path, sync::Arc};
use tower_http::services::{ServeDir, ServeFile};

pub(crate) fn router(state: Arc<Application>, frontend: &Path) -> Router {
    #[cfg(feature = "dev")]
    let provider = auth::dev::router(state.auth.clone());
    let api = http::router(state.clone()) // include /api/v1/*
        .route("/api/v1/host/outbound", get(host::outbound))
        .route(
            "/api/v1/users/{user_id}/api-keys",
            get(relay_keys::list).post(relay_keys::create),
        )
        .route(
            "/api/v1/users/{user_id}/api-keys/{key_id}",
            axum::routing::patch(relay_keys::update).delete(relay_keys::revoke),
        )
        .route(
            "/api/v1/users/{user_id}/dashboard/summary",
            get(dashboard::summary),
        )
        .route(
            "/api/v1/users/{user_id}/dashboard/cache-diagnostics",
            get(dashboard::cache_diagnostics),
        )
        .route(
            "/api/v1/users/{user_id}/dashboard/logs",
            get(dashboard::logs),
        )
        .route(
            "/api/v1/users/{user_id}/dashboard/logs.csv",
            get(dashboard::export_logs),
        )
        .route(
            "/api/v1/users/{user_id}/preferences",
            get(preferences::read).put(preferences::update),
        )
        .merge(skills::router())
        .route("/api/v1/ws", get(socket::global))
        .route("/api/v1/sessions/{session_id}/ws", get(socket::session))
        .route("/api/health", get(http::health))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            provenance::request,
        ))
        .with_state(state.clone())
        .merge(auth::router(state.auth.clone()))
        .route("/api", axum::routing::any(error::not_found))
        .route("/api/{*path}", axum::routing::any(error::not_found))
        .method_not_allowed_fallback(error::method_not_allowed)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            cors::owner_api,
        ))
        .layer(middleware::from_fn(error::no_store));
    #[cfg(feature = "dev")]
    let api = api.merge(provider);
    Router::new()
        .merge(api)
        .merge(relay::router(state))
        .fallback_service(static_router(&frontend))
        .layer(middleware::from_fn(normalize_loopback_host))
}

pub(crate) fn static_router(frontend: &std::path::Path) -> Router {
    Router::new()
        .fallback_service(
            ServeDir::new(frontend)
                .precompressed_br()
                .precompressed_gzip()
                .not_found_service(
                    ServeFile::new(frontend.join("index.html"))
                        .precompressed_br()
                        .precompressed_gzip(),
                ),
        )
        .layer(middleware::from_fn(vary_accept_encoding))
}

async fn vary_accept_encoding(
    req: axum::extract::Request,
    next: middleware::Next,
) -> axum::response::Response {
    use axum::http::{HeaderValue, header::VARY};
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    let already_varies = headers
        .get_all(VARY)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case("accept-encoding"));
    if !already_varies {
        headers.append(VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    response
}

fn is_exact_localhost_host(host: &str) -> Option<&str> {
    let lower = host.to_ascii_lowercase();
    if lower == "localhost" {
        return Some("");
    }
    let port_suffix = lower.strip_prefix("localhost:")?;
    (!port_suffix.is_empty() && port_suffix.bytes().all(|b| b.is_ascii_digit()))
        .then(|| &host["localhost".len()..])
}

fn request_is_https(req: &axum::extract::Request) -> bool {
    if req
        .uri()
        .scheme_str()
        .is_some_and(|s| s.eq_ignore_ascii_case("https"))
    {
        return true;
    }
    if req
        .headers()
        .get_all("x-forwarded-proto")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|p| p.trim().eq_ignore_ascii_case("https"))
    {
        return true;
    }
    req.headers()
        .get_all(axum::http::header::FORWARDED)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .flat_map(|v| v.split(','))
        .any(|pair| {
            let p = pair.trim();
            p.len() >= 6
                && p[..6].eq_ignore_ascii_case("proto=")
                && p[6..]
                    .trim()
                    .trim_matches('"')
                    .eq_ignore_ascii_case("https")
        })
}

async fn normalize_loopback_host(
    req: axum::extract::Request,
    next: middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let path = req.uri().path();
    let skip_path = path == "/v1"
        || path.starts_with("/v1/")
        || path.starts_with("/api/auth/")
        || path == "/api/v1/setup"
        || path.starts_with("/api/v1/setup/")
        || path == "/api/v1/instance"
        || path.starts_with("/api/v1/instance/");
    if !skip_path
        && !request_is_https(&req)
        && !req.headers().contains_key(axum::http::header::ORIGIN)
        && req.method() == axum::http::Method::GET
        && let Some(host) = req
            .headers()
            .get(axum::http::header::HOST)
            .and_then(|h| h.to_str().ok())
        && let Some(port) = is_exact_localhost_host(host)
    {
        let uri = req.uri();
        let path_and_query = uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/");
        let target = format!("http://127.0.0.1{port}{path_and_query}");
        return axum::response::Redirect::temporary(&target).into_response();
    }
    next.run(req).await
}

#[cfg(test)]
mod normalize_host_tests {
    use super::*;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
        routing::get,
    };
    use tower::ServiceExt;

    #[tokio::test]
    async fn normalize_loopback_host_only_redirects_plain_http_exact_localhost() {
        let app = Router::new()
            .route("/", get(|| async { "ok" }))
            .route("/api/auth/callback", get(|| async { "cb" }))
            .route("/api/v1/setup/status", get(|| async { "setup" }))
            .route("/api/v1/instance/status", get(|| async { "instance" }))
            .layer(middleware::from_fn(normalize_loopback_host));

        // Plain HTTP exact localhost:4096 redirects 307 -> http://127.0.0.1:4096/
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header(axum::http::header::HOST, "localhost:4096")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(
            res.headers().get(axum::http::header::LOCATION).unwrap(),
            "http://127.0.0.1:4096/"
        );

        // localhost.example.com must NOT redirect
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header(axum::http::header::HOST, "localhost.example.com")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        // HTTPS via x-forwarded-proto must NOT redirect
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header(axum::http::header::HOST, "localhost:4096")
                    .header("x-forwarded-proto", "https")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        // /api/auth/callback must NOT redirect
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/auth/callback")
                    .header(axum::http::header::HOST, "localhost:4096")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        // /api/v1/setup/status must NOT redirect
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/setup/status")
                    .header(axum::http::header::HOST, "localhost:4096")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        // /api/v1/instance/status must NOT redirect
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/instance/status")
                    .header(axum::http::header::HOST, "localhost:4096")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }
}
