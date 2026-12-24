//! A new pinned Session has no Journal execution owner until its Guest has
//! supplied the initial catalog. Reserve the operation before dispatch.
use super::{
    ComponentCatalog, Error, Host, MainComponent, Manager, PreparedAgent, ResolveBootstrap, Runtime,
};
use crate::manager::{agent_init, commands, now, prompt_defaults, safe};
use microcrab_protocol::application::WireError;
use microcrab_session::{
    Limits, SessionState,
    runtime::{
        execution::{ToolOutput, process::ProcessRegistry},
        tool::{DenyAll, ToolContext},
    },
};
use crate::storage::domain::SessionRecord;
use serde_json::json;
use std::sync::Arc;

// SessionRecord.pending_resolution points to session.create, not to a Guest attempt.
// OperationRecord owns command outcome; these owner-scoped keys fence Guest effects:
// initial attempt by Session (rebuilds by Session:operation), restore attempts by
// Session:operation, the unpublished restore pointer by Session, and the exact
// process cleanup witness that must survive publication failure or deletion.
const RECEIPT: &str = "session_initial_resolve";
const RESTORE: &str = "session_restore_resolve";
const UNPUBLISHED: &str = "session_restore_pending";
const CLEANUP: &str = "session_resolve_cleanup";

pub(super) struct ResolveFreshInput<'a> {
    pub(super) limits: Limits,
    pub(super) operation_id: &'a str,
    pub(super) bootstrap: Option<ResolveBootstrap>,
    pub(super) route: &'a agent_init::ExecutionRoute,
}

/// Keep the actual Core owner, never reconstruct a process handle from disk.
pub(in crate::manager) struct PendingCleanup {
    record: SessionRecord,
    host: Arc<dyn Host>,
    processes: Arc<ProcessRegistry>,
    operation_id: String,
    generation: u64,
}

fn cleanup_pending(reason: &str) -> WireError {
    WireError::new("cleanup_pending", reason)
}

impl PendingCleanup {
    async fn retired(&self, manager: &Manager) -> bool {
        if self.generation == 0 {
            return false;
        }
        fn detached<C>(
            route: Option<&crate::manager::bindings::Route<C>>,
            generation: u64,
        ) -> bool {
            route.is_none_or(|route| route.generation != generation || !route.remote.is_connected())
        }
        match &self.record.project_id {
            Some(project) => detached(manager.routes.lock().await.get(project), self.generation),
            None => detached(
                manager
                    .conversation_routes
                    .lock()
                    .await
                    .get(&self.record.id),
                self.generation,
            ),
        }
    }

    pub(in crate::manager) async fn retain(
        manager: &Manager,
        record: &SessionRecord,
        host: Arc<dyn Host>,
        processes: Arc<ProcessRegistry>,
        operation_id: &str,
        generation: u64,
    ) -> Result<(), Error> {
        let owner = &record.owner;
        let id = &record.id;
        let marker = json!({"operation_id":operation_id, "server_instance":manager.instance,
            "connection_generation":generation});
        let key = (owner.clone(), id.clone());
        let entry = Arc::new(Self {
            record: record.clone(),
            host,
            processes,
            operation_id: operation_id.to_owned(),
            generation,
        });
        // A remote close has already failed. Retain its live owner even if
        // reading or publishing the cleanup marker fails. Never replace another.
        let insert_live = || {
            let mut pending = manager
                .resolution_cleanup
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let std::collections::hash_map::Entry::Vacant(slot) =
                pending.entry(key.clone())
            else {
                return Err(Error::lifecycle("Previous Resolve cleanup still pending"));
            };
            slot.insert(entry.clone());
            Ok(())
        };
        let previous = match manager.configuration.get(owner, CLEANUP, id).await {
            Ok(previous) => previous,
            Err(error) => {
                if generation != 0 {
                    let _ = insert_live();
                }
                return Err(error);
            }
        };
        if previous.as_ref().is_some_and(|entry| entry.value.is_some()) {
            return Err(Error::lifecycle("Previous Resolve cleanup still pending"));
        }
        insert_live()?;
        if let Err(error) = manager
            .configuration
            .compare_exchange(
                owner,
                CLEANUP,
                id,
                previous.map_or(0, |entry| entry.revision),
                Some(marker),
            )
            .await
        {
            if generation == 0 {
                let mut pending = manager
                    .resolution_cleanup
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if pending
                    .get(&key)
                    .is_some_and(|current| Arc::ptr_eq(current, &entry))
                {
                    pending.remove(&key);
                }
            }
            return Err(error);
        }
        Ok(())
    }
}

