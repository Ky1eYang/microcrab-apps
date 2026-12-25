//! Bashkit adapter implementations over runtime-independent host brokers.

use crate::broker::{
    BrokerError, DirItem, EntryKind, EntryStat, NetworkBroker, NetworkHopRequest,
    WorkspaceBroker, is_credential_header, normalize_virtual_path,
};
use async_trait::async_trait;
use bashkit::{
    DirEntry, FileSystem, FileSystemExt, FileType, FsLimits, HttpResponse, HttpTransport,
    HttpTransportError, HttpTransportRequest, Metadata, NetworkAllowlist, ReadCharge,
};
use std::io::{Error as IoError, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, UNIX_EPOCH};

/// Resource ceilings enforced by `BashkitFsAdapter` before materializing bytes.
#[derive(Debug, Clone)]
pub struct FsAdapterLimits {
    pub max_read_bytes: usize,
    pub max_write_bytes: usize,
    pub max_dir_entries: usize,
}

impl Default for FsAdapterLimits {
    fn default() -> Self {
        Self {
            max_read_bytes: 4 * 1024 * 1024,
            max_write_bytes: 4 * 1024 * 1024,
            max_dir_entries: 4096,
        }
    }
}

/// Converts a `BrokerError` into a `bashkit::Error` preserving error kind.
fn broker_err_to_bashkit(err: BrokerError) -> bashkit::Error {
    let kind = match err {
        BrokerError::NotFound(_) | BrokerError::ParentNotFound(_) => ErrorKind::NotFound,
        BrokerError::PermissionDenied(_) | BrokerError::Unavailable(_) => {
            ErrorKind::PermissionDenied
        }
        BrokerError::AlreadyExists(_) => ErrorKind::AlreadyExists,
        BrokerError::TooLarge(_) => ErrorKind::FileTooLarge,
        BrokerError::InvalidPath(_) => ErrorKind::InvalidInput,
        BrokerError::Unsupported(_) => ErrorKind::Unsupported,
        BrokerError::Cancelled(_) => ErrorKind::Interrupted,
        BrokerError::Timeout(_) => ErrorKind::TimedOut,
        BrokerError::IsADirectory(_)
        | BrokerError::NotADirectory(_)
        | BrokerError::DirectoryNotEmpty(_)
        | BrokerError::Io(_) => ErrorKind::Other,
    };
    IoError::new(kind, err.to_string()).into()
}

fn entry_stat_to_metadata(stat: &EntryStat) -> Metadata {
    let file_type = match stat.kind {
        EntryKind::File => FileType::File,
        EntryKind::Directory => FileType::Directory,
        EntryKind::Other => FileType::File,
    };
    let mode = match stat.kind {
        EntryKind::Directory => 0o755,
        _ => 0o644,
    };
    let modified = stat
        .modified_ms
        .map(|ms| UNIX_EPOCH + Duration::from_millis(ms))
        .unwrap_or(UNIX_EPOCH);
    Metadata {
        file_type,
        size: stat.size,
        mode,
        uid: 0,
        gid: 0,
        modified,
        created: modified,
    }
}

fn dir_item_to_entry(item: DirItem) -> DirEntry {
    DirEntry {
        name: item.name,
        metadata: entry_stat_to_metadata(&item.stat),
    }
}

/// `bashkit::FileSystem` backed solely by a trusted Host `WorkspaceBroker`.
pub struct BashkitFsAdapter<B: WorkspaceBroker> {
    broker: Arc<B>,
    limits: FsAdapterLimits,
    cancelled: Arc<AtomicBool>,
}

impl<B: WorkspaceBroker> BashkitFsAdapter<B> {
    pub fn new(broker: Arc<B>, limits: FsAdapterLimits, cancelled: Arc<AtomicBool>) -> Self {
        Self {
            broker,
            limits,
            cancelled,
        }
    }

    fn check_cancelled(&self) -> bashkit::Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(broker_err_to_bashkit(BrokerError::Cancelled(
                "execution cancelled".into(),
            )));
        }
        Ok(())
    }

    fn norm(&self, path: &Path) -> bashkit::Result<String> {
        let raw = path
            .to_str()
            .ok_or_else(|| IoError::new(ErrorKind::InvalidInput, "non-UTF-8 path"))?;
        normalize_virtual_path(raw).map_err(broker_err_to_bashkit)
    }

    async fn read_bounded_internal(
        &self,
        path: &Path,
        max_bytes: usize,
    ) -> bashkit::Result<Vec<u8>> {
        self.check_cancelled()?;
        let norm = self.norm(path)?;
        let stat = self.broker.stat(&norm).await.map_err(broker_err_to_bashkit)?;
        if stat.kind == EntryKind::Directory {
            return Err(IoError::other("is a directory").into());
        }
        if stat.size > max_bytes as u64 {
            return Err(broker_err_to_bashkit(BrokerError::TooLarge(format!(
                "file size {} exceeds read limit {max_bytes}",
                stat.size
            ))));
        }
        let read_limit = max_bytes.saturating_add(1);
        let bytes = self
            .broker
            .read_range(&norm, 0, read_limit)
            .await
            .map_err(broker_err_to_bashkit)?;
        if bytes.len() > max_bytes {
            return Err(broker_err_to_bashkit(BrokerError::TooLarge(format!(
                "file exceeds read limit {max_bytes}"
            ))));
        }
        Ok(bytes)
    }
}

