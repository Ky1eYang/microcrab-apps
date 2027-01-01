//! Strict native business commands; retries consult durable receipts before effects.
//! A turn's owned driver keeps draining after the requesting socket disappears.
mod build;
pub(crate) mod history;
mod inbox;
mod lifecycle;
mod params;
pub(super) mod permissions;
pub(super) mod slash;
mod system;
mod turn;
#[cfg(test)]
mod validation_tests;

pub(super) use lifecycle::{archive_managed, close_session, create, settle_for_delete};
#[cfg(test)]
use params::Create;
pub(crate) use params::{
    Compact, DeleteSession, Files, Messages, Mode, ModelSetting, Operation, Rename, Revision,
};
pub(super) use params::{
    Direction, Empty, EmptySettings, ResumePending, Retry, Submit, browser_input_resolver, hash,
    idle, invalid, list_item, operation_id, parse, project_restart_interruption, reconcile, replay,
    serialization, validate_input, validate_text,
};
#[cfg(test)]
use permissions::permission_validation;
pub(crate) use permissions::{PermissionProjection, PermissionQuery};
pub(super) use permissions::{permission, permission_projection};
#[cfg(test)]
pub(super) use turn::submit;

pub(in crate::manager) async fn enqueue_teamwork_update(
    manager: &Manager,
    owner: &str,
    session_id: &str,
    operation_id: &str,
    source_identity: String,
    text: String,
) -> Result<Value, WireError> {
    let command = Command {
        v: microcrab_protocol::application::VERSION,
        kind: microcrab_protocol::application::CommandKind::Command,
        request_id: uuid::Uuid::new_v4().to_string(),
        method: TURN_QUEUE.into(),
        session_id: Some(session_id.to_owned()),
        params: json!({
            "operation_id": operation_id,
            "input": microcrab_protocol::SessionInput::text(text),
            "activate_if_idle": true,
        }),
    };
    if let Some(operation) = manager
        .directory
        .get_operation(owner, operation_id)
        .await
        .map_err(safe)?
    {
        return replay(
            reconcile(manager, operation).await?,
            &command,
            &hash(&command)?,
        );
    }
    let record = manager.record(owner, session_id).await?;
    let managed = manager.activate_delivery(record).await?;
    let _lifecycle = manager.journal_open_gate(session_id).lock_owned().await;
    let current = manager.visible_record(owner, session_id).await?;
    manager.validate_delivery(&current, &managed).await?;
    let result = inbox::insert_sourced(
        manager,
        managed,
        &command,
        microcrab_session::UserSource::External {
            identity: source_identity,
        },
    )
    .await;
    // A failed terminal write may still have reached storage. Observe once;
    // never enter admission again on an unknown mutation outcome.
    if matches!(&result, Err(error) if error.code == "outcome_unknown")
        && let Ok(Some(receipt)) = manager.directory.get_operation(owner, operation_id).await
        && matches!(receipt.status.as_str(), "completed" | "failed")
    {
        return replay(receipt, &command, &hash(&command)?);
    }
    result
}

use super::{Managed, Manager, now, safe, unavailable, view};
use crate::auth::Principal;
use crate::storage::domain::{OperationRecord, RECORD_VERSION};
#[allow(unused_imports)]
use microcrab_protocol::{
    InputPart,
    application::{Command, WireError},
};
use microcrab_session::{Error, runtime::execution::ExecutionId};
#[allow(unused_imports)]
use microcrab_storage::{ModelSelection, Travel};
use serde::Deserialize;
#[cfg(test)]
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::sync::{Arc, atomic::Ordering};

