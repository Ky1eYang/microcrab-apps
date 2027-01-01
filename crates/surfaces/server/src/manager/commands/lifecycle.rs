//! Session creation, closing, archiving, deletion settlement, and dormant rename.
use super::super::{Managed, Manager, now, safe, unavailable, view};
use super::params::{
    Create, Operation, Rename, hash, invalid, operation_id, parse, project_restart_interruption,
    reconcile, replay, serialization, validate_text,
};
use crate::storage::domain::{OperationRecord, RECORD_VERSION, SessionRecord};
use microcrab_protocol::application::{Command, WireError};
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Instant,
};
pub(in crate::manager) async fn close_session(
    manager: &Manager,
    managed: &Managed,
    owner: &str,
    id: &str,
    expected_revision: Option<u64>,
) -> Result<Value, WireError> {
    finish_session(manager, managed, owner, id, expected_revision, false, false).await
}
pub(in crate::manager) async fn archive_managed(
    manager: &Manager,
    managed: &Managed,
    owner: &str,
    id: &str,
    expected_revision: Option<u64>,
) -> Result<Value, WireError> {
    finish_session(manager, managed, owner, id, expected_revision, true, false).await
}
/// Close a live runtime without changing archive state, so a caller that removes
/// the record owns the metadata transition. Shares the ordinary close fences.
pub(in crate::manager) async fn settle_for_delete(
    manager: &Manager,
    managed: &Managed,
    owner: &str,
    id: &str,
) -> Result<(), WireError> {
    // The directory record is already removed; the seal, not a revision,
    // excludes further edits.
    finish_session(manager, managed, owner, id, None, false, true)
        .await
        .map(|_| ())
}
async fn finish_session(
    manager: &Manager,
    managed: &Managed,
    owner: &str,
    id: &str,
    expected_revision: Option<u64>,
    archive: bool,
    discard_snapshot: bool,
) -> Result<Value, WireError> {
    {
        let _gate = managed.commands.lock().await;
        if archive && managed.flags.closing.load(Ordering::Acquire) {
            return Err(WireError::new("closed", "Session is closing"));
        }
        if let Some(expected) = expected_revision
            && managed.record.lock().await.revision != expected
        {
            return Err(WireError::new(
                "revision_conflict",
                "Session revision changed",
            ));
        }
        managed.flags.closing.store(true, Ordering::Release);
        managed
            .session
            .interrupt_with_reason(microcrab_session::InterruptReason::SessionClosed);
        managed.flags.close_token.cancel();
        managed.hub.interrupt_operation();
        super::super::naming::stop(managed).await.map_err(|error| {
            let detail = super::super::CleanupDetail::from_join(error);
            WireError::new(detail.code, detail.message)
        })?;
    }
    // Keep a containment failure quarantined. Successful cleanup permits removal
    // even when the subsequent archive metadata publication fails.
    let cleanup = if discard_snapshot {
        manager.close_managed_for_delete(managed).await
    } else {
        manager
            .close_managed_owned(managed, !archive && expected_revision.is_some())
            .await
    };
    cleanup.map_err(|failure| failure.wire_error())?;
    let result = async {
        if archive {
            let mut current = managed.record.lock().await;
            // Owned turn settlement may have advanced this revision after seal;
            // ordinary edits are now excluded by closing, so preserve that result.
            let revision = current.revision;
            let mut next = current.clone();
            next.archived = true;
            next.revision = revision
                .checked_add(1)
                .ok_or_else(|| invalid("Session revision counter is exhausted"))?;
            next.updated_at_ms = now().max(current.updated_at_ms);
            *current = manager
                .directory
                .replace(owner, revision, next)
                .await
                .map_err(safe)?;
            let session = super::super::deletion::archived_view(manager, &current).await?;
            managed.hub.session(session.clone());
            Ok(session)
        } else {
            Ok(json!({"closed":true}))
        }
    }
    .await;
    let slot = {
        manager
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(id)
            .cloned()
    };
    if let Some(slot) = slot {
        let active = slot.active.lock().await;
        if active
            .as_ref()
            .is_some_and(|session| std::ptr::eq(session.as_ref(), managed))
        {
            let mut registry = manager
                .registry
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if registry
                .get(id)
                .is_some_and(|current| Arc::ptr_eq(current, &slot))
            {
                registry.remove(id);
            }
        }
    }
    result
}
pub(super) async fn observe_create_operation(
    manager: &Manager,
    owner: &str,
    params: Operation,
) -> Result<Value, WireError> {
    operation_id(&params.operation_id)?;
    let mut operation = manager
        .directory
        .get_operation(owner, &params.operation_id)
        .await
        .map_err(safe)?
        .filter(|operation| operation.method == super::SESSION_CREATE)
        .ok_or_else(|| {
            WireError::new(
                "operation_not_found",
                "Session creation receipt unavailable",
            )
        })?;
    project_restart_interruption(&manager.instance, &mut operation);
    serde_json::to_value(operation).map_err(|_| serialization())
}

