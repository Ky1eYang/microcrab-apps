//! One authenticated controller shared by the WebSocket relay and gRPC direct carrier.
//!
//! The WebSocket path has a single writer, so control frames stay ahead of chunks and
//! a multi-chunk transfer is paced. gRPC gives each admitted Execute its own stream;
//! HTTP/2 flow control replaces that pace. Admission, cancellation, receipt lookup and
//! lease ownership stay here. Neither carrier replays a request or refunds process capacity.
mod file_read;
#[path = "scoped_browser.rs"]
mod scoped_browser;

use crate::diagnostics;
use microcrab_host_api::web_transport::WebTransportError;
use microcrab_host_protocol::{
    BridgeDiagnosticPhase, ErrorCode, FILE_READ_V1, HostFrame, HostRequest, MAX_PENDING_REQUESTS,
    NativeControlFeatures, WEB_TRANSPORT_V1, WebTransportFeatures, WebTransportRequest, WireError,
    file_read_v1_negotiated, web_transport_v1_negotiated,
};
pub(crate) use scoped_browser::ScopedBrowser;
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, Semaphore, mpsc},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

#[derive(Clone)]
struct PendingOperation {
    cancellation: CancellationToken,
    operation_id: String,
    method: &'static str,
}

pub(crate) enum ControlDecision {
    Continue,
    Stop(&'static str),
}

enum ReplySink {
    /// Control replies and chunked transfers share the carrier writer.
    Shared,
    /// One gRPC Execute stream owns this call's response and chunks.
    Direct(mpsc::Sender<HostFrame>),
}

pub(crate) struct Live {
    bridge: Arc<crate::Bridge>,
    generation: String,
    pending: Arc<Mutex<HashMap<String, PendingOperation>>>,
    permits: Arc<Semaphore>,
    control_permits: Arc<Semaphore>,
    control: mpsc::Sender<HostFrame>,
    chunks: mpsc::Sender<HostFrame>,
    diagnostics: mpsc::Sender<HostFrame>,
    /// WebSocket-only. gRPC streams do not share a chunk writer.
    pace_chunks: bool,
    /// Versioned route extension acknowledged on authenticated gRPC Control only.
    glob_ignore: bool,
    glob_paths: bool,
    stopping: CancellationToken,
    browser: Option<ScopedBrowser>,
    lease: CancellationToken,
    file_reads: Option<file_read::Reads>,
}

pub(crate) struct ControlFeatures {
    lease: CancellationToken,
    browser: Option<ScopedBrowser>,
    file_read: bool,
}

/// Use only after Pair/Resume succeeds on this exact carrier. Feature
/// acknowledgments require a token-authenticated Project lease.
pub(crate) async fn negotiate_control(
    bridge: &crate::Bridge,
    generation: &str,
    offer: NativeControlFeatures,
) -> Result<(NativeControlFeatures, ControlFeatures), WireError> {
    let auth = bridge.authority.lock().await;
    let binding = auth.check_lease(generation)?;
    let lease = auth.lease_stop.clone();
    let project = auth.pairing_mode.requires_token() && binding.is_project() && binding.valid();
    let browser = (project
        && web_transport_v1_negotiated(offer.web_transport.version, Some(WEB_TRANSPORT_V1)))
    .then(|| ScopedBrowser::new(binding.clone(), lease.clone(), offer.web_transport.ws_pull));
    let file_read = project && file_read_v1_negotiated(offer.file_read_version, Some(FILE_READ_V1));
    let ack = NativeControlFeatures {
        web_transport: browser
            .as_ref()
            .map_or_else(WebTransportFeatures::default, |_| WebTransportFeatures {
                version: Some(WEB_TRANSPORT_V1),
                ws_pull: offer.web_transport.ws_pull,
            }),
        file_read_version: file_read.then_some(FILE_READ_V1),
    };
    Ok((
        ack,
        ControlFeatures {
            lease,
            browser,
            file_read,
        },
    ))
}

impl Live {
    pub(crate) fn new(
        bridge: Arc<crate::Bridge>,
        generation: String,
        control: mpsc::Sender<HostFrame>,
        chunks: mpsc::Sender<HostFrame>,
        diagnostics: mpsc::Sender<HostFrame>,
        pace_chunks: bool,
        (glob_ignore, glob_paths, features): (bool, bool, ControlFeatures),
    ) -> Arc<Self> {
        let live = Arc::new(Self {
            bridge,
            generation,
            pending: Arc::new(Mutex::new(HashMap::new())),
            permits: Arc::new(Semaphore::new(MAX_PENDING_REQUESTS)),
            control_permits: Arc::new(Semaphore::new(8)),
            control,
            chunks,
            diagnostics,
            pace_chunks,
            glob_ignore,
            glob_paths,
            stopping: CancellationToken::new(),
            browser: features.browser,
            lease: features.lease,
            file_reads: features.file_read.then(file_read::Reads::default),
        });
        if features.file_read {
            live.watch_file_read_lease();
        }
        live
    }

