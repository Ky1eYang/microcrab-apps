use crate::{Bridge, handles::lease_context, receipts, transfers};
use microcrab_host_api::{
    FsApi, Host, NetApi, OpContext, ProcessApi, ShellApi, ToolError,
    filesystem::ListStreamBatch,
    stream::StreamExt,
};
use microcrab_host_protocol::*;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;
fn encoded(value: impl Serialize) -> Result<Value, WireError> {
    serde_json::to_value(value).map_err(|_| WireError::new(ErrorCode::Io, "cannot encode result"))
}
pub(crate) fn tool_error(error: ToolError) -> WireError {
    if let ToolError::Host(error) = error {
        return host_error(error);
    }
    let cause = error
        .public_reason()
        .and_then(HostCause::from_public_reason);
    let code = match error {
        ToolError::Unsupported(_) => ErrorCode::Unsupported,
        ToolError::PathOutsideRoot | ToolError::CwdOutsideRoot => ErrorCode::Denied,
        ToolError::FileLimit | ToolError::OutputLimit | ToolError::OperationLimit(_) => {
            ErrorCode::Limit
        }
        ToolError::Cancelled => ErrorCode::Cancelled,
        ToolError::Timeout | ToolError::OperationDeadline => ErrorCode::Timeout,
        ToolError::WorkspaceConflict | ToolError::FileConflict => ErrorCode::Conflict,
        ToolError::InvalidRequest(_) => ErrorCode::InvalidRequest,
        ToolError::Io(ref error) => match error.kind() {
            std::io::ErrorKind::NotFound => ErrorCode::NotFound,
            std::io::ErrorKind::PermissionDenied => ErrorCode::Denied,
            std::io::ErrorKind::TimedOut => ErrorCode::Timeout,
            _ => ErrorCode::Io,
        },
        _ => ErrorCode::Io,
    };
    let message = match &error {
        // This is the authorized operation result, not a diagnostic log. Keep
        // the original OS/custom feedback alongside machine-readable facts.
        ToolError::Io(source) => format!(
            "Host I/O failed: {source}; kind={:?}; os_error={:?}",
            source.kind(),
            source.raw_os_error()
        ),
        _ => error.to_string(),
    };
    WireError::new(code, message).with_cause(cause)
}
pub(crate) fn host_error(error: microcrab_host_api::HostError) -> WireError {
    use microcrab_host_api::ErrorCategory;
    let code = match error.category {
        ErrorCategory::NotFound => ErrorCode::NotFound,
        ErrorCategory::Permission => ErrorCode::Denied,
        ErrorCategory::Timeout => ErrorCode::Timeout,
        ErrorCategory::Cancelled => ErrorCode::Cancelled,
        ErrorCategory::Conflict => ErrorCode::Conflict,
        ErrorCategory::Unsupported => ErrorCode::Unsupported,
        ErrorCategory::Io => ErrorCode::Io,
    };
    WireError::new(code, error.message).with_cause(
        error
            .public_reason
            .as_deref()
            .and_then(HostCause::from_public_reason),
    )
}
pub(crate) fn unknown_outcome(reason: &WireError) -> WireError {
    WireError::new(
        ErrorCode::OutcomeUnknown,
        format!(
            "Host outcome needs reconciliation after {:?}: {}; effects may have occurred; do not replay automatically",
            reason.code, reason.message
        ),
    )
}
struct ActiveEffect<'a> {
    bridge: &'a Bridge,
    operation_id: &'a str,
    active: bool,
}
impl Drop for ActiveEffect<'_> {
    fn drop(&mut self) {
        if self.active {
            self.bridge
                .executing
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(self.operation_id);
        }
    }
}
impl Bridge {
    // A cancelled caller can lose the rejection itself. Preserve the negative
    // launch receipt before replying, even when no native slot was acquired.
    pub(crate) async fn reject_before_admission(
        &self,
        operation_id: String,
        generation: &str,
        method: &HostRequest,
        reason: WireError,
    ) -> WireError {
        if !method.is_start() || operation_id.is_empty() || operation_id.len() > 256 {
            return reason;
        }
        let scope = match self.check_lease(generation).await {
            Ok(scope) => scope,
            Err(error) => return error,
        };
        let digest = match payload_digest(method) {
            Ok(digest) => digest,
            Err(error) => return error,
        };
        self.with_receipts(move |records| {
            records.ready()?;
            if records.fence(&operation_id).is_some() {
                return Err(WireError::new(ErrorCode::OutcomeUnknown,
                    "launch already recorded; observe the original operation"));
            }
            let mut receipt = OperationReceipt {
                operation_id, scope, payload_digest: digest, state: ReceiptState::Intent,
            };
            records.intent(&receipt)?;
            receipt.state = ReceiptState::Completed(Err(reason.clone()));
            records.complete(&receipt)?;
            Ok(reason)
        }).await.unwrap_or_else(|error| error)
    }