pub(in crate::manager) async fn create(
    manager: &Manager,
    owner: &str,
    command: &Command,
) -> Result<Value, WireError> {
    let params: Create = parse(command)?;
    operation_id(&params.operation_id)?;
    let digest = hash(command)?;
    if let Some(operation) = manager
        .directory
        .get_operation(owner, &params.operation_id)
        .await
        .map_err(safe)?
    {
        let operation = reconcile(manager, operation).await?;
        let _ = replay(operation.clone(), command, &digest)?;
        if operation.status != "completed" {
            return Err(WireError::new(
                "operation_interrupted",
                "Session creation requires reconciliation",
            ));
        }
        return operation
            .result
            .ok_or_else(|| WireError::new("operation_failed", "Creation receipt unavailable"));
    }
    // Reject reserved names and malformed browser catalogs before publishing
    // any creation record, settings receipt, or execution pin.
    super::super::client_tools::validate_catalog(&params.client_tools)
        .map_err(|error| WireError::new("invalid_params", error.diagnostic_reason()))?;
    // Project deletion holds this gate through its child enumeration/publication.
    let admission_started = Instant::now();
    let _identity = manager.identity_gate.lock().await;
    let identity_wait_ms = admission_started.elapsed().as_millis() as u64;
    let defaults = manager
        .effective_settings(owner, params.project_id.as_deref(), None)
        .await?
        .0;
    let creation_overrides = crate::config::settings::SettingsOverrides {
        functional_generate: params.functional_generate.clone(),
        delegate_generate: params.delegate_generate.clone(),
        functional_decision: params.functional_decision.clone(),
        system_template: params.system_template.clone(),
        compact_template: params.compact_template.clone(),
        auto_compact_template: params.auto_compact_template.clone(),
        rename_template: params.rename_template.clone(),
        action_review_template: params.action_review_template.clone(),
        client_prompt: params.client_prompt.clone(),
        ..Default::default()
    };
    let mut creation_settings = defaults.clone();
    creation_settings.overlay(&creation_overrides);
    // Deterministic identity also locates an interrupted creation's frozen inputs.
    let id = if let Some(id) = params.conversation_id.clone() {
        id
    } else {
        microcrab_storage::history::content_hash(&json!([owner, params.operation_id]))
            .map_err(safe)?[..32]
            .to_owned()
    };
    let prior_record = manager.directory.get(owner, &id).await.map_err(safe)?;
    if prior_record.is_none()
        && let Some(snapshot) = manager
            .configuration
            .get(owner, "session_effective", &id)
            .await
            .map_err(safe)?
            .and_then(|record| record.value)
    {
        creation_settings = crate::config::settings::SettingsOverrides::from_stored(snapshot)
            .map_err(|error| {
                WireError::new(
                    "invalid_params",
                    microcrab_protocol::diagnostic::json_reason(&error),
                )
            })?;
    }
    // Validate syntax before Host/provider calls, without materializing missing
    // helper templates as explicit overrides before Guest resolution.
    prior_record
        .as_ref()
        .map(|record| record.prompt_config.clone().unwrap_or_default())
        .unwrap_or_else(|| super::super::prompt_defaults::resolve(&creation_settings))
        .validate()
        .map_err(safe)?;
    let model_selection = params
        .model_selection
        .clone()
        .or_else(|| defaults.model_selection.clone())
        .or_else(|| super::super::model::default_selection(&manager.config))
        .map(super::super::model::normalize)
        .ok_or_else(super::super::model::selection_required)?;
    let resolved_main = super::super::providers::resolve(manager, owner, &model_selection).await?;
    if resolved_main.resolved.provider.protocol.is_decision() {
        return Err(invalid(
            "Native Decision models can only be assigned to functional_decision",
        ));
    }
    super::super::model::validate_roles(manager, owner, &creation_settings).await?;
    let (project_id, project_root_configured, _host) = match (
        params.project_id.as_deref(),
        params.conversation_id.as_deref(),
    ) {
        (Some(project), None) => {
            let registered = manager
                .projects
                .find(project)
                .await
                .filter(|p| p.allows(owner))
                .ok_or_else(unavailable)?;
            let host = manager.project_host(owner, project).await?;
            (Some(registered.id), registered.root, host)
        }
        (None, Some(id)) if !manager.embedded => {
            uuid::Uuid::parse_str(id).map_err(|_| invalid("conversation_id must be a UUID"))?;
            let binding = manager
                .pins
                .conversation(id)
                .await
                .map_err(safe)?
                .filter(|pin| pin.owner == owner)
                .ok_or_else(unavailable)?;
            (
                None,
                binding.workspace_root,
                manager.conversation_host(owner, id).await?,
            )
        }
        _ => return Err(invalid("Specify exactly one project_id or conversation_id")),
    };
    let discovery_started = Instant::now();
    let sources = manager.resolve_owner_agent_sources(owner, false).await;
    let allow_agentless = manager.embedded && sources.is_empty();
    let (components, unavailable_count) =
        tokio::task::spawn_blocking(move || super::super::assembly::main_components(sources))
            .await
            .map_err(|_| WireError::new("operation_failed", "Agent catalog worker failed"))?;
    tracing::info!(
        event = "session.create.discovery",
        elapsed_ms = discovery_started.elapsed().as_millis() as u64,
        unavailable_count,
        "Session creation Agent discovery finished"
    );
    let selected = super::super::assembly::select_component(
        &components,
        params.component.as_deref(),
        allow_agentless,
    )?;
    let discovery_digest = match selected {
        Some(component) => component.discovery_digest(),
        None => super::super::assembly::identity_digest(&[]),
    }
    .map_err(safe)?;
    let catalog = selected
        .map(|component| component.catalog.clone().into_main_agents())
        .unwrap_or_default();
    let (agent, _, mode) = resolve_agent_and_mode(
        &catalog,
        selected.and_then(|component| component.source.name.as_deref()),
        selected.and_then(|component| component.source.mode.as_deref()),
        defaults.agent.as_deref(),
        defaults.mode.as_deref(),
        params.agent,
        params.mode,
    )?;
    if prior_record.is_none() && selected.is_none() {
        super::super::prompt_defaults::resolve(&creation_settings)
            .render_system(None)
            .map_err(safe)?;
    }
    let component_digest = selected.map(|component| component.digest.clone());
    let title = params.title.unwrap_or_else(|| "New session".into());
    validate_text(
        &title,
        "Session title must not be empty",
        "Session title exceeds 4096 bytes",
        4096,
    )?;
    // The execution route and full static identity must precede effectful Resolve.
    let project_root = if manager.embedded {
        manager
            .pins
            .pin_component(crate::storage::domain::execution::SessionComponent {
                session_id: id.clone(),
                component_digest: component_digest.clone(),
                discovery_digest: discovery_digest.clone(),
            })
            .await
            .map_err(|_| {
                WireError::new("component_mismatch", "Session component identity differs")
            })?;
        project_root_configured
    } else if project_id.is_none() {
        let binding = manager
            .pins
            .conversation(&id)
            .await
            .map_err(safe)?
            .ok_or_else(unavailable)?;
        let root = binding.workspace_root.clone();
        manager
            .pins
            .pin_conversation_session(
                crate::storage::domain::execution::ConversationSessionBinding {
                    session_id: id.clone(),
                    conversation: binding,
                    component_digest: component_digest.clone(),
                    discovery_digest,
                },
            )
            .await
            .map_err(|_| {
                WireError::new(
                    "binding_mismatch",
                    "Conversation execution identity differs",
                )
            })?;
        root
    } else {
        let binding = manager
            .pins
            .project(
                project_id
                    .as_deref()
                    .ok_or_else(|| invalid("project_id is required for project binding"))?,
            )
            .await
            .map_err(safe)?
            .ok_or_else(unavailable)?;
        let root = binding.workspace_root.clone();
        manager
            .pins
            .pin_session(crate::storage::domain::execution::SessionBinding {
                session_id: id.clone(),
                project: binding,
                component_digest: component_digest.clone(),
                discovery_digest,
            })
            .await
            .map_err(|_| {
                WireError::new("binding_mismatch", "Session execution identity differs")
            })?;
        root
    };
    let existing = manager.directory.get(owner, &id).await.map_err(safe)?;
    let restore = existing.is_some();
    let record = if let Some(record) = existing {
        if record
            .pending_resolution
            .as_ref()
            .is_some_and(|original| original != &params.operation_id)
            || record.project_id != project_id
            || record.project_root != project_root
            || record.agent != agent
            || record.mode != mode
            || record
                .model_selection
                .as_ref()
                .is_some_and(|selection| selection != &model_selection)
        {
            return Err(WireError::new(
                "operation_conflict",
                "Session creation requires reconciliation",
            ));
        }
        record
    } else {
        let timestamp = now();
        let mut record = SessionRecord {
            version: RECORD_VERSION,
            id: id.clone(),
            owner: owner.into(),
            project_id: project_id.clone(),
            project_root,
            title,
            agent: agent.clone(),
            mode: mode.clone(),
            model_selection: Some(model_selection.clone()),
            auto_compaction: Some(
                defaults
                    .auto_compaction
                    .clone()
                    .unwrap_or_else(|| manager.config.auto_compaction.clone()),
            ),
            prompt_config: None,
            pending_resolution: None,
            permissions: defaults.permissions.clone().unwrap_or_default(),
            review: defaults.review.unwrap_or(true),
            revision: 0,
            archived: false,
            created_at_ms: timestamp,
            updated_at_ms: timestamp,
        };
        if selected.is_some() {
            if super::super::assembly::resolution::has_initial_evidence(manager, owner, &id).await?
            {
                return Err(WireError::new(
                    "operation_conflict",
                    "Initial Agent resolution outcome is unknown; reconcile the original creation operation",
                ));
            }
            record.pending_resolution = Some(params.operation_id.clone());
        }
        let provenance = if record.pending_resolution.is_none() {
            Some(
                super::super::prompt_defaults::freeze_initial(
                    &mut record,
                    &creation_settings,
                    None,
                )
                .map_err(safe)?,
            )
        } else {
            None
        };
        let snapshot = manager
            .configuration
            .get(owner, "session_effective", &id)
            .await
            .map_err(safe)?;
        if snapshot.is_none() {
            // Keep absent, explicitly reset and literal slots distinct across
            // interrupted creation. SessionRecord owns the resolved templates.
            let mut frozen = creation_settings;
            frozen.model_selection = Some(model_selection.clone());
            frozen.agent = agent.clone();
            frozen.mode = mode.clone();
            frozen.auto_compaction = Some(
                defaults
                    .auto_compaction
                    .clone()
                    .unwrap_or_else(|| manager.config.auto_compaction.clone()),
            );
            frozen.auto_naming = Some(defaults.auto_naming.unwrap_or(manager.config.auto_rename));
            manager
                .configuration
                .compare_exchange(owner, "session_effective", &id, 0, Some(json!(frozen)))
                .await
                .map_err(safe)?;
        }
        if let Some(provenance) = provenance
            && manager
                .configuration
                .get(owner, "session_prompt_provenance", &id)
                .await
                .map_err(safe)?
                .is_none()
        {
            manager
                .configuration
                .compare_exchange(
                    owner,
                    "session_prompt_provenance",
                    &id,
                    0,
                    Some(json!(provenance)),
                )
                .await
                .map_err(safe)?;
        }
        let has_creation_overrides = creation_overrides.functional_generate.is_some()
            || creation_overrides.delegate_generate.is_some()
            || creation_overrides.functional_decision.is_some()
            || creation_overrides.system_template.is_some()
            || creation_overrides.compact_template.is_some()
            || creation_overrides.auto_compact_template.is_some()
            || creation_overrides.rename_template.is_some()
            || creation_overrides.action_review_template.is_some()
            || creation_overrides.client_prompt.is_some();
        if has_creation_overrides
            && manager
                .configuration
                .get(owner, "session_settings", &id)
                .await
                .map_err(safe)?
                .is_none()
        {
            manager
                .configuration
                .compare_exchange(
                    owner,
                    "session_settings",
                    &id,
                    0,
                    Some(json!(creation_overrides)),
                )
                .await
                .map_err(safe)?;
        }
        manager.directory.create(record).await.map_err(safe)?
    };
    let record = manager.selected_record(record).await?;
    manager.promote_create_vault_key(owner, &command.request_id, &id);
    if !restore {
        manager
            .client_tools(&id)
            .await
            .map_err(safe)?
            .register(params.client_tools, 0)
            .await
            .map_err(safe)?;
    }
    // Deferred creation has no activation work left. Publish its final receipt
    // in one write so a restart cannot strand an accepted, unopenable Session.
    let deferred = record.pending_resolution.is_some()
        && super::super::agent_init::defer_for_record(manager, &record);
    let (status, result) = if deferred {
        let mut result = view::session(manager, &record, manager.config.legacy_model(), "idle");
        result["component"] = json!(component_digest);
        ("completed", result)
    } else {
        (
            "accepted",
            json!({"server_instance":manager.instance, "component":component_digest}),
        )
    };
    let timestamp = now();
    let operation = manager
        .directory
        .create_operation(OperationRecord {
            version: RECORD_VERSION,
            id: params.operation_id,
            session_id: id.clone(),
            owner: owner.into(),
            method: command.method.clone(),
            payload_hash: digest,
            status: status.into(),
            result: Some(result),
            revision: 0,
            created_at_ms: timestamp,
            updated_at_ms: timestamp,
        })
        .await
        .map_err(|error| creation_storage_failure(&id, "acceptance", safe(error), None))?;
    tracing::info!(
        event = "session.create.accepted",
        status,
        elapsed_ms = admission_started.elapsed().as_millis() as u64,
        identity_wait_ms,
        restore,
        "Session creation receipt published"
    );
    if deferred {
        return operation.result.ok_or_else(serialization);
    }
    match manager
        .activate_with_agent(
            record,
            restore,
            None,
            false,
            None,
            super::super::agent_init::Activation::Open,
        )
        .await
    {
        Ok(managed) => {
            let record = managed.record.lock().await;
            let mut result = view::session(manager, &record, manager.config.legacy_model(), "idle");
            result["component"] = json!(component_digest);
            view::project_initialization(&mut result, &managed);
            drop(record);
            let result = finish_creation(manager, operation, Ok(result)).await?;
            manager.refresh(&managed).await.map_err(|error| {
                creation_storage_failure(&id, "view refresh", safe(error), None)
            })?;
            Ok(result)
        }
        Err(error) => finish_creation(manager, operation, Err(error)).await,
    }
}

