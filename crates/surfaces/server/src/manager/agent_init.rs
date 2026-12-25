//! Explicit owner-admitted Agent initialization retry. Durable receipts fence HTTP
//! retries before effects; blocked Sessions remain inspectable without resetting
//! failed/unknown attempts during ordinary open or turn submission.
use super::{Manager, commands, now, safe};
use crate::storage::domain::{OperationRecord, RECORD_VERSION, SessionRecord};
use microcrab_protocol::application::{Command, WireError};
use microcrab_session::{
    Session,
    runtime::journal::{AgentInitRecord, AgentInitStatus},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

pub(super) async fn start(
    session: &Session,
    phase: &'static str,
) -> Result<(), microcrab_session::Error> {
    let started = Instant::now();
    let result = session.start().await;
    tracing::info!(
        event = "session.start.finished",
        phase,
        elapsed_ms = started.elapsed().as_millis() as u64,
        success = result.is_ok(),
        "Session startup finished"
    );
    result
}

/// Slot owns initialization admission. Dropping a command never authorizes
/// replay: Session's already-durable Intent/Failed evidence remains authoritative.
pub(super) struct Admission(Arc<super::Slot>);
impl Admission {
    pub(super) fn acquire(slot: Arc<super::Slot>) -> Result<Self, WireError> {
        slot.initializing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| pending_error())?;
        Ok(Self(slot))
    }
}
impl Drop for Admission {
    fn drop(&mut self) {
        self.0.initializing.store(false, Ordering::Release);
    }
}
struct ReceiptOwner(Arc<super::hub::Hub>);
impl Drop for ReceiptOwner {
    fn drop(&mut self) {
        self.0.set_operation(None);
    }
}
pub(super) fn pending_error() -> WireError {
    WireError::new(
        "agent_init_pending",
        "Agent initialization is running; inspect its execution status",
    )
}
pub(super) fn running(manager: &Manager, id: &str) -> bool {
    manager
        .registry
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(id)
        .is_some_and(|slot| slot.initializing.load(Ordering::Acquire))
}
pub(super) fn pending(session: &Session) -> bool {
    session.execution_snapshots().iter().any(|row| {
        matches!(
            row.subject,
            microcrab_session::policy::InvocationSubject::AgentInit { .. }
        ) && row.status.is_pending()
    })
}

pub(super) fn blocked(records: &[AgentInitRecord]) -> bool {
    records
        .iter()
        .any(|record| !matches!(record.status, AgentInitStatus::Ready))
}
pub(super) fn deferred(managed: &super::Managed) -> bool {
    managed
        .slot
        .upgrade()
        .is_some_and(|slot| slot.initialization_deferred.load(Ordering::Acquire))
}
/// Project and Browser Sandbox Hosts both require an explicit open with a bound executor.
pub(super) fn defer_for_record(_manager: &Manager, _record: &SessionRecord) -> bool {
    true
}

pub(super) fn deferred_error() -> WireError {
    WireError::new(
        "agent_init_deferred",
        "Explicitly open the session to initialize its Agent. Project and Sandbox Hosts require a bound session executor first.",
    )
}

pub(super) enum Activation {
    Ordinary,
    Open,
    Delivery,
    Rebuild {
        operation_id: String,
        revision: u64,
        route: ExecutionRoute,
        gate: Option<tokio::sync::OwnedMutexGuard<()>>,
    },
}

pub(super) enum ExecutionRoute {
    ServerOwned,
    Project(Arc<microcrab_host_proxy::HostProxy>, u64),
    Bound(tokio::sync::watch::Receiver<Option<(String, String)>>),
}

impl ExecutionRoute {
    pub(super) async fn delivery(
        manager: &Manager,
        record: &SessionRecord,
    ) -> Result<Self, WireError> {
        let Some(project) = record.project_id.as_deref() else {
            return Self::capture(manager, record).await;
        };
        if manager.embedded {
            return Ok(Self::ServerOwned);
        }
        manager.resume_delivery_host(record, project).await?;
        manager.session_host(record).await.map_err(safe)?;
        let routes = manager.routes.lock().await;
        let route = routes
            .get(project)
            .filter(|route| route.owner == record.owner && route.ready && route.remote.is_ready())
            .ok_or_else(|| {
                WireError::new("host_detached", "The original Project Host is not ready")
            })?;
        Ok(Self::Project(route.remote.clone(), route.generation))
    }

