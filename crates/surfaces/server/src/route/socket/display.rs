//! Forward live notifications with fixed-window 250ms delta coalescing and
//! async backpressure. Retained history is read independently through correlated
//! Session commands.
use super::{ServerFrame, writer::Delivery};
use crate::manager::{
    Reception, ResyncReason, SessionRuntimeEvent, Subscription, preview_delta_field,
};
use microcrab_protocol::application::VERSION;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;

const COALESCE_WINDOW: Duration = Duration::from_millis(250);
const MAX_COALESCED_DELTA_BYTES: usize = 64 * 1024;
const PREVIEW_IN_FLIGHT: u64 = 8;
const DIRTY_INTERVAL: Duration = Duration::from_millis(80);

#[derive(Default)]
pub(super) struct PreviewCredit {
    admitted: AtomicU64,
    applied: AtomicU64,
}

impl PreviewCredit {
    fn reserve(&self) -> Option<u64> {
        let admitted = self.admitted.load(Ordering::Relaxed);
        let applied = self.applied.load(Ordering::Acquire);
        if admitted.saturating_sub(applied) >= PREVIEW_IN_FLIGHT {
            return None;
        }
        let next = admitted.checked_add(1)?;
        self.admitted.store(next, Ordering::Release);
        Some(next)
    }

    pub(super) fn acknowledge(&self, applied: u64) -> bool {
        if applied > self.admitted.load(Ordering::Acquire) {
            return false;
        }
        self.applied.fetch_max(applied, Ordering::Release);
        true
    }
}

pub(super) struct Forward {
    pub(super) subscription: Subscription,
    pub(super) session_id: String,
    pub(super) sender: mpsc::Sender<Delivery>,
    pub(super) cancellation: CancellationToken,
    pub(super) evidence: super::DeliveryEvidence,
    pub(super) credit: Arc<PreviewCredit>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DeltaKey {
    phase: String,
    call_id: String,
    attempt_id: Option<String>,
    block_id: Option<String>,
    stream_key: Option<String>,
    tool_index: Option<u64>,
}

struct PendingDelta {
    key: DeltaKey,
    field: &'static str,
    payload_bytes: usize,
    value: serde_json::Value,
    due: Instant,
}

impl PendingDelta {
    fn from_value(value: serde_json::Value, due: Instant) -> Result<Self, serde_json::Value> {
        let Some((key, field, bytes)) = inspect_delta(&value) else {
            return Err(value);
        };
        Ok(Self {
            key,
            field,
            payload_bytes: bytes,
            value,
            due,
        })
    }

