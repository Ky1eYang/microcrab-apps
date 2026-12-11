//! Native sequential file reads share the exact authenticated Control stream.
use super::{ControlDecision, Live};
use crate::execution::host_error;
use microcrab_host_api::{FsApi, HostError, OpContext};
use microcrab_host_native::NativeHost;
use microcrab_host_protocol::{
    ErrorCode, FileReadPart, FileReadReply, FileReadRequest, HostFrame, MAX_CHUNK_BYTES,
    MAX_PENDING_REQUESTS, WireError,
};
use std::{
    collections::{HashMap, hash_map::Entry},
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};
use tokio::{
    io::{AsyncReadExt, duplex},
    sync::{Mutex, OwnedSemaphorePermit, mpsc},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(super) struct Reads(Mutex<HashMap<[u8; 16], Read>>);

struct Read {
    state: State,
    pulls: mpsc::Sender<u64>,
    cancel: CancellationToken,
    worker: Option<JoinHandle<()>>,
}

#[derive(Clone, Copy)]
enum State {
    Ready(u64),
    Pulling,
    Finished,
    Retiring(usize),
}

impl Drop for Read {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Reads {
    pub(super) async fn shutdown(&self) {
        // Drop and cancel every entry before awaiting any individual join.
        let reads = std::mem::take(&mut *self.0.lock().await);
        let workers: Vec<_> = reads
            .into_values()
            .filter_map(|mut read| read.worker.take())
            .collect();
        for worker in workers {
            let _ = worker.await;
        }
    }
}

impl Live {
    pub(super) fn watch_file_read_lease(self: &Arc<Self>) {
        let live = Arc::downgrade(self);
        let lease = self.lease.clone();
        let stopping = self.stopping.clone();
        tokio::spawn(async move {
            loop {
                let deadline = {
                    let Some(live) = live.upgrade() else { return };
                    let authority = live.bridge.authority.lock().await;
                    if authority.check_lease(&live.generation).is_err() {
                        lease.cancel();
                        return;
                    }
                    authority.lease_deadline.min(authority.credential_deadline)
                };
                tokio::select! {
                    biased;
                    _ = lease.cancelled() => return,
                    _ = stopping.cancelled() => return,
                    _ = tokio::time::sleep_until(deadline.into()) => (),
                }
            }
        });
    }

    pub(super) async fn on_file_read(
        self: &Arc<Self>,
        id: [u8; 16],
        request: FileReadRequest,
    ) -> ControlDecision {
        let Some(reads) = &self.file_reads else {
            return ControlDecision::Stop("file_read_not_negotiated");
        };
        // Serialize admission and reply publication against authority replacement.
        let authority = self.bridge.authority.lock().await;
        if self.stopping.is_cancelled() || authority.check_lease(&self.generation).is_err() {
            return ControlDecision::Stop("lease_expired_or_replaced");
        }
        let mut reads = reads.0.lock().await;
        match request {
            FileReadRequest::Open { path } => {
                let Entry::Vacant(entry) = reads.entry(id) else {
                    return self.file_read_reply(
                        id,
                        FileReadReply::Opened(Err(WireError::new(
                            ErrorCode::Conflict,
                            "file read UUID is already reserved",
                        ))),
                    );
                };
                let Ok(slot) = self.bridge.file_read_slots.clone().try_acquire_owned() else {
                    return self.file_read_reply(
                        id,
                        FileReadReply::Opened(Err(WireError::new(
                            ErrorCode::Limit,
                            "file read capacity reached",
                        ))),
                    );
                };
                let (pulls, receiver) = mpsc::channel(1);
                let cancel = self.lease.child_token();
                let read = entry.insert(Read {
                    state: State::Ready(0),
                    pulls,
                    cancel: cancel.clone(),
                    worker: None,
                });
                // Opened confirms the reservation. The first Pull reports any
                // NativeHost path admission or open error from the joined worker.
                let decision = self.file_read_reply(id, FileReadReply::Opened(Ok(())));
                if matches!(decision, ControlDecision::Continue) {
                    let live = Arc::downgrade(self);
                    let host = self.bridge.host.clone();
                    read.worker = Some(tokio::spawn(read_file(
                        live,
                        host,
                        PathBuf::from(path),
                        id,
                        slot,
                        cancel,
                        receiver,
                    )));
                }
                decision
            }
            FileReadRequest::Pull { offset } => {
                let error = match reads.get_mut(&id) {
                    Some(read) => match read.state {
                        State::Ready(next) if next == offset => {
                            if read.pulls.try_send(offset).is_err() {
                                return ControlDecision::Stop("file_read_worker_stopped");
                            }
                            read.state = State::Pulling;
                            return ControlDecision::Continue;
                        }
                        State::Ready(_) => {
                            WireError::new(ErrorCode::Conflict, "file read offset mismatch")
                        }
                        State::Pulling => {
                            return ControlDecision::Stop("file_read_pull_already_pending");
                        }
                        State::Finished => {
                            WireError::new(ErrorCode::InvalidRequest, "file read has finished")
                        }
                        State::Retiring(_) => {
                            return ControlDecision::Stop("file_read_is_retiring");
                        }
                    },
                    None => {
                        WireError::new(ErrorCode::InvalidRequest, "file read UUID is not reserved")
                    }
                };
                self.file_read_reply(
                    id,
                    FileReadReply::Pulled {
                        offset,
                        result: Err(error),
                    },
                )
            }
            FileReadRequest::Retire => {
                let Some(read) = reads.get_mut(&id) else {
                    return self.file_read_reply(id, FileReadReply::Retired);
                };
                let count = match read.state {
                    State::Retiring(count) if count == MAX_PENDING_REQUESTS => {
                        return ControlDecision::Stop("file_read_retire_queue_full");
                    }
                    State::Retiring(count) => count + 1,
                    _ => 1,
                };
                read.state = State::Retiring(count);
                read.cancel.cancel();
                ControlDecision::Continue
            }
        }
    }

    fn file_read_reply(&self, id: [u8; 16], reply: FileReadReply) -> ControlDecision {
        if self
            .control
            .try_send(HostFrame::FileReadReply {
                read_id: id,
                lease_generation: self.generation.clone(),
                reply,
            })
            .is_err()
        {
            self.stopping.cancel();
            return ControlDecision::Stop("control_route_stopped");
        }
        ControlDecision::Continue
    }

    async fn complete_file_pull(
        &self,
        id: [u8; 16],
        offset: u64,
        result: Result<FileReadPart, WireError>,
    ) -> bool {
        let authority = self.bridge.authority.lock().await;
        if self.stopping.is_cancelled() || authority.check_lease(&self.generation).is_err() {
            return false;
        }
        let Some(reads) = &self.file_reads else {
            return false;
        };
        let mut reads = reads.0.lock().await;
        let Some(read) = reads.get_mut(&id) else {
            return false;
        };
        if !matches!(read.state, State::Pulling) {
            return false;
        }
        let mut next = State::Finished;
        let result = match &result {
            Ok(FileReadPart::Data(data)) => match offset.checked_add(data.len() as u64) {
                Some(end) => {
                    next = State::Ready(end);
                    result
                }
                None => Err(WireError::new(
                    ErrorCode::Limit,
                    "file read offset overflows u64",
                )),
            },
            _ => result,
        };
        read.state = next;
        matches!(
            self.file_read_reply(id, FileReadReply::Pulled { offset, result }),
            ControlDecision::Continue
        )
    }

    async fn finish_file_read(&self, id: [u8; 16]) {
        let authority = self.bridge.authority.lock().await;
        let Some(reads) = &self.file_reads else {
            return;
        };
        let mut reads = reads.0.lock().await;
        let Some(read) = reads.remove(&id) else {
            return;
        };
        if self.stopping.is_cancelled() || authority.check_lease(&self.generation).is_err() {
            return;
        }
        if let State::Retiring(count) = read.state {
            for _ in 0..count {
                if let ControlDecision::Stop(_) = self.file_read_reply(id, FileReadReply::Retired) {
                    break;
                }
            }
        }
    }
}

async fn read_file(
    live: Weak<Live>,
    host: NativeHost,
    path: PathBuf,
    id: [u8; 16],
    slot: OwnedSemaphorePermit,
    cancel: CancellationToken,
    mut pulls: mpsc::Receiver<u64>,
) {
    let (mut input, mut output) = duplex(MAX_CHUNK_BYTES);
    let source_stop = cancel.child_token();
    let context = OpContext {
        cancel: source_stop.clone(),
        ..OpContext::default()
    };
    let mut source = Some(tokio::spawn(async move {
        host.read_file_into(&context, Path::new(&path), &mut output)
            .await
    }));
    loop {
        let offset = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            offset = pulls.recv() => match offset {
                Some(offset) => offset,
                None => break,
            },
        };
        let mut data = vec![0; MAX_CHUNK_BYTES];
        let read = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            read = input.read(&mut data) => read,
        };
        let result = match read {
            Ok(0) => join_source(source.take()).await.map(|()| FileReadPart::Eof),
            Ok(size) => {
                data.truncate(size);
                Ok(FileReadPart::Data(data))
            }
            Err(error) => {
                source_stop.cancel();
                let _ = join_source(source.take()).await;
                Err(host_error(error.into()))
            }
        };
        let Some(live) = live.upgrade() else { break };
        if !live.complete_file_pull(id, offset, result).await {
            break;
        }
    }
    // Keep capacity charged until read_file_into has joined NativeHost's
    // blocking worker. Dropping that future would detach its native cleanup.
    source_stop.cancel();
    drop(input);
    let _ = join_source(source).await;
    drop(slot);
    if let Some(live) = live.upgrade() {
        live.finish_file_read(id).await;
    }
}

async fn join_source(source: Option<JoinHandle<Result<(), HostError>>>) -> Result<(), WireError> {
    if let Some(source) = source {
        source
            .await
            .map_err(|error| {
                WireError::new(ErrorCode::Io, format!("file read worker failed: {error}"))
            })?
            .map_err(host_error)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
