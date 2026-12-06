//! Safe JSON/query diagnostics carry only closed schema categories, positions,
//! and known schema field names. Raw serde Display messages stay private.
use microcrab_protocol::application::WireError;
use serde_json::json;

pub(crate) fn json_error(
    reason: &'static str,
    source: &'static str,
    error: &serde_json::Error,
) -> WireError {
    let category = match error.classify() {
        serde_json::error::Category::Io => "io",
        serde_json::error::Category::Syntax => "syntax",
        serde_json::error::Category::Data => "data",
        serde_json::error::Category::Eof => "eof",
    };
    let facts = safe_serde_reason(&error.to_string());
    let cause = microcrab_protocol::diagnostic::json_reason(error);
    let message = format!(
        "{reason}: {cause} ({category}, line {}, column {})",
        error.line(),
        error.column()
    );
    let mut result = WireError::new("invalid_request", message);
    result.details = Some(Box::new(json!({
        "source": source, "category": category, "line": error.line(), "column": error.column(),
        "reason": facts, "cause": cause
    })));
    result
}

pub(crate) fn safe_serde_reason(message: &str) -> serde_json::Value {
    // Missing/duplicate fields are authored by derives, but custom deserializers
    // may manufacture them. Accept only this explicit server-schema vocabulary.
    const FIELDS: &[&str] = &[
        "operation_id",
        "failed_operation_id",
        "project_id",
        "conversation_id",
        "session_id",
        "name",
        "root",
        "id",
        "title",
        "expected_revision",
        "enabled",
        "expected_inbox_id",
        "item_id",
        "input",
        "parts",
        "text",
        "source",
        "type",
        "media_type",
        "data",
        "mode",
        "agent",
        "component",
        "provider_id",
        "model",
        "variant",
        "model_selection",
        "client_tools",
        "definitions",
        "parameters",
        "description",
        "permissions",
        "overrides",
        "review",
        "review_model",
        "tool",
        "resource",
        "capability",
        "action",
        "conditions",
        "arguments",
        "pointer",
        "matcher",
        "kind",
        "value",
        "direction",
        "message_id",
        "expected_checkpoint_id",
        "execution_id",
        "field",
        "cursor",
        "limit",
        "max_bytes",
        "epoch",
        "turn",
        "round",
        "lineage",
        "before_message_id",
        "after_message_id",
        "before_cursor",
        "activate_if_idle",
        "url",
        "token",
        "directory",
        "revoke",
        "relay_release",
        "browser_id",
        "workspace_id",
        "descriptor",
        "lease_generation",
        "history_lineage",
        "child_id",
        "instruction",
        "checkpoint_id",
        "pattern",
        "reply",
        "allow",
        "remember",
    ];
    // serde_path_to_error may terminate the source chain at its path wrapper.
    // Inspect its cause using closed templates, but publish only known schema
    // fields: unknown query keys are request data and must remain private.
    if let Some((field, cause)) = message.split_once(": ") {
        let mut facts = safe_serde_reason_without_path(cause, FIELDS);
        if facts["kind"] != "schema_or_encoding_mismatch" {
            if FIELDS.contains(&field) {
                facts["field"] = json!(field);
            }
            return facts;
        }
    }
    safe_serde_reason_without_path(message, FIELDS)
}

fn safe_serde_reason_without_path(message: &str, fields: &[&str]) -> serde_json::Value {
    for (prefix, kind) in [
        ("missing field `", "missing_field"),
        ("duplicate field `", "duplicate_field"),
    ] {
        if let Some(rest) = message.strip_prefix(prefix)
            && let Some((field, suffix)) = rest.split_once('`')
            && (suffix.is_empty() || suffix.starts_with(" at line "))
            && fields.contains(&field)
        {
            return json!({"kind": kind, "field": field});
        }
    }
    let syntax = message
        .rsplit_once(" at line ")
        .map_or(message, |(text, _)| text);
    let syntax_kind = match syntax {
        "key must be a string" => Some("object_key_must_be_string"),
        "expected `:`" => Some("expected_colon"),
        "expected `,` or `}`" => Some("expected_comma_or_object_end"),
        "expected `,` or `]`" => Some("expected_comma_or_array_end"),
        "expected value" => Some("expected_value"),
        "trailing characters" => Some("trailing_characters"),
        "trailing comma" => Some("trailing_comma"),
        "invalid escape" => Some("invalid_escape"),
        "invalid unicode code point" => Some("invalid_unicode_code_point"),
        "control character (\\u0000-\\u001F) found while parsing a string" => {
            Some("unescaped_control_character")
        }
        "EOF while parsing an object" => Some("incomplete_object"),
        "EOF while parsing a list" => Some("incomplete_array"),
        "EOF while parsing a string" => Some("incomplete_string"),
        "EOF while parsing a value" => Some("missing_value"),
        _ => None,
    };
    if let Some(kind) = syntax_kind {
        return json!({"kind": kind});
    }
    let kind = if message.starts_with("unknown field `") {
        "unknown_field"
    } else if message.starts_with("unknown variant `") {
        "unknown_variant"
    } else if message.starts_with("invalid type: ") {
        "invalid_type"
    } else if message.starts_with("invalid value: ") {
        "invalid_value"
    } else if message.starts_with("invalid length ") {
        "invalid_length"
    } else if message == "invalid digit found in string" {
        "expected_integer"
    } else if message == "number too large to fit in target type" {
        "integer_out_of_range"
    } else {
        "schema_or_encoding_mismatch"
    };
    // Expected types are copied only from a closed list; enum alternatives and
    // custom expectations may contain private strings and stay withheld.
    let expected = message.rsplit_once(", expected ").and_then(|(_, value)| {
        let value = value.split(" at line ").next().unwrap_or(value);
        [
            "a string",
            "a boolean",
            "a sequence",
            "a map",
            "u64",
            "u32",
            "u16",
            "u8",
            "usize",
            "i64",
            "i32",
            "f64",
        ]
        .into_iter()
        .find(|expected| *expected == value)
    });
    json!({"kind": kind, "expected": expected})
}
