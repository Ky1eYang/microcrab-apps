//! Application WebSocket text framing. Each direction has one active JSON transfer.
use crate::config::MIN_FRAME_BYTES;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const VERSION: u16 = 2;
const TYPE: &str = "wire.part";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Part<'a> {
    v: u16,
    #[serde(rename = "type", borrow)]
    kind: std::borrow::Cow<'a, str>,
    index: usize,
    last: bool,
    #[serde(borrow)]
    text: std::borrow::Cow<'a, str>,
}

impl<'a> Part<'a> {
    fn new(index: usize, last: bool, text: &'a str) -> Self {
        Self {
            v: VERSION,
            kind: TYPE.into(),
            index,
            last,
            text: text.into(),
        }
    }

    fn encode(&self) -> String {
        // Every member is a primitive with a valid JSON representation.
        serde_json::to_string(self).expect("serialize primitive wire.part fields")
    }
}

/// The writer owns one serialized logical body and allocates one frame at a time.
/// A body that fits is moved directly to the sink with its original bytes.
pub(super) struct FrameEncoder {
    body: String,
    cap: usize,
    offset: usize,
    index: usize,
}

impl FrameEncoder {
    pub(super) fn new(body: String, cap: usize) -> Result<Self, FragmentError> {
        if cap < MIN_FRAME_BYTES {
            return Err(FragmentError::InvalidCap);
        }
        Ok(Self {
            body,
            cap,
            offset: 0,
            index: 0,
        })
    }
}

impl Iterator for FrameEncoder {
    type Item = String;

    fn next(&mut self) -> Option<String> {
        let remaining = self.body.get(self.offset..)?;
        if remaining.is_empty() {
            return None;
        }
        if self.offset == 0 && remaining.len() <= self.cap {
            return Some(std::mem::take(&mut self.body));
        }

        // `false` is one byte longer than `true`. Account for the exact envelope
        // at this index, then charge the same escapes used by serde_json.
        let mut budget = self.cap - Part::new(self.index, false, "").encode().len();
        let mut len = 0;
        for character in remaining.chars() {
            let width = match character {
                '"' | '\\' | '\u{08}' | '\t' | '\n' | '\u{0c}' | '\r' => 2,
                '\0'..='\u{1f}' => 6,
                character => character.len_utf8(),
            };
            if width > budget {
                break;
            }
            budget -= width;
            len += character.len_utf8();
        }
        // The configured minimum fits the widest possible index and escape.
        debug_assert!(len > 0);
        let last = len == remaining.len();
        let frame = Part::new(self.index, last, &remaining[..len]).encode();
        debug_assert!(frame.len() <= self.cap);
        self.offset += len;
        if !last {
            self.index += 1;
        }
        Some(frame)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FragmentError {
    InvalidCap,
    FrameTooLarge,
    MalformedJson,
    InvalidPart,
    UnexpectedIndex,
    InterleavedMessage,
    InvalidLogicalJson,
    NestedPart,
}

impl FragmentError {
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::InvalidCap => "invalid_frame_configuration",
            Self::FrameTooLarge => "frame_too_large",
            Self::MalformedJson => "invalid_command",
            _ => "invalid_frame",
        }
    }

    pub(super) fn message(self) -> &'static str {
        match self {
            Self::InvalidCap => "WebSocket frame configuration cannot carry fragments",
            Self::FrameTooLarge => "WebSocket message exceeds max_frame_bytes",
            Self::MalformedJson => "Expected native JSON command",
            Self::InvalidPart => "Invalid WebSocket fragment envelope",
            Self::UnexpectedIndex => "Unexpected WebSocket fragment index",
            Self::InterleavedMessage => "WebSocket fragment transfer was interrupted by a message",
            Self::InvalidLogicalJson => "WebSocket fragments did not contain valid JSON",
            Self::NestedPart => "WebSocket fragments cannot contain another fragment envelope",
        }
    }
}

#[derive(Default)]
pub(super) struct FragmentDecoder {
    pending: Option<Pending>,
}

#[derive(Default)]
struct Pending {
    body: String,
    next_index: usize,
}

impl FragmentDecoder {
    pub(super) fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn push(&mut self, text: &str, cap: usize) -> Result<Option<Value>, FragmentError> {
        check_frame_bytes(text, cap)?;
        let value = serde_json::from_str(text).map_err(|_| FragmentError::MalformedJson)?;
        self.push_parsed(text, value, cap)
    }

