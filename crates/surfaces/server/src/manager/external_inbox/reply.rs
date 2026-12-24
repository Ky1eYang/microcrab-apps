//! Read-only observations and persistent reply-store composition for root Sessions.
use super::{Manager, auth_error, denied};
use microcrab_protocol::application::WireError;
use microcrab_session::{
    Error,
    state::communication::{
        AgentId, SessionInteraction,
        inbox::{DeliveryStatus, ExternalCredentialIncarnation},
        reply::{DialogueReplyStore, DurableDialogueReply},
    },
};
use crate::storage::domain::SessionRecord;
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
    pub(crate) speaker_identity: String,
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
    _permit: OwnedSemaphorePermit,
}

fn missing() -> WireError {
    WireError::new(
        "not_found",
        "External dialogue has no matching committed admission",
    )
}

fn backend(_: Error) -> WireError {
    WireError::new(
        "storage_unavailable",
        "External dialogue storage is unavailable",
    )
}

impl Manager {
    pub(crate) fn register_sse_listener(
        &self,
        session_id: &str,
        alias: &str,
    ) -> SseListenerGuard {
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

    pub(in crate::manager) async fn close_internal_dialogue(
        &self,
        session_id: &str,
        alias: &str,
    ) {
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

    pub(crate) async fn close_external_dialogue_by_bearer(
        &self,
        session_id: &str,
        bearer: &str,
        alias: &str,
    ) -> Result<(), WireError> {
        if !crate::config::valid_id(session_id) {
            return Err(denied());
        }
        {
            let _lifecycle = self.journal_open_gate(session_id).lock_owned().await;
            let (record, _speaker) = self
                .lock_external_speaker_session(session_id)
                .await
                .map_err(auth_error)?;
            let credential = self
                .external_speaker_credential_locked(&record, bearer, super::CredentialUse::Observe)
                .await
                .map_err(auth_error)?
                .ok_or_else(missing)?;
            if crate::manager::deletion::tombstone::read(self, session_id)
                .await
                .is_some()
            {
                return Err(denied());
            }
            let path = self.config.data_dir.join("sessions").join(session_id);
            let point = self
                .child_checkpoint(&path, session_id)
                .await?
                .ok_or_else(missing)?;
            if !point.checkpoint.recover.state.communication.as_ref().is_some_and(|state| {
                state.identity.interaction == SessionInteraction::Persistent
            }) {
                return Err(missing());
            }
            let inbox = self
                .inspect_communication(&record, &point.checkpoint)
                .await?
                .ok_or_else(missing)?;
            let proof = ExternalCredentialIncarnation::new(*credential.witness());
            let _ = inbox
                .authenticated_external_dialogue(alias, &credential.identity, &proof)
                .map_err(backend)?
                .ok_or_else(missing)?;
            {
                let mut liveness = self
                    .external_messaging
                    .dialogue_liveness
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let entry = liveness
                    .entry((session_id.to_owned(), alias.to_owned()))
                    .or_default();
                entry.closed = true;
            }
        }
        self.settle_session_external_dialogue(session_id, alias)
            .await;
        Ok(())
    }

    /// End HTTP reply observers before the server waits on graceful connection drain.
    pub fn stop_external_reply_reads(&self) {
        self.permits.external_reply_stop.cancel();
    }

    pub(crate) fn external_reply_reader(
        self: &Arc<Self>,
        session_id: String,
        bearer: String,
        dialogue_id: String,
    ) -> Result<ReplyReader, WireError> {
        if self.permits.external_reply_stop.is_cancelled() {
            return Err(WireError::new("closed", "Server is shutting down"));
        }
        let permit = self
            .permits.external_reply
            .clone()
            .try_acquire_owned()
            .map_err(|_| WireError::new("capacity", "External dialogue read capacity reached"))?;
        Ok(ReplyReader {
            manager: self.clone(),
            session_id,
            bearer,
            dialogue_id,
            _permit: permit,
        })
    }
}

impl ReplyReader {
    pub(crate) fn stop(&self) -> CancellationToken {
        self.manager.permits.external_reply_stop.clone()
    }

    /// Emits a single observation under the same owner credential fence as revoke,
    /// and the same exact Session gate as delete. Never hold either across a wait
    /// for future updates or across HTTP backpressure.
    pub(crate) async fn observe<T>(
        &self,
        project: impl FnOnce(ReplySnapshot) -> T,
    ) -> Result<T, WireError> {
        let manager = &self.manager;
        let id = &self.session_id;
        tokio::select! {
            biased;
            _ = manager.permits.external_reply_stop.cancelled() => Err(WireError::new("closed", "Server is shutting down")),
            result = async {
                if !crate::config::valid_id(id) {
                    return Err(denied());
                }
                let _lifecycle = manager.journal_open_gate(id).lock_owned().await;
                let (record, _speaker) = manager.lock_external_speaker_session(id).await.map_err(auth_error)?;
                let credential = manager.external_speaker_credential_locked(
                    &record, &self.bearer, super::CredentialUse::Observe,
                ).await.map_err(auth_error)?;
                let credential = credential.ok_or_else(missing)?;
                if crate::manager::deletion::tombstone::read(manager, id).await.is_some() {
                    return Err(denied());
                }
                let path = manager.config.data_dir.join("sessions").join(id);
                let point = manager.child_checkpoint(&path, id).await?.ok_or_else(missing)?;
                let identity = point.checkpoint.recover.state.communication.as_ref()
                    .map(|state| &state.identity)
                    .filter(|identity| identity.interaction == SessionInteraction::Persistent)
                    .ok_or_else(missing)?;
                let inbox = manager.inspect_communication(&record, &point.checkpoint)
                    .await?.ok_or_else(missing)?;
                let proof = ExternalCredentialIncarnation::new(*credential.witness());
                let (receipt, key) = inbox.authenticated_external_dialogue(
                    &self.dialogue_id, &credential.identity, &proof,
                ).map_err(backend)?.ok_or_else(missing)?;
                let consumed = receipt.receipt.status == DeliveryStatus::Consumed;
                let reply = if consumed {
                    crate::storage::orchestrator::replies::AppDialogueReplies::new(
                        manager.storage.clone(),
                        &record.owner,
                        id,
                        identity.agent_id.clone(),
                    )
                    .load(&identity.agent_id, &key)
                    .await
                    .map_err(backend)?
                } else {
                    None
                };
                Ok(project(ReplySnapshot { consumed, speaker_identity: credential.identity, reply }))
            } => result,
        }
    }
}
