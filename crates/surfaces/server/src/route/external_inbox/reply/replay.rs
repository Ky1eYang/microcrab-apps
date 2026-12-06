//! Logical external reply positions and bounded native SSE event encoding.
use super::{Error, ReplySnapshot, status_reason};
use crate::route::body_frames::json_string_prefix;
use axum::body::Bytes;
use microcrab_session::state::communication::reply::DialogueReplyChunk;
use serde_json::json;
use std::io;

#[derive(Clone, Copy, Default)]
pub(super) struct Cursor {
    index: usize,
    offset: usize,
}

pub(super) struct Frame {
    pub(super) event: Bytes,
    pub(super) next: Cursor,
    pub(super) done: bool,
}

impl Cursor {
    pub(super) fn after(last: Option<&str>, snapshot: &ReplySnapshot) -> Result<Self, Error> {
        let Some(last) = last else {
            return Ok(Self::default());
        };
        if let Some((index, offset)) = last.split_once(':') {
            let index = decimal(index)?;
            let offset = decimal(offset)?;
            let message = chunk_at(snapshot, index)
                .map(DialogueReplyChunk::message)
                .ok_or_else(|| {
                    Error::invalid("Last-Event-ID must refer to a committed reply chunk")
                })?;
            if offset == 0 || !message.is_char_boundary(offset) {
                return Err(Error::invalid(
                    "Last-Event-ID must be a nonzero UTF-8 byte position within the committed reply chunk",
                ));
            }
            return Ok(if offset == message.len() {
                Self::next_event(index)
            } else {
                Self { index, offset }
            });
        }
        let index = decimal(last)?;
        let committed = usize::from(snapshot.consumed)
            + snapshot.reply.as_ref().map_or(0, |reply| {
                reply.chunks().len() + usize::from(reply.terminal().is_some())
            });
        if index > committed {
            return Err(Error::invalid(
                "Last-Event-ID exceeds the committed dialogue events",
            ));
        }
        Ok(Self::next_event(index))
    }

    fn next_event(index: usize) -> Self {
        Self {
            index: index + 1,
            offset: 0,
        }
    }
}

fn decimal(value: &str) -> Result<usize, Error> {
    value
        .parse::<usize>()
        .ok()
        .filter(|n| n.to_string() == value)
        .ok_or_else(|| {
            Error::invalid(
                "Last-Event-ID must use a decimal replay index or an index:byte-offset cursor",
            )
        })
}

fn chunk_at(snapshot: &ReplySnapshot, index: usize) -> Option<&DialogueReplyChunk> {
    snapshot.reply.as_ref()?.chunks().get(index.checked_sub(2)?)
}

pub(super) fn frame(
    alias: &str,
    snapshot: &ReplySnapshot,
    cursor: Cursor,
    max_frame_bytes: usize,
) -> io::Result<Option<Frame>> {
    let index = cursor.index;
    if let Some(chunk) = chunk_at(snapshot, index) {
        return chunk_frame(alias, chunk, cursor, max_frame_bytes).map(Some);
    }
    let data = if index == 0 {
        Some(("queued", json!({"dialogue_id":alias, "status":"queued"})))
    } else if index == 1 && snapshot.consumed {
        Some((
            "consumed",
            json!({"dialogue_id":alias, "status":"consumed"}),
        ))
    } else {
        snapshot.reply.as_ref().and_then(|reply| {
            reply.terminal()?;
            if index != reply.chunks().len() + 2 {
                return None;
            }
            let (status, reason) = status_reason(snapshot);
            Some(("done", json!({
                "dialogue_id": alias, "status": status, "reason": reason,
                "total_chunks": reply.chunks().len(), "settled_turn": reply.binding().turn().number(),
            })))
        })
    };
    data.map(|(name, data)| {
        Ok(Frame {
            event: event(index.to_string(), name, data.to_string(), max_frame_bytes)?,
            next: Cursor::next_event(index),
            done: name == "done",
        })
    })
    .transpose()
}

fn chunk_frame(
    alias: &str,
    chunk: &DialogueReplyChunk,
    cursor: Cursor,
    limit: usize,
) -> io::Result<Frame> {
    let index = cursor.index;
    let message = chunk.message();
    let mut data = json!({
        "dialogue_id":alias, "index":chunk.index(), "message":"",
        "is_final":chunk.is_final(), "at_ms":chunk.at_ms(),
    });
    if cursor.offset == 0 {
        let id = index.to_string();
        let overhead = encoded_size(&id, "chunk", &data.to_string());
        if limit
            .checked_sub(overhead)
            .is_some_and(|budget| json_string_prefix(message, budget) == message.len())
        {
            data["message"] = json!(message);
            return Ok(Frame {
                event: event(id, "chunk", data.to_string(), limit)?,
                next: Cursor::next_event(index),
                done: false,
            });
        }
    }
    let name = "chunk_fragment";
    data["event_index"] = json!(index);
    data["offset"] = json!(cursor.offset);
    data["end"] = json!(false);
    let end_bound = message.len().min(cursor.offset.saturating_add(limit));
    let overhead = encoded_size(&format!("{index}:{end_bound}"), name, &data.to_string());
    let remaining = message.get(cursor.offset..).ok_or_else(unframeable)?;
    let length = json_string_prefix(remaining, limit.saturating_sub(overhead));
    if length == 0 {
        return Err(unframeable());
    }
    let end = cursor.offset + length;
    let finished = end == message.len();
    data["message"] = json!(&remaining[..length]);
    data["end"] = json!(finished);
    Ok(Frame {
        event: event(format!("{index}:{end}"), name, data.to_string(), limit)?,
        next: if finished {
            Cursor::next_event(index)
        } else {
            Cursor { index, offset: end }
        },
        done: false,
    })
}

// Compact JSON escapes all real newlines. Count the complete native SSE envelope.
fn encoded_size(id: &str, name: &str, data: &str) -> usize {
    "id: \nevent: \ndata: \n\n".len() + id.len() + name.len() + data.len()
}

fn event(id: String, name: &'static str, data: String, limit: usize) -> io::Result<Bytes> {
    if encoded_size(&id, name, &data) > limit {
        return Err(unframeable());
    }
    Ok(Bytes::from(format!(
        "id: {id}\nevent: {name}\ndata: {data}\n\n"
    )))
}

fn unframeable() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "External reply SSE envelope exceeds the Server frame size",
    )
}