    pub(super) async fn capture(
        manager: &Manager,
        record: &SessionRecord,
    ) -> Result<Self, WireError> {
        if !defer_for_record(manager, record) {
            return Ok(Self::ServerOwned);
        }
        if !manager.embedded
            && let Some(project) = record.project_id.as_deref()
        {
            let routes = manager.routes.lock().await;
            let route = routes
                .get(project)
                .filter(|route| {
                    route.owner == record.owner && route.ready && route.remote.is_ready()
                })
                .ok_or_else(|| {
                    WireError::new("host_detached", "The original Project Host is not ready")
                })?;
            return Ok(Self::Project(route.remote.clone(), route.generation));
        }
        let tools = manager.client_tools(&record.id).await.map_err(safe)?;
        let lease = tools.executor_changes();
        if lease.borrow().is_none() {
            return Err(executor_required());
        }
        Ok(Self::Bound(lease))
    }

    pub(super) fn current(&self) -> bool {
        match self {
            Self::ServerOwned => true,
            Self::Project(host, generation) => {
                let state = host.readiness();
                state["ready"] == true
                    && state["connection_generation"]
                        .as_str()
                        .and_then(|value| value.parse::<u64>().ok())
                        == Some(*generation)
            }
            Self::Bound(lease) => matches!(lease.has_changed(), Ok(false)),
        }
    }

    pub(super) fn validate(&self) -> Result<(), WireError> {
        if self.current() {
            return Ok(());
        }
        match self {
            Self::Project(..) => Err(WireError::new(
                "host_detached",
                "Project Host changed during Agent admission",
            )),
            _ => Err(executor_required()),
        }
    }
}

pub(super) fn rebuild_required() -> WireError {
    let mut error = WireError::new(
        "agent_init_failed",
        "The Agent instance was lost before publication. Inspect history and explicitly retry initialization to rebuild it.",
    );
    error.details = Some(Box::new(
        json!({"retry_required":true,"reason":"guest_rebuild_required"}),
    ));
    error
}

/// Preserve the activation diagnostic. Only a durable, unpublished attempt
/// allows the client to offer recovery of this particular Session.
pub(super) async fn mark_interrupted(
    manager: &Manager,
    owner: &str,
    id: &str,
    error: &mut WireError,
) {
    let evidence = async {
        let record = manager.record(owner, id).await?;
        let interrupted = super::assembly::resolution::interrupted(manager, &record).await?;
        if interrupted {
            manager.publish_pending_failure(&record).await;
        }
        Ok::<_, WireError>(interrupted)
    }
    .await;
    match evidence {
        Ok(true) => {
            let details = error.details.get_or_insert_with(|| Box::new(json!({})));
            if let Some(fields) = details.as_object_mut() {
                fields.insert("guest_rebuild_session_id".into(), json!(id));
            }
        }
        Ok(false) => {}
        Err(cause) => {
            tracing::warn!(code = %cause.code, "Could not verify interrupted Guest admission")
        }
    }
}
#[cfg(test)]
pub(super) async fn open_with_test_executor(
    manager: &Manager,
    record: &SessionRecord,
) -> Arc<super::Managed> {
    let tools = manager.client_tools(&record.id).await.unwrap();
    let request = super::client_tools::BindRequest {
        client_id: "startup-client".into(),
        catalog_digest: tools.snapshot().await.catalog_digest,
    };
    tools.bind("startup-socket", &request).await.unwrap();
    let open = serde_json::from_value(json!({
        "v": 1, "type": "command", "request_id": uuid::Uuid::new_v4().to_string(),
        "method": commands::SESSION_OPEN, "session_id": record.id, "params": {},
    }))
    .unwrap();
    let owner = crate::auth::Principal::for_test(&record.owner);
    Box::pin(commands::execute(manager, &owner, &open))
        .await
        .unwrap();
    let managed = manager.active(record.clone(), true).await.unwrap();
    assert!(managed.session.agent_initialization_complete());
    tools.detach("startup-socket").await.unwrap();
    managed
}

// A dropped open may have stopped before the first durable intent. Only that
// case can return to the ordinary binding gate instead of explicit retry.
struct DeferredStart<'a> {
    slot: &'a super::Slot,
    session: &'a Session,
}
impl Drop for DeferredStart<'_> {
    fn drop(&mut self) {
        if !self.session.is_faulted()
            && !self.session.agent_initialization_complete()
            && self.session.state().agent_startup().unstarted()
        {
            self.slot
                .initialization_deferred
                .store(true, Ordering::Release);
        }
    }
}

