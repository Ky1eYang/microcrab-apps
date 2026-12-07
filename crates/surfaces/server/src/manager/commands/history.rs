//! Validate exact browser input rollback before staging one Journal selection.
//! Unsupported input representations and stale selections never mutate history.
use super::*;
use microcrab_session::context::ContentItem;
use microcrab_storage::history::{TravelCommit, TravelPlan};

fn identity(command: &Command, params: &Direction) -> Result<uuid::Uuid, WireError> {
    params
        .operation_id
        .or_else(|| uuid::Uuid::parse_str(&command.request_id).ok())
        .ok_or_else(|| invalid("history.travel requires a UUID operation_id"))
}

pub(super) async fn existing(
    manager: &Manager,
    owner: &str,
    command: &Command,
    params: &Direction,
) -> Result<Option<OperationRecord>, WireError> {
    let id = identity(command, params)?.to_string();
    let Some(operation) = manager
        .directory
        .get_operation(owner, &id)
        .await
        .map_err(safe)?
    else {
        return Ok(None);
    };
    replay(operation.clone(), command, &hash(command)?)?;
    Ok(Some(operation))
}

pub(super) async fn response(
    manager: &Manager,
    operation: OperationRecord,
) -> Result<Value, WireError> {
    serde_json::to_value(observe(manager, operation).await?).map_err(|_| serialization())
}

async fn publish_outcome(
    manager: &Manager,
    mut operation: OperationRecord,
    status: &str,
    error: Option<&WireError>,
) -> Result<OperationRecord, WireError> {
    let revision = operation.revision;
    operation.revision += 1;
    operation.updated_at_ms = now().max(operation.updated_at_ms);
    operation.status = status.to_owned();
    if let Some(error) = error {
        let result = operation.result.get_or_insert_with(|| json!({}));
        result["error"] = json!(error);
    } else if let Some(result) = operation.result.as_mut().and_then(Value::as_object_mut) {
        result.remove("error");
    }
    manager
        .directory
        .replace_operation(&operation.owner.clone(), revision, operation)
        .await
        .map_err(safe)
}

fn proof_matches(operation: &OperationRecord, witness: &TravelCommit) -> bool {
    operation
        .result
        .as_ref()
        .and_then(|value| value.get("travel"))
        .and_then(|value| serde_json::from_value::<TravelCommit>(value.clone()).ok())
        .as_ref()
        == Some(witness)
}

pub(super) async fn observe(
    manager: &Manager,
    operation: OperationRecord,
) -> Result<OperationRecord, WireError> {
    if !matches!(operation.status.as_str(), "accepted" | "recovery_pending") {
        return Ok(operation);
    }
    let witness = manager
        .inspect_last_travel(&operation.session_id)
        .await
        .map_err(safe)?;
    if let Some(witness) = witness.as_ref()
        && witness.operation_id.to_string() == operation.id
    {
        if !proof_matches(&operation, witness) {
            return Err(WireError::new(
                "history_witness_mismatch",
                "History commit evidence differs from the operation",
            ));
        }
        let slot = manager
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&operation.session_id)
            .cloned();
        if let Some(slot) = slot
            && let Ok(active) = slot.active.try_lock()
            && let Some(managed) = active.as_ref()
            && let Ok(_command) = managed.commands.try_lock()
            && !managed.session.is_faulted()
            && !managed.flags.closing.load(Ordering::Acquire)
            && !managed.flags.faulted.load(Ordering::Acquire)
        {
            let latest = manager
                .directory
                .get_operation(&operation.owner, &operation.id)
                .await
                .map_err(safe)?
                .ok_or_else(unavailable)?;
            if matches!(latest.status.as_str(), "accepted" | "recovery_pending") {
                return publish_outcome(manager, latest, "applied", None).await;
            }
            return Ok(latest);
        }
        // Durable selection is known, and the active runtime may still be applying it.
        let mut operation = operation;
        operation.status = "recovery_pending".into();
        return Ok(operation);
    }
    let original_instance = operation
        .result
        .as_ref()
        .and_then(|result| result["server_instance"].as_str());
    if original_instance == Some(&manager.instance) {
        return Ok(operation);
    }
    publish_outcome(
        manager,
        operation,
        "interrupted",
        Some(&WireError::new(
            "process_restarted",
            "History travel did not reach durable commit",
        )),
    )
    .await
}