// The directory already contains this Session. Its ID permits selection, not a retry.
fn creation_storage_failure(
    id: &str,
    stage: &str,
    cause: WireError,
    activation: Option<&WireError>,
) -> WireError {
    let mut error = activation.cloned().unwrap_or_else(|| cause.clone());
    let prefix = activation
        .map(|e| format!("{}; ", e.message))
        .unwrap_or_default();
    error.message = format!("{prefix}Session creation {stage} failed: {}", cause.message);
    let details = error.details.get_or_insert_with(|| Box::new(json!({})));
    if let Some(fields) = details.as_object_mut() {
        fields.insert("creation_session_id".into(), json!(id));
        fields.insert("creation_stage".into(), json!(stage));
        fields.insert("creation_error_code".into(), json!(cause.code));
    }
    error
}

async fn finish_creation(
    manager: &Manager,
    mut operation: OperationRecord,
    mut outcome: Result<Value, WireError>,
) -> Result<Value, WireError> {
    let revision = operation.revision;
    operation.revision += 1;
    operation.updated_at_ms = now().max(operation.updated_at_ms);
    let id = operation.session_id.clone();
    let owner = operation.owner.clone();
    match &mut outcome {
        Ok(result) => {
            operation.status = "completed".into();
            operation.result = Some(result.clone());
        }
        Err(error) => {
            let details = error.details.get_or_insert_with(|| Box::new(json!({})));
            if let Some(fields) = details.as_object_mut() {
                fields.insert("creation_session_id".into(), json!(id));
            }
            operation.status = "failed".into();
            let component = operation
                .result
                .as_ref()
                .and_then(|value| value.get("component"));
            operation.result = Some(json!({"error":error,"component":component}));
        }
    }
    manager
        .directory
        .replace_operation(&owner, revision, operation)
        .await
        .map_err(|error| {
            creation_storage_failure(&id, "terminal receipt", safe(error), outcome.as_ref().err())
        })?;
    outcome
}
/// A title is directory metadata. Renaming a dormant session is one CAS under
/// the activation gate and never restores a runtime; an already active session
/// returns `None` so the live path can stop naming and publish its view.
pub(super) async fn rename_dormant(
    manager: &Manager,
    owner: &str,
    id: &str,
    command: &Command,
) -> Result<Option<Value>, WireError> {
    let params: Rename = parse(command)?;
    validate_text(
        &params.title,
        "Session title must not be empty",
        "Session title exceeds 4096 bytes",
        4096,
    )?;
    // Lock order matches activation: journal gate, then Slot.active.
    let _activation = manager.journal_open_gate(id).lock_owned().await;
    let slot = manager
        .registry
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(id)
        .cloned();
    if let Some(slot) = slot
        && slot.active.lock().await.is_some()
    {
        return Ok(None);
    }
    let record = manager
        .directory
        .get(owner, id)
        .await
        .map_err(safe)?
        .ok_or_else(unavailable)?;
    if record.archived {
        return Err(WireError::new("archived", "Session is archived"));
    }
    let mut next = record.clone();
    next.title = params.title;
    next.revision = params
        .expected_revision
        .checked_add(1)
        .ok_or_else(|| invalid("Revision counter is exhausted"))?;
    next.updated_at_ms = now().max(record.updated_at_ms);
    let saved = manager
        .directory
        .replace(owner, params.expected_revision, next)
        .await
        .map_err(safe)?;
    super::super::naming::suppress_record(&saved, manager.directory.as_ref())
        .await
        .map_err(safe)?;
    let mut result = view::session(manager, &saved, manager.config.legacy_model(), "idle");
    view::project_pending_resolution(manager, &saved, &mut result).await?;
    Ok(Some(result))
}

