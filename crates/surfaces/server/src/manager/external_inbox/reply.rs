//! Read-only observations and persistent reply-store composition for root Sessions.
use super::{A2aSessionAuth, Access, Manager, ReadCache, denied};
use crate::storage::domain::SessionRecord;
use microcrab_protocol::application::WireError;
use microcrab_session::{
    Error,
    state::communication::{
        AgentId,
        inbox::{DeliveryStatus, ExternalOperationMode},
        reply::{
            DialogueAdmissionKey, DialogueReplyStore, DurableDialogueReply, close_bound_dialogue,
        },
    },
};
use std::sync::Arc;
use tokio::sync::OwnedSemaphorePermit;
use tokio_util::sync::CancellationToken;

pub(in crate::manager) fn store_factory(
    storage: &crate::storage::app::AppStorage,
    record: &SessionRecord,
) -> impl FnOnce(&AgentId) -> Result<Arc<dyn DialogueReplyStore>, Error> + use<> {
    let storage = storage.clone();
    let (owner, id) = (record.owner.clone(), record.id.clone());
    move |agent| {
        Ok(Arc::new(
            crate::storage::orchestrator::replies::AppDialogueReplies::new(
                storage,
                owner,
                id,
                agent.clone(),
            ),
        ))
    }
}

/// Private input to the wire projector; do not serialize Core records or bindings.
pub(crate) struct ReplySnapshot {
    pub(crate) consumed: bool,
    pub(crate) operation_id: String,
    pub(crate) dialogue_id: Option<String>,
    pub(crate) message_id: Option<String>,
    pub(crate) reply: Option<DurableDialogueReply>,
}

/// Owns only its admission slot; dropping the body cannot interrupt or replay a Turn.
pub(crate) struct SseListenerGuard {
    manager: std::sync::Weak<Manager>,
    session_id: String,
    alias: String,
}

impl Drop for SseListenerGuard {
    fn drop(&mut self) {
        if let Some(manager) = self.manager.upgrade() {
            manager.unregister_sse_listener(&self.session_id, &self.alias);
        }
    }
}

/// Owns only its admission slot; dropping the body cannot interrupt or replay a Turn.
pub(crate) struct ReplyReader {
    manager: Arc<Manager>,
    session_id: String,
    bearer: String,
    pub(crate) dialogue_id: String,
    cache: tokio::sync::Mutex<ReadCache>,
    _permit: OwnedSemaphorePermit,
}

fn missing() -> WireError {
    WireError::new(
        "not_found",
        "External dialogue has no matching committed admission",
    )
}

fn backend(error: Error) -> WireError {
    tracing::warn!(reason = %error.diagnostic_reason(), "External dialogue storage read failed");
    WireError::new(
        "storage_unavailable",
        "External dialogue storage is unavailable",
    )
}

impl Manager {
    pub(crate) fn register_sse_listener(&self, session_id: &str, alias: &str) -> SseListenerGuard {
        let mut liveness = self
            .external_messaging
            .dialogue_liveness
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = liveness
            .entry((session_id.to_owned(), alias.to_owned()))
            .or_default();
        entry.sse_count = entry.sse_count.saturating_add(1);
        entry.disconnected_at = None;
        SseListenerGuard {
            manager: self.self_ref.clone(),
            session_id: session_id.to_owned(),
            alias: alias.to_owned(),
        }
    }

    fn unregister_sse_listener(&self, session_id: &str, alias: &str) {
        let mut liveness = self
            .external_messaging
            .dialogue_liveness
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = liveness.get_mut(&(session_id.to_owned(), alias.to_owned())) {
            entry.sse_count = entry.sse_count.saturating_sub(1);
            if entry.sse_count == 0 && entry.internal_subscribers == 0 && !entry.closed {
                entry.disconnected_at = Some(std::time::Instant::now());
            }
        }
    }

    pub(in crate::manager) fn register_internal_dialogue_subscriber(
        &self,
        session_id: &str,
        alias: &str,
    ) {
        let mut liveness = self
            .external_messaging
            .dialogue_liveness
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = liveness
            .entry((session_id.to_owned(), alias.to_owned()))
            .or_default();
        entry.internal_subscribers = entry.internal_subscribers.saturating_add(1);
        entry.disconnected_at = None;
    }