    async fn with_receipts<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut receipts::ReceiptStore) -> R + Send + 'static,
    ) -> R {
        let mut guard = self.receipts.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || f(&mut guard))
            .await
            .expect("receipt store blocking worker")
    }
    pub(crate) async fn execute(
        &self,
        operation_id: String,
        generation: String,
        budget: u32,
        method: HostRequest,
        cancel: CancellationToken,
    ) -> (HostReply, Vec<HostFrame>) {
        // Ephemeral transport requires a live negotiated controller, not the
        // generic operation path (which defaults to durable receipt admission).
        if method.is_ephemeral() {
            return (
                Err(microcrab_host_api::web_transport::WebTransportError::Unsupported.into()),
                vec![],
            );
        }
        let deadline = Instant::now() + Duration::from_millis(u64::from(budget.min(30000)));
        let mutation = method.is_mutation();
        let consumption_key = method.consumption_key();
        let stream_read = method.is_blocking_read();
        // Only effects need serial receipt admission. Reads and selected cache
        // points must remain usable while a long shell effect is running.
        let independent_process = method.is_process_operation();
        let known_process_effect = independent_process || method.is_start();
        let _admission = if (mutation && !independent_process)
            || matches!(&method, HostRequest::SettleUnknown { .. })
        {
            let admitted = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    let reason = WireError::new(ErrorCode::Cancelled, "Host admission cancelled")
                        .with_cause(Some(HostCause::AdmissionCancelled));
                    return (Err(self.reject_before_admission(operation_id, &generation, &method, reason).await), vec![]);
                }
                admitted = tokio::time::timeout_at(deadline.into(), self.admission.lock()) => admitted,
            };
            match admitted {
                Ok(guard) => Some(guard),
                Err(_) => {
                    let reason = WireError::new(ErrorCode::Timeout, "Host admission deadline exceeded")
                        .with_cause(Some(HostCause::AdmissionTimeout));
                    return (Err(self.reject_before_admission(operation_id, &generation, &method, reason).await), vec![]);
                }
            }
        } else {
            None
        };
        let scope = match self.check_lease(&generation).await {
            Ok(scope) => scope,
            Err(error) => return (Err(error), vec![]),
        };
        if cancel.is_cancelled() || budget == 0 || Instant::now() >= deadline {
            let reason = WireError::new(ErrorCode::Cancelled, "Host operation cancelled before admission");
            return (Err(self.reject_before_admission(operation_id, &generation, &method, reason).await), vec![]);
        }
        if let Err(error) = self.policy.check(&method) {
            return (Err(self.reject_before_admission(operation_id, &generation, &method, error).await), vec![]);
        }
        let shell = matches!(
            &method,
            HostRequest::ProcessSpawn(_)
                | HostRequest::ShellLaunch(_)
                | HostRequest::ProcessWrite { .. }
                | HostRequest::ShellWrite { .. }
        );
        let digest = match payload_digest(&method) {
            Ok(digest) => digest,
            Err(error) => return (Err(error), vec![]),
        };
        if mutation {
            if operation_id.is_empty() || operation_id.len() > 256 {
                return (
                    Err(WireError::new(
                        ErrorCode::InvalidRequest,
                        "mutation needs bounded operation id",
                    )),
                    vec![],
                );
            }
            enum Admission {
                Admitted,
                Cached(Result<Value, WireError>),
                Reply(WireError),
            }
            let op_id = operation_id.clone();
            let op_scope = scope.clone();
            let op_digest = digest.clone();
            let op_consumption_key = consumption_key.clone();
            let mut guard = self.receipts.clone().lock_owned().await;
            let executing_snapshot = self
                .executing
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let (admission, _guard) = tokio::task::spawn_blocking(move || {
                let outcome = (|| {
                    if let Err(error) = guard.ready() {
                        return Admission::Reply(error);
                    }
                    if let Some(fence) = guard.fence(&op_id) {
                        if fence.scope != op_scope || fence.payload_digest != op_digest {
                            return Admission::Reply(WireError::new(
                                ErrorCode::OperationConflict,
                                "operation id reused with another payload or scope",
                            ));
                        }
                        let receipt = match guard.get(&op_id) {
                            Ok(Some(receipt)) => receipt,
                            Ok(None) => {
                                return Admission::Reply(WireError::new(
                                    ErrorCode::Io,
                                    "original receipt unavailable",
                                ));
                            }
                            Err(error) => return Admission::Reply(error),
                        };
                        return match receipt.state {
                            ReceiptState::Completed(result) => Admission::Cached(result),
                            ReceiptState::FailedUnknown { reason, .. } => {
                                Admission::Cached(Err(reason))
                            }
                            _ => Admission::Reply(WireError::new(
                                ErrorCode::OutcomeUnknown,
                                "operation needs reconciliation; replay prohibited",
                            )),
                        };
                    }
                    if guard.unresolved_fences().any(|receipt| {
                        receipt.phase.unresolved()
                            && match &receipt.consumption_key {
                                Some(key) => op_consumption_key.as_ref() == Some(key),
                                None => !executing_snapshot
                                    .get(&receipt.operation_id)
                                    .is_some_and(|raw_read| known_process_effect || *raw_read),
                            }
                    }) {
                        return Admission::Reply(
                            WireError::new(
                                ErrorCode::OutcomeUnknown,
                                "unresolved durable mutation fences new effects",
                            )
                            .with_cause(Some(HostCause::UnreconciledMutation)),
                        );
                    }
                    let receipt = OperationReceipt {
                        operation_id: op_id,
                        payload_digest: op_digest,
                        scope: op_scope,
                        state: ReceiptState::Intent,
                    };
                    if let Err(error) = guard.intent_scoped(&receipt, op_consumption_key) {
                        return Admission::Reply(error);
                    }
                    Admission::Admitted
                })();
                (outcome, guard)
            })
            .await
            .expect("receipt store blocking worker");
            match admission {
                Admission::Admitted => {
                    self.executing
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(operation_id.clone(), stream_read);
                }
                Admission::Cached(result) => return (result, vec![]),
                Admission::Reply(error) => return (Err(error), vec![]),
            }
        }
        let _effect = ActiveEffect {
            bridge: self,
            operation_id: &operation_id,
            active: mutation,
        };
        let ctx = OpContext {
            deadline: if stream_read { None } else { Some(deadline) },
            cancel: cancel.clone(),
            ..OpContext::default()
        };
        // Cancellation is signalled without dropping publication futures. NativeHost owns commit/compensation.
        let timer_cancel = cancel.clone();
        // A quiet raw pipe keeps exactly one pending bounded read. Its owner
        // cancels it on route loss; an RPC timer would turn silence into failure.
        let timer = (!stream_read).then(|| {
            tokio::spawn(async move {
                tokio::time::sleep_until(deadline.into()).await;
                timer_cancel.cancel();
            })
        });
        let start = method.is_start();
        #[cfg(feature = "test-support")]
        if mutation && let Some(counter) = self.test_effect_counter.lock().await.as_ref() {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let result = self.dispatch(method, &ctx, &scope, &generation, &operation_id).await;
        if let Some(timer) = timer {
            timer.abort();
        }
        if mutation {
            let unknown = result.as_ref().is_err_and(|error| {
                error.code == ErrorCode::Io
                    || error.code == ErrorCode::OutcomeUnknown
                    || (shell && matches!(error.code, ErrorCode::Cancelled | ErrorCode::Timeout)
                        && !matches!(error.cause, Some(HostCause::AdmissionCancelled | HostCause::AdmissionTimeout)))
            });
            let outcome_state = if unknown {
                Err(result.as_ref().err().cloned().unwrap_or_else(|| {
                    WireError::new(
                        ErrorCode::OutcomeUnknown,
                        "indeterminate: owner did not publish an outcome",
                    )
                }))
            } else {
                Ok(result
                    .as_ref()
                    .map(|(value, _)| value.clone())
                    .map_err(Clone::clone))
            };
            let op_id = operation_id.clone();
            let settle_res = self
                .with_receipts(move |records| {
                    let mut receipt = OperationReceipt {
                        operation_id: op_id,
                        payload_digest: digest,
                        scope,
                        state: ReceiptState::Intent,
                    };
                    match outcome_state {
                        Err(reason) => {
                            let feedback = unknown_outcome(&reason);
                            if records.save_unknown(&receipt, reason).is_err() {
                                return Err(WireError::new(
                                    ErrorCode::OutcomeUnknown,
                                    format!(
                                        "cannot persist original unknown reason; {}",
                                        feedback.message
                                    ),
                                ));
                            }
                            Err(feedback)
                        }
                        Ok(completed) => {
                            receipt.state = ReceiptState::Completed(completed);
                            if records.complete(&receipt).is_err() {
                                return Err(WireError::new(
                                    ErrorCode::OutcomeUnknown,
                                    "effect finished but durable completion failed",
                                ));
                            }
                            Ok(())
                        }
                    }
                })
                .await;
            if let Err(error) = settle_res {
                if start {
                    self.release_unpublished_start(&generation, &operation_id).await;
                }
                return (Err(error), vec![]);
            }
        }
        match result {
            Ok((value, chunks)) => (Ok(value), chunks),
            Err(error) => (Err(error), vec![]),
        }
    }
    async fn dispatch(
        &self,
        method: HostRequest,
        ctx: &OpContext,
        scope: &BindingScope,
        generation: &str,
        operation_id: &str,
    ) -> Result<(Value, Vec<HostFrame>), WireError> {
        let token = ctx.cancel.clone();
        let value = match method {
            HostRequest::CachePoint(request) => encoded(
                Host::cache_point(&self.host, request, token)
                    .await
                    .map_err(tool_error)?,
            )?,
            HostRequest::Read(request) => encoded(
                Host::read_text(&self.host, request, token)
                    .await
                    .map_err(tool_error)?,
            )?,
            HostRequest::Write(request) => encoded(
                Host::write(&self.host, request, token)
                    .await
                    .map_err(tool_error)?,
            )?,
            HostRequest::PreflightMutations { requests } => encoded(
                Host::preflight_mutations(&self.host, requests, token)
                    .await
                    .map_err(tool_error)?,
            )?,
            HostRequest::Mutate(request) => encoded(
                Host::mutate(&self.host, request, token)
                    .await
                    .map_err(tool_error)?,
            )?,
            HostRequest::Glob(request) => encoded(
                Host::glob(&self.host, request, token)
                    .await
                    .map_err(tool_error)?,
            )?,
            HostRequest::GlobIgnoreSnapshot => encoded(
                Host::glob_ignore_snapshot(&self.host, ctx)
                    .await
                    .map_err(tool_error)?,
            )?,
            HostRequest::GlobWithIgnoreRules { request, rules } => encoded(
                Host::glob_with_ignore_rules(&self.host, ctx, request, rules)
                    .await
                    .map_err(tool_error)?,
            )?,
            HostRequest::GlobIgnoredPaths => encoded(
                Host::glob_ignored_paths(&self.host, ctx)
                    .await
                    .map_err(tool_error)?,
            )?,
            HostRequest::GlobWithIgnoredPaths { request, paths } => encoded(
                Host::glob_with_ignored_paths(&self.host, ctx, request, paths)
                    .await
                    .map_err(tool_error)?,
            )?,
            HostRequest::Grep(request) => encoded(
                Host::grep(&self.host, request, token)
                    .await
                    .map_err(tool_error)?,
            )?,
            HostRequest::Normalize { path } => encoded(
                Host::normalize_resource(&self.host, path.into(), token)
                    .await
                    .map_err(tool_error)?,
            )?,
            HostRequest::ReadFile { path, max_bytes } => {
                return transfers::outgoing(
                    Host::read_file(
                        &self.host,
                        path.into(),
                        max_bytes as usize,
                        token,
                    )
                    .await
                    .map_err(tool_error)?,
                    "bytes",
                );
            }
            method @ (HostRequest::ProcessSpawn(_) | HostRequest::ShellLaunch(_)) => {
                encoded(self.start_owned_process(method, scope, generation, operation_id, ctx).await?)?
            }
            HostRequest::ProcessInventory => encoded(self.process_inventory(scope, generation).await)?,
            HostRequest::ProcessStatus { handle } => {
                let owned = self.owned_process(handle, scope, generation).await?;
                encoded(
                    self.host
                        .status(ctx, owned.handle)
                        .await
                        .map_err(host_error)?,
                )?
            }
            HostRequest::ProcessPid { handle } => {
                let owned = self.owned_process(handle, scope, generation).await?;
                encoded(self.host.pid(ctx, owned.handle).await.map_err(host_error)?)?
            }
            HostRequest::ProcessWait { handle } => {
                let owned = self.owned_process(handle, scope, generation).await?;
                encoded(
                    self.host
                        .wait(ctx, owned.handle)
                        .await
                        .map_err(host_error)?,
                )?
            }
            HostRequest::ProcessSignal { handle, signal } => {
                let owned = self.owned_process(handle, scope, generation).await?;
                self.host
                    .signal(ctx, owned.handle, signal)
                    .await
                    .map_err(host_error)?;
                Value::Null
            }
            HostRequest::ProcessKill { handle, force } => {
                let owned = self.owned_process(handle, scope, generation).await?;
                self.host
                    .kill_tree(ctx, owned.handle, force)
                    .await
                    .map_err(host_error)?;
                Value::Null
            }
            HostRequest::ProcessRelease { handle } => {
                self.release_owned_process(handle, scope, generation).await?;
                Value::Null
            }
            HostRequest::ProcessWrite { handle, data } => {
                if data.len() > MAX_CHUNK_BYTES {
                    return Err(WireError::new(
                        ErrorCode::Limit,
                        "process stdin chunk too large",
                    ));
                }
                let owned = self.owned_process(handle, scope, generation).await?;
                self.host
                    .write_stdin(ctx, owned.handle, data.into())
                    .await
                    .map_err(host_error)?;
                Value::Null
            }
            HostRequest::ProcessCloseStdin { handle } => {
                let owned = self.owned_process(handle, scope, generation).await?;
                self.host
                    .close_stdin(ctx, owned.handle)
                    .await
                    .map_err(host_error)?;
                Value::Null
            }
            HostRequest::ProcessResize { handle, rows, cols } => {
                let owned = self.owned_process(handle, scope, generation).await?;
                self.host
                    .resize_pty(ctx, owned.handle, rows, cols)
                    .await
                    .map_err(host_error)?;
                Value::Null
            }
            HostRequest::ProcessStreamOpen { handle, stderr } => {
                self.open_process_stream(handle, scope, generation, stderr).await?;
                Value::Null
            }
            HostRequest::ProcessStreamRead {
                handle,
                stderr,
                offset,
                max_bytes,
            } => encoded(
                self.read_process_stream(
                    handle,
                    scope,
                    generation,
                    crate::processes::ProcessStreamRead {
                        stderr,
                        offset,
                        max_bytes,
                    },
                    ctx,
                )
                .await?,
            )?,
            HostRequest::ShellCaptureStatus { handle } => {
                let owned = self.owned_process(handle, scope, generation).await?;
                encoded(
                    self.host
                        .capture_status(ctx, owned.handle)
                        .await
                        .map_err(host_error)?,
                )?
            }
            HostRequest::ShellRead { handle, from } => {
                let owned = self.owned_process(handle, scope, generation).await?;
                encoded(
                    ShellApi::read(&self.host, ctx, owned.handle, from)
                        .await
                        .map_err(host_error)?,
                )?
            }
            HostRequest::ShellDrain { handle, max_bytes } => {
                let owned = self.owned_process(handle, scope, generation).await?;
                encoded(
                    self.host
                        .drain(ctx, owned.handle, max_bytes as usize)
                        .await
                        .map_err(host_error)?,
                )?
            }
            HostRequest::ShellWrite { handle, data, eof } => {
                if data.len() > MAX_CHUNK_BYTES {
                    return Err(WireError::new(
                        ErrorCode::Limit,
                        "shell stdin chunk too large",
                    ));
                }
                let owned = self.owned_process(handle, scope, generation).await?;
                ShellApi::write(&self.host, ctx, owned.handle, data, eof)
                    .await
                    .map_err(host_error)?;
                Value::Null
            }
            HostRequest::Stat { path } => {
                let meta = FsApi::stat(&self.host, ctx, Path::new(&path))
                    .await
                    .map_err(host_error)?;
                let modified_ms = meta
                    .modified
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .and_then(|duration| u64::try_from(duration.as_millis()).ok());
                json!({
                    "kind": match meta.kind {
                        microcrab_host_api::filesystem::FileKind::File => "file",
                        microcrab_host_api::filesystem::FileKind::Directory => "directory",
                        microcrab_host_api::filesystem::FileKind::Symlink => "symlink",
                        _ => "other"
                    },
                    "size": meta.size.to_string(),
                    "modified_ms": modified_ms,
                })
            }
            HostRequest::FsList { path, options } => encoded(
                FsApi::list(&self.host, ctx, Path::new(&path), options)
                    .await
                    .map_err(host_error)?,
            )?,
            HostRequest::FsListStreamOpen {
                paths,
                options,
                batch_size,
            } => {
                let effective_batch = (batch_size as usize).clamp(1, 512);
                let stream_cancel = CancellationToken::new();
                let stream_ctx = OpContext {
                    cancel: stream_cancel.clone(),
                    ..lease_context(scope, ctx)
                };
                let path_bufs: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
                let mut stream = tokio::select! {
                    biased;
                    _ = ctx.cancel.cancelled() => {
                        stream_cancel.cancel();
                        return Err(WireError::new(ErrorCode::Cancelled, "Host operation cancelled"));
                    }
                    res = FsApi::list_stream(&self.host, &stream_ctx, path_bufs, options, effective_batch) => {
                        res.map_err(|err| {
                            stream_cancel.cancel();
                            host_error(err)
                        })?
                    }
                };
                let first = tokio::select! {
                    biased;
                    _ = ctx.cancel.cancelled() => {
                        stream_cancel.cancel();
                        return Err(WireError::new(ErrorCode::Cancelled, "Host operation cancelled"));
                    }
                    item = stream.next() => item,
                };
                let batch = match first {
                    None => ListStreamBatch {
                        handle: None,
                        entries: Vec::new(),
                        eof: true,
                    },
                    Some(Err(err)) => {
                        stream_cancel.cancel();
                        return Err(host_error(err));
                    }
                    Some(Ok(mut entries)) => {
                        let eof = if entries.len() < effective_batch {
                            match stream.next().await {
                                None => true,
                                Some(Ok(more)) if more.is_empty() => true,
                                Some(Ok(mut more)) => {
                                    entries.append(&mut more);
                                    false
                                }
                                Some(Err(err)) => {
                                    stream_cancel.cancel();
                                    return Err(host_error(err));
                                }
                            }
                        } else {
                            false
                        };
                        if eof {
                            ListStreamBatch {
                                handle: None,
                                entries,
                                eof: true,
                            }
                        } else {
                            let handle = self.handles.insert_list_stream(
                                stream,
                                stream_cancel,
                                scope,
                                generation,
                            )?;
                            ListStreamBatch {
                                handle: Some(handle),
                                entries,
                                eof: false,
                            }
                        }
                    }
                };
                encoded(batch)?
            }
            HostRequest::FsListStreamRead {
                handle,
                max_entries: _,
            } => {
                let active = self.handles.get_list_stream(handle, scope, generation)?;
                let mut stream = active.stream.lock().await;
                let item = tokio::select! {
                    biased;
                    _ = ctx.cancel.cancelled() => {
                        active.cancel.cancel();
                        drop(stream);
                        let _ = self.handles.remove_list_stream(handle, scope, generation);
                        return Err(WireError::new(ErrorCode::Cancelled, "Host operation cancelled"));
                    }
                    next = stream.next() => next,
                };
                let batch = match item {
                    None => {
                        drop(stream);
                        let _ = self.handles.remove_list_stream(handle, scope, generation);
                        ListStreamBatch {
                            handle: None,
                            entries: Vec::new(),
                            eof: true,
                        }
                    }
                    Some(Err(err)) => {
                        active.cancel.cancel();
                        drop(stream);
                        let _ = self.handles.remove_list_stream(handle, scope, generation);
                        return Err(host_error(err));
                    }
                    Some(Ok(entries)) => ListStreamBatch {
                        handle: Some(handle),
                        entries,
                        eof: false,
                    },
                };
                encoded(batch)?
            }
            HostRequest::FsListStreamClose { handle } => {
                if let Ok(active) = self.handles.remove_list_stream(handle, scope, generation) {
                    active.cancel.cancel();
                }
                Value::Null
            }
            HostRequest::FsOpen { path, options } => {
                let lease_ctx = lease_context(scope, ctx);
                let handle = FsApi::open(&self.host, &lease_ctx, Path::new(&path), options)
                    .await
                    .map_err(host_error)?;
                self.handles.insert_file(handle, scope, generation);
                encoded(handle)?
            }
            HostRequest::FsRead {
                handle,
                offset,
                len,
            } => {
                self.handles.check_file(handle, scope, generation)?;
                let lease_ctx = lease_context(scope, ctx);
                let bytes = FsApi::read(&self.host, &lease_ctx, handle, offset, len as usize)
                    .await
                    .map_err(host_error)?;
                encoded(FsBytesReply {
                    data: bytes.to_vec(),
                })?
            }
            HostRequest::FsWrite {
                handle,
                offset,
                data,
            } => {
                self.handles.check_file(handle, scope, generation)?;
                let lease_ctx = lease_context(scope, ctx);
                let written = FsApi::write(&self.host, &lease_ctx, handle, offset, data.into())
                    .await
                    .map_err(host_error)?;
                let written = u32::try_from(written)
                    .map_err(|_| WireError::new(ErrorCode::Limit, "write byte count exceeds u32"))?;
                encoded(written)?
            }
            HostRequest::FsFsync { handle } => {
                self.handles.check_file(handle, scope, generation)?;
                let lease_ctx = lease_context(scope, ctx);
                FsApi::fsync(&self.host, &lease_ctx, handle)
                    .await
                    .map_err(host_error)?;
                Value::Null
            }
            HostRequest::FsClose { handle } => {
                self.handles.remove_file(handle, scope, generation)?;
                let lease_ctx = lease_context(scope, ctx);
                FsApi::close(&self.host, &lease_ctx, handle)
                    .await
                    .map_err(host_error)?;
                Value::Null
            }
            HostRequest::FsMkdir { path, recursive } => {
                FsApi::mkdir(&self.host, ctx, Path::new(&path), recursive)
                    .await
                    .map_err(host_error)?;
                Value::Null
            }
            HostRequest::FsRename { from, to } => {
                FsApi::rename(&self.host, ctx, Path::new(&from), Path::new(&to))
                    .await
                    .map_err(host_error)?;
                Value::Null
            }
            HostRequest::FsRemove { path, recursive } => {
                FsApi::remove(&self.host, ctx, Path::new(&path), recursive)
                    .await
                    .map_err(host_error)?;
                Value::Null
            }
            HostRequest::FsCreateTemp { dir } => {
                let lease_ctx = lease_context(scope, ctx);
                let (path, handle) = FsApi::create_temp(&self.host, &lease_ctx, Path::new(&dir))
                    .await
                    .map_err(host_error)?;
                let path = path
                    .to_str()
                    .ok_or_else(|| WireError::new(ErrorCode::Io, "temp path is not UTF-8"))?
                    .to_owned();
                self.handles.insert_file(handle, scope, generation);
                encoded(FsTempReply { path, handle })?
            }
            HostRequest::FsAtomicWrite { path, data } => {
                FsApi::atomic_write(&self.host, ctx, Path::new(&path), data.into())
                    .await
                    .map_err(host_error)?;
                Value::Null
            }
            HostRequest::NetResolve { host } => encoded(
                NetApi::resolve(&self.host, ctx, &host)
                    .await
                    .map_err(host_error)?,
            )?,
            HostRequest::NetConnectTcp { address } => {
                let lease_ctx = lease_context(scope, ctx);
                let handle = NetApi::connect_tcp(&self.host, &lease_ctx, address)
                    .await
                    .map_err(host_error)?;
                self.handles.insert_socket(handle, scope, generation);
                encoded(handle)?
            }
            HostRequest::NetListenTcp { address } => {
                let lease_ctx = lease_context(scope, ctx);
                let handle = NetApi::listen_tcp(&self.host, &lease_ctx, address)
                    .await
                    .map_err(host_error)?;
                self.handles.insert_listener(handle, scope, generation);
                encoded(handle)?
            }
            HostRequest::NetAccept { listener } => {
                self.handles.check_listener(listener, scope, generation)?;
                let lease_ctx = lease_context(scope, ctx);
                let (handle, peer) = NetApi::accept(&self.host, &lease_ctx, listener)
                    .await
                    .map_err(host_error)?;
                self.handles.insert_socket(handle, scope, generation);
                encoded(NetAcceptReply { handle, peer })?
            }
            HostRequest::NetRead { socket, max_bytes } => {
                self.handles.check_socket(socket, scope, generation)?;
                let lease_ctx = lease_context(scope, ctx);
                let bytes = NetApi::read(&self.host, &lease_ctx, socket, max_bytes as usize)
                    .await
                    .map_err(host_error)?;
                encoded(NetBytesReply {
                    data: bytes.to_vec(),
                })?
            }
            HostRequest::NetWrite { socket, data } => {
                self.handles.check_socket(socket, scope, generation)?;
                let lease_ctx = lease_context(scope, ctx);
                let written = NetApi::write(&self.host, &lease_ctx, socket, data.into())
                    .await
                    .map_err(host_error)?;
                let written = u32::try_from(written)
                    .map_err(|_| WireError::new(ErrorCode::Limit, "write byte count exceeds u32"))?;
                encoded(written)?
            }
            HostRequest::NetCloseSocket { socket } => {
                self.handles.remove_socket(socket, scope, generation)?;
                let lease_ctx = lease_context(scope, ctx);
                NetApi::close_socket(&self.host, &lease_ctx, socket)
                    .await
                    .map_err(host_error)?;
                Value::Null
            }
            HostRequest::NetCloseListener { listener } => {
                self.handles.remove_listener(listener, scope, generation)?;
                let lease_ctx = lease_context(scope, ctx);
                NetApi::close_listener(&self.host, &lease_ctx, listener)
                    .await
                    .map_err(host_error)?;
                Value::Null
            }
            HostRequest::NetBindUdp { address } => {
                let lease_ctx = lease_context(scope, ctx);
                let handle = NetApi::bind_udp(&self.host, &lease_ctx, address)
                    .await
                    .map_err(host_error)?;
                self.handles.insert_udp(handle, scope, generation);
                encoded(handle)?
            }
            HostRequest::NetSendTo {
                socket,
                address,
                data,
            } => {
                self.handles.check_udp(socket, scope, generation)?;
                let lease_ctx = lease_context(scope, ctx);
                let written = NetApi::send_to(&self.host, &lease_ctx, socket, address, data.into())
                    .await
                    .map_err(host_error)?;
                let written = u32::try_from(written)
                    .map_err(|_| WireError::new(ErrorCode::Limit, "write byte count exceeds u32"))?;
                encoded(written)?
            }
            HostRequest::NetRecvFrom { socket, max_bytes } => {
                self.handles.check_udp(socket, scope, generation)?;
                let lease_ctx = lease_context(scope, ctx);
                let dgram = NetApi::recv_from(&self.host, &lease_ctx, socket, max_bytes as usize)
                    .await
                    .map_err(host_error)?;
                encoded(NetDatagramReply {
                    addr: dgram.addr,
                    data: dgram.data.to_vec(),
                })?
            }
            HostRequest::NetCloseUdp { socket } => {
                self.handles.remove_udp(socket, scope, generation)?;
                let lease_ctx = lease_context(scope, ctx);
                NetApi::close_udp(&self.host, &lease_ctx, socket)
                    .await
                    .map_err(host_error)?;
                Value::Null
            }
            HostRequest::SettleUnknown {
                operation_id,
                payload_digest,
                scope: original_scope,
            } => {
                if original_scope != *scope || operation_id.is_empty() || operation_id.len() > 256 {
                    return Err(WireError::new(
                        ErrorCode::OperationConflict,
                        "settlement scope mismatch",
                    ));
                }
                // Process controls bypass the ordinary admission mutex. Their
                // intent and executing marker are published under this lock.
                let mut records = self.receipts.clone().lock_owned().await;
                if self
                    .executing
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains_key(&operation_id)
                {
                    return Err(WireError::new(
                        ErrorCode::OutcomeUnknown,
                        "original job operation is still owned",
                    ));
                }
                if payload_digest.len() != 64
                    || !payload_digest.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(WireError::new(
                        ErrorCode::InvalidRequest,
                        "invalid original payload digest",
                    ));
                }
                let receipt = tokio::task::spawn_blocking(move || {
                        records.ready()?;
                        let missing = records.fence(&operation_id).is_none();
                        if missing {
                            let intent = OperationReceipt {
                                operation_id: operation_id.clone(),
                                payload_digest: payload_digest.clone(),
                                scope: original_scope.clone(),
                                state: ReceiptState::Intent,
                            };
                            // Authenticated server owns the immutable original payload. A missing
                            // local intent is recorded only as failed, never executed or successful.
                            records.intent(&intent)?;
                        }
                        let mut receipt = records.get(&operation_id)?.ok_or_else(|| {
                            WireError::new(ErrorCode::Io, "original receipt unavailable")
                        })?;
                        if receipt.scope != original_scope
                            || receipt.payload_digest != payload_digest
                        {
                            return Err(WireError::new(
                                ErrorCode::OperationConflict,
                                "settlement payload or scope mismatch",
                            ));
                        }
                        if matches!(
                            receipt.state,
                            ReceiptState::Intent | ReceiptState::Indeterminate
                        ) {
                            let fallback = if missing {
                                "receipt_missing: original durable receipt unavailable; effects may have occurred"
                            } else {
                                "indeterminate: original operation has no durable outcome; effects may have occurred"
                            };
                            let reason = records
                                .unknown_reason(&receipt)?
                                .unwrap_or_else(|| WireError::new(ErrorCode::OutcomeUnknown, fallback));
                            records.save_unknown(&receipt, reason.clone())?;
                            receipt.state = ReceiptState::FailedUnknown {
                                reason,
                                effects_may_have_occurred: true,
                            };
                            records.settle(&receipt)?;
                        }
                        Ok::<_, WireError>(receipt)
                    })
                    .await
                    .map_err(|_| WireError::new(ErrorCode::Io, "Host settlement worker stopped"))??;
                encoded(receipt)?
            }
            HostRequest::Recovery => {
                let target_scope = scope.clone();
                let recovered = self
                    .with_receipts(move |records| {
                        records.ready()?;
                        let ids = records
                            .non_done_fences()
                            .filter(|fence| {
                                fence.scope == target_scope && fence.phase != receipts::Phase::Done
                            })
                            .map(|fence| fence.operation_id.clone())
                            .collect::<Vec<_>>();
                        let mut recovered = Vec::with_capacity(ids.len());
                        for id in ids {
                            recovered.push(records.get(&id)?.ok_or_else(|| {
                                WireError::new(ErrorCode::Io, "recovery receipt unavailable")
                            })?);
                        }
                        Ok::<_, WireError>(recovered)
                    })
                    .await?;
                encoded(recovered)?
            }
            HostRequest::WebTransport(_) | HostRequest::Unsupported { .. } => {
                return Err(WireError::new(
                    ErrorCode::Unsupported,
                    "requested owner is not implemented by filesystem bridge",
                ));
            }
        };
        let bytes = serde_json::to_vec(&value)
            .map_err(|_| WireError::new(ErrorCode::Io, "cannot encode result"))?;
        if bytes.len() > MAX_FRAME_BYTES / 2 {
            transfers::outgoing(bytes, "json")
        } else {
            Ok((value, vec![]))
        }
    }
}

