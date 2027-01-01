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
                let Some(managed) = active.as_ref() else { continue };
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
                                let _ = out.try_send(json!({
                                    "type":"daemon.notification",
                                    "session_id":id,
                                    "kind":kind
                                }));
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