pub(super) async fn open_deferred(
    manager: &Manager,
    record: &SessionRecord,
) -> Result<Option<Arc<super::Managed>>, WireError> {
    if record.pending_resolution.is_some() {
        let activation = Box::pin(manager.activate_with_agent(
            record.clone(),
            true,
            None,
            true,
            None,
            Activation::Open,
        ))
        .await;
        let managed = activation?;
        if !deferred(&managed) {
            if let Some(error) = failure(&managed.session) {
                return Err(error);
            }
            return Ok(Some(managed));
        }
    }
    let slot = manager
        .registry
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&record.id)
        .cloned();
    let Some(slot) = slot else {
        return Ok(None);
    };
    if !slot.initialization_deferred.load(Ordering::Acquire) {
        return Ok(None);
    }
    let Some(managed) = slot.active.lock().await.clone() else {
        return Ok(None);
    };
    let command = managed.commands.lock().await;
    if !slot.initialization_deferred.load(Ordering::Acquire) {
        return Ok(None);
    }
    let record = managed.record.lock().await.clone();
    if record.archived
        || managed.flags.closing.load(Ordering::Acquire)
        || managed.flags.faulted.load(Ordering::Acquire)
        || managed.flags.suspended.load(Ordering::Acquire)
    {
        return Err(WireError::new(
            "closed",
            "Session is unavailable for initialization",
        ));
    }
    if !manager.embedded {
        manager.record_host(&record).await?;
    }
    require_execution_route(manager, &record, &managed).await?;
    let admission = Admission::acquire(slot.clone())?;
    slot.initialization_deferred.store(false, Ordering::Release);
    let gate = DeferredStart {
        slot: &slot,
        session: &managed.session,
    };
    drop(command);
    let result = start(&managed.session, "deferred_open").await;
    drop(gate);
    drop(admission);
    match result {
        Ok(()) => Ok(Some(managed)),
        Err(error) if deferred(&managed) => Err(safe(error)),
        Err(error) => Err(failure(&managed.session).unwrap_or_else(|| safe(error))),
    }
}

