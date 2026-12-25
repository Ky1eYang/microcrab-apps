//! Strict A2A v0.3.0 (JSON-RPC 2.0) data transfer objects and state/error mapping.
use crate::manager::external_inbox::reply::ReplySnapshot;
use microcrab_session::state::communication::reply::{DialogueReplyChunk, DialogueTerminalReason};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

// Standard JSON-RPC 2.0 error codes
pub(super) const ERR_PARSE: i64 = -32700;
pub(super) const ERR_INVALID_REQUEST: i64 = -32600;
pub(super) const ERR_METHOD_NOT_FOUND: i64 = -32601;
pub(super) const ERR_INVALID_PARAMS: i64 = -32602;
pub(super) const ERR_INTERNAL: i64 = -32603;

// Standard A2A v0.3.0 error codes
pub(super) const ERR_TASK_NOT_FOUND: i64 = -32001;
pub(super) const ERR_TASK_NOT_CANCELABLE: i64 = -32002;
pub(super) const ERR_PUSH_NOT_SUPPORTED: i64 = -32003;
pub(super) const ERR_UNSUPPORTED_OPERATION: i64 = -32004;
pub(super) const ERR_CONTENT_TYPE_NOT_SUPPORTED: i64 = -32005;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct JsonRpcSuccess<T: Serialize> {
    pub(super) jsonrpc: &'static str,
    pub(super) id: Value,
    pub(super) result: T,
}