    pub(crate) fn watch_processes(self: &Arc<Self>) -> JoinHandle<()> {
        let live = Arc::clone(self);
        let mut process_changes = live.bridge.processes.changed.subscribe();
        process_changes.mark_changed();
        tokio::spawn(async move {
            while process_changes.changed().await.is_ok() {
                let Ok(scope) = live.bridge.check_lease(&live.generation).await else {
                    break;
                };
                for (handle, revision) in live.bridge.process_revisions(&scope, &live.generation).await {
                    if live
                        .control
                        .send(HostFrame::ProcessChanged {
                            lease_generation: live.generation.clone(),
                            handle,
                            revision,
                        })
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }
        })
    }

    pub(crate) async fn lease_ok(&self) -> bool {
        !self.stopping.is_cancelled() && self.bridge.check_lease(&self.generation).await.is_ok()
    }

    pub(crate) async fn route_stopped(&self) {
        tokio::select! {
            _ = self.lease.cancelled() => (),
            _ = self.stopping.cancelled() => (),
        }
    }

    #[cfg(feature = "grpc")]
    pub(super) async fn can_negotiate_private_files(&self) -> bool {
        use microcrab_host_api::Host;
        let requires_token = self
            .bridge
            .authority
            .lock()
            .await
            .pairing_mode
            .requires_token();
        requires_token && self.bridge.host.supports_private_file_read() && self.lease_ok().await
    }

    #[cfg(feature = "grpc")]
    pub(super) fn private_file_binding(&self) -> (&Arc<crate::Bridge>, &str) {
        (&self.bridge, &self.generation)
    }

    /// WebSocket carries both control and request frames on its one socket.
    pub(crate) async fn on_control(self: &Arc<Self>, frame: HostFrame) -> ControlDecision {
        self.dispatch(frame, true).await
    }

    /// gRPC operations belong to Execute, leaving Control available for ownership,
    /// cancellation and receipt queries even while an operation is blocked.
    #[cfg(feature = "grpc")]
    pub(crate) async fn on_grpc_control(self: &Arc<Self>, frame: HostFrame) -> ControlDecision {
        self.dispatch(frame, false).await
    }

    pub(crate) async fn on_execute(
        self: &Arc<Self>,
        frame: HostFrame,
        replies: mpsc::Sender<HostFrame>,
    ) -> ControlDecision {
        let HostFrame::Request { .. } = &frame else {
            return ControlDecision::Stop("execute_requires_request");
        };
        self.dispatch_request(frame, ReplySink::Direct(replies))
            .await
    }

    async fn dispatch(
        self: &Arc<Self>,
        frame: HostFrame,
        inline_requests: bool,
    ) -> ControlDecision {
        if !self.lease_ok().await {
            return ControlDecision::Stop("lease_expired_or_replaced");
        }
        let generation = self.generation.clone();
        match frame {
            HostFrame::Ping { lease_generation } if lease_generation == generation => {
                // The authenticated controller owns the exact scoped lease.
                let mut auth = self.bridge.authority.lock().await;
                if auth.check_lease(&generation).is_err() {
                    return ControlDecision::Stop("control_route_stopped");
                }
                auth.lease_deadline = std::time::Instant::now() + Duration::from_secs(15);
                drop(auth);
                if self
                    .control
                    .try_send(HostFrame::Pong {
                        lease_generation: generation.clone(),
                    })
                    .is_err()
                {
                    return ControlDecision::Stop("control_route_stopped");
                }
                ControlDecision::Continue
            }
            HostFrame::FileReadRequest {
                read_id,
                lease_generation,
                request,
            } if lease_generation == generation => self.on_file_read(read_id, request).await,
            HostFrame::Request { .. } if !inline_requests => {
                ControlDecision::Stop("request_on_control_stream")
            }
            HostFrame::Request {
                request_id,
                operation_id,
                lease_generation,
                remaining_budget_ms,
                method,
            } if lease_generation == generation => {
                self.admit(
                    request_id,
                    operation_id,
                    lease_generation,
                    remaining_budget_ms,
                    method,
                    ReplySink::Shared,
                )
                .await
            }
            HostFrame::Cancel {
                request_id,
                lease_generation,
            } if lease_generation == generation => {
                let witness = self.pending.lock().await.get(&request_id).cloned();
                if let Some(pending) = witness {
                    pending.cancellation.cancel();
                    if pending.method == "web_transport" {
                        return ControlDecision::Continue;
                    }
                    let mut event = diagnostics::event(
                        &self.bridge,
                        &generation,
                        BridgeDiagnosticPhase::CancelReceived,
                    );
                    event.request_id = Some(request_id);
                    event.operation_id = Some(pending.operation_id.clone());
                    event.method = Some(pending.method.into());
                    diagnostics::emit(&self.diagnostics, event);
                }
                ControlDecision::Continue
            }
            HostFrame::Status {
                request_id,
                operation_id,
                lease_generation,
            } if lease_generation == generation => {
                let scope = match self.bridge.check_lease(&generation).await {
                    Ok(scope) => scope,
                    Err(_) => return ControlDecision::Stop("lease_expired_or_replaced"),
                };
                let receipts = self.bridge.receipts.clone();
                let receipt = {
                    let mut guard = receipts.lock_owned().await;
                    tokio::task::spawn_blocking(move || {
                        if guard
                            .fence(&operation_id)
                            .is_some_and(|fence| fence.scope == scope)
                        {
                            guard.get(&operation_id).map_err(|_| ())
                        } else {
                            Ok(None)
                        }
                    })
                    .await
                    .map_err(|_| ())
                    .and_then(|res| res)
                };
                let Ok(receipt) = receipt else {
                    return ControlDecision::Stop("control_route_stopped");
                };
                if self
                    .control
                    .try_send(HostFrame::Receipt {
                        request_id,
                        receipt,
                    })
                    .is_err()
                {
                    return ControlDecision::Stop("control_route_stopped");
                }
                ControlDecision::Continue
            }
            HostFrame::Detach { lease_generation } if lease_generation == generation => {
                let mut auth = self.bridge.authority.lock().await;
                if auth.generation.to_string() == generation {
                    if auth.pairing_mode.requires_token() {
                        auth.credential = None;
                    }
                    auth.lease_deadline = std::time::Instant::now();
                    auth.lease_stop.cancel();
                    #[cfg(feature = "grpc")]
                    auth.private_file_stop.cancel();
                }
                drop(auth);
                self.bridge.handles.release_generation(&self.bridge.host, &generation).await;
                ControlDecision::Stop("detach")
            }
            _ => ControlDecision::Stop("control_route_stopped"),
        }
    }

    async fn dispatch_request(
        self: &Arc<Self>,
        frame: HostFrame,
        sink: ReplySink,
    ) -> ControlDecision {
        if !self.lease_ok().await {
            return ControlDecision::Stop("lease_expired_or_replaced");
        }
        let HostFrame::Request {
            request_id,
            operation_id,
            lease_generation,
            remaining_budget_ms,
            method,
        } = frame
        else {
            return ControlDecision::Stop("execute_requires_request");
        };
        if lease_generation != self.generation {
            return ControlDecision::Stop("control_route_stopped");
        }
        self.admit(
            request_id,
            operation_id,
            lease_generation,
            remaining_budget_ms,
            method,
            sink,
        )
        .await
    }

    async fn admit(
        self: &Arc<Self>,
        request_id: String,
        operation_id: String,
        lease_generation: String,
        remaining_budget_ms: u32,
        method: HostRequest,
        sink: ReplySink,
    ) -> ControlDecision {
        if request_id.is_empty() || request_id.len() > 256 {
            return ControlDecision::Stop("invalid_request");
        }
        if let HostRequest::WebTransport(method) = method {
            return self
                .admit_browser(request_id, operation_id, remaining_budget_ms, method, sink)
                .await;
        }
        let glob_negotiated = match &method {
            HostRequest::GlobIgnoreSnapshot | HostRequest::GlobWithIgnoreRules { .. } => {
                self.glob_ignore
            }
            HostRequest::GlobIgnoredPaths | HostRequest::GlobWithIgnoredPaths { .. } => {
                self.glob_paths
            }
            _ => true,
        };
        if !glob_negotiated {
            let reply = HostFrame::Response {
                request_id,
                operation_id,
                result: Err(WireError::new(
                    ErrorCode::Unsupported,
                    "glob ignore operations require negotiated gRPC Control support",
                )),
            };
            let queued = match &sink {
                ReplySink::Shared => self.control.try_send(reply).is_ok(),
                ReplySink::Direct(replies) => replies.try_send(reply).is_ok(),
            };
            return if queued {
                ControlDecision::Continue
            } else {
                ControlDecision::Stop("control_route_stopped")
            };
        }
        let admission = if method.is_control() {
            self.control_permits.clone()
        } else {
            self.permits.clone()
        };
        let cancel = CancellationToken::new();
        {
            let mut map = self.pending.lock().await;
            if map.contains_key(&request_id) {
                return ControlDecision::Stop("duplicate_request");
            }
            map.insert(
                request_id.clone(),
                PendingOperation {
                    cancellation: cancel.clone(),
                    operation_id: operation_id.clone(),
                    method: method.method_name(),
                },
            );
        }
        let live = Arc::clone(self);
        let method_name = method.method_name();
        let mutation = method.is_mutation();
        tracing::info!(
            request_id = %diagnostics::safe_id(&request_id),
            operation_id = %diagnostics::safe_id(&operation_id),
            lease_generation = %lease_generation,
            bridge_instance_id = %self.bridge.descriptor.bridge_instance_id,
            method = method_name,
            mutation,
            "Host operation admitted"
        );
        tokio::spawn(async move {
            let permit = tokio::select! {
                biased;
                _ = cancel.cancelled() => None,
                res = admission.acquire_owned() => res.ok(),
            };
            let Some(_permit) = permit else {
                let code = if cancel.is_cancelled() {
                    ErrorCode::Cancelled
                } else {
                    ErrorCode::Disconnected
                };
                let mut error = WireError::new(code, "Host operation cancelled before execution");
                if error.code == ErrorCode::Cancelled {
                    error = live.bridge.reject_before_admission(
                        operation_id.clone(), &lease_generation, &method, error,
                    ).await;
                }
                let _ = live
                    .send_control(
                        &sink,
                        HostFrame::Response {
                            request_id: request_id.clone(),
                            operation_id,
                            result: Err(error),
                        },
                    )
                    .await;
                live.pending.lock().await.remove(&request_id);
                return;
            };
            let started = std::time::Instant::now();
            let budget = remaining_budget_ms
                .saturating_sub(started.elapsed().as_millis().min(u128::from(u32::MAX)) as u32);
            let span = tracing::info_span!(
                "bridge_operation",
                request_id = %diagnostics::safe_id(&request_id),
                operation_id = %diagnostics::safe_id(&operation_id),
                lease_generation = %lease_generation,
                bridge_instance_id = %live.bridge.descriptor.bridge_instance_id,
                method = method_name
            );
            let (result, chunks) = live
                .bridge
                .execute(
                    operation_id.clone(),
                    lease_generation.clone(),
                    budget,
                    method,
                    cancel.clone(),
                )
                .instrument(span)
                .await;
            let elapsed_ms = started.elapsed().as_millis() as u64;
            match &result {
                Ok(_) => tracing::info!(
                    request_id = %diagnostics::safe_id(&request_id),
                    operation_id = %diagnostics::safe_id(&operation_id),
                    lease_generation = %lease_generation,
                    method = method_name,
                    elapsed_ms,
                    outgoing_chunks = chunks.len(),
                    "Host operation completed"
                ),
                Err(error) => {
                    let mut event = diagnostics::event(
                        &live.bridge,
                        &lease_generation,
                        BridgeDiagnosticPhase::OperationFailed,
                    );
                    event.request_id = Some(request_id.clone());
                    event.operation_id = Some(operation_id.clone());
                    event.method = Some(method_name.into());
                    event.error_code = Some(error.code.clone());
                    event.elapsed_ms = Some(elapsed_ms);
                    diagnostics::emit(&live.diagnostics, event);
                    tracing::warn!(
                        request_id = %diagnostics::safe_id(&request_id),
                        operation_id = %diagnostics::safe_id(&operation_id),
                        lease_generation = %lease_generation,
                        method = method_name,
                        elapsed_ms,
                        error_code = ?error.code,
                        caller_cancelled = cancel.is_cancelled(),
                        "Host operation failed"
                    );
                }
            }
            // A direct Execute stream orders its own response and chunks. The shared
            // WebSocket writer still serializes one transfer through EOF so a later
            // declaration cannot overtake it. Effects have already settled here.
            let paced = live.pace_chunks && matches!(sink, ReplySink::Shared);
            if paced && !chunks.is_empty() {
                let remaining = remaining_budget_ms
                    .saturating_sub(started.elapsed().as_millis().min(u128::from(u32::MAX)) as u32);
                let egress = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => None,
                    result = tokio::time::timeout(
                        Duration::from_millis(u64::from(remaining.min(30000))),
                        live.bridge.egress.lock(),
                    ) => result.ok(),
                };
                let Some(_guard) = egress else {
                    let code = if mutation {
                        ErrorCode::OutcomeUnknown
                    } else if cancel.is_cancelled() {
                        ErrorCode::Cancelled
                    } else {
                        ErrorCode::Timeout
                    };
                    let _sent = live
                        .send_control(
                            &sink,
                            HostFrame::Response {
                                request_id: request_id.clone(),
                                operation_id,
                                result: Err(WireError::new(code, "Host result admission stopped")),
                            },
                        )
                        .await;
                    live.pending.lock().await.remove(&request_id);
                    return;
                };
                let response = HostFrame::Response {
                    request_id: request_id.clone(),
                    operation_id,
                    result,
                };
                if live.send_chunks(&sink, response).await {
                    let multiple = chunks.len() > 1;
                    for chunk in chunks {
                        let sent = tokio::select! {
                            biased;
                            _ = cancel.cancelled() => false,
                            result = live.send_chunks(&sink, chunk) => result,
                        };
                        if !sent {
                            break;
                        }
                        if multiple {
                            tokio::time::sleep(Duration::from_millis(2)).await;
                        }
                    }
                }
            } else {
                let response = HostFrame::Response {
                    request_id: request_id.clone(),
                    operation_id,
                    result,
                };
                let sent = if chunks.is_empty() {
                    live.send_control(&sink, response).await
                } else {
                    live.send_chunks(&sink, response).await
                };
                if sent {
                    for chunk in chunks {
                        let sent = tokio::select! {
                            biased;
                            _ = cancel.cancelled() => false,
                            result = live.send_chunks(&sink, chunk) => result,
                        };
                        if !sent {
                            break;
                        }
                    }
                }
            }
            live.pending.lock().await.remove(&request_id);
        });
        ControlDecision::Continue
    }

