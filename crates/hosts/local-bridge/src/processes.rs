//! Binding-scoped process ownership. Pipe state is bounded and read on demand.
use crate::{Bridge, execution::host_error};
use futures_util::StreamExt;
use microcrab_host_api::process::ProcessHandle;
use microcrab_host_api::{BoxStream, Bytes, HandleId, OpContext, ProcessApi, ShellApi};
use microcrab_host_protocol::{
    BindingScope, ErrorCode, HostRequest, MAX_CHUNK_BYTES, ProcessChunk, ProcessStarted, WireError,
};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

const MAX_PIPE_RING_BYTES: usize = 4 * 1024 * 1024;

struct Pipe {
    stream: BoxStream<Bytes>,
    ring: VecDeque<u8>,
    base_offset: u64,
    next_offset: u64,
    eof: bool,
}
pub(crate) struct OwnedProcess {
    pub scope: BindingScope,
    pub handle: ProcessHandle,
    pub pid: u32,
    pub changes: watch::Receiver<u64>,
    pipes: [Mutex<Option<Pipe>>; 2],
    stop: CancellationToken,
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
impl Bridge {
    pub(crate) async fn start_owned_process(
        &self,
        method: HostRequest,
        scope: &BindingScope,
        ctx: &OpContext,
    ) -> Result<ProcessStarted, WireError> {
        // Admission never holds the table used by kill, status and inventory.
        let _admission = ctx
            .run(async { Ok(self.processes.start_admission.lock().await) })
            .await
            .map_err(host_error)?;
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
                handle: native,
                pid,
                changes,
                pipes: [Mutex::new(None), Mutex::new(None)],
                stop,
            }),
        );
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
    pub(crate) async fn owned_process(
        &self,
        id: ProcessHandle,
        scope: &BindingScope,
    ) -> Result<Arc<OwnedProcess>, WireError> {
        self.processes
            .entries
            .lock()
            .await
            .get(&id)
            .filter(|entry| &entry.scope == scope)
            .cloned()
            .ok_or_else(|| WireError::new(ErrorCode::NotFound, "unknown Host process"))
    }
    pub(crate) async fn release_owned_process(
        &self,
        id: ProcessHandle,
        scope: &BindingScope,
    ) -> Result<(), WireError> {
        let owned = {
            let entries = self.processes.entries.lock().await;
            match entries.get(&id) {
                Some(entry) if &entry.scope == scope => Some(entry.clone()),
                Some(_) => return Err(WireError::new(ErrorCode::NotFound, "unknown Host process")),
                None => None,
            }
        };
        if let Some(owned) = owned {
            // Remove retained stream state only after native confirmed kill/reap/release.
            self.host
                .release(&OpContext::default(), owned.handle)
                .await
                .map_err(host_error)?;
            self.processes.entries.lock().await.remove(&id);
        }
        Ok(())
    }
    pub(crate) async fn process_inventory(&self, scope: &BindingScope) -> Vec<ProcessStarted> {
        self.processes
            .entries
            .lock()
            .await
            .iter()
            .filter(|(_, entry)| &entry.scope == scope)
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
    ) -> Vec<(ProcessHandle, u64)> {
        self.process_inventory(scope)
            .await
            .into_iter()
            .map(|entry| (entry.handle, entry.revision))
            .collect()
    }
    pub(crate) async fn open_process_stream(
        &self,
        id: ProcessHandle,
        scope: &BindingScope,
        stderr: bool,
    ) -> Result<(), WireError> {
        let owned = self.owned_process(id, scope).await?;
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
        stderr: bool,
        offset: Option<u64>,
        max_bytes: u32,
        ctx: &OpContext,
    ) -> Result<ProcessChunk, WireError> {
        if max_bytes == 0 || max_bytes as usize > MAX_CHUNK_BYTES {
            return Err(WireError::new(
                ErrorCode::InvalidRequest,
                "invalid process chunk bound",
            ));
        }
        let owned = self.owned_process(id, scope).await?;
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
                            .ok_or_else(|| WireError::new(ErrorCode::Limit, "stream offset overflow"))?;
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