    /// The global reader already parsed the physical message to recognize the
    /// independent Conversation Host lane. Only application JSON reaches here.
    pub(super) fn push_parsed(
        &mut self,
        text: &str,
        value: Value,
        cap: usize,
    ) -> Result<Option<Value>, FragmentError> {
        check_frame_bytes(text, cap)?;
        if !is_part(&value) {
            if self.is_pending() {
                return Err(FragmentError::InterleavedMessage);
            }
            return Ok(Some(value));
        }
        // Decode the original frame so serde catches duplicate envelope fields.
        let part: Part<'_> = serde_json::from_str(text).map_err(|_| FragmentError::InvalidPart)?;
        if part.v != VERSION || part.kind != TYPE || part.text.is_empty() {
            return Err(FragmentError::InvalidPart);
        }
        let pending = self.pending.get_or_insert_with(Pending::default);
        if part.index != pending.next_index {
            return Err(FragmentError::UnexpectedIndex);
        }
        pending.body.push_str(&part.text);
        if !part.last {
            pending.next_index = part
                .index
                .checked_add(1)
                .ok_or(FragmentError::UnexpectedIndex)?;
            return Ok(None);
        }
        let body = std::mem::take(&mut pending.body);
        self.pending = None;
        let logical = serde_json::from_str(&body).map_err(|_| FragmentError::InvalidLogicalJson)?;
        if is_part(&logical) {
            return Err(FragmentError::NestedPart);
        }
        Ok(Some(logical))
    }
}

fn check_frame_bytes(text: &str, cap: usize) -> Result<(), FragmentError> {
    if text.len() > cap {
        return Err(FragmentError::FrameTooLarge);
    }
    Ok(())
}

fn is_part(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some(TYPE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_boundary_uses_original_json_and_large_items_round_trip() {
        let cap = MIN_FRAME_BYTES;
        let plain = format!("{{\"text\":\"{}\"}}", "x".repeat(cap - 11));
        assert_eq!(plain.len(), cap);
        let mut frames = FrameEncoder::new(plain.clone(), cap).unwrap();
        assert_eq!(frames.next(), Some(plain));
        assert_eq!(frames.next(), None);

        let logical = json!({
            "type": "subscribed",
            "sequence": 0,
            "pending": "🦀界\"\\\n\u{1f}".repeat(16_384),
        });
        let body = logical.to_string();
        let mut count = 0;
        let mut decoder = FragmentDecoder::default();
        let mut restored = None;
        for (index, frame) in FrameEncoder::new(body, cap).unwrap().enumerate() {
            assert!(frame.len() <= cap);
            let part: Value = serde_json::from_str(&frame).unwrap();
            assert_eq!(part["index"], index);
            assert_eq!(part["type"], TYPE);
            assert!(restored.is_none());
            restored = decoder.push(&frame, cap).unwrap();
            assert_eq!(part["last"].as_bool().unwrap(), restored.is_some());
            assert_eq!(decoder.is_pending(), restored.is_none());
            count += 1;
        }
        assert!(count > 100);
        assert_eq!(restored, Some(logical));
    }

    #[test]
    fn malformed_incomplete_and_interleaved_transfers_are_rejected() {
        let cap = MIN_FRAME_BYTES;
        for invalid in [
            r#"{"v":1,"type":"wire.part","index":0,"last":true,"text":"{}"}"#,
            r#"{"v":2,"type":"wire.part","index":-1,"last":true,"text":"{}"}"#,
            r#"{"v":2,"type":"wire.part","index":0,"last":true,"text":""}"#,
            r#"{"v":2,"type":"wire.part","index":0,"last":true,"text":"{}","extra":0}"#,
            r#"{"v":2,"type":"wire.part","index":0,"index":0,"last":true,"text":"{}"}"#,
        ] {
            assert_eq!(
                FragmentDecoder::default().push(invalid, cap),
                Err(FragmentError::InvalidPart)
            );
        }
        assert_eq!(
            FragmentDecoder::default().push(&Part::new(1, true, "{}").encode(), cap),
            Err(FragmentError::UnexpectedIndex)
        );
        assert_eq!(
            FragmentDecoder::default().push(&Part::new(0, true, "{").encode(), cap),
            Err(FragmentError::InvalidLogicalJson)
        );
        let nested = Part::new(0, true, "{}").encode();
        assert_eq!(
            FragmentDecoder::default().push(&Part::new(0, true, &nested).encode(), cap),
            Err(FragmentError::NestedPart)
        );
        let mut decoder = FragmentDecoder::default();
        assert_eq!(
            decoder.push(&Part::new(0, false, "{").encode(), cap),
            Ok(None)
        );
        assert!(decoder.is_pending());
        assert_eq!(
            decoder.push("{}", cap),
            Err(FragmentError::InterleavedMessage)
        );
        assert_eq!(
            decoder.push(&Part::new(2, true, "}").encode(), cap),
            Err(FragmentError::UnexpectedIndex)
        );
        assert_eq!(
            FragmentDecoder::default().push(&"é".repeat(cap), cap),
            Err(FragmentError::FrameTooLarge)
        );
        assert_eq!(
            decoder.push(&Part::new(1, true, "}").encode(), cap),
            Ok(Some(json!({})))
        );
        assert!(!decoder.is_pending());
    }
}
