//! One writer task per socket owns the sink. Producers enqueue into bounded
//! lanes. The writer emits each logical delivery in order and re-checks
//! authentication and network progress for every physical frame.
use super::{DeliveryEvidence, HOST_TEXT_FRAME_BYTES, ServerFrame, fragment::FrameEncoder};
use tracing::Instrument;
use crate::{Application, auth::Principal};
use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, stream::SplitSink};
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

pub(crate) enum Delivery {
    Frame(ServerFrame),
    /// Project observations are fenced again at delivery, not only at sampling.
    ProjectHost {
        project: String,
        watch: CancellationToken,
        frame: ServerFrame,
    },
    /// Written, then the socket closes (resync, refused subscription).
    Last(ServerFrame),
    /// The reader waits for this frame to reach the sink before cancelling teardown.
    Terminal(ServerFrame, oneshot::Sender<()>),
    Confirmed(ServerFrame, oneshot::Sender<()>),
}

/// Bounded queue capacity shared by both socket kinds.
pub(crate) const LANE: usize = 64;

pub(crate) async fn send(
    sender: &mpsc::Sender<Delivery>,
    frame: ServerFrame,
    cancellation: &CancellationToken,
) -> Result<(), &'static str> {
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => Err("delivery_cancelled"),
        result = sender.send(Delivery::Frame(frame)) => result.map_err(|_| {
            tracing::debug!(phase = "queue_admission", reason = "writer_closed", "Socket delivery stopped");
            "writer_closed"
        }),
    }
}

/// A protocol error must reach the sink before the reader cancels this socket.
/// Both queue admission and acknowledgement are bounded, including a stuck peer.
/// The writer acknowledges only successful writes and then closes the socket.
pub(crate) async fn finish(
    sender: &mpsc::Sender<Delivery>,
    frame: ServerFrame,
    cancellation: &CancellationToken,
) {
    let (acknowledge, delivered) = oneshot::channel();
    let queued = tokio::select! {
        biased;
        _ = cancellation.cancelled() => false,
        result = tokio::time::timeout(Duration::from_secs(2), sender.send(Delivery::Terminal(frame, acknowledge))) =>
            matches!(result, Ok(Ok(()))),
    };
    if queued {
        let _ = tokio::time::timeout(Duration::from_secs(3), delivered).await;
    }
}

async fn lane_frame<T>(host: &mut Option<mpsc::Receiver<T>>) -> Option<T> {
    match host {
        Some(host) => host.recv().await,
        None => std::future::pending().await,
    }
}

async fn next_delivery(
    outgoing: &mut mpsc::Receiver<Delivery>,
    reads: &mut Option<mpsc::Receiver<Delivery>>,
) -> Option<Delivery> {
    if let Some(reader) = reads {
        tokio::select! {
            frame = outgoing.recv() => frame,
            frame = reader.recv() => {
                if frame.is_some() { return frame; }
                *reads = None;
                outgoing.recv().await
            }
        }
    } else {
        outgoing.recv().await
    }
}

