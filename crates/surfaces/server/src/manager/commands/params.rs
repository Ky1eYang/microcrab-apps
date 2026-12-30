//! Shared command parameter schemas, validation helpers, and receipt reconciliation.
use super::super::{Managed, Manager, now, safe, view};
use super::inbox;
use crate::storage::domain::{OperationRecord, SessionRecord};
use microcrab_protocol::{
    ImageSource, InputPart,
    application::{Command, WireError},
};
use microcrab_session::SessionInput;
use microcrab_storage::ModelSelection;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::sync::Arc;
pub(in crate::manager) fn invalid(reason: &'static str) -> WireError {
    WireError::new("invalid_request", reason)
}
pub(in crate::manager) fn serialization() -> WireError {
    WireError::new("internal_error", "Server response serialization failed")
}
pub(in crate::manager) fn validate_text(
    value: &str,
    empty: &'static str,
    budget: &'static str,
    max: usize,
) -> Result<(), WireError> {
    if value.trim().is_empty() {
        return Err(invalid(empty));
    }
    if value.len() > max {
        return Err(invalid(budget));
    }
    Ok(())
}
pub(in crate::manager) fn parse<T: DeserializeOwned>(command: &Command) -> Result<T, WireError> {
    serde_json::from_value(command.params.clone()).map_err(|error| {
        crate::wire_error::json_error(
            "Command parameters must match the command schema",
            "params",
            &error,
        )
    })
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::manager) struct ResumePending {
    pub(in crate::manager) operation_id: String,
    pub(in crate::manager) expected_inbox_id: String,
    pub(in crate::manager) item_id: u64,
    pub(in crate::manager) expected_revision: u64,
}
impl ResumePending {
    pub(in crate::manager) fn validate(&self) -> Result<(), WireError> {
        inbox::validate_target(
            &self.expected_inbox_id,
            self.item_id,
            self.expected_revision,
        )
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::manager) struct EmptySettings {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::manager) struct Empty {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::manager) struct ProjectParams {
    pub(in crate::manager) project_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::manager) struct ProjectOperations {
    pub(in crate::manager) project_id: String,
    #[serde(default)]
    pub(in crate::manager) limit: Option<usize>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::manager) struct HostReconcile {
    pub(in crate::manager) project_id: String,
    #[serde(default)]
    pub(in crate::manager) connection_generation: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateProject {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub root: Option<String>,
    #[serde(default)]
    pub host_id: Option<String>,
    #[serde(default)]
    pub workspace_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RenameProject {
    pub project_id: String,
    pub name: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeleteProject {
    pub project_id: String,
    #[serde(default)]
    pub force: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::manager) struct CatalogParams {
    #[serde(default)]
    pub(in crate::manager) project_id: Option<String>,
    #[serde(default)]
    pub(in crate::manager) conversation_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Create {
    pub(crate) project_id: Option<String>,
    #[serde(default)]
    pub(crate) conversation_id: Option<String>,
    #[serde(default)]
    pub(crate) agent: Option<String>,
    #[serde(default)]
    pub(crate) component: Option<String>,
    #[serde(default)]
    pub(crate) mode: Option<String>,
    #[serde(default)]
    pub(crate) title: Option<String>,
    #[serde(default)]
    pub(crate) model_selection: Option<ModelSelection>,
    #[serde(
        default,
        deserialize_with = "crate::config::settings::nullable_override"
    )]
    pub(crate) functional_generate: Option<Option<ModelSelection>>,
    #[serde(
        default,
        deserialize_with = "crate::config::settings::nullable_override"
    )]
    pub(crate) delegate_generate: Option<Option<ModelSelection>>,
    #[serde(
        default,
        deserialize_with = "crate::config::settings::nullable_override"
    )]
    pub(crate) functional_decision: Option<Option<ModelSelection>>,
    #[serde(default)]
    pub(crate) client_tools: Vec<super::super::client_tools::ClientToolDefinition>,
    #[serde(default)]
    pub(crate) system_template: Option<String>,
    #[serde(default)]
    pub(crate) compact_template: Option<String>,
    #[serde(default)]
    pub(crate) auto_compact_template: Option<String>,
    #[serde(default)]
    pub(crate) rename_template: Option<String>,
    #[serde(default)]
    pub(crate) action_review_template: Option<String>,
    #[serde(default)]
    pub(crate) client_prompt: Option<String>,
    pub(crate) operation_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelSetting {
    pub(crate) expected_revision: u64,
    pub(crate) provider_id: String,
    pub(crate) model: String,
    #[serde(default)]
    pub(crate) variant: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::manager) struct Submit {
    pub(in crate::manager) input: SessionInput,
    pub(in crate::manager) operation_id: String,
    #[serde(default)]
    pub(in crate::manager) activate_if_idle: bool,
    #[serde(default)]
    pub(in crate::manager) sealed_vault_delta: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::manager) struct Retry {
    pub(in crate::manager) operation_id: String,
    pub(in crate::manager) failed_operation_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Operation {
    pub(crate) operation_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rename {
    pub(crate) title: String,
    pub(crate) expected_revision: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Revision {
    pub(crate) expected_revision: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeleteSession {
    #[serde(default)]
    pub(crate) expected_revision: Option<u64>,
    #[serde(default)]
    pub(crate) force: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::manager) struct Direction {
    #[serde(default)]
    pub(in crate::manager) operation_id: Option<uuid::Uuid>,
    pub(in crate::manager) direction: String,
    #[serde(default)]
    pub(in crate::manager) message_id: Option<String>,
    #[serde(default)]
    pub(in crate::manager) expected_checkpoint_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Compact {
    #[serde(default)]
    pub(crate) instruction: String,
    #[serde(default)]
    pub(crate) operation_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Mode {
    pub(crate) mode: String,
    #[serde(default)]
    pub(crate) expected_revision: Option<u64>,
}
pub(crate) struct Permission {
    pub(crate) expected_revision: u64,
    pub(crate) overrides: Vec<microcrab_permission::Permission>,
    pub(crate) review: bool,
}
impl<'de> Deserialize<'de> for Permission {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RawPermission {
            expected_revision: u64,
            overrides: Vec<microcrab_permission::Permission>,
            review: bool,
            #[serde(
                default,
                rename = "review_model",
                deserialize_with = "microcrab_permission::reject_retired_review_model"
            )]
            _review_model: (),
        }
        let raw = RawPermission::deserialize(deserializer)?;
        Ok(Self {
            expected_revision: raw.expected_revision,
            overrides: raw.overrides,
            review: raw.review,
        })
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Files {
    #[serde(default)]
    pub(crate) pattern: Option<String>,
    #[serde(default)]
    pub(crate) limit: Option<usize>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Messages {
    #[serde(default)]
    pub(crate) lineage: Option<String>,
    #[serde(default)]
    pub(crate) before_message_id: Option<String>,
    #[serde(default)]
    pub(crate) after_message_id: Option<String>,
    #[serde(default)]
    pub(crate) before_cursor: Option<usize>,
    #[serde(default)]
    pub(crate) limit: Option<usize>,
}
/// Carry only explicit validated retry ancestry; same-position failures are unrelated.
pub(in crate::manager) fn copy_retry_link(source: &Value, target: &mut Value) {
    for field in ["retry_of_operation_id", "retry_after_message_id"] {
        if let Some(value) = source.get(field) {
            target[field] = value.clone();
        }
    }
}

pub(in crate::manager) async fn reconcile(
    manager: &Manager,
    mut operation: OperationRecord,
) -> Result<OperationRecord, WireError> {
    if operation.method == super::HISTORY_TRAVEL {
        return super::history::observe(manager, operation).await;
    }
    let revision = operation.revision;
    if project_restart_interruption(&manager.instance, &mut operation) {
        operation.revision += 1;
        operation.updated_at_ms = now().max(operation.updated_at_ms);
        return manager
            .directory
            .replace_operation(&operation.owner.clone(), revision, operation)
            .await
            .map_err(safe);
    }
    Ok(operation)
}

/// Project the same restart outcome for durable reconciliation and read-only observation.
pub(in crate::manager) fn project_restart_interruption(
    instance: &str,
    operation: &mut OperationRecord,
) -> bool {
    if !matches!(operation.status.as_str(), "accepted" | "running")
        || operation
            .result
            .as_ref()
            .and_then(|value| value.get("server_instance"))
            .and_then(Value::as_str)
            == Some(instance)
    {
        return false;
    }
    operation.status = "interrupted".into();
    let mut result = json!({"error":{"code":"process_restarted","message":"Operation interrupted by server restart"}});
    if let Some(previous) = &operation.result {
        copy_retry_link(previous, &mut result);
        if operation.method == super::SESSION_CREATE
            && let Some(component) = previous["component"].as_str()
        {
            result["component"] = json!(component);
        }
    }
    operation.result = Some(result);
    true
}
pub(in crate::manager) fn operation_id(id: &str) -> Result<(), WireError> {
    uuid::Uuid::parse_str(id)
        .map(|_| ())
        .map_err(|_| invalid("operation_id must be a UUID"))
}
pub(in crate::manager) fn hash(command: &Command) -> Result<String, WireError> {
    microcrab_storage::history::content_hash(
        &json!({"method":command.method,"session_id":command.session_id,"params":command.params}),
    )
    .map_err(safe)
}
pub(in crate::manager) fn replay(
    record: OperationRecord,
    command: &Command,
    digest: &str,
) -> Result<Value, WireError> {
    if record.method != command.method
        || record.payload_hash != digest
        || command
            .session_id
            .as_ref()
            .is_some_and(|id| id != &record.session_id)
    {
        Err(WireError::new(
            "operation_conflict",
            "Operation ID was used for another request",
        ))
    } else {
        serde_json::to_value(record).map_err(|_| serialization())
    }
}

/// One `session.list` item, or `None` when its project is not visible. Shared
/// by the list command and `sessions.changed` upserts so both agree exactly.
pub(in crate::manager) async fn list_item(
    manager: &Manager,
    record: SessionRecord,
) -> Result<Option<Value>, WireError> {
    if !manager.project_visible(&record).await {
        return Ok(None);
    }
    let record = manager.selected_record(record).await?;
    let slot = manager
        .registry
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&record.id)
        .cloned();
    // A slot that is activating holds its lock through assembly; do not treat
    // an in-flight activation as an interrupted dormant resolution.
    let (current, activating) = match slot {
        Some(slot) => match slot.active.try_lock() {
            Ok(active) => (
                active
                    .as_ref()
                    .map(|managed| managed.hub.snapshot()["session"].clone()),
                false,
            ),
            Err(_) => (None, true),
        },
        None => (None, false),
    };
    let mut item = match current {
        Some(session) => session,
        None => {
            let mut value = view::session(
                manager,
                &record,
                &manager.config.provider.model,
                if record.archived { "closed" } else { "idle" },
            );
            if !activating {
                view::project_pending_resolution(manager, &record, &mut value).await?;
            }
            value
        }
    };
    if let Some(pin) = manager.pins.session(&record.id).await.map_err(safe)? {
        item["component"] = json!(pin.component_digest);
    }
    item["host_connected"] = json!(manager.embedded || manager.record_host(&record).await.is_ok());
    Ok(Some(item))
}
pub(in crate::manager) fn idle(managed: &Managed) -> Result<(), WireError> {
    if managed.hub.operation().is_some() || managed.session.inbox_snapshot().active {
        Err(WireError::new("busy", "Session is busy"))
    } else {
        Ok(())
    }
}
pub(in crate::manager) fn browser_input_resolver(
    managed: &Managed,
    socket: String,
    input: &mut SessionInput,
) -> Result<Arc<dyn microcrab_session::InputAdmissionResolver>, WireError> {
    let hub = Arc::downgrade(&managed.hub);
    managed
        .client_tools
        .browser_input_resolver(
            Some(socket),
            input,
            managed.session.state_handle(),
            move || {
                // Publish before the admitted provider request can create a client
                // invocation; the frontend can start its existing bind buffer first.
                if let Some(hub) = hub.upgrade() {
                    hub.publish(super::super::SessionRuntimeEvent::ClientToolsLeaseChanged(
                        json!({"executor_connected": true}),
                    ));
                }
            },
        )
        .map_err(safe)
}

pub(in crate::manager) fn validate_input(input: &SessionInput) -> Result<(), WireError> {
    for part in &input.parts {
        if let InputPart::Image { source, .. } = part
            && matches!(source, ImageSource::Path { .. } | ImageSource::Url { .. })
        {
            return Err(WireError::new(
                "unsupported_image_source",
                "Browser images require inline data",
            ));
        }
    }
    Ok(())
}