/// Accepted commands have joined. Do not retry live or embedded cleanup on shutdown.
pub(in crate::manager) async fn shutdown_cleanup(manager: &Manager) -> Result<(), Error> {
    let owners: Vec<_> = manager
        .resolution_cleanup
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .cloned()
        .collect();
    for pending in owners {
        if pending.retired(manager).await {
            settle_cleanup(manager, &pending.record.owner, &pending.record.id)
                .await
                .map_err(|error| Error::Lifecycle(error.message.into()))?;
        }
    }
    if !manager
        .resolution_cleanup
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_empty()
    {
        return Err(Error::lifecycle(
            "Initial Agent resolution still owns unacknowledged process cleanup",
        ));
    }
    Ok(())
}

/// Called under the Journal gate or by the sole deletion worker after removal.
/// Retain the original route witness even after the directory record is gone.
pub(in crate::manager) async fn settle_cleanup(
    manager: &Manager,
    owner: &str,
    id: &str,
) -> Result<(), WireError> {
    let key = (owner.to_owned(), id.to_owned());
    let pending = manager
        .resolution_cleanup
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned();
    let marker = manager
        .configuration
        .get(owner, CLEANUP, id)
        .await
        .map_err(safe)?;
    let outstanding = marker.as_ref().and_then(|entry| entry.value.as_ref());
    if let (Some(pending), Some(value)) = (&pending, outstanding)
        && (value["operation_id"] != pending.operation_id
            || value["server_instance"] != manager.instance
            || value["connection_generation"] != pending.generation)
    {
        return Err(cleanup_pending(
            "Resolve cleanup belongs to a different operation, controller or Server instance",
        ));
    }
    // A remote controller owns its own disconnect sweep. Never transport
    // process handles to a replacement connection, even on the same proxy.
    let retired = match &pending {
        Some(original) => original.retired(manager).await,
        None => outstanding.is_some_and(|value| {
            value["connection_generation"]
                .as_u64()
                .is_some_and(|g| g > 0)
                && value["server_instance"]
                    .as_str()
                    .is_some_and(|id| id != manager.instance)
        }),
    };
    if retired {
        if let Some(entry) = marker.as_ref().filter(|entry| entry.value.is_some()) {
            manager
                .configuration
                .compare_exchange(owner, CLEANUP, id, entry.revision, None)
                .await
                .map_err(safe)?;
        }
        manager
            .resolution_cleanup
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        return Ok(());
    }
    let Some(pending) = pending else {
        return if outstanding.is_some() {
            Err(cleanup_pending(
                "Original Resolve process owner unavailable; release acknowledgement is required",
            ))
        } else {
            Ok(())
        };
    };
    let record = &pending.record;
    let generation = manager
        .cleanup_generation(record, &pending.host)
        .await
        .map_err(|detail| cleanup_pending(&detail.message))?;
    if generation != pending.generation {
        return Err(cleanup_pending("Resolve controller changed before cleanup"));
    }
    pending
        .processes
        .reconcile_close()
        .await
        .map_err(|error| cleanup_pending(&safe(error).message))?;
    if manager
        .cleanup_generation(record, &pending.host)
        .await
        .map_err(|detail| cleanup_pending(&detail.message))?
        != generation
    {
        return Err(cleanup_pending(
            "Host route changed during initial Resolve cleanup",
        ));
    }
    if let Some(entry) = marker
        && entry.value.is_some()
    {
        manager
            .configuration
            .compare_exchange(&record.owner, CLEANUP, &record.id, entry.revision, None)
            .await
            .map_err(safe)?;
    }
    manager
        .resolution_cleanup
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&key);
    Ok(())
}

pub(in crate::manager) async fn has_initial_evidence(
    manager: &Manager,
    owner: &str,
    id: &str,
) -> Result<bool, WireError> {
    Ok(manager
        .configuration
        .get(owner, RECEIPT, id)
        .await
        .map_err(safe)?
        .is_some())
}

pub(in crate::manager) async fn interrupted(
    manager: &Manager,
    record: &SessionRecord,
) -> Result<bool, WireError> {
    if record.pending_resolution.is_none() {
        return Ok(record.agent.is_some()
            && manager
                .configuration
                .get(&record.owner, UNPUBLISHED, &record.id)
                .await
                .map_err(safe)?
                .is_some_and(|entry| entry.value.is_some()));
    }
    Ok(manager
        .configuration
        .get(&record.owner, RECEIPT, &record.id)
        .await
        .map_err(safe)?
        .is_some())
}

