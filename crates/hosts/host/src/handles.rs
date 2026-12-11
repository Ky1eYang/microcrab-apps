//! Lease-scoped file and network handles retained by the active Bridge lease.
use microcrab_host_api::{
    BoxStream, FsApi, HandleId, ListenerHandle, NetApi, OpContext, SocketHandle, UdpSocketHandle,
    filesystem::{FileHandle, ListBatchEntry},
};
use microcrab_host_native::NativeHost;
use microcrab_host_protocol::{BindingScope, ErrorCode, WireError};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio_util::sync::CancellationToken;

static NEXT_LIST_STREAM_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) struct ActiveListStream {
    pub stream: tokio::sync::Mutex<BoxStream<Vec<ListBatchEntry>>>,
    pub cancel: CancellationToken,
}

#[derive(Default)]
pub(crate) struct LeaseHandles {
    files: Mutex<HashMap<FileHandle, Owner>>,
    sockets: Mutex<HashMap<SocketHandle, Owner>>,
    listeners: Mutex<HashMap<ListenerHandle, Owner>>,
    udp_sockets: Mutex<HashMap<UdpSocketHandle, Owner>>,
    list_streams: Mutex<HashMap<HandleId, (Owner, Arc<ActiveListStream>)>>,
}

#[derive(Clone, PartialEq, Eq)]
struct Owner {
    scope: BindingScope,
    generation: String,
}

pub(crate) fn lease_context(
    scope: &BindingScope,
    base: &OpContext,
) -> OpContext {
    OpContext {
        principal: lease_principal(scope),
        ..base.clone()
    }
}

fn lease_principal(scope: &BindingScope) -> String {
    serde_json::to_string(scope).unwrap_or_else(|_| "bridge-lease".into())
}

fn missing(kind: &str) -> WireError {
    WireError::new(
        ErrorCode::NotFound,
        format!("unknown or closed Bridge {kind} handle"),
    )
}

fn denied(kind: &str) -> WireError {
    WireError::new(
        ErrorCode::Denied,
        format!("Bridge {kind} handle belongs to another lease or scope"),
    )
}

impl LeaseHandles {
    pub(crate) fn insert_file(&self, handle: FileHandle, scope: &BindingScope, generation: &str) {
        self.files.lock().unwrap_or_else(|e| e.into_inner()).insert(
            handle,
            Owner {
                scope: scope.clone(),
                generation: generation.to_owned(),
            },
        );
    }

    pub(crate) fn check_file(
        &self,
        handle: FileHandle,
        scope: &BindingScope,
        generation: &str,
    ) -> Result<(), WireError> {
        let entries = self.files.lock().unwrap_or_else(|e| e.into_inner());
        let owner = entries.get(&handle).ok_or_else(|| missing("file"))?;
        if owner.scope != *scope || owner.generation != generation {
            return Err(denied("file"));
        }
        Ok(())
    }