fn is_main_mode(entry: &microcrab_agent_types::catalog::ModeIdentity) -> bool {
    entry.role.allows_main()
}

type SelectedAgentAndMode<'a> = (
    Option<String>,
    Option<&'a microcrab_agent_types::catalog::AgentIdentity>,
    Option<String>,
);

fn resolve_agent_and_mode<'a>(
    catalog: &'a [microcrab_agent_types::catalog::AgentIdentity],
    component_name: Option<&str>,
    component_mode: Option<&str>,
    defaults_agent: Option<&str>,
    defaults_mode: Option<&str>,
    requested_agent: Option<String>,
    requested_mode: Option<String>,
) -> Result<SelectedAgentAndMode<'a>, WireError> {
    let agent = requested_agent
        .or_else(|| {
            defaults_agent
                .filter(|name| catalog.iter().any(|entry| entry.name == *name))
                .map(str::to_owned)
        })
        .or_else(|| component_name.map(str::to_owned))
        .or_else(|| {
            catalog
                .iter()
                .find(|entry| entry.modes.iter().any(is_main_mode))
                .map(|entry| entry.name.clone())
        });
    let selected_agent = match agent.as_ref() {
        Some(name) => Some(
            catalog
                .iter()
                .find(|entry| &entry.name == name)
                .ok_or_else(|| {
                    WireError::new("agent_unavailable", "Selected agent is unavailable")
                })?,
        ),
        None => None,
    };
    let mode_valid = |candidate: &str| {
        selected_agent.is_none_or(|a| {
            a.modes
                .iter()
                .any(|entry| entry.name == candidate && is_main_mode(entry))
        })
    };
    let defaults_match_agent = defaults_agent.is_none() || defaults_agent == agent.as_deref();
    let mode = requested_mode
        .or_else(|| {
            defaults_mode
                .filter(|m| defaults_match_agent && mode_valid(m))
                .map(str::to_owned)
        })
        .or_else(|| component_mode.filter(|m| mode_valid(m)).map(str::to_owned))
        .or_else(|| {
            selected_agent
                .and_then(|entry| entry.modes.iter().find(|mode| is_main_mode(mode)))
                .map(|mode| mode.name.clone())
        });
    if let Some(selected_agent) = selected_agent
        && !selected_agent
            .modes
            .iter()
            .any(|entry| Some(&entry.name) == mode.as_ref() && is_main_mode(entry))
    {
        return Err(WireError::new(
            "agent_unavailable",
            "Selected main agent mode is unavailable",
        ));
    }
    Ok((agent, selected_agent, mode))
}