/// Only a settled, never-dispatched attempt with no older interruption can wait
/// for the original Host. Missing or uncertain evidence is not a retry permit.
pub(in crate::manager) async fn undispatched_restore(
    manager: &Manager,
    owner: &str,
    id: &str,
    operation: &str,
) -> Result<bool, WireError> {
    let attempt = manager
        .configuration
        .get(owner, RESTORE, &format!("{id}:{operation}"))
        .await
        .map_err(safe)?
        .and_then(|entry| entry.value);
    Ok(attempt.is_some_and(|value| {
        value["status"] == "failed"
            && value["dispatched"] == false
            && value["cleanup_pending"] != true
    }) && manager
        .configuration
        .get(owner, UNPUBLISHED, id)
        .await
        .map_err(safe)?
        .is_some_and(|entry| entry.value.is_none()))
}

/// The Journal gate orders this pointer with publication. Attempt receipts
/// remain immutable when an explicit retry replaces an interrupted attempt.
pub(in crate::manager) async fn publish_restore(
    manager: &Manager,
    owner: &str,
    id: &str,
    operation: &str,
) -> Result<(), WireError> {
    let pending = manager
        .configuration
        .get(owner, UNPUBLISHED, id)
        .await
        .map_err(safe)?
        .filter(|entry| entry.value.as_ref().and_then(|v| v.as_str()) == Some(operation))
        .ok_or_else(|| {
            WireError::new(
                "operation_conflict",
                "Restore operation changed before publication",
            )
        })?;
    manager
        .configuration
        .compare_exchange(owner, UNPUBLISHED, id, pending.revision, None)
        .await
        .map_err(safe)?;
    Ok(())
}

/// A fork never owns a create receipt. Its first admitted Resolve leaves a
/// restore pointer (cleared on publication, retained on interruption).
pub(in crate::manager) async fn validate_initial_identity(
    manager: &Manager,
    record: &SessionRecord,
) -> Result<(), WireError> {
    let Some(entry) = manager
        .configuration
        .get(&record.owner, RECEIPT, &record.id)
        .await
        .map_err(safe)?
    else {
        // Forks have a selected head and execution pin, not a create receipt.
        return Ok(());
    };
    let value = entry.value.ok_or_else(|| {
        WireError::new("operation_conflict", "Missing initial resolution evidence")
    })?;
    if value["session_id"] != record.id || value["agent"].as_str() != record.agent.as_deref() {
        return Err(WireError::new(
            "operation_conflict",
            "Initial resolution evidence belongs to another Session or Agent",
        ));
    }
    Ok(())
}

fn validate_evidence(
    value: &serde_json::Value,
    record: &SessionRecord,
    operation: &str,
    digest: &str,
) -> Result<(), WireError> {
    let subject = microcrab_session::policy::InvocationSubject::AgentLifecycle {
        component: digest.to_owned(),
        event: "resolve".into(),
    };
    if !(value["operation_id"] == operation
        && value["call_id"] == format!("resolve:{operation}")
        && value["subject"] == json!(subject)
        && value["execution_id"].as_u64().is_some_and(|id| id > 0)
        && matches!(
            value["status"].as_str(),
            Some("intent" | "resolved" | "failed")
        )
        && value["session_id"] == record.id
        && value["agent"].as_str() == record.agent.as_deref()
        && value["mode"].as_str() == record.mode.as_deref())
    {
        return Err(WireError::new(
            "operation_conflict",
            "Initial resolution evidence does not match the Session",
        ));
    }
    Ok(())
}

