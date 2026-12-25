//! Validate the complete transport request before a send can allocate a witness or an ordinal.
use super::{
    CLOSE, EXTENSION, EXTENSIONS_HEADER, OBSERVE, authenticate_gate, bearer, dto::*, idempotency,
    not_found, single, sse,
};
use crate::{
    Application,
    manager::external_inbox::{
        A2aSessionAuth,
        reply::{ReplyReader, ReplySnapshot},
    },
    route::{body_frames, external_speakers::Unique},
};
use axum::{
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use microcrab_protocol::application::WireError;
use serde::Serialize;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

mod input;

const REQUEST_BYTES: usize = 64 * 1024;
const SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;
const BLOCKING_POLL: Duration = Duration::from_millis(100);
const BLOCKING_TIMEOUT: Duration = Duration::from_secs(60);

pub(super) async fn handle_rpc(
    State(app): State<Arc<Application>>,
    Path(session): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(key) = bearer(&headers) else {
        return not_found().into_response();
    };
    let auth = match authenticate_gate(&app, &key, &session).await {
        Ok(auth) => auth,
        Err(error) => return error.into_response(),
    };
    if !single(&headers, "content-type").is_some_and(|value| {
        value
            .split(';')
            .next()
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
    }) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let negotiated = headers.get_all(EXTENSIONS_HEADER).iter().any(|value| {
        value
            .to_str()
            .is_ok_and(|s| s.split(',').any(|uri| uri.trim() == EXTENSION))
    });
    let mut request = Rpc {
        app: &app,
        auth,
        key,
        negotiated,
        id: Value::Null,
        headers: &headers,
    };
    let mut response = request.dispatch(body).await;
    if negotiated && response.status().is_success() {
        response
            .headers_mut()
            .insert(EXTENSIONS_HEADER, HeaderValue::from_static(EXTENSION));
    }
    response
}

struct Rpc<'a> {
    app: &'a Application,
    auth: A2aSessionAuth,
    key: String,
    negotiated: bool,
    id: Value,
    headers: &'a HeaderMap,
}

