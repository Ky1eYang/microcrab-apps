//! Session creation, closing, archiving, deletion settlement, and dormant rename.
use super::params::{
    Create, Operation, Rename, hash, invalid, operation_id, parse, project_restart_interruption,
    reconcile, replay, serialization, validate_text,
};
use super::super::{Managed, Manager, now, safe, unavailable, view};
use microcrab_protocol::application::{Command, WireError};
use microcrab_storage::{OperationRecord, RECORD_VERSION, SessionRecord};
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
    finish_session(
        manager,
        managed,
        owner,
        id,
        expected_revision,
        false,
        false,
    )
    .await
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
        .ok_or_else(|| WireError::new("operation_not_found", "Session creation receipt unavailable"))?;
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
    let prompt_overrides = crate::config::settings::SettingsOverrides {
        system_template: params.system_template.clone(),
        compact_template: params.compact_template.clone(),
        auto_compact_template: params.auto_compact_template.clone(),
        rename_template: params.rename_template.clone(),
        action_review_template: params.action_review_template.clone(),
        client_prompt: params.client_prompt.clone(),
        ..Default::default()
    };
    let mut prompt_settings = defaults.clone();
    prompt_settings.overlay(&prompt_overrides);
    // Deterministic identity also locates an interrupted creation's frozen inputs.
    let id = if let Some(id) = params.conversation_id.clone() {
        id
    } else {
        microcrab_storage::history::content_hash(&json!([owner, params.operation_id]))
            .map_err(safe)?[..32]
            .to_owned()
    };
    let prior_record = manager.directory.get(owner, &id).await.map_err(safe)?;
    let prompt_config = if let Some(record) = &prior_record {
        record.prompt_config.clone().unwrap_or_default()
    } else if let Some(snapshot) = manager
        .configuration
        .get(owner, "session_effective", &id)
        .await
        .map_err(safe)?
        .and_then(|record| record.value)
    {
        let snapshot = crate::config::settings::SettingsOverrides::from_stored(snapshot)
            .map_err(|error| {
                WireError::new(
                    "invalid_params",
                    microcrab_protocol::diagnostic::json_reason(&error),
                )
            })?;
        super::super::prompt_defaults::resolve(&snapshot)
    } else {
        super::super::prompt_defaults::resolve(&prompt_settings)
    };
    // Validate every slot before pins, settings snapshots, records, tools or receipts.
    prompt_config.validate().map_err(safe)?;
    let model_selection = super::super::model::normalize(
        params
            .model_selection
            .clone()
            .or_else(|| defaults.model_selection.clone())
            .unwrap_or_else(|| super::super::model::default_selection(&manager.config)),
    );
    super::super::providers::resolve(manager, owner, &model_selection).await?;
    let (project_id, project_root_configured, host) = match (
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
    let project = if manager.embedded {
        None
    } else {
        project_id.as_deref()
    };
    let catalog = super::super::assembly::component_catalog_for_owner(
        manager, owner, host, project, false,
    )
        .await
        .and_then(|catalog| {
            if params.component.is_some() {
                Ok(catalog.components)
            } else {
                catalog.discovered()
            }
        });
    tracing::info!(
        event = "session.create.discovery",
        elapsed_ms = discovery_started.elapsed().as_millis() as u64,
        success = catalog.is_ok(),
        "Session creation Agent discovery finished"
    );
    let components = catalog.map_err(safe)?;
    let selected = super::super::assembly::select_component(
        &components,
        params.component.as_deref(),
        manager.embedded,
    )?;
    let catalog = selected
        .map(|component| component.agents.as_slice())
        .unwrap_or_default();
    let main_role = |agent: &&microcrab_agent_types::AgentInfo| {
        agent.modes.iter().any(|mode| {
            matches!(
                mode.role,
                microcrab_agent_types::AgentRole::MainAgent
                    | microcrab_agent_types::AgentRole::Both
            )
        })
    };
    let agent = params
        .agent
        .or_else(|| defaults.agent.clone())
        .or_else(|| selected.and_then(|component| component.name().map(str::to_owned)))
        .or_else(|| {
            catalog
                .iter()
                .find(main_role)
                .map(|agent| agent.name.clone())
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
    let mode = params
        .mode
        .or_else(|| defaults.mode.clone())
        .or_else(|| selected.and_then(|component| component.mode().map(str::to_owned)))
        .or_else(|| {
            selected_agent
                .and_then(|agent| {
                    agent.modes.iter().find(|mode| {
                        matches!(
                            mode.role,
                            microcrab_agent_types::AgentRole::MainAgent
                                | microcrab_agent_types::AgentRole::Both
                        )
                    })
                })
                .map(|mode| mode.name.clone())
        });
    if let Some(selected_agent) = selected_agent
        && !selected_agent.modes.iter().any(|entry| {
            Some(&entry.name) == mode.as_ref()
                && matches!(
                    entry.role,
                    microcrab_agent_types::AgentRole::MainAgent
                        | microcrab_agent_types::AgentRole::Both
                )
        })
    {
        return Err(WireError::new(
            "agent_unavailable",
            "Selected main agent mode is unavailable",
        ));
    }
    if prior_record.is_none() {
        prompt_config.render_system(selected_agent).map_err(safe)?;
    }
    let component_digest = selected.map(|component| component.digest.clone());
    let discovery_digest = microcrab_storage::history::content_hash(&catalog).map_err(safe)?;
    let title = params.title.unwrap_or_else(|| "New session".into());
    validate_text(
        &title,
        "Session title must not be empty",
        "Session title exceeds 4096 bytes",
        4096,
    )?;
    // Pins follow complete template validation and selected-Agent rendering.
    let project_root = if manager.embedded {
        manager
            .pins
            .pin_component(microcrab_storage::execution::SessionComponent {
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
            .pin_conversation_session(microcrab_storage::execution::ConversationSessionBinding {
                session_id: id.clone(),
                conversation: binding,
                component_digest: component_digest.clone(),
                discovery_digest,
            })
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
            .pin_session(microcrab_storage::execution::SessionBinding {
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
        if record.project_id != project_id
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
        let snapshot = manager
            .configuration
            .get(owner, "session_effective", &id)
            .await
            .map_err(safe)?;
        if snapshot.is_none() {
            let mut frozen = defaults.clone();
            frozen.system_template = Some(prompt_config.system_template.clone());
            frozen.compact_template = Some(prompt_config.compact_template.clone());
            frozen.auto_compact_template = Some(prompt_config.auto_compact_template.clone());
            frozen.rename_template = Some(prompt_config.rename_template.clone());
            frozen.action_review_template = Some(prompt_config.action_review_template.clone());
            frozen.client_prompt = Some(prompt_config.client_prompt.clone());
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
        let has_prompt_overrides = prompt_overrides.system_template.is_some()
            || prompt_overrides.compact_template.is_some()
            || prompt_overrides.auto_compact_template.is_some()
            || prompt_overrides.rename_template.is_some()
            || prompt_overrides.action_review_template.is_some()
            || prompt_overrides.client_prompt.is_some();
        if has_prompt_overrides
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
                    Some(json!(prompt_overrides)),
                )
                .await
                .map_err(safe)?;
        }
        manager
            .directory
            .create(SessionRecord {
                version: RECORD_VERSION,
                id: id.clone(),
                owner: owner.into(),
                project_id: project_id.clone(),
                project_root,
                title,
                agent,
                mode,
                model_selection: Some(model_selection),
                auto_compaction: Some(
                    defaults
                        .auto_compaction
                        .clone()
                        .unwrap_or_else(|| manager.config.auto_compaction.clone()),
                ),
                prompt_config: Some(prompt_config.clone()),
                permissions: defaults.permissions.clone().unwrap_or_default(),
                initialization: defaults
                    .initialization
                    .unwrap_or(microcrab_permission::Action::Allow),
                review: defaults.review.unwrap_or(true),
                review_model: defaults.review_model.clone().flatten(),
                revision: 0,
                archived: false,
                created_at_ms: timestamp,
                updated_at_ms: timestamp,
            })
            .await
            .map_err(safe)?
    };
    let record = manager.selected_record(record).await?;
    if !restore {
        manager
            .client_tools(&id)
            .await
            .map_err(safe)?
            .register(params.client_tools, 0)
            .await
            .map_err(safe)?;
    }
    let timestamp = now();
    let mut operation = manager
        .directory
        .create_operation(OperationRecord {
            version: RECORD_VERSION,
            id: params.operation_id,
            session_id: id.clone(),
            owner: owner.into(),
            method: command.method.clone(),
            payload_hash: digest,
            status: "accepted".into(),
            result: Some(json!({"server_instance":manager.instance})),
            revision: 0,
            created_at_ms: timestamp,
            updated_at_ms: timestamp,
        })
        .await
        .map_err(safe)?;
    tracing::info!(
        event = "session.create.accepted",
        elapsed_ms = admission_started.elapsed().as_millis() as u64,
        identity_wait_ms,
        restore,
        "Session creation receipt published"
    );
    match manager.active(record, restore).await {
        Ok(managed) => {
            let record = managed.record.lock().await;
            let mut result =
                view::session(manager, &record, &manager.config.provider.model, "idle");
            result["component"] = json!(component_digest);
            result["agent_initialization_deferred"] = json!(super::super::agent_init::deferred(&managed));
            result["agent_init_pending"] = json!(
                super::super::agent_init::deferred(&managed)
                    || super::super::agent_init::pending(&managed.session)
            );
            drop(record);
            operation.status = "completed".into();
            operation.revision += 1;
            operation.updated_at_ms = now().max(operation.updated_at_ms);
            operation.result = Some(result.clone());
            manager
                .directory
                .replace_operation(owner, 0, operation)
                .await
                .map_err(safe)?;
            manager.refresh(&managed).await.map_err(safe)?;
            Ok(result)
        }
        Err(error) => {
            operation.status = "failed".into();
            operation.revision += 1;
            operation.updated_at_ms = now().max(operation.updated_at_ms);
            operation.result = Some(json!({"error":error}));
            let _ = manager
                .directory
                .replace_operation(owner, 0, operation)
                .await;
            Err(error)
        }
    }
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
    Ok(Some(view::session(
        manager,
        &saved,
        &manager.config.provider.model,
        "idle",
    )))
}
