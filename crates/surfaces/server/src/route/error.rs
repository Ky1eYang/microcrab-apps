//! Safe transport errors never include request bodies or storage/provider detail.
use crate::wire_error::{json_error, safe_serde_reason};
use axum::{
    Json,
    extract::Request,
    http::{StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use microcrab_protocol::application::WireError;
use serde_json::json;

pub(crate) struct Error {
    status: StatusCode,
    wire: WireError,
}
impl Error {
    pub(crate) fn new(status: StatusCode, code: &str, message: &str) -> Self {
        Self {
            status,
            wire: WireError::new(code, message),
        }
    }
    pub(crate) fn invalid(reason: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request", reason)
    }
    pub(crate) fn parameters(source: &'static str, reason: &'static str) -> Self {
        let mut error = Self::invalid(reason);
        error.wire.details = Some(Box::new(json!({"source":source, "category":"data"})));
        error
    }
    pub(crate) fn path(reason: &'static str) -> Self {
        Self::parameters("path", reason)
    }
    pub(crate) fn query(error: impl std::error::Error) -> Self {
        let mut result = Self::invalid("Query parameters do not match the endpoint schema");
        // Inspect only closed serde templates; never publish rejection Display.
        let mut cause: &dyn std::error::Error = &error;
        for _ in 0..8 {
            let Some(source) = cause.source() else {
                break;
            };
            cause = source;
        }
        let facts = safe_serde_reason(&cause.to_string());
        // The path wrapper may contain an arbitrary request key. Render only
        // the closed parser rule and schema facts extracted above; sanitizing
        // the wrapper's Display cannot establish that a path is public.
        let rule = match facts["kind"].as_str() {
            Some("expected_integer") => "invalid digit found in string",
            Some("integer_out_of_range") => "number too large to fit in target type",
            Some("unknown_field") => "unknown field in query parameters",
            Some("unknown_variant") => "unknown query parameter variant",
            Some("missing_field") => "missing query parameter",
            Some("duplicate_field") => "duplicate query parameter",
            Some("invalid_type") => "invalid type",
            Some("invalid_value") => "invalid value",
            Some("invalid_length") => "invalid length",
            _ => "query parameter schema or encoding mismatch",
        };
        let mut cause = match facts["field"].as_str() {
            Some(field) => format!("{field}: {rule}"),
            None => rule.to_owned(),
        };
        if let Some(expected) = facts["expected"].as_str() {
            cause.push_str(", expected ");
            cause.push_str(expected);
        }
        result.wire.message = format!(
            "Query parameters do not match the endpoint schema: {}",
            cause
        );
        result.wire.details = Some(Box::new(
            json!({"source":"query", "category":"data", "reason":facts, "cause":cause}),
        ));
        result
    }
    pub(crate) fn json(error: serde_json::Error) -> Self {
        Self::from(json_error(
            "JSON body must match the endpoint schema",
            "json",
            &error,
        ))
    }
    pub(crate) fn internal(reason: &'static str) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", reason)
    }
}

impl From<WireError> for Error {
    fn from(wire: WireError) -> Self {
        let status = match wire.code.as_str() {
            "unauthenticated" => StatusCode::UNAUTHORIZED,
            "internal_error" => StatusCode::INTERNAL_SERVER_ERROR,
            "permission_denied" | "variable_forbidden" | "forbidden" => StatusCode::FORBIDDEN,
            "not_found" | "operation_not_found" | "unavailable" | "inbox_item_not_found" => {
                StatusCode::NOT_FOUND
            }
            "request_too_large" | "user_storage_quota_exceeded" => StatusCode::PAYLOAD_TOO_LARGE,
            "capacity" | "command_limit" | "subscription_limit" => StatusCode::TOO_MANY_REQUESTS,
            "inbox_changed"
            | "inbox_revision_conflict"
            | "inbox_item_claimed"
            | "inbox_item_not_first"
            | "inbox_continuation_pending"
            | "execution_history_changed"
            | "revision_conflict"
            | "variable_conflict"
            | "operation_conflict"
            | "busy"
            | "project_external_messaging_busy"
            | "legacy_external_dialogue_catalog"
            | "external_messaging_continuation_mismatch"
            | "closed"
            | "archived"
            | "host_detached"
            | "host_suspended"
            | "host_reconciliation_required"
            | "host_route_observation_changed"
            | "workspace_conflict"
            | "existing_project"
            | "operation_interrupted"
            | "component_mismatch"
            | "binding_mismatch"
            | "project_in_use"
            | "external_messaging_opt_in_required"
            | "teamwork_host_in_use"
            | "project_not_provisional"
            | "component_required"
            | "route_replaced"
            | "ssh_host_key_confirmation_required"
            | "ssh_host_key_mismatch" => StatusCode::CONFLICT,
            "provider_timeout" => StatusCode::GATEWAY_TIMEOUT,
            "provider_status" | "provider" | "protocol" => StatusCode::BAD_GATEWAY,
            "transport"
            | "operation_failed"
            | "workspace_unavailable"
            | "host_verification_failed"
            | "outcome_unknown"
            | "configuration_unavailable"
            | "storage_unavailable"
            | "ssh_host_binary_missing" => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::BAD_REQUEST,
        };
        Self { status, wire }
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let code = super::provenance::ErrorCode(self.wire.code.clone());
        let mut response = (
            self.status,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"error":self.wire})),
        )
            .into_response();
        response.extensions_mut().insert(code);
        response
    }
}
pub(super) async fn not_found() -> Error {
    Error::new(StatusCode::NOT_FOUND, "not_found", "API route unavailable")
}
pub(super) async fn method_not_allowed() -> Error {
    Error::new(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "HTTP method is not supported for this route",
    )
}
pub(super) async fn no_store(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}
