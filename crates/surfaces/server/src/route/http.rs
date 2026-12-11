//! Fixed HTTP operations delegate to the same canonical Manager commands as the
//! runtime protocol. The endpoint table also excludes these commands from WS.
use super::{
    body_frames::{self, ReadJsonError},
    endpoint::{Endpoint, Verb, parse_query},
    error::Error,
    guard::{self, EmptyQuery, check_completion_auth},
    project, session, system,
};
use crate::Application;
use axum::{
    Json, Router,
    extract::{MatchedPath, Path, Request, State},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, on},
};
use microcrab_protocol::application::{Command, CommandKind, VERSION};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};

/// Complete iterator over all declared HTTP endpoints across resource modules.
pub(crate) fn all_endpoints() -> impl Iterator<Item = &'static Endpoint> {
    system::ENDPOINTS
        .iter()
        .chain(project::ENDPOINTS.iter())
        .chain(session::ENDPOINTS.iter())
        .chain(super::children::ENDPOINTS.iter())
        .chain(super::settings::ENDPOINTS.iter())
        .chain(super::external_speakers::ENDPOINTS.iter())
}

pub(super) fn router(state: Arc<Application>) -> Router<Arc<Application>> {
    use super::external_inbox as inbox;
    let bearer_routes = Router::new()
        .route(
            "/api/v1/sessions/{session_id}/inbox",
            axum::routing::post(inbox::enqueue)
                .get(inbox::reply::by_header)
                .options(inbox::inbox_preflight),
        )
        .route(
            "/api/v1/sessions/{session_id}/inbox/operations/{operation_id}",
            get(inbox::observe).options(inbox::observe_preflight),
        )
        .route(
            "/api/v1/sessions/{session_id}/inbox/dialogues/{dialogue_id}/reply",
            get(inbox::reply::by_path).options(inbox::observe_preflight),
        )
        .route(
            "/api/v1/sessions/{session_id}/inbox/replies/{dialogue_id}/close",
            axum::routing::post(inbox::reply::close_by_path).options(inbox::observe_preflight),
        )
        .route_layer(axum::middleware::from_fn_with_state(state, inbox::cors));
    let mut router = bearer_routes
        .route(
            "/api/v1/sessions/{session_id}/attachments",
            axum::routing::post(super::attachment::upload),
        )
        .merge(super::library::router())
        .merge(super::teamwork::router())
        .merge(super::user_agents::router())
        .route(
            "/api/v1/sessions/{session_id}/attachments/{attachment_id}",
            get(super::attachment::read),
        )
        .route("/api/v1/health", get(health))
        .route(
            "/api/v1/sessions/{session_id}/history/prompt",
            get(super::prompt_history::read),
        )
        .route(
            "/api/v1/sessions/{session_id}/files/{message_id}",
            get(super::citations::read),
        )
        .route(
            "/api/v1/sessions/{session_id}/questions/{invocation_id}/image",
            get(super::question_images::read),
        )
        .route(
            "/api/v1/sessions/{session_id}/images/{message_id}/{part_index}",
            get(super::images::read),
        );
    for endpoint in all_endpoints() {
        router = router.route(endpoint.path, on(endpoint.verb.filter(), execute));
    }
    router
}

pub(super) async fn health() -> Json<Value> {
    #[cfg(any(feature = "grpc", feature = "ssh"))]
    let mut host_transports = vec!["ws"];
    #[cfg(not(any(feature = "grpc", feature = "ssh")))]
    let host_transports = vec!["ws"];
    #[cfg(feature = "grpc")]
    host_transports.push("grpc");
    #[cfg(feature = "ssh")]
    host_transports.push("ssh");
    Json(json!({"status":"ok","protocol":VERSION,"host_transports":host_transports}))
}

