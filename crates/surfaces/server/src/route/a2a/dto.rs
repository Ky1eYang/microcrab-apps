//! Strict A2A v0.3.0 (JSON-RPC 2.0) data transfer objects and state/error mapping.
use crate::manager::external_inbox::reply::ReplySnapshot;
use microcrab_session::state::communication::reply::{DialogueReplyChunk, DialogueTerminalReason};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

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
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AgentSkill {
    pub(super) id: &'static str,
    pub(super) name: &'static str,
    pub(super) description: &'static str,
    pub(super) tags: Vec<&'static str>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MessageSendParams {
    pub(super) message: IncomingMessage,
    #[serde(default)]
    pub(super) configuration: Option<MessageSendConfiguration>,
    #[serde(default)]
    pub(super) _metadata: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MessageSendConfiguration {
    #[serde(default)]
    pub(super) accepted_output_modes: Option<Vec<String>>,
    #[serde(default)]
    pub(super) blocking: Option<bool>,
    #[serde(default)]
    pub(super) push_notification_config: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct IncomingMessage {
    #[serde(default)]
    pub(super) kind: Option<String>,
    pub(super) role: String,
    pub(super) parts: Vec<Value>,
    pub(super) message_id: String,
    #[serde(default)]
    pub(super) task_id: Option<String>,
    #[serde(default)]
    pub(super) context_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TaskQueryParams {
    pub(super) id: String,
    #[serde(default)]
    pub(super) _history_length: Option<u64>,
    #[serde(default)]
    pub(super) _metadata: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TaskIdParams {
    pub(super) id: String,
    #[serde(default)]
    pub(super) _metadata: Option<Value>,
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
    pub(super) timestamp: String,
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

pub(super) fn task_from_snapshot(
    session_id: &str,
    dialogue_id: &str,
    snapshot: &ReplySnapshot,
) -> Task {
    let (state, reason, is_terminal) = map_state(snapshot);
    let reply = snapshot.reply.as_ref();
    let chunks = reply.map_or(&[][..], |r| r.chunks());
    let settled_turn = reply
        .filter(|r| r.terminal().is_some())
        .map(|r| r.binding().turn().number());
    let status_meta = if is_terminal {
        Some(json!({
            "microcrab_reason": reason,
            "settled_turn": settled_turn,
            "total_chunks": chunks.len(),
        }))
    } else {
        None
    };
    let artifacts = chunks
        .iter()
        .map(|chunk| chunk_to_artifact(chunk, chunk.message().to_owned()))
        .collect();
    Task {
        kind: "task",
        id: dialogue_id.to_owned(),
        context_id: session_id.to_owned(),
        status: TaskStatus {
            state,
            timestamp: now_iso8601_utc(),
            metadata: status_meta,
        },
        artifacts,
    }
}

/// Format current wall clock as ISO-8601 UTC string (e.g. `2026-12-19T12:34:56.789Z`).
pub(super) fn now_iso8601_utc() -> String {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_unix_ms(duration.as_millis() as u64)
}

fn format_unix_ms(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let millis = ms % 1000;
    let days = secs.div_euclid(86_400);
    let day_secs = secs.rem_euclid(86_400);
    let hour = day_secs / 3600;
    let minute = (day_secs % 3600) / 60;
    let second = day_secs % 60;

    // Howard Hinnant's civil-from-days algorithm
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_unix_ms_formats_epoch_and_known_date() {
        assert_eq!(format_unix_ms(0), "1970-01-01T00:00:00.000Z");
        // 2026-12-19T00:00:00.123Z = 1797638400123 ms
        assert_eq!(
            format_unix_ms(1_797_638_400_123),
            "2026-12-19T00:00:00.123Z"
        );
    }

    #[test]
    fn text_part_and_task_serialize_with_v03_kind_and_camel_case() {
        let task = Task {
            kind: "task",
            id: "0123abcd".into(),
            context_id: "sess-1".into(),
            status: TaskStatus {
                state: "completed",
                timestamp: "2026-12-19T00:00:00.000Z".into(),
                metadata: Some(json!({ "microcrab_reason": "turn_settled" })),
            },
            artifacts: vec![Artifact {
                artifact_id: "reply-0".into(),
                parts: vec![TextPart::new("hello")],
                metadata: None,
            }],
        };
        let value = serde_json::to_value(&task).unwrap();
        assert_eq!(value["kind"], "task");
        assert_eq!(value["contextId"], "sess-1");
        assert_eq!(value["artifacts"][0]["artifactId"], "reply-0");
        assert_eq!(value["artifacts"][0]["parts"][0]["kind"], "text");
        assert_eq!(value["artifacts"][0]["parts"][0]["text"], "hello");
    }
}