async fn require_execution_route(
    manager: &Manager,
    record: &SessionRecord,
    managed: &super::Managed,
) -> Result<(), WireError> {
    if !manager.embedded && record.project_id.is_some() {
        return Ok(());
    }
    if !managed
        .client_tools
        .with_executor(|executor| executor.is_some())
        .await
    {
        return Err(executor_required());
    }
    Ok(())
}
pub(super) fn executor_required() -> WireError {
    WireError::new(
        "executor_required",
        "Bind the session executor before initializing its Agent",
    )
}
pub(super) fn failure(session: &Session) -> Option<WireError> {
    if session.agent_initialization_complete() {
        return None;
    }
    let state = session.state();
    failure_evidence(&state.agent_init, state.agent_initialization_pending)
}
#[cfg(test)]
pub(super) fn failure_records(records: &[AgentInitRecord]) -> Option<WireError> {
    failure_evidence(records, false)
}
fn failure_evidence(
    records: &[AgentInitRecord],
    initialization_pending: bool,
) -> Option<WireError> {
    if !initialization_pending && !blocked(records) {
        return None;
    }
    let mut error = WireError::new(
        "agent_init_failed",
        "Agent initialization requires inspection and an explicit retry",
    );
    error.details = Some(Box::new(
        json!({"retry_required":true,"agent_initialization_pending":initialization_pending,"agent_init":records}),
    ));
    if initialization_pending
        && !blocked(records)
        && let Some(details) = error.details.as_mut()
    {
        details["reason"] = json!("init_outcome_unknown");
    }
    Some(error)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Retry {
    pub operation_id: String,
    pub expected_revision: u64,
}
async fn receipt(
    manager: &Manager,
    owner: &str,
    record: &SessionRecord,
    params: &Retry,
    digest: &str,
) -> Result<bool, WireError> {
    let Some(operation) = manager
        .directory
        .get_operation(owner, &params.operation_id)
        .await
        .map_err(safe)?
    else {
        return Ok(false);
    };
    if operation.session_id != record.id
        || operation.method != commands::SESSION_RETRY_AGENT_INIT
        || operation.payload_hash != digest
    {
        return Err(WireError::new(
            "operation_conflict",
            "Operation ID belongs to another request",
        ));
    }
    match operation.status.as_str() {
        "completed" => Ok(true),
        "failed" => Err(operation
            .result
            .and_then(|result| result.get("error").cloned())
            .and_then(|error| serde_json::from_value(error).ok())
            .unwrap_or_else(|| {
                WireError::new(
                    "agent_init_failed",
                    "Initialization attempt failed; inspect Session state",
                )
            })),
        _ => Err(WireError::new(
            "operation_interrupted",
            "Initialization retry was already admitted; inspect its outcome before a new explicit attempt",
        )),
    }
}
pub(super) fn saved_failure(state: &microcrab_session::SessionState) -> Option<WireError> {
    use microcrab_session::state::AgentStartup;
    match state.agent_startup() {
        AgentStartup::Published | AgentStartup::PendingFork => None,
        AgentStartup::PendingCreate | AgentStartup::Interrupted { .. } => {
            failure_evidence(&state.agent_init, state.agent_initialization_pending)
        }
    }
}

pub(super) async fn needs_rebuild(
    manager: &Manager,
    record: &SessionRecord,
) -> Result<bool, WireError> {
    if super::assembly::resolution::interrupted(manager, record).await? {
        return Ok(true);
    }
    if record.agent.is_none()
        || record.pending_resolution.is_some()
        || super::settings::active(manager, &record.id).await.is_some()
    {
        return Ok(false);
    }
    Ok(manager
        .check_retired_checkpoint(&record.id)
        .await?
        .as_deref()
        .and_then(saved_failure)
        .is_some())
}

pub(super) async fn retry(
    manager: &Manager,
    owner: &str,
    record: SessionRecord,
    command: &Command,
) -> Result<Value, WireError> {
    let params: Retry = commands::parse(command)?;
    uuid::Uuid::parse_str(&params.operation_id)
        .map_err(|_| WireError::new("invalid_request", "Invalid operation ID"))?;
    let digest = commands::hash(command)?;
    if receipt(manager, owner, &record, &params, &digest).await? {
        return manager.inspect(&record).await;
    }
    if record.pending_resolution.is_some() || needs_rebuild(manager, &record).await? {
        return Box::pin(rebuild(manager, record, params, digest)).await;
    }
    let managed = Box::pin(manager.activate(record, true, None, true)).await?;
    let _command = managed.commands.lock().await;
    let record = managed.record.lock().await.clone();
    if receipt(manager, owner, &record, &params, &digest).await? {
        // Match archive/delete's Journal-before-command order. A completed
        // duplicate needs no command ownership while projecting its snapshot.
        drop(_command);
        return manager.inspect(&record).await;
    }
    if record.archived
        || managed.flags.closing.load(Ordering::Acquire)
        || managed.flags.faulted.load(Ordering::Acquire)
        || managed.flags.suspended.load(Ordering::Acquire)
    {
        return Err(WireError::new(
            "closed",
            "Session is unavailable for initialization retry",
        ));
    }
    if record.revision != params.expected_revision {
        return Err(WireError::new(
            "revision_conflict",
            "Session revision changed",
        ));
    }
    if managed.hub.operation().is_some() || managed.session.inbox_snapshot().active {
        return Err(WireError::new("busy", "Session is busy"));
    }
    if deferred(&managed) {
        return Err(deferred_error());
    }
    if failure(&managed.session).is_none() {
        return Err(WireError::new(
            "agent_init_ready",
            "Agent initialization does not require retry",
        ));
    }
    manager.record_host(&record).await?;
    let route = ExecutionRoute::capture(manager, &record).await?;
    let slot = manager
        .registry
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&record.id)
        .cloned()
        .ok_or_else(|| WireError::new("closed", "Session is unavailable"))?;
    let initialization = Admission::acquire(slot)?;
    let operation = reserve_retry(manager, &record, params.operation_id, digest).await?;
    match consume_revision(manager, record).await {
        Ok(next) => *managed.record.lock().await = next,
        Err(error) => {
            settle_retry(manager, operation, &Err(error.clone())).await?;
            return Err(error);
        }
    }
    managed.hub.set_operation(Some(operation.id.clone()));
    let operation_owner = ReceiptOwner(managed.hub.clone());
    drop(_command);
    let result = async {
        route.validate()?;
        Box::pin(managed.session.retry_agent_init())
            .await
            .map_err(|error| failure(&managed.session).unwrap_or_else(|| safe(error)))?;
        if let Some(error) = failure(&managed.session) {
            return Err(error);
        }
        Ok::<(), WireError>(())
    }
    .await;
    settle_retry(manager, operation, &result).await?;
    // Refresh publishes settled failure details too. No automatic retry path is
    // attached to socket reconnect or failed ordinary activation.
    drop(operation_owner);
    drop(initialization);
    let snapshot = manager.refresh(&managed).await.map_err(safe)?;
    result?;
    Ok(snapshot)
}

