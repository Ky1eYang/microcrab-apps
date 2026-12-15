//! OpenAI-compatible response formatting for the stateless relay.
use super::{Call, Failure, usage};
use crate::route::body_frames::json_string_prefix;
use axum::{body::Bytes, http::StatusCode};
use microcrab_protocol::Response;
use microcrab_generate_transport::ModelEvent;
use serde::Serialize;
use serde_json::{Value, json};
use std::io::{self, Write};
use tokio::sync::mpsc;

pub(super) fn write_completion(
    writer: &mut dyn Write,
    id: &str,
    model: &str,
    created: u64,
    result: Response,
) -> io::Result<()> {
    writer.write_all(br#"{"object":"chat.completion","id":"#)?;
    write_value(writer, id)?;
    writer.write_all(br#", "model":"#)?;
    write_value(writer, model)?;
    writer.write_all(br#", "created":"#)?;
    write_value(writer, &created)?;
    writer.write_all(
        br#", "choices":[{"index":0,"finish_reason":null,"message":{"role":"assistant","content":"#,
    )?;
    write_value(writer, &result.content)?;
    if !result.tool_calls.is_empty() {
        writer.write_all(br#", "tool_calls":["#)?;
        for (index, call) in result.tool_calls.into_iter().enumerate() {
            if index != 0 {
                writer.write_all(b",")?;
            }
            writer.write_all(br#"{"type":"function","id":"#)?;
            write_value(writer, &call.id)?;
            writer.write_all(br#", "function":{"name":"#)?;
            write_value(writer, &call.name)?;
            writer.write_all(br#", "arguments":""#)?;
            // Chat Completions represents function arguments as a JSON string containing JSON.
            // Escape the inner serializer's writes as they arrive, without building that string.
            write_value(
                &mut JsonString {
                    writer: &mut *writer,
                },
                &call.arguments,
            )?;
            writer.write_all(br#""}}"#)?;
        }
        writer.write_all(b"]")?;
    }
    writer.write_all(br#"}}],"usage":"#)?;
    write_value(writer, &usage(&result.usage))?;
    writer.write_all(b"}")
}

fn write_value(writer: &mut dyn Write, value: &(impl Serialize + ?Sized)) -> io::Result<()> {
    serde_json::to_writer(writer, value).map_err(io::Error::from)
}

struct JsonString<'a> {
    writer: &'a mut dyn Write,
}

impl Write for JsonString<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // Compact serde_json output escapes control bytes in each JSON string itself.
        let mut start = 0;
        for (index, byte) in bytes.iter().enumerate() {
            if matches!(*byte, b'"' | b'\\') {
                self.writer.write_all(&bytes[start..index])?;
                self.writer.write_all(&[b'\\', *byte])?;
                start = index + 1;
            }
        }
        self.writer.write_all(&bytes[start..])?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

const EVENT_PREFIX: &[u8] = b"data: ";
const EVENT_SUFFIX: &[u8] = b"\n\n";
const EVENT_OVERHEAD: usize = EVENT_PREFIX.len() + EVENT_SUFFIX.len();

pub(super) struct Stream<'a> {
    call: &'a Call,
    sender: &'a mpsc::Sender<Bytes>,
}

impl<'a> Stream<'a> {
    pub(super) fn new(call: &'a Call, sender: &'a mpsc::Sender<Bytes>) -> Self {
        Self { call, sender }
    }

    pub(super) async fn start(&self) -> Result<(), Failure> {
        self.json(self.delta(json!({"role":"assistant"}))).await
    }

    pub(super) async fn emit(&self, event: ModelEvent) -> Result<(), Failure> {
        match event {
            ModelEvent::TextDelta { text } => {
                self.fragments(&text, |text| self.delta(json!({"content":text})))
                    .await
            }
            ModelEvent::ToolCallDelta {
                index,
                id,
                name,
                arguments,
            } => {
                // ID, type and function name are emitted together once. Only the arguments
                // string uses continuation deltas on that same tool-call index.
                let mut first = json!({"index":index,"function":{"arguments":""}});
                if let Some(id) = id {
                    first["id"] = json!(id);
                    first["type"] = json!("function");
                }
                if let Some(name) = name {
                    first["function"]["name"] = json!(name);
                }
                let empty = self.delta(json!({"tool_calls":[&first]})).to_string();
                let length = json_string_prefix(&arguments, self.payload_budget(empty.len()));
                let (prefix, remaining) = arguments.split_at(length);
                first["function"]["arguments"] = json!(prefix);
                self.json(self.delta(json!({"tool_calls":[first]}))).await?;
                if !remaining.is_empty() {
                    self.fragments(remaining, |arguments| {
                        self.delta(json!({"tool_calls":[{"index":index,"function":{"arguments":arguments}}]}))
                    }).await?;
                }
                Ok(())
            }
            ModelEvent::ReasoningDelta { .. } | ModelEvent::Finished { .. } => Ok(()),
        }
    }

    fn delta(&self, delta: Value) -> Value {
        json!({
            "id": self.call.id,
            "object": "chat.completion.chunk",
            "created": self.call.created,
            "model": self.call.route_id,
            "choices": [{"index":0,"delta":delta,"finish_reason":null}],
        })
    }

    async fn fragments(
        &self,
        mut remaining: &str,
        event: impl Fn(&str) -> Value,
    ) -> Result<(), Failure> {
        let empty = event("").to_string();
        let limit = self.payload_budget(empty.len());
        if remaining.is_empty() {
            return self.send(empty.as_bytes()).await;
        }
        while !remaining.is_empty() {
            let length = json_string_prefix(remaining, limit);
            if length == 0 {
                return Err(unframeable());
            }
            let (prefix, rest) = remaining.split_at(length);
            self.json(event(prefix)).await?;
            remaining = rest;
        }
        Ok(())
    }

    fn payload_budget(&self, encoded_empty_event: usize) -> usize {
        self.call
            .max_frame_bytes
            .saturating_sub(encoded_empty_event + EVENT_OVERHEAD)
    }

    pub(super) async fn finish(&self, result: Result<Response, Failure>) -> Result<(), Failure> {
        match result {
            Ok(response) => {
                if self.call.include_usage
                    && let Some(usage) = usage(&response.usage)
                {
                    self.json(json!({
                        "id": self.call.id,
                        "object": "chat.completion.chunk",
                        "created": self.call.created,
                        "model": self.call.route_id,
                        "choices": [],
                        "usage": usage,
                    }))
                    .await?;
                }
                self.send(b"[DONE]").await
            }
            Err(failure) => self.json(failure.value()).await,
        }
    }

    pub(super) async fn json(&self, value: Value) -> Result<(), Failure> {
        self.send(value.to_string().as_bytes()).await
    }

    async fn send(&self, data: &[u8]) -> Result<(), Failure> {
        let size = data.len() + EVENT_OVERHEAD;
        if size > self.call.max_frame_bytes {
            return Err(unframeable());
        }
        let mut frame = Vec::with_capacity(size);
        frame.extend_from_slice(EVENT_PREFIX);
        frame.extend_from_slice(data);
        frame.extend_from_slice(EVENT_SUFFIX);
        self.sender.send(Bytes::from(frame)).await.map_err(|_| {
            Failure::new(
                StatusCode::BAD_GATEWAY,
                "client_closed",
                "Client closed the response",
            )
        })
    }
}

fn unframeable() -> Failure {
    Failure::new(
        StatusCode::BAD_GATEWAY,
        "relay_frame_encoding",
        "A required OpenAI streaming field cannot fit in a Server frame",
    )
}