#[async_trait]
impl<B: WorkspaceBroker + 'static> FileSystemExt for BashkitFsAdapter<B> {
    fn limits(&self) -> FsLimits {
        FsLimits::default()
            .max_file_size(self.limits.max_write_bytes as u64)
            .max_total_bytes((self.limits.max_write_bytes as u64).saturating_mul(64))
            .max_file_count(self.limits.max_dir_entries as u64)
    }

    fn backend_kind(&self) -> &'static str {
        "android_l2_broker"
    }
}

#[async_trait]
impl<B: WorkspaceBroker + 'static> FileSystem for BashkitFsAdapter<B> {
    async fn read_file(&self, path: &Path) -> bashkit::Result<Vec<u8>> {
        self.read_bounded_internal(path, self.limits.max_read_bytes)
            .await
    }

    async fn read_file_bounded(
        &self,
        path: &Path,
        charge: ReadCharge<'_>,
    ) -> bashkit::Result<Vec<u8>> {
        let _ = charge;
        self.read_bounded_internal(path, self.limits.max_read_bytes)
            .await
    }

    async fn write_file(&self, path: &Path, content: &[u8]) -> bashkit::Result<()> {
        self.check_cancelled()?;
        if content.len() > self.limits.max_write_bytes {
            return Err(broker_err_to_bashkit(BrokerError::TooLarge(format!(
                "write size {} exceeds limit {}",
                content.len(),
                self.limits.max_write_bytes
            ))));
        }
        let norm = self.norm(path)?;
        self.broker
            .write_file(&norm, content)
            .await
            .map_err(broker_err_to_bashkit)
    }

    async fn append_file(&self, path: &Path, content: &[u8]) -> bashkit::Result<()> {
        self.check_cancelled()?;
        if content.len() > self.limits.max_write_bytes {
            return Err(broker_err_to_bashkit(BrokerError::TooLarge(format!(
                "append size {} exceeds limit {}",
                content.len(),
                self.limits.max_write_bytes
            ))));
        }
        let norm = self.norm(path)?;
        self.broker
            .append_file(&norm, content)
            .await
            .map_err(broker_err_to_bashkit)
    }

    async fn mkdir(&self, path: &Path, recursive: bool) -> bashkit::Result<()> {
        self.check_cancelled()?;
        let norm = self.norm(path)?;
        self.broker
            .mkdir(&norm, recursive)
            .await
            .map_err(broker_err_to_bashkit)
    }

    async fn remove(&self, path: &Path, recursive: bool) -> bashkit::Result<()> {
        self.check_cancelled()?;
        let norm = self.norm(path)?;
        self.broker
            .remove(&norm, recursive)
            .await
            .map_err(broker_err_to_bashkit)
    }

    async fn stat(&self, path: &Path) -> bashkit::Result<Metadata> {
        self.check_cancelled()?;
        let norm = self.norm(path)?;
        let stat = self.broker.stat(&norm).await.map_err(broker_err_to_bashkit)?;
        Ok(entry_stat_to_metadata(&stat))
    }

    async fn read_dir(&self, path: &Path) -> bashkit::Result<Vec<DirEntry>> {
        self.read_dir_limited(path, self.limits.max_dir_entries)
            .await
    }

    async fn read_dir_limited(&self, path: &Path, max_entries: usize) -> bashkit::Result<Vec<DirEntry>> {
        self.check_cancelled()?;
        let norm = self.norm(path)?;
        let cap = max_entries.min(self.limits.max_dir_entries);
        let items = self
            .broker
            .read_dir(&norm, cap)
            .await
            .map_err(broker_err_to_bashkit)?;
        if items.len() > cap {
            return Err(IoError::new(
                ErrorKind::StorageFull,
                "directory entry limit exceeded",
            )
            .into());
        }
        Ok(items.into_iter().map(dir_item_to_entry).collect())
    }

    async fn read_dir_bounded(
        &self,
        path: &Path,
        charge: ReadCharge<'_>,
    ) -> bashkit::Result<Vec<DirEntry>> {
        let _ = charge;
        self.read_dir(path).await
    }

    async fn exists(&self, path: &Path) -> bashkit::Result<bool> {
        self.check_cancelled()?;
        let raw = match path.to_str() {
            Some(s) => s,
            None => return Ok(false),
        };
        let norm = match normalize_virtual_path(raw) {
            Ok(n) => n,
            Err(_) => return Ok(false),
        };
        self.broker
            .exists(&norm)
            .await
            .map_err(broker_err_to_bashkit)
    }

    async fn rename(&self, from: &Path, to: &Path) -> bashkit::Result<()> {
        self.check_cancelled()?;
        let from_norm = self.norm(from)?;
        let to_norm = self.norm(to)?;
        self.broker
            .rename(&from_norm, &to_norm)
            .await
            .map_err(broker_err_to_bashkit)
    }

    async fn copy(&self, from: &Path, to: &Path) -> bashkit::Result<()> {
        let data = self.read_file(from).await?;
        self.write_file(to, &data).await
    }

    async fn symlink(&self, _target: &Path, _link: &Path) -> bashkit::Result<()> {
        Err(IoError::new(ErrorKind::Unsupported, "symlink is not supported").into())
    }

    async fn read_link(&self, _path: &Path) -> bashkit::Result<PathBuf> {
        Err(IoError::new(ErrorKind::Unsupported, "read_link is not supported").into())
    }

    async fn chmod(&self, _path: &Path, _mode: u32) -> bashkit::Result<()> {
        Err(IoError::new(ErrorKind::Unsupported, "chmod is not supported").into())
    }
}