    async fn admit_browser(
        self: &Arc<Self>,
        request_id: String,
        operation_id: String,
        budget_ms: u32,
        request: WebTransportRequest,
        sink: ReplySink,
    ) -> ControlDecision {
        let terminal = |code: WebTransportError| HostFrame::Response {
            request_id: request_id.clone(),
            operation_id: operation_id.clone(),
            result: Err(code.into()),
        };
        let reply = |frame| match &sink {
            ReplySink::Shared => self.control.try_send(frame).is_ok(),
            ReplySink::Direct(replies) => replies.try_send(frame).is_ok(),
        };
        if self.browser.as_ref().is_none_or(|browser| {
            matches!(request, WebTransportRequest::WsPull { .. }) && !browser.supports_pull()
        }) {
            return if reply(terminal(WebTransportError::Unsupported)) {
                ControlDecision::Continue
            } else {
                ControlDecision::Stop("control_route_stopped")
            };
        }
        let admission = match request {
            WebTransportRequest::WsClose { .. } | WebTransportRequest::ReleaseScope { .. } => {
                self.control_permits.clone()
            }
            _ => self.permits.clone(),
        };
        let cancel = self.stopping.child_token();
        {
            let mut pending = self.pending.lock().await;
            if cancel.is_cancelled() {
                return ControlDecision::Stop("control_route_stopped");
            }
            if pending.contains_key(&request_id) {
                return ControlDecision::Stop("duplicate_request");
            }
            pending.insert(
                request_id.clone(),
                PendingOperation {
                    cancellation: cancel.clone(),
                    operation_id: operation_id.clone(),
                    method: "web_transport",
                },
            );
        }
        let live = Arc::clone(self);
        let admitted_at = tokio::time::Instant::now();
        let deadline = admitted_at
            + Duration::from_millis(u64::from(
                budget_ms.min(microcrab_host_api::web_transport::WEB_MAX_BUDGET_MS),
            ));
        tokio::spawn(async move {
            let permit = tokio::select! {
                biased;
                _ = cancel.cancelled() => None,
                _ = live.reply_closed(&sink) => {
                    cancel.cancel();
                    None
                }
                res = tokio::time::timeout_at(deadline, admission.acquire_owned()) => {
                    res.ok().and_then(Result::ok)
                }
            };
            let Some(_permit) = permit else {
                let err = if cancel.is_cancelled() {
                    WebTransportError::Cancelled
                } else {
                    WebTransportError::Timeout
                };
                let _ = live
                    .send_control(
                        &sink,
                        HostFrame::Response {
                            request_id: request_id.clone(),
                            operation_id,
                            result: Err(err.into()),
                        },
                    )
                    .await;
                live.pending.lock().await.remove(&request_id);
                return;
            };
            let browser = live.browser.as_ref().expect("negotiated web transport");
            let cleanup = match &request {
                WebTransportRequest::HttpGet { scope, .. }
                | WebTransportRequest::WsOpen { scope, .. }
                | WebTransportRequest::WsSend { scope, .. }
                | WebTransportRequest::WsReceive { scope, .. } => Some(scope.clone()),
                _ => None,
            };
            // Receiver loss is cancellation even without a separate Cancel frame
            // (notably a gRPC Execute stream can close while Control stays live).
            let work = browser.execute(
                operation_id.clone(),
                request,
                budget_ms,
                scoped_browser::BrowserTiming {
                    admitted_at,
                    deadline,
                },
                &cancel,
            );
            tokio::pin!(work);
            let result = tokio::select! {
                biased;
                _ = live.reply_closed(&sink) => {
                    cancel.cancel();
                    work.await
                }
                result = &mut work => result,
            };
            let (result, chunks, pull) = match result {
                Ok(scoped_browser::BrowserReply {
                    value,
                    chunks,
                    pull,
                }) => (Ok(value), chunks, pull),
                Err(error) => (Err(error), vec![], None),
            };
            let succeeded = result.is_ok();
            let frame = HostFrame::Response {
                request_id: request_id.clone(),
                operation_id,
                result,
            };
            let egress = async {
                if pull.is_some()
                    && (microcrab_host_protocol::encode_frame(&frame).is_err()
                        || chunks
                            .iter()
                            .any(|chunk| microcrab_host_protocol::encode_frame(chunk).is_err()))
                {
                    return false;
                }
                if chunks.is_empty() {
                    if succeeded && cancel.is_cancelled() {
                        return false;
                    }
                    return live.send_control(&sink, frame).await;
                }
                let _guard = match sink {
                    ReplySink::Shared => Some(live.bridge.egress.lock().await),
                    ReplySink::Direct(_) => None,
                };
                if !live.send_chunks(&sink, frame).await {
                    return false;
                }
                for chunk in chunks {
                    if !live.send_chunks(&sink, chunk).await {
                        return false;
                    }
                }
                true
            };
            let sent = if succeeded {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => false,
                    _ = browser.token().cancelled() => false,
                    _ = async {
                        match &pull {
                            Some(pull) => pull.stop().cancelled().await,
                            None => std::future::pending().await,
                        }
                    } => false,
                    result = tokio::time::timeout_at(deadline, egress) => result.unwrap_or(false),
                }
            } else {
                // Errors contain closed facts only and may be returned after the
                // operation deadline without retaining transport bytes.
                tokio::select! {
                    _ = live.stopping.cancelled() => false,
                    result = tokio::time::timeout(Duration::from_secs(1), egress) => result.unwrap_or(false),
                }
            };
            if let Some(pull) = pull
                && sent
            {
                pull.delivered();
                // When !sent, the armed commit guard fences the socket before
                // releasing its gate, including on early task drop.
            }
            if succeeded
                && !sent
                && let Some(scope) = cleanup
            {
                browser.close(&scope);
            }
            live.pending.lock().await.remove(&request_id);
        });
        ControlDecision::Continue
    }

