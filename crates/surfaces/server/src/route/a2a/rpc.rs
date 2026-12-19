//! POST /api/v1/a2a/sessions/{session_id} — Strict A2A v0.3.0 JSON-RPC 2.0 dispatcher.
use super::{
    authenticate_gate, bearer,
    dto::{
        ERR_CONTENT_TYPE_NOT_SUPPORTED, ERR_INTERNAL, ERR_INVALID_PARAMS, ERR_INVALID_REQUEST,
        ERR_METHOD_NOT_FOUND, ERR_PARSE, ERR_PUSH_NOT_SUPPORTED, ERR_TASK_NOT_CANCELABLE,
        ERR_TASK_NOT_FOUND, ERR_UNSUPPORTED_OPERATION, JsonRpcErrorResponse, JsonRpcSuccess,
        MessageSendParams, Task, TaskIdParams, TaskQueryParams, TaskStatus, map_state,
        now_iso8601_utc, task_from_snapshot,
    },
    idempotency, not_found, single, sse,
};
use crate::{
    Application,
    manager::{
        external_inbox::{A2aSessionAuth, ExternalInboxReceipt},
        external_speakers::CredentialUse,
    },
    route::{
        body_frames::{self, ReadJsonError},
        error::Error,
    },
};
use axum::{
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use microcrab_session::state::communication::inbox::DeliveryStatus;
use serde::Serialize;
use serde_json::Value;
use std::{sync::Arc, time::Duration};

const LAST_EVENT_ID: &str = "last-event-id";
const IDEMPOTENCY_KEY: &str = "idempotency-key";
const BLOCKING_POLL: Duration = Duration::from_millis(100);
const BLOCKING_TIMEOUT: Duration = Duration::from_secs(60);

pub(super) async fn handle_rpc(
    State(state): State<Arc<Application>>,
    Path(session_id): Path<String>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let headers = parts.headers;

    // 1. Strict anti-enumeration gate BEFORE reading or parsing JSON-RPC body.
    let key = match bearer(&headers) {
        Some(key) => key,
        None => return not_found().into_response(),
    };
    let auth = match state
        .manager
        .authenticate_a2a_session(&session_id, &key, CredentialUse::Observe)
        .await
    {
        Ok(auth) => auth,
        Err(error) => return map_gate_error(error).into_response(),
    };

    // 2. Require application/json Content-Type after auth gate.
    let valid_ct = single(&headers, "content-type").is_some_and(|mime| {
        mime.split(';')
            .next()
            .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"))
    });
    if !valid_ct {
        return Error::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
            "Expected application/json",
        )
        .into_response();
    }

    // 3. Parse JSON-RPC 2.0 envelope.
    let max_frame_bytes = state.manager.config.max_frame_bytes;
    let raw: Value = match body_frames::read_json(body, max_frame_bytes).await {
        Ok(value) => value,
        Err(ReadJsonError::Json(_)) => {
            return rpc_error(Value::Null, ERR_PARSE, "Parse error", max_frame_bytes);
        }
        Err(ReadJsonError::Body(_)) | Err(ReadJsonError::Worker(_)) => {
            return rpc_error(
                Value::Null,
                ERR_INTERNAL,
                "Failed to read request body",
                max_frame_bytes,
            );
        }
    };

    let Some(obj) = raw.as_object() else {
        return rpc_error(
            Value::Null,
            ERR_INVALID_REQUEST,
            "Invalid Request",
            max_frame_bytes,
        );
    };

    let id = match obj.get("id") {
        Some(v) if v.is_string() || v.is_number() || v.is_null() => v.clone(),
        _ => {
            return rpc_error(
                Value::Null,
                ERR_INVALID_REQUEST,
                "JSON-RPC id must be a string, number, or null",
                max_frame_bytes,
            );
        }
    };

    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return rpc_error(
            id,
            ERR_INVALID_REQUEST,
            "JSON-RPC version must be \"2.0\"",
            max_frame_bytes,
        );
    }

    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return rpc_error(
            id,
            ERR_INVALID_REQUEST,
            "JSON-RPC method must be a string",
            max_frame_bytes,
        );
    };

    let params = obj.get("params").cloned().unwrap_or(Value::Null);

    match method {
        "message/send" => {
            handle_message_send(&state, &headers, &session_id, &key, auth, id, params).await
        }
        "message/stream" => {
            handle_message_stream(&state, &headers, &session_id, &key, auth, id, params).await
        }
        "tasks/get" => handle_tasks_get(&state, &session_id, &key, id, params).await,
        "tasks/resubscribe" => {
            handle_tasks_resubscribe(&state, &headers, &session_id, &key, id, params).await
        }
        "tasks/cancel" => handle_tasks_cancel(id, params, max_frame_bytes),
        "tasks/pushNotificationConfig/set"
        | "tasks/pushNotificationConfig/get"
        | "tasks/pushNotificationConfig/list"
        | "tasks/pushNotificationConfig/delete" => rpc_error(
            id,
            ERR_PUSH_NOT_SUPPORTED,
            "Push notifications are not supported",
            max_frame_bytes,
        ),
        _ => rpc_error(
            id,
            ERR_METHOD_NOT_FOUND,
            format!("Method not found: {method}"),
            max_frame_bytes,
        ),
    }
}

