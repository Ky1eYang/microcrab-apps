//! Incremental JSON over bounded HTTP body chunks.
use axum::{
    body::{Body, Bytes},
    http::header,
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt, stream};
use serde::{Serialize, de::DeserializeOwned};
use std::io::{self, Read, Write};
use tokio::{sync::mpsc, task::JoinError};

const BUFFERED_CHUNKS: usize = 2;

#[derive(Debug)]
pub(super) enum ReadJsonError {
    Body(axum::Error),
    Json(serde_json::Error),
    Worker(JoinError),
}

/// The blocking deserializer consumes ordered chunks through a bounded queue.
/// Dropping the read future closes the queue and releases the worker.
pub(super) async fn read_json<T: DeserializeOwned + Send + 'static>(
    body: Body,
    max_frame_bytes: usize,
) -> Result<T, ReadJsonError> {
    let (sender, receiver) = mpsc::channel(BUFFERED_CHUNKS);
    let mut parse = tokio::task::spawn_blocking(move || {
        serde_json::from_reader(BodyReader {
            receiver,
            current: Bytes::new(),
            offset: 0,
        })
        .map_err(ReadJsonError::Json)
    });
    let feed = async move {
        let mut stream = body.into_data_stream();
        while let Some(chunk) = stream.next().await {
            let mut chunk = chunk.map_err(ReadJsonError::Body)?;
            while !chunk.is_empty() {
                let size = chunk.len().min(max_frame_bytes);
                if sender.send(chunk.split_to(size)).await.is_err() {
                    return Ok(());
                }
            }
        }
        Ok::<(), ReadJsonError>(())
    };
    tokio::select! {
        biased;
        result = feed => {
            result?;
            parse.await.map_err(ReadJsonError::Worker)?
        }
        result = &mut parse => result.map_err(ReadJsonError::Worker)?,
    }
}

struct BodyReader {
    receiver: mpsc::Receiver<Bytes>,
    current: Bytes,
    offset: usize,
}

impl Read for BodyReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        if self.offset == self.current.len() {
            let Some(chunk) = self.receiver.blocking_recv() else {
                return Ok(0);
            };
            self.current = chunk;
            self.offset = 0;
        }
        let length = output.len().min(self.current.len() - self.offset);
        let end = self.offset + length;
        output[..length].copy_from_slice(&self.current[self.offset..end]);
        self.offset = end;
        Ok(length)
    }
}

pub(super) fn json_response<T: Serialize + Send + 'static>(
    value: T,
    max_frame_bytes: usize,
) -> Response {
    write_json_response(max_frame_bytes, move |writer| {
        serde_json::to_writer(writer, &value).map_err(io::Error::from)
    })
}

/// Expose one standard JSON document, with a bound on every output data chunk.
pub(super) fn write_json_response(
    max_frame_bytes: usize,
    write: impl FnOnce(&mut dyn Write) -> io::Result<()> + Send + 'static,
) -> Response {
    let (sender, receiver) = mpsc::channel(BUFFERED_CHUNKS);
    let error_sender = sender.clone();
    let worker = tokio::task::spawn_blocking(move || {
        let mut writer = BodyWriter {
            sender,
            buffer: Vec::new(),
            max_frame_bytes,
        };
        write(&mut writer)?;
        writer.flush()
    });
    tokio::spawn(async move {
        let result = worker
            .await
            .map_err(io::Error::other)
            .and_then(|result| result);
        if let Err(error) = result {
            let _ = error_sender.send(Err(error)).await;
        }
    });
    let body = Body::from_stream(stream::unfold(receiver, |mut receiver| async {
        receiver.recv().await.map(|frame| (frame, receiver))
    }));
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}

struct BodyWriter {
    sender: mpsc::Sender<io::Result<Bytes>>,
    buffer: Vec<u8>,
    max_frame_bytes: usize,
}

impl Write for BodyWriter {
    fn write(&mut self, mut bytes: &[u8]) -> io::Result<usize> {
        let len = bytes.len();
        while !bytes.is_empty() {
            let size = (self.max_frame_bytes - self.buffer.len()).min(bytes.len());
            let (prefix, rest) = bytes.split_at(size);
            self.buffer.extend_from_slice(prefix);
            if self.buffer.len() == self.max_frame_bytes {
                self.flush()?;
            }
            bytes = rest;
        }
        Ok(len)
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.buffer.is_empty() {
            let frame = Bytes::from(std::mem::take(&mut self.buffer));
            self.sender
                .blocking_send(Ok(frame))
                .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        }
        Ok(())
    }
}

/// Return the largest UTF-8 prefix that fits inside a JSON string after escaping.
pub(super) fn json_string_prefix(text: &str, budget: usize) -> usize {
    json_string_measure(text, budget).0
}

/// Size excludes surrounding quotes and only counts whole escaped code points.
pub(super) fn json_string_measure(text: &str, budget: usize) -> (usize, usize) {
    let mut encoded = 0;
    let mut prefix = 0;
    for (offset, ch) in text.char_indices() {
        let width = match ch {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{08}' | '\u{0c}' => 2,
            '\u{00}'..='\u{1f}' => 6,
            _ => ch.len_utf8(),
        };
        if width > budget - encoded {
            break;
        }
        encoded += width;
        prefix = offset + ch.len_utf8();
    }
    (prefix, encoded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{convert::Infallible, time::Duration};

    #[tokio::test(start_paused = true)]
    async fn reader_accepts_progress_after_old_request_deadline_and_requires_eof() {
        let source = stream::unfold(0, |step| async move {
            let data = match step {
                0 => Bytes::from_static(b"{\"a\": "),
                1 => {
                    tokio::time::advance(Duration::from_secs(301)).await;
                    Bytes::from_static(b"[1, 2, 3]}")
                }
                _ => return None,
            };
            Some((Ok::<_, Infallible>(data), step + 1))
        });
        let value: serde_json::Value = read_json(Body::from_stream(source), 2).await.unwrap();
        assert_eq!(value, serde_json::json!({"a": [1, 2, 3]}));
        let trailing: Result<serde_json::Value, _> = read_json(Body::from("{} {}"), 2).await;
        assert!(matches!(trailing, Err(ReadJsonError::Json(_))));
    }

    #[tokio::test]
    async fn reader_reports_body_failure_even_after_a_valid_json_prefix() {
        let source = stream::iter([
            Ok(Bytes::from_static(b"{}")),
            Err(io::Error::from(io::ErrorKind::ConnectionReset)),
        ]);
        let result: Result<serde_json::Value, _> = read_json(Body::from_stream(source), 2).await;
        assert!(matches!(result, Err(ReadJsonError::Body(_))));
    }
}
