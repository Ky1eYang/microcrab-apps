//! Idle Session hibernation (capacity-triggered and timer-driven) with strict
//! in-memory safety fencing so no active turn, watcher, grant, cleanup obligation,
//! or live reference is ever evicted prematurely.
use super::{Managed, Manager, Slot, now};
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;

/// Check every in-memory obligation that must keep a `Managed` Session resident.
/// Returns the first active fence name when eviction must be skipped.
/// Caller holds `candidate.active` (via `try_lock`). Never blocks or awaits.
pub(in crate::manager) fn eviction_blocker(
    manager: &Manager,
    id: &str,
    candidate: &Slot,
    managed: &Managed,
) -> Option<&'static str> {
    // 1–4: No live subscribers, pending attach, activation in progress, concurrent close, or active operation.
    if managed.hub.subscriber_count() != 0 {
        return Some("subscriber");
    }
    if candidate.pending_attaches.load(Ordering::Acquire) != 0 {
        return Some("pending_attach");
    }
    if candidate.initializing.load(Ordering::Acquire) {
        return Some("initializing");
    }
    if managed.flags.closing.load(Ordering::Acquire) {
        return Some("closing");
    }
    if managed.hub.operation().is_some() {
        return Some("operation");
    }
    // 5–8: No running turn worker, command owner, child driver, or naming task.
    if !managed.worker.try_lock().is_ok_and(|w| w.is_none()) {
        return Some("worker");
    }
    if managed.commands.try_lock().is_err() {
        return Some("commands");
    }
    if !managed.child_drivers.try_lock().is_ok_and(|d| d.is_empty()) {
        return Some("child_drivers");
    }
    if !managed.naming.task.try_lock().is_ok_and(|t| t.is_none()) {
        return Some("naming");
    }
    // 9: No active or queued external inbox wake.
    let inbox = managed.session.inbox_snapshot();
    if inbox.active || !inbox.items.is_empty() {
        return Some("inbox");
    }
    // 10–12: No pending Ask, round-limit question, or active client-tool work.
    if managed.permission_ask.has_pending() {
        return Some("permission_ask");
    }
    if Manager::has_pending_on(&managed.round_limit) {
        return Some("round_limit");
    }
    if managed.client_tools.has_active_work() {
        return Some("client_tools");
    }
    // 13: No live child permission controller (delegated grants).
    if managed
        .live_child_controllers
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .any(|w| w.strong_count() > 0)
    {
        return Some("live_child_controllers");
    }
    // 14: No active Teamwork broker watcher on either target or coordinator session.
    if manager.teamwork_broker.has_active_dialogue_for_session(id) {
        return Some("teamwork_broker");
    }
    // 15–17: No active external messaging marker, open dialogue liveness, or speaker gate.
    if manager
        .external_messaging
        .markers
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|((_, sid), w)| sid == id && w.strong_count() > 0)
    {
        return Some("external_markers");
    }
    if manager
        .external_messaging
        .dialogue_liveness
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|((sid, _), l)| sid == id && !l.closed)
    {
        return Some("dialogue_liveness");
    }
    if manager
        .external_messaging
        .speaker_gates
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(id)
        .is_some_and(|w| w.strong_count() > 0)
    {
        return Some("speaker_gates");
    }
    // 18–21: No pending resolution cleanup, read Hub, child Journal, or open gate.
    if manager
        .resolution_cleanup
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys()
        .any(|(_, sid)| sid == id)
    {
        return Some("resolution_cleanup");
    }
    if manager
        .read_hubs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(id)
        .is_some_and(|w| w.strong_count() > 0)
    {
        return Some("read_hubs");
    }
    if manager
        .child_journals
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys()
        .any(|(_, root, child)| root == id || child == id)
    {
        return Some("child_journals");
    }
    if manager
        .journal_open_gates
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(id)
        .is_some_and(|w| w.strong_count() > 0)
    {
        return Some("journal_open_gates");
    }
    None
}

pub(super) fn can_evict_idle(
    manager: &Manager,
    id: &str,
    candidate: &Slot,
    managed: &Managed,
) -> bool {
    eviction_blocker(manager, id, candidate, managed).is_none()
}

fn prune_client_tool_owner(manager: &Manager, id: &str) {
    let mut owners = manager
        .client_tool_owners
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if owners.get(id).is_some_and(|cell| {
        Arc::strong_count(cell) == 1 && cell.get().is_none_or(|tools| Arc::strong_count(tools) == 1)
    }) {
        owners.remove(id);
    }
}