/// Query server capabilities and feature flags.
pub(crate) const SERVER_CAPABILITIES: &str = "server.capabilities";
/// Query authenticated principal identity.
pub(crate) const IDENTITY_CURRENT: &str = "identity.current";
/// List registered projects accessible to the current user.
pub(crate) const PROJECT_LIST: &str = "project.list";
/// Create a new workspace project.
pub(crate) const PROJECT_CREATE: &str = "project.create";
/// Delete a workspace project.
pub(crate) const PROJECT_DELETE: &str = "project.delete";
/// Update a project display name without changing its execution identity.
pub(crate) const PROJECT_RENAME: &str = "project.rename";
pub(crate) const PROJECT_HOST_STATE: &str = "project.host_state";
pub(crate) const PROJECT_OPERATIONS: &str = "project.operations";
pub(crate) const PROJECT_HOST_RECONCILE: &str = "project.host_reconcile";
pub(crate) const PROJECT_HOST_OUTBOUND_START: &str = "project.host_outbound_start";
pub(crate) const PROJECT_HOST_OUTBOUND_FINISH: &str = "project.host_outbound_finish";
pub(crate) const PROJECT_HOST_OUTBOUND_CANCEL: &str = "project.host_outbound_cancel";
pub(crate) const PROJECT_HOST_CONNECT: &str = "project.host_connect";
pub(crate) const PROJECT_HOST_DISCONNECT: &str = "project.host_disconnect";
pub(crate) const PROJECT_HOST_REFRESH: &str = "project.host_refresh";
pub(crate) const HOST_SSH_CONFIG_HOSTS: &str = "host.ssh.config_hosts";
pub(crate) const HOST_SSH_KEYGEN: &str = "host.ssh.keygen";
pub(crate) const HOST_SSH_KNOWN_HOSTS_REMOVE: &str = "host.ssh.known_hosts.remove";
pub(crate) const HOST_SSH_VAULT_SAVE_PROFILE: &str = "host.ssh.vault.save_profile";
pub(crate) const HOST_SSH_VAULT_DELETE_PROFILE: &str = "host.ssh.vault.delete_profile";
pub(crate) const HOST_SSH_VAULT_DELETE_KEY: &str = "host.ssh.vault.delete_key";
pub(crate) const PROJECT_DELETE_PROVISIONAL: &str = "project.delete_provisional";
/// Query available model configurations.
pub(crate) const MODEL_LIST: &str = "model.list";
pub(crate) const MODEL_METADATA_GET: &str = "model.metadata";
pub(crate) const MODEL_METADATA_REFRESH: &str = "model.metadata.refresh";
/// Query agent catalog for a project.
pub(crate) const AGENT_CATALOG: &str = "agent.catalog";
/// List session records for the current user.
pub(crate) const SESSION_LIST: &str = "session.list";
/// Create a new session record and initialize session state.
///
/// Handler: [`create`]
pub(crate) const SESSION_CREATE: &str = "session.create";
pub(crate) const SESSION_CREATE_OPERATION: &str = "session.create.operation";
pub(crate) const SESSION_FORK: &str = "session.fork";
/// WebSocket-only: owner-level session list increments (`sessions.changed`).
pub(crate) const SESSIONS_WATCH: &str = "sessions.watch";
/// Rename a session record with optimistic revision concurrency.
pub(crate) const SESSION_RENAME: &str = "session.rename";
/// Soft-delete (archive) a session record.
pub(crate) const SESSION_ARCHIVE: &str = "session.archive";
pub(crate) const SESSION_DELETE: &str = "session.delete";
/// Close and suspend a session runtime.
pub(crate) const SESSION_CLOSE: &str = "session.close";
/// Explicitly open and activate a session runtime.
///
/// Handler: [`Manager::active`]
pub(crate) const SESSION_OPEN: &str = "session.open";
/// Install or verify the caller composite Vault KEK (`VaultKekSource::CallerComposite`).
pub(crate) const VAULT_UNLOCK: &str = "vault.unlock";
/// Explicit owner-authorized retry of failed/unknown Agent initialization.
pub(crate) const SESSION_RETRY_AGENT_INIT: &str = "session.retry_agent_init";
pub(crate) const SESSION_RETRY_AUTO_COMPACTION: &str = "session.retry_auto_compaction";
/// WebSocket-only: page canonical blocks of the selected history lineage.
///
/// Handler: [`Manager::inspect_message_page`]
pub(crate) const SESSION_BLOCKS: &str = "session.blocks";
/// Submit a new turn to the session runtime.
pub(crate) const TURN_SUBMIT: &str = "turn.submit";
/// Retry a failed request against its current durable Context.
pub(crate) const TURN_RETRY: &str = "turn.retry";
/// Admit input into Session's shared insertion inbox.
pub(crate) const TURN_QUEUE: &str = "turn.queue";
pub(crate) const TURN_STEER: &str = "turn.steer";
pub(crate) const INBOX_UPDATE: &str = "inbox.update";
pub(crate) const INBOX_REMOVE: &str = "inbox.remove";
/// Explicitly resume the oldest pending user input after an idle pause.
pub(crate) const INBOX_RESUME: &str = "inbox.resume";
/// Query durable turn operation receipt.
pub(crate) const TURN_GET: &str = "turn.get";
/// Interrupt active session foreground turn execution.
pub(crate) const SESSION_INTERRUPT: &str = "session.interrupt";
/// Compact session conversation history.
pub(crate) const SESSION_COMPACT: &str = "session.compact";
/// Execute standalone Server `/compact` or atomic Agent Guest slash batch.
pub(crate) const SESSION_SLASH: &str = "session.slash";
/// Time-travel to a previous history checkpoint.
pub(crate) const HISTORY_TRAVEL: &str = "history.travel";
/// Create a manual history checkpoint.
pub(crate) const CHECKPOINT_CREATE: &str = "checkpoint.create";
/// Get session permission grants and policies.
pub(crate) const ROUND_LIMIT_REPLY: &str = "round_limit.reply";
pub(crate) const PERMISSION_REPLY: &str = "permission.reply";
pub(crate) const PERMISSION_GET: &str = "permission.get";
/// Update session permission grants and policies.
pub(crate) const PERMISSION_SET: &str = "permission.set";
/// Change session operational mode.
pub(crate) const SESSION_SET_MODE: &str = "session.set_mode";
/// Change the persistent provider, model and reasoning selection while idle.
pub(crate) const SESSION_SET_MODEL: &str = "session.set_model";
/// List workspace files matching an optional pattern.
pub(crate) const WORKSPACE_FILES: &str = "workspace.files";
pub(crate) const SESSION_CHILDREN: &str = "session.children";
pub(crate) const SESSION_CHILD: &str = "session.child";
pub(crate) const CHILD_PERMISSION_GET: &str = "session.child.permission.get";
pub(crate) const CHILD_PERMISSION_SET: &str = "session.child.permission.set";
pub(crate) const AUDIT_REQUESTS: &str = "audit.requests";
pub(crate) const DISPLAY_OBSERVATIONS: &str = "display.observations";
pub(crate) const STATE_GET: &str = "state.get";
pub(crate) const STATE_METADATA: &str = "state.metadata";
pub(crate) const STATE_INSPECTION: &str = "state.inspection";
pub(crate) const CLIENT_TOOLS_CALLS: &str = "client_tools.calls";
pub(crate) const CLIENT_TOOLS_SET: &str = "client_tools.set";
pub(crate) const CLIENT_TOOLS_BIND: &str = "client_tools.bind";
pub(crate) const CLIENT_TOOLS_RESULT: &str = "client_tools.result";
pub(crate) const CLIENT_TOOLS_UNBIND: &str = "client_tools.unbind";
pub(crate) const CLIENT_TOOLS_OUTPUT: &str = "client_tools.output";
pub(crate) const CLIENT_TOOLS_PREPARE: &str = "client_tools.prepare";
pub(crate) const CLIENT_TOOLS_ARGUMENTS: &str = "client_tools.arguments";
pub(crate) const CLIENT_TOOLS_SECRET: &str = "client_tools.secret";
pub(crate) const CLIENT_TOOLS_SECRET_OPERATION: &str = "client_tools.secret_operation";
pub(crate) const CLIENT_TOOLS_DECISION: &str = "client_tools.decision";
pub(crate) const EXECUTIONS_LIST: &str = "executions.list";
pub(crate) const EXECUTIONS_CANCEL: &str = "executions.cancel";
/// Read retained invocation output without consuming it or starting a runtime.
pub(crate) const EXECUTIONS_READ: &str = "executions.read";
pub(crate) const EXECUTIONS_CONTENT: &str = "executions.content";

