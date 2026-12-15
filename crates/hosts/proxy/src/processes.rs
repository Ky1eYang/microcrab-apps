//! Owned notification senders keep Runtime waiters live without polling. Route
//! loss wakes them but never invents completion or replays an effect.
use super::*;
use microcrab_host_api::process::{ProcessHandle, ProcessState};
use microcrab_host_protocol::{HostRequest, ProcessStarted};
use tokio::sync::watch;

// Wire identities are only unique within a controller. Runtime handles can
// outlive that controller or even the proxy that issued them.
static NEXT_PROCESS: AtomicU64 = AtomicU64::new(1);

enum Release {
    Active,
    Requested,
    Sent(String),
}

pub(crate) struct Entry {
    pub wire: ProcessHandle,
    pub pid: Option<u32>,
    pub changes: watch::Sender<u64>,
    revision: u64,
    pub terminal: bool,
    release: Release,
    cleanup_gate: Arc<tokio::sync::Mutex<()>>,
    pub streams_taken: [bool; 2],
}
impl Entry {
    pub(super) fn release_pending(&self) -> bool {
        !matches!(self.release, Release::Active)
    }
}
pub(crate) struct StartOwnership {
    pub generation: u64,
    pub cancelled: bool,
    pub receipt: Option<ProcessStarted>,
}
#[derive(Default)]
pub(crate) struct Processes {
    pub starts: Mutex<HashMap<String, StartOwnership>>,
    pub entries: Mutex<HashMap<ProcessHandle, Entry>>,
    early: Mutex<VecDeque<(ProcessHandle, u64)>>,
}
impl Processes {
    pub(super) fn has_active_release(
        &self,
        pending: &HashMap<String, Pending>,
        operation: Option<&str>,
    ) -> bool {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|entry| {
                matches!(&entry.release, Release::Sent(id) if operation.is_none_or(|op| op == id)
                && pending.values().any(|call| &call.operation_id == id))
            })
    }

    // Called at the generation-pinned send gate, after capacity is reserved.
    pub(super) fn admit_release(
        &self,
        wire: ProcessHandle,
        operation: &str,
    ) -> Result<(), ToolError> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = entries
            .values_mut()
            .find(|entry| entry.wire == wire)
            .ok_or_else(|| unavailable("Host process release owner retired"))?;
        if !matches!(entry.release, Release::Requested) {
            return Err(unavailable(
                "Host process release already sent or not requested",
            ));
        }
        entry.release = Release::Sent(operation.to_owned());
        Ok(())
    }

    pub(super) fn observe_release(
        &self,
        operation: &str,
        result: &microcrab_host_protocol::HostReply,
    ) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let Some((&local, entry)) = entries
            .iter_mut()
            .find(|(_, entry)| matches!(&entry.release, Release::Sent(id) if id == operation))
        else {
            return;
        };
        match result {
            Ok(serde_json::Value::Null) => {
                entries.remove(&local);
            }
            Err(_) => entry.release = Release::Requested,
            // A malformed ACK proves neither rejection nor release.
            Ok(_) => {}
        }
    }

    // Called under the route lock. Operation receipts outlive this lease;
    // process handles, early notifications and release rights do not.
    pub fn retire_controller(&self) {
        self.starts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.early.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub fn notify_route_change(&self) {
        for entry in self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
        {
            entry
                .changes
                .send_modify(|value| *value = value.wrapping_add(1));
        }
    }
    pub fn notify(&self, id: ProcessHandle, revision: u64) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = entries.values_mut().find(|entry| entry.wire == id) {
            if revision > entry.revision {
                entry.revision = revision;
                entry
                    .changes
                    .send_modify(|value| *value = value.wrapping_add(1));
            }
        } else {
            let mut early = self.early.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((_, previous)) = early.iter_mut().find(|(handle, _)| *handle == id) {
                *previous = (*previous).max(revision);
            } else {
                early.push_back((id, revision));
                while early.len() > 1024 {
                    early.pop_front();
                }
            }
        }
    }
    fn insert(
        &self,
        receipt: &ProcessStarted,
        release_pending: bool,
    ) -> Result<ProcessHandle, ToolError> {
        if receipt.pid == Some(0)
            || receipt.handle.0.0 == 0
            || receipt.handle.0.0 > (1_u64 << 53) - 1
        {
            return Err(unavailable("invalid Host process receipt"));
        }
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.values().any(|entry| entry.wire == receipt.handle) {
            return Err(unavailable("Host reused a live job identity"));
        }
        let next = NEXT_PROCESS
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| {
                (id < 1 << 53).then_some(id + 1)
            })
            .map_err(|_| unavailable("Host process handle space exhausted"))?;
        let local = ProcessHandle(microcrab_host_api::HandleId(next));
        let mut early = self.early.lock().unwrap_or_else(|e| e.into_inner());
        let revision = early
            .iter()
            .find(|(id, _)| *id == receipt.handle)
            .map_or(receipt.revision, |(_, revision)| {
                (*revision).max(receipt.revision)
            });
        early.retain(|(id, _)| *id != receipt.handle);
        let (changes, _receiver) = watch::channel(0);
        // Completion can precede admission delivery; leave an observable change
        // for a waiter created from this receipt.
        if revision != 0 {
            changes.send_replace(1);
        }
        entries.insert(
            local,
            Entry {
                wire: receipt.handle,
                pid: receipt.pid,
                changes,
                revision,
                terminal: false,
                cleanup_gate: Arc::default(),
                release: if release_pending {
                    Release::Requested
                } else {
                    Release::Active
                },
                streams_taken: [false; 2],
            },
        );
        Ok(local)
    }
}
impl HostProxy {
    pub(crate) fn cancel_start(&self, operation_id: &str) {
        let cleanup = {
            let mut starts = self
                .processes
                .starts
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let Some(start) = starts.get_mut(operation_id) else {
                return;
            };
            start.cancelled = true;
            let cleanup = self.own_cancelled_start(start);
            if cleanup.is_some() {
                starts.remove(operation_id);
            }
            cleanup
        };
        if let Some(generation) = cleanup
            && !self.is_reconciling()
        {
            self.spawn_process_cleanup(generation);
        }
    }
    pub(crate) fn observe_start_reply(
        &self,
        operation_id: &str,
        result: &microcrab_host_protocol::HostReply,
    ) {
        let known = !matches!(result, Err(error) if matches!(error.code, microcrab_host_protocol::ErrorCode::OutcomeUnknown | microcrab_host_protocol::ErrorCode::Disconnected | microcrab_host_protocol::ErrorCode::LeaseExpired));
        if !known {
            return;
        }
        let cleanup = {
            let mut starts = self
                .processes
                .starts
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let Some(start) = starts.get_mut(operation_id) else {
                return;
            };
            match result {
                Ok(value) => {
                    let Ok(receipt) = serde_json::from_value::<ProcessStarted>(value.clone())
                    else {
                        return;
                    };
                    if receipt.pid == Some(0)
                        || receipt.handle.0.0 == 0
                        || receipt.handle.0.0 > (1_u64 << 53) - 1
                    {
                        return;
                    }
                    start.receipt = Some(receipt);
                    let cleanup = self.own_cancelled_start(start);
                    if cleanup.is_some() {
                        starts.remove(operation_id);
                    }
                    cleanup
                }
                Err(_) => {
                    starts.remove(operation_id);
                    None
                }
            }
        };
        let digest = self
            .unresolved
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(operation_id);
        let scope = digest
            .as_ref()
            .and_then(|_| self.scope.lock().unwrap_or_else(|e| e.into_inner()).clone());
        if let (Some(payload_digest), Some(scope)) = (digest, scope) {
            self.remember_receipt(&OperationReceipt {
                operation_id: operation_id.into(),
                payload_digest,
                scope,
                state: microcrab_host_protocol::ReceiptState::Completed(result.clone()),
            });
        }
        if let Some(generation) = cleanup
            && !self.is_reconciling()
        {
            self.spawn_process_cleanup(generation);
        }
    }
    // Retirement clears starts before entries. Publish under the start guard;
    // terminal receipt observation can already hold the route lock.
    fn own_cancelled_start(&self, start: &StartOwnership) -> Option<u64> {
        if !start.cancelled {
            return None;
        }
        let receipt = start.receipt.as_ref()?;
        self.processes.insert(receipt, true).ok()?;
        Some(start.generation)
    }
    fn spawn_process_cleanup(&self, generation: u64) {
        let Some(host) = self.weak_self.upgrade() else {
            return;
        };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                // The call owner records exact wire failures. Do not publish a
                // converted error after replacement, or overwrite that evidence.
                let result = host.cleanup_releases_for_generation(generation).await;
                if let Err(error) = result {
                    host.record_cleanup_failure(generation, &error);
                }
            });
        }
    }
    pub(crate) async fn reconcile_process_inventory(
        &self,
        generation: u64,
    ) -> Result<(), ToolError> {
        if !self
            .descriptor
            .supported_primitives
            .iter()
            .any(|name| name == "process.spawn" || name == "shell.launch")
        {
            return Ok(());
        }
        // A delivered start receipt still belongs to its caller until the same
        // admission transaction installs its handle (or records cancellation).
        // Inventory joins that transaction before taking its snapshot.
        let _admission = self.process_start_admission.lock().await;
        let inventory: Vec<ProcessStarted> = serde_json::from_value(
            self.call_for_generation(
                HostRequest::ProcessInventory,
                CancellationToken::new(),
                Some(generation),
            )
            .await?,
        )
        .map_err(|_| {
            self.reconciliation_validation_error(
                generation,
                microcrab_host_protocol::ErrorCode::InvalidRequest,
                "invalid Host process inventory",
                None,
            )
        })?;
        if inventory.len() > 1024 {
            return Err(self.reconciliation_validation_error(
                generation,
                microcrab_host_protocol::ErrorCode::Limit,
                "Host process inventory exceeds handle bound",
                None,
            ));
        }
        let mut seen = std::collections::HashSet::new();
        for receipt in inventory {
            if receipt.handle.0.0 == 0
                || receipt.handle.0.0 > (1_u64 << 53) - 1
                || receipt.pid == Some(0)
                || !seen.insert(receipt.handle)
            {
                return Err(self.reconciliation_validation_error(
                    generation,
                    microcrab_host_protocol::ErrorCode::InvalidRequest,
                    "invalid Host process inventory identity",
                    None,
                ));
            }
            // Inventory is observational. A start receipt alone grants control.
            let route = self.route.lock().unwrap_or_else(|e| e.into_inner());
            if !route
                .as_ref()
                .is_some_and(|current| current.generation == generation)
            {
                return Err(unavailable("Host route changed during process inventory"));
            }
            let known_pid = self
                .processes
                .entries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .values()
                .find(|entry| entry.wire == receipt.handle)
                .map(|entry| entry.pid);
            if let Some(pid) = known_pid {
                if pid != receipt.pid {
                    drop(route);
                    return Err(self.reconciliation_validation_error(
                        generation,
                        microcrab_host_protocol::ErrorCode::OperationConflict,
                        "Host process inventory PID changed",
                        None,
                    ));
                }
                self.processes.notify(receipt.handle, receipt.revision);
            }
        }
        Ok(())
    }
    #[cfg(test)]
    pub(crate) async fn cleanup_releases(&self) -> Result<(), ToolError> {
        self.cleanup_releases_for_generation(self.generation.load(Ordering::SeqCst))
            .await
    }
    pub(super) async fn cleanup_process(
        &self,
        generation: u64,
        local: ProcessHandle,
    ) -> Result<(), ToolError> {
        let gate = self
            .processes
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&local)
            .map(|entry| entry.cleanup_gate.clone());
        let Some(gate) = gate else { return Ok(()) };
        let _guard = gate.lock().await;
        let wire = {
            let entries = self
                .processes
                .entries
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let Some(entry) = entries.get(&local) else {
                return Ok(());
            };
            match entry.release {
                Release::Requested => entry.wire,
                Release::Sent(_) => {
                    return Err(unavailable(
                        "Host release lacks an acknowledgement for the original operation",
                    ));
                }
                Release::Active => return Err(unavailable("Host process release not requested")),
            }
        };
        let reply = self
            .call_for_generation(
                HostRequest::ProcessRelease { handle: wire },
                CancellationToken::new(),
                Some(generation),
            )
            .await?;
        payload::decode::<()>(reply)?;
        let route = self.route.lock().unwrap_or_else(|e| e.into_inner());
        if route.as_ref().map(|current| current.generation) != Some(generation) {
            return Err(unavailable("Host route changed during process release"));
        }
        Ok(())
    }
    pub(crate) async fn cleanup_releases_for_generation(
        &self,
        generation: u64,
    ) -> Result<(), ToolError> {
        use microcrab_host_api::stream::{self, StreamExt};
        let pending: Vec<_> = self
            .processes
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, entry)| entry.release_pending())
            .map(|(local, _)| *local)
            .collect();
        // Observe every cleanup even when one sibling fails. Only a duplicate
        // waiter for the same local handle joins its existing release owner.
        let results = stream::iter(pending)
            .map(|local| self.cleanup_process(generation, local))
            .buffer_unordered(microcrab_host_protocol::MAX_PENDING_REQUESTS)
            .collect::<Vec<_>>()
            .await;
        for result in results {
            result?;
        }
        if self
            .processes
            .starts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|start| start.cancelled && start.receipt.is_none())
        {
            return Err(unavailable(
                "cancelled Host start cleanup unresolved; original process identity is unknown",
            ));
        }
        Ok(())
    }
    pub(crate) fn check_process(&self, handle: ProcessHandle) -> Result<ProcessHandle, ToolError> {
        self.processes
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&handle)
            .filter(|entry| !entry.release_pending())
            .map(|entry| entry.wire)
            .ok_or_else(|| {
                ToolError::Host(microcrab_host_api::HostError::known(
                    microcrab_host_api::ErrorCategory::NotFound,
                    "unknown Host process",
                ))
            })
    }
    pub(crate) async fn start_remote_process(
        &self,
        request: HostRequest,
        cancel: CancellationToken,
    ) -> Result<ProcessHandle, ToolError> {
        let operation = match &request {
            HostRequest::ProcessSpawn(_) => "process.spawn",
            HostRequest::ShellLaunch(_) => "shell.launch",
            _ => {
                return Err(ToolError::invalid_request("expected process admission"));
            }
        };
        if !self.capabilities.supports(operation) {
            return Err(ToolError::unsupported(operation));
        }
        // Inventory reconciliation needs this same admission mutex. Waiting for
        // its pass while holding the mutex would prevent that pass completing.
        let generation = self.await_ready(&cancel).await?;
        let _admission = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ToolError::Cancelled),
            result = tokio::time::timeout(OPERATION_TIMEOUT, self.process_start_admission.lock()) => result.map_err(|_| unavailable("Host process admission deadline exceeded"))?,
        };
        // A pass can start after the preflight while the mutex is contended.
        // Never wait under the mutex: reject at the exact-generation send gate.
        let receipt: ProcessStarted = payload::decode(
            self.call_for_generation(request, cancel, Some(generation))
                .await?,
        )?;
        let route = self.route.lock().unwrap_or_else(|e| e.into_inner());
        if !route
            .as_ref()
            .is_some_and(|current| current.generation == generation)
        {
            return Err(unavailable("Host disconnected before process publication"));
        }
        let handle = self.processes.insert(&receipt, false)?;
        self.processes
            .starts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, start| {
                start
                    .receipt
                    .as_ref()
                    .is_none_or(|start| start.handle != receipt.handle)
            });
        Ok(handle)
    }
    pub(crate) fn release_remote_process(&self, handle: ProcessHandle) -> Option<u64> {
        let route = self.route.lock().unwrap_or_else(|e| e.into_inner());
        let generation = route.as_ref()?.generation;
        if let Some(entry) = self
            .processes
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&handle)
        {
            if !entry.release_pending() {
                entry.release = Release::Requested;
            }
            entry
                .changes
                .send_modify(|value| *value = value.wrapping_add(1));
        } else {
            return None;
        }
        Some(generation)
    }
    pub(crate) fn note_process_state(&self, id: ProcessHandle, state: &ProcessState) {
        if let Some(entry) = self
            .processes
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&id)
        {
            entry.terminal = !matches!(state, ProcessState::Running);
        }
    }
}