pub(super) async fn travel(
    manager: &Manager,
    managed: &Managed,
    command: &Command,
    params: Direction,
) -> Result<Value, WireError> {
    let record = managed.record.lock().await.clone();
    let receipt_only = params.operation_id.is_some();
    if let Some(operation) = existing(manager, &record.owner, command, &params).await? {
        return response(manager, operation).await;
    }
    idle(managed)?;
    let _project = manager.reserve_project_catalog_operation(&record).await?;
    // A subsequent selection can replace the backend's witness only after the
    // previous operation has a complete directory receipt.
    if let Some(previous) = managed.journal.last_travel().await.map_err(safe)?
        && let Some(operation) = manager
            .directory
            .get_operation(&record.owner, &previous.operation_id.to_string())
            .await
            .map_err(safe)?
        && matches!(operation.status.as_str(), "accepted" | "recovery_pending")
    {
        if !proof_matches(&operation, &previous) || managed.session.is_faulted() {
            return Err(WireError::new(
                "history_recovery_pending",
                "Reopen the selected Session before changing history again",
            ));
        }
        publish_outcome(manager, operation, "applied", None).await?;
    }

    let id = identity(command, &params)?;
    let digest = hash(command)?;
    let display_direction = params.direction.clone();
    let (plan, restored_input) = prepare(managed, params).await?;
    let prepared = async {
        super::super::external_speakers::admission::check_retired(&plan.recover.context.tools)?;
        let tools = managed
            .client_tools
            .registrations_for(&plan.recover.context.tools)
            .await
            .map_err(safe)?;
        let witness = managed.journal.bind_travel(id).await.map_err(safe)?;
        let intent = super::super::display::begin_selection(managed, &display_direction).await?;
        let mut result = json!({"server_instance":manager.instance,"travel":witness});
        if let Some(input) = restored_input {
            result["restored_input"] = input;
        }
        let timestamp = now();
        let operation = match manager
            .directory
            .create_operation(OperationRecord {
                version: RECORD_VERSION,
                id: id.to_string(),
                session_id: record.id.clone(),
                owner: record.owner.clone(),
                method: HISTORY_TRAVEL.into(),
                payload_hash: digest,
                status: "accepted".into(),
                result: Some(result),
                revision: 0,
                created_at_ms: timestamp,
                updated_at_ms: timestamp,
            })
            .await
        {
            Ok(operation) => operation,
            Err(error) => {
                super::super::display::finish_selection(manager, managed, intent, false).await;
                return Err(safe(error));
            }
        };
        Ok((tools, witness, intent, operation))
    }
    .await;
    let (tools, witness, intent, operation) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            managed.journal.cancel_pending().await;
            return Err(error);
        }
    };

    let session_plan = microcrab_session::TravelPlan {
        operation_id: id.to_string(),
        recover: plan.recover,
        direction: plan.direction,
        expected_head: plan.expected.checkpoint_id,
        target_head: plan.target.checkpoint_id,
        mutations: plan.mutations,
        crosses_barrier: plan.crosses_barrier,
    };

    managed.hub.begin_history_travel(witness.clone());
    match managed
        .session
        .recover_with_travel(session_plan, Some(tools))
        .await
    {
        Ok(microcrab_session::TravelOutcome::Committed) => {}
        outcome @ Ok(
            microcrab_session::TravelOutcome::RejectedPreEffect { .. }
            | microcrab_session::TravelOutcome::RejectedCompensated { .. },
        ) => {
            let (code, reason) = match outcome {
                Ok(microcrab_session::TravelOutcome::RejectedPreEffect { reason }) => {
                    ("travel_rejected", reason)
                }
                Ok(microcrab_session::TravelOutcome::RejectedCompensated { reason }) => {
                    ("travel_compensated", reason)
                }
                _ => unreachable!(),
            };
            managed.hub.finish_history_travel(false);
            managed.journal.cancel_pending().await;
            super::super::display::finish_selection(manager, managed, intent, false).await;
            let error = WireError::new(code, &reason);
            let outcome = publish_outcome(manager, operation, "rejected", Some(&error)).await?;
            return if receipt_only {
                serde_json::to_value(outcome).map_err(|_| serialization())
            } else {
                Err(error)
            };
        }
        Ok(microcrab_session::TravelOutcome::FailedUnverified(failure)) => {
            managed.hub.finish_history_travel(false);
            managed.journal.cancel_pending().await;
            super::super::display::finish_selection(manager, managed, intent, false).await;
            manager.forget_dormant(&record.id);
            let mut operation = operation;
            if let Some(result) = operation.result.as_mut().and_then(Value::as_object_mut) {
                result.insert("travel_failure".into(), json!(&failure));
            }
            let error = WireError::new("travel_failed_unverified", &failure.failure_message);
            let outcome = publish_outcome(manager, operation, "failed", Some(&error)).await?;
            let _ = manager.refresh(managed).await;
            return if receipt_only {
                serde_json::to_value(outcome).map_err(|_| serialization())
            } else {
                Err(error)
            };
        }
        Err(error) => {
            managed.hub.finish_history_travel(false);
            managed.journal.cancel_pending().await;
            if managed.session.is_faulted() {
                managed.flags.faulted.store(true, Ordering::Release);
            }
            let error = safe(error);
            let committed = match manager.inspect_last_travel(&record.id).await {
                Ok(proof) => proof.as_ref() == Some(&witness),
                Err(cause) => {
                    tracing::warn!(reason = %cause.diagnostic_reason(), "history commitment remains uncertain");
                    return serde_json::to_value(operation).map_err(|_| serialization());
                }
            };
            super::super::display::finish_selection(manager, managed, intent, committed).await;
            let outcome = publish_outcome(
                manager,
                operation,
                if committed {
                    "recovery_pending"
                } else {
                    "rejected"
                },
                Some(&error),
            )
            .await?;
            return if receipt_only || committed {
                serde_json::to_value(outcome).map_err(|_| serialization())
            } else {
                Err(error)
            };
        }
    }
    let mut operation = operation;
    if let Some(result) = operation.result.as_mut() {
        result["lineage"] = json!(managed.journal.display_witness().await.lineage);
    }
    let applied = publish_outcome(manager, operation.clone(), "applied", None).await;
    super::super::display::finish_selection(manager, managed, intent, true).await;
    if let Some(registrations) = managed.client_tools.pending_registrations().await {
        let mut tools: Vec<std::sync::Arc<dyn microcrab_session::runtime::tool::Tool>> = registrations
            .into_iter()
            .filter_map(|entry| match entry {
                microcrab_session::runtime::ToolRegistration::External(tool) => Some(tool),
                _ => None,
            })
            .collect();
        let (owner, session_id) = {
            let rec = managed.record.lock().await;
            (rec.owner.clone(), rec.id.clone())
        };
        if let Err(error) = super::super::teamwork::extend_external_tools_for_session(
            manager,
            &owner,
            &session_id,
            &mut tools,
        )
        .await
        {
            tracing::warn!(reason = %error.diagnostic_reason(), "post-history teamwork tool assembly failed");
        }
        if let Err(error) = managed.session.replace_external_tools(tools).await {
            tracing::warn!(reason = %error.diagnostic_reason(), "post-history tool catalog publication failed");
        }
    }
    managed.hub.finish_history_travel(true);
    let projected = manager.refresh(managed).await;
    if let Err(error) = &projected {
        tracing::debug!(reason = %error.diagnostic_reason(), "applied history browser projection failed");
    }
    let operation = match applied {
        Ok(applied) => applied,
        Err(error) => {
            tracing::warn!(code = %error.code, "history applied before receipt publication");
            let mut operation = operation;
            operation.status = "recovery_pending".into();
            operation
        }
    };
    if !receipt_only && operation.status == "applied" {
        if let Ok(mut snapshot) = projected {
            if let Some(restored_input) = operation
                .result
                .as_ref()
                .and_then(|value| value.get("restored_input"))
            {
                snapshot["restored_input"] = restored_input.clone();
            }
            snapshot["history_operation_id"] = json!(operation.id);
            return Ok(snapshot);
        }
    }
    serde_json::to_value(operation).map_err(|_| serialization())
}