#[cfg(test)]
mod failure_cause_tests {
    use super::*;
    #[test]
    fn bridge_preserves_closed_facts_separately_from_private_feedback() {
        for error in [
            ToolError::PathOutsideRoot,
            ToolError::CwdOutsideRoot,
            ToolError::FileLimit,
            ToolError::OutputLimit,
            ToolError::Timeout,
            ToolError::OperationDeadline,
            ToolError::WorkspaceConflict,
            ToolError::FileConflict,
            ToolError::invalid_request("path must be Unicode"),
            ToolError::unsupported("read"),
        ] {
            let expected = error.public_reason().map(str::to_owned);
            let wire = tool_error(error);
            let wire: WireError =
                serde_json::from_value(serde_json::to_value(wire).unwrap()).unwrap();
            assert_eq!(
                wire.cause.map(HostCause::public_reason),
                expected.as_deref()
            );
        }
        let wire = tool_error(ToolError::InvalidRequest("private-host-secret".into()));
        assert_eq!(wire.cause, None);
        assert!(wire.message.contains("private-host-secret"));
        let wire = host_error(
            microcrab_host_api::HostError::new(
                microcrab_host_api::ErrorCategory::Io,
                "private-host-secret",
            )
            .with_public_reason("filesystem worker failed"),
        );
        assert_eq!(
            wire.cause.unwrap().public_reason(),
            "filesystem worker failed"
        );
    }
}
