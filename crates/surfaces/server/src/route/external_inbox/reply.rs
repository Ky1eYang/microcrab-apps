//! Project only authenticated, committed dialogue data. Never use owner streams.
mod replay;
mod snapshot;
use super::super::body_frames;
use super::{Application, Error, bearer, single};
use crate::manager::external_inbox::reply::{ReplyReader, ReplySnapshot};
use axum::{
    body::{Body, Bytes},
    extract::{Path, State},
    http::{HeaderMap, header},
    response::{IntoResponse, Response},
};
use futures_util::stream;
use microcrab_session::state::communication::reply::DialogueTerminalReason;
use std::{io, sync::Arc, time::Duration};

const DIALOGUE_HEADER: &str = "x-microcrab-dialogue-id";
const LAST_EVENT_ID: &str = "last-event-id";
const POLL: Duration = Duration::from_millis(500);
const KEEP_ALIVE: Duration = Duration::from_secs(15);

pub(crate) async fn by_header(
    State(state): State<Arc<Application>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    let dialogue_id = single(&headers, DIALOGUE_HEADER)
        .map_err(|_| Error::invalid("Exactly one X-MicroCrab-Dialogue-Id is required"))?;
    read(&state, &headers, id, dialogue_id).await
}

pub(crate) async fn by_path(
    State(state): State<Arc<Application>>,
    Path((id, dialogue_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    if headers.contains_key(DIALOGUE_HEADER)
        && single(&headers, DIALOGUE_HEADER).ok() != Some(dialogue_id.as_str())
    {
        return Err(Error::invalid(
            "Dialogue path and correlation header must agree",
        ));
    }
    read(&state, &headers, id, &dialogue_id).await
}

async fn read(
    state: &Application,
    headers: &HeaderMap,
    id: String,
    alias: &str,
) -> Result<Response, Error> {
    let key = bearer(headers)?;
    if alias.len() != 8
        || !alias
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(Error::invalid(
            "Dialogue ID must be eight lowercase hexadecimal characters",
        ));
    }
    let reader = state
        .manager
        .external_reply_reader(id.clone(), key, alias.into())
        .map_err(Error::from)?;
    if !wants_sse(headers) {
        if headers.contains_key(LAST_EVENT_ID) {
            return Err(Error::invalid(
                "Last-Event-ID requires Accept: text/event-stream",
            ));
        }
        let value = reader
            .observe(|snapshot| snapshot::JsonReply {
                alias: alias.to_owned(),
                snapshot,
            })
            .await
            .map_err(Error::from)?;
        return Ok(body_frames::json_response(
            value,
            state.manager.config.max_frame_bytes,
        ));
    }
    let after = headers
        .contains_key(LAST_EVENT_ID)
        .then(|| single(headers, LAST_EVENT_ID))
        .transpose()
        .map_err(|_| Error::invalid("Invalid Last-Event-ID"))?;
    let cursor = reader
        .observe(|snapshot| replay::Cursor::after(after, &snapshot))
        .await
        .map_err(Error::from)??;
    let listener_guard = state.manager.register_sse_listener(&id, alias);
    let max_frame_bytes = state.manager.config.max_frame_bytes;
    let stream = stream::unfold(
        (reader, listener_guard, cursor, false),
        move |(reader, listener_guard, cursor, done)| async move {
            if done {
                return None;
            }
            Some(match next_event(&reader, cursor, max_frame_bytes).await? {
                Ok(Some(frame)) => (
                    Ok(frame.event),
                    (reader, listener_guard, frame.next, frame.done),
                ),
                Ok(None) => (
                    Ok(Bytes::from_static(b": keep-alive\n\n")),
                    (reader, listener_guard, cursor, false),
                ),
                Err(error) => (Err(error), (reader, listener_guard, cursor, true)),
            })
        },
    );
    Ok((
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

fn wants_sse(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| {
            value.split(',').any(|range| {
                let mut parts = range.split(';');
                parts
                    .next()
                    .is_some_and(|value| value.trim().eq_ignore_ascii_case("text/event-stream"))
                    && parts.all(|parameter| {
                        !parameter
                            .trim()
                            .split_once('=')
                            .is_some_and(|(key, value)| {
                                key.trim().eq_ignore_ascii_case("q")
                                    && !value
                                        .trim()
                                        .parse::<f32>()
                                        .is_ok_and(|q| 0.0 < q && q <= 1.0)
                            })
                    })
            })
        })
}

async fn next_event(
    reader: &ReplyReader,
    cursor: replay::Cursor,
    max_frame_bytes: usize,
) -> Option<io::Result<Option<replay::Frame>>> {
    let stop = reader.stop();
    let keep_alive_at = tokio::time::Instant::now() + KEEP_ALIVE;
    loop {
        // Observe again before every event or fragment, including historical replay.
        let (terminal, frame) = reader
            .observe(|snapshot| {
                let terminal = snapshot
                    .reply
                    .as_ref()
                    .is_some_and(|record| record.terminal().is_some());
                let frame = replay::frame(&reader.dialogue_id, &snapshot, cursor, max_frame_bytes);
                (terminal, frame)
            })
            .await
            .ok()?;
        match frame {
            Ok(Some(frame)) => return Some(Ok(Some(frame))),
            Err(error) => return Some(Err(error)),
            Ok(None) if terminal => return None,
            // Even connection keep-alives follow a current credential observation.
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

pub(crate) async fn close_by_path(
    State(state): State<Arc<Application>>,
    Path((id, dialogue_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    let key = bearer(&headers)?;
    if dialogue_id.len() != 8
        || !dialogue_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(Error::invalid(
            "Dialogue ID must be eight lowercase hexadecimal characters",
        ));
    }
    state
        .manager
        .close_external_dialogue_by_bearer(&id, &key, &dialogue_id)
        .await
        .map_err(Error::from)?;
    Ok(body_frames::json_response(
        serde_json::json!({
            "status": "closed",
            "dialogue_id": dialogue_id,
        }),
        state.manager.config.max_frame_bytes,
    ))
}

fn status_reason(snapshot: &ReplySnapshot) -> (&'static str, Option<&'static str>) {
    let terminal = snapshot
        .reply
        .as_ref()
        .and_then(|record| record.terminal().map(|terminal| (record, terminal)));
    match terminal.map(|(record, terminal)| (record.chunks().is_empty(), terminal.reason())) {
        Some((true, DialogueTerminalReason::Completed)) => ("completed", Some("no_reply_invoked")),
        Some((false, DialogueTerminalReason::Completed)) => ("completed", Some("turn_settled")),
        Some((_, DialogueTerminalReason::Cancelled)) => ("cancelled", Some("cancelled")),
        Some((_, DialogueTerminalReason::Interrupted)) => ("interrupted", Some("interrupted")),
        None if snapshot.consumed => ("consumed", None),
        None => ("queued", None),
    }
}