impl Rpc<'_> {
    fn max_frame(&self) -> usize {
        self.app.manager.config.max_frame_bytes
    }

    fn success(&self, result: impl Serialize + Send + 'static) -> Response {
        body_frames::json_response(
            JsonRpcSuccess::new(self.id.clone(), result),
            self.max_frame(),
        )
    }

    fn error(&self, code: i64, message: &'static str) -> Response {
        body_frames::json_response(
            JsonRpcErrorResponse::new(self.id.clone(), code, message),
            self.max_frame(),
        )
    }

    fn invalid(&self, message: &'static str) -> Response {
        self.error(ERR_INVALID_PARAMS, message)
    }

    fn failure(&self, error: WireError, correlation: Option<Value>) -> Response {
        match error.code.as_str() {
            "unauthenticated" | "permission_denied" => not_found().into_response(),
            "not_found" => self.error(ERR_TASK_NOT_FOUND, "Task not found"),
            "operation_not_found" if self.negotiated => {
                self.error(-32041, "operation_not_observed")
            }
            "operation_not_found" => self.error(ERR_TASK_NOT_FOUND, "Task not found"),
            "operation_conflict" if self.negotiated => self.error(-32042, "operation_conflict"),
            "operation_conflict" => self.invalid("Operation does not match the original input"),
            "dialogue_not_ready" if self.negotiated => self.error(-32043, "dialogue_not_ready"),
            "outcome_unknown" if self.negotiated => {
                let mut response =
                    JsonRpcErrorResponse::new(self.id.clone(), -32044, "outcome_uncertain");
                response.error.data = correlation;
                body_frames::json_response(response, self.max_frame())
            }
            "outcome_unknown" => self.error(
                ERR_INTERNAL,
                "Outcome uncertain. Observe the original operation before retrying",
            ),
            "capacity" => self.error(ERR_INTERNAL, "External dialogue reader capacity reached"),
            "closed" => self.error(ERR_INTERNAL, "Server is shutting down"),
            "storage_unavailable" => {
                self.error(ERR_INTERNAL, "External dialogue storage unavailable")
            }
            "invalid_request" | "invalid_params" => {
                self.invalid("External input could not be admitted")
            }
            _ => self.error(ERR_INTERNAL, "External dialogue operation failed"),
        }
    }

    async fn dispatch(&mut self, body: Body) -> Response {
        let bytes = match to_bytes(body, REQUEST_BYTES).await {
            Ok(bytes) => bytes,
            Err(_) => {
                return self.error(
                    ERR_INVALID_REQUEST,
                    "Cannot read request within 65536 bytes",
                );
            }
        };
        let mut envelope = match serde_json::from_slice::<Unique>(&bytes) {
            Ok(Unique(Value::Object(obj))) => obj,
            Err(error) if error.is_syntax() || error.is_eof() => {
                return self.error(ERR_PARSE, "Parse error");
            }
            _ => {
                return self.error(
                    ERR_INVALID_REQUEST,
                    "Expected one JSON-RPC object with unique fields",
                );
            }
        };
        let id = envelope.remove("id").unwrap_or_default();
        if !(id.is_i64()
            || id.is_u64()
            || id
                .as_str()
                .is_some_and(|s| (1..=128).contains(&s.len()) && !s.chars().any(char::is_control)))
        {
            return self.error(
                ERR_INVALID_REQUEST,
                "Expected a bounded string or integer request id",
            );
        }
        self.id = id;
        let Some(Value::String(method)) = envelope.remove("method") else {
            return self.error(ERR_INVALID_REQUEST, "Expected a method name");
        };
        let params = envelope.remove("params").unwrap_or_default();
        if envelope.remove("jsonrpc") != Some(json!("2.0"))
            || !envelope.is_empty()
            || method.is_empty()
        {
            return self.error(ERR_INVALID_REQUEST, "Invalid JSON-RPC 2.0 envelope");
        }
        if matches!(method.as_str(), OBSERVE | CLOSE) && !self.negotiated {
            return self.error(ERR_METHOD_NOT_FOUND, "Method not found");
        }
        if self.headers.contains_key("last-event-id") && method != "tasks/resubscribe" {
            return self.invalid("Last-Event-ID requires tasks/resubscribe");
        }
        if self.headers.contains_key("idempotency-key")
            && !matches!(method.as_str(), "message/send" | "message/stream")
        {
            return self.invalid("Idempotency-Key is only valid when sending a message");
        }
        match method.as_str() {
            "message/send" | "message/stream" => {
                self.send(params, method == "message/stream").await
            }
            "tasks/get" | "tasks/resubscribe" | "tasks/cancel" | CLOSE => {
                self.task(&method, params).await
            }
            OBSERVE => self.operation(params).await,
            "tasks/pushNotificationConfig/set"
            | "tasks/pushNotificationConfig/get"
            | "tasks/pushNotificationConfig/list"
            | "tasks/pushNotificationConfig/delete" => {
                self.error(ERR_PUSH_NOT_SUPPORTED, "Push notifications are unsupported")
            }
            "agent/getAuthenticatedExtendedCard" => {
                self.error(ERR_UNSUPPORTED_OPERATION, "Extended Card unavailable")
            }
            _ => self.error(ERR_METHOD_NOT_FOUND, "Method not found"),
        }
    }

    async fn operation(&self, params: Value) -> Response {
        let Some(obj) = params.as_object().filter(|fields| fields.len() == 1) else {
            return self.invalid("Provide exactly one operationId or messageId");
        };
        let (operation, derived) = if let Some(id) = obj
            .get("operationId")
            .and_then(Value::as_str)
            .filter(|s| idempotency::canonical(s))
        {
            (id.to_owned(), None)
        } else if let Some(id) = obj
            .get("messageId")
            .and_then(Value::as_str)
            .filter(|s| idempotency::valid_message_id(s))
        {
            let Some(witness) = &self.auth.witness else {
                return self.error(-32041, "operation_not_observed");
            };
            (
                idempotency::derived(&self.auth.session_id, witness, id),
                Some(id),
            )
        } else {
            return self.invalid("Expected a canonical operationId or original messageId");
        };
        let _permit = match self.app.manager.reserve_external_reader() {
            Ok(permit) => permit,
            Err(error) => return self.failure(error, None),
        };
        self.app
            .manager
            .observe_external_operation(&self.auth, &self.key, &operation, derived, |snapshot| {
                let (state, reason, _) = map_state(&snapshot);
                self.success(json!({
                    "operationId": snapshot.operation_id,
                    "admission": if snapshot.consumed { "consumed" } else { "queued" },
                    "taskId": snapshot.dialogue_id, "contextId": self.auth.session_id,
                    "state": snapshot.dialogue_id.as_ref().map(|_| state), "reason": reason,
                }))
            })
            .await
            .unwrap_or_else(|error| self.failure(error, None))
    }

    async fn task(&self, method: &str, params: Value) -> Response {
        let alias = match method {
            CLOSE => params
                .as_object()
                .filter(|fields| fields.len() == 1)
                .and_then(|obj| obj.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            "tasks/get" => serde_json::from_value::<TaskQueryParams>(params)
                .ok()
                .map(|query| query.id),
            _ => serde_json::from_value::<TaskIdParams>(params)
                .ok()
                .map(|query| query.id),
        };
        let Some(alias) = alias.filter(|s| {
            s.len() == 8
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }) else {
            return self.invalid("Expected a Session-scoped lowercase eight-hex Task id");
        };
        if method == "tasks/cancel" {
            return self.error(ERR_TASK_NOT_CANCELABLE, "Task cancellation unsupported");
        }
        if method == CLOSE {
            return match self
                .app
                .manager
                .close_external_dialogue_by_bearer(
                    self.auth.clone(),
                    self.key.clone(),
                    alias.clone(),
                )
                .await
            {
                Ok(snapshot) => {
                    let (state, reason, _) = map_state(&snapshot);
                    self.success(json!({"id": alias, "contextId":self.auth.session_id,"state":state,"reason":reason,"closed":true}))
                }
                Err(error) => self.failure(error, Some(json!({"taskId": alias}))),
            };
        }
        let permit = match self.app.manager.reserve_external_reader() {
            Ok(permit) => permit,
            Err(error) => return self.failure(error, None),
        };
        let reader = self.app.manager.pinned_reply_reader(
            self.auth.clone(),
            self.key.clone(),
            alias,
            None,
            permit,
        );
        if method == "tasks/resubscribe" {
            self.stream(reader).await
        } else {
            self.snapshot(reader, false).await
        }
    }

    async fn send(&mut self, params: Value, stream: bool) -> Response {
        let message = match input::parse(params, &self.auth.session_id, self.headers) {
            Ok(msg) => msg,
            Err((code, reason)) => return self.error(code, reason),
        };
        if stream
            && self.negotiated
            && !sse::initial_fits(
                &self.auth.session_id,
                &self.id,
                message.binding.correlation(),
                self.max_frame(),
            )
        {
            return self.invalid("The initial Task exceeds the stream frame budget");
        }
        let manager = &self.app.manager;
        let permit = match manager.reserve_submission_reader().await {
            Ok(permit) => permit,
            Err(error) => return self.failure(error, None),
        };
        if let Err(error) = manager
            .witness_for_submission(&mut self.auth, &self.key, message.explicit.as_deref())
            .await
        {
            return self.failure(error, None);
        }
        let Some(witness) = &self.auth.witness else {
            return not_found().into_response();
        };
        let operation = message.explicit.unwrap_or_else(|| {
            idempotency::derived(
                &self.auth.session_id,
                witness,
                message.binding.correlation(),
            )
        });
        let result = manager
            .submit_bound_external(
                self.auth.clone(),
                self.key.clone(),
                operation.clone(),
                message.body,
                message.binding,
            )
            .await;
        let receipt = match result {
            Ok(receipt) => receipt,
            Err(error) => return self.failure(error, Some(json!({"operationId": operation}))),
        };
        let reader = manager.pinned_reply_reader(
            self.auth.clone(),
            self.key.clone(),
            receipt.dialogue_id,
            Some(operation),
            permit,
        );
        if stream {
            self.stream(reader).await
        } else {
            self.snapshot(reader, message.blocking).await
        }
    }

    async fn stream(&self, reader: ReplyReader) -> Response {
        let cursor = single(self.headers, "last-event-id");
        if self.headers.contains_key("last-event-id") && cursor.is_none() {
            return self.invalid("Expected a single Last-Event-ID");
        }
        let start = reader
            .observe(|snapshot| {
                let position = sse::Cursor::after(cursor, &snapshot)?;
                sse::encode_frame(
                    &self.auth.session_id,
                    &reader.dialogue_id,
                    &self.id,
                    &snapshot,
                    position,
                    self.max_frame(),
                    self.negotiated,
                )
                .map_err(|_| "The event exceeds the stream frame budget")?;
                Ok(position)
            })
            .await;
        match start {
            Ok(Ok(position)) => sse::stream_response(
                self.app,
                self.auth.session_id.clone(),
                self.negotiated,
                self.id.clone(),
                reader,
                position,
            ),
            Ok(Err(reason)) => self.invalid(reason),
            Err(error) => self.failure(error, None),
        }
    }

    async fn snapshot(&self, reader: ReplyReader, blocking: bool) -> Response {
        let deadline = tokio::time::Instant::now() + BLOCKING_TIMEOUT;
        let stop = reader.stop();
        loop {
            let observed = reader
                .observe(|snapshot: ReplySnapshot| {
                    if blocking && !map_state(&snapshot).2 && tokio::time::Instant::now() < deadline
                    {
                        return None;
                    }
                    // A bounded snapshot has an explicit recovery path for larger dialogues.
                    let chunks = snapshot.reply.as_ref().map_or(&[][..], |r| r.chunks());
                    let mut task = task_header(
                        &self.auth.session_id,
                        &reader.dialogue_id,
                        &snapshot,
                        self.negotiated,
                    );
                    task.status = task_status(&snapshot);
                    let Ok(header) =
                        serde_json::to_vec(&JsonRpcSuccess::new(self.id.clone(), &task))
                    else {
                        return Some(self.error(ERR_INTERNAL, "Cannot encode the Task header"));
                    };
                    let mut budget = SNAPSHOT_BYTES.saturating_sub(header.len());
                    for chunk in chunks {
                        let Ok(empty) =
                            serde_json::to_vec(&chunk_to_artifact(chunk, String::new()))
                        else {
                            return Some(
                                self.error(ERR_INTERNAL, "Cannot encode the reply artifact"),
                            );
                        };
                        let overhead = empty.len() + usize::from(!task.artifacts.is_empty());
                        let text = chunk.message();
                        let (prefix, used) =
                            body_frames::json_string_measure(text, budget.saturating_sub(overhead));
                        if prefix < text.len() || overhead > budget {
                            return Some(
                                self.error(
                                    ERR_INTERNAL,
                                    "Snapshot too large. Use tasks/resubscribe",
                                ),
                            );
                        }
                        budget -= overhead + used;
                        task.artifacts
                            .push(chunk_to_artifact(chunk, text.to_owned()));
                    }
                    Some(self.success(task))
                })
                .await;
            match observed {
                Ok(Some(response)) => return response,
                Err(error) => return self.failure(error, None),
                Ok(None) => {}
            }
            tokio::select! {
                _ = stop.cancelled() => return self.error(ERR_INTERNAL, "Server is shutting down"),
                _ = tokio::time::sleep_until(deadline.min(tokio::time::Instant::now() + BLOCKING_POLL)) => (),
            }
        }
    }
}
