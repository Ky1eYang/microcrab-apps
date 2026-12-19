//! Binding-scoped process ownership. Pipe state is bounded and read on demand.
use crate::{Bridge, execution::host_error};
use futures_util::StreamExt;
use microcrab_host_api::process::ProcessHandle;
use microcrab_host_api::{BoxStream, Bytes, HandleId, OpContext, ProcessApi, ShellApi};
use microcrab_host_protocol::{
    BindingScope, ErrorCode, HostCause, HostRequest, MAX_CHUNK_BYTES, ProcessChunk, ProcessStarted,
    WireError,
};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

const MAX_PIPE_RING_BYTES: usize = 4 * 1024 * 1024;

/// Parameters for one bounded process stream read.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ProcessStreamRead {
    pub(crate) stderr: bool,
    pub(crate) offset: Option<u64>,
    pub(crate) max_bytes: u32,
}

struct Pipe {
    stream: BoxStream<Bytes>,
    ring: VecDeque<u8>,
    base_offset: u64,
    next_offset: u64,
    eof: bool,
}
pub(crate) struct OwnedProcess {
    pub scope: BindingScope,
    generation: String,
    operation_id: String,
    released: Mutex<bool>,
    sweeping: AtomicBool,
    pub handle: ProcessHandle,
    pub pid: u32,
    pub changes: watch::Receiver<u64>,
    pipes: [Mutex<Option<Pipe>>; 2],
    stop: CancellationToken,
}
#[cfg(test)]
impl OwnedProcess {
    pub(crate) async fn hold_release(&self) -> tokio::sync::MutexGuard<'_, bool> {
        self.released.lock().await
    }
}
impl Drop for OwnedProcess {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}
pub(crate) struct Processes {
    start_admission: Mutex<()>,
    entries: Mutex<HashMap<ProcessHandle, Arc<OwnedProcess>>>,
    pub changed: watch::Sender<u64>,
}
impl Default for Processes {
    fn default() -> Self {
        Self {
            start_admission: Mutex::new(()),
            entries: Mutex::new(HashMap::new()),
            changed: watch::channel(0).0,
        }
    }
}
impl Processes {
    async fn release(
        &self,
        host: &microcrab_host_native::NativeHost,
        id: ProcessHandle,
        owned: &Arc<OwnedProcess>,
    ) -> Result<(), WireError> {
        let mut released = owned.released.lock().await;
        if !*released {
            host.release(&OpContext::default(), owned.handle)
                .await
                .map_err(host_error)?;
            *released = true;
        }
        let mut entries = self.entries.lock().await;
        if entries
            .get(&id)
            .is_some_and(|entry| Arc::ptr_eq(entry, owned))
        {
            entries.remove(&id);
        }
        Ok(())
    }
}

impl Bridge {
    #[cfg(test)]
    pub(crate) async fn hold_process_admission(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.processes.start_admission.lock().await
    }

