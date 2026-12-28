//! Fork a conversation into a new creator identity and root.
//! Latest-head fork locks the idle materialized source through capture;
//! historical Turn-end fork resolves a certified immutable checkpoint read-only
//! without requiring the source to be idle or open. Durable receipts precede effects.
use super::{Manager, commands, display::fork::DisplayForkSource, now, safe, unavailable, view};
use crate::storage::domain::{OperationRecord, RECORD_VERSION, SessionRecord};
use microcrab_generate_transport::ContentItem;
use microcrab_protocol::application::{Command, WireError};
use microcrab_session::Journal;
use microcrab_storage::ModelSelection;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::atomic::Ordering;

pub(super) struct Source {
    pub(super) session: microcrab_session::Session,
    pub(super) route: ModelSelection,
    pub(super) selected_mode: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fork {
    operation_id: String,
    #[serde(default)]
    conversation_id: Option<String>,
    #[serde(default)]
    expected_revision: Option<u64>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    target_message_id: Option<String>,
    #[serde(default)]
    expected_checkpoint_id: Option<String>,
}

fn busy() -> WireError {
    WireError::new(
        "busy",
        "Fork requires an open idle session with settled invocations",
    )
}

/// Derive the next unused `"<base> (2)"`, `"<base> (3)"`, ... title suffix
/// across the owner's existing sessions, stripping any trailing `" (k)"` (`k >= 2`).
pub(super) fn next_fork_title(source_title: &str, existing: &[SessionRecord]) -> String {
    let base = strip_fork_suffix(source_title);
    let mut used = HashSet::new();
    for record in existing {
        if let Some(n) = parse_matching_fork_suffix(&record.title, base) {
            used.insert(n);
        }
    }
    let mut n = 2u64;
    while used.contains(&n) {
        n += 1;
    }
    format_fork_title(base, n)
}

fn strip_fork_suffix(title: &str) -> &str {
    if let Some(prefix_and_num) = title.strip_suffix(')')
        && let Some((prefix, num)) = prefix_and_num.rsplit_once(" (")
        && !prefix.is_empty()
        && !num.is_empty()
        && num.bytes().all(|b| b.is_ascii_digit())
        && num.parse::<u64>().is_ok_and(|k| k >= 2)
    {
        return prefix;
    }
    title
}

fn parse_matching_fork_suffix(candidate: &str, base: &str) -> Option<u64> {
    let num = candidate
        .strip_prefix(base)?
        .strip_prefix(" (")?
        .strip_suffix(')')?;
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let parsed = num.parse::<u64>().ok()?;
    (parsed >= 2).then_some(parsed)
}

fn format_fork_title(base: &str, n: u64) -> String {
    let suffix = format!(" ({n})");
    let max_base = 4096usize.saturating_sub(suffix.len());
    let mut end = base.len().min(max_base);
    while end > 0 && !base.is_char_boundary(end) {
        end -= 1;
    }
    let trimmed = &base[..end];
    format!("{trimmed}{suffix}")
}

async fn replay(
    manager: &Manager,
    owner: &str,
    operation_id: &str,
    digest: &str,
) -> Result<Option<Value>, WireError> {
    let Some(operation) = manager
        .directory
        .get_operation(owner, operation_id)
        .await
        .map_err(safe)?
    else {
        return Ok(None);
    };
    if operation.method != commands::SESSION_FORK || operation.payload_hash != digest {
        return Err(WireError::new(
            "operation_conflict",
            "Operation ID was used for another request",
        ));
    }
    let operation = commands::reconcile(manager, operation).await?;
    if operation.status == "failed" {
        let error = operation
            .result
            .and_then(|mut result| result.get_mut("error").map(Value::take))
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or_else(|| {
                WireError::new("operation_failed", "Fork failure receipt unavailable")
            });
        return Err(error);
    }
    if operation.status != "completed" {
        return Err(WireError::new(
            "operation_interrupted",
            "Session fork requires reconciliation",
        ));
    }
    operation
        .result
        .map(Some)
        .ok_or_else(|| WireError::new("operation_failed", "Fork receipt unavailable"))
}

async fn resolve_destination_binding(
    manager: &Manager,
    owner: &str,
    source_record: &SessionRecord,
    params: &Fork,
) -> Result<
    (
        Option<crate::storage::domain::execution::ConversationBinding>,
        String,
    ),
    WireError,
> {
    let destination_binding = if source_record.project_id.is_none() {
        let id = params.conversation_id.as_deref().ok_or_else(|| {
            WireError::new(
                "binding_required",
                "Fork requires a separately attached destination Conversation workspace",
            )
        })?;
        uuid::Uuid::parse_str(id).map_err(|_| unavailable())?;
        manager.conversation_host(owner, id).await?;
        Some(
            manager
                .pins
                .conversation(id)
                .await
                .map_err(safe)?
                .filter(|pin| pin.owner == owner)
                .ok_or_else(unavailable)?,
        )
    } else {
        if params.conversation_id.is_some() {
            return Err(WireError::new(
                "invalid_request",
                "Project fork cannot change execution scope",
            ));
        }
        None
    };
    let id = match destination_binding.as_ref() {
        Some(binding) => binding.conversation_id.clone(),
        None => microcrab_storage::history::content_hash(&json!([owner, params.operation_id]))
            .map_err(safe)?[..32]
            .to_owned(),
    };
    if manager
        .directory
        .get(owner, &id)
        .await
        .map_err(safe)?
        .is_some()
    {
        return Err(WireError::new(
            "operation_conflict",
            "Fork destination requires reconciliation",
        ));
    }
    Ok((destination_binding, id))
}

async fn copy_session_pins(
    manager: &Manager,
    source_id: &str,
    target_id: &str,
    destination_binding: Option<crate::storage::domain::execution::ConversationBinding>,
) -> Result<Option<String>, WireError> {
    if manager.embedded {
        let mut pin = manager
            .pins
            .component(source_id)
            .await
            .map_err(safe)?
            .ok_or_else(unavailable)?;
        let component = pin.component_digest.clone();
        pin.session_id = target_id.to_owned();
        manager.pins.pin_component(pin).await.map_err(safe)?;
        Ok(component)
    } else if let Some(binding) = destination_binding {
        let source_pin = manager
            .pins
            .conversation_session(source_id)
            .await
            .map_err(safe)?
            .ok_or_else(unavailable)?;
        let component = source_pin.component_digest.clone();
        manager
            .pins
            .pin_conversation_session(
                crate::storage::domain::execution::ConversationSessionBinding {
                    session_id: target_id.to_owned(),
                    conversation: binding,
                    component_digest: source_pin.component_digest,
                    discovery_digest: source_pin.discovery_digest,
                },
            )
            .await
            .map_err(safe)?;
        Ok(component)
    } else {
        let mut pin = manager
            .pins
            .session(source_id)
            .await
            .map_err(safe)?
            .ok_or_else(unavailable)?;
        let component = pin.component_digest.clone();
        pin.session_id = target_id.to_owned();
        manager.pins.pin_session(pin).await.map_err(safe)?;
        Ok(component)
    }
}

async fn copy_session_configuration(
    manager: &Manager,
    owner: &str,
    source_id: &str,
    target_id: &str,
    explicit_provenance: Option<Value>,
) -> Result<(), WireError> {
    for kind in ["session_effective", "session_settings"] {
        if manager
            .configuration
            .get(owner, kind, target_id)
            .await
            .map_err(safe)?
            .is_none()
            && let Some(settings) = manager
                .configuration
                .get(owner, kind, source_id)
                .await
                .map_err(safe)?
                .and_then(|entry| entry.value)
        {
            manager
                .configuration
                .compare_exchange(owner, kind, target_id, 0, Some(settings))
                .await
                .map_err(safe)?;
        }
    }
    if manager
        .configuration
        .get(owner, "session_prompt_provenance", target_id)
        .await
        .map_err(safe)?
        .is_none()
    {
        let provenance = match explicit_provenance {
            Some(value) => Some(value),
            None => manager
                .configuration
                .get(owner, "session_prompt_provenance", source_id)
                .await
                .map_err(safe)?
                .and_then(|entry| entry.value),
        };
        if let Some(value) = provenance {
            manager
                .configuration
                .compare_exchange(
                    owner,
                    "session_prompt_provenance",
                    target_id,
                    0,
                    Some(value),
                )
                .await
                .map_err(safe)?;
        }
    }
    Ok(())
}

async fn source_component_digest(
    manager: &Manager,
    source_id: &str,
) -> Result<Option<String>, WireError> {
    if manager.embedded {
        Ok(manager
            .pins
            .component(source_id)
            .await
            .map_err(safe)?
            .and_then(|pin| pin.component_digest))
    } else if let Some(pin) = manager
        .pins
        .conversation_session(source_id)
        .await
        .map_err(safe)?
    {
        Ok(pin.component_digest)
    } else {
        Ok(manager
            .pins
            .session(source_id)
            .await
            .map_err(safe)?
            .and_then(|pin| pin.component_digest))
    }
}

async fn finalize_operation(
    manager: &Manager,
    owner: &str,
    mut operation: OperationRecord,
    timestamp: u64,
    result: Result<Value, WireError>,
) -> Result<Value, WireError> {
    operation.revision = 1;
    operation.updated_at_ms = now().max(timestamp);
    match result {
        Ok(value) => {
            operation.status = "completed".into();
            operation.result = Some(value.clone());
            manager
                .directory
                .replace_operation(owner, 0, operation)
                .await
                .map_err(safe)?;
            Ok(value)
        }
        Err(error) => {
            operation.status = "failed".into();
            operation.result = Some(json!({"error":error}));
            manager
                .directory
                .replace_operation(owner, 0, operation)
                .await
                .map_err(safe)?;
            Err(error)
        }
    }
}

async fn execute_historical_turn_fork(
    manager: &Manager,
    owner: &str,
    source_id: &str,
    params: Fork,
    digest: String,
    target_message_id: String,
) -> Result<Value, WireError> {
    if target_message_id.is_empty() || target_message_id.len() > 256 {
        return Err(WireError::new(
            "invalid_request",
            "Invalid target_message_id",
        ));
    }
    if let Some(expected_cp) = params.expected_checkpoint_id.as_deref() {
        microcrab_storage::history::valid_hash(expected_cp)
            .map_err(|_| WireError::new("invalid_request", "Invalid expected_checkpoint_id"))?;
    }
    let _identity = manager.identity_gate.lock().await;
    if let Some(value) = replay(manager, owner, &params.operation_id, &digest).await? {
        return Ok(value);
    }
    let source_record = manager.record(owner, source_id).await?;
    if source_record.archived {
        return Err(busy());
    }
    if params
        .expected_revision
        .is_some_and(|revision| revision != source_record.revision)
    {
        return Err(WireError::new(
            "revision_conflict",
            "Session revision changed",
        ));
    }
    // Verify immutable execution pins exist, without requiring the live source
    // route to be idle or open. Historical forks read immutable checkpoints only.
    manager.session_host(&source_record).await.map_err(safe)?;
    let target_msg = target_message_id.clone();
    let owned_source_id = source_id.to_owned();
    let point = microcrab_storage::inspect_turn_end_fork_point(
        manager.storage.runtime_port(),
        owner,
        source_id,
        params.expected_checkpoint_id.as_deref(),
        move |recover| {
            recover
                .context
                .items
                .iter()
                .enumerate()
                .rev()
                .find(|(_, item)| !matches!(item, ContentItem::State(_)))
                .is_some_and(|(idx, item)| {
                    !matches!(item, ContentItem::User { .. })
                        && super::images::message_id(
                            &owned_source_id,
                            recover.context.epoch,
                            idx,
                            item,
                        ) == target_msg
                })
        },
    )
    .await
    .map_err(|err| {
        let msg = err.diagnostic_reason();
        if msg.contains("journal cursor conflict") {
            WireError::new(
                "history_conflict",
                "History changed; refresh before forking this turn",
            )
        } else if msg.contains("historical fork target is unavailable") {
            WireError::new(
                "invalid_history_target",
                "The selected turn does not have a certified finished checkpoint",
            )
        } else {
            safe(err)
        }
    })?;
    let source_archive =
        super::display::source_with_storage(&manager.storage, owner, source_id, source_id);
    let source_high_water = source_archive.revision().await.map_err(safe)?;
    let _project = manager
        .reserve_project_catalog_operation(&source_record)
        .await?;
    let (destination_binding, id) =
        resolve_destination_binding(manager, owner, &source_record, &params).await?;
    let component = source_component_digest(manager, source_id).await?;
    let has_component = component.is_some();
    let selected_mode = point.checkpoint.recover.state.selected_mode.clone();
    let route = point
        .checkpoint
        .model_selection
        .clone()
        .or_else(|| source_record.model_selection.clone());
    let route_witness = point.checkpoint.route_witness.clone();
    let request_head = point.checkpoint.request_head.clone();
    let target_cp = point.cursor.checkpoint_id.clone();

    super::external_speakers::admission::check_retired(&point.checkpoint.recover.context.tools)?;
    let catalog = manager
        .client_tools(source_id)
        .await
        .map_err(safe)?
        .fork_catalog(&point.checkpoint.recover.context.tools)
        .await
        .map_err(safe)?;
    let sanitized = microcrab_session::prepare_historical_fork_recover(
        source_id,
        point.checkpoint.recover,
        selected_mode.as_deref(),
        &id,
        has_component,
    )
    .map_err(safe)?;

    let _writer = manager.journal_open_gate(&id).lock_owned().await;
    let title = match params.title {
        Some(title) => title,
        None => {
            let existing = manager.directory.list(owner).await.map_err(safe)?;
            next_fork_title(&source_record.title, &existing)
        }
    };
    let timestamp = now();
    let mut destination = source_record.clone();
    destination.id = id.clone();
    if let Some(binding) = destination_binding.as_ref() {
        destination.project_root = binding.workspace_root.clone();
    }
    destination.title = title;
    destination.mode = sanitized.state.selected_mode.clone();
    destination.revision = 0;
    destination.archived = false;
    destination.created_at_ms = timestamp;
    destination.updated_at_ms = timestamp;
    let destination = manager.directory.create(destination).await.map_err(safe)?;
    let operation = manager
        .directory
        .create_operation(OperationRecord {
            version: RECORD_VERSION,
            id: params.operation_id,
            session_id: id.clone(),
            owner: owner.into(),
            method: commands::SESSION_FORK.into(),
            payload_hash: digest,
            status: "accepted".into(),
            result: Some(json!({"server_instance":manager.instance})),
            revision: 0,
            created_at_ms: timestamp,
            updated_at_ms: timestamp,
        })
        .await
        .map_err(safe)?;
    let result = async {
        let pinned_component =
            copy_session_pins(manager, source_id, &id, destination_binding).await?;
        manager
            .client_tools(&id)
            .await
            .map_err(safe)?
            .register(catalog, sanitized.context.epoch)
            .await
            .map_err(safe)?;
        let display_error = super::display::fork::record_fork(
            manager,
            owner,
            DisplayForkSource {
                source_id,
                high_water: source_high_water,
                history_head: Some(&target_cp),
                request_head: request_head.as_deref(),
                target_checkpoint_id: Some(&target_cp),
            },
            &id,
            &sanitized.context,
        )
        .await
        .err();
        manager
            .personal_library
            .copy_session_mounts(owner, source_id, &id)
            .await
            .map_err(super::library::library_wire_error)?;
        copy_session_configuration(manager, owner, source_id, &id, None).await?;
        let directory = manager.config.data_dir.join("sessions").join(&id);
        let (journal, _) =
            super::assembly::open_session_journal(manager, &destination, &directory, false)
                .await
                .map_err(safe)?;
        if let Some(route) = route {
            journal.prepare_model_route(route, route_witness).await;
        }
        let saved = journal.commit(sanitized.clone()).await;
        let closed = journal.close().await;
        saved.map_err(safe)?;
        closed.map_err(safe)?;

        let mut value = view::session(
            manager,
            &destination,
            &manager.config.provider.model,
            "idle",
        );
        value["mode"] = json!(sanitized.state.selected_mode);
        value["component"] = json!(pinned_component);
        view::communication_identity(
            &mut value,
            sanitized.state.communication.as_ref().map(|c| &c.identity),
        );
        if has_component {
            view::project_deferred(&mut value);
        }
        if let Some(error) = display_error {
            value["display"] = json!({"coverage":"unavailable","error":error});
        }
        Ok::<Value, WireError>(value)
    }
    .await;
    finalize_operation(manager, owner, operation, timestamp, result).await
}

pub(super) async fn execute(
    manager: &Manager,
    owner: &str,
    command: &Command,
) -> Result<Value, WireError> {
    let params: Fork = commands::parse(command)?;
    uuid::Uuid::parse_str(&params.operation_id)
        .map_err(|_| WireError::new("invalid_request", "Invalid operation ID"))?;
    if params
        .title
        .as_ref()
        .is_some_and(|title| title.trim().is_empty() || title.len() > 4096)
    {
        return Err(WireError::new("invalid_request", "Invalid fork title"));
    }
    let digest = commands::hash(command)?;
    // Consult the destination receipt before resolving/revision-checking source:
    // successful retries survive source advancement, close and server restart.
    if let Some(value) = replay(manager, owner, &params.operation_id, &digest).await? {
        return Ok(value);
    }
    if let Some(target_message_id) = params.target_message_id.clone() {
        let source_id = command.session_id.as_deref().ok_or_else(unavailable)?;
        return execute_historical_turn_fork(
            manager,
            owner,
            source_id,
            params,
            digest,
            target_message_id,
        )
        .await;
    }
    // Match create/delete lock order: project identity precedes source runtime.
    let _identity = manager.identity_gate.lock().await;
    let source_id = command.session_id.as_deref().ok_or_else(unavailable)?;
    let record = manager.record(owner, source_id).await?;
    let slot = manager
        .registry
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(source_id)
        .cloned()
        .ok_or_else(busy)?;
    let active = slot.active.lock().await;
    let source = active.as_ref().ok_or_else(busy)?;
    let _source_command = source.commands.lock().await;
    if let Some(value) = replay(manager, owner, &params.operation_id, &digest).await? {
        return Ok(value);
    }
    if record.archived
        || !source.session.agent_initialization_complete()
        || source.flags.closing.load(Ordering::Acquire)
        || source.flags.faulted.load(Ordering::Acquire)
        || source.flags.suspended.load(Ordering::Acquire)
        || source.hub.operation().is_some()
        || source.session.has_continuation()
        || source
            .session
            .executions()
            .snapshot()
            .iter()
            .any(|task| task.status.is_pending())
    {
        return Err(busy());
    }
    let source_record = source.record.lock().await.clone();
    if source_record.archived {
        return Err(busy());
    }
    if params
        .expected_revision
        .is_some_and(|revision| revision != source_record.revision)
    {
        return Err(WireError::new(
            "revision_conflict",
            "Session revision changed",
        ));
    }
    // Verify existing immutable execution pins and live route; never select current defaults.
    manager.session_host(&source_record).await.map_err(safe)?;
    if !manager.embedded {
        fn settled<C>(route: &super::bindings::Route<C>) -> bool {
            route.remote.unresolved_operations().is_empty()
        }
        let settled = if let Some(project) = source_record.project_id.as_deref() {
            manager
                .routes
                .lock()
                .await
                .get(project)
                .is_some_and(settled)
        } else {
            manager
                .conversation_routes
                .lock()
                .await
                .get(&source_record.id)
                .is_some_and(settled)
        };
        if !settled {
            return Err(busy());
        }
    }
    // Directory mode is mutable even when the selected conversation has not
    // changed. Read the exact Journal selection while the source command is fenced.
    let selected_mode = source
        .journal
        .head_recover()
        .await
        .map_err(safe)?
        .ok_or_else(|| {
            WireError::new(
                "history_unavailable",
                "Fork requires selected Session history",
            )
        })?
        .state
        .selected_mode;
    if selected_mode.is_none() && source.session.state().selected_mode.is_some() {
        return Err(WireError::new(
            "history_unavailable",
            "Selected history does not record a mode for this Agent",
        ));
    }
    let _project = manager
        .reserve_project_catalog_operation(&source_record)
        .await?;
    let (destination_binding, id) =
        resolve_destination_binding(manager, owner, &source_record, &params).await?;
    // No destination runtime exists until its own executor admits Resolve.
    // Hold the writer gate from before directory visibility through the receipt.
    let pending = if source.component.is_some() {
        Some(
            source
                .session
                .prepare_fork(selected_mode.as_deref())
                .await
                .map_err(safe)?
                .into_pending_agent_fork(&id)
                .map_err(safe)?,
        )
    } else {
        None
    };
    let _writer = if pending.is_some() {
        Some(manager.journal_open_gate(&id).lock_owned().await)
    } else {
        None
    };
    let snapshot = pending
        .is_none()
        .then(|| source.session.context_snapshot())
        .transpose()
        .map_err(safe)?;
    let context = pending
        .as_ref()
        .map(|point| &point.context)
        .or(snapshot.as_ref())
        .ok_or_else(busy)?;
    super::external_speakers::admission::check_retired(&context.tools)?;
    let catalog = source
        .client_tools
        .fork_catalog(&context.tools)
        .await
        .map_err(safe)?;
    let anchor = source
        .journal
        .history_anchor()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let high_water = source.hub.display_high_water();
    let title = match params.title {
        Some(title) => title,
        None => {
            let existing = manager.directory.list(owner).await.map_err(safe)?;
            next_fork_title(&source_record.title, &existing)
        }
    };
    let timestamp = now();
    let mut destination = source_record.clone();
    destination.id = id.clone();
    if let Some(binding) = destination_binding.as_ref() {
        destination.project_root = binding.workspace_root.clone();
    }
    destination.title = title;
    destination.revision = 0;
    destination.archived = false;
    destination.created_at_ms = timestamp;
    destination.updated_at_ms = timestamp;
    let destination = manager.directory.create(destination).await.map_err(safe)?;
    let operation = manager
        .directory
        .create_operation(OperationRecord {
            version: RECORD_VERSION,
            id: params.operation_id,
            session_id: id.clone(),
            owner: owner.into(),
            method: commands::SESSION_FORK.into(),
            payload_hash: digest,
            status: "accepted".into(),
            result: Some(json!({"server_instance":manager.instance})),
            revision: 0,
            created_at_ms: timestamp,
            updated_at_ms: timestamp,
        })
        .await
        .map_err(safe)?;
    let result = async {
        let context = pending
            .as_ref()
            .map(|point| &point.context)
            .or(snapshot.as_ref())
            .ok_or_else(busy)?;
        copy_session_pins(manager, source_id, &id, destination_binding).await?;
        // Fresh bridge contains only selected provider definitions and metadata.
        // Calls, leases, socket ownership and pending interactions are never copied.
        manager
            .client_tools(&id)
            .await
            .map_err(safe)?
            .register(catalog, context.epoch)
            .await
            .map_err(safe)?;
        let display_error = super::display::fork::record_fork(
            manager,
            owner,
            DisplayForkSource {
                source_id,
                high_water: Some(high_water),
                history_head: anchor.history_head.as_deref(),
                request_head: anchor.request_head.as_deref(),
                target_checkpoint_id: None,
            },
            &id,
            context,
        )
        .await
        .err();
        manager
            .personal_library
            .copy_session_mounts(owner, source_id, &id)
            .await
            .map_err(super::library::library_wire_error)?;
        copy_session_configuration(
            manager,
            owner,
            source_id,
            &id,
            Some(json!(source.session.prompt_provenance())),
        )
        .await?;
        if let Some(point) = pending {
            let mut value = view::session(
                manager,
                &destination,
                &manager.config.provider.model,
                "idle",
            );
            value["mode"] = json!(point.state.selected_mode);
            value["component"] = json!(source.component);
            view::communication_identity(
                &mut value,
                point.state.communication.as_ref().map(|c| &c.identity),
            );
            view::project_deferred(&mut value);
            if let Some(error) = display_error {
                value["display"] = json!({"coverage":"unavailable","error":error});
            }
            let directory = manager.config.data_dir.join("sessions").join(&id);
            let (journal, _) =
                super::assembly::open_session_journal(manager, &destination, &directory, false)
                    .await
                    .map_err(safe)?;
            journal
                .prepare_model_route(source.routing.selection(), Some(source.routing.witness()))
                .await;
            let saved = journal.commit(point).await;
            let closed = journal.close().await;
            saved.map_err(safe)?;
            closed.map_err(safe)?;
            return Ok(value);
        }
        let managed = manager
            .activate(
                destination,
                false,
                Some(Source {
                    session: source.session.clone(),
                    route: source.routing.selection(),
                    selected_mode,
                }),
                false,
            )
            .await?;
        let record = managed.record.lock().await.clone();
        let mut value = view::session(manager, &record, &manager.config.provider.model, "idle");
        view::project_live_session(&mut value, &managed.session).map_err(safe)?;
        view::project_initialization(&mut value, &managed);
        value["component"] = json!(managed.component);
        if let Some(error) = display_error {
            managed.hub.display_failed(error.message.clone());
            value["display"] = json!({"coverage":"unavailable","error":error});
        }
        manager.refresh(&managed).await.map_err(safe)?;
        Ok::<Value, WireError>(value)
    }
    .await;
    finalize_operation(manager, owner, operation, timestamp, result).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: &str, title: &str) -> SessionRecord {
        SessionRecord {
            version: RECORD_VERSION,
            id: id.into(),
            owner: "owner".into(),
            title: title.into(),
            project_id: Some("p".into()),
            project_root: "/tmp".into(),
            agent: None,
            mode: None,
            model_selection: None,
            auto_compaction: None,
            prompt_config: None,
            pending_resolution: None,
            permissions: vec![],
            review: false,
            revision: 0,
            archived: false,
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }

    #[test]
    fn next_fork_title_numbers_sequentially_and_reuses_gaps() {
        assert_eq!(next_fork_title("Chat", &[]), "Chat (2)");
        assert_eq!(
            next_fork_title("Chat", &[session("1", "Chat"), session("2", "Chat (2)")]),
            "Chat (3)"
        );
        assert_eq!(
            next_fork_title(
                "Chat (2)",
                &[session("1", "Chat"), session("2", "Chat (2)")]
            ),
            "Chat (3)"
        );
        assert_eq!(
            next_fork_title("Chat", &[session("1", "Chat"), session("3", "Chat (3)")]),
            "Chat (2)"
        );
        assert_eq!(next_fork_title("Chat (1)", &[]), "Chat (1) (2)");
    }

    #[test]
    fn next_fork_title_respects_utf8_cap() {
        let long = "中".repeat(2000);
        let titled = next_fork_title(&long, &[]);
        assert!(titled.len() <= 4096);
        assert!(titled.ends_with(" (2)"));
    }
}