pub(super) async fn consume_revision(
    manager: &Manager,
    mut record: SessionRecord,
) -> Result<SessionRecord, WireError> {
    let revision = record.revision;
    let owner = record.owner.clone();
    record.revision = revision
        .checked_add(1)
        .ok_or_else(|| WireError::new("revision_conflict", "Session revision exhausted"))?;
    record.updated_at_ms = now().max(record.updated_at_ms);
    manager
        .directory
        .replace(&owner, revision, record)
        .await
        .map_err(safe)
}

async fn reserve_retry(
    manager: &Manager,
    record: &SessionRecord,
    id: String,
    digest: String,
) -> Result<OperationRecord, WireError> {
    let timestamp = now();
    manager
        .directory
        .create_operation(OperationRecord {
            version: RECORD_VERSION,
            id,
            session_id: record.id.clone(),
            owner: record.owner.clone(),
            method: commands::SESSION_RETRY_AGENT_INIT.into(),
            payload_hash: digest,
            status: "accepted".into(),
            result: Some(json!({"server_instance":manager.instance})),
            revision: 0,
            created_at_ms: timestamp,
            updated_at_ms: timestamp,
        })
        .await
        .map_err(safe)
}

async fn settle_retry(
    manager: &Manager,
    mut operation: OperationRecord,
    result: &Result<(), WireError>,
) -> Result<(), WireError> {
    operation.revision = 1;
    operation.updated_at_ms = now().max(operation.created_at_ms);
    operation.status = if result.is_ok() {
        "completed"
    } else {
        "failed"
    }
    .into();
    operation.result = Some(match result {
        Ok(()) => json!({"ready":true}),
        Err(error) => json!({"error":error}),
    });
    let owner = operation.owner.clone();
    manager
        .directory
        .replace_operation(&owner, 0, operation)
        .await
        .map_err(safe)?;
    Ok(())
}

async fn rebuild(
    manager: &Manager,
    record: SessionRecord,
    params: Retry,
    digest: String,
) -> Result<Value, WireError> {
    let gate = manager.journal_open_gate(&record.id).lock_owned().await;
    let record = manager.record(&record.owner, &record.id).await?;
    if receipt(manager, &record.owner, &record, &params, &digest).await? {
        drop(gate);
        return manager.inspect(&record).await;
    }
    if record.archived || record.revision != params.expected_revision {
        return Err(WireError::new(
            "revision_conflict",
            "Session changed before Agent rebuild",
        ));
    }
    if running(manager, &record.id) {
        return Err(pending_error());
    }
    if !needs_rebuild(manager, &record).await? {
        return Err(deferred_error());
    }
    if !manager.record_allowed(&record) {
        return Err(super::unavailable());
    }
    if manager.shutdown.closed.load(Ordering::Acquire) {
        return Err(WireError::new("closed", "Server is shutting down"));
    }
    if !manager.embedded {
        manager.record_host(&record).await?;
    }
    let route = ExecutionRoute::capture(manager, &record).await?;
    let operation = reserve_retry(manager, &record, params.operation_id, digest).await?;
    let record = match consume_revision(manager, record).await {
        Ok(next) => next,
        Err(error) => {
            drop(gate);
            settle_retry(manager, operation, &Err(error.clone())).await?;
            return Err(error);
        }
    };
    let activation = Activation::Rebuild {
        operation_id: operation.id.clone(),
        revision: record.revision,
        route,
        gate: Some(gate),
    };
    let result = async {
        let managed = Box::pin(manager.activate_with_agent(
            record.clone(),
            true,
            None,
            true,
            None,
            activation,
        ))
        .await?;
        if let Some(error) = failure(&managed.session) {
            return Err(error);
        }
        Ok(())
    }
    .await;
    settle_retry(manager, operation, &result).await?;
    if result.is_err() {
        manager.publish_pending_failure(&record).await;
    }
    result?;
    manager.inspect(&record).await
}