    fn try_merge(&mut self, incoming: &serde_json::Value) -> bool {
        let Some((key, field, add_bytes)) = inspect_delta(incoming) else {
            return false;
        };
        if key != self.key || field != self.field {
            return false;
        }
        if self.payload_bytes.saturating_add(add_bytes) > MAX_COALESCED_DELTA_BYTES {
            return false;
        }
        if self.key.phase == "tool_call_delta" {
            let incompatible = |field_name: &str| {
                matches!(
                    (
                        self.value.get(field_name).and_then(|v| v.as_str()),
                        incoming.get(field_name).and_then(|v| v.as_str()),
                    ),
                    (Some(a), Some(b)) if a != b
                ) || (self
                    .value
                    .get(field_name)
                    .and_then(|v| v.as_str())
                    .is_none()
                    && incoming.get(field_name).and_then(|v| v.as_str()).is_some())
            };
            if incompatible("id") || incompatible("name") {
                return false;
            }
        }

        match (
            self.value.get("display_block"),
            incoming.get("display_block"),
        ) {
            (Some(prev_block), Some(next_block)) => {
                let Some(prev_offset) = prev_block.get("content_offset").and_then(|v| v.as_u64())
                else {
                    return false;
                };
                let Some(prev_bytes) = prev_block.get("content_bytes").and_then(|v| v.as_u64())
                else {
                    return false;
                };
                let Some(next_offset) = next_block.get("content_offset").and_then(|v| v.as_u64())
                else {
                    return false;
                };
                let Some(next_bytes) = next_block.get("content_bytes").and_then(|v| v.as_u64())
                else {
                    return false;
                };
                if prev_offset.checked_add(prev_bytes) != Some(next_offset) {
                    return false;
                }
                let Some(merged_bytes) = prev_bytes.checked_add(next_bytes) else {
                    return false;
                };
                if let Some(block_obj) = self
                    .value
                    .get_mut("display_block")
                    .and_then(|v| v.as_object_mut())
                {
                    block_obj.insert("content_bytes".into(), json!(merged_bytes));
                }
            }
            (None, None) => {}
            _ => return false,
        }

        let Some(addition) = incoming.get(self.field).and_then(|v| v.as_str()) else {
            return false;
        };
        let addition = addition.to_owned();
        if let Some(fields) = self.value.as_object_mut() {
            let existing = fields
                .get(self.field)
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let mut merged = String::with_capacity(existing.len() + addition.len());
            merged.push_str(existing);
            merged.push_str(&addition);
            fields.insert(self.field.into(), json!(merged));
            if let Some(revision) = incoming.get("live_revision")
                && !revision.is_null()
            {
                fields.insert("live_revision".into(), revision.clone());
            }
            if let Some(seq) = incoming.get("sequence")
                && !seq.is_null()
            {
                fields.insert("sequence".into(), seq.clone());
            }
        }
        self.payload_bytes += add_bytes;
        true
    }
}

fn inspect_delta(value: &serde_json::Value) -> Option<(DeltaKey, &'static str, usize)> {
    let phase = value.get("phase")?.as_str()?;
    let field = preview_delta_field(value)?;
    let text = value.get(field)?.as_str()?;
    let call_id = value.get("call_id")?.as_str()?.to_owned();
    let attempt_id = value
        .get("attempt_id")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let block = value.get("display_block");
    let block_id = block
        .and_then(|b| b.get("block_id"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let stream_key = block
        .and_then(|b| b.get("stream_key"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let tool_index = if phase == "tool_call_delta" {
        value.get("index").and_then(|v| v.as_u64())
    } else {
        None
    };
    Some((
        DeltaKey {
            phase: phase.to_owned(),
            call_id,
            attempt_id,
            block_id,
            stream_key,
            tool_index,
        },
        field,
        text.len(),
    ))
}

fn normalize_observation(value: &mut serde_json::Value) {
    if let Some(fields) = value.as_object_mut()
        && let Some(revision) = fields.remove("archive_sequence")
    {
        fields.insert("live_revision".into(), revision);
    }
}

fn mark_dirty(dirty: &mut Option<(Instant, Option<String>)>, attempt: Option<&str>) {
    match dirty {
        None => *dirty = Some((Instant::now() + DIRTY_INTERVAL, attempt.map(str::to_owned))),
        Some((_, current)) if current.as_deref() != attempt => *current = None,
        Some(_) => {}
    }
}

async fn push_delivery(
    sender: &mpsc::Sender<Delivery>,
    cancellation: &CancellationToken,
    delivery: Delivery,
) -> bool {
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => false,
        res = sender.send(delivery) => res.is_ok(),
    }
}

pub(super) async fn forward(context: Forward) {
    let Forward {
        mut subscription,
        session_id,
        sender,
        cancellation,
        evidence,
        credit,
    } = context;
    let generation = subscription.generation;
    let subscription_id = subscription.id;
    let frame = |event| ServerFrame::Event {
        v: VERSION,
        subscription_id: subscription_id.clone(),
        generation: generation.clone(),
        sequence: 0,
        session_id: session_id.clone(),
        event,
    };
    let mut pending_delta: Option<PendingDelta> = None;
    let mut dirty: Option<(Instant, Option<String>)> = None;

    macro_rules! deliver {
        ($event:expr) => {
            if !push_delivery(&sender, &cancellation, Delivery::Frame(frame($event))).await {
                evidence.record("delivery_stopped");
                cancellation.cancel();
                break;
            }
        };
    }
    macro_rules! send_preview {
        ($value:expr) => {{
            let mut value = $value;
            if let Ok(permit) = sender.try_reserve()
                && let Some(progress) = credit.reserve()
            {
                value["preview_progress"] = json!(progress);
                permit.send(Delivery::Frame(frame(
                    SessionRuntimeEvent::ModelObservation(value),
                )));
            } else {
                mark_dirty(&mut dirty, value["attempt_id"].as_str());
            }
        }};
    }
    macro_rules! flush_pending {
        () => {
            if let Some(pending) = pending_delta.take() {
                send_preview!(pending.value);
            }
        };
    }
    macro_rules! flush_dirty {
        () => {
            if let Some((_, attempt)) = dirty.take() {
                deliver!(SessionRuntimeEvent::DisplayDirty(json!({"attempt_id": attempt})));
            }
        };
    }

    loop {
        let next = tokio::select! {
            biased;
            _ = cancellation.cancelled() => break,
            _ = sleep_until(dirty.as_ref().map_or_else(Instant::now, |(due, _)| *due)), if dirty.is_some() => {
                flush_dirty!();
                continue;
            }
            _ = sleep_until(pending_delta.as_ref().map_or_else(Instant::now, |p| p.due)), if pending_delta.is_some() => {
                flush_pending!();
                continue;
            }
            next = subscription.receiver.receive() => next,
        };
        let mut event = match next {
            Ok(Reception::Event(next)) if next.sequence > subscription.sequence => next.event,
            Ok(Reception::Event(_)) => continue,
            Ok(Reception::PreviewDropped) => {
                flush_pending!();
                mark_dirty(&mut dirty, None);
                continue;
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                evidence.record("slow_consumer");
                let event = SessionRuntimeEvent::ResyncRequired(ResyncReason::SlowConsumer);
                if !push_delivery(&sender, &cancellation, Delivery::Last(frame(event))).await {
                    cancellation.cancel();
                }
                break;
            }
            Err(broadcast::error::RecvError::Closed) => {
                flush_pending!();
                flush_dirty!();
                break;
            }
        };

        if let SessionRuntimeEvent::ModelObservation(value) = &mut event {
            normalize_observation(value);
            if preview_delta_field(value).is_some() {
                let SessionRuntimeEvent::ModelObservation(incoming) = event else {
                    unreachable!();
                };
                if let Some(pending) = &mut pending_delta {
                    if pending.try_merge(&incoming) {
                        if pending.payload_bytes >= MAX_COALESCED_DELTA_BYTES {
                            flush_pending!();
                        }
                        continue;
                    }
                    flush_pending!();
                }
                match PendingDelta::from_value(incoming, Instant::now() + COALESCE_WINDOW) {
                    Ok(pending) if pending.payload_bytes < MAX_COALESCED_DELTA_BYTES => {
                        pending_delta = Some(pending);
                    }
                    Ok(pending) => send_preview!(pending.value),
                    Err(raw) => send_preview!(raw),
                }
                continue;
            }
        }

        // Non-delta events mark a strict ordering barrier for buffered deltas.
        flush_pending!();
        deliver!(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manager::{Hub, SessionRuntimeEvent};

    fn delta_event(phase: &str, text: &str, offset: u64, rev: u64) -> SessionRuntimeEvent {
        let mut v = json!({
            "phase": phase,
            "call_id": "call-1",
            "attempt_id": "att-1",
            "archive_sequence": rev,
            "display_block": {
                "block_id": "blk-1",
                "parent_block_id": null,
                "block_type": "text",
                "content_ref": "display:blk-1",
                "sequence": 1,
                "timestamp_ms": 100,
                "attempt_id": "att-1",
                "stream_key": "text",
                "content_offset": offset,
                "content_bytes": text.len() as u64,
            }
        });
        if phase == "tool_call_delta" {
            v["index"] = json!(0);
            v["arguments"] = json!(text);
        } else {
            v["text"] = json!(text);
        }
        SessionRuntimeEvent::ModelObservation(v)
    }

    #[tokio::test]
    async fn coalesces_contiguous_deltas_within_250ms_and_flushes_before_non_delta() {
        let hub = Hub::new();
        let subscription = hub.subscribe();
        let (tx, mut rx) = mpsc::channel(16);
        let cancel = CancellationToken::new();
        let task = tokio::spawn(forward(Forward {
            subscription,
            session_id: "sess-1".into(),
            sender: tx,
            cancellation: cancel.clone(),
            evidence: Default::default(),
            credit: Arc::new(PreviewCredit::default()),
        }));

        hub.publish(delta_event("text_delta", "hello ", 0, 1));
        hub.publish(delta_event("text_delta", "world", 6, 2));

        // Should not arrive instantaneously before 250ms unless flushed by barrier.
        assert!(rx.try_recv().is_err());

        // Wait past the 250ms coalesce window -> should emit ONE merged frame.
        let delivery = tokio::time::timeout(Duration::from_millis(500), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let Delivery::Frame(ServerFrame::Event { event, .. }) = delivery else {
            panic!("expected coalesced ModelObservation frame");
        };
        let SessionRuntimeEvent::ModelObservation(val) = event else {
            panic!("expected ModelObservation");
        };
        assert_eq!(val["text"], "hello world");
        assert_eq!(val["display_block"]["content_offset"], 0);
        assert_eq!(val["display_block"]["content_bytes"], 11);
        assert_eq!(val["live_revision"], 2);

        // Non-delta event must flush any buffered delta before itself.
        hub.publish(delta_event("text_delta", "next", 11, 3));
        hub.publish(SessionRuntimeEvent::ModelObservation(json!({
            "phase": "validated",
            "call_id": "call-1",
            "attempt_id": "att-1",
            "text": "hello worldnext",
            "archive_sequence": 4
        })));

        let first = tokio::time::timeout(Duration::from_millis(200), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let second = tokio::time::timeout(Duration::from_millis(200), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let (
            Delivery::Frame(ServerFrame::Event { event: e1, .. }),
            Delivery::Frame(ServerFrame::Event { event: e2, .. }),
        ) = (first, second)
        else {
            panic!("expected ordered pair");
        };
        assert_eq!(e1.payload()["phase"], "text_delta");
        assert_eq!(e1.payload()["text"], "next");
        assert_eq!(e2.payload()["phase"], "validated");
        assert_eq!(e2.payload()["live_revision"], 4);

        cancel.cancel();
        let _ = task.await;
    }

    #[tokio::test]
    async fn preview_credit_exhaustion_sheds_deltas_and_keeps_reliable_delivery() {
        let hub = Hub::new();
        let (sender, mut receiver) = mpsc::channel(16);
        let cancellation = CancellationToken::new();
        let credit = Arc::new(PreviewCredit::default());
        let task = tokio::spawn(forward(Forward {
            subscription: hub.subscribe(),
            session_id: "sess-1".into(),
            sender,
            cancellation: cancellation.clone(),
            evidence: Default::default(),
            credit: credit.clone(),
        }));
        let receive = |delivery| match delivery {
            Some(Delivery::Frame(ServerFrame::Event { event, .. })) => event,
            _ => panic!("expected a Session event"),
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            for i in 0..=PREVIEW_IN_FLIGHT + 1 {
                // Noncontiguous deltas force distinct frames. The last two must
                // share a single repair notice while no credits are acknowledged.
                hub.publish(delta_event("text_delta", "a", 2 * i, i));
            }
            hub.publish(SessionRuntimeEvent::Turn(json!({"status": "completed"})));
            for progress in 1..=PREVIEW_IN_FLIGHT {
                let event = receive(receiver.recv().await);
                assert_eq!(event.name(), "model_observation");
                assert_eq!(event.payload()["preview_progress"], progress);
            }
            assert_eq!(receive(receiver.recv().await).name(), "turn");
            let notice = receive(receiver.recv().await);
            assert_eq!(notice.name(), "display.dirty");
            assert_eq!(notice.payload()["attempt_id"], "att-1");

            assert!(credit.acknowledge(PREVIEW_IN_FLIGHT));
            hub.publish(delta_event("text_delta", "z", 50, 50));
            let event = receive(receiver.recv().await);
            assert_eq!(event.payload()["text"], "z");
            assert_eq!(event.payload()["preview_progress"], PREVIEW_IN_FLIGHT + 1);
        })
        .await
        .expect("preview repair and reliable events must make progress");
        cancellation.cancel();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn reliable_hub_overflow_still_requires_resync() {
        let hub = Hub::new();
        let subscription = hub.subscribe();
        for revision in 0..300 {
            hub.publish(SessionRuntimeEvent::PermissionSettled(
                json!({"revision": revision}),
            ));
        }
        let (sender, mut receiver) = mpsc::channel(16);
        let forwarder = forward(Forward {
            subscription,
            session_id: "sess-1".into(),
            sender,
            cancellation: CancellationToken::new(),
            evidence: Default::default(),
            credit: Arc::new(PreviewCredit::default()),
        });
        tokio::time::timeout(Duration::from_secs(3), forwarder)
            .await
            .expect("reliable overflow must terminate forwarding");
        assert!(matches!(
            receiver.recv().await,
            Some(Delivery::Last(ServerFrame::Event {
                event: SessionRuntimeEvent::ResyncRequired(ResyncReason::SlowConsumer),
                ..
            }))
        ));
        assert!(receiver.recv().await.is_none());
    }

    #[test]
    fn splits_coalescing_on_discontinuity_or_64k_cap_and_preserves_tool_metadata() {
        let mut first = match delta_event("text_delta", "abc", 0, 1) {
            SessionRuntimeEvent::ModelObservation(v) => v,
            _ => unreachable!(),
        };
        normalize_observation(&mut first);
        let mut pending = PendingDelta::from_value(first, Instant::now()).unwrap();

        // Gap in content_offset rejects merge.
        let mut gap = match delta_event("text_delta", "xyz", 4, 2) {
            SessionRuntimeEvent::ModelObservation(v) => v,
            _ => unreachable!(),
        };
        normalize_observation(&mut gap);
        assert!(!pending.try_merge(&gap));

        // 64 KiB boundary rejects merge.
        let huge_str = "x".repeat(MAX_COALESCED_DELTA_BYTES);
        let mut huge = match delta_event("text_delta", &huge_str, 3, 2) {
            SessionRuntimeEvent::ModelObservation(v) => v,
            _ => unreachable!(),
        };
        normalize_observation(&mut huge);
        assert!(!pending.try_merge(&huge));

        // Tool call delta metadata incompatibility rejects merge.
        let mut tc1 = match delta_event("tool_call_delta", "{", 0, 1) {
            SessionRuntimeEvent::ModelObservation(v) => v,
            _ => unreachable!(),
        };
        tc1["id"] = json!("call_a");
        tc1["name"] = json!("read");
        normalize_observation(&mut tc1);
        let mut tc_pending = PendingDelta::from_value(tc1, Instant::now()).unwrap();

        let mut tc2 = match delta_event("tool_call_delta", "\"a\":1}", 1, 2) {
            SessionRuntimeEvent::ModelObservation(v) => v,
            _ => unreachable!(),
        };
        normalize_observation(&mut tc2);
        assert!(tc_pending.try_merge(&tc2));
        assert_eq!(tc_pending.value["arguments"], "{\"a\":1}");

        let mut tc3 = match delta_event("tool_call_delta", "{}", 7, 3) {
            SessionRuntimeEvent::ModelObservation(v) => v,
            _ => unreachable!(),
        };
        tc3["index"] = json!(1);
        normalize_observation(&mut tc3);
        assert!(!tc_pending.try_merge(&tc3));
    }
}
