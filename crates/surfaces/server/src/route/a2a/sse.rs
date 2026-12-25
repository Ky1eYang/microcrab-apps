//! A2A v0.3.0 JSON-RPC SSE stream encoder with byte-level UTF-8 chunk fragmentation
//! and Last-Event-ID cursor replay. Emits default SSE `message` events (no custom `event:` line).
use super::dto::{
    JsonRpcSuccess, TaskArtifactUpdateEvent, TaskStatus, TaskStatusUpdateEvent, chunk_to_artifact,
    submitted_task, task_header, task_status,
};
use crate::{
    Application,
    manager::external_inbox::reply::{ReplyReader, ReplySnapshot},
    route::body_frames::json_string_prefix,
};
use axum::{
    body::{Body, Bytes},
    http::header,
    response::{IntoResponse, Response},
};
use futures_util::stream;
use microcrab_session::state::communication::reply::DialogueReplyChunk;
use serde_json::Value;
use std::{io, time::Duration};

const POLL: Duration = Duration::from_millis(500);
const KEEP_ALIVE: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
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
    pub(super) fn after(
        last: Option<&str>,
        snapshot: &ReplySnapshot,
    ) -> Result<Self, &'static str> {
        let Some(last) = last else {
            return Ok(Self::default());
        };
        if let Some((index, offset)) = last.split_once(':') {
            let index = decimal(index)?;
            let offset = decimal(offset)?;
            let message = chunk_at(snapshot, index)
                .map(DialogueReplyChunk::message)
                .ok_or("Last-Event-ID must refer to a committed reply chunk")?;
            if offset == 0 || !message.is_char_boundary(offset) {
                return Err(
                    "Last-Event-ID must be a nonzero UTF-8 byte position within the committed reply chunk",
                );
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
            return Err("Last-Event-ID exceeds the committed dialogue events");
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

fn decimal(value: &str) -> Result<usize, &'static str> {
    value
        .parse::<usize>()
        .ok()
        .filter(|n| n.to_string() == value)
        .ok_or("Last-Event-ID must use a decimal replay index or an index:byte-offset cursor")
}

fn chunk_at(snapshot: &ReplySnapshot, index: usize) -> Option<&DialogueReplyChunk> {
    snapshot.reply.as_ref()?.chunks().get(index.checked_sub(2)?)
}

pub(super) fn stream_response(
    state: &Application,
    session_id: String,
    negotiated: bool,
    req_id: Value,
    reader: ReplyReader,
    cursor: Cursor,
) -> Response {
    let listener_guard = state
        .manager
        .register_sse_listener(&session_id, &reader.dialogue_id);
    let max_frame_bytes = state.manager.config.max_frame_bytes;
    let stream = stream::unfold(
        Some((reader, listener_guard, session_id, req_id, cursor)),
        move |state| async move {
            let (reader, guard, session_id, req_id, cursor) = state?;
            let event = next_event(
                &reader,
                &session_id,
                &req_id,
                cursor,
                max_frame_bytes,
                negotiated,
            )
            .await?;
            Some(match event {
                Ok(Some(frame)) => {
                    let next =
                        (!frame.done).then_some((reader, guard, session_id, req_id, frame.next));
                    (Ok(frame.event), next)
                }
                Ok(None) => (
                    Ok(Bytes::from_static(b": keep-alive\n\n")),
                    Some((reader, guard, session_id, req_id, cursor)),
                ),
                Err(error) => (Err(error), None),
            })
        },
    );
    (
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}

async fn next_event(
    reader: &ReplyReader,
    session_id: &str,
    req_id: &Value,
    cursor: Cursor,
    max_frame_bytes: usize,
    negotiated: bool,
) -> Option<io::Result<Option<Frame>>> {
    let stop = reader.stop();
    let keep_alive_at = tokio::time::Instant::now() + KEEP_ALIVE;
    loop {
        // Re-observe credential and session state before every event or fragment.
        let (terminal, frame) = reader
            .observe(|snapshot| {
                let terminal = snapshot
                    .reply
                    .as_ref()
                    .is_some_and(|record| record.terminal().is_some());
                let frame = encode_frame(
                    session_id,
                    &reader.dialogue_id,
                    req_id,
                    &snapshot,
                    cursor,
                    max_frame_bytes,
                    negotiated,
                );
                (terminal, frame)
            })
            .await
            .ok()?;
        match frame {
            Ok(Some(frame)) => return Some(Ok(Some(frame))),
            Err(error) => return Some(Err(error)),
            Ok(None) if terminal => return None,
            Ok(None) if tokio::time::Instant::now() >= keep_alive_at => return Some(Ok(None)),
            Ok(None) => {}
        }
        tokio::select! {
            biased;
            _ = stop.cancelled() => return None,
            _ = tokio::time::sleep_until(keep_alive_at.min(tokio::time::Instant::now() + POLL)) => (),
        }
    }
}

/// Check the exact escaped request fields before admission. Both generated IDs have fixed widths.
pub(super) fn initial_fits(session: &str, id: &Value, message_id: &str, limit: usize) -> bool {
    let uuid = uuid::Uuid::nil().to_string();
    let task = submitted_task(session, "00000000", Some((&uuid, message_id)));
    serde_json::to_string(&JsonRpcSuccess::new(id.clone(), task))
        .is_ok_and(|json| encoded_size("0", &json) <= limit)
}

pub(super) fn encode_frame(
    session_id: &str,
    dialogue_id: &str,
    req_id: &Value,
    snapshot: &ReplySnapshot,
    cursor: Cursor,
    max_frame_bytes: usize,
    negotiated: bool,
) -> io::Result<Option<Frame>> {
    let index = cursor.index;
    if let Some(chunk) = chunk_at(snapshot, index) {
        return chunk_frame(
            session_id,
            dialogue_id,
            req_id,
            chunk,
            cursor,
            max_frame_bytes,
        )
        .map(Some);
    }

    let (envelope, done) = if index == 0 {
        let task = task_header(session_id, dialogue_id, snapshot, negotiated);
        (
            serde_json::to_string(&JsonRpcSuccess::new(req_id.clone(), task)),
            false,
        )
    } else {
        let (status, is_final) =
            if index == 1 && snapshot.consumed {
                (
                    TaskStatus {
                        state: "working",
                        metadata: None,
                    },
                    false,
                )
            } else if snapshot.reply.as_ref().is_some_and(|reply| {
                reply.terminal().is_some() && index == reply.chunks().len() + 2
            }) {
                (task_status(snapshot), true)
            } else {
                return Ok(None);
            };
        let payload = TaskStatusUpdateEvent {
            kind: "status-update",
            task_id: dialogue_id.to_owned(),
            context_id: session_id.to_owned(),
            status,
            is_final,
        };
        (
            serde_json::to_string(&JsonRpcSuccess::new(req_id.clone(), payload)),
            is_final,
        )
    };
    Ok(Some(Frame {
        event: sse_event(
            index.to_string(),
            envelope.map_err(|_| unframeable())?,
            max_frame_bytes,
        )?,
        next: Cursor::next_event(index),
        done,
    }))
}

fn chunk_frame(
    session_id: &str,
    dialogue_id: &str,
    req_id: &Value,
    chunk: &DialogueReplyChunk,
    cursor: Cursor,
    limit: usize,
) -> io::Result<Frame> {
    let index = cursor.index;
    let message = chunk.message();

    // Fast path: full chunk fits in a single SSE frame when starting at offset 0.
    if cursor.offset == 0 {
        let id = index.to_string();
        let empty_payload = TaskArtifactUpdateEvent {
            kind: "artifact-update",
            task_id: dialogue_id.to_owned(),
            context_id: session_id.to_owned(),
            artifact: chunk_to_artifact(chunk, String::new()),
            append: false,
            last_chunk: true,
        };
        let empty_json =
            serde_json::to_string(&JsonRpcSuccess::new(req_id.clone(), &empty_payload))
                .map_err(|_| unframeable())?;
        let overhead = encoded_size(&id, &empty_json);
        if limit
            .checked_sub(overhead)
            .is_some_and(|budget| json_string_prefix(message, budget) == message.len())
        {
            let full_payload = TaskArtifactUpdateEvent {
                kind: "artifact-update",
                task_id: dialogue_id.to_owned(),
                context_id: session_id.to_owned(),
                artifact: chunk_to_artifact(chunk, message.to_owned()),
                append: false,
                last_chunk: true,
            };
            let full_json =
                serde_json::to_string(&JsonRpcSuccess::new(req_id.clone(), full_payload))
                    .map_err(|_| unframeable())?;
            return Ok(Frame {
                event: sse_event(id, full_json, limit)?,
                next: Cursor::next_event(index),
                done: false,
            });
        }
    }

    // Fragmented path: compute worst-case overhead (with append: false/true, lastChunk: false).
    let append = cursor.offset > 0;
    let end_bound = message.len().min(cursor.offset.saturating_add(limit));
    let worst_id = format!("{index}:{end_bound}");
    let probe_payload = TaskArtifactUpdateEvent {
        kind: "artifact-update",
        task_id: dialogue_id.to_owned(),
        context_id: session_id.to_owned(),
        artifact: chunk_to_artifact(chunk, String::new()),
        append,
        last_chunk: false, // "false" is 1 byte longer than "true"
    };
    let probe_json = serde_json::to_string(&JsonRpcSuccess::new(req_id.clone(), &probe_payload))
        .map_err(|_| unframeable())?;
    let overhead = encoded_size(&worst_id, &probe_json);
    let remaining = message.get(cursor.offset..).ok_or_else(unframeable)?;
    let length = json_string_prefix(remaining, limit.saturating_sub(overhead));
    if length == 0 {
        return Err(unframeable());
    }
    let end = cursor.offset + length;
    let finished = end == message.len();
    let frag_payload = TaskArtifactUpdateEvent {
        kind: "artifact-update",
        task_id: dialogue_id.to_owned(),
        context_id: session_id.to_owned(),
        artifact: chunk_to_artifact(chunk, remaining[..length].to_owned()),
        append,
        last_chunk: finished,
    };
    let frag_json = serde_json::to_string(&JsonRpcSuccess::new(req_id.clone(), frag_payload))
        .map_err(|_| unframeable())?;
    Ok(Frame {
        event: sse_event(format!("{index}:{end}"), frag_json, limit)?,
        next: if finished {
            Cursor::next_event(index)
        } else {
            Cursor { index, offset: end }
        },
        done: false,
    })
}

// Compact JSON escapes all real newlines. Count the complete standard SSE envelope (no `event:`).
fn encoded_size(id: &str, data: &str) -> usize {
    "id: \ndata: \n\n".len() + id.len() + data.len()
}

fn sse_event(id: String, data: String, limit: usize) -> io::Result<Bytes> {
    if encoded_size(&id, &data) > limit {
        return Err(unframeable());
    }
    Ok(Bytes::from(format!("id: {id}\ndata: {data}\n\n")))
}

fn unframeable() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "A2A SSE envelope exceeds the Server frame size",
    )
}
