//! Activity and sanitized notifications for the parent desktop process.
use super::{Manager, hub};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::{broadcast::error::TryRecvError, mpsc};

impl Manager {
    pub(crate) async fn monitor_desktop_daemon(self: Arc<Self>, out: mpsc::Sender<Value>) {
        let mut subscribers: HashMap<String, (usize, hub::SubscriptionReceiver)> = HashMap::new();
        let mut last: Option<usize> = None;
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(300));
        loop {
            tick.tick().await;
            let slots: Vec<_> = self
                .registry
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .values()
                .cloned()
                .collect();
            let mut running = 0;
            let mut present = HashSet::new();
            for slot in slots {
                let Ok(active) = slot.active.try_lock() else {
                    // Conservatively count a session whose lifecycle is changing.
                    running += usize::from(slot.initializing.load(std::sync::atomic::Ordering::Acquire));
                    if subscribers.contains_key(&slot.session_id) {
                        present.insert(slot.session_id.clone());
                    }
                    continue;
                };
                let Some(managed) = active.as_ref() else {
                    continue;
                };
                if managed.hub.operation().is_some() || managed.session.inbox_snapshot().active {
                    running += 1;
                }
                let id = slot.session_id.clone();
                let identity = Arc::as_ptr(&managed.hub) as usize;
                match subscribers.get(&id) {
                    Some((old, _)) if *old == identity => {}
                    _ => {
                        subscribers.insert(id.clone(), (identity, managed.hub.subscribe_internal()));
                    }
                }
                present.insert(id.clone());
                let (_, receiver) = subscribers.get_mut(&id).unwrap();
                loop {
                    match receiver.try_recv() {
                        Ok(n) => {
                            if let Some(kind) = notification_kind(&n.event) {
                                let mut message = json!({
                                    "type":"daemon.notification",
                                    "session_id":id,
                                    "kind":kind
                                });
                                if let Some(request) = request_key(&n.event) {
                                    message["request_id"] = json!(request);
                                }
                                let _ = out.try_send(message);
                            } else if let Some((kind, request)) = settled_notification(&n.event) {
                                if out
                                    .send(json!({
                                        "type":"daemon.notification_resolved",
                                        "session_id":id,
                                        "kind":kind,
                                        "request_id":request
                                    }))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                            } else if matches!(n.event, hub::SessionRuntimeEvent::Turn(ref data)
                                if matches!(data["status"].as_str(),
                                    Some("completed" | "succeeded" | "success" | "failed" | "error" | "cancelled" | "canceled" | "interrupted")))
                            {
                                if out
                                    .send(json!({
                                        "type":"daemon.notification_resolved",
                                        "session_id":id
                                    }))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                            }
                        }
                        Err(TryRecvError::Lagged(_)) => continue,
                        Err(_) => break,
                    }
                }
            }
            subscribers.retain(|id, _| present.contains(id));
            if last != Some(running) {
                if out.send(json!({"type":"daemon.status","running_tasks":running})).await.is_err() {
                    return;
                }
                last = Some(running);
            }
        }
    }
}

fn notification_kind(event: &hub::SessionRuntimeEvent) -> Option<&'static str> {
    use hub::SessionRuntimeEvent as E;
    match event {
        E::PermissionRequested(_) => Some("approval"),
        E::ClientToolRequested(_) | E::RoundLimitRequested(_) => Some("question"),
        E::Turn(data) => match data["status"].as_str() {
            Some("completed" | "succeeded" | "success") => Some("completed"),
            Some("failed" | "error") => Some("failed"),
            _ => None,
        },
        _ => None,
    }
}

fn keyed(prefix: &str, value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| format!("{prefix}:{s}"))
}

fn request_key(event: &hub::SessionRuntimeEvent) -> Option<String> {
    use hub::SessionRuntimeEvent as E;
    match event {
        E::PermissionRequested(data) => keyed("permission", &data["request"]["request_id"]),
        E::RoundLimitRequested(data) => keyed("round_limit", &data["request"]["request_id"]),
        E::ClientToolRequested(data) => keyed("client_tool", &data["call"]["invocation_id"]),
        _ => None,
    }
}

fn settled_notification(event: &hub::SessionRuntimeEvent) -> Option<(&'static str, String)> {
    use hub::SessionRuntimeEvent as E;
    match event {
        E::PermissionSettled(data) => {
            keyed("permission", &data["request_id"]).map(|id| ("approval", id))
        }
        E::RoundLimitSettled(data) => {
            keyed("round_limit", &data["request_id"]).map(|id| ("question", id))
        }
        E::ClientToolSettled(data) => {
            keyed("client_tool", &data["call"]["invocation_id"]).map(|id| ("question", id))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hub::SessionRuntimeEvent as E;

    #[test]
    fn settled_interactions_match_their_notification_requests() {
        let pairs = [
            (
                E::PermissionRequested(json!({"request":{"request_id":"a"}})),
                E::PermissionSettled(json!({"request_id":"a"})),
                "approval",
            ),
            (
                E::RoundLimitRequested(json!({"request":{"request_id":"a"}})),
                E::RoundLimitSettled(json!({"request_id":"a"})),
                "question",
            ),
            (
                E::ClientToolRequested(json!({"call":{"invocation_id":"a"}})),
                E::ClientToolSettled(json!({"call":{"invocation_id":"a"}})),
                "question",
            ),
        ];
        for (requested, settled, kind) in pairs {
            let key = request_key(&requested).unwrap();
            assert_eq!(notification_kind(&requested), Some(kind));
            assert_eq!(settled_notification(&settled), Some((kind, key)));
        }
        assert_ne!(
            request_key(&E::PermissionRequested(
                json!({"request":{"request_id":"a"}})
            )),
            request_key(&E::PermissionRequested(
                json!({"request":{"request_id":"b"}})
            ))
        );
    }
}