fn map_gate_error(error: microcrab_protocol::application::WireError) -> Error {
    match error.code.as_str() {
        "unauthenticated" | "not_found" | "permission_denied" => not_found(),
        _ => Error::from(error),
    }
}

fn rpc_ok<T: Serialize + Send + 'static>(id: Value, result: T, max_frame_bytes: usize) -> Response {
    body_frames::json_response(JsonRpcSuccess::new(id, result), max_frame_bytes)
}

fn rpc_error(id: Value, code: i64, message: impl Into<String>, max_frame_bytes: usize) -> Response {
    body_frames::json_response(
        JsonRpcErrorResponse::new(id, code, message),
        max_frame_bytes,
    )
}

fn is_valid_dialogue_id(id: &str) -> bool {
    id.len() == 8
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

struct ValidatedMessage {
    body: String,
    message_id: String,
    blocking: bool,
}

fn validate_message_send(
    session_id: &str,
    params: Value,
) -> Result<ValidatedMessage, (i64, &'static str)> {
    let parsed: MessageSendParams = serde_json::from_value(params)
        .map_err(|_| (ERR_INVALID_PARAMS, "Invalid message/send params"))?;

    if let Some(kind) = parsed.message.kind.as_deref()
        && kind != "message"
    {
        return Err((ERR_INVALID_PARAMS, "Message kind must be \"message\""));
    }
    if parsed.message.role != "user" {
        return Err((ERR_INVALID_PARAMS, "Message role must be \"user\""));
    }
    if parsed.message.message_id.trim().is_empty() {
        return Err((ERR_INVALID_PARAMS, "Message messageId must be non-empty"));
    }
    if let Some(ctx) = parsed.message.context_id.as_deref()
        && ctx != session_id
    {
        return Err((
            ERR_INVALID_PARAMS,
            "Message contextId does not match this Session",
        ));
    }
    if parsed.message.task_id.is_some() {
        return Err((
            ERR_UNSUPPORTED_OPERATION,
            "Appending to an existing taskId is not supported",
        ));
    }

    let mut blocking = false;
    if let Some(cfg) = parsed.configuration {
        if cfg.push_notification_config.is_some() {
            return Err((
                ERR_PUSH_NOT_SUPPORTED,
                "Push notifications are not supported",
            ));
        }
        if let Some(modes) = cfg.accepted_output_modes
            && !modes.is_empty()
            && !modes.iter().any(|m| {
                m.eq_ignore_ascii_case("text/plain")
                    || m.eq_ignore_ascii_case("text/*")
                    || m == "*/*"
            })
        {
            return Err((
                ERR_CONTENT_TYPE_NOT_SUPPORTED,
                "Only text/plain output mode is supported",
            ));
        }
        blocking = cfg.blocking.unwrap_or(false);
    }

    if parsed.message.parts.is_empty() {
        return Err((
            ERR_CONTENT_TYPE_NOT_SUPPORTED,
            "Message parts must contain at least one text part",
        ));
    }

    let mut texts = Vec::with_capacity(parsed.message.parts.len());
    for part in &parsed.message.parts {
        let Some(part_obj) = part.as_object() else {
            return Err((ERR_INVALID_PARAMS, "Each part must be a JSON object"));
        };
        let kind = part_obj.get("kind").and_then(Value::as_str);
        match kind {
            Some("text") => {
                let Some(text) = part_obj.get("text").and_then(Value::as_str) else {
                    return Err((
                        ERR_INVALID_PARAMS,
                        "TextPart must contain a string text field",
                    ));
                };
                texts.push(text);
            }
            Some(_) => {
                return Err((
                    ERR_CONTENT_TYPE_NOT_SUPPORTED,
                    "Only text/plain parts (kind: \"text\") are supported",
                ));
            }
            None => {
                return Err((ERR_INVALID_PARAMS, "Each Part must declare a kind field"));
            }
        }
    }

    let body = texts.join("\n");
    if body.trim().is_empty() {
        return Err((ERR_INVALID_PARAMS, "Message text must not be blank"));
    }

    Ok(ValidatedMessage {
        body,
        message_id: parsed.message.message_id,
        blocking,
    })
}

async fn resolve_operation_id(
    state: &Application,
    headers: &HeaderMap,
    session_id: &str,
    key: &str,
    auth: &A2aSessionAuth,
    message_id: &str,
) -> Result<String, Result<Response, (i64, &'static str)>> {
    if headers.contains_key(IDEMPOTENCY_KEY) {
        let value = single(headers, IDEMPOTENCY_KEY).ok_or(Err((
            ERR_INVALID_PARAMS,
            "Exactly one Idempotency-Key header is allowed",
        )))?;
        if !uuid::Uuid::parse_str(value).is_ok_and(|u| u.to_string() == value) {
            return Err(Err((
                ERR_INVALID_PARAMS,
                "Idempotency-Key must be a canonical lowercase hyphenated UUID",
            )));
        }
        return Ok(value.to_owned());
    }

    let witness = match auth.witness {
        Some(w) => w,
        None => {
            // Migrate legacy un-witnessed credential before deriving UUIDv5.
            let admitted = authenticate_gate(state, headers, session_id, CredentialUse::Admit)
                .await
                .map_err(|err| Ok(err.into_response()))?;
            admitted.witness.ok_or(Err((
                ERR_INTERNAL,
                "External speaker credential witness unavailable",
            )))?
        }
    };
    let _ = key;
    Ok(idempotency::derive_operation_id(
        session_id, &witness, message_id,
    ))
}

async fn enqueue_message(
    state: &Application,
    headers: &HeaderMap,
    session_id: &str,
    key: &str,
    auth: &A2aSessionAuth,
    req_id: &Value,
    msg: ValidatedMessage,
) -> Result<(String, DeliveryStatus), Response> {
    let max_frame_bytes = state.manager.config.max_frame_bytes;
    let operation_id =
        match resolve_operation_id(state, headers, session_id, key, auth, &msg.message_id).await {
            Ok(op) => op,
            Err(Ok(resp)) => return Err(resp),
            Err(Err((code, message))) => {
                return Err(rpc_error(req_id.clone(), code, message, max_frame_bytes));
            }
        };

    let receipt = match state
        .manager
        .external_inbox(
            session_id.to_owned(),
            key.to_owned(),
            operation_id,
            Some(msg.body),
        )
        .await
    {
        Ok(receipt) => receipt,
        Err(error) => {
            return Err(match error.code.as_str() {
                "unauthenticated" | "not_found" | "permission_denied" => {
                    not_found().into_response()
                }
                "operation_conflict" => rpc_error(
                    req_id.clone(),
                    ERR_INVALID_PARAMS,
                    "Idempotency key conflicts with a different message body",
                    max_frame_bytes,
                ),
                "invalid_params" | "validation" => rpc_error(
                    req_id.clone(),
                    ERR_INVALID_PARAMS,
                    error.message,
                    max_frame_bytes,
                ),
                _ => rpc_error(req_id.clone(), ERR_INTERNAL, error.message, max_frame_bytes),
            });
        }
    };

    match receipt {
        ExternalInboxReceipt::Dialogue(dialogue) => {
            Ok((dialogue.dialogue_id, dialogue.receipt.status))
        }
        ExternalInboxReceipt::Legacy(_) => Err(rpc_error(
            req_id.clone(),
            ERR_INTERNAL,
            "Legacy inbox receipt has no A2A task dialogue_id",
            max_frame_bytes,
        )),
    }
}

async fn handle_message_send(
    state: &Arc<Application>,
    headers: &HeaderMap,
    session_id: &str,
    key: &str,
    auth: A2aSessionAuth,
    req_id: Value,
    params: Value,
) -> Response {
    let max_frame_bytes = state.manager.config.max_frame_bytes;
    let msg = match validate_message_send(session_id, params) {
        Ok(msg) => msg,
        Err((code, message)) => return rpc_error(req_id, code, message, max_frame_bytes),
    };
    let blocking = msg.blocking;

    let (dialogue_id, status) =
        match enqueue_message(state, headers, session_id, key, &auth, &req_id, msg).await {
            Ok(res) => res,
            Err(resp) => return resp,
        };

    if blocking {
        return wait_for_blocking_task(state, session_id, key, &dialogue_id, status, req_id).await;
    }

    // Try a quick non-blocking snapshot so idempotent replays return current/settled state.
    if let Ok(reader) = state.manager.external_reply_reader(
        session_id.to_owned(),
        key.to_owned(),
        dialogue_id.clone(),
    ) && let Ok(task) = reader
        .observe(|snapshot| task_from_snapshot(session_id, &dialogue_id, &snapshot))
        .await
    {
        return rpc_ok(req_id, task, max_frame_bytes);
    }

    let initial_state = match status {
        DeliveryStatus::Consumed => "working",
        _ => "submitted",
    };
    let task = Task {
        kind: "task",
        id: dialogue_id,
        context_id: session_id.to_owned(),
        status: TaskStatus {
            state: initial_state,
            timestamp: now_iso8601_utc(),
            metadata: None,
        },
        artifacts: Vec::new(),
    };
    rpc_ok(req_id, task, max_frame_bytes)
}

async fn wait_for_blocking_task(
    state: &Arc<Application>,
    session_id: &str,
    key: &str,
    dialogue_id: &str,
    initial_status: DeliveryStatus,
    req_id: Value,
) -> Response {
    let max_frame_bytes = state.manager.config.max_frame_bytes;
    let reader = match state.manager.external_reply_reader(
        session_id.to_owned(),
        key.to_owned(),
        dialogue_id.to_owned(),
    ) {
        Ok(reader) => reader,
        Err(error) => {
            return rpc_error(req_id, ERR_INTERNAL, error.message, max_frame_bytes);
        }
    };
    let stop = reader.stop();
    let deadline = tokio::time::Instant::now() + BLOCKING_TIMEOUT;
    let mut last_task: Option<Task> = None;

    loop {
        match reader
            .observe(|snapshot| {
                let (_, _, is_terminal) = map_state(&snapshot);
                (
                    is_terminal,
                    task_from_snapshot(session_id, dialogue_id, &snapshot),
                )
            })
            .await
        {
            Ok((true, task)) => return rpc_ok(req_id, task, max_frame_bytes),
            Ok((false, task)) => last_task = Some(task),
            Err(error) if error.code == "unauthenticated" => return not_found().into_response(),
            Err(error) if matches!(error.code.as_str(), "not_found" | "operation_not_found") => {
                return rpc_error(
                    req_id,
                    ERR_TASK_NOT_FOUND,
                    "Task not found",
                    max_frame_bytes,
                );
            }
            Err(_) => break,
        }

        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let next_tick = deadline.min(now + BLOCKING_POLL);
        tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            _ = tokio::time::sleep_until(next_tick) => {}
        }
    }

    let task = last_task.unwrap_or_else(|| Task {
        kind: "task",
        id: dialogue_id.to_owned(),
        context_id: session_id.to_owned(),
        status: TaskStatus {
            state: match initial_status {
                DeliveryStatus::Consumed => "working",
                _ => "submitted",
            },
            timestamp: now_iso8601_utc(),
            metadata: None,
        },
        artifacts: Vec::new(),
    });
    rpc_ok(req_id, task, max_frame_bytes)
}