#[cfg(test)]
#[test]
fn create_operation_lookup_preserves_activation_and_receipt_failures() {
    let mut activation = WireError::new("agent_init_failed", "Guest refused activation");
    activation.details = Some(Box::new(
        json!({"creation_session_id":"s", "reason":"guest_trap"}),
    ));
    let error = creation_storage_failure(
        "s",
        "terminal receipt",
        WireError::new("storage_unavailable", "Directory write failed"),
        Some(&activation),
    );
    assert_eq!(error.code, "agent_init_failed");
    assert!(error.message.contains("Guest refused activation"));
    assert!(error.message.contains("Directory write failed"));
    let details = error.details.unwrap();
    assert_eq!(details["reason"], "guest_trap");
    assert_eq!(details["creation_session_id"], "s");
    assert_eq!(details["creation_error_code"], "storage_unavailable");
}

#[cfg(test)]
mod mode_resolution_tests {
    use super::resolve_agent_and_mode;
    use microcrab_agent_types::{
        AgentRole,
        catalog::{AgentIdentity, ModeIdentity},
    };

    fn mode(name: &str, role: AgentRole) -> ModeIdentity {
        ModeIdentity {
            name: name.into(),
            description: String::new(),
            prompt: String::new(),
            role,
        }
    }

    fn agent(name: &str, modes: Vec<ModeIdentity>) -> AgentIdentity {
        AgentIdentity {
            name: name.into(),
            modes,
        }
    }

