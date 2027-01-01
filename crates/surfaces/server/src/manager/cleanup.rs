//! Staged Session cleanup, quarantine receipts, and Manager shutdown drain.
use super::{Managed, Manager, Ordering, agent_init, assembly, bindings, naming, safe, view};
use crate::storage::domain::SessionRecord;
use microcrab_host_api::Host;
use microcrab_protocol::application::WireError;
use microcrab_session::Error;
use std::sync::Arc;
use tokio::task::JoinSet;

#[derive(Clone)]
pub(super) struct ManagedCleanup {
    // Each owner runs once, so this list is bounded by the nine cleanup stages.
    // Retained failures are the sole authority for sticky quarantine across retries.
    failures: Vec<CleanupFailure>,
    pub(super) session_failure: Option<CleanupDetail>,
    reconciliation_failure: Option<CleanupDetail>,
}
#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CleanupStage {
    TurnOwner,
    ChildTurns,
    ToolTaskEvents,
    StatisticsEvents,
    Naming,
    Children,
    ClientTools,
    Ledger,
    Aggregate,
    Auditor,
}
#[derive(Clone, serde::Serialize)]
pub(super) struct CleanupDetail {
    pub(super) code: String,
    pub(super) message: String,
}
impl CleanupDetail {
    fn known(code: &'static str, message: &'static str) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
    fn from_error(error: Error) -> Self {
        let error = safe(error);
        Self {
            code: error.code,
            message: error.message,
        }
    }
    pub(super) fn from_join(error: tokio::task::JoinError) -> Self {
        // Never format JoinError: its Display text can include a private panic payload.
        let (code, message) = if error.is_panic() {
            ("panic", "Cleanup owner panicked")
        } else if error.is_cancelled() {
            ("cancelled", "Cleanup owner was cancelled")
        } else {
            ("join_failed", "Cleanup owner join failed")
        };
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}
#[derive(Clone, serde::Serialize)]
pub(super) struct CleanupFailure {
    stage: CleanupStage,
    #[serde(flatten)]
    detail: CleanupDetail,
}
impl ManagedCleanup {
    pub(super) fn wire_error(&self) -> WireError {
        let mut details = serde_json::json!({
            "reason": "cleanup_pending",
            "quarantined": true,
            "cleanup_failures": self.failures,
            "sticky_failure": self.sticky_failure(),
            "session_cleanup_unresolved": self.session_failure.is_some(),
        });
        if let Some(failure) = self.session_failure.as_ref() {
            details["session_cleanup_failure"] = serde_json::json!(failure);
        }
        if let Some(failure) = self.reconciliation_failure.as_ref() {
            details["reconciliation_failure"] = serde_json::json!(failure);
        }
        let mut error = WireError::new("operation_failed", "Session cleanup has not completed");
        error.details = Some(Box::new(details));
        error
    }
    fn sticky_failure(&self) -> bool {
        !self.failures.is_empty()
    }
    fn retain(&mut self, stage: CleanupStage, result: Result<(), Error>) {
        if let Err(error) = result {
            self.failures.push(CleanupFailure {
                stage,
                detail: CleanupDetail::from_error(error),
            });
        }
    }
    fn retain_join(&mut self, stage: CleanupStage, result: Result<(), tokio::task::JoinError>) {
        if let Err(error) = result {
            self.failures.push(CleanupFailure {
                stage,
                detail: CleanupDetail::from_join(error),
            });
        }
    }
}

impl Manager {
    pub(super) async fn abort_activation(
        &self,
        managed: &Arc<Managed>,
        active: &mut Option<Arc<Managed>>,
        cause: WireError,
    ) -> WireError {
        managed.flags.faulted.store(true, Ordering::Release);
        // Never publish an uncommitted pre-CAS record revision into the Hub.
        match self
            .close_managed_with_policy(managed, false, false, false)
            .await
        {
            Ok(()) => {
                *active = None;
                cause
            }
            Err(cleanup) => {
                // Keep the exact owner reachable for explicit cleanup reconciliation.
                *active = Some(managed.clone());
                let mut failure = cleanup.wire_error();
                if let Some(details) = &mut failure.details {
                    details["cause"] = serde_json::json!(cause);
                }
                failure
            }
        }
    }
    pub(super) async fn close_managed(&self, managed: &Managed) -> Result<(), Error> {
        self.close_managed_owned(managed, false)
            .await
            .map_err(|cleanup| {
                tracing::warn!(
                    target: "microcrab_server::manager",
                    cleanup = ?cleanup.wire_error(),
                    "session cleanup failed during close_managed"
                );
                Error::lifecycle("Session cleanup failed")
            })
    }
    async fn cleanup_route_generation(&self, managed: &Managed) -> Result<u64, CleanupDetail> {
        let record = managed.record.lock().await.clone();
        self.cleanup_generation(&record, &managed.host).await
    }
    pub(super) async fn cleanup_generation(
        &self,
        record: &SessionRecord,
        retained: &Arc<dyn Host>,
    ) -> Result<u64, CleanupDetail> {
        if self.embedded {
            return Ok(0);
        }
        // Reuse immutable pin and owner checks. Readiness must belong to the same
        // retained transport generation before and after cleanup acknowledgement.
        let host = self
            .session_host(record)
            .await
            .map_err(CleanupDetail::from_error)?;
        if !Arc::ptr_eq(&host, retained) {
            return Err(CleanupDetail::known(
                "identity_changed",
                "Cleanup Host identity changed",
            ));
        }
        if !agent_init::defer_for_record(self, record) {
            return Ok(0);
        }
        fn ready_generation<C>(route: &bindings::Route<C>, owner: &str) -> Option<u64> {
            (route.owner == owner && route.ready && route.remote.is_ready())
                .then_some(route.generation)
        }
        let generation = if let Some(project) = record.project_id.as_ref() {
            self.routes
                .lock()
                .await
                .get(project)
                .and_then(|route| ready_generation(route, &record.owner))
        } else {
            self.conversation_routes
                .lock()
                .await
                .get(&record.id)
                .and_then(|route| ready_generation(route, &record.owner))
        };
        generation
            .ok_or_else(|| CleanupDetail::known("host_not_ready", "Cleanup Host is not ready"))
    }
    pub(super) async fn close_managed_owned(
        &self,
        managed: &Managed,
        reconcile: bool,
    ) -> Result<(), ManagedCleanup> {
        self.close_managed_with_policy(managed, reconcile, false, true)
            .await
    }
    pub(super) async fn close_managed_for_delete(
        &self,
        managed: &Managed,
    ) -> Result<(), ManagedCleanup> {
        self.close_managed_with_policy(managed, true, true, true)
            .await
    }
    async fn close_managed_with_policy(
        &self,
        managed: &Managed,
        reconcile: bool,
        discard_snapshot: bool,
        publish_closed: bool,
    ) -> Result<(), ManagedCleanup> {
        // Return failure evidence under the same guard that determines the outcome;
        // a later explicit reconciliation may replace the cached Session failure.
        let mut cleanup = managed.cleanup.lock().await;
        if let Some(result) = cleanup.as_mut() {
            if reconcile && result.session_failure.is_some() {
                // This describes the current explicit attempt, not a historical route failure.
                result.reconciliation_failure = None;
                let generation = match self.cleanup_route_generation(managed).await {
                    Ok(generation) => generation,
                    Err(error) => {
                        result.reconciliation_failure = Some(error);
                        return Err(result.clone());
                    }
                };
                let settled = if discard_snapshot {
                    managed.session.settle_for_delete(true).await
                } else {
                    managed.session.reconcile_close().await
                };
                let checked = self
                    .cleanup_route_generation(managed)
                    .await
                    .and_then(|current| {
                        if current == generation {
                            Ok(())
                        } else {
                            Err(CleanupDetail::known(
                                "generation_changed",
                                "Cleanup Host generation changed",
                            ))
                        }
                    });
                if let Err(error) = checked {
                    result.reconciliation_failure = Some(error);
                    // A Session acknowledgement cannot supersede a failed Host fence.
                    if let Err(error) = settled {
                        result.session_failure = Some(CleanupDetail::from_error(error));
                    }
                    return Err(result.clone());
                }
                result.session_failure = settled.err().map(CleanupDetail::from_error);
            }
            return if result.sticky_failure() || result.session_failure.is_some() {
                Err(result.clone())
            } else {
                Ok(())
            };
        }
        // Foreground cancellation cannot wait behind a submitted naming CAS.
        managed.flags.closing.store(true, Ordering::Release);
        managed
            .session
            .interrupt_with_reason(microcrab_session::InterruptReason::SessionClosed);
        managed.flags.close_token.cancel();
        managed.hub.interrupt_operation();
        let gate = managed.commands.lock().await;
        let naming_result = naming::stop(managed).await;
        managed.permission_ask.close();
        managed.round_limit.close();
        drop(gate);
        let mut result = ManagedCleanup {
            failures: Vec::with_capacity(9),
            session_failure: None,
            reconciliation_failure: None,
        };
        if let Some(worker) = managed.worker.lock().await.take() {
            result.retain_join(CleanupStage::TurnOwner, worker.await);
        }
        {
            let mut drivers = managed.child_drivers.lock().await;
            while let Some(joined) = drivers.join_next().await {
                match joined {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => result.failures.push(CleanupFailure {
                        stage: CleanupStage::ChildTurns,
                        detail: CleanupDetail {
                            code: error.code,
                            message: error.message,
                        },
                    }),
                    Err(error) => result.failures.push(CleanupFailure {
                        stage: CleanupStage::ChildTurns,
                        detail: CleanupDetail::from_join(error),
                    }),
                }
            }
        }
        if let Some(worker) = managed.tool_task_events.lock().await.take() {
            result.retain_join(CleanupStage::ToolTaskEvents, worker.await);
        }
        if let Some(worker) = managed.statistics_events.lock().await.take() {
            result.retain_join(CleanupStage::StatisticsEvents, worker.await);
        }
        result.retain_join(CleanupStage::Naming, naming_result);
        result.retain(CleanupStage::Children, managed.children.close().await);
        result.session_failure = if discard_snapshot {
            managed.session.settle_for_delete(false).await
        } else {
            managed.session.close().await
        }
        .err()
        .map(CleanupDetail::from_error);
        {
            let sid = managed.record.lock().await.id.clone();
            self.purge_caller_vault_key_by_session(&sid);
        }
        if let Err(error) = managed.client_tools.settle_all("session_closed").await
            && !(discard_snapshot && matches!(error, Error::Closed))
        {
            result.retain(CleanupStage::ClientTools, Err(error));
        }
        if let Err(error) = managed.ledger.close().await
            && !(discard_snapshot && matches!(error, Error::Closed))
        {
            result.retain(CleanupStage::Ledger, Err(error));
        }
        if let Err(error) = managed.aggregate.close().await
            && !(discard_snapshot && matches!(error, Error::Closed))
        {
            result.retain(CleanupStage::Aggregate, Err(error));
        }
        if let Some(recorder) = managed.hub.recording()
            && let Err(error) = recorder.close().await
            && !(discard_snapshot && matches!(error, Error::Closed))
        {
            managed.hub.display_failed(safe(error).message);
        }
        if let Err(error) = managed.auditor.close().await
            && !(discard_snapshot && error.0 == microcrab_session::SESSION_RETIRED_AUDIT_SENTINEL)
        {
            result.retain(
                CleanupStage::Auditor,
                Err(Error::audit_with_private(
                    "audit cleanup failed",
                    microcrab_protocol::diagnostic::describe(&error, 1800),
                )),
            );
        }
        let outcome = if result.sticky_failure() || result.session_failure.is_some() {
            Err(result.clone())
        } else {
            Ok(())
        };
        *cleanup = Some(result);
        if publish_closed {
            let record = managed.record.lock().await;
            managed.hub.session(view::session(
                self,
                &record,
                self.config.legacy_model(),
                "closed",
            ));
        }
        outcome
    }
    /// Stop stateless relay requests before HTTP graceful drain.
    pub(super) async fn shutdown_inner(&self) -> Result<(), Error> {
        self.stop_relay();
        self.stop_external_reply_reads();
        self.teamwork_broker.stop_all();
        let _shutdown = self.shutdown.gate.lock().await;
        if let Some(result) = self
            .shutdown
            .result
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
        {
            return result
                .clone()
                .map_err(|error| Error::Lifecycle(error.into()));
        }
        self.shutdown.hibernation_stop.cancel();
        let hibernation_task = self
            .shutdown
            .hibernation_task
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(handle) = hibernation_task {
            let _ = handle.await;
        }
        let mut tasks = {
            let mut accepted = self
                .shutdown
                .tasks
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            self.shutdown.closed.store(true, Ordering::Release);
            self.permits.session.close();
            self.permits.control.close();
            std::mem::replace(&mut *accepted, JoinSet::new())
        };
        let initial: Vec<_> = self
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .values()
            .cloned()
            .collect();
        for slot in initial {
            if let Ok(active) = slot.active.try_lock()
                && let Some(managed) = active.as_ref()
            {
                managed
                    .session
                    .interrupt_with_reason(microcrab_session::InterruptReason::SessionClosed);
            }
        }
        let mut failure = None;
        while let Some(result) = tasks.join_next().await {
            if result.is_err() {
                failure.get_or_insert(Error::Protocol("command owner failed".into()));
            }
        }
        if let Err(error) = assembly::resolution::shutdown_cleanup(self).await {
            failure.get_or_insert(error);
        }
        let slots: Vec<_> = self
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .values()
            .cloned()
            .collect();
        for slot in slots {
            if let Some(managed) = slot.active.lock().await.as_ref()
                && let Err(error) = self.close_managed(managed).await
                && failure.is_none()
            {
                failure = Some(error);
            }
        }
        self.child_journals
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
        self.stop_direct_hosts().await;
        // Keep authenticated Host routes alive until owned cleanup has received
        // its acknowledgements; detaching first creates our own containment loss.
        {
            let mut routes = self.routes.lock().await;
            for route in routes.values_mut() {
                route.ready = false;
                route.remote.detach(route.generation);
            }
        }
        {
            let mut routes = self.conversation_routes.lock().await;
            for route in routes.values_mut() {
                route.ready = false;
                route.remote.detach(route.generation);
            }
        }
        if let Err(error) = self.dashboard.close().await
            && failure.is_none()
        {
            failure = Some(error);
        }
        if let Err(error) = self.model_metadata.close().await
            && failure.is_none()
        {
            failure = Some(error);
        }
        if let Err(error) = self.relay_keys.close().await
            && failure.is_none()
        {
            failure = Some(error);
        }
        if let Err(error) = self.configuration.close().await
            && failure.is_none()
        {
            failure = Some(error);
        }
        if let Err(error) = self.teamworks.close().await
            && failure.is_none()
        {
            failure = Some(error);
        }
        if let Err(error) = self.directory.close().await
            && failure.is_none()
        {
            failure = Some(error);
        }
        if let Err(error) = self.personal_library.close().await
            && failure.is_none()
        {
            failure = Some(error);
        }
        if let Err(error) = self.storage.drain().await
            && failure.is_none()
        {
            failure = Some(crate::storage::orchestrator::map_store_error(error));
        }
        let result = failure.map_or(Ok(()), Err);
        if result.is_ok() {
            self.deployment
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
        }
        *self
            .shutdown
            .result
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(
            result
                .as_ref()
                .map(|_| ())
                .map_err(|_| "Manager cleanup failed".into()),
        );
        result
    }
}