    pub(crate) fn remove_file(
        &self,
        handle: FileHandle,
        scope: &BindingScope,
        generation: &str,
    ) -> Result<(), WireError> {
        self.check_file(handle, scope, generation)?;
        self.files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&handle);
        Ok(())
    }

    pub(crate) fn insert_socket(
        &self,
        handle: SocketHandle,
        scope: &BindingScope,
        generation: &str,
    ) {
        self.sockets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                handle,
                Owner {
                    scope: scope.clone(),
                    generation: generation.to_owned(),
                },
            );
    }

    pub(crate) fn check_socket(
        &self,
        handle: SocketHandle,
        scope: &BindingScope,
        generation: &str,
    ) -> Result<(), WireError> {
        let entries = self.sockets.lock().unwrap_or_else(|e| e.into_inner());
        let owner = entries.get(&handle).ok_or_else(|| missing("socket"))?;
        if owner.scope != *scope || owner.generation != generation {
            return Err(denied("socket"));
        }
        Ok(())
    }

    pub(crate) fn remove_socket(
        &self,
        handle: SocketHandle,
        scope: &BindingScope,
        generation: &str,
    ) -> Result<(), WireError> {
        self.check_socket(handle, scope, generation)?;
        self.sockets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&handle);
        Ok(())
    }

    pub(crate) fn insert_listener(
        &self,
        handle: ListenerHandle,
        scope: &BindingScope,
        generation: &str,
    ) {
        self.listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                handle,
                Owner {
                    scope: scope.clone(),
                    generation: generation.to_owned(),
                },
            );
    }

    pub(crate) fn check_listener(
        &self,
        handle: ListenerHandle,
        scope: &BindingScope,
        generation: &str,
    ) -> Result<(), WireError> {
        let entries = self.listeners.lock().unwrap_or_else(|e| e.into_inner());
        let owner = entries.get(&handle).ok_or_else(|| missing("listener"))?;
        if owner.scope != *scope || owner.generation != generation {
            return Err(denied("listener"));
        }
        Ok(())
    }

    pub(crate) fn remove_listener(
        &self,
        handle: ListenerHandle,
        scope: &BindingScope,
        generation: &str,
    ) -> Result<(), WireError> {
        self.check_listener(handle, scope, generation)?;
        self.listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&handle);
        Ok(())
    }

    pub(crate) fn insert_udp(
        &self,
        handle: UdpSocketHandle,
        scope: &BindingScope,
        generation: &str,
    ) {
        self.udp_sockets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                handle,
                Owner {
                    scope: scope.clone(),
                    generation: generation.to_owned(),
                },
            );
    }

    pub(crate) fn check_udp(
        &self,
        handle: UdpSocketHandle,
        scope: &BindingScope,
        generation: &str,
    ) -> Result<(), WireError> {
        let entries = self.udp_sockets.lock().unwrap_or_else(|e| e.into_inner());
        let owner = entries.get(&handle).ok_or_else(|| missing("udp socket"))?;
        if owner.scope != *scope || owner.generation != generation {
            return Err(denied("udp socket"));
        }
        Ok(())
    }

    pub(crate) fn remove_udp(
        &self,
        handle: UdpSocketHandle,
        scope: &BindingScope,
        generation: &str,
    ) -> Result<(), WireError> {
        self.check_udp(handle, scope, generation)?;
        self.udp_sockets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&handle);
        Ok(())
    }

    pub(crate) fn insert_list_stream(
        &self,
        stream: BoxStream<Vec<ListBatchEntry>>,
        cancel: CancellationToken,
        scope: &BindingScope,
        generation: &str,
    ) -> Result<HandleId, WireError> {
        let mut entries = self.list_streams.lock().unwrap_or_else(|e| e.into_inner());
        if entries.len() >= 256 {
            cancel.cancel();
            return Err(WireError::new(
                ErrorCode::Limit,
                "Bridge list stream handle limit exceeded",
            ));
        }
        let id = NEXT_LIST_STREAM_ID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| WireError::new(ErrorCode::Io, "Bridge handle IDs exhausted"))?;
        let handle = HandleId(id);
        entries.insert(
            handle,
            (
                Owner {
                    scope: scope.clone(),
                    generation: generation.to_owned(),
                },
                Arc::new(ActiveListStream {
                    stream: tokio::sync::Mutex::new(stream),
                    cancel,
                }),
            ),
        );
        Ok(handle)
    }

    pub(crate) fn get_list_stream(
        &self,
        handle: HandleId,
        scope: &BindingScope,
        generation: &str,
    ) -> Result<Arc<ActiveListStream>, WireError> {
        let entries = self.list_streams.lock().unwrap_or_else(|e| e.into_inner());
        let (owner, active) = entries.get(&handle).ok_or_else(|| missing("list stream"))?;
        if owner.scope != *scope || owner.generation != generation {
            return Err(denied("list stream"));
        }
        Ok(active.clone())
    }

    pub(crate) fn remove_list_stream(
        &self,
        handle: HandleId,
        scope: &BindingScope,
        generation: &str,
    ) -> Result<Arc<ActiveListStream>, WireError> {
        let mut entries = self.list_streams.lock().unwrap_or_else(|e| e.into_inner());
        let (owner, _) = entries.get(&handle).ok_or_else(|| missing("list stream"))?;
        if owner.scope != *scope || owner.generation != generation {
            return Err(denied("list stream"));
        }
        let (_, active) = entries.remove(&handle).ok_or_else(|| missing("list stream"))?;
        Ok(active)
    }

    /// Closes all lease-held handles immediately when a lease is replaced or detached.
    pub(crate) async fn release_all(&self, host: &NativeHost) {
        let list_streams: Vec<_> = std::mem::take(
            &mut *self.list_streams.lock().unwrap_or_else(|e| e.into_inner()),
        )
        .into_iter()
        .collect();
        for (_, (_, active)) in list_streams {
            active.cancel.cancel();
        }
        let files: Vec<_> = std::mem::take(&mut *self.files.lock().unwrap_or_else(|e| e.into_inner()))
            .into_iter()
            .collect();
        let sockets: Vec<_> =
            std::mem::take(&mut *self.sockets.lock().unwrap_or_else(|e| e.into_inner()))
                .into_iter()
                .collect();
        let listeners: Vec<_> =
            std::mem::take(&mut *self.listeners.lock().unwrap_or_else(|e| e.into_inner()))
                .into_iter()
                .collect();
        let udp_sockets: Vec<_> = std::mem::take(
            &mut *self.udp_sockets.lock().unwrap_or_else(|e| e.into_inner()),
        )
        .into_iter()
        .collect();
        for (handle, owner) in files {
            let ctx = OpContext {
                principal: lease_principal(&owner.scope),
                ..OpContext::default()
            };
            let _ = FsApi::close(host, &ctx, handle).await;
        }
        for (handle, owner) in sockets {
            let ctx = OpContext {
                principal: lease_principal(&owner.scope),
                ..OpContext::default()
            };
            let _ = NetApi::close_socket(host, &ctx, handle).await;
        }
        for (handle, owner) in listeners {
            let ctx = OpContext {
                principal: lease_principal(&owner.scope),
                ..OpContext::default()
            };
            let _ = NetApi::close_listener(host, &ctx, handle).await;
        }
        for (handle, owner) in udp_sockets {
            let ctx = OpContext {
                principal: lease_principal(&owner.scope),
                ..OpContext::default()
            };
            let _ = NetApi::close_udp(host, &ctx, handle).await;
        }
    }
}
