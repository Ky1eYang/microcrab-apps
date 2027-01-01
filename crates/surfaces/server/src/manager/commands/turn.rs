//! Turn submission, retry, and pending inbox resume execution.
use super::super::{Managed, Manager, cancellation, display, now, safe, view};
use super::params::{
    ResumePending, Retry, Submit, browser_input_resolver, copy_retry_link, hash, idle,
    operation_id, parse, reconcile, replay, serialization, validate_input,
};
use super::{INBOX_RESUME, TURN_RETRY};
use crate::storage::domain::{OperationRecord, RECORD_VERSION};
use microcrab_protocol::application::{Command, WireError};
use microcrab_session::{Error, SessionEvent};
use serde_json::{Value, json};
use std::sync::{Arc, atomic::Ordering};
#[cfg(test)]
pub(in crate::manager) async fn submit(
    manager: &Manager,
    managed: Arc<Managed>,
    command: &Command,
) -> Result<Value, WireError> {
    submit_with_sender(manager, managed, command, None).await
}

pub(super) async fn submit_with_sender(
    manager: &Manager,
    managed: Arc<Managed>,
    command: &Command,
    sender_socket: Option<String>,
) -> Result<Value, WireError> {
    let resume = if command.method == INBOX_RESUME {
        let params: ResumePending = parse(command)?;
        params.validate()?;
        Some(params)
    } else {
        None
    };
    let (operation, mut input, failed_operation_id, sealed_vault_delta) =
        if let Some(params) = &resume {
            (params.operation_id.clone(), None, None, None)
        } else if command.method == TURN_RETRY {
            let params: Retry = parse(command)?;
            operation_id(&params.failed_operation_id)?;
            (
                params.operation_id,
                None,
                Some(params.failed_operation_id),
                None,
            )
        } else {
            let params: Submit = parse(command)?;
            validate_input(&params.input)?;
            (
                params.operation_id,
                Some(params.input),
                None,
                params.sealed_vault_delta,
            )
        };
    operation_id(&operation)?;
    let digest = hash(command)?;
    let record = managed.record.lock().await.clone();
    if let Some(operation) = manager
        .directory
        .get_operation(&record.owner, &operation)
        .await
        .map_err(safe)?
    {
        return replay(reconcile(manager, operation).await?, command, &digest);
    }
    idle(&managed)?;
    let resolver = match (sender_socket, input.as_mut()) {
        (Some(socket), Some(input)) => Some(browser_input_resolver(&managed, socket, input)?),
        _ => None,
    };
    let mut display_retry = None;
    let retry_link = if let Some(failed_id) = failed_operation_id {
        let failures = manager
            .directory
            .list_operations(&record.owner, &record.id)
            .await
            .map_err(safe)?;
        let witness = view::retry_witness(
            &managed.session.context_snapshot().map_err(safe)?,
            &managed.session.state(),
        )
        .map_err(safe)?;
        if !managed.session.retry_ready()
            || view::retry_operation_id(&failures, &witness).as_deref() != Some(failed_id.as_str())
        {
            return Err(WireError::new(
                "retry_unavailable",
                "The failed request is no longer current",
            ));
        }
        let failed = failures
            .iter()
            .find(|failure| failure.id == failed_id)
            .ok_or_else(|| {
                WireError::new(
                    "retry_unavailable",
                    "The failed request is no longer current",
                )
            })?;
        display_retry = failed.result.as_ref().and_then(|result| {
            result["partial_output"]["display_ref"]["attempt_id"]
                .as_str()
                .map(str::to_owned)
        });
        Some(json!({
            "retry_of_operation_id":failed_id,
            "retry_after_message_id":failed.result.as_ref().and_then(|result| result.get("after_message_id")).cloned().unwrap_or(Value::Null),
        }))
    } else {
        None
    };
    // Optional naming has its own helper lane and continues across ordinary turns.
    if manager.record_host(&record).await.is_err() {
        return Err(WireError::new(
            "project_offline",
            "项目宿主机执行端离线，会话暂不可用",
        ));
    }
    super::apply_sealed_vault_delta(manager, &managed, &record, sealed_vault_delta.as_deref())?;
    let anchor = managed
        .journal
        .cursor()
        .await
        .map(|cursor| cursor.checkpoint_id);
    managed
        .client_tools
        .set_history_anchor(&record.id, anchor)
        .await
        .map_err(safe)?;
    let timestamp = if command.method == TURN_RETRY {
        manager
            .directory
            .list_operations(&record.owner, &record.id)
            .await
            .map_err(safe)?
            .iter()
            .map(|operation| operation.created_at_ms)
            .max()
            .map_or(now(), |last| now().max(last.saturating_add(1)))
    } else {
        now()
    };
    let mut accepted_result = json!({"server_instance":manager.instance});
    if let Some(link) = &retry_link {
        copy_retry_link(link, &mut accepted_result);
    }
    let mut operation = manager
        .directory
        .create_operation(OperationRecord {
            version: RECORD_VERSION,
            id: operation.clone(),
            session_id: record.id,
            owner: record.owner,
            method: command.method.clone(),
            payload_hash: digest,
            status: "accepted".into(),
            result: Some(accepted_result),
            revision: 0,
            created_at_ms: timestamp,
            updated_at_ms: timestamp,
        })
        .await
        .map_err(safe)?;
    managed.hub.set_operation(Some(operation.id.clone()));
    let cancellation = managed
        .hub
        .operation_cancellation()
        .expect("turn admission installs cancellation under the command gate");
    if let Err(error) = manager.refresh(&managed).await {
        managed.hub.set_operation(None);
        operation.status = "failed".into();
        operation.revision = 1;
        operation.updated_at_ms = now().max(operation.updated_at_ms);
        operation.result =
            Some(json!({"error":{"code":"snapshot_failed","message":"Turn was not started"}}));
        let _ = manager
            .directory
            .replace_operation(&operation.owner.clone(), 0, operation)
            .await;
        return Err(safe(error));
    }
    // The accepted admission callback consumes this exact receipt before any
    // new provider content; rejection clears it without selecting another head.
    managed.routing.prepare_display_retry(display_retry);
    managed.naming.admission.arm(input.clone());
    // [!important] Preserve paused queue semantics: only this explicit witnessed
    // action resumes the original entry; queue/steer never bypass the pause.
    let started = if let Some(params) = resume {
        managed
            .session
            .resume_pending_input_with_settlement(
                &params.expected_inbox_id,
                params.item_id,
                params.expected_revision,
                cancellation,
            )
            .await
    } else {
        match input {
            Some(input) => match resolver {
                Some(resolver) => {
                    managed
                        .session
                        .stream_submission_with_settlement_and_important(
                            input,
                            operation.id.clone(),
                            cancellation,
                            resolver,
                        )
                        .await
                }
                None => {
                    managed
                        .session
                        .stream_submission_with_settlement(
                            input,
                            operation.id.clone(),
                            cancellation,
                        )
                        .await
                }
            },
            None => {
                managed
                    .session
                    .retry_stream_with_settlement(cancellation)
                    .await
            }
        }
    };
    settle_started_stream(manager, managed, operation, started, retry_link).await
}