    pub(in crate::manager) fn unregister_internal_dialogue_subscriber(
        &self,
        session_id: &str,
        alias: &str,
    ) {
        let mut liveness = self
            .external_messaging
            .dialogue_liveness
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = liveness.get_mut(&(session_id.to_owned(), alias.to_owned())) {
            entry.internal_subscribers = entry.internal_subscribers.saturating_sub(1);
            if entry.sse_count == 0 && entry.internal_subscribers == 0 && !entry.closed {
                entry.disconnected_at = Some(std::time::Instant::now());
            }
        }
    }

    pub(in crate::manager) async fn close_internal_dialogue(&self, session_id: &str, alias: &str) {
        {
            let mut liveness = self
                .external_messaging
                .dialogue_liveness
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let entry = liveness
                .entry((session_id.to_owned(), alias.to_owned()))
                .or_default();
            entry.internal_subscribers = 0;
            entry.closed = true;
            entry.disconnected_at = None;
        }
        self.settle_session_external_dialogue(session_id, alias)
            .await;
    }

    pub(in crate::manager) fn is_dialogue_stale(
        &self,
        session_id: &str,
        alias: &str,
    ) -> Option<&'static str> {
        let liveness = self
            .external_messaging
            .dialogue_liveness
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = liveness.get(&(session_id.to_owned(), alias.to_owned()))?;
        if entry.closed {
            return Some("dialogue_stale: external peer explicitly closed this dialogue");
        }
        if entry.internal_subscribers == 0
            && entry.sse_count == 0
            && entry
                .disconnected_at
                .is_some_and(|at| at.elapsed() >= self.external_messaging.dialogue_grace)
        {
            return Some("dialogue_stale: external peer disconnected");
        }
        None
    }

    #[cfg(test)]
    pub(crate) fn mark_dialogue_disconnected_for_test(
        &self,
        session_id: &str,
        alias: &str,
        elapsed: std::time::Duration,
    ) {
        let mut liveness = self
            .external_messaging
            .dialogue_liveness
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = liveness
            .entry((session_id.to_owned(), alias.to_owned()))
            .or_default();
        entry.sse_count = 0;
        entry.internal_subscribers = 0;
        entry.disconnected_at = std::time::Instant::now().checked_sub(elapsed);
    }

    pub(in crate::manager) async fn settle_session_external_dialogue(
        &self,
        session_id: &str,
        alias: &str,
    ) {
        let slot = self
            .registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned();
        let session = if let Some(slot) = slot {
            slot.active
                .lock()
                .await
                .as_ref()
                .map(|managed| managed.session.clone())
        } else {
            None
        };
        if let Some(session) = session {
            let _ = session
                .close_external_dialogue(
                    alias,
                    microcrab_session::state::communication::reply::DialogueTerminalReason::Completed,
                )
                .await;
        }
    }

    /// End HTTP reply observers before the server waits on graceful connection drain.
    pub fn stop_external_reply_reads(&self) {
        self.permits.external_reply_stop.cancel();
    }

    pub(crate) fn reserve_external_reader(&self) -> Result<OwnedSemaphorePermit, WireError> {
        if self.permits.external_reply_stop.is_cancelled() {
            return Err(WireError::new("closed", "Server is shutting down"));
        }
        self.permits
            .external_reply
            .clone()
            .try_acquire_owned()
            .map_err(|_| WireError::new("capacity", "External dialogue read capacity reached"))
    }

    /// Backpressure short, concurrent replays before admission. A saturated stream
    /// pool cannot hold a sender forever or leave an unobservable mutation behind.
    pub(crate) async fn reserve_submission_reader(
        &self,
    ) -> Result<OwnedSemaphorePermit, WireError> {
        let wait = self.permits.external_reply.clone().acquire_owned();
        tokio::select! {
            biased;
            _ = self.permits.external_reply_stop.cancelled() => Err(WireError::new("closed", "Server is shutting down")),
            result = tokio::time::timeout(std::time::Duration::from_secs(5), wait) => result
                .map_err(|_| WireError::new("capacity", "External dialogue read capacity reached"))?
                .map_err(|_| WireError::new("closed", "Server is shutting down")),
        }
    }

    pub(in crate::manager) fn external_reply_reader(
        self: &Arc<Self>,
        session_id: String,
        bearer: String,
        dialogue_id: String,
    ) -> Result<ReplyReader, WireError> {
        Ok(ReplyReader {
            manager: self.clone(),
            session_id,
            bearer,
            dialogue_id,
            cache: Default::default(),
            _permit: self.reserve_external_reader()?,
        })
    }

    pub(crate) fn pinned_reply_reader(
        self: &Arc<Self>,
        auth: A2aSessionAuth,
        bearer: String,
        dialogue_id: String,
        operation: Option<String>,
        permit: OwnedSemaphorePermit,
    ) -> ReplyReader {
        ReplyReader {
            manager: self.clone(),
            session_id: auth.session_id.clone(),
            bearer,
            dialogue_id,
            cache: tokio::sync::Mutex::new(ReadCache {
                pinned: Some(auth),
                operation,
                ..Default::default()
            }),
            _permit: permit,
        }
    }

    pub(crate) async fn observe_external_operation<T>(
        &self,
        auth: &A2aSessionAuth,
        bearer: &str,
        operation: &str,
        derived: Option<&str>,
        project: impl FnOnce(ReplySnapshot) -> T,
    ) -> Result<T, WireError> {
        let access = self
            .external_access(&auth.session_id, bearer, Some(auth))
            .await?;
        let mut cache = ReadCache::default();
        cache.operation = Some(operation.to_owned());
        let (snapshot, _) = self
            .read_external_reply(&access, &mut cache, None, derived)
            .await?;
        Ok(project(snapshot))
    }

    /// Check both mutable heads around the verified admission and the atomic reply
    /// row. A moving head permits another read, never another append or settlement.
    async fn read_external_reply(
        &self,
        access: &Access,
        cache: &mut ReadCache,
        alias: Option<&str>,
        derived: Option<&str>,
    ) -> Result<(ReplySnapshot, Option<DialogueAdmissionKey>), WireError> {
        let absent = if alias.is_some() {
            missing
        } else {
            super::missing
        };
        let proof = access.auth.incarnation().ok_or_else(absent)?;
        for _ in 0..4 {
            let (row, heads) = self
                .read_external_row(access, cache, None, alias)
                .await?
                .ok_or_else(absent)?;
            let operation = row
                .authenticated_external_operation(&access.auth.identity, &proof)
                .map_err(backend)?
                .ok_or_else(absent)?;
            if let Some(id) = derived
                && !operation.binding.as_ref().is_some_and(|binding| {
                    binding.mode() == ExternalOperationMode::Derived && binding.correlation() == id
                })
            {
                return Err(absent());
            }
            let (dialogue_id, key) = operation.dialogue.unzip();
            if alias.is_some() && dialogue_id.as_deref() != alias {
                return Err(absent());
            }
            let consumed = operation.receipt.status == DeliveryStatus::Consumed;
            let reply = if let (true, Some(key)) = (consumed, key.as_ref()) {
                let agent = access.auth.agent.as_ref().ok_or_else(denied)?;
                #[cfg(test)]
                super::read_probe::record(|r| r.reply += 1);
                store_factory(&self.storage, &access.record)(agent)
                    .map_err(backend)?
                    .load(agent, key)
                    .await
                    .map_err(backend)?
            } else {
                None
            };
            if self.external_heads(&access.record).await? != heads {
                continue;
            }
            let operation_id = operation.receipt.operation_id;
            cache.operation = Some(operation_id.clone());
            cache.pinned = Some(access.auth.clone());
            let message_id = operation
                .binding
                .map(|binding| binding.correlation().to_owned());
            return Ok((
                ReplySnapshot {
                    consumed,
                    operation_id,
                    dialogue_id,
                    message_id,
                    reply,
                },
                key,
            ));
        }
        Err(WireError::new(
            "storage_unavailable",
            "Inbox changed while reading the external reply",
        ))
    }

    /// Own the mutation through durable acknowledgement even after the HTTP client disconnects.
    pub(crate) async fn close_external_dialogue_by_bearer(
        self: &Arc<Self>,
        auth: A2aSessionAuth,
        bearer: String,
        alias: String,
    ) -> Result<ReplySnapshot, WireError> {
        // Closing must remain possible while every long-lived reader is occupied.
        let permit = self
            .permits
            .session
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| WireError::new("closed", "Manager unavailable"))?;
        let manager = self.clone();
        self.track(async move {
            let _permit = permit;
            manager.close_external_owned(auth, &bearer, &alias).await
        })?
        .await
        .map_err(|_| uncertain())?
    }

    async fn close_external_owned(
        &self,
        auth: A2aSessionAuth,
        bearer: &str,
        alias: &str,
    ) -> Result<ReplySnapshot, WireError> {
        let id = &auth.session_id;
        let mut cache = ReadCache::default();
        loop {
            let access = self.external_access(id, bearer, Some(&auth)).await?;
            let (mut snapshot, key) = self
                .read_external_reply(&access, &mut cache, Some(alias), None)
                .await?;
            let key = key.ok_or_else(missing)?;
            if !snapshot.consumed || snapshot.reply.is_none() {
                return Err(not_ready());
            }
            let slot = self
                .registry
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(id)
                .cloned();
            let live = if let Some(slot) = &slot {
                // A restore may hold active while resolving a speaker. Always wait
                // outside both authority fences and revalidate the admission after it.
                let Ok(active) = slot.active.try_lock() else {
                    drop(access);
                    tokio::select! {
                        _ = self.permits.external_reply_stop.cancelled() => return Err(WireError::new("closed", "Server is shutting down")),
                        guard = slot.active.lock() => drop(guard),
                    }
                    continue;
                };
                active.as_ref().map(|managed| managed.session.clone())
            } else {
                None
            };
            let agent = access.auth.agent.as_ref().ok_or_else(denied)?;
            let outcome = if let Some(session) = live {
                if !session
                    .communication_identity()
                    .is_some_and(|identity| &identity.agent_id == agent)
                {
                    return Err(denied());
                }
                session.close_bound_dialogue(&key).await
            } else {
                let store = store_factory(&self.storage, &access.record)(agent).map_err(backend)?;
                close_bound_dialogue(store.as_ref(), agent, &key).await
            };
            let terminal = outcome.map_err(|error| {
                tracing::warn!(reason = %error.diagnostic_reason(), "Could not confirm external dialogue settlement");
                uncertain()
            })?.ok_or_else(not_ready)?;
            if terminal.terminal().is_none() {
                return Err(uncertain());
            }
            snapshot.reply = Some(terminal);
            let mut liveness = self
                .external_messaging
                .dialogue_liveness
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let entry = liveness
                .entry((id.to_owned(), alias.to_owned()))
                .or_default();
            entry.closed = true;
            entry.disconnected_at = None;
            return Ok(snapshot);
        }
    }
}

fn not_ready() -> WireError {
    WireError::new(
        "dialogue_not_ready",
        "The Task has no bound reply channel yet",
    )
}
fn uncertain() -> WireError {
    WireError::new(
        "outcome_unknown",
        "Observe the Task to determine the durable terminal state",
    )
}

impl ReplyReader {
    pub(crate) fn stop(&self) -> CancellationToken {
        self.manager.permits.external_reply_stop.clone()
    }

    /// Project a single observation under the same fences as revoke and delete.
    /// Locks never span network backpressure or a wait for future updates.
    pub(crate) async fn observe<T>(
        &self,
        project: impl FnOnce(ReplySnapshot) -> T,
    ) -> Result<T, WireError> {
        let manager = &self.manager;
        tokio::select! {
            biased;
            _ = manager.permits.external_reply_stop.cancelled() => Err(WireError::new("closed", "Server is shutting down")),
            result = async {
                let mut cache = self.cache.lock().await;
                let access = manager.external_access_cached(&self.session_id, &self.bearer, cache.pinned.as_ref(), Some(&cache)).await?;
                let (snapshot, _) = manager.read_external_reply(&access, &mut cache, Some(&self.dialogue_id), None).await?;
                Ok(project(snapshot))
            } => result,
        }
    }
}