async fn execute(
    State(state): State<Arc<Application>>,
    matched: MatchedPath,
    path: Result<Path<HashMap<String, String>>, axum::extract::rejection::PathRejection>,
    request: Request,
) -> Response {
    // The middleware's validated id is propagated to Manager independently of
    // request headers, including when the client did not supply a correlation id.
    let request_id = request
        .extensions()
        .get::<super::provenance::RequestId>()
        .map(|id| id.0.clone())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let max_frame_bytes = state.manager.config.max_frame_bytes;
    match dispatch(state, matched, path, request, request_id).await {
        Ok(value) if value["method"] == "child.turn.submit" && value["status"] == "accepted" => {
            let mut response = body_frames::json_response(value, max_frame_bytes);
            *response.status_mut() = StatusCode::ACCEPTED;
            response
        }
        Ok(value) => body_frames::json_response(value, max_frame_bytes),
        Err(response) => response,
    }
}

pub(super) fn body_error(error: ReadJsonError) -> Error {
    match error {
        ReadJsonError::Json(error) => Error::json(error),
        ReadJsonError::Body(error) => {
            tracing::debug!(error = %error, "HTTP body reader failed");
            Error::invalid("HTTP request body could not be read")
        }
        ReadJsonError::Worker(error) => {
            tracing::error!(error = %error, "HTTP JSON reader stopped");
            Error::new(StatusCode::INTERNAL_SERVER_ERROR, "body_reader_failed", "Request body reader stopped")
        }
    }
}

async fn dispatch(
    state: Arc<Application>,
    matched: MatchedPath,
    path: Result<Path<HashMap<String, String>>, axum::extract::rejection::PathRejection>,
    request: Request,
    request_id: String,
) -> Result<Value, Response> {
    let principal = guard::authenticate_active_request(&state, &request)?;
    let endpoint = all_endpoints()
        .find(|endpoint| {
            endpoint.path == matched.as_str() && endpoint.verb.name() == request.method().as_str()
        })
        .ok_or_else(|| {
            Error::new(
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                "HTTP method is not supported for this route",
            )
            .into_response()
        })?;
    let path = if matched.as_str().contains('{') {
        path.map_err(|_| Error::path("Path parameters must be valid UTF-8").into_response())?
            .0
    } else {
        HashMap::new()
    };
    let mut params = if request.method() == Method::GET {
        if let Some(parse_query) = endpoint.query_parser {
            parse_query(request.uri()).map_err(IntoResponse::into_response)?
        } else {
            parse_query::<EmptyQuery>(request.uri()).map_err(IntoResponse::into_response)?
        }
    } else {
        state
            .auth
            .check_origin(request.headers())
            .map_err(super::provenance::auth_error)?;
        // Even same-site browser forms cannot invoke an effect with a simple MIME
        // type. Origin is mandatory: there is no implicit native-client bypass.
        guard::ensure_json_content_type(request.headers(), "Expected application/json")?;
        parse_query::<EmptyQuery>(request.uri()).map_err(IntoResponse::into_response)?;
        let max_frame_bytes = state.manager.config.max_frame_bytes;
        let body = request.into_body();
        let params: Value = if endpoint.command.contains(".external_speakers.") {
            body_frames::read_json::<super::external_speakers::Unique>(body, max_frame_bytes)
                .await
                .map(|value| value.0)
        } else {
            body_frames::read_json(body, max_frame_bytes).await
        }
        .map_err(|error| body_error(error).into_response())?;
        if !params.is_object() {
            return Err(
                Error::parameters("json", "JSON request body must be an object").into_response(),
            );
        }
        params
    };
    if let Some(map_path) = endpoint.path_mapper {
        map_path(&path, &mut params);
    }
    super::provenance::actions(endpoint.command, &params);
    let command = Command {
        v: VERSION,
        kind: CommandKind::Command,
        request_id,
        method: endpoint.command.into(),
        session_id: path.get("session_id").cloned(),
        params,
    };
    // Manager tracks the effect owner before awaiting it. A dropped HTTP future
    // drops only its waiter; neither disconnect nor timeout replays the mutation.
    let result = Box::pin(state.manager.command(&principal, &command)).await;
    check_completion_auth(&state.auth, &principal, !matches!(endpoint.verb, Verb::Get))?;
    result.map_err(|error| Error::from(error).into_response())
}