/// Validate and merge an optional client-sealed `MCV1` delta envelope into an active Session
/// before admitting user input, then broadcast the refreshed session projection.
fn apply_sealed_vault_delta(
    manager: &Manager,
    managed: &Managed,
    record: &crate::storage::domain::SessionRecord,
    delta: Option<&str>,
) -> Result<(), WireError> {
    let Some(delta) = delta else {
        return Ok(());
    };
    if delta.is_empty() || delta.len() > microcrab_session::MAX_VAULT_BOX_B64_BYTES {
        return Err(invalid("sealed_vault_delta size is out of bounds"));
    }
    if let Some(key) = manager.lookup_caller_vault_key(&record.owner, &record.id) {
        let status = managed.session.vault_unlock_status();
        if matches!(
            status,
            microcrab_session::VaultUnlockStatus::AwaitingCallerKey
                | microcrab_session::VaultUnlockStatus::CallerKeyMismatch
        ) || managed.session.sealed_vault().is_none()
        {
            let unlock_status = managed
                .session
                .provide_caller_vault_key(key)
                .map_err(|error| {
                    WireError::new("invalid_request", format!("Vault unlock failed: {error}"))
                })?;
            if unlock_status != microcrab_session::VaultUnlockStatus::Unlocked {
                return Err(WireError::new(
                    "vault_locked",
                    format!("Session vault is locked ({})", unlock_status.as_str()),
                ));
            }
        }
    }
    let status = managed.session.vault_unlock_status();
    if matches!(
        status,
        microcrab_session::VaultUnlockStatus::AwaitingCallerKey
            | microcrab_session::VaultUnlockStatus::CallerKeyMismatch
            | microcrab_session::VaultUnlockStatus::ScopeOrIntegrityMismatch
    ) {
        return Err(WireError::new(
            "vault_locked",
            format!("Session vault is locked ({})", status.as_str()),
        ));
    }
    managed
        .session
        .merge_caller_sealed_vault_delta(delta)
        .map_err(|error| {
            WireError::new(
                "invalid_request",
                format!("Invalid sealed_vault_delta: {error}"),
            )
        })?;
    let mut projection = view::session(
        manager,
        record,
        manager.config.legacy_model(),
        if managed.hub.operation().is_some() {
            "running"
        } else {
            "idle"
        },
    );
    let _ = view::project_live_session(&mut projection, &managed.session);
    managed.hub.session(projection);
    Ok(())
}

const METHODS: &[&str] = &[
    "child.enter",
    "child.turn.submit",
    "child.turn.get",
    "project.external_speakers.operation",
    "session.external_speakers.operation",
    "project.external_speakers.get",
    "project.external_speakers.set",
    "project.external_speakers.key",
    "session.external_speakers.get",
    "session.external_speakers.set",
    "session.external_speakers.key",
    "settings.get",
    "settings.set",
    "project.settings.get",
    "project.settings.set",
    "project.references.get",
    "project.references.set",
    "session.settings.get",
    "session.settings.set",
    "session.references.refresh",
    "session.variables.patch",
    "session.variables.operation",
    "provider.list",
    "provider.get",
    "provider.set",
    "provider.delete",
    "provider.discover",
    SERVER_CAPABILITIES,
    IDENTITY_CURRENT,
    PROJECT_LIST,
    PROJECT_CREATE,
    PROJECT_DELETE,
    PROJECT_RENAME,
    "conversation.binding",
    "conversation.attach",
    "conversation.detach",
    "host.relay_attach",
    "display.blocks",
    "display.ack",
    PROJECT_HOST_STATE,
    "project.host_watch",
    "project.host_unwatch",
    PROJECT_OPERATIONS,
    PROJECT_HOST_RECONCILE,
    PROJECT_HOST_CONNECT,
    PROJECT_HOST_OUTBOUND_START,
    PROJECT_HOST_OUTBOUND_FINISH,
    PROJECT_HOST_OUTBOUND_CANCEL,
    PROJECT_HOST_DISCONNECT,
    PROJECT_HOST_REFRESH,
    HOST_SSH_CONFIG_HOSTS,
    HOST_SSH_KEYGEN,
    HOST_SSH_KNOWN_HOSTS_REMOVE,
    HOST_SSH_VAULT_SAVE_PROFILE,
    HOST_SSH_VAULT_DELETE_PROFILE,
    HOST_SSH_VAULT_DELETE_KEY,
    PROJECT_DELETE_PROVISIONAL,
    MODEL_LIST,
    MODEL_METADATA_GET,
    MODEL_METADATA_REFRESH,
    AGENT_CATALOG,
    SESSION_LIST,
    SESSION_CREATE,
    SESSION_CREATE_OPERATION,
    SESSION_FORK,
    SESSIONS_WATCH,
    SESSION_RENAME,
    SESSION_ARCHIVE,
    SESSION_DELETE,
    SESSION_CLOSE,
    SESSION_OPEN,
    VAULT_UNLOCK,
    SESSION_RETRY_AGENT_INIT,
    SESSION_RETRY_AUTO_COMPACTION,
    SESSION_BLOCKS,
    SESSION_CHILDREN,
    SESSION_CHILD,
    CHILD_PERMISSION_GET,
    CHILD_PERMISSION_SET,
    TURN_SUBMIT,
    TURN_RETRY,
    TURN_QUEUE,
    TURN_STEER,
    INBOX_UPDATE,
    INBOX_REMOVE,
    INBOX_RESUME,
    TURN_GET,
    SESSION_INTERRUPT,
    SESSION_COMPACT,
    SESSION_SLASH,
    HISTORY_TRAVEL,
    CHECKPOINT_CREATE,
    ROUND_LIMIT_REPLY,
    PERMISSION_REPLY,
    PERMISSION_GET,
    PERMISSION_SET,
    SESSION_SET_MODE,
    SESSION_SET_MODEL,
    WORKSPACE_FILES,
    AUDIT_REQUESTS,
    DISPLAY_OBSERVATIONS,
    STATE_GET,
    STATE_METADATA,
    STATE_INSPECTION,
    CLIENT_TOOLS_CALLS,
    CLIENT_TOOLS_SET,
    CLIENT_TOOLS_BIND,
    CLIENT_TOOLS_RESULT,
    CLIENT_TOOLS_UNBIND,
    CLIENT_TOOLS_PREPARE,
    CLIENT_TOOLS_OUTPUT,
    CLIENT_TOOLS_ARGUMENTS,
    CLIENT_TOOLS_SECRET,
    CLIENT_TOOLS_SECRET_OPERATION,
    CLIENT_TOOLS_DECISION,
    EXECUTIONS_LIST,
    EXECUTIONS_CANCEL,
    EXECUTIONS_READ,
    EXECUTIONS_CONTENT,
];
#[cfg(test)]
pub(super) async fn execute(
    manager: &Manager,
    principal: &Principal,
    command: &Command,
) -> Result<Value, WireError> {
    execute_with_sender(manager, principal, command, None).await
}