async fn handle_message_stream(
    state: &Arc<Application>,
    headers: &HeaderMap,
    session_id: &str,
    key: &str,
    auth: A2aSessionAuth,
    req_id: Value,
    params: Value,
) -> Response {
    let max_frame_bytes = state.manager.config.max_frame_bytes;
    let msg = match validate_message_send(session_id, params) {
        Ok(msg) => msg,
        Err((code, message)) => return rpc_error(req_id, code, message, max_frame_bytes),
    };

    let (dialogue_id, _) =
        match enqueue_message(state, headers, session_id, key, &auth, &req_id, msg).await {
            Ok(res) => res,
            Err(resp) => return resp,
        };

    open_sse_stream(state, headers, session_id, key, &dialogue_id, req_id).await
}

async fn handle_tasks_get(
    state: &Arc<Application>,
    session_id: &str,
    key: &str,
    req_id: Value,
    params: Value,
) -> Response {
    let max_frame_bytes = state.manager.config.max_frame_bytes;
    let parsed: TaskQueryParams = match serde_json::from_value(params) {
        Ok(p) => p,
        Err(_) => {
            return rpc_error(
                req_id,
                ERR_INVALID_PARAMS,
                "Invalid tasks/get params",
                max_frame_bytes,
            );
        }
    };
    if !is_valid_dialogue_id(&parsed.id) {
        return rpc_error(
            req_id,
            ERR_TASK_NOT_FOUND,
            "Task not found",
            max_frame_bytes,
        );
    }
    let reader = match state.manager.external_reply_reader(
        session_id.to_owned(),
        key.to_owned(),
        parsed.id.clone(),
    ) {
        Ok(reader) => reader,
        Err(error) => return rpc_error(req_id, ERR_INTERNAL, error.message, max_frame_bytes),
    };
    match reader
        .observe(|snapshot| task_from_snapshot(session_id, &parsed.id, &snapshot))
        .await
    {
        Ok(task) => rpc_ok(req_id, task, max_frame_bytes),
        Err(error) if error.code == "unauthenticated" => not_found().into_response(),
        Err(error) if matches!(error.code.as_str(), "not_found" | "operation_not_found") => {
            rpc_error(
                req_id,
                ERR_TASK_NOT_FOUND,
                "Task not found",
                max_frame_bytes,
            )
        }
        Err(error) => rpc_error(req_id, ERR_INTERNAL, error.message, max_frame_bytes),
    }
}