    pub(crate) async fn start_owned_process(
        &self,
        method: HostRequest,
        scope: &BindingScope,
        generation: &str,
        operation_id: &str,
        ctx: &OpContext,
    ) -> Result<ProcessStarted, WireError> {
        // Admission never holds the table used by kill, status and inventory.
        let _admission = ctx
            .run(async { Ok(self.processes.start_admission.lock().await) })
            .await
            .map_err(|error| {
                let error = host_error(error);
                match error.code {
                    ErrorCode::Cancelled => error.with_cause(Some(HostCause::AdmissionCancelled)),
                    ErrorCode::Timeout => error.with_cause(Some(HostCause::AdmissionTimeout)),
                    _ => error,
                }
            })?;
        self.check_lease(generation).await?;
        let native = match method {
            HostRequest::ProcessSpawn(spec) => self.host.spawn(ctx, spec).await,
            HostRequest::ShellLaunch(request) => self.host.launch(ctx, request).await,
            _ => {
                return Err(WireError::new(
                    ErrorCode::InvalidRequest,
                    "expected process admission",
                ));
            }
        }
        .map_err(host_error)?;
        // Metadata publication is independent of the admission waiter's cancellation.
        let cleanup = OpContext::default();
        let metadata = async {
            let pid = self.host.pid(&cleanup, native).await?;
            let changes = self.host.watch(native)?;
            Ok::<_, microcrab_host_api::HostError>((pid, changes))
        }
        .await;
        let (pid, changes) = match metadata {
            Ok(value) => value,
            Err(error) => {
                let _ = self.host.release(&cleanup, native).await;
                return Err(host_error(error));
            }
        };
        let mut entries = self.processes.entries.lock().await;
        // Shutdown fences the lease before inspecting the table. Never wait
        // for admission during cleanup: a queued launch may need a freed slot.
        let retired = self.check_lease(generation).await.err();
        let handle = loop {
            let value = (uuid::Uuid::new_v4().as_u128() as u64) & ((1_u64 << 53) - 1);
            let candidate = ProcessHandle(HandleId(value));
            if value != 0 && !entries.contains_key(&candidate) {
                break candidate;
            }
        };
        tracing::info!(
            wire_process_handle = handle.0.0,
            native_process_handle = native.0.0,
            pid,
            "Host process identity correlated"
        );
        let receipt = ProcessStarted {
            handle,
            pid: Some(pid),
            revision: *changes.borrow(),
        };
        let mut changes_watch = changes.clone();
        let changed = self.processes.changed.clone();
        let stop = CancellationToken::new();
        let stopped = stop.clone();
        entries.insert(
            handle,
            Arc::new(OwnedProcess {
                scope: scope.clone(),
                generation: generation.to_owned(),
                operation_id: operation_id.to_owned(),
                released: Mutex::new(false),
                sweeping: AtomicBool::new(false),
                handle: native,
                pid,
                changes,
                pipes: [Mutex::new(None), Mutex::new(None)],
                stop,
            }),
        );
        drop(entries);
        if let Some(error) = retired {
            self.release_unpublished_start(generation, operation_id)
                .await;
            return Err(error);
        }
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stopped.cancelled() => break,
                    result = changes_watch.changed() => {
                        if result.is_err() { break; }
                        changed.send_modify(|revision| *revision = revision.wrapping_add(1));
                    }
                }
            }
        });
        self.processes
            .changed
            .send_modify(|revision| *revision = revision.wrapping_add(1));
        Ok(receipt)
    }
    pub(crate) async fn release_controller_processes(&self, generation: &str) {
        self.sweep_processes(generation, None).await;
    }

    pub(crate) async fn release_unpublished_start(&self, generation: &str, operation_id: &str) {
        self.sweep_processes(generation, Some(operation_id)).await;
    }

    async fn sweep_processes(&self, generation: &str, operation: Option<&str>) {
        let entries = self.processes.entries.lock().await;
        let mut workers = Vec::new();
        for (&id, entry) in entries.iter() {
            let selected = entry.generation == generation
                && operation.is_none_or(|op| op == entry.operation_id);
            // A failed retirement stays owned for a subsequent controller sweep.
            if !selected && (operation.is_some() || !entry.stop.is_cancelled()) {
                continue;
            }
            entry.stop.cancel();
            if entry.sweeping.swap(true, Ordering::AcqRel) {
                continue;
            }
            let processes = self.processes.clone();
            let host = self.host.clone();
            let owned = entry.clone();
            workers.push(tokio::spawn(async move {
                if let Err(error) = processes.release(&host, id, &owned).await {
                    owned.sweeping.store(false, Ordering::Release);
                    tracing::warn!(lease_generation = %owned.generation, code = ?error.code,
                        "Host retained a process after controller cleanup failed");
                }
            }));
        }
        drop(entries);
        // Bound observation, not supervision. Dropping a JoinHandle leaves the
        // Host worker responsible for the native reap, independently of peers.
        if tokio::time::timeout(
            Duration::from_secs(1),
            futures_util::future::join_all(workers),
        )
        .await
        .is_err()
        {
            tracing::warn!(
                lease_generation = generation,
                "Host process cleanup continues after controller retirement"
            );
        }
    }

    pub(crate) async fn owned_process(
        &self,
        id: ProcessHandle,
        scope: &BindingScope,
        generation: &str,
    ) -> Result<Arc<OwnedProcess>, WireError> {
        self.processes
            .entries
            .lock()
            .await
            .get(&id)
            .filter(|entry| &entry.scope == scope && entry.generation == generation)
            .cloned()
            .ok_or_else(|| WireError::new(ErrorCode::NotFound, "unknown Host process"))
    }
    pub(crate) async fn release_owned_process(
        &self,
        id: ProcessHandle,
        scope: &BindingScope,
        generation: &str,
    ) -> Result<(), WireError> {
        let owned = {
            let entries = self.processes.entries.lock().await;
            match entries.get(&id) {
                Some(entry) if &entry.scope == scope && entry.generation == generation => {
                    Some(entry.clone())
                }
                Some(_) => return Err(WireError::new(ErrorCode::NotFound, "unknown Host process")),
                None => None,
            }
        };
        if let Some(owned) = owned {
            self.processes.release(&self.host, id, &owned).await?;
        }
        Ok(())
    }
    pub(crate) async fn process_inventory(
        &self,
        scope: &BindingScope,
        generation: &str,
    ) -> Vec<ProcessStarted> {
        self.processes
            .entries
            .lock()
            .await
            .iter()
            .filter(|(_, entry)| &entry.scope == scope && entry.generation == generation)
            .map(|(handle, entry)| ProcessStarted {
                handle: *handle,
                pid: Some(entry.pid),
                revision: *entry.changes.borrow(),
            })
            .collect()
    }
    pub(crate) async fn process_revisions(
        &self,
        scope: &BindingScope,
        generation: &str,
    ) -> Vec<(ProcessHandle, u64)> {
        self.process_inventory(scope, generation)
            .await
            .into_iter()
            .map(|entry| (entry.handle, entry.revision))
            .collect()
    }
    pub(crate) async fn open_process_stream(
        &self,
        id: ProcessHandle,
        scope: &BindingScope,
        generation: &str,
        stderr: bool,
    ) -> Result<(), WireError> {
        let owned = self.owned_process(id, scope, generation).await?;
        let mut pipe = owned.pipes[usize::from(stderr)].lock().await;
        if pipe.is_some() {
            return Err(WireError::new(
                ErrorCode::Conflict,
                "process pipe already taken",
            ));
        }
        let stream = if stderr {
            self.host.stderr(owned.handle)
        } else {
            self.host.stdout(owned.handle)
        }
        .map_err(host_error)?;
        *pipe = Some(Pipe {
            stream,
            ring: VecDeque::new(),
            base_offset: 0,
            next_offset: 0,
            eof: false,
        });
        Ok(())
    }
    pub(crate) async fn read_process_stream(
        &self,
        id: ProcessHandle,
        scope: &BindingScope,
        generation: &str,
        stream: ProcessStreamRead,
        ctx: &OpContext,
    ) -> Result<ProcessChunk, WireError> {
        let ProcessStreamRead {
            stderr,
            offset,
            max_bytes,
        } = stream;
        if max_bytes == 0 || max_bytes as usize > MAX_CHUNK_BYTES {
            return Err(WireError::new(
                ErrorCode::InvalidRequest,
                "invalid process chunk bound",
            ));
        }
        let owned = self.owned_process(id, scope, generation).await?;
        let mut pipe = ctx
            .run(async { Ok(owned.pipes[usize::from(stderr)].lock().await) })
            .await
            .map_err(host_error)?;
        let pipe = pipe
            .as_mut()
            .ok_or_else(|| WireError::new(ErrorCode::Conflict, "process pipe not taken"))?;
        let cursor = offset.unwrap_or(pipe.next_offset);
        if cursor > pipe.next_offset {
            return Err(WireError::new(
                ErrorCode::InvalidRequest,
                "process stream cursor exceeds produced bytes",
            ));
        }
        if cursor < pipe.base_offset {
            return Err(WireError::new(
                ErrorCode::OperationConflict,
                "process stream cursor expired from bounded ring buffer",
            ));
        }
        while cursor == pipe.next_offset && !pipe.eof {
            match ctx
                .run(async { Ok(pipe.stream.next().await) })
                .await
                .map_err(host_error)?
            {
                Some(chunk) => {
                    let chunk = chunk.map_err(host_error)?;
                    if !chunk.is_empty() {
                        pipe.ring.extend(chunk.iter().copied());
                        pipe.next_offset = pipe
                            .next_offset
                            .checked_add(chunk.len() as u64)
                            .ok_or_else(|| {
                                WireError::new(ErrorCode::Limit, "stream offset overflow")
                            })?;
                        while pipe.ring.len() > MAX_PIPE_RING_BYTES && pipe.base_offset < cursor {
                            let drop_count = (pipe.ring.len() - MAX_PIPE_RING_BYTES)
                                .min((cursor - pipe.base_offset) as usize);
                            if drop_count == 0 {
                                break;
                            }
                            pipe.ring.drain(..drop_count);
                            pipe.base_offset += drop_count as u64;
                        }
                        break;
                    }
                }
                None => pipe.eof = true,
            }
        }
        let available_start = (cursor - pipe.base_offset) as usize;
        let available = pipe.ring.len().saturating_sub(available_start);
        let count = available.min(max_bytes as usize);
        let data: Vec<u8> = pipe
            .ring
            .iter()
            .skip(available_start)
            .take(count)
            .copied()
            .collect();
        let next_offset = cursor + data.len() as u64;
        let eof = pipe.eof && next_offset == pipe.next_offset;
        // Legacy offset-less reads remain consuming; trim drained prefix immediately.
        if offset.is_none() && count > 0 {
            let trim = (next_offset - pipe.base_offset) as usize;
            if trim > 0 && trim <= pipe.ring.len() {
                pipe.ring.drain(..trim);
                pipe.base_offset = next_offset;
            }
        }
        while pipe.ring.len() > MAX_PIPE_RING_BYTES {
            let excess = pipe.ring.len() - MAX_PIPE_RING_BYTES;
            pipe.ring.drain(..excess);
            pipe.base_offset += excess as u64;
        }
        Ok(ProcessChunk {
            data,
            eof,
            next_offset,
            dropped: false,
        })
    }
}