pub(super) async fn execute_with_sender(
    manager: &Manager,
    principal: &Principal,
    command: &Command,
    sender_socket: Option<String>,
) -> Result<Value, WireError> {
    Box::pin(execute_with_sender_inner(
        manager,
        principal,
        command,
        sender_socket,
    ))
    .await
}

async fn execute_with_sender_inner(
    manager: &Manager,
    principal: &Principal,
    command: &Command,
    sender_socket: Option<String>,
) -> Result<Value, WireError> {
    if serde_json::to_vec(&command.params)
        .map_err(|_| serialization())?
        .len()
        > 256 * 1024
    {
        return Err(WireError::new(
            "request_too_large",
            "Command parameters exceed budget",
        ));
    }
    let owner = &principal.owner;
    if command.method == SESSION_CREATE {
        return Box::pin(create(manager, owner, command)).await;
    }
    if command.method == SESSION_CREATE_OPERATION {
        return lifecycle::observe_create_operation(manager, owner, parse(command)?).await;
    }
    if command.method == SESSION_FORK {
        return Box::pin(super::fork::execute(manager, owner, command)).await;
    }
    if let Some(result) = Box::pin(system::try_dispatch(manager, principal, command)).await {
        return result;
    }
    if matches!(
        command.method.as_str(),
        SESSION_CHILDREN | SESSION_CHILD | CHILD_PERMISSION_GET | CHILD_PERMISSION_SET
    ) {
        let id = command
            .session_id
            .as_deref()
            .ok_or_else(|| invalid("session_id is required for this command"))?;
        let mut params = command.params.clone();
        let fields = params
            .as_object_mut()
            .ok_or_else(|| invalid("Command parameters must be an object"))?;
        if fields.contains_key("session_id") {
            return Err(invalid(
                "session_id must be supplied in the command envelope, not parameters",
            ));
        }
        fields.insert("session_id".into(), json!(id));
        return if command.method == SESSION_CHILDREN {
            let request = serde_json::from_value::<super::child_inspection::ListRequest>(params)
                .map_err(|error| {
                    crate::wire_error::json_error(
                        "Child inspection parameters must match the schema",
                        "params",
                        &error,
                    )
                })?;
            manager.inspect_children(owner, request).await
        } else if command.method == SESSION_CHILD {
            let request = serde_json::from_value::<super::child_inspection::DetailRequest>(params)
                .map_err(|error| {
                    crate::wire_error::json_error(
                        "Child inspection parameters must match the schema",
                        "params",
                        &error,
                    )
                })?;
            manager.inspect_child(owner, request).await
        } else if command.method == CHILD_PERMISSION_GET {
            let request =
                serde_json::from_value::<super::child_permissions::GetChildPermission>(params)
                    .map_err(|error| {
                        crate::wire_error::json_error(
                            "Child permission query parameters must match the schema",
                            "params",
                            &error,
                        )
                    })?;
            super::child_permissions::inspect_child_permission(
                manager,
                owner,
                &request.session_id,
                &request.child_id,
            )
            .await
        } else {
            let request =
                serde_json::from_value::<super::child_permissions::UpdateChildPermission>(params)
                    .map_err(|error| {
                    crate::wire_error::json_error(
                        "Child permission update parameters must match the schema",
                        "params",
                        &error,
                    )
                })?;
            super::child_permissions::update_child_permission(manager, owner, request).await
        };
    }
    if !METHODS.contains(&command.method.as_str()) {
        return Err(WireError::new("unsupported", "Method is not supported"));
    }
    Box::pin(dispatch_session(manager, owner, command, sender_socket)).await
}