async fn handle_tasks_resubscribe(
    state: &Arc<Application>,
    headers: &HeaderMap,
    session_id: &str,
    key: &str,
    req_id: Value,
    params: Value,
) -> Response {
    let max_frame_bytes = state.manager.config.max_frame_bytes;
    let parsed: TaskIdParams = match serde_json::from_value(params) {
        Ok(p) => p,
        Err(_) => {
            return rpc_error(
                req_id,
                ERR_INVALID_PARAMS,
                "Invalid tasks/resubscribe params",
                max_frame_bytes,
            );
        }
    };
    if !is_valid_dialogue_id(&parsed.id) {
        return rpc_error(
            req_id,
            ERR_TASK_NOT_FOUND,
            "Task not found",
            max_frame_bytes,
        );
    }
    open_sse_stream(state, headers, session_id, key, &parsed.id, req_id).await
}

async fn open_sse_stream(
    state: &Arc<Application>,
    headers: &HeaderMap,
    session_id: &str,
    key: &str,
    dialogue_id: &str,
    req_id: Value,
) -> Response {
    let max_frame_bytes = state.manager.config.max_frame_bytes;
    let after = if headers.contains_key(LAST_EVENT_ID) {
        match single(headers, LAST_EVENT_ID) {
            Some(v) => Some(v),
            None => {
                return rpc_error(
                    req_id,
                    ERR_INVALID_PARAMS,
                    "Invalid Last-Event-ID",
                    max_frame_bytes,
                );
            }
        }
    } else {
        None
    };

    let reader = match state.manager.external_reply_reader(
        session_id.to_owned(),
        key.to_owned(),
        dialogue_id.to_owned(),
    ) {
        Ok(reader) => reader,
        Err(error) => return rpc_error(req_id, ERR_INTERNAL, error.message, max_frame_bytes),
    };

    let cursor = match reader
        .observe(|snapshot| sse::Cursor::after(after, &snapshot))
        .await
    {
        Ok(Ok(cursor)) => cursor,
        Ok(Err(message)) => {
            return rpc_error(req_id, ERR_INVALID_PARAMS, message, max_frame_bytes);
        }
        Err(error) if error.code == "unauthenticated" => return not_found().into_response(),
        Err(error) if matches!(error.code.as_str(), "not_found" | "operation_not_found") => {
            return rpc_error(
                req_id,
                ERR_TASK_NOT_FOUND,
                "Task not found",
                max_frame_bytes,
            );
        }
        Err(error) => return rpc_error(req_id, ERR_INTERNAL, error.message, max_frame_bytes),
    };

    sse::stream_response(
        state,
        session_id.to_owned(),
        dialogue_id.to_owned(),
        req_id,
        reader,
        cursor,
    )
}

fn handle_tasks_cancel(req_id: Value, params: Value, max_frame_bytes: usize) -> Response {
    let parsed: Result<TaskIdParams, _> = serde_json::from_value(params);
    if parsed.is_err() {
        return rpc_error(
            req_id,
            ERR_INVALID_PARAMS,
            "Invalid tasks/cancel params",
            max_frame_bytes,
        );
    }
    rpc_error(
        req_id,
        ERR_TASK_NOT_CANCELABLE,
        "Tasks cannot be canceled through the external A2A interface",
        max_frame_bytes,
    )
}
