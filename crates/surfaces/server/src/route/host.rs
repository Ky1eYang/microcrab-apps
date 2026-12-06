//! Native rendezvous authenticates an expiring attempt capability, not a cookie.
use crate::{
    Application,
    manager::direct::outbound::{OutboundByteTransport, OutboundClaim},
};
use axum::{
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt as _, StreamExt as _};
use microcrab_host_protocol::MAX_FRAME_BYTES;
use std::{sync::Arc, time::Duration};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub(super) async fn outbound(
    State(state): State<Arc<Application>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let claim = OutboundClaim {
        origin: headers.get("origin").and_then(|v| v.to_str().ok()),
        attempt_id: headers
            .get("x-host-attempt-id")
            .and_then(|v| v.to_str().ok()),
        authorization: headers.get("authorization").and_then(|v| v.to_str().ok()),
    };
    let attempt = match state.manager.claim_outbound_host(claim) {
        Ok(attempt) => attempt,
        Err(_) => return StatusCode::FORBIDDEN.into_response(),
    };
    ws.max_message_size(MAX_FRAME_BYTES)
        .max_frame_size(MAX_FRAME_BYTES)
        .on_upgrade(move |socket| async move {
            let transport = spawn_transport(socket);
            state.manager.accept_outbound_host(attempt, transport).await;
        })
}

fn spawn_transport(socket: WebSocket) -> OutboundByteTransport {
    let closed = CancellationToken::new();
    let (outbound_tx, mut bytes_rx) = mpsc::channel::<Vec<u8>>(8);
    let (bytes_tx, inbound_rx) = mpsc::channel::<Vec<u8>>(8);
    let wire_stop = closed.clone();
    tokio::spawn(async move {
        let (mut sink, mut stream) = socket.split();
        let writer = async {
            while let Some(bytes) = bytes_rx.recv().await {
                tokio::time::timeout(
                    Duration::from_secs(10),
                    sink.send(Message::Binary(bytes.into())),
                )
                .await
                .map_err(|_| ())?
                .map_err(|_| ())?;
            }
            Ok::<(), ()>(())
        };
        let reader = async {
            while let Some(message) = stream.next().await {
                match message {
                    Ok(Message::Binary(bytes)) if bytes.len() <= MAX_FRAME_BYTES => {
                        tokio::time::timeout(Duration::from_secs(10), bytes_tx.send(bytes.to_vec()))
                            .await
                            .map_err(|_| ())?
                            .map_err(|_| ())?;
                    }
                    Ok(Message::Ping(_) | Message::Pong(_)) => (),
                    _ => break,
                }
            }
            Ok::<(), ()>(())
        };
        tokio::select! { _ = wire_stop.cancelled() => (), _ = writer => (), _ = reader => () }
        wire_stop.cancel();
    });
    OutboundByteTransport {
        outbound_tx,
        inbound_rx,
        closed,
    }
}