// Keep system dispatch, cold-session admission and active commands in
// separate futures. A deferred open can checkpoint a full Agent startup
// while the caller still owns the request and its cancellation boundary.
async fn dispatch_session(
    manager: &Manager,
    owner: &str,
    command: &Command,
    sender_socket: Option<String>,
) -> Result<Value, WireError> {
    let id = command
        .session_id
        .as_deref()
        .ok_or_else(|| invalid("session_id is required for this command"))?;
    if command.method == SESSION_DELETE {
        // Deletion answers retries from its tombstone, so it runs before the
        // live-record lookup that would report an already deleted session.
        let params = parse::<DeleteSession>(command)?;
        if !params.force && params.expected_revision.is_none() {
            return Err(invalid(
                "expected_revision is required unless force is true",
            ));
        }
        return super::deletion::delete_session_with_policy(
            manager,
            owner,
            id,
            params.expected_revision,
            params.force,
        )
        .await;
    }
    if command.method == EXECUTIONS_LIST {
        let params = parse(command)?;
        return super::execution_history::list(manager, owner, id, params).await;
    }
    if command.method == PERMISSION_GET
        && parse::<PermissionQuery>(command)?.view == Some(PermissionProjection::Current)
    {
        return permissions::current_permissions(manager, owner, id).await;
    }
    if matches!(
        command.method.as_str(),
        STATE_GET | STATE_METADATA | STATE_INSPECTION
    ) {
        let _: Empty = parse(command)?;
        return manager.inspect_state(owner, id, &command.method).await;
    }
    let record = manager.record(owner, id).await?;
    match command.method.as_str() {
        EXECUTIONS_CANCEL => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct CancelExecution {
                execution_id: u64,
            }
            let params: CancelExecution = parse(command)?;
            let slot = manager
                .registry
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(id)
                .cloned()
                .ok_or_else(unavailable)?;
            let managed = slot.active.lock().await.clone().ok_or_else(|| {
                WireError::new(
                    "closed",
                    "Open the session explicitly before cancelling an execution",
                )
            })?;
            managed
                .session
                .cancel_execution(ExecutionId(params.execution_id))
                .await
                .map_err(safe)?;
            return Ok(json!({"requested":true,"execution_id":params.execution_id}));
        }
        EXECUTIONS_READ => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct ReadTask {
                execution_id: u64,
                cursor: Option<u64>,
                max_bytes: Option<usize>,
            }
            let params: ReadTask = parse(command)?;
            if params.max_bytes.is_some_and(|max| max == 0 || max > 65536) {
                return Err(invalid("max_bytes must be between 1 and 65536"));
            }
            let slot = manager
                .registry
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(id)
                .cloned()
                .ok_or_else(unavailable)?;
            let managed = slot.active.lock().await.clone().ok_or_else(|| {
                WireError::new(
                    "closed",
                    "Open the session explicitly before reading retained execution output",
                )
            })?;
            return managed
                .session
                .read_execution_output(
                    ExecutionId(params.execution_id),
                    params.cursor.unwrap_or(0),
                    params.max_bytes.unwrap_or(16384),
                )
                .and_then(|page| {
                    serde_json::to_value(page)
                        .map_err(|_| Error::protocol("execution output serialization failed"))
                })
                .map_err(safe);
        }
        EXECUTIONS_CONTENT => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct ReadContent {
                execution_id: u64,
                field: microcrab_session::runtime::execution::ExecutionContentField,
                cursor: Option<u64>,
                max_bytes: Option<usize>,
            }
            let params: ReadContent = parse(command)?;
            if params.max_bytes.is_some_and(|max| max == 0 || max > 65536) {
                return Err(invalid("max_bytes must be between 1 and 65536"));
            }
            let slot = manager
                .registry
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(id)
                .cloned()
                .ok_or_else(unavailable)?;
            let managed = slot.active.lock().await.clone().ok_or_else(|| {
                WireError::new(
                    "closed",
                    "Retained execution content is unavailable in a closed runtime",
                )
            })?;
            return managed
                .session
                .executions()
                .read_content(
                    ExecutionId(params.execution_id),
                    params.field,
                    params.cursor.unwrap_or(0),
                    params.max_bytes.unwrap_or(16384),
                )
                .and_then(|page| {
                    serde_json::to_value(page)
                        .map_err(|_| Error::protocol("execution content serialization failed"))
                })
                .map_err(safe);
        }
        DISPLAY_OBSERVATIONS => {
            return super::display::query(manager, owner, id, parse(command)?).await;
        }
        AUDIT_REQUESTS => {
            let selector = parse::<super::audit::Request>(command)?;
            return serde_json::to_value(super::audit::query(manager, owner, id, selector).await?)
                .map_err(|_| serialization());
        }
        ROUND_LIMIT_REPLY => {
            return Err(WireError::new(
                "socket_required",
                "Round confirmations require the current executor socket",
            ));
        }
        PERMISSION_REPLY => {
            return Err(WireError::new(
                "socket_required",
                "Permission replies require the current executor socket",
            ));
        }
        CLIENT_TOOLS_CALLS => {
            let params = parse::<super::client_tools::ClientCallsQuery>(command)?;
            let page = manager
                .client_tools(id)
                .await
                .map_err(safe)?
                .calls_page(params.cursor.unwrap_or(0), params.limit.unwrap_or(64))
                .await
                .map_err(safe)?;
            return serde_json::to_value(page).map_err(|_| serialization());
        }
        CLIENT_TOOLS_BIND
        | CLIENT_TOOLS_RESULT
        | CLIENT_TOOLS_UNBIND
        | CLIENT_TOOLS_PREPARE
        | CLIENT_TOOLS_OUTPUT
        | CLIENT_TOOLS_ARGUMENTS
        | CLIENT_TOOLS_SECRET
        | CLIENT_TOOLS_SECRET_OPERATION
        | CLIENT_TOOLS_DECISION => {
            return Err(WireError::new(
                "socket_required",
                "Client tool execution belongs to its authenticated socket",
            ));
        }
        SESSION_BLOCKS => {
            let params: Messages = parse(command)?;
            return manager.inspect_message_page(&record, &params).await;
        }
        _ => {}
    }
    if command.method == "turn.get" {
        let params: Operation = parse(command)?;
        operation_id(&params.operation_id)?;
        let operation = manager
            .directory
            .get_operation(owner, &params.operation_id)
            .await
            .map_err(safe)?
            .filter(|operation| operation.session_id == id)
            .ok_or_else(unavailable)?;
        return serde_json::to_value(reconcile(manager, operation).await?)
            .map_err(|_| serialization());
    }
    if command.method == HISTORY_TRAVEL {
        let params: Direction = parse(command)?;
        if let Some(operation) = history::existing(manager, owner, command, &params).await? {
            return history::response(manager, operation).await;
        }
    }
    if matches!(
        command.method.as_str(),
        TURN_SUBMIT
            | TURN_RETRY
            | TURN_QUEUE
            | TURN_STEER
            | INBOX_UPDATE
            | INBOX_REMOVE
            | INBOX_RESUME
            | SESSION_SLASH
    ) {
        let id = if command.method == SESSION_SLASH {
            slash::operation_id_for_replay(command)?
        } else if command.method == INBOX_RESUME {
            let params: ResumePending = parse(command)?;
            params.validate()?;
            params.operation_id
        } else if matches!(command.method.as_str(), INBOX_UPDATE | INBOX_REMOVE) {
            inbox::mutation_operation_id(command)?
        } else if command.method == TURN_RETRY {
            let params: Retry = parse(command)?;
            operation_id(&params.failed_operation_id)?;
            params.operation_id
        } else {
            let params: Submit = parse(command)?;
            if params.activate_if_idle && command.method != TURN_QUEUE {
                return Err(WireError::new(
                    "invalid_request",
                    "Idle activation is only valid for turn.queue",
                ));
            }
            validate_input(&params.input)?;
            params.operation_id
        };
        operation_id(&id)?;
        let digest = hash(command)?;
        if let Some(operation) = manager
            .directory
            .get_operation(owner, &id)
            .await
            .map_err(safe)?
        {
            return replay(reconcile(manager, operation).await?, command, &digest);
        }
    }
    if command.method == "session.archive" {
        let expected_revision = parse::<Revision>(command)?.expected_revision;
        return super::deletion::archive_session(manager, owner, id, Some(expected_revision)).await;
    }
    if command.method == VAULT_UNLOCK {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct VaultUnlock {
            #[serde(default)]
            key_hex: Option<String>,
        }
        let params: VaultUnlock = parse(command)?;
        let key = match params.key_hex {
            Some(raw) => super::decode_vault_key_hex(&raw).map_err(invalid)?,
            None => manager
                .lookup_caller_vault_key(owner, id)
                .ok_or_else(|| invalid(super::INVALID_VAULT_KEY_HEX))?,
        };
        let (status, sealed_vault, surrogates) =
            manager.unlock_session_vault(owner, record, key).await?;
        return Ok(json!({
            "session_id": id,
            "vault_status": status.as_str(),
            "sealed_vault": sealed_vault,
            "surrogates": surrogates,
        }));
    }
    if command.method == SESSION_OPEN {
        let _: Empty = parse(command)?;
    }
    if command.method == SESSION_RETRY_AUTO_COMPACTION {
        return Box::pin(super::auto_compaction::retry(
            manager, owner, record, command,
        ))
        .await;
    }
    if command.method == SESSION_RETRY_AGENT_INIT {
        return Box::pin(super::agent_init::retry(manager, owner, record, command)).await;
    }
    if command.method == "session.close" {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct CloseRuntime {
            expected_revision: Option<u64>,
        }
        let params: CloseRuntime = parse(command)?;
        let slot = {
            let registry = manager.registry.lock().unwrap_or_else(|e| e.into_inner());
            registry.get(id).cloned()
        };
        let active_managed = match slot {
            Some(slot) => slot.active.lock().await.clone(),
            None => None,
        };
        if let Some(managed) = active_managed {
            let closed = Box::pin(close_session(
                manager,
                &managed,
                owner,
                id,
                params.expected_revision,
            ))
            .await?;
            // Project the now-dormant journal off the request path so the next
            // attach is answered from the manifest-keyed cache.
            manager.warm_dormant(record.clone());
            return Ok(closed);
        } else {
            let mut closed =
                view::session(manager, &record, manager.config.legacy_model(), "closed");
            view::project_pending_resolution(manager, &record, &mut closed).await?;
            return Ok(closed);
        }
    }
    if command.method == SESSION_INTERRUPT && manager.record_allowed(&record) {
        // Stop must not queue behind journal admission (an attach refresh or a
        // dormant projection holds it): an active runtime is interrupted
        // directly. Only a session without one takes the activation path.
        let _: Empty = parse(command)?;
        let slot = manager
            .registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned();
        let active = match slot {
            Some(slot) => slot.active.lock().await.clone(),
            None => None,
        };
        if let Some(managed) = active {
            managed
                .session
                .interrupt_with_reason(microcrab_session::InterruptReason::UserRequested);
            managed.hub.interrupt_operation();
            return Ok(json!({"requested":true}));
        }
    }
    if command.method == SESSION_RENAME
        && let Some(renamed) = lifecycle::rename_dormant(manager, owner, id, command).await?
    {
        return Ok(renamed);
    }
    if command.method == SESSION_SET_MODEL
        && let Some(updated) = super::model::select_dormant(manager, owner, id, command).await?
    {
        return Ok(updated);
    }
    if record.model_selection.is_none()
        && matches!(
            command.method.as_str(),
            SESSION_OPEN
                | TURN_SUBMIT
                | TURN_RETRY
                | INBOX_RESUME
                | TURN_QUEUE
                | TURN_STEER
                | SESSION_COMPACT
                | SESSION_SLASH
        )
    {
        let slot = manager
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(id)
            .cloned();
        let is_active = match slot {
            Some(slot) => slot.active.lock().await.is_some(),
            None => false,
        };
        if !is_active {
            return Err(super::model::selection_required());
        }
    }
    if record.pending_resolution.is_some()
        && matches!(command.method.as_str(), PERMISSION_GET | PERMISSION_SET)
    {
        return Box::pin(permissions::pending(manager, owner, id, command)).await;
    }
    let managed = if command.method == SESSION_OPEN {
        let activation = if record.pending_resolution.is_some() {
            super::agent_init::Activation::Ordinary
        } else {
            super::agent_init::Activation::Open
        };
        let opened = match Box::pin(manager.activate_with_agent(
            record.clone(),
            true,
            None,
            false,
            None,
            activation,
        ))
        .await
        {
            Err(error) if error.code == "agent_init_deferred" => {
                match Box::pin(super::agent_init::open_deferred(manager, &record)).await {
                    Ok(Some(managed)) => return manager.refresh(&managed).await.map_err(safe),
                    Ok(None) => Err(error),
                    Err(cause) => Err(cause),
                }
            }
            result => result,
        };
        match opened {
            Ok(managed) => managed,
            Err(mut error) => {
                super::agent_init::mark_interrupted(manager, owner, id, &mut error).await;
                return Err(error);
            }
        }
    } else if matches!(
        command.method.as_str(),
        PERMISSION_GET | PERMISSION_SET | "session.interrupt"
    ) {
        Box::pin(manager.activate(record, true, None, true)).await?
    } else {
        Box::pin(manager.active(record, true)).await?
    };
    Box::pin(dispatch_active(
        manager,
        owner,
        id,
        managed,
        command,
        sender_socket,
    ))
    .await
}