pub(super) async fn settle_started_stream(
    manager: &Manager,
    managed: Arc<Managed>,
    mut operation: OperationRecord,
    started: Result<
        (
            microcrab_session::SessionStream,
            microcrab_session::SettlementGuard,
        ),
        Error,
    >,
    retry_link: Option<Value>,
) -> Result<Value, WireError> {
    let (stream, settlement_guard) = match started {
        Ok(stream) => stream,
        Err(error) => {
            managed.naming.admission.arm(None);
            managed.routing.prepare_display_retry(None);
            managed.hub.set_operation(None);
            operation.status = "failed".into();
            operation.revision = 1;
            operation.updated_at_ms = now().max(operation.updated_at_ms);
            operation.result = Some(json!({"error":safe(error)}));
            let receipt = match manager
                .directory
                .replace_operation(&operation.owner.clone(), 0, operation)
                .await
            {
                Ok(receipt) => receipt,
                Err(error) => {
                    managed.flags.faulted.store(true, Ordering::Release);
                    managed
                        .hub
                        .publish(super::super::SessionRuntimeEvent::ResyncRequired(
                            super::super::ResyncReason::ReceiptPublicationFailed,
                        ));
                    return Err(safe(error));
                }
            };
            managed.hub.publish(super::super::SessionRuntimeEvent::Turn(
                serde_json::to_value(&receipt).map_err(|_| serialization())?,
            ));
            if let Err(error) = manager.refresh(&managed).await
                && !matches!(&error, Error::Busy)
            {
                managed
                    .hub
                    .publish(super::super::SessionRuntimeEvent::ResyncRequired(
                        super::super::ResyncReason::SnapshotFailed,
                    ));
            }
            return serde_json::to_value(receipt).map_err(|_| serialization());
        }
    };
    let response = serde_json::to_value(&operation).map_err(|_| serialization())?;
    let directory = manager.directory.clone();
    let model = manager.config.legacy_model().map(str::to_owned);
    let owned = managed.clone();
    let worker = tokio::spawn(async move {
        let mut stream = stream;
        let mut outcome: Result<Value, Error> =
            Err(Error::protocol("turn driver ended without terminal event"));
        loop {
            match stream.recv().await {
                Some(Ok(SessionEvent::Finished {
                    outcome: mut finished,
                })) => {
                    finished.usage.provider_details.clear();
                    let truncated = finished.content.len() > 128 * 1024;
                    if truncated {
                        let mut end = 128 * 1024;
                        while !finished.content.is_char_boundary(end) {
                            end -= 1;
                        }
                        finished.content.truncate(end);
                    }
                    outcome = serde_json::to_value(finished)
                        .map(|mut value| {
                            value["content_truncated"] = json!(truncated);
                            value
                        })
                        .map_err(Error::from);
                    break;
                }
                Some(Ok(SessionEvent::Model { .. })) => {}
                Some(Err(error)) => {
                    outcome = Err(error);
                    break;
                }
                None => break,
            }
        }
        owned.naming.admission.arm(None);
        let status = match &outcome {
            Ok(_) => "completed",
            Err(Error::Cancelled) => "cancelled",
            Err(_) => "failed",
        };
        operation.status = status.into();
        operation.revision = 1;
        operation.updated_at_ms = now().max(operation.updated_at_ms);
        // The hub still owns this invocation until publication below, preventing
        // a subsequent turn from changing these canonical admission witnesses.
        let state = owned.session.state();
        let endpoint = view::messages(
            owned.session.messages(),
            state.epoch_id,
            &operation.session_id,
        )
        .into_iter()
        .last();
        let position = if state.turn_id.is_some() && state.round_id.is_some() {
            json!({"epoch":state.epoch_id,"turn":state.turn_id,"round":state.round_id})
        } else {
            endpoint
                .as_ref()
                .map(|message| message["position"].clone())
                .unwrap_or(Value::Null)
        };
        let after_message_id = endpoint.as_ref().map(|message| message["id"].clone());
        operation.result = Some(match outcome {
            Ok(mut value) => {
                value["position"] = position;
                value["after_message_id"] = json!(after_message_id);
                value
            }
            Err(error) => {
                let partial = owned.hub.failed_partial(
                    state.epoch_id,
                    state.turn_id,
                    state.round_id,
                    matches!(&error, Error::Limit(limit) if limit.is_pre_effect()),
                );
                let error = if matches!(&error, Error::Cancelled) {
                    cancellation::wire(stream.interrupt_reason().as_ref())
                } else {
                    safe(error)
                };
                json!({"error":error, "position":position, "partial_output":partial,
                    "after_message_id":after_message_id, "retry_ready":owned.session.retry_ready()})
            }
        });
        if let Some(link) = &retry_link
            && let Some(result) = operation.result.as_mut()
        {
            copy_retry_link(link, result);
        }
        let persisted = async {
            // Close releases this gate before joining the driver. Keep the latest
            // metadata locked through publication so rename/permission edits are
            // preserved, and no history command can move the acknowledged HEAD.
            let _gate = owned.commands.lock().await;
            let mut current = owned.record.lock().await;
            let expected_session_revision = current.revision;
            let mut next = current.clone();
            next.revision = next
                .revision
                .checked_add(1)
                .ok_or_else(|| Error::protocol("session revision exhausted"))?;
            next.updated_at_ms = now().max(current.updated_at_ms);
            operation.updated_at_ms = operation.updated_at_ms.max(next.updated_at_ms);
            let journal_cursor = owned.journal.cursor().await;
            if let Some(Value::Object(result)) = operation.result.as_mut() {
                if result.get("retry_ready") == Some(&Value::Bool(true)) {
                    result.insert(
                        "retry_witness".into(),
                        json!(view::retry_witness(
                            &owned.session.context_snapshot()?,
                            &state,
                        )?),
                    );
                }
                result.insert(
                    "journal_cursor".into(),
                    serde_json::to_value(&journal_cursor)?,
                );
            }
            let settlement = crate::storage::domain::directory::OperationSettlement {
                expected_session_revision,
                session: next,
                expected_operation_revision: 0,
                operation: operation.clone(),
                journal_cursor,
            };
            let (session, receipt) = directory
                .settle_operation(&operation.owner, settlement)
                .await?;
            *current = session;
            operation = receipt;
            Ok::<_, Error>(())
        }
        .await;
        if persisted.is_ok() {
            display::bind_failure(&owned, &operation).await;
        }
        owned.hub.set_operation(None);
        if persisted.is_err() {
            owned.flags.faulted.store(true, Ordering::Release);
            owned
                .hub
                .publish(super::super::SessionRuntimeEvent::ResyncRequired(
                    super::super::ResyncReason::ReceiptPublicationFailed,
                ));
        } else {
            owned.hub.publish(super::super::SessionRuntimeEvent::Turn(
                serde_json::to_value(&operation).unwrap_or(Value::Null),
            ));
        }
        drop(settlement_guard);
        if let Err(error) = view::refresh(directory.as_ref(), &owned, model.as_deref()).await
            && !matches!(&error, Error::Busy)
        {
            // View publication runs after settlement and cannot invalidate its receipt.
            tracing::warn!(error_code = %safe(error).code, "Settled turn snapshot refresh failed");
            owned
                .hub
                .publish(super::super::SessionRuntimeEvent::ResyncRequired(
                    super::super::ResyncReason::SnapshotFailed,
                ));
        }
    });
    *managed.worker.lock().await = Some(worker);
    // Admission is already durable and the driver owns the running turn. A stale
    // observational projection cannot turn that accepted operation into a command
    // rejection; consumers reconcile through the receipt and existing resync path.
    if let Err(error) = manager.refresh(&managed).await
        && !matches!(&error, Error::Busy)
    {
        tracing::warn!(error_code = %safe(error).code, "Accepted turn snapshot refresh failed");
        managed
            .hub
            .publish(super::super::SessionRuntimeEvent::ResyncRequired(
                super::super::ResyncReason::SnapshotFailed,
            ));
    }
    Ok(response)
}