pub(super) async fn prepare(
    managed: &Managed,
    params: Direction,
) -> Result<(TravelPlan, Option<Value>), WireError> {
    if let Some(id) = &params.expected_checkpoint_id {
        microcrab_storage::history::valid_hash(id)
            .map_err(|_| invalid("expected_checkpoint_id must be a lowercase SHA-256 digest"))?;
        if !managed
            .journal
            .cursor()
            .await
            .is_some_and(|head| head.checkpoint_id == *id)
        {
            return Err(WireError::new(
                "history_conflict",
                "History changed; refresh before changing its selection",
            ));
        }
    }
    let Some(message_id) = params.message_id else {
        return match params.direction.as_str() {
            "redo" => managed
                .journal
                .prepare_travel_plan(Travel::Redo)
                .await
                .map(|plan| (plan, None))
                .map_err(safe),
            "undo" => {
                let live = managed.session.context_snapshot().map_err(safe)?;
                let (index, input) = live
                    .items
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(index, item)| {
                        matches!(item, ContentItem::User { source: None, .. })
                            && !(live.compaction.is_some()
                                && !live.items[..*index]
                                    .iter()
                                    .any(|item| !matches!(item, ContentItem::State(_))))
                    })
                    .ok_or_else(|| {
                        WireError::new(
                            "invalid_history_target",
                            "No submitted user input is available to undo",
                        )
                    })?;
                let expected = managed.journal.cursor().await.ok_or_else(unavailable)?;
                managed
                    .journal
                    .prepare_undo_input_plan_from_context(expected, &live, index, input)
                    .await
                    .map(|plan| (plan, None))
                    .map_err(safe)
            }
            _ => Err(invalid("History direction must be undo or redo")),
        };
    };
    if params.direction != "undo" {
        return Err(invalid("message_id is supported only for undo"));
    }
    let expected_id = params
        .expected_checkpoint_id
        .ok_or_else(|| invalid("expected_checkpoint_id is required when undoing a message"))?;
    microcrab_storage::history::valid_hash(&expected_id)
        .map_err(|_| invalid("expected_checkpoint_id must be a lowercase SHA-256 digest"))?;
    let expected = managed.journal.cursor().await.ok_or_else(unavailable)?;
    if expected.checkpoint_id != expected_id {
        return Err(WireError::new(
            "history_conflict",
            "History changed; refresh before undoing this input",
        ));
    }
    let session_id = expected.session_id.clone();
    let epoch = managed.session.state().epoch_id;
    let live = managed.session.context_snapshot().map_err(safe)?;
    let (index, input) = live
        .items
        .iter()
        .cloned()
        .enumerate()
        .find(|(index, item)| {
            matches!(item, ContentItem::User { source: None, .. })
                && !(live.compaction.is_some()
                    && !live.items[..*index]
                        .iter()
                        .any(|item| !matches!(item, ContentItem::State(_))))
                && super::super::images::message_id(&session_id, epoch, *index, item) == message_id
        })
        .ok_or_else(|| {
            WireError::new(
                "invalid_history_target",
                "User input is not in selected history",
            )
        })?;
    let ContentItem::User { parts, .. } = &input else {
        unreachable!("matched canonical user input");
    };
    // Canonical Context can retain remote URLs from embedding clients. The browser
    // cannot resubmit those safely, so reject before rollback rather than omit parts.
    for part in parts {
        if let InputPart::Image { source } = part
            && !super::super::images::available(source)
        {
            return Err(WireError::new(
                "unsupported_history_input",
                "This input contains an image that cannot be restored to the browser composer",
            ));
        }
    }
    let restored = json!({"message_id":message_id,"parts":parts});
    if serde_json::to_vec(&restored)
        .map_err(|_| serialization())?
        .len()
        > 255 * 1024
    {
        return Err(WireError::new(
            "unsupported_history_input",
            "This input exceeds the browser composer restore budget",
        ));
    }
    let plan = managed
        .journal
        .prepare_undo_input_plan_from_context(expected, &live, index, &input)
        .await
        .map_err(safe)?;
    Ok((plan, Some(restored)))
}