/// `host` is the global socket's Conversation Host lane; it is drained first so
/// a pending command awaiting a Host reply is never starved by results.
#[allow(clippy::too_many_arguments)] // Temporary until Wave 3 route/socket cleanup.
pub(crate) fn spawn(
    state: Arc<Application>,
    principal: Principal,
    mut sink: SplitSink<WebSocket, Message>,
    mut outgoing: mpsc::Receiver<Delivery>,
    mut host: Option<mpsc::Receiver<Value>>,
    mut relay: Option<mpsc::Receiver<Vec<u8>>>,
    mut reads: Option<mpsc::Receiver<Delivery>>,
    cancellation: CancellationToken,
    evidence: DeliveryEvidence,
) -> JoinHandle<()> {
    let mut next_sequence = reads.is_some().then_some(0_u64);
    tokio::spawn(async move {
        'delivery: loop {
            let (text, close, host_lane, acknowledge, sequence, kind) = tokio::select! {
                biased;
                _ = cancellation.cancelled() => break,
                frame = lane_frame(&mut host) => match frame {
                    Some(frame) => match serde_json::to_string(&frame) { Ok(text) => (text, false, true, None, None, "host"), Err(_) => { evidence.record("frame_encode_failed"); break } },
                    None => { evidence.record("host_lane_closed"); break },
                },
                bytes = lane_frame(&mut relay) => {
                    let Some(bytes) = bytes else { evidence.record("relay_lane_closed"); break };
                    if state.auth.check_active(&principal).is_err() { evidence.record("authentication_lost"); break; }
                    if bytes.len() > microcrab_host_protocol::MAX_FRAME_BYTES { evidence.record("frame_too_large"); break; }
                    match tokio::time::timeout(Duration::from_secs(10), sink.send(Message::Binary(bytes.into()))).await {
                        Ok(Ok(())) => {},
                        Ok(Err(_)) => { evidence.record("relay_sink_error"); break; },
                        Err(_) => { evidence.record("relay_send_timeout"); break; },
                    }
                    continue;
                },
                delivery = next_delivery(&mut outgoing, &mut reads) => {
                    let (mut frame, close, acknowledge) = match delivery {
                        Some(Delivery::Frame(frame)) => (frame, false, None),
                        Some(Delivery::ProjectHost { project, watch, mut frame }) => {
                            if watch.is_cancelled() { continue; }
                            if let Err(error) = state.manager.authorize_project_host_watch(&principal, &project).await {
                                frame = match frame {
                                    ServerFrame::Result { request_id, .. } => ServerFrame::result(request_id, Err(error)),
                                    ServerFrame::ProjectHostEvent { v, project_id, subscription_id, sequence, .. } =>
                                        ServerFrame::ProjectHostEvent { v, project_id, subscription_id, sequence, summary: None },
                                    _ => continue,
                                };
                            }
                            if watch.is_cancelled() { continue; }
                            (frame, false, None)
                        },
                        Some(Delivery::Last(frame)) => (frame, true, None),
                        Some(Delivery::Terminal(frame, acknowledge)) => (frame, true, Some(acknowledge)),
                        Some(Delivery::Confirmed(frame, acknowledge)) => (frame, false, Some(acknowledge)),
                        None => { evidence.record("delivery_lane_closed"); break },
                    };
                    if let Some(sequence) = next_sequence
                        && matches!(&frame, ServerFrame::Event { .. } | ServerFrame::Subscribed { .. } | ServerFrame::SubscriptionBootstrap { .. } | ServerFrame::Result { .. })
                    {
                        let Some(next) = sequence.checked_add(1) else {
                            evidence.record("sequence_exhausted");
                            break;
                        };
                        match &mut frame {
                            ServerFrame::Event { sequence: slot, .. } | ServerFrame::Subscribed { sequence: slot, .. } => *slot = sequence,
                            ServerFrame::SubscriptionBootstrap { boundary, .. } => boundary.sequence = sequence,
                            ServerFrame::Result { sequence: slot, .. } => *slot = Some(sequence),
                            _ => {},
                        }
                        next_sequence = Some(next);
                        evidence.enqueued(sequence);
                    }
                    let (sequence, kind) = match &frame {
                        ServerFrame::Event { sequence, event, .. } => (Some(*sequence), event.name()),
                        ServerFrame::Subscribed { sequence, .. } => (Some(*sequence), "subscribed"),
                        ServerFrame::SubscriptionBootstrap { boundary, .. } => (Some(boundary.sequence), "subscription_bootstrap"),
                        ServerFrame::Result { sequence, .. } => (*sequence, "result"),
                        ServerFrame::Error { .. } => (None, "error"),
                        _ => (None, "control"),
                    };
                    match serde_json::to_string(&frame) { Ok(text) => (text, close, false, acknowledge, sequence, kind), Err(_) => { evidence.record("frame_encode_failed"); break } }
                },
            };
            let (host_text, app_frames) = if host_lane {
                if text.len() > HOST_TEXT_FRAME_BYTES {
                    evidence.record("frame_too_large");
                    break;
                }
                (Some(text), None)
            } else {
                let Ok(frames) = FrameEncoder::new(text, state.manager.config.max_frame_bytes) else {
                    evidence.record("invalid_frame_configuration");
                    break;
                };
                (None, Some(frames))
            };
            for text in host_text.into_iter().chain(app_frames.into_iter().flatten()) {
                if state.auth.check_active(&principal).is_err() {
                    evidence.record("authentication_lost");
                    break 'delivery;
                }
                let frame_bytes = text.len();
                let sent = tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => break 'delivery,
                    _ = async {
                        loop {
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            if state.auth.check_active(&principal).is_err() {
                                break;
                            }
                        }
                    } => {
                        evidence.record("authentication_lost");
                        break 'delivery;
                    }
                    result = async {
                        let sending = sink.send(Message::Text(text.into()));
                        if host_lane {
                            tokio::time::timeout(Duration::from_secs(10), sending).await
                        } else {
                            Ok(sending.await)
                        }
                    } => result,
                };
                match sent {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => {
                        evidence.record("sink_error");
                        tracing::debug!(
                            phase = "sink_send",
                            reason = "sink_error",
                            frame_kind = kind,
                            sequence,
                            frame_bytes,
                            "Socket delivery stopped"
                        );
                        break 'delivery;
                    }
                    Err(_) => {
                        evidence.record("send_timeout");
                        tracing::warn!(
                            phase = "sink_send",
                            reason = "send_timeout",
                            frame_kind = kind,
                            sequence,
                            queued = outgoing.len(),
                            frame_bytes,
                            timeout_ms = 10000,
                            "Socket delivery stopped"
                        );
                        break 'delivery;
                    }
                }
            }
            if let Some(sequence) = sequence {
                evidence.written(sequence);
            }
            if let Some(acknowledge) = acknowledge {
                let _ = acknowledge.send(());
            }
            if close {
                evidence.record("terminal_frame_written");
                break;
            }
        }
        cancellation.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(1), sink.close()).await;
    }.in_current_span())
}