    #[test]
    fn ignores_cross_agent_default_mode_for_explicit_orchestrator() {
        let cat = vec![agent(
            "orchestrator",
            vec![mode("orchestrate", AgentRole::MainAgent)],
        )];
        let (ag, sel, md) = resolve_agent_and_mode(
            &cat,
            None,
            None,
            Some("coding"),
            Some("build"),
            Some("orchestrator".into()),
            None,
        )
        .unwrap();
        assert_eq!(ag.as_deref(), Some("orchestrator"));
        assert_eq!(sel.unwrap().name, "orchestrator");
        assert_eq!(md.as_deref(), Some("orchestrate"));
    }

    #[test]
    fn filters_incompatible_agentless_default_mode() {
        let cat = vec![agent(
            "orchestrator",
            vec![mode("orchestrate", AgentRole::MainAgent)],
        )];
        let (_ag, _sel, md) = resolve_agent_and_mode(
            &cat,
            None,
            None,
            None,
            Some("plan"),
            Some("orchestrator".into()),
            None,
        )
        .unwrap();
        assert_eq!(md.as_deref(), Some("orchestrate"));
    }

    #[test]
    fn preserves_matching_default_agent_and_mode() {
        let cat = vec![agent(
            "coding",
            vec![
                mode("build", AgentRole::Both),
                mode("plan", AgentRole::MainAgent),
            ],
        )];
        let (ag, _sel, md) =
            resolve_agent_and_mode(&cat, None, None, Some("coding"), Some("plan"), None, None)
                .unwrap();
        assert_eq!(ag.as_deref(), Some("coding"));
        assert_eq!(md.as_deref(), Some("plan"));
    }