impl PreparedAgent {
    /// Called only by explicit open, with the Journal gate and slot held.
    pub(in crate::manager) async fn open_pending(
        manager: &Manager,
        mut record: SessionRecord,
        rebuild: Option<&str>,
        route: &agent_init::ExecutionRoute,
    ) -> Result<(SessionRecord, Self, bool), WireError> {
        let evidence = manager
            .configuration
            .get(&record.owner, RECEIPT, &record.id)
            .await
            .map_err(safe)?;
        if evidence.is_some() != rebuild.is_some() {
            return Err(agent_init::rebuild_required());
        }
        route.validate()?;
        let conflict = || {
            WireError::new(
                "operation_conflict",
                "Pending Agent resolution does not match its creation receipt",
            )
        };
        let operation = record.pending_resolution.as_deref().ok_or_else(conflict)?;
        let receipt = manager
            .directory
            .get_operation(&record.owner, operation)
            .await
            .map_err(safe)?
            .filter(|entry| {
                entry.session_id == record.id
                    && entry.method == commands::SESSION_CREATE
                    && (entry.status == "completed"
                        || (!agent_init::defer_for_record(manager, &record)
                            && matches!(
                                entry.status.as_str(),
                                "accepted" | "failed" | "interrupted"
                            )))
            })
            .ok_or_else(conflict)?;
        let host = manager.session_host(&record).await.map_err(safe)?;
        let (digest, discovery) = if manager.embedded {
            manager
                .pins
                .component(&record.id)
                .await
                .map_err(safe)?
                .map(|p| (p.component_digest, p.discovery_digest))
        } else if record.project_id.is_some() {
            manager
                .pins
                .session(&record.id)
                .await
                .map_err(safe)?
                .map(|p| (p.component_digest, p.discovery_digest))
        } else {
            manager
                .pins
                .conversation_session(&record.id)
                .await
                .map_err(safe)?
                .map(|p| (p.component_digest, p.discovery_digest))
        }
        .ok_or_else(conflict)?;
        let digest = digest.ok_or_else(conflict)?;
        if receipt
            .result
            .as_ref()
            .and_then(|result| result["component"].as_str())
            != Some(&digest)
        {
            return Err(conflict());
        }
        if let Some(entry) = evidence {
            validate_evidence(
                entry.value.as_ref().ok_or_else(conflict)?,
                &record,
                operation,
                &digest,
            )?;
            settle_cleanup(manager, &record.owner, &record.id).await?;
        }
        let head = manager
            .inspect_detached_head(&record.id)
            .await
            .map_err(safe)?;
        let bootstrap = if let Some(point) = &head {
            let recover = &point.checkpoint.recover;
            if rebuild.is_none()
                || point.parent.is_some()
                || point.cursor.session_id != record.id
                || point.checkpoint.session_id != record.id
                || recover.state.agent_startup()
                    != microcrab_session::state::AgentStartup::PendingCreate
                || recover.state.selected_mode != record.mode
                || recover.continuation.is_some()
                || !recover.context.items.is_empty()
                || recover.prompt_config.is_none()
            {
                return Err(WireError::new(
                    "operation_conflict",
                    "Agent rebuild requires an unstarted initial checkpoint",
                ));
            }
            Some(ResolveBootstrap::from_recover(recover).map_err(safe)?)
        } else {
            None
        };
        let sources = manager
            .resolve_owner_agent_sources(&record.owner, false)
            .await;
        let component = tokio::task::spawn_blocking(move || {
            super::main_components(sources)
                .0
                .into_iter()
                .find(|c| c.digest == digest)
                .ok_or_else(|| super::pinned_component_unavailable(&digest))
        })
        .await
        .map_err(|_| WireError::new("operation_failed", "Agent catalog worker failed"))?
        .map_err(safe)?;
        if component.discovery_digest().map_err(safe)? != discovery {
            return Err(conflict());
        }
        let snapshot = manager
            .configuration
            .get(&record.owner, "session_effective", &record.id)
            .await
            .map_err(safe)?
            .and_then(|saved| saved.value)
            .ok_or_else(|| {
                WireError::new("operation_conflict", "Missing creation settings snapshot")
            })?;
        let settings =
            crate::config::settings::SettingsOverrides::from_stored(snapshot).map_err(|error| {
                WireError::new(
                    "invalid_params",
                    microcrab_protocol::diagnostic::json_reason(&error),
                )
            })?;
        let limits =
            crate::config::settings::limits(&settings.limits, &manager.config.limit_ceilings)
                .map_err(|reason| WireError::new("invalid_params", &reason))?;
        let previous = manager
            .configuration
            .get(&record.owner, "session_prompt_provenance", &record.id)
            .await
            .map_err(safe)?;
        if head.is_some()
            && previous
                .as_ref()
                .and_then(|entry| entry.value.as_ref())
                .is_none()
        {
            return Err(WireError::new(
                "operation_conflict",
                "Missing initial prompt provenance",
            ));
        }
        let guest = Box::pin(Self::resolve_fresh(
            manager,
            &record,
            &component,
            host,
            ResolveFreshInput {
                limits,
                operation_id: rebuild.unwrap_or(operation),
                bootstrap,
                route,
            },
        ))
        .await
        .map_err(safe)?;
        let provenance =
            prompt_defaults::freeze_initial(&mut record, &settings, Some(&guest)).map_err(safe)?;
        let provenance = json!(provenance);
        if head
            .as_ref()
            .is_some_and(|point| point.checkpoint.recover.prompt_config != record.prompt_config)
            || previous
                .as_ref()
                .is_some_and(|entry| entry.value.as_ref() != Some(&provenance))
        {
            return Err(WireError::new(
                "operation_conflict",
                "Rebuilt Agent differs from the initial prompt snapshot",
            ));
        }
        if previous.is_none() {
            manager
                .configuration
                .compare_exchange(
                    &record.owner,
                    "session_prompt_provenance",
                    &record.id,
                    0,
                    Some(provenance),
                )
                .await
                .map_err(safe)?;
        }
        let revision = record.revision;
        record.pending_resolution = None;
        record.revision = revision
            .checked_add(1)
            .ok_or_else(|| WireError::new("revision_conflict", "Session revision exhausted"))?;
        record.updated_at_ms = now().max(record.updated_at_ms);
        // The directory remains pending until the initial Journal commit is acknowledged.
        Ok((record, guest, head.is_some()))
    }