    async fn reply_closed(&self, sink: &ReplySink) {
        match sink {
            ReplySink::Shared => self.control.closed().await,
            ReplySink::Direct(replies) => replies.closed().await,
        }
    }

    async fn send_control(&self, sink: &ReplySink, frame: HostFrame) -> bool {
        match sink {
            ReplySink::Shared => self.control.send(frame).await.is_ok(),
            ReplySink::Direct(replies) => replies.send(frame).await.is_ok(),
        }
    }

    async fn send_chunks(&self, sink: &ReplySink, frame: HostFrame) -> bool {
        match sink {
            ReplySink::Shared => self.chunks.send(frame).await.is_ok(),
            ReplySink::Direct(replies) => replies.send(frame).await.is_ok(),
        }
    }

    pub(crate) async fn shutdown(&self, reason: &str) {
        self.stopping.cancel();
        if let Some(browser) = &self.browser {
            browser.stop();
        }
        let cancellations: Vec<_> = self
            .pending
            .lock()
            .await
            .values()
            .map(|entry| entry.cancellation.clone())
            .collect();
        let pending_operations = cancellations.len();
        for cancellation in cancellations {
            cancellation.cancel();
        }
        diagnostics::emit(
            &self.diagnostics,
            diagnostics::event(
                &self.bridge,
                &self.generation,
                BridgeDiagnosticPhase::ConnectionClosed,
            ),
        );
        tracing::info!(
            lease_generation = %self.generation,
            pending_operations,
            reason,
            "Host controller stopped; pending operations cancelled without replay"
        );
        let mut auth = self.bridge.authority.lock().await;
        if auth.generation.to_string() == self.generation {
            auth.lease_deadline = std::time::Instant::now();
            auth.lease_stop.cancel();
            #[cfg(feature = "grpc")]
            auth.private_file_stop.cancel();
        }
        drop(auth);
        self.bridge.release_controller_processes(&self.generation).await;
        self.bridge.handles.release_generation(&self.bridge.host, &self.generation).await;
        if let Some(reads) = &self.file_reads {
            reads.shutdown().await;
        }
    }
}