/// Evict unfenced idle sessions until registry length drops below `max_active_sessions`.
pub(super) async fn evict_for_capacity(
    manager: &Manager,
    exclude_id: &str,
    candidates: Vec<(String, Arc<Slot>)>,
) {
    for (idle_id, candidate) in candidates {
        if idle_id == exclude_id {
            continue;
        }
        let mut below_cap = false;
        let removed = if let Ok(mut active) = candidate.active.try_lock() {
            let can_remove = if let Some(managed) = active.as_ref() {
                if can_evict_idle(manager, &idle_id, &candidate, managed)
                    && manager.close_managed(managed).await.is_ok()
                {
                    *active = None;
                    true
                } else {
                    false
                }
            } else {
                !candidate.initializing.load(Ordering::Acquire)
                    && candidate.pending_attaches.load(Ordering::Acquire) == 0
            };
            if can_remove {
                // Canonical lock order matches `Manager::active()`: `slot.active -> registry`.
                let mut registry = manager
                    .registry
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let removed = if registry
                    .get(&idle_id)
                    .is_some_and(|current| Arc::ptr_eq(current, &candidate))
                {
                    registry.remove(&idle_id).is_some()
                } else {
                    false
                };
                below_cap = registry.len() < manager.config.max_active_sessions;
                removed
            } else {
                false
            }
        } else {
            false
        };
        if removed {
            prune_client_tool_owner(manager, &idle_id);
            manager.purge_caller_vault_key_by_session(&idle_id);
            if below_cap {
                break;
            }
        }
    }
}

impl Manager {
    /// Run one idle-timeout sweep across resident sessions. Returns evicted count.
    pub(super) async fn evict_idle_sessions_once(&self, max_idle_ms: u64) -> usize {
        if max_idle_ms == 0 || self.shutdown.closed.load(Ordering::Acquire) {
            return 0;
        }
        let candidates: Vec<(String, Arc<Slot>)> = self
            .registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(id, slot)| (id.clone(), slot.clone()))
            .collect();
        let mut evicted_count = 0usize;
        for (idle_id, candidate) in candidates {
            if self.shutdown.closed.load(Ordering::Acquire) {
                break;
            }
            let removed = if let Ok(mut active) = candidate.active.try_lock() {
                let can_remove = if let Some(managed) = active.as_ref() {
                    if let Some(blocker) = eviction_blocker(self, &idle_id, &candidate, managed) {
                        tracing::debug!(
                            event = "session.hibernation_skipped",
                            session_id = %idle_id,
                            blocker
                        );
                        candidate.touch();
                        false
                    } else if candidate.idle_ms(now()) >= max_idle_ms {
                        match self.close_managed(managed).await {
                            Ok(()) => {
                                *active = None;
                                true
                            }
                            Err(err) => {
                                tracing::warn!(
                                    event = "session.hibernation_close_failed",
                                    session_id = %idle_id,
                                    error = %err
                                );
                                false
                            }
                        }
                    } else {
                        false
                    }
                } else if candidate.initializing.load(Ordering::Acquire)
                    || candidate.pending_attaches.load(Ordering::Acquire) != 0
                {
                    candidate.touch();
                    false
                } else {
                    candidate.idle_ms(now()) >= max_idle_ms
                };
                if can_remove {
                    // Canonical lock order matches `Manager::active()`: `slot.active -> registry`.
                    let mut registry = self.registry.lock().unwrap_or_else(|e| e.into_inner());
                    if registry
                        .get(&idle_id)
                        .is_some_and(|current| Arc::ptr_eq(current, &candidate))
                    {
                        registry.remove(&idle_id).is_some()
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                candidate.touch();
                false
            };
            if removed {
                evicted_count += 1;
                prune_client_tool_owner(self, &idle_id);
                self.purge_caller_vault_key_by_session(&idle_id);
                tracing::info!(
                    event = "session.hibernated",
                    session_id = %idle_id,
                    idle_timeout_ms = max_idle_ms
                );
            }
        }
        evicted_count
    }

    pub(super) fn start_idle_hibernation_sweeper(self: &Arc<Self>) {
        let Some(secs) = self.config.idle_session_timeout_secs.filter(|&s| s > 0) else {
            return;
        };
        let max_idle_ms = secs.saturating_mul(1000);
        let tick = Duration::from_secs((secs / 4).clamp(1, 30));
        let stop = self.shutdown.hibernation_stop.clone();
        let manager = Arc::downgrade(self);
        let handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(tick);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            interval.tick().await;
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = interval.tick() => {
                        let Some(manager) = manager.upgrade() else {
                            break;
                        };
                        let _ = manager.evict_idle_sessions_once(max_idle_ms).await;
                    }
                }
            }
        });
        *self
            .shutdown
            .hibernation_task
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(handle);
    }
}
