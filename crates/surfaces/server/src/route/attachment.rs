//! Authenticated, Session-scoped raw image upload, separate from JSON control frames.
use super::{
    error::Error,
    guard::{authenticate_active_request, check_completion_auth},
};
use crate::{Application, auth::Principal};
use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Path, Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt, stream};
use microcrab_session::admission::image::image_type;
use std::{io, sync::Arc};
use tokio::io::AsyncReadExt;

pub(super) async fn upload(
    State(state): State<Arc<Application>>,
    path: Result<Path<String>, axum::extract::rejection::PathRejection>,
    request: Request,
) -> Result<Response, Response> {
    let principal = authenticate_active_request(&state, &request)?;
    state
        .auth
        .check_origin(request.headers())
        .map_err(super::provenance::auth_error)?;
    let Path(session_id) = path.map_err(|_| {
        Error::path("Attachment path parameters must be valid UTF-8").into_response()
    })?;
    if request.uri().query().is_some_and(|query| !query.is_empty()) {
        return Err(
            Error::invalid("Attachment endpoint does not accept query parameters").into_response(),
        );
    }
    let mut types = request.headers().get_all(header::CONTENT_TYPE).iter();
    let media_type = types
        .next()
        .and_then(|value| value.to_str().ok())
        .filter(|value| image_type(value).is_some())
        .ok_or_else(|| {
            Error::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "invalid_media_type",
                "Upload requires a supported raw image MIME type",
            )
            .into_response()
        })?
        .to_owned();
    if types.next().is_some() {
        return Err(
            Error::invalid("Upload requires exactly one Content-Type header").into_response(),
        );
    }
    let expected_length = declared_length(request.headers()).map_err(Error::into_response)?;
    // Resolve the permitted owner before opening a stage or polling the body.
    let permit = state
        .manager
        .authorize_attachment(&principal, &session_id)
        .await
        .map_err(|error| Error::from(error).into_response())?;
    let max_frame_bytes = state.manager.config.max_frame_bytes;
    let mut upload = state
        .manager
        .stage_attachment()
        .await
        .map_err(|error| Error::from(error).into_response())?;
    let mut stream = request.into_body().into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| {
            Error::invalid("Attachment request body could not be read").into_response()
        })?;
        if expected_length.is_some_and(|length| chunk.len() as u64 > length - upload.byte_length())
        {
            return Err(length_mismatch());
        }
        for frame in chunk.chunks(max_frame_bytes) {
            check_completion_auth(&state.auth, &principal, false)?;
            upload
                .write_frame(frame)
                .await
                .map_err(|error| Error::from(error).into_response())?;
            tokio::task::consume_budget().await;
        }
    }
    if expected_length.is_some_and(|length| length != upload.byte_length()) {
        return Err(length_mismatch());
    }
    check_completion_auth(&state.auth, &principal, false)?;
    let mut admitted = false;
    let result = state
        .manager
        .upload_attachment(&principal, &session_id, &media_type, upload, permit, || {
            admitted = state.auth.check_active(&principal).is_ok();
            admitted
        })
        .await;
    check_completion_auth(&state.auth, &principal, admitted)?;
    Ok(Json(result.map_err(|error| Error::from(error).into_response())?).into_response())
}
pub(super) async fn read(
    State(state): State<Arc<Application>>,
    path: Result<Path<(String, String)>, axum::extract::rejection::PathRejection>,
    request: Request,
) -> Result<Response, Response> {
    let principal = authenticate_active_request(&state, &request)?;
    let Path((session_id, attachment_id)) = path.map_err(|_| {
        Error::path("Attachment path parameters must be valid UTF-8").into_response()
    })?;
    if request.uri().query().is_some_and(|query| !query.is_empty()) {
        return Err(
            Error::invalid("Attachment endpoint does not accept query parameters").into_response(),
        );
    }
    let result = state
        .manager
        .read_attachment(&principal, &session_id, &attachment_id)
        .await;
    check_completion_auth(&state.auth, &principal, false)?;
    let image = result.map_err(|error| Error::from(error).into_response())?;
    let content_length = image.byte_length.to_string();
    let max_frame_bytes = state.manager.config.max_frame_bytes;
    let auth = state.auth.clone();
    let body = Body::from_stream(stream::try_unfold(
        (image.file, image.byte_length, auth, principal),
        move |(mut file, remaining, auth, principal)| async move {
            if remaining == 0 {
                return Ok::<_, io::Error>(None);
            }
            auth.check_active(&principal).map_err(io::Error::other)?;
            let length = remaining.min(max_frame_bytes as u64) as usize;
            let mut frame = vec![0; length];
            file.read_exact(&mut frame).await?;
            auth.check_active(&principal).map_err(io::Error::other)?;
            Ok(Some((
                Bytes::from(frame),
                (file, remaining - length as u64, auth, principal),
            )))
        },
    ));
    Ok((
        [
            (header::CONTENT_TYPE, image.media_type),
            (header::CONTENT_LENGTH, content_length.as_str()),
            (header::CACHE_CONTROL, "private, no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; sandbox",
            ),
        ],
        body,
    )
        .into_response())
}

fn declared_length(headers: &axum::http::HeaderMap) -> Result<Option<u64>, Error> {
    let mut values = headers.get_all(header::CONTENT_LENGTH).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    value
        .to_str()
        .ok()
        .filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()) && values.next().is_none())
        .and_then(|value| value.parse().ok())
        .map(Some)
        .ok_or_else(|| Error::invalid("Invalid attachment Content-Length"))
}

fn length_mismatch() -> Response {
    Error::invalid("Attachment byte length does not match Content-Length").into_response()
}

pub(super) fn image_body(state: &Application, principal: Principal, data: Vec<u8>) -> Body {
    let max_frame_bytes = state.manager.config.max_frame_bytes;
    let auth = state.auth.clone();
    let mut bytes = Bytes::from(data);
    Body::from_stream(stream::iter(std::iter::from_fn(move || {
        if bytes.is_empty() {
            return None;
        }
        if let Err(error) = auth.check_active(&principal) {
            bytes = Bytes::new();
            return Some(Err(io::Error::other(error)));
        }
        Some(Ok(bytes.split_to(bytes.len().min(max_frame_bytes))))
    })))
}
