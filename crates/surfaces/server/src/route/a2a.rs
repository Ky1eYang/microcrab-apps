//! Session-scoped strict A2A v0.3.0 (JSON-RPC 2.0 + SSE) adapter.
//! Replaces the retired private `/inbox` HTTP routes while preserving all
//! Project governance, credential incarnation, anti-enumeration, and CORS invariants.
use crate::{Application, manager::external_inbox::A2aSessionAuth, route::error::Error};
use axum::{
    Router,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use std::sync::Arc;

const EXTENSION: &str = "urn:microcrab:a2a:external-dialogue:v1";
const EXTENSIONS_HEADER: &str = "x-a2a-extensions";
const OBSERVE: &str = "microcrab/operations/get";
const CLOSE: &str = "microcrab/dialogues/close";

mod card;
mod dto;
mod idempotency;
mod origin;
mod rpc;
mod sse;

pub(super) fn router(state: Arc<Application>) -> Router<Arc<Application>> {
    Router::new()
        .route(
            "/api/v1/a2a/sessions/{session_id}/.well-known/agent-card.json",
            get(card::get_card).options(origin::card_preflight),
        )
        .route(
            "/api/v1/a2a/sessions/{session_id}",
            post(rpc::handle_rpc).options(origin::rpc_preflight),
        )
        .route_layer(axum::middleware::from_fn_with_state(state, origin::cors))
}

pub(super) fn not_found() -> Error {
    Error::new(StatusCode::NOT_FOUND, "not_found", "Resource not found")
}

pub(super) fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next().and_then(|value| value.to_str().ok())?;
    if values.next().is_some() {
        return None;
    }
    Some(value)
}

pub(super) fn bearer(headers: &HeaderMap) -> Option<String> {
    let header = single(headers, "authorization")?;
    let (scheme, key) = header.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Bearer")
        || key.starts_with("mc_sk_")
        || !(43..=128).contains(&key.len())
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return None;
    }
    Some(key.into())
}

pub(super) async fn authenticate_gate(
    state: &Application,
    key: &str,
    session_id: &str,
) -> Result<A2aSessionAuth, Error> {
    state
        .manager
        .authenticate_a2a_session(session_id, key)
        .await
        .map_err(|error| match error.code.as_str() {
            "unauthenticated" | "not_found" | "permission_denied" => not_found(),
            _ => Error::from(error),
        })
}