impl<T: Serialize> JsonRpcSuccess<T> {
    pub(super) fn new(id: Value, result: T) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct JsonRpcErrorObject {
    pub(super) code: i64,
    pub(super) message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) data: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct JsonRpcErrorResponse {
    pub(super) jsonrpc: &'static str,
    pub(super) id: Value,
    pub(super) error: JsonRpcErrorObject,
}

impl JsonRpcErrorResponse {
    pub(super) fn new(id: Value, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            error: JsonRpcErrorObject {
                code,
                message: message.into(),
                data: None,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AgentCard {
    pub(super) name: String,
    pub(super) description: String,
    pub(super) url: String,
    pub(super) version: &'static str,
    pub(super) protocol_version: &'static str,
    pub(super) preferred_transport: &'static str,
    pub(super) additional_interfaces: Vec<AgentInterface>,
    pub(super) supports_authenticated_extended_card: bool,
    pub(super) capabilities: AgentCapabilities,
    pub(super) security_schemes: Map<String, Value>,
    pub(super) security: Vec<Map<String, Value>>,
    pub(super) default_input_modes: Vec<&'static str>,
    pub(super) default_output_modes: Vec<&'static str>,
    pub(super) skills: Vec<AgentSkill>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AgentInterface {
    pub(super) url: String,
    pub(super) transport: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AgentCapabilities {
    pub(super) streaming: bool,
    pub(super) push_notifications: bool,
    pub(super) state_transition_history: bool,
    pub(super) extensions: Vec<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AgentSkill {
    pub(super) id: &'static str,
    pub(super) name: &'static str,
    pub(super) description: &'static str,
    pub(super) tags: Vec<&'static str>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct MessageSendParams {
    pub(super) message: IncomingMessage,
    #[serde(default)]
    pub(super) configuration: MessageSendConfiguration,
    #[serde(default, rename = "metadata")]
    _metadata: Map<String, Value>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct MessageSendConfiguration {
    #[serde(default, deserialize_with = "present")]
    pub(super) accepted_output_modes: Option<Vec<String>>,
    #[serde(default)]
    pub(super) blocking: bool,
    #[serde(default, rename = "historyLength")]
    _history_length: u64,
    #[serde(default, deserialize_with = "present")]
    pub(super) push_notification_config: Option<Value>,
}

/// Optional wire fields are absent or well-typed, never implicit null defaults.
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    de: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(de).map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct IncomingMessage {
    pub(super) kind: String,
    pub(super) role: String,
    pub(super) parts: Vec<Value>,
    pub(super) message_id: String,
    #[serde(default, deserialize_with = "present")]
    pub(super) task_id: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub(super) context_id: Option<String>,
    #[serde(default, rename = "metadata")]
    _metadata: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IncomingText {
    #[serde(rename = "kind")]
    _kind: String,
    pub(super) text: String,
    #[serde(default, rename = "metadata")]
    _metadata: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TaskQueryParams {
    pub(super) id: String,
    #[serde(default, rename = "historyLength")]
    _history_length: u64,
    #[serde(default, rename = "metadata")]
    _metadata: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TaskIdParams {
    pub(super) id: String,
    #[serde(default, rename = "metadata")]
    _metadata: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TextPart {
    pub(super) kind: &'static str,
    pub(super) text: String,
}

impl TextPart {
    pub(super) fn new(text: impl Into<String>) -> Self {
        Self {
            kind: "text",
            text: text.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Artifact {
    pub(super) artifact_id: String,
    pub(super) parts: Vec<TextPart>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) metadata: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TaskStatus {
    pub(super) state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) metadata: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Task {
    pub(super) kind: &'static str,
    pub(super) id: String,
    pub(super) context_id: String,
    pub(super) status: TaskStatus,
    pub(super) artifacts: Vec<Artifact>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) metadata: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TaskStatusUpdateEvent {
    pub(super) kind: &'static str,
    pub(super) task_id: String,
    pub(super) context_id: String,
    pub(super) status: TaskStatus,
    #[serde(rename = "final")]
    pub(super) is_final: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TaskArtifactUpdateEvent {
    pub(super) kind: &'static str,
    pub(super) task_id: String,
    pub(super) context_id: String,
    pub(super) artifact: Artifact,
    pub(super) append: bool,
    pub(super) last_chunk: bool,
}

/// Map internal ReplySnapshot terminal/lifecycle state to A2A v0.3.0 TaskState and microcrab_reason.
pub(super) fn map_state(snapshot: &ReplySnapshot) -> (&'static str, Option<&'static str>, bool) {
    let terminal = snapshot
        .reply
        .as_ref()
        .and_then(|record| record.terminal().map(|t| (record, t)));
    match terminal.map(|(record, t)| (record.chunks().is_empty(), t.reason())) {
        Some((true, DialogueTerminalReason::Completed)) => {
            ("completed", Some("no_reply_invoked"), true)
        }
        Some((false, DialogueTerminalReason::Completed)) => {
            ("completed", Some("turn_settled"), true)
        }
        Some((_, DialogueTerminalReason::Cancelled)) => ("canceled", Some("cancelled"), true),
        Some((_, DialogueTerminalReason::Interrupted)) => ("failed", Some("interrupted"), true),
        None if snapshot.consumed => ("working", None, false),
        None => ("submitted", None, false),
    }
}

pub(super) fn chunk_to_artifact(chunk: &DialogueReplyChunk, text: String) -> Artifact {
    Artifact {
        artifact_id: format!("reply-{}", chunk.index()),
        parts: vec![TextPart::new(text)],
        metadata: Some(json!({
            "index": chunk.index(),
            "is_final": chunk.is_final(),
            "at_ms": chunk.at_ms(),
        })),
    }
}

pub(super) fn task_status(snapshot: &ReplySnapshot) -> TaskStatus {
    let (state, reason, _) = map_state(snapshot);
    let metadata = snapshot
        .reply
        .as_ref()
        .filter(|reply| reply.terminal().is_some())
        .map(|reply| {
            json!({
                "microcrab_reason": reason,
                "settled_turn": reply.binding().turn().number(),
                "total_chunks": reply.chunks().len(),
            })
        });
    TaskStatus { state, metadata }
}

pub(super) fn submitted_task(
    session_id: &str,
    dialogue_id: &str,
    correlation: Option<(&str, &str)>,
) -> Task {
    Task {
        kind: "task",
        id: dialogue_id.to_owned(),
        context_id: session_id.to_owned(),
        status: TaskStatus {
            state: "submitted",
            metadata: None,
        },
        artifacts: vec![],
        metadata: correlation.map(|(operation, message)| {
            json!({(super::EXTENSION): {
                "operationId": operation, "messageId": message,
            }})
        }),
    }
}

pub(super) fn task_header(
    session: &str,
    alias: &str,
    snapshot: &ReplySnapshot,
    negotiated: bool,
) -> Task {
    let correlation = snapshot
        .message_id
        .as_deref()
        .filter(|_| negotiated)
        .map(|message| (snapshot.operation_id.as_str(), message));
    submitted_task(session, alias, correlation)
}
