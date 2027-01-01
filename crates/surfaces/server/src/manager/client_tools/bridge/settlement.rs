//! Client-tool call results, prepared buffering, output streaming, and settlement.
use super::{
    super::{model::*, store::ClientToolWalEntry},
    ClientTools, DeferredCompletion, State,
    adapter::ClientController,
};
use microcrab_session::{
    Error,
    runtime::execution::{OutputOptions, ToolFailure, ToolFailureKind, ToolOutput},
};
use serde_json::Value;
use std::sync::Arc;

impl ClientTools {
    pub async fn result(
        &self,
        socket_id: &str,
        request: &ResultRequest,
    ) -> Result<CallRecord, Error> {
        bounded(&request.result, MAX_JSON_BYTES)?;
        if request
            .error
            .as_ref()
            .is_some_and(|error| error.len() > 16 * 1024)
            || request.result.is_some() == request.error.is_some()
        {
            return Err(invalid(
                "client tool result requires exactly one result or error",
            ));
        }
        let _io = self.io_gate.lock().await;
        let (index, new_responder, status) =
            {
                let state = self.state.lock().await;
                let index = state
                    .calls_by_id
                    .get(&request.invocation_id)
                    .copied()
                    .ok_or_else(|| invalid("unknown client tool invocation"))?;
                let call = state
                    .durable
                    .calls
                    .get(index)
                    .ok_or_else(|| invalid("unknown client tool invocation"))?;
                let participant_interaction = state.participants.contains_key(socket_id)
                    && request.lease_id.is_empty()
                    && state
                        .durable
                        .catalogs
                        .iter()
                        .filter(|catalog| catalog.digest == call.catalog_digest)
                        .flat_map(|catalog| &catalog.definitions)
                        .find(|entry| entry.definition.name == call.tool)
                        .is_some_and(|entry| entry.interaction.is_some())
                    && (!state.writers.contains_key(&request.invocation_id)
                        || state.implicit_buffers.contains(&request.invocation_id));
                if !participant_interaction
                    && !state.lease.as_ref().is_some_and(|lease| {
                        lease.socket == socket_id && lease.id == request.lease_id
                    })
                {
                    return Err(invalid("stale client tool executor lease"));
                }
                if state
                    .cancellations
                    .get(&request.invocation_id)
                    .is_some_and(|token| token.is_cancelled())
                {
                    return Err(Error::Cancelled);
                }
                let current = &state.durable.calls[index];
                if state.durable.secret_operations.iter().any(|row| {
                    row.invocation_id == request.invocation_id && row.status == "committing"
                }) {
                    return Err(invalid(
                        "secret interaction is claimed; observe its operation",
                    ));
                }
                let secret = state
                    .durable
                    .catalogs
                    .iter()
                    .filter(|catalog| catalog.digest == current.catalog_digest)
                    .flat_map(|catalog| &catalog.definitions)
                    .find(|entry| entry.definition.name == current.tool)
                    .and_then(|entry| entry.interaction.as_ref())
                    .is_some_and(|interaction| interaction.secret_writes.is_some());
                if secret
                    && request.error.is_none()
                    && request.result.as_ref() != Some(&serde_json::json!({"status":"declined"}))
                {
                    return Err(invalid(
                        "private secret interaction accepts only decline through generic result",
                    ));
                }
                if state.writers.contains_key(&request.invocation_id)
                    && !state.implicit_buffers.contains(&request.invocation_id)
                {
                    return Err(invalid(
                        "buffered producer must finish through typed output protocol",
                    ));
                }
                if !current.status.unsettled() {
                    if participant_interaction {
                        return Ok(current.clone());
                    }
                    if matches!(current.status, CallStatus::Completed | CallStatus::Failed)
                        && current.result == request.result
                        && current.error == request.error
                    {
                        return Ok(current.clone());
                    }
                    return Err(invalid("client tool invocation already settled"));
                }
                let status = if request.error.is_some() {
                    CallStatus::Failed
                } else {
                    CallStatus::Completed
                };
                let new_responder = if current.interaction || participant_interaction || secret {
                    Some(socket_id.into())
                } else {
                    current.responder_socket.clone()
                };
                (index, new_responder, status)
            };
        self.commit_finish(
            index,
            Some(new_responder),
            status,
            request.result.clone(),
            request.error.clone(),
            false,
        )
        .await
    }
    /// The client computes and validates its own complete fallback. The server
    /// stores opaque JSON only; preparation cannot change mode or wait budget.
    pub async fn prepare(
        &self,
        socket_id: &str,
        request: &PrepareRequest,
    ) -> Result<CallRecord, Error> {
        if request.lease_id.len() > 128 {
            return Err(invalid("legacy interaction lease witness exceeds limit"));
        }
        bounded(&request.timeout_result, MAX_JSON_BYTES)?;
        let _io = self.io_gate.lock().await;
        let (index, updated) =
            {
                let state = self.state.lock().await;
                if !state.participants.contains_key(socket_id) {
                    return Err(invalid("a bound owner participant is required"));
                }
                let index = state
                    .calls_by_id
                    .get(&request.invocation_id)
                    .copied()
                    .ok_or_else(|| invalid("unknown client tool invocation"))?;
                let call = &state.durable.calls[index];
                if call.blocking_mode.is_none()
                    || (state.writers.contains_key(&request.invocation_id)
                        && !state.implicit_buffers.contains(&request.invocation_id))
                {
                    return Err(invalid("client tool is not a human interaction"));
                }
                let private_write = state
                    .durable
                    .catalogs
                    .iter()
                    .filter(|catalog| catalog.digest == call.catalog_digest)
                    .flat_map(|catalog| &catalog.definitions)
                    .find(|entry| entry.definition.name == call.tool)
                    .and_then(|entry| entry.interaction.as_ref())
                    .is_some_and(|interaction| interaction.secret_writes.is_some());
                if private_write && request.timeout_result.is_some() {
                    return Err(invalid(
                        "private interactions cannot prepare a supplied result",
                    ));
                }
                if state.durable.secret_operations.iter().any(|row| {
                    row.invocation_id == request.invocation_id && row.status == "committing"
                }) {
                    return Err(invalid("private interaction already claimed"));
                }
                if call.prepared {
                    if call.timeout_result != request.timeout_result {
                        return Err(invalid(
                            "client interaction already prepared with different fallback",
                        ));
                    }
                    let need_expire = call.status.unsettled()
                        && call.blocking_mode == Some(InteractionMode::Blocking)
                        && call.deadline_ms <= now_ms();
                    if need_expire {
                        drop(state);
                        self.expire_locked(index).await?;
                        return Ok(self.state.lock().await.durable.calls[index].clone());
                    }
                    return Ok(call.clone());
                }
                if !call.status.unsettled() {
                    return Err(invalid("client tool invocation already settled"));
                }
                let mut updated = call.clone();
                updated.prepared = true;
                updated.timeout_result = request
                    .timeout_result
                    .as_ref()
                    .map(|value| {
                        state
                            .redactions
                            .get(&request.invocation_id)
                            .cloned()
                            .unwrap_or_default()
                            .try_redact_value(value)
                    })
                    .transpose()?;
                (index, updated)
            };
        self.store
            .commit_entry_async(ClientToolWalEntry::Calls(vec![updated.clone()]))
            .await?;
        let need_expire = {
            let mut state = self.state.lock().await;
            state.upsert_call(updated.clone());
            self.emit(ClientToolPhase::Prepared, updated.clone());
            updated.blocking_mode == Some(InteractionMode::Blocking)
                && updated.deadline_ms <= now_ms()
        };
        if need_expire {
            self.expire_locked(index).await?;
        }
        Ok(self.state.lock().await.durable.calls[index].clone())
    }
    /// Link canonical call identities or exact completed output before truncation.
    /// Runtime execution identity was supplied at admission, never parsed from text.
    #[expect(
        clippy::too_many_arguments,
        reason = "Matching needs each canonical session/call/tool and epoch/turn/round identity separately before comparing untruncated content"
    )]
    pub async fn match_canonical_output(
        &self,
        session_id: &str,
        call_id: &str,
        toolname: &str,
        epoch: Option<u64>,
        turn: Option<u64>,
        round: Option<u64>,
        content: &str,
    ) -> Option<String> {
        let state = self.state.lock().await;
        state
            .durable
            .calls
            .iter()
            .rev()
            .find(|call| {
                call.session_id == session_id
                    && call.call_id == call_id
                    && call.tool == toolname
                    && epoch.is_none_or(|epoch| call.epoch == epoch)
                    && call.turn_id == turn
                    && call.round_id == round
                    && (call.execution_id.is_some()
                        || (call.status == CallStatus::Completed
                            && call.result.as_ref().is_some_and(|value| match value {
                                Value::String(text) => text == content,
                                value => {
                                    serde_json::to_string(value).is_ok_and(|text| text == content)
                                }
                            })))
            })
            .map(|call| call.invocation_id.clone())
    }
    /// The execution registry owns completion and its single terminal notice.
    /// Keep the writer until both that transition and durable settlement succeed.
    /// Progress is bounded by existing implicit writers, never a second inbox.
    fn finish_deferred(
        &self,
        state: &mut State,
        proposed: &CallRecord,
    ) -> Result<CallRecord, Error> {
        let id = &proposed.invocation_id;
        let lifecycle = matches!(
            proposed.status,
            CallStatus::Cancelled | CallStatus::Interrupted
        );
        if let Some(progress) = state.deferred_completions.get(id) {
            if progress.finished {
                // Completion won before a storage failure. A retry or close must
                // reconcile that outcome, never overwrite an already-issued Wake.
                if !lifecycle && !same_settlement(&progress.record, proposed) {
                    return Err(invalid(
                        "deferred answer already accepted with different outcome",
                    ));
                }
                return Ok(progress.record.clone());
            }
            if !lifecycle && !same_settlement(&progress.record, proposed) {
                return Err(invalid("deferred answer output already appended"));
            }
        }
        let writer = state
            .writers
            .get(id)
            .ok_or_else(|| invalid("deferred interaction lost its output writer"))?;
        let native_lifecycle = proposed.status == CallStatus::Interrupted
            || (proposed.status == CallStatus::Cancelled && proposed.failure.is_none());
        let outcome = if proposed.status == CallStatus::Completed || native_lifecycle {
            Ok(())
        } else {
            let failure = state
                .failures
                .get(id)
                .cloned()
                .unwrap_or_else(|| ToolFailure {
                    kind: if proposed.status == CallStatus::Cancelled {
                        ToolFailureKind::Cancelled
                    } else {
                        ToolFailureKind::Failed
                    },
                    code: "external_failed".into(),
                    message: proposed
                        .error
                        .clone()
                        .unwrap_or_else(|| "External producer failed".into()),
                    retryable: false,
                });
            // Validate before appending: rejected outcomes must not leak answer
            // bytes into an execution that remains pending and can be retried.
            validate_failure(&failure)?;
            Err(failure)
        };
        if !state.deferred_completions.contains_key(id)
            && let Some(result) = &proposed.result
        {
            let text = match result {
                Value::String(text) => text.clone(),
                value => value.to_string(),
            };
            writer.append(None, &text)?;
            state.deferred_completions.insert(
                id.clone(),
                DeferredCompletion {
                    record: proposed.clone(),
                    finished: false,
                },
            );
        }
        if proposed.status == CallStatus::Cancelled && proposed.failure.is_none() {
            writer.confirm_cancelled()?;
        } else if proposed.status == CallStatus::Interrupted {
            writer.interrupt("External producer disconnected; effects may be unknown")?;
        } else {
            writer.finish(outcome)?;
        }
        state.deferred_completions.insert(
            id.clone(),
            DeferredCompletion {
                record: proposed.clone(),
                finished: true,
            },
        );
        Ok(proposed.clone())
    }
    fn complete_producer(&self, state: &mut State, call: &CallRecord) {
        state.contexts.remove(&call.invocation_id);
        state.private_arguments.remove(&call.invocation_id);
        state.cancellations.remove(&call.invocation_id);
        state.redaction_streams.remove(&call.invocation_id);
        state.redactions.remove(&call.invocation_id);
        if state
            .deferred_completions
            .get(&call.invocation_id)
            .is_some_and(|progress| progress.finished)
        {
            state.deferred_completions.remove(&call.invocation_id);
            state.implicit_buffers.remove(&call.invocation_id);
            state.writers.remove(&call.invocation_id);
            state.failures.remove(&call.invocation_id);
            return;
        }
        // Keep the initial handoff sender until the invocation waiter receives its
        // settled record; dropping it first would race the Final response.
        if let Some(writer) = state.writers.remove(&call.invocation_id) {
            if state.implicit_buffers.remove(&call.invocation_id)
                && let Some(result) = &call.result
            {
                let text = match result {
                    Value::String(text) => text.clone(),
                    value => value.to_string(),
                };
                if let Err(error) = writer.append(None, &text) {
                    tracing::warn!(error_code = %super::super::super::safe(error).code, "External interaction output rejected");
                }
            }
            if call.status == CallStatus::Cancelled && call.failure.is_none() {
                if let Err(error) = writer.confirm_cancelled() {
                    tracing::warn!(error_code = %super::super::super::safe(error).code, "External waiting cancellation rejected");
                }
                return;
            }
            if call.status == CallStatus::Interrupted {
                if let Err(error) =
                    writer.interrupt("External producer disconnected; effects may be unknown")
                {
                    tracing::warn!(error_code = %super::super::super::safe(error).code, "External interruption rejected");
                }
                return;
            }
            let outcome = if call.status == CallStatus::Completed {
                Ok(())
            } else {
                Err(state
                    .failures
                    .remove(&call.invocation_id)
                    .unwrap_or_else(|| ToolFailure {
                        kind: if call.status == CallStatus::Cancelled {
                            ToolFailureKind::Cancelled
                        } else {
                            ToolFailureKind::Failed
                        },
                        code: "external_failed".into(),
                        message: call
                            .error
                            .clone()
                            .unwrap_or_else(|| "External producer failed".into()),
                        retryable: false,
                    }))
            };
            if let Err(error) = writer.finish(outcome) {
                tracing::warn!(error_code = %super::super::super::safe(error).code, "External producer completion rejected");
            }
        }
    }
    /// Exact socket lease and durable invocation identity scope every producer event.
    pub async fn output(
        self: &Arc<Self>,
        socket_id: &str,
        request: &OutputRequest,
    ) -> Result<CallRecord, Error> {
        let _io = self.io_gate.lock().await;
        let mut state = self.state.lock().await;
        if !state
            .lease
            .as_ref()
            .is_some_and(|lease| lease.socket == socket_id && lease.id == request.lease_id)
        {
            return Err(invalid("stale client tool executor lease"));
        }
        if !matches!(&request.event, ProducerEvent::Finish { .. })
            && state
                .cancellations
                .get(&request.invocation_id)
                .is_some_and(|token| token.is_cancelled())
        {
            return Err(Error::Cancelled);
        }
        let index = state
            .calls_by_id
            .get(&request.invocation_id)
            .copied()
            .ok_or_else(|| invalid("unknown client tool invocation"))?;
        if !state.durable.calls[index].status.unsettled() {
            return Err(invalid("client tool invocation already settled"));
        }
        let call = &state.durable.calls[index];
        if state
            .durable
            .catalogs
            .iter()
            .filter(|catalog| catalog.digest == call.catalog_digest)
            .flat_map(|catalog| &catalog.definitions)
            .find(|entry| entry.definition.name == call.tool)
            .and_then(|entry| entry.interaction.as_ref())
            .is_some_and(|interaction| interaction.secret_writes.is_some())
        {
            return Err(invalid(
                "private interactions cannot publish arbitrary producer output",
            ));
        }
        let redaction = state
            .redactions
            .get(&request.invocation_id)
            .cloned()
            .unwrap_or_default();
        let mut event = request.event.clone();
        match &mut event {
            ProducerEvent::Final { content, failure } => {
                *content = redaction.redact_text(content);
                if let Some(failure) = failure {
                    failure.message = redaction.redact_text(&failure.message);
                    failure.code = redaction.redact_text(&failure.code);
                }
            }
            ProducerEvent::Chunk { channel, .. } => {
                if channel
                    .as_ref()
                    .is_some_and(|value| redaction.redact_text(value) != *value)
                {
                    return Err(invalid("producer channel label contains a protected value"));
                }
            }
            ProducerEvent::Finish { failure } => {
                if let Some(failure) = failure {
                    failure.message = redaction.redact_text(&failure.message);
                    failure.code = redaction.redact_text(&failure.code);
                }
            }
            ProducerEvent::Buffered { channels, .. } => {
                for channel in channels {
                    if redaction.redact_text(channel) != *channel {
                        return Err(invalid("producer channel label contains a protected value"));
                    }
                }
            }
        }
        match &event {
            ProducerEvent::Buffered {
                channels,
                initial_output,
            } => {
                if state.writers.contains_key(&request.invocation_id) {
                    return Err(invalid("producer already opened"));
                }
                let context = state
                    .contexts
                    .get(&request.invocation_id)
                    .ok_or_else(|| invalid("invocation no longer owns a producer factory"))?;
                let (writer, handle) = context.open_output(
                    OutputOptions {
                        channels: channels.clone(),
                    },
                    Arc::new(ClientController {
                        bridge: self.clone(),
                        invocation_id: request.invocation_id.clone(),
                    }),
                )?;
                let sender = state
                    .buffered
                    .remove(&request.invocation_id)
                    .ok_or_else(|| invalid("producer handoff unavailable"))?;
                state.writers.insert(request.invocation_id.clone(), writer);
                state.contexts.remove(&request.invocation_id);
                // Keep the foreground waiter alive until the buffered handoff is
                // consumed. Closing it here races its receiver against the ready
                // producer handle and can discard an otherwise valid buffer.
                sender
                    .send(ToolOutput::Buffered(
                        handle.with_initial_output(*initial_output),
                    ))
                    .map_err(|_| invalid("invocation no longer accepts producer"))?;
            }
            ProducerEvent::Chunk { channel, content } => {
                if content.len() > MAX_JSON_BYTES {
                    return Err(invalid("producer chunk exceeds limit"));
                }
                let safe = state
                    .redaction_streams
                    .get_mut(&request.invocation_id)
                    .ok_or_else(|| invalid("producer redaction scope unavailable"))?
                    .push_ordered(channel.as_deref(), content)?;
                for (safe_channel, safe_text) in safe {
                    if !safe_text.is_empty() {
                        state
                            .writers
                            .get(&request.invocation_id)
                            .ok_or_else(|| invalid("producer not opened"))?
                            .append(safe_channel.as_deref(), &safe_text)?;
                    }
                }
            }
            ProducerEvent::Final { content, failure } => {
                if state.writers.contains_key(&request.invocation_id) {
                    return Err(invalid("buffered producer must finish explicitly"));
                }
                if content.len() > MAX_JSON_BYTES {
                    return Err(invalid("final output exceeds limit"));
                }
                if let Some(failure) = failure {
                    validate_failure(failure)?;
                    state
                        .failures
                        .insert(request.invocation_id.clone(), failure.clone());
                }
                let status = match failure.as_ref().map(|failure| failure.kind) {
                    None => CallStatus::Completed,
                    Some(ToolFailureKind::Cancelled) => CallStatus::Cancelled,
                    Some(ToolFailureKind::Timeout) => CallStatus::Deadline,
                    Some(ToolFailureKind::Failed) => CallStatus::Failed,
                };
                let error = failure.as_ref().map(|failure| failure.message.clone());
                let content = Some(Value::String(content.clone()));
                drop(state);
                return self
                    .commit_finish(index, None, status, content, error, false)
                    .await;
            }
            ProducerEvent::Finish { failure } => {
                let tails = state
                    .redaction_streams
                    .get_mut(&request.invocation_id)
                    .ok_or_else(|| invalid("producer redaction scope unavailable"))?
                    .finish_all()?;
                for (channel, tail) in tails {
                    if !tail.is_empty() {
                        state
                            .writers
                            .get(&request.invocation_id)
                            .ok_or_else(|| invalid("producer not opened"))?
                            .append(channel.as_deref(), &tail)?;
                    }
                }
                if !state.writers.contains_key(&request.invocation_id) {
                    return Err(invalid("producer not opened"));
                }
                if let Some(failure) = failure {
                    validate_failure(failure)?;
                    state
                        .failures
                        .insert(request.invocation_id.clone(), failure.clone());
                }
                let status = match failure.as_ref().map(|failure| failure.kind) {
                    None => CallStatus::Completed,
                    Some(ToolFailureKind::Cancelled) => CallStatus::Cancelled,
                    Some(ToolFailureKind::Timeout) => CallStatus::Deadline,
                    Some(ToolFailureKind::Failed) => CallStatus::Failed,
                };
                let error = failure.as_ref().map(|failure| failure.message.clone());
                drop(state);
                return self
                    .commit_finish(index, None, status, None, error, false)
                    .await;
            }
        }
        Ok(state.durable.calls[index].clone())
    }
    pub(super) async fn interaction_expired(&self, invocation_id: &str) -> Result<bool, Error> {
        let _io = self.io_gate.lock().await;
        let index = {
            let state = self.state.lock().await;
            let Some(&index) = state
                .calls_by_id
                .get(invocation_id)
                .filter(|&&i| state.durable.calls[i].status.unsettled())
            else {
                return Ok(false);
            };
            index
        };
        self.expire_locked(index).await
    }
    async fn expire_locked(&self, index: usize) -> Result<bool, Error> {
        let (is_blocking, fallback, should_pause) = {
            let state = self.state.lock().await;
            let call = &state.durable.calls[index];
            (
                call.blocking_mode == Some(InteractionMode::Blocking),
                call.timeout_result.clone(),
                call.status != CallStatus::Paused,
            )
        };
        if !is_blocking {
            return Ok(false);
        }
        if let Some(fallback) = fallback {
            self.commit_finish(
                index,
                None,
                CallStatus::Completed,
                Some(fallback),
                None,
                true,
            )
            .await?;
            return Ok(false);
        }
        if should_pause {
            let updated = {
                let mut call = self.state.lock().await.durable.calls[index].clone();
                call.status = CallStatus::Paused;
                call
            };
            self.store
                .commit_entry_async(ClientToolWalEntry::Calls(vec![updated.clone()]))
                .await?;
            self.state.lock().await.upsert_call(updated.clone());
            self.emit(ClientToolPhase::Paused, updated);
        }
        Ok(true)
    }
    pub async fn settle_all(&self, reason: &str) -> Result<(), Error> {
        let workers = {
            let mut state = self.state.lock().await;
            for context in state.contexts.values() {
                context.cancellation.cancel();
            }
            std::mem::take(&mut state.interaction_workers)
        };
        for (_, worker) in workers {
            worker.await.map_err(|_| {
                invalid("private interaction worker ended without cleanup acknowledgement")
            })?;
        }
        if reason.len() > 16 * 1024 {
            return Err(invalid("client tool settlement reason too long"));
        }
        let _io = self.io_gate.lock().await;
        let indices: Vec<_> = {
            let mut state = self.state.lock().await;
            state.secret_states.clear();
            state
                .durable
                .calls
                .iter()
                .enumerate()
                .filter(|(_, call)| call.status.unsettled())
                .map(|(index, _)| index)
                .collect()
        };
        self.finish_many(&indices, CallStatus::Interrupted, reason)
            .await?;
        Ok(())
    }
    pub(super) async fn finish_many(
        &self,
        indices: &[usize],
        status: CallStatus,
        reason: &str,
    ) -> Result<Vec<CallRecord>, Error> {
        if indices.is_empty() {
            return Ok(Vec::new());
        }
        let records = {
            let mut state = self.state.lock().await;
            let mut updated = Vec::with_capacity(indices.len());
            for &index in indices {
                let mut call = state.durable.calls[index].clone();
                let safe_reason = state
                    .redactions
                    .get(&call.invocation_id)
                    .cloned()
                    .unwrap_or_default()
                    .redact_text(reason);
                finish(&mut call, status, None, Some(safe_reason));
                if state.implicit_buffers.contains(&call.invocation_id) {
                    call = self.finish_deferred(&mut state, &call)?;
                }
                updated.push(call);
            }
            updated
        };
        let persist = self
            .store
            .commit_entry_async(ClientToolWalEntry::Calls(records.clone()))
            .await;
        match persist {
            Ok(()) => {
                let mut state = self.state.lock().await;
                for call in &records {
                    state.upsert_call(call.clone());
                    self.complete_producer(&mut state, call);
                    self.emit(ClientToolPhase::Settled, call.clone());
                    if let Some(sender) = state.waiters.remove(&call.invocation_id) {
                        let _ = sender.send(call.clone());
                    }
                }
            }
            Err(Error::Closed) => {
                // The durable session is already retired; still settle in-memory
                // producers and waiters so cleanup cannot hang without emitting
                // a committed `Settled` event.
                let mut state = self.state.lock().await;
                for call in &records {
                    state.upsert_call(call.clone());
                    self.complete_producer(&mut state, call);
                    if let Some(sender) = state.waiters.remove(&call.invocation_id) {
                        let _ = sender.send(call.clone());
                    }
                }
                return Err(Error::Closed);
            }
            Err(error) => return Err(error),
        }
        Ok(records)
    }
    pub(super) async fn commit_finish(
        &self,
        index: usize,
        responder_socket: Option<Option<String>>,
        status: CallStatus,
        result: Option<Value>,
        error: Option<String>,
        timeout_applied: bool,
    ) -> Result<CallRecord, Error> {
        self.commit_finish_with_secret_ops(
            index,
            responder_socket,
            status,
            result,
            error,
            timeout_applied,
            Vec::new(),
        )
        .await
    }
    #[expect(
        clippy::too_many_arguments,
        reason = "Atomic WAL settlement optionally pairs a finished CallRecord with updated SecretOperations under the io_gate."
    )]
    pub(super) async fn commit_finish_with_secret_ops(
        &self,
        index: usize,
        responder_socket: Option<Option<String>>,
        status: CallStatus,
        result: Option<Value>,
        error: Option<String>,
        timeout_applied: bool,
        secret_ops: Vec<SecretOperation>,
    ) -> Result<CallRecord, Error> {
        let record = {
            let mut state = self.state.lock().await;
            let redaction = state
                .redactions
                .get(&state.durable.calls[index].invocation_id)
                .cloned()
                .unwrap_or_default();
            let mut call = state.durable.calls[index].clone();
            if let Some(responder) = responder_socket {
                call.responder_socket = responder;
            }
            let canonical_private_result = state
                .durable
                .catalogs
                .iter()
                .filter(|catalog| catalog.digest == call.catalog_digest)
                .flat_map(|catalog| &catalog.definitions)
                .find(|entry| entry.definition.name == call.tool)
                .and_then(|entry| entry.interaction.as_ref())
                .is_some_and(|interaction| interaction.secret_writes.is_some());
            let result = if canonical_private_result {
                result
            } else {
                result
                    .map(|value| redaction.try_redact_value(&value))
                    .transpose()?
            };
            let error = error.map(|value| redaction.redact_text(&value));
            finish(&mut call, status, result, error);
            call.timeout_applied = timeout_applied;
            call.failure = state.failures.get(&call.invocation_id).cloned();
            if state.implicit_buffers.contains(&call.invocation_id) {
                call = self.finish_deferred(&mut state, &call)?;
            }
            call
        };
        let entry = if secret_ops.is_empty() {
            ClientToolWalEntry::Calls(vec![record.clone()])
        } else {
            ClientToolWalEntry::Batch {
                calls: vec![record.clone()],
                secret_ops: secret_ops.clone(),
            }
        };
        self.store.commit_entry_async(entry).await?;
        let mut state = self.state.lock().await;
        for op in secret_ops {
            state.upsert_secret_op(op);
        }
        state.upsert_call(record.clone());
        self.complete_producer(&mut state, &record);
        self.emit(ClientToolPhase::Settled, record.clone());
        if let Some(sender) = state.waiters.remove(&record.invocation_id) {
            let _ = sender.send(record.clone());
        }
        Ok(record)
    }
    pub(super) async fn settle_one(
        &self,
        invocation_id: &str,
        status: CallStatus,
        reason: &str,
    ) -> Result<(), Error> {
        let _io = self.io_gate.lock().await;
        let index = {
            let state = self.state.lock().await;
            let Some(&index) = state
                .calls_by_id
                .get(invocation_id)
                .filter(|&&i| state.durable.calls[i].status.unsettled())
            else {
                return Ok(());
            };
            index
        };
        self.commit_finish(index, None, status, None, Some(reason.into()), false)
            .await?;
        Ok(())
    }
}

pub(super) fn finish(
    call: &mut CallRecord,
    status: CallStatus,
    result: Option<Value>,
    error: Option<String>,
) {
    call.status = status;
    call.result = result;
    call.error = error;
    call.settled_at_ms = Some(now_ms());
}
fn same_settlement(left: &CallRecord, right: &CallRecord) -> bool {
    left.status == right.status
        && left.result == right.result
        && left.error == right.error
        && left.failure == right.failure
        && left.timeout_applied == right.timeout_applied
}

fn validate_failure(failure: &ToolFailure) -> Result<(), Error> {
    if failure.code.is_empty() || failure.code.len() > 128 || failure.message.len() > 4096 {
        return Err(invalid("invalid external failure bounds"));
    }
    Ok(())
}