    #[test]
    fn rejects_explicit_invalid_requested_mode() {
        let cat = vec![agent(
            "orchestrator",
            vec![mode("orchestrate", AgentRole::MainAgent)],
        )];
        let err = resolve_agent_and_mode(
            &cat,
            None,
            None,
            None,
            None,
            Some("orchestrator".into()),
            Some("nonexistent".into()),
        )
        .unwrap_err();
        assert_eq!(err.code, "agent_unavailable");
    }

    #[test]
    fn rejects_subagent_only_agent() {
        let cat = vec![agent("helper", vec![mode("assist", AgentRole::SubAgent)])];
        let err = resolve_agent_and_mode(&cat, None, None, None, None, Some("helper".into()), None)
            .unwrap_err();
        assert_eq!(err.code, "agent_unavailable");
    }

    #[test]
    fn ignores_default_agent_absent_from_selected_component() {
        let cat = vec![agent(
            "browser-use",
            vec![mode("browse", AgentRole::MainAgent)],
        )];
        let (ag, _sel, md) =
            resolve_agent_and_mode(&cat, None, None, Some("coding"), Some("build"), None, None)
                .unwrap();
        assert_eq!(ag.as_deref(), Some("browser-use"));
        assert_eq!(md.as_deref(), Some("browse"));
    }
}
