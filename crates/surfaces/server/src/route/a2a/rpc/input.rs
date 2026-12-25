//! Canonicalize only the model-facing join. The admission remembers exact part boundaries.
use super::*;
use microcrab_session::state::communication::inbox::ExternalInputBinding;

pub(super) struct ValidatedMessage {
    pub(super) binding: ExternalInputBinding,
    pub(super) body: String,
    pub(super) explicit: Option<String>,
    pub(super) blocking: bool,
}

pub(super) fn parse(
    params: Value,
    session: &str,
    headers: &HeaderMap,
) -> Result<ValidatedMessage, (i64, &'static str)> {
    let MessageSendParams {
        message,
        configuration,
        ..
    } = serde_json::from_value(params)
        .map_err(|_| (ERR_INVALID_PARAMS, "Invalid MessageSendParams"))?;
    if message.kind != "message"
        || message.role != "user"
        || !idempotency::valid_message_id(&message.message_id)
    {
        return Err((
            ERR_INVALID_PARAMS,
            "Expected a user message with a bounded messageId",
        ));
    }
    if message.task_id.is_some() {
        return Err((
            ERR_UNSUPPORTED_OPERATION,
            "Sending to an existing Task is unsupported",
        ));
    }
    if message
        .context_id
        .as_deref()
        .is_some_and(|id| id != session)
    {
        return Err((
            ERR_INVALID_PARAMS,
            "contextId must match the selected Session",
        ));
    }
    if configuration.push_notification_config.is_some() {
        return Err((ERR_PUSH_NOT_SUPPORTED, "Push notifications are unsupported"));
    }
    if let Some(modes) = configuration.accepted_output_modes
        && !modes.is_empty()
        && !modes.iter().any(|mode| {
            mode.eq_ignore_ascii_case("text/plain")
                || mode.eq_ignore_ascii_case("text/*")
                || mode == "*/*"
        })
    {
        return Err((ERR_CONTENT_TYPE_NOT_SUPPORTED, "Expected text/plain output"));
    }
    if message.parts.is_empty() {
        return Err((
            ERR_CONTENT_TYPE_NOT_SUPPORTED,
            "At least one text part is required",
        ));
    }
    if message.parts.len() > 128 {
        return Err((ERR_INVALID_PARAMS, "Expected one to 128 text parts"));
    }
    let mut parts = Vec::with_capacity(message.parts.len());
    for part in message.parts {
        if part
            .get("kind")
            .and_then(Value::as_str)
            .is_some_and(|kind| kind != "text")
        {
            return Err((
                ERR_CONTENT_TYPE_NOT_SUPPORTED,
                "Only text parts are supported",
            ));
        }
        let text: IncomingText =
            serde_json::from_value(part).map_err(|_| (ERR_INVALID_PARAMS, "Invalid text part"))?;
        parts.push(text.text);
    }
    let body = parts.join("\n");
    if body.len() > 8192 || body.trim().is_empty() {
        return Err((
            ERR_INVALID_PARAMS,
            "Expected nonblank text within 8192 UTF-8 bytes",
        ));
    }
    let explicit = if headers.contains_key("idempotency-key") {
        Some(
            single(headers, "idempotency-key")
                .filter(|id| idempotency::canonical(id))
                .ok_or((
                    ERR_INVALID_PARAMS,
                    "Expected one canonical UUID Idempotency-Key",
                ))?
                .to_owned(),
        )
    } else {
        None
    };
    let binding = idempotency::binding(explicit.is_some(), message.message_id, &parts)
        .map_err(|_| (ERR_INVALID_PARAMS, "Invalid external message binding"))?;
    Ok(ValidatedMessage {
        binding,
        body,
        explicit,
        blocking: configuration.blocking,
    })
}