async fn dispatch_active(
    manager: &Manager,
    owner: &str,
    id: &str,
    managed: Arc<Managed>,
    command: &Command,
    sender_socket: Option<String>,
) -> Result<Value, WireError> {
    if command.method == "session.interrupt" {
        let _: Empty = parse(command)?;
        managed
            .session
            .interrupt_with_reason(microcrab_session::InterruptReason::UserRequested);
        managed.hub.interrupt_operation();
        return Ok(json!({"requested":true}));
    }
    let gate = managed.commands.lock().await;
    if command.method != PERMISSION_GET && super::agent_init::running(manager, id) {
        return Err(super::agent_init::pending_error());
    }
    if managed.flags.suspended.load(Ordering::Acquire) {
        return Err(WireError::new(
            "host_suspended",
            "Reopen the session after Host reconciliation",
        ));
    }
    let requires_host = !matches!(
        command.method.as_str(),
        "session.open" | "permission.get" | CLIENT_TOOLS_SET | "session.rename"
    );
    if !manager.embedded && requires_host {
        let current_record = managed.record.lock().await.clone();
        manager.record_host(&current_record).await?;
    }
    if managed.flags.closing.load(Ordering::Acquire)
        || managed.flags.faulted.load(Ordering::Acquire)
    {
        return Err(WireError::new("closed", "Session requires reopening"));
    }
    match command.method.as_str() {
        CLIENT_TOOLS_SET => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct UpdateTools {
                expected_revision: u64,
                definitions: Vec<super::client_tools::ClientToolDefinition>,
            }
            let params: UpdateTools = parse(command)?;
            let catalog_record = managed.record.lock().await.clone();
            let _project = manager
                .reserve_project_catalog_operation(&catalog_record)
                .await?;
            let mut record = managed.record.lock().await;
            if record.revision != params.expected_revision {
                return Err(WireError::new(
                    "revision_conflict",
                    "Session revision changed",
                ));
            }
            let applied = managed.client_tools.snapshot().await;
            let frozen = managed.session.context_snapshot().map_err(safe)?;
            if params.definitions.iter().any(|candidate| {
                frozen
                    .tools
                    .iter()
                    .any(|tool| tool.name == candidate.definition.name)
                    && !applied
                        .definitions
                        .iter()
                        .any(|tool| tool.definition.name == candidate.definition.name)
            }) {
                return Err(invalid(
                    "Client tool name collides with an installed native tool",
                ));
            }
            let epoch = managed
                .session
                .state()
                .epoch_id
                .checked_add(1)
                .ok_or_else(|| invalid("Epoch counter exhausted"))?;
            managed
                .client_tools
                .stage(params.definitions, epoch)
                .await
                .map_err(safe)?;
            let revision = record.revision;
            let mut next = record.clone();
            next.revision = revision
                .checked_add(1)
                .ok_or_else(|| invalid("Session revision exhausted"))?;
            next.updated_at_ms = now().max(next.updated_at_ms);
            match manager.directory.replace(owner, revision, next).await {
                Ok(next) => *record = next,
                Err(error) => {
                    managed.flags.faulted.store(true, Ordering::Release);
                    return Err(safe(error));
                }
            }
            managed
                .client_tools
                .acknowledge_pending()
                .await
                .map_err(safe)?;
            let (owner, session_id) = (record.owner.clone(), record.id.clone());
            drop(record);
            if let Some(registrations) = managed.client_tools.pending_registrations().await {
                let mut tools: Vec<Arc<dyn microcrab_session::runtime::tool::Tool>> = registrations
                    .into_iter()
                    .filter_map(|entry| match entry {
                        microcrab_session::runtime::ToolRegistration::External(tool) => Some(tool),
                        _ => None,
                    })
                    .collect();
                super::teamwork::extend_external_tools_for_session(
                    manager,
                    &owner,
                    &session_id,
                    &mut tools,
                )
                .await
                .map_err(safe)?;
                managed
                    .session
                    .replace_external_tools(tools)
                    .await
                    .map_err(safe)?;
            }
            let mut value = serde_json::to_value(managed.client_tools.snapshot().await)
                .map_err(|_| serialization())?;
            value["pending_catalog_change"] = json!(true);
            Ok(value)
        }
        "session.open" => {
            let _: Empty = parse(command)?;
            if managed.hub.operation().is_none() {
                match managed.session.reconcile_model_catalog().await {
                    Ok(()) | Err(Error::Busy) => {}
                    Err(error) => return Err(safe(error)),
                }
            }
            Ok(managed.hub.snapshot())
        }
        PERMISSION_GET => permission_projection(&managed),
        "workspace.files" => {
            let params: Files = parse(command)?;
            let pattern = params.pattern.unwrap_or_else(|| "**/*".into());
            if pattern.len() > 4096 {
                return Err(invalid("Workspace pattern exceeds 4096 bytes"));
            }
            let request = microcrab_host_api::GlobRequest {
                root: ".".into(),
                pattern,
                include_hidden: false,
                include_ignored: false,
                include_directories: false,
                max_results: params.limit.unwrap_or(100).clamp(1, 200),
            };
            let files = microcrab_host_api::Host::glob(
                managed.host.as_ref(),
                request,
                tokio_util::sync::CancellationToken::new(),
            )
            .await
            .map_err(|error| {
                WireError::new(
                    "workspace_unavailable",
                    error
                        .public_reason()
                        .filter(|reason| reason.len() <= 2048)
                        .unwrap_or("Workspace listing failed"),
                )
            })?;
            let items: Vec<_> = files
                .entries
                .into_iter()
                .filter(|entry| entry.kind == microcrab_host_api::GlobEntryKind::File)
                .map(|entry| entry.path)
                .collect();
            Ok(json!({"items":items,"truncated":files.truncated}))
        }
        "session.rename" => {
            let params: Rename = parse(command)?;
            validate_text(
                &params.title,
                "Session title must not be empty",
                "Session title exceeds 4096 bytes",
                4096,
            )?;
            let mut record = managed.record.lock().await;
            let mut next = record.clone();
            next.title = params.title;
            next.revision = params
                .expected_revision
                .checked_add(1)
                .ok_or_else(|| invalid("Revision counter is exhausted"))?;
            next.updated_at_ms = now();
            *record = manager
                .directory
                .replace(owner, params.expected_revision, next)
                .await
                .map_err(safe)?;
            let result = view::session(
                manager,
                &record,
                manager.config.legacy_model(),
                if managed.hub.operation().is_some() {
                    "running"
                } else {
                    "idle"
                },
            );
            drop(record);
            // An explicit user title wins even when it equals the default label.
            // Cancel only after its durable CAS succeeds, outside the record lock.
            super::naming::stop(&managed).await.map_err(|error| {
                let detail = super::CleanupDetail::from_join(error);
                WireError::new(detail.code, detail.message)
            })?;
            super::naming::suppress_after_manual(&managed, manager.directory.as_ref())
                .await
                .map_err(safe)?;
            manager.refresh(&managed).await.map_err(safe)?;
            Ok(result)
        }
        "permission.set" => Box::pin(permission(manager, &managed, command)).await,
        TURN_QUEUE | TURN_STEER => {
            Box::pin(inbox::insert(
                manager,
                managed.clone(),
                command,
                sender_socket,
            ))
            .await
        }
        INBOX_UPDATE | INBOX_REMOVE => {
            Box::pin(inbox::mutate(manager, managed.clone(), command)).await
        }
        TURN_SUBMIT | TURN_RETRY | INBOX_RESUME => {
            Box::pin(turn::submit_with_sender(
                manager,
                managed.clone(),
                command,
                sender_socket,
            ))
            .await
        }
        "checkpoint.create" => {
            let _: Empty = parse(command)?;
            idle(&managed)?;
            managed
                .session
                .checkpoint_navigation()
                .await
                .map_err(safe)?;
            manager.refresh(&managed).await.map_err(safe)?;
            Ok(json!({"cursor":managed.journal.cursor().await}))
        }
        HISTORY_TRAVEL => {
            let params: Direction = parse(command)?;
            Box::pin(history::travel(manager, &managed, command, params)).await
        }
        "session.compact" => {
            let params: Compact = parse(command)?;
            super::compaction::start(manager, managed.clone(), command, params).await
        }
        SESSION_SLASH => {
            Box::pin(slash::execute(
                manager,
                managed.clone(),
                command,
                sender_socket,
                gate,
            ))
            .await
        }
        "session.set_model" => {
            let params: ModelSetting = parse(command)?;
            super::model::select(
                manager,
                &managed,
                params.expected_revision,
                ModelSelection {
                    provider_id: params.provider_id,
                    model: params.model,
                    variant: params.variant,
                },
            )
            .await
        }
        "session.set_mode" => {
            let params: Mode = parse(command)?;
            if params.mode.is_empty() {
                return Err(invalid("Session mode must not be empty"));
            }
            if params.mode.len() > 256 {
                return Err(invalid("Session mode exceeds 256 bytes"));
            }
            let mut record = managed.record.lock().await;
            if params
                .expected_revision
                .is_some_and(|expected| expected != record.revision)
            {
                return Err(WireError::new(
                    "revision_conflict",
                    "Session revision changed",
                ));
            }
            managed.session.validate_mode(&params.mode).map_err(safe)?;
            let revision = record.revision;
            let mut next = record.clone();
            next.mode = Some(params.mode.clone());
            next.revision = revision
                .checked_add(1)
                .ok_or_else(|| invalid("Session revision exhausted"))?;
            next.updated_at_ms = now().max(record.updated_at_ms);
            *record = match manager.directory.replace(owner, revision, next).await {
                Ok(next) => next,
                Err(error) => {
                    managed.flags.faulted.store(true, Ordering::Release);
                    return Err(safe(error));
                }
            };
            drop(record);
            if let Err(error) = managed.session.select_mode(params.mode).await {
                managed.flags.faulted.store(true, Ordering::Release);
                managed
                    .session
                    .interrupt_with_reason(microcrab_session::InterruptReason::StateReplaced);
                return Err(safe(error));
            }
            let record = managed.record.lock().await;
            let mut snapshot = managed.hub.snapshot();
            let status =
                if managed.session.inbox_snapshot().active || managed.hub.operation().is_some() {
                    "running"
                } else {
                    "idle"
                };
            let mut session =
                view::session(manager, &record, manager.config.legacy_model(), status);
            // select_mode has returned successfully. Report the applied fact
            // from this exact runtime, not the just-written Directory selection.
            view::project_live_session(&mut session, &managed.session).map_err(safe)?;
            super::model::project_route(&managed, &record, &mut session);
            let catalog = slash::catalog_value(&managed.session).await;
            snapshot["session"] = session.clone();
            snapshot["slash_catalog"] = catalog.clone();
            managed.hub.session(session);
            managed.hub.slash_catalog(catalog);
            Ok(snapshot)
        }
        _ => Err(WireError::new(
            "unsupported",
            "Method is handled by the WebSocket subscription owner",
        )),
    }
}