/// `bashkit::HttpTransport` forwarding every hop to a trusted Host `NetworkBroker`.
///
/// No direct socket I/O happens in this adapter. If the broker is revoked,
/// disconnected, or the execution is cancelled, every request fails closed.
pub struct BashkitHttpAdapter<N: NetworkBroker> {
    broker: Arc<N>,
    cancelled: Arc<AtomicBool>,
    allow_credentials: bool,
    max_response_bytes: usize,
}

impl<N: NetworkBroker> BashkitHttpAdapter<N> {
    pub fn new(
        broker: Arc<N>,
        cancelled: Arc<AtomicBool>,
        allow_credentials: bool,
        max_response_bytes: usize,
    ) -> Self {
        Self {
            broker,
            cancelled,
            allow_credentials,
            max_response_bytes,
        }
    }
}

#[async_trait]
impl<N: NetworkBroker + 'static> HttpTransport for BashkitHttpAdapter<N> {
    async fn execute(
        &self,
        request: HttpTransportRequest,
    ) -> Result<HttpResponse, HttpTransportError> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(HttpTransportError::Denied("execution cancelled".into()));
        }

        let headers = if self.allow_credentials {
            request.headers
        } else {
            request
                .headers
                .into_iter()
                .filter(|(k, _)| !is_credential_header(k))
                .collect()
        };

        let effective_max_bytes = request.max_response_bytes.min(self.max_response_bytes);
        let hop = NetworkHopRequest {
            method: request.method.as_str().to_string(),
            url: request.url,
            headers,
            body: request.body,
            timeout_ms: request.timeout.as_millis() as u64,
            connect_timeout_ms: request.connect_timeout.map(|d| d.as_millis() as u64),
            max_response_bytes: effective_max_bytes,
        };

        let resp = self.broker.execute_hop(hop).await.map_err(|err| match err {
            BrokerError::PermissionDenied(m) => HttpTransportError::Denied(m),
            BrokerError::Cancelled(m) => HttpTransportError::Denied(format!("cancelled: {m}")),
            BrokerError::Unavailable(m) => {
                HttpTransportError::Denied(format!("network broker unavailable: {m}"))
            }
            BrokerError::Timeout(_) => HttpTransportError::Timeout,
            BrokerError::TooLarge(m) => HttpTransportError::TooLarge(m),
            other => HttpTransportError::Transport(other.to_string()),
        })?;

        if resp.body.len() > effective_max_bytes {
            return Err(HttpTransportError::TooLarge(format!(
                "response body {} exceeds limit {effective_max_bytes}",
                resp.body.len()
            )));
        }

        Ok(HttpResponse {
            status: resp.status,
            headers: resp.headers,
            body: resp.body,
        })
    }
}

/// SAFETY INVARIANT:
///
/// `block_private_ips(false)` and `allow_all()` are ONLY permitted inside the
/// OS-isolated worker (`android:isolatedProcess="true"`) where direct sockets
/// and DNS are denied by Android UID/SELinux policy, AND every HTTP hop is
/// forcibly routed through a mandatory trusted-host `NetworkBroker` via
/// `BashkitHttpAdapter`.
///
/// Passing `block_private_ips(false)` here prevents Bashkit's in-guest DNS
/// precheck from attempting direct DNS lookups (which fail inside the isolated
/// worker) or rejecting hops before the host broker can return an authoritative
/// per-hop policy decision (or evaluate an explicit test-only allowlist).
pub fn brokered_network_allowlist() -> NetworkAllowlist {
    NetworkAllowlist::allow_all().block_private_ips(false)
}