    pub(super) async fn resolve_fresh(
        manager: &Manager,
        record: &crate::storage::domain::SessionRecord,
        component: &MainComponent,
        host: Arc<dyn Host>,
        input: ResolveFreshInput<'_>,
    ) -> Result<Self, Error> {
        let ResolveFreshInput {
            limits,
            operation_id,
            bootstrap,
            route,
        } = input;
        // Manual attempts get independent immutable identities. Never overwrite
        // the original intent or turn a duplicate create into a fresh attempt.
        let receipt = if record.pending_resolution.is_some() {
            RECEIPT
        } else {
            RESTORE
        };
        let target = match record.pending_resolution.as_deref() {
            None => format!("{}:{operation_id}", record.id),
            Some(original) if original != operation_id => format!("{}:{operation_id}", record.id),
            _ => record.id.clone(),
        };
        if let Some(previous) = manager
            .configuration
            .get(&record.owner, receipt, &target)
            .await?
        {
            let reason = match previous
                .value
                .as_ref()
                .and_then(|value| value["status"].as_str())
            {
                Some("resolved") => {
                    "Initial Agent resolution completed before Session publication; reconcile the creation operation"
                }
                Some("failed") => {
                    "Initial Agent resolution failed; inspect the original creation operation before retrying"
                }
                _ => {
                    "Initial Agent resolution outcome is unknown; reconcile the creation operation before retrying"
                }
            };
            return Err(Error::lifecycle(reason));
        }
        let (Some(agent), Some(mode)) = (&record.agent, &record.mode) else {
            return Err(Error::config("Resolve requires a selected Agent and mode"));
        };
        if !component.main_agent(agent).is_some_and(|identity| {
            identity
                .modes
                .iter()
                .any(|entry| entry.name == *mode && entry.role.allows_main())
        }) {
            return Err(Error::config("Selected main Agent mode is unavailable"));
        }
        let prepared = {
            let path = component.source.path.clone();
            let digest = component.digest.clone();
            let host = host.clone();
            let agent = agent.clone();
            let mode = mode.clone();
            tokio::task::spawn_blocking(move || {
                microcrab_app_bootstrap::agent::prepare_if_pinned(
                    &path,
                    &digest,
                    host,
                    (&agent, &mode),
                    bootstrap.as_ref(),
                )?
                .ok_or_else(|| super::pinned_component_unavailable(&digest))
            })
            .await
            .map_err(|cause| {
                Error::config_with_private("Agent preparation worker failed", cause.to_string())
            })??
        };
        let runtime = Runtime::new(vec![], Arc::new(DenyAll))?;
        let processes = ProcessRegistry::new(record.id.clone(), Some(host.clone()), limits.clone());
        let mut invocation = ToolContext::detached(SessionState::new(limits), Default::default());
        invocation.processes = processes.clone();
        invocation.session_id = record.id.clone();
        invocation.agent = agent.clone();
        invocation.mode = Some(mode.clone());
        invocation.subject = prepared.resolution_subject();
        invocation.call_id = format!("resolve:{operation_id}");
        invocation.ensure_detached_execution()?;
        let mut evidence = json!({
            "operation_id": operation_id, "session_id": record.id, "agent": agent, "mode": mode,
            "subject": invocation.subject, "call_id": invocation.call_id,
            "execution_id": invocation.execution_id, "status": "intent",
        });
        let generation = manager
            .cleanup_generation(record, &host)
            .await
            .map_err(|detail| Error::Config(detail.message.into()))?;
        // An interrupted attempt must not be replaced by another create request.
        let intent = manager
            .configuration
            .compare_exchange(&record.owner, receipt, &target, 0, Some(evidence.clone()))
            .await?;
        let restore_claim = if receipt == RESTORE {
            let previous = manager
                .configuration
                .get(&record.owner, UNPUBLISHED, &record.id)
                .await?;
            if let Some(value) = previous.as_ref().and_then(|entry| entry.value.as_ref()) {
                let conflict =
                    || Error::lifecycle("Interrupted Restore evidence does not match this Session");
                let prior = value.as_str().ok_or_else(conflict)?;
                let old = manager
                    .configuration
                    .get(&record.owner, RESTORE, &format!("{}:{prior}", record.id))
                    .await?
                    .and_then(|entry| entry.value)
                    .ok_or_else(conflict)?;
                validate_evidence(&old, record, prior, &component.digest)
                    .map_err(|_| conflict())?;
            }
            let claim = manager
                .configuration
                .compare_exchange(
                    &record.owner,
                    UNPUBLISHED,
                    &record.id,
                    previous.as_ref().map_or(0, |entry| entry.revision),
                    Some(json!(operation_id)),
                )
                .await?;
            Some((claim.revision, previous.and_then(|entry| entry.value)))
        } else {
            None
        };
        // Embedded execution has no controller disconnect sweep. Fence it before
        // effects; after a crash, missing ownership cannot stand in for a release ACK.
        if generation == 0 {
            PendingCleanup::retain(
                manager,
                record,
                host.clone(),
                processes.clone(),
                operation_id,
                generation,
            )
            .await?;
        }
        let suspended = manager
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&record.id)
            .is_some_and(|slot| {
                slot.pending_suspension
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .is_some()
            });
        let dispatched = !suspended && route.current();
        evidence["dispatched"] = json!(dispatched);
        let result = if suspended {
            Err(Error::lifecycle("Host detached before Agent resolution"))
        } else if !dispatched {
            Err(Error::lifecycle(
                "Session executor changed before Agent resolution",
            ))
        } else {
            prepared
                .resolve(&runtime, invocation.clone())
                .await
                .and_then(|guest| {
                    super::validate_server_tools(&guest)?;
                    Ok(guest)
                })
        };
        let cleanup = processes.close().await;
        if cleanup.is_err() && generation != 0 {
            PendingCleanup::retain(
                manager,
                record,
                host.clone(),
                processes,
                operation_id,
                generation,
            )
            .await?;
        } else if cleanup.is_ok() && generation == 0 {
            settle_cleanup(manager, &record.owner, &record.id)
                .await
                .map_err(|error| Error::Lifecycle(error.message.into()))?;
        }
        if cleanup.is_err() {
            evidence["cleanup_pending"] = json!(true);
        }
        let cleaned = cleanup.is_ok();
        let result = match (result, cleanup) {
            (Err(cause), Err(cleanup)) => {
                evidence["cleanup_reason"] = json!(cleanup.diagnostic_reason());
                Err(cause)
            }
            (result, cleanup) => cleanup.and(result),
        };
        match &result {
            Ok(_) => {
                invocation
                    .complete_detached_output(&ToolOutput::text("resolved"))
                    .await?;
                evidence["status"] = json!("resolved");
            }
            Err(error) => {
                invocation.fail_detached_execution(error).await?;
                evidence["status"] = json!("failed");
                evidence["reason"] = json!(error.diagnostic_reason());
            }
        }
        // Relinquish a provably unused claim before recording the final result.
        // A settled non-dispatch can never be mistaken for a lost Guest on restart.
        if !dispatched
            && cleaned
            && let Some((revision, previous)) = restore_claim
        {
            manager
                .configuration
                .compare_exchange(&record.owner, UNPUBLISHED, &record.id, revision, previous)
                .await?;
        }
        manager
            .configuration
            .compare_exchange(
                &record.owner,
                receipt,
                &target,
                intent.revision,
                Some(evidence),
            )
            .await?;
        let guest = result?;
        if !route.current() {
            return Err(Error::lifecycle(
                "Session execution route changed during Agent resolution",
            ));
        }
        Ok(Self {
            component: ComponentCatalog {
                digest: component.digest.clone(),
                source: component.source.clone(),
                agents: guest.selection_catalog(),
            },
            guest,
            host,
            agent: agent.clone(),
            mode: mode.clone(),
        })
    }
}
