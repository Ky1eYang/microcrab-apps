//! Apps-owned durable File adapter over `AppTableKernel`.
//!
//! Layout under `<root>`:
//! - `meta.json` — format version, namespace, writer_epoch, active generation number
//! - `contents/<owner_hash>/<scope_hash>/<digest_hex>` — one immutable raw value per digest
//! - `wal.log` — append-only length+SHA-256 checksummed transaction frames (`O(1)` bytes per append)
//! - `generations/gen-<N>.json` — atomic committed snapshot created only on explicit compaction
//!
//! Every mutation follows the strict 5-step commit order:
//! 1. Validate & prepare against immutable `&g.kernel`
//! 2. Short-circuit idempotent replay with zero disk/WAL writes
//! 3. Stage `content_ops` and append WAL frame under `needs_recovery = true`
//! 4. Clear `needs_recovery = false` once `sync_all` succeeds
//! 5. Publish memory state deterministically via `g.kernel.apply(delta)`

mod leases;

use super::binding::{TargetReceipt, verify_open_binding};
use super::content::DEFAULT_CHUNK_BYTES;
use super::domain::client_tools::{ClientCallRow, ClientCatalogRow, InteractionReceiptRow};
use super::domain::configuration::ConfigurationEntry;
use super::domain::dialogue_reply::{DialogueReplyEntry, DialogueReplyPort};
use super::domain::directory::{
    DirectoryPayload, DirectoryPort, OperationEntry, SessionDescriptor,
};
use super::domain::execution::{ExecutionPinEntry, ExecutionPinKind, ExecutionPinPort};
use super::domain::library::{LibraryMountEntry, LibraryObjectEntry, MountTargetKind};
use super::domain::operations::{OperationPhase, OwnerReceipt, RequestBinding};
use super::domain::ports::{OwnerStorePort, ServerExtensionPort};
use super::domain::server_rows::{DashboardEventRow, RelayKeyRow};
use super::domain::teamwork::TeamworkEntry;
use super::kernel::{AppTableKernel, AppWalDelta, ServerDelta};
use super::orchestrator::quota::verify_library_content_length;
use super::orchestrator::receipts::OwnerMutation;
use super::recovery::{ProjectionRevision, RecoveryPort};
use async_trait::async_trait;
use microcrab_storage::ir::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Independent format version for `FileStorageInstance` (decoupled from SQLite/PG v4).
pub(crate) const FILE_STORE_FORMAT_VERSION: i64 = 3;
const WAL_MAGIC: &[u8; 8] = b"MCF3WAL\0";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct FileMeta {
    pub(crate) format: i64,
    pub(crate) namespace: String,
    pub(crate) writer_epoch: u64,
    pub(crate) generation: u64,
    pub(crate) dashboard_since_ms: Option<u64>,
    #[serde(default)]
    pub(crate) binding: Option<TargetReceipt>,
}

impl FileMeta {
    fn read_checked(
        path: &Path,
        namespace: &str,
        expected_binding: Option<&TargetReceipt>,
    ) -> StoreResult<Self> {
        let bytes = std::fs::read(path)
            .map_err(|e| StoreError::Unavailable(format!("read meta.json: {e}")))?;
        let meta: Self = serde_json::from_slice(&bytes)
            .map_err(|e| StoreError::Unsupported(format!("incompatible meta.json: {e}")))?;
        if meta.format != FILE_STORE_FORMAT_VERSION {
            return Err(StoreError::Unsupported(format!(
                "unsupported file format {}, expected {FILE_STORE_FORMAT_VERSION}",
                meta.format
            )));
        }
        if let Some(binding) = meta.binding {
            binding.validate()?;
        }
        verify_open_binding(meta.binding, expected_binding)?;
        if meta.namespace != namespace {
            return Err(StoreError::DeniedScope(
                "file store namespace mismatch".into(),
            ));
        }
        Ok(meta)
    }
}

fn short_hash_hex(s: &str) -> String {
    Digest32::of_bytes(s.as_bytes()).to_hex()
}

fn write_atomic(path: &Path, bytes: &[u8]) -> StoreResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| StoreError::Unavailable(format!("mkdir failed: {e}")))?;
    }
    let tmp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| StoreError::Unavailable(format!("create tmp failed: {e}")))?;
        f.write_all(bytes)
            .map_err(|e| StoreError::Unavailable(format!("write tmp failed: {e}")))?;
        f.sync_all()
            .map_err(|e| StoreError::Unavailable(format!("sync tmp failed: {e}")))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        StoreError::Unavailable(format!("atomic rename failed: {e}"))
    })
}

fn append_wal_frames(wal_path: &Path, deltas: &[AppWalDelta]) -> StoreResult<u64> {
    if deltas.is_empty() {
        return Ok(0);
    }
    #[cfg(test)]
    let fault = WAL_FAULT.with(std::cell::Cell::take);
    #[cfg(test)]
    if fault == Some(WalFault::BeforeOpen) {
        return Err(StoreError::Unavailable("injected WAL append fault".into()));
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(wal_path)
        .map_err(|e| StoreError::Unavailable(format!("open wal failed: {e}")))?;
    // One frame per transaction. Never recover a prefix of a settlement.
    let payload = serde_json::to_vec(deltas)
        .map_err(|e| StoreError::InvalidInput(format!("encode WAL transaction: {e}")))?;
    let digest = Sha256::digest(&payload);
    let len = payload.len() as u64;
    let body = payload.as_slice();
    // Keep the original header and checksum so recovery sees a genuinely torn transaction.
    #[cfg(test)]
    let body = if fault == Some(WalFault::PartialFrame) {
        &body[..body.len() / 2]
    } else {
        body
    };
    file.write_all(WAL_MAGIC)
        .and_then(|_| file.write_all(&len.to_le_bytes()))
        .and_then(|_| file.write_all(&digest))
        .and_then(|_| file.write_all(body))
        .map_err(|e| StoreError::Unknown(format!("append WAL transaction: {e}")))?;
    let total = 48 + len;
    file.sync_all()
        .map_err(|e| StoreError::Unavailable(format!("wal sync failed: {e}")))?;
    #[cfg(test)]
    if let Some(cut) = fault {
        return Err(StoreError::Unknown(format!(
            "injected WAL fault at {cut:?}"
        )));
    }
    Ok(total)
}

/// A File value has one raw representation. The configured frame width is a
/// processing bound, never a limit on valid multi-frame values or transactions.
fn read_verified_payload(
    file: &mut std::fs::File,
    length: u64,
    expected: &[u8],
    frame_cap: usize,
    label: &str,
) -> StoreResult<Vec<u8>> {
    let len = usize::try_from(length)
        .ok()
        .filter(|&n| n <= isize::MAX as usize)
        .ok_or_else(|| StoreError::Corrupt(format!("{label} length overflow")))?;
    let read_error = |e| StoreError::Corrupt(format!("read {label} failed: {e}"));
    let mismatch = || StoreError::Corrupt(format!("{label} checksum mismatch"));
    if len > frame_cap {
        let start = file.stream_position().map_err(read_error)?;
        let mut hash = Sha256::new();
        let mut scratch = [0u8; 8192];
        let mut remaining = len;
        while remaining != 0 {
            let take = remaining.min(scratch.len()).min(frame_cap);
            file.read_exact(&mut scratch[..take]).map_err(read_error)?;
            hash.update(&scratch[..take]);
            remaining -= take;
        }
        if hash.finalize().as_slice() != expected {
            return Err(mismatch());
        }
        file.seek(SeekFrom::Start(start)).map_err(read_error)?;
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|e| StoreError::ExhaustedBudget(format!("{label} allocation failed: {e}")))?;
    bytes.resize(len, 0);
    file.read_exact(&mut bytes).map_err(read_error)?;
    if Sha256::digest(&bytes).as_slice() != expected {
        return Err(mismatch());
    }
    Ok(bytes)
}

fn open_content(path: &Path) -> StoreResult<Option<(std::fs::File, u64)>> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(StoreError::Unavailable(format!("open content failed: {e}"))),
    };
    let metadata = file
        .metadata()
        .map_err(|e| StoreError::Unavailable(format!("stat content failed: {e}")))?;
    if !metadata.is_file() {
        return Err(StoreError::Corrupt(
            "content object is not a regular file".into(),
        ));
    }
    Ok(Some((file, metadata.len())))
}

fn replay_wal(wal_path: &Path, repair_tail: bool) -> StoreResult<Vec<AppWalDelta>> {
    if !wal_path.exists() {
        return Ok(Vec::new());
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(repair_tail)
        .open(wal_path)
        .map_err(|e| StoreError::Unavailable(format!("open wal for replay: {e}")))?;
    let file_len = file
        .metadata()
        .map_err(|e| StoreError::Unavailable(e.to_string()))?
        .len();
    let mut out = Vec::new();
    let mut valid_end = 0u64;
    let mut header = [0u8; 8 + 8 + 32];
    loop {
        if valid_end == file_len {
            break;
        }
        if file_len - valid_end < header.len() as u64 {
            if repair_tail {
                file.set_len(valid_end)
                    .map_err(|e| StoreError::Unavailable(e.to_string()))?;
                file.sync_all()
                    .map_err(|e| StoreError::Unavailable(e.to_string()))?;
            }
            break;
        }
        file.seek(SeekFrom::Start(valid_end))
            .map_err(|e| StoreError::Unavailable(e.to_string()))?;
        file.read_exact(&mut header)
            .map_err(|e| StoreError::Corrupt(e.to_string()))?;
        if &header[..8] != WAL_MAGIC {
            return Err(StoreError::Corrupt("corrupt WAL frame magic".into()));
        }
        let len = u64::from_le_bytes(header[8..16].try_into().unwrap_or([0; 8]));
        let expected_hash = &header[16..48];
        let frame_end = valid_end
            .checked_add(header.len() as u64)
            .and_then(|v| v.checked_add(len))
            .ok_or_else(|| StoreError::Corrupt("WAL frame length overflow".into()))?;
        if frame_end > file_len {
            if repair_tail {
                file.set_len(valid_end)
                    .map_err(|e| StoreError::Unavailable(e.to_string()))?;
                file.sync_all()
                    .map_err(|e| StoreError::Unavailable(e.to_string()))?;
            }
            break;
        }
        let payload = read_verified_payload(
            &mut file,
            len,
            expected_hash,
            DEFAULT_CHUNK_BYTES,
            "WAL frame",
        )?;
        let group: Vec<AppWalDelta> = serde_json::from_slice(&payload)
            .map_err(|e| StoreError::Corrupt(format!("invalid WAL delta: {e}")))?;
        out.extend(group);
        valid_end = frame_end;
    }
    Ok(out)
}

fn load_kernel(root: &Path, meta: &mut FileMeta, repair_tail: bool) -> StoreResult<AppTableKernel> {
    let mut kernel = if meta.generation > 0 {
        let gen_path = root
            .join("generations")
            .join(format!("gen-{}.json", meta.generation));
        let bytes = std::fs::read(&gen_path)
            .map_err(|e| StoreError::Corrupt(format!("missing generation snapshot: {e}")))?;
        serde_json::from_slice(&bytes)
            .map_err(|e| StoreError::Corrupt(format!("corrupt generation snapshot: {e}")))?
    } else {
        AppTableKernel::default()
    };
    for delta in replay_wal(&root.join("wal.log"), repair_tail)? {
        if let AppWalDelta::Server(ServerDelta::DashboardSince(ms)) = delta
            && meta.dashboard_since_ms.is_none()
        {
            meta.dashboard_since_ms = Some(ms);
        }
        kernel.apply(delta);
    }
    kernel.rebuild_indexes();
    Ok(kernel)
}

struct FileInner {
    meta: FileMeta,
    kernel: AppTableKernel,
    _lease: Option<std::fs::File>,
    wal_bytes_written: u64,
    needs_recovery: bool,
}

/// Durable File-backed `StorageInstance` with atomic generation snapshots and O(1) WAL deltas.
#[derive(Clone)]
pub struct FileStorageInstance {
    root: PathBuf,
    frame_cap: usize,
    read_only: bool,
    inner: Arc<Mutex<FileInner>>,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompactFault {
    BeforeMetaRename,
    BeforeWalTruncate,
    AfterWalTruncate,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WalFault {
    BeforeOpen,
    PartialFrame,
    AfterSyncBeforeAck,
}

#[cfg(test)]
std::thread_local! {
    static COMPACT_FAULT: std::cell::Cell<Option<(CompactFault, Option<u8>)>> = const { std::cell::Cell::new(None) };
    static WAL_FAULT: std::cell::Cell<Option<WalFault>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn inject_wal_fault(fault: WalFault) {
    WAL_FAULT.with(|c| c.set(Some(fault)));
}

#[cfg(test)]
pub(crate) fn inject_compact_fault(fault: Option<CompactFault>) {
    COMPACT_FAULT.with(|c| c.set(fault.map(|cut| (cut, None))));
}

#[cfg(test)]
pub(crate) fn inject_compact_exit(cut: CompactFault, code: u8) {
    COMPACT_FAULT.with(|c| c.set(Some((cut, Some(code)))));
}

#[cfg(test)]
fn take_compact_fault(expected: CompactFault) -> StoreResult<()> {
    COMPACT_FAULT.with(|c| {
        if let Some((cut, exit)) = c.get()
            && cut == expected
        {
            c.set(None);
            if let Some(code) = exit {
                std::process::exit(i32::from(code));
            }
            return Err(StoreError::Unavailable(format!(
                "injected compact fault: {expected:?}"
            )));
        }
        Ok(())
    })
}

impl FileStorageInstance {
    pub fn open(
        root: impl AsRef<Path>,
        namespace: impl Into<String>,
        frame_cap: usize,
    ) -> StoreResult<Self> {
        Self::open_with_binding(root, namespace, frame_cap, None, false)
    }

    pub fn open_managed(
        root: impl AsRef<Path>,
        namespace: impl Into<String>,
        frame_cap: usize,
        expected_binding: &TargetReceipt,
    ) -> StoreResult<Self> {
        Self::open_with_binding(root, namespace, frame_cap, Some(expected_binding), false)
    }

    pub(crate) fn open_managed_bind(
        root: impl AsRef<Path>,
        namespace: impl Into<String>,
        frame_cap: usize,
        receipt: &TargetReceipt,
    ) -> StoreResult<Self> {
        Self::open_with_binding(root, namespace, frame_cap, Some(receipt), true)
    }

    fn open_with_binding(
        root: impl AsRef<Path>,
        namespace: impl Into<String>,
        frame_cap: usize,
        expected_binding: Option<&TargetReceipt>,
        allow_managed_create: bool,
    ) -> StoreResult<Self> {
        let root = root.as_ref().to_path_buf();
        let namespace = namespace.into();
        if namespace.is_empty() || namespace.contains('\0') {
            return Err(StoreError::InvalidInput(
                "namespace must be non-empty".into(),
            ));
        }
        if frame_cap == 0 {
            return Err(StoreError::InvalidInput(
                "frame_cap must be positive".into(),
            ));
        }
        let meta_path = root.join("meta.json");
        if meta_path
            .try_exists()
            .map_err(|e| StoreError::Unavailable(format!("inspect meta.json: {e}")))?
        {
            FileMeta::read_checked(&meta_path, &namespace, expected_binding)?;
        } else if expected_binding.is_some() && !allow_managed_create {
            return Err(StoreError::NotFound(
                "managed file store meta.json missing".into(),
            ));
        }
        let lease = leases::writer(&root)?;
        let mut meta = if meta_path
            .try_exists()
            .map_err(|e| StoreError::Unavailable(format!("inspect meta.json: {e}")))?
        {
            let mut m = FileMeta::read_checked(&meta_path, &namespace, expected_binding)?;
            if !allow_managed_create {
                m.writer_epoch = m.writer_epoch.checked_add(1).ok_or_else(|| {
                    StoreError::ExhaustedBudget("File writer epoch exhausted".into())
                })?;
                write_atomic(
                    &meta_path,
                    &serde_json::to_vec(&m).map_err(|e| StoreError::InvalidInput(e.to_string()))?,
                )?;
            }
            m
        } else {
            if expected_binding.is_some() && !allow_managed_create {
                return Err(StoreError::NotFound(
                    "managed file business store meta.json disappeared before open".into(),
                ));
            }
            // Persist meta.json atomically before creating subdirectories so a crash
            // never leaves an unowned non-empty directory that looks foreign.
            let m = FileMeta {
                format: FILE_STORE_FORMAT_VERSION,
                namespace,
                writer_epoch: 1,
                generation: 0,
                dashboard_since_ms: None,
                binding: expected_binding.copied(),
            };
            write_atomic(
                &meta_path,
                &serde_json::to_vec(&m).map_err(|e| StoreError::InvalidInput(e.to_string()))?,
            )?;
            m
        };
        std::fs::create_dir_all(root.join("generations"))
            .map_err(|e| StoreError::Unavailable(e.to_string()))?;
        std::fs::create_dir_all(root.join("contents"))
            .map_err(|e| StoreError::Unavailable(e.to_string()))?;
        let kernel = load_kernel(&root, &mut meta, true)?;
        Ok(Self {
            root,
            frame_cap,
            read_only: false,
            inner: Arc::new(Mutex::new(FileInner {
                meta,
                kernel,
                _lease: Some(lease),
                wal_bytes_written: 0,
                needs_recovery: false,
            })),
        })
    }

    pub fn open_default(root: impl AsRef<Path>, namespace: impl Into<String>) -> StoreResult<Self> {
        Self::open(root, namespace, DEFAULT_CHUNK_BYTES)
    }

    /// Strict read-only open: never creates directories, lockfiles or repairs WAL tails.
    pub fn open_readonly(
        root: impl AsRef<Path>,
        namespace: impl Into<String>,
        frame_cap: usize,
    ) -> StoreResult<Self> {
        let root = root.as_ref().to_path_buf();
        let namespace = namespace.into();
        if frame_cap == 0 {
            return Err(StoreError::InvalidInput(
                "frame_cap must be positive".into(),
            ));
        }
        let meta_path = root.join("meta.json");
        if !meta_path.exists() {
            return Err(StoreError::NotFound("file store meta.json missing".into()));
        }
        FileMeta::read_checked(&meta_path, &namespace, None)?;
        let lease = leases::reader(&root)?;
        let mut meta = FileMeta::read_checked(&meta_path, &namespace, None)?;
        let kernel = load_kernel(&root, &mut meta, false)?;
        Ok(Self {
            root,
            frame_cap,
            read_only: true,
            inner: Arc::new(Mutex::new(FileInner {
                meta,
                kernel,
                _lease: Some(lease),
                wal_bytes_written: 0,
                needs_recovery: false,
            })),
        })
    }

    pub fn wal_bytes_written(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .wal_bytes_written
    }

    /// Publish one atomic committed generation snapshot and truncate `wal.log`.
    pub fn compact_generation(&self) -> StoreResult<u64> {
        if self.read_only {
            return Err(StoreError::DeniedScope(
                "read-only handle cannot compact".into(),
            ));
        }
        let mut g = self.lock();
        if g._lease.is_none() {
            return Err(StoreError::Unavailable(
                "File storage writer lease released by drain".into(),
            ));
        }
        let _readers = leases::collection(&self.root)?;
        self.compact_locked(&mut g)
    }

    fn compact_locked(&self, g: &mut FileInner) -> StoreResult<u64> {
        if g.needs_recovery {
            return Err(StoreError::Unknown(
                "cannot compact before WAL recovery".into(),
            ));
        }
        let next_gen = g.meta.generation + 1;
        let gen_path = self
            .root
            .join("generations")
            .join(format!("gen-{next_gen}.json"));
        let bytes = g.kernel.to_snapshot_bytes()?;
        write_atomic(&gen_path, &bytes)?;
        #[cfg(test)]
        take_compact_fault(CompactFault::BeforeMetaRename)?;
        g.meta.generation = next_gen;
        write_atomic(
            &self.root.join("meta.json"),
            &serde_json::to_vec(&g.meta).map_err(|e| StoreError::InvalidInput(e.to_string()))?,
        )?;
        #[cfg(test)]
        take_compact_fault(CompactFault::BeforeWalTruncate)?;
        let wal_path = self.root.join("wal.log");
        if wal_path.exists() {
            let f = OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&wal_path)
                .map_err(|e| StoreError::Unavailable(e.to_string()))?;
            #[cfg(test)]
            take_compact_fault(CompactFault::AfterWalTruncate)?;
            f.sync_all()
                .map_err(|e| StoreError::Unavailable(e.to_string()))?;
        }
        for prior in 1..next_gen {
            let path = self
                .root
                .join("generations")
                .join(format!("gen-{prior}.json"));
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(StoreError::Unavailable(format!(
                        "remove stale generation: {e}"
                    )));
                }
            }
        }
        Ok(next_gen)
    }

    fn content_path(&self, domain: &ContentDomain, digest: Digest32) -> PathBuf {
        self.root
            .join("contents")
            .join(short_hash_hex(domain.owner()))
            .join(short_hash_hex(domain.scope_key()))
            .join(digest.to_hex())
    }

    fn ensure_mutable(&self, g: &FileInner, label: &str) -> StoreResult<()> {
        if self.read_only {
            return Err(StoreError::DeniedScope(format!(
                "read-only handle cannot {label}"
            )));
        }
        if g._lease.is_none() {
            return Err(StoreError::Unavailable(
                "File storage writer lease released by drain".into(),
            ));
        }
        if g.needs_recovery {
            return Err(StoreError::Unknown(
                "reopen File store after uncertain append".into(),
            ));
        }
        Ok(())
    }

    fn put_content_file(
        &self,
        g: &mut FileInner,
        domain: &ContentDomain,
        bytes: &[u8],
        writes: &mut WriteCounts,
    ) -> StoreResult<ContentRef> {
        self.ensure_mutable(g, "write content")?;
        domain.validate()?;
        let digest = Digest32::of_bytes(bytes);
        let path = self.content_path(domain, digest);
        if let Some((mut file, len)) = open_content(&path)? {
            if len != bytes.len() as u64 {
                return Err(StoreError::Corrupt(
                    "existing content length mismatch".into(),
                ));
            }
            let mut scratch = [0u8; 8192];
            for part in bytes.chunks(self.frame_cap.min(scratch.len())) {
                file.read_exact(&mut scratch[..part.len()]).map_err(|e| {
                    StoreError::Corrupt(format!("read existing content failed: {e}"))
                })?;
                if &scratch[..part.len()] != part {
                    return Err(StoreError::Corrupt(
                        "content digest collision or corruption".into(),
                    ));
                }
            }
            writes.content_reused_hits += 1;
            return Ok(ContentRef {
                domain: domain.clone(),
                digest,
                length: bytes.len() as u64,
            });
        }
        write_atomic(&path, bytes)?;
        let chunks = if bytes.len() <= self.frame_cap {
            0u64
        } else {
            bytes.len().div_ceil(self.frame_cap) as u64
        };
        writes.rows_inserted += 1 + chunks;
        writes.content_manifests_added += 1;
        writes.content_chunks_added += chunks;
        writes.content_bytes_added += bytes.len() as u64;
        Ok(ContentRef {
            domain: domain.clone(),
            digest,
            length: bytes.len() as u64,
        })
    }

    fn execute_content_ops(
        &self,
        g: &mut FileInner,
        ops: Vec<ContentOp>,
        writes: &mut WriteCounts,
    ) -> StoreResult<()> {
        for op in ops {
            match op {
                ContentOp::Put { domain, bytes } => {
                    let _ = self.put_content_file(g, &domain, &bytes, writes)?;
                }
                ContentOp::VerifyExisting {
                    domain,
                    digest,
                    expected_len,
                } => {
                    domain.validate()?;
                    let actual =
                        open_content(&self.content_path(&domain, digest))?.map(|(_, len)| len);
                    verify_library_content_length(actual, expected_len)?;
                }
            }
        }
        Ok(())
    }

    fn commit_deltas(&self, g: &mut FileInner, deltas: Vec<AppWalDelta>) -> StoreResult<()> {
        self.ensure_mutable(g, "write WAL")?;
        g.needs_recovery = true;
        let written = append_wal_frames(&self.root.join("wal.log"), &deltas).map_err(|e| {
            StoreError::Unknown(format!("observe File store after WAL failure: {e}"))
        })?;
        g.needs_recovery = false;
        g.wal_bytes_written += written;
        for d in deltas {
            g.kernel.apply(d);
        }
        Ok(())
    }

    /// Strict 5-step durable commit: short-circuit zero-write replays, stage content ops,
    /// sync WAL frame under `needs_recovery = true`, clear flag, then apply memory deltas.
    fn execute_prepared<T>(
        &self,
        g: &mut FileInner,
        prepared: PreparedCommit<T, AppWalDelta>,
    ) -> StoreResult<CommitOutcome<T>> {
        if prepared.replayed && prepared.content_ops.is_empty() && prepared.deltas.is_empty() {
            return Ok(CommitOutcome {
                value: prepared.value,
                replayed: true,
                writes: WriteCounts::zero(),
            });
        }
        self.ensure_mutable(g, "commit")?;
        let mut writes = prepared.row_writes;
        self.execute_content_ops(g, prepared.content_ops, &mut writes)?;
        if !prepared.deltas.is_empty() {
            self.commit_deltas(g, prepared.deltas)?;
        }
        Ok(CommitOutcome {
            value: prepared.value,
            replayed: prepared.replayed,
            writes,
        })
    }

    fn ensure_writable(&self) -> StoreResult<()> {
        if self.read_only {
            return Err(StoreError::DeniedScope(
                "read-only handle cannot write".into(),
            ));
        }
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FileInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[async_trait]
impl InstanceAuthority for FileStorageInstance {
    async fn meta(&self) -> StoreResult<StoreMeta> {
        let g = self.lock();
        Ok(StoreMeta {
            namespace: g.meta.namespace.clone(),
            format: g.meta.format as u64,
            writer_epoch: g.meta.writer_epoch,
            dashboard_since_ms: g.meta.dashboard_since_ms,
            durable: true,
        })
    }

    async fn is_durable(&self) -> bool {
        true
    }

    async fn drain(&self) -> StoreResult<()> {
        let mut g = self.lock();
        g._lease.take();
        Ok(())
    }

    async fn get_session_scope(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<(SessionScope, SessionStateKind)>> {
        self.lock()
            .kernel
            .runtime
            .get_session_scope(owner, session_id)
    }

    async fn list_session_descendants(
        &self,
        owner: &OwnerScope,
        root_session: &str,
    ) -> StoreResult<Vec<SessionScope>> {
        Ok(self
            .lock()
            .kernel
            .runtime
            .list_session_descendants(owner, root_session))
    }
}

#[async_trait]
impl ContentPort for FileStorageInstance {
    async fn put_bytes(
        &self,
        domain: &ContentDomain,
        bytes: &[u8],
    ) -> StoreResult<CommitOutcome<ContentRef>> {
        let mut g = self.lock();
        if let ContentDomain::Session { owner, session_id } = domain {
            let _ = g.kernel.runtime.check_live(owner, session_id, true)?;
        }
        let mut writes = WriteCounts::zero();
        let cref = self.put_content_file(&mut g, domain, bytes, &mut writes)?;
        Ok(CommitOutcome {
            replayed: writes.content_manifests_added == 0,
            value: cref,
            writes,
        })
    }

    async fn get_bytes(
        &self,
        domain: &ContentDomain,
        digest: Digest32,
    ) -> StoreResult<Option<Vec<u8>>> {
        domain.validate()?;
        let path = self.content_path(domain, digest);
        let Some((mut file, len)) = open_content(&path)? else {
            return Ok(None);
        };
        read_verified_payload(&mut file, len, digest.as_bytes(), self.frame_cap, "content")
            .map(Some)
    }

    async fn chunk_count(
        &self,
        domain: &ContentDomain,
        digest: Digest32,
    ) -> StoreResult<Option<u64>> {
        domain.validate()?;
        let path = self.content_path(domain, digest);
        let Some((_, len)) = open_content(&path)? else {
            return Ok(None);
        };
        Ok(Some(if len <= self.frame_cap as u64 {
            0
        } else {
            len.div_ceil(self.frame_cap as u64)
        }))
    }
}

#[async_trait]
impl JournalPort for FileStorageInstance {
    async fn get_head(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<JournalHeadEntry>> {
        self.lock()
            .kernel
            .runtime
            .get_journal_head(owner, session_id)
    }

    async fn get_node(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        node: Digest32,
    ) -> StoreResult<Option<HistoryNodeEntry>> {
        self.lock().kernel.runtime.get_node(owner, session_id, node)
    }

    async fn get_commit_witness(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        commit_id: &str,
    ) -> StoreResult<Option<JournalCommitWitness>> {
        self.lock()
            .kernel
            .runtime
            .get_commit_witness(owner, session_id, commit_id)
    }

    async fn get_redo_stack(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        limit: usize,
    ) -> StoreResult<Vec<Digest32>> {
        self.lock()
            .kernel
            .runtime
            .get_redo_stack(owner, session_id, limit)
    }

    async fn commit_history(
        &self,
        commit: HistoryCommit,
    ) -> StoreResult<CommitOutcome<(JournalHeadEntry, JournalCommitWitness)>> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .runtime
            .prepare_commit_history(commit)?
            .map_deltas(AppWalDelta::Runtime);
        self.execute_prepared(&mut g, prepared)
    }

    async fn put_evidence(
        &self,
        evidence: EvidenceSlotRef,
        bytes: &[u8],
    ) -> StoreResult<CommitOutcome<EvidenceSlotRef>> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .runtime
            .prepare_put_evidence(evidence, bytes)?
            .map_deltas(AppWalDelta::Runtime);
        self.execute_prepared(&mut g, prepared)
    }

    async fn get_evidence(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        source_kind: EvidenceSourceKind,
        source_id: &str,
        slot: &str,
    ) -> StoreResult<Option<EvidenceSlotRef>> {
        self.lock()
            .kernel
            .runtime
            .get_evidence(owner, session_id, source_kind, source_id, slot)
    }

    async fn get_latest_travel_intent(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<TravelIntent>> {
        self.lock()
            .kernel
            .runtime
            .get_latest_travel_intent(owner, session_id)
    }

    async fn read_recovery(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        include_versions: bool,
    ) -> StoreResult<Option<RecoveryRead>> {
        self.lock()
            .kernel
            .runtime
            .read_recovery(owner, session_id, include_versions)
    }

    async fn write_recovery(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        update: RecoveryWrite,
    ) -> StoreResult<()> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .runtime
            .prepare_write_recovery(owner, session_id, update)?
            .map_deltas(AppWalDelta::Runtime);
        self.execute_prepared(&mut g, prepared).map(|_| ())
    }
}

#[async_trait]
impl InboxPort for FileStorageInstance {
    async fn init_agent(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: String,
    ) -> StoreResult<CommitOutcome<InboxHeadEntry>> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .runtime
            .prepare_init_agent(owner, session_id, agent)?
            .map_deltas(AppWalDelta::Runtime);
        self.execute_prepared(&mut g, prepared)
    }

    async fn get_head(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<InboxHeadEntry>> {
        self.lock().kernel.runtime.get_inbox_head(owner, session_id)
    }

    async fn admit_message(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: &str,
        message_op: String,
        input_hash: Digest32,
        carrier_bytes: &[u8],
        dialogue_bytes: Option<Vec<u8>>,
    ) -> StoreResult<CommitOutcome<(InboxHeadEntry, InboxMessageEntry)>> {
        #[cfg(test)]
        let mut g = super::load_metrics::file_lock(&self.inner, || self.lock());
        #[cfg(not(test))]
        let mut g = self.lock();
        let prepared = g
            .kernel
            .runtime
            .prepare_admit_message(
                owner,
                session_id,
                agent,
                message_op,
                input_hash,
                carrier_bytes,
                dialogue_bytes,
            )?
            .map_deltas(AppWalDelta::Runtime);
        self.execute_prepared(&mut g, prepared)
    }

    async fn consume_message(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        message_op: &str,
        expected_rev: u64,
    ) -> StoreResult<CommitOutcome<(InboxHeadEntry, InboxMessageEntry)>> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .runtime
            .prepare_consume_message(owner, session_id, message_op, expected_rev)?
            .map_deltas(AppWalDelta::Runtime);
        self.execute_prepared(&mut g, prepared)
    }

    async fn get_message(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        message_op: &str,
    ) -> StoreResult<Option<InboxMessageEntry>> {
        self.lock()
            .kernel
            .runtime
            .get_inbox_message(owner, session_id, message_op)
    }

    async fn list_queued(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<InboxMessageEntry>> {
        self.lock().kernel.runtime.list_queued(owner, session_id)
    }

    async fn list_inbox_messages(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: &str,
        limit: Option<usize>,
    ) -> StoreResult<Vec<InboxMessageEntry>> {
        self.lock()
            .kernel
            .runtime
            .list_inbox_messages(owner, session_id, agent, limit)
    }

    async fn apply_inbox_batch(&self, batch: InboxBatchCommit) -> StoreResult<()> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .runtime
            .prepare_apply_inbox_batch(batch)?
            .map_deltas(AppWalDelta::Runtime);
        self.execute_prepared(&mut g, prepared).map(|_| ())
    }
}

#[async_trait]
impl StreamPort for FileStorageInstance {
    async fn append_event(
        &self,
        key: StreamKey,
        expected_seq: u64,
        origin: String,
        input_hash: Digest32,
        body_bytes: &[u8],
        event_kind: String,
        prev_hash: Option<Digest32>,
        record_hash: Option<Digest32>,
        attempt: Option<String>,
        occurred_ms: u64,
        metrics_bytes: Option<Vec<u8>>,
        display_blocks: Vec<DisplayBlockEntry>,
        display_links: Vec<DisplayLinkEntry>,
        checkpoint_bytes: Option<Vec<u8>>,
    ) -> StoreResult<CommitOutcome<(StreamHeadEntry, StreamEventEntry)>> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .runtime
            .prepare_append_event(
                key,
                expected_seq,
                origin,
                input_hash,
                body_bytes,
                Vec::new(),
                event_kind,
                prev_hash,
                record_hash,
                attempt,
                occurred_ms,
                metrics_bytes,
                display_blocks,
                display_links,
                checkpoint_bytes,
            )?
            .map_deltas(AppWalDelta::Runtime);
        self.execute_prepared(&mut g, prepared)
    }

    async fn get_head(&self, key: &StreamKey) -> StoreResult<Option<StreamHeadEntry>> {
        self.lock().kernel.runtime.get_stream_head(key)
    }

    async fn read_events(
        &self,
        key: &StreamKey,
        after_seq: u64,
        limit: usize,
    ) -> StoreResult<Vec<StreamEventEntry>> {
        self.lock()
            .kernel
            .runtime
            .read_events(key, after_seq, limit)
    }

    async fn advance_usage_checkpoint(
        &self,
        key: &StreamKey,
        expected_checkpoint_seq: u64,
        new_checkpoint_seq: u64,
        summary_bytes: &[u8],
    ) -> StoreResult<CommitOutcome<StreamHeadEntry>> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .runtime
            .prepare_usage_checkpoint(
                key,
                expected_checkpoint_seq,
                new_checkpoint_seq,
                summary_bytes,
            )?
            .map_deltas(AppWalDelta::Runtime);
        self.execute_prepared(&mut g, prepared)
    }

    async fn read_display_block(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        block_id: &str,
    ) -> StoreResult<Option<DisplayBlockEntry>> {
        self.lock()
            .kernel
            .runtime
            .read_display_block(owner, session_id, block_id)
    }

    async fn read_display_link(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        kind: DisplayLinkKind,
        link_key: &str,
    ) -> StoreResult<Option<DisplayLinkEntry>> {
        self.lock()
            .kernel
            .runtime
            .read_display_link(owner, session_id, kind, link_key)
    }

    async fn append_segmented_event(
        &self,
        event: SegmentedEvent<'_>,
    ) -> StoreResult<CommitOutcome<(StreamHeadEntry, StreamEventEntry)>> {
        let fields = event.details.for_stream(event.key.kind, event.input_hash)?;
        let mut g = self.lock();
        let prepared = g
            .kernel
            .runtime
            .prepare_append_event(
                event.key,
                event.expected_seq,
                event.origin,
                event.input_hash,
                event.envelope_bytes,
                event.extra_blobs,
                fields.event_kind,
                fields.prev_hash,
                fields.record_hash,
                fields.attempt,
                event.occurred_ms,
                None,
                fields.blocks,
                fields.links,
                fields.checkpoint,
            )?
            .map_deltas(AppWalDelta::Runtime);
        self.execute_prepared(&mut g, prepared)
    }

    async fn list_display_blocks(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<DisplayBlockEntry>> {
        self.lock()
            .kernel
            .runtime
            .list_display_blocks(owner, session_id)
    }

    async fn list_display_links(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<DisplayLinkEntry>> {
        self.lock()
            .kernel
            .runtime
            .list_display_links(owner, session_id)
    }
}

#[async_trait]
impl DirectoryPort for FileStorageInstance {
    async fn admit_session(
        &self,
        scope: SessionScope,
        agent: Option<String>,
        title: String,
        settings_bytes: Option<Vec<u8>>,
        creator_bytes: Option<Vec<u8>>,
        binding: RequestBinding,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<(SessionDescriptor, OperationEntry)>> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_admit_session(
            scope,
            agent,
            title,
            settings_bytes,
            creator_bytes,
            binding,
            now_ms,
        )?;
        self.execute_prepared(&mut g, prepared)
    }

    async fn get_session(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<SessionDescriptor>> {
        self.lock().kernel.server.get_session(owner, session_id)
    }

    async fn list_sessions(&self, owner: &OwnerScope) -> StoreResult<Vec<SessionDescriptor>> {
        Ok(self.lock().kernel.server.list_sessions(owner))
    }

    async fn list_descendants(
        &self,
        owner: &OwnerScope,
        root_session: &str,
    ) -> StoreResult<Vec<SessionDescriptor>> {
        Ok(self
            .lock()
            .kernel
            .server
            .list_descendants(owner, root_session))
    }

    async fn get_operation(
        &self,
        owner: &OwnerScope,
        op_id: &str,
    ) -> StoreResult<Option<OperationEntry>> {
        self.lock().kernel.server.get_operation(owner, op_id)
    }

    async fn settle_session_operation(
        &self,
        owner: &OwnerScope,
        op_id: &str,
        expected_op_rev: u64,
        expected_session_rev: u64,
        new_session_state: SessionStateKind,
        settings: Option<DirectoryPayload>,
        phase: OperationPhase,
        result: Option<DirectoryPayload>,
        error_code: Option<String>,
        settled_commit: Option<String>,
        expected_journal_rev: Option<u64>,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<(SessionDescriptor, OperationEntry)>> {
        let mut g = self.lock();
        let prepared = g.kernel.prepare_settle_session_operation(
            owner,
            op_id,
            expected_op_rev,
            expected_session_rev,
            new_session_state,
            settings,
            phase,
            result,
            error_code,
            settled_commit,
            expected_journal_rev,
            now_ms,
        )?;
        self.execute_prepared(&mut g, prepared)
    }

    async fn expire_operation_result(
        &self,
        owner: &OwnerScope,
        op_id: &str,
    ) -> StoreResult<CommitOutcome<OperationEntry>> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_expire_operation_result(owner, op_id)?;
        self.execute_prepared(&mut g, prepared)
    }

    async fn execute_owner_operation(
        &self,
        binding: RequestBinding,
        receipt: OwnerReceipt,
        phase: OperationPhase,
        error_code: Option<String>,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<OperationEntry>> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_execute_owner_operation(binding, receipt, phase, error_code, now_ms)?;
        self.execute_prepared(&mut g, prepared)
    }

    async fn transition_session_lifecycle(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        expected_rev: u64,
        target: SessionStateKind,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<SessionDescriptor>> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_transition_session_lifecycle(
            owner,
            session_id,
            expected_rev,
            target,
            now_ms,
        )?;
        self.execute_prepared(&mut g, prepared)
    }
}

#[async_trait]
impl ExecutionPinPort for FileStorageInstance {
    async fn put_pin(
        &self,
        entry: ExecutionPinEntry,
    ) -> StoreResult<CommitOutcome<ExecutionPinEntry>> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_put_pin(entry)?;
        self.execute_prepared(&mut g, prepared)
    }

    async fn get_pin(
        &self,
        owner: &OwnerScope,
        kind: ExecutionPinKind,
        binding: &str,
    ) -> StoreResult<Option<ExecutionPinEntry>> {
        Ok(self.lock().kernel.server.get_pin(owner, kind, binding))
    }
}

#[async_trait]
impl DialogueReplyPort for FileStorageInstance {
    async fn transition_reply(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: &str,
        reply_id: String,
        expected_rev: u64,
        next_state: String,
        body_bytes: &[u8],
    ) -> StoreResult<CommitOutcome<DialogueReplyEntry>> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_transition_reply(
            owner,
            session_id,
            agent,
            reply_id,
            expected_rev,
            next_state,
            body_bytes,
        )?;
        self.execute_prepared(&mut g, prepared)
    }
}

#[async_trait]
impl OwnerStorePort for FileStorageInstance {
    async fn cas_configuration(
        &self,
        owner: &OwnerScope,
        kind: String,
        target: String,
        expected_rev: u64,
        deleted: bool,
        value_bytes: Option<Vec<u8>>,
    ) -> StoreResult<CommitOutcome<ConfigurationEntry>> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_cas_configuration(
            owner,
            kind,
            target,
            expected_rev,
            deleted,
            value_bytes,
        )?;
        self.execute_prepared(&mut g, prepared)
    }

    async fn get_configuration(
        &self,
        owner: &OwnerScope,
        kind: &str,
        target: &str,
    ) -> StoreResult<Option<ConfigurationEntry>> {
        Ok(self
            .lock()
            .kernel
            .server
            .get_configuration(owner, kind, target))
    }

    async fn put_teamwork(
        &self,
        entry: TeamworkEntry,
        expected_rev: u64,
    ) -> StoreResult<CommitOutcome<TeamworkEntry>> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_put_teamwork(entry, expected_rev)?;
        self.execute_prepared(&mut g, prepared)
    }

    async fn get_teamwork(
        &self,
        owner: &OwnerScope,
        team_id: &str,
    ) -> StoreResult<Option<TeamworkEntry>> {
        Ok(self.lock().kernel.server.get_teamwork(owner, team_id))
    }

    async fn put_library_object(
        &self,
        entry: LibraryObjectEntry,
        bytes: Option<&[u8]>,
        quota_limit_bytes: u64,
    ) -> StoreResult<CommitOutcome<LibraryObjectEntry>> {
        let mut g = self.lock();
        let prepared =
            g.kernel
                .server
                .prepare_put_library_object(entry, bytes, quota_limit_bytes)?;
        self.execute_prepared(&mut g, prepared)
    }

    async fn get_library_object(
        &self,
        owner: &OwnerScope,
        object_id: &str,
    ) -> StoreResult<Option<LibraryObjectEntry>> {
        Ok(self
            .lock()
            .kernel
            .server
            .get_library_object(owner, object_id))
    }

    async fn delete_library_object(
        &self,
        owner: &OwnerScope,
        object_id: &str,
    ) -> StoreResult<CommitOutcome<bool>> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_delete_library_object(owner, object_id)?;
        self.execute_prepared(&mut g, prepared)
    }

    async fn mount_library(
        &self,
        mount: LibraryMountEntry,
    ) -> StoreResult<CommitOutcome<LibraryMountEntry>> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_mount_library(mount)?;
        self.execute_prepared(&mut g, prepared)
    }

    async fn unmount_library(
        &self,
        owner: &OwnerScope,
        target_kind: MountTargetKind,
        target_id: &str,
        object_id: &str,
    ) -> StoreResult<CommitOutcome<bool>> {
        let mut g = self.lock();
        let prepared =
            g.kernel
                .server
                .prepare_unmount_library(owner, target_kind, target_id, object_id)?;
        self.execute_prepared(&mut g, prepared)
    }

    async fn owner_library_bytes(&self, owner: &OwnerScope) -> StoreResult<u64> {
        Ok(self.lock().kernel.server.owner_library_bytes(owner))
    }
}

#[async_trait]
impl ServerExtensionPort for FileStorageInstance {
    async fn get_or_init_dashboard_since(&self, default_ms: u64) -> StoreResult<u64> {
        let mut g = self.lock();
        if let Some(ms) = g.meta.dashboard_since_ms {
            return Ok(ms);
        }
        if self.read_only {
            return Ok(default_ms);
        }
        self.ensure_mutable(&g, "initialize dashboard_since_ms")?;
        g.meta.dashboard_since_ms = Some(default_ms);
        let meta_bytes =
            serde_json::to_vec(&g.meta).map_err(|e| StoreError::InvalidInput(e.to_string()))?;
        write_atomic(&self.root.join("meta.json"), &meta_bytes)?;
        self.commit_deltas(
            &mut g,
            vec![AppWalDelta::Server(ServerDelta::DashboardSince(default_ms))],
        )?;
        Ok(default_ms)
    }

    async fn record_dashboard_events(
        &self,
        owner: &OwnerScope,
        rows: Vec<DashboardEventRow>,
        cutoff_ms: u64,
        capacity: usize,
    ) -> StoreResult<u64> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_record_dashboard_events(owner, rows, cutoff_ms, capacity)?;
        Ok(self.execute_prepared(&mut g, prepared)?.value)
    }

    async fn read_dashboard_events(
        &self,
        owner: &OwnerScope,
        cutoff_ms: u64,
        limit: usize,
    ) -> StoreResult<Vec<DashboardEventRow>> {
        Ok(self
            .lock()
            .kernel
            .server
            .read_dashboard_events(owner, cutoff_ms, limit))
    }

    async fn read_all_dashboard_events(
        &self,
        cutoff_ms: u64,
        limit: usize,
    ) -> StoreResult<Vec<crate::storage::domain::server_rows::AggregateDashboardEventRow>> {
        Ok(self
            .lock()
            .kernel
            .server
            .read_all_dashboard_events(cutoff_ms, limit))
    }

    async fn count_sessions_aggregate(
        &self,
    ) -> StoreResult<crate::storage::domain::server_rows::SessionAggregateCounts> {
        Ok(self.lock().kernel.server.count_sessions_aggregate())
    }

    async fn prune_dashboard_events(&self, cutoff_ms: u64) -> StoreResult<u64> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_prune_dashboard_events(cutoff_ms);
        Ok(self.execute_prepared(&mut g, prepared)?.value)
    }

    async fn lookup_relay_key(&self, digest: Digest32) -> StoreResult<Option<RelayKeyRow>> {
        Ok(self.lock().kernel.server.lookup_relay_key(digest))
    }

    async fn list_relay_keys(
        &self,
        owner: &OwnerScope,
        limit: usize,
    ) -> StoreResult<Vec<RelayKeyRow>> {
        self.lock().kernel.server.list_relay_keys(owner, limit)
    }

    async fn create_relay_key(&self, row: RelayKeyRow, max_per_owner: usize) -> StoreResult<()> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_create_relay_key(row, max_per_owner)?;
        self.execute_prepared(&mut g, prepared).map(|_| ())
    }

    async fn update_relay_key(
        &self,
        owner: &OwnerScope,
        key_id: &str,
        expected_rev: u64,
        credential_bytes: Vec<u8>,
    ) -> StoreResult<RelayKeyRow> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_update_relay_key(
            owner,
            key_id,
            expected_rev,
            credential_bytes,
        )?;
        Ok(self.execute_prepared(&mut g, prepared)?.value)
    }

    async fn delete_relay_key(
        &self,
        owner: &OwnerScope,
        key_id: &str,
        expected_rev: u64,
    ) -> StoreResult<()> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_delete_relay_key(owner, key_id, expected_rev)?;
        self.execute_prepared(&mut g, prepared).map(|_| ())
    }

    async fn touch_relay_key(
        &self,
        owner: &OwnerScope,
        key_id: &str,
        updater: Box<dyn FnOnce(Vec<u8>) -> Option<Vec<u8>> + Send + 'static>,
    ) -> StoreResult<bool> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_touch_relay_key(owner, key_id, updater);
        Ok(self.execute_prepared(&mut g, prepared)?.value)
    }

    async fn put_client_catalog(&self, row: ClientCatalogRow) -> StoreResult<()> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_put_client_catalog(row)?;
        self.execute_prepared(&mut g, prepared).map(|_| ())
    }

    async fn list_client_catalogs(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<ClientCatalogRow>> {
        Ok(self
            .lock()
            .kernel
            .server
            .list_client_catalogs(owner, session_id))
    }

    async fn commit_client_batch(
        &self,
        calls: Vec<ClientCallRow>,
        receipts: Vec<InteractionReceiptRow>,
    ) -> StoreResult<()> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_commit_client_batch(calls, receipts)?;
        self.execute_prepared(&mut g, prepared).map(|_| ())
    }

    async fn list_client_calls(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<ClientCallRow>> {
        Ok(self
            .lock()
            .kernel
            .server
            .list_client_calls(owner, session_id))
    }

    async fn record_interaction_receipt(&self, row: InteractionReceiptRow) -> StoreResult<bool> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_record_interaction_receipt(row)?;
        Ok(self.execute_prepared(&mut g, prepared)?.value)
    }

    async fn get_interaction_receipt(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        kind: &str,
        decision_id: &str,
    ) -> StoreResult<Option<InteractionReceiptRow>> {
        Ok(self
            .lock()
            .kernel
            .server
            .get_interaction_receipt(owner, session_id, kind, decision_id))
    }

    async fn list_interaction_receipts(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        kind: Option<&str>,
    ) -> StoreResult<Vec<InteractionReceiptRow>> {
        Ok(self
            .lock()
            .kernel
            .server
            .list_interaction_receipts(owner, session_id, kind))
    }

    async fn session_owner_global(&self, session_id: &str) -> StoreResult<Option<String>> {
        Ok(self.lock().kernel.server.session_owner_global(session_id))
    }

    async fn list_children_page(
        &self,
        owner: &OwnerScope,
        parent_session: &str,
        after_sid: Option<&str>,
        limit: usize,
    ) -> StoreResult<Vec<String>> {
        Ok(self
            .lock()
            .kernel
            .server
            .list_children_page(owner, parent_session, after_sid, limit))
    }

    async fn list_configurations(
        &self,
        owner: &OwnerScope,
        kind: &str,
    ) -> StoreResult<Vec<ConfigurationEntry>> {
        Ok(self.lock().kernel.server.list_configurations(owner, kind))
    }

    async fn list_teamworks(&self, owner: &OwnerScope) -> StoreResult<Vec<TeamworkEntry>> {
        Ok(self.lock().kernel.server.list_teamworks(owner))
    }

    async fn delete_teamwork(
        &self,
        owner: &OwnerScope,
        team_id: &str,
        expected_rev: u64,
    ) -> StoreResult<bool> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_delete_teamwork(owner, team_id, expected_rev)?;
        Ok(self.execute_prepared(&mut g, prepared)?.value)
    }

    async fn read_library_blob(
        &self,
        owner: &OwnerScope,
        id: &str,
    ) -> StoreResult<Option<Vec<u8>>> {
        let domain = ContentDomain::OwnerLibrary {
            owner: owner.owner.clone(),
        };
        domain.validate()?;
        validate_id("library object", id)?;
        let g = self.lock();
        let Some(entry) = g
            .kernel
            .server
            .library_objects
            .get(&format!("{}\0{id}", owner.owner))
        else {
            return Ok(None);
        };
        let Some(digest) = entry.digest else {
            return Ok(None);
        };
        let (mut file, len) = open_content(&self.content_path(&domain, digest))?
            .ok_or_else(|| StoreError::Corrupt("library content missing".into()))?;
        if len != entry.logical_bytes {
            return Err(StoreError::Corrupt(
                "library content length mismatch".into(),
            ));
        }
        // The open descriptor pins the selected bytes even after an unlink.
        drop(g);
        read_verified_payload(
            &mut file,
            len,
            digest.as_bytes(),
            self.frame_cap,
            "library content",
        )
        .map(Some)
    }

    async fn collect_library_content(
        &self,
        owner: &OwnerScope,
        digest: Digest32,
    ) -> StoreResult<bool> {
        self.ensure_writable()?;
        let domain = ContentDomain::OwnerLibrary {
            owner: owner.owner.clone(),
        };
        domain.validate()?;
        let g = self.lock();
        self.ensure_mutable(&g, "collect content")?;
        if g.kernel
            .server
            .library_objects
            .values()
            .any(|entry| entry.owner == owner.owner && entry.digest == Some(digest))
        {
            return Ok(false);
        }
        let _readers = leases::collection(&self.root)?;
        let path = self.content_path(&domain, digest);
        let io = |e| StoreError::Unavailable(format!("collect File library content: {e}"));
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(io(e)),
        };
        let expected = self
            .root
            .canonicalize()
            .map_err(io)?
            .join("contents")
            .join(short_hash_hex(domain.owner()))
            .join(short_hash_hex(""))
            .join(digest.to_hex());
        if !meta.file_type().is_file() || path.canonicalize().map_err(io)? != expected {
            return Err(StoreError::DeniedScope("library content redirected".into()));
        }
        std::fs::remove_file(expected).map_err(io)?;
        Ok(true)
    }

    async fn list_library_objects(
        &self,
        owner: &OwnerScope,
    ) -> StoreResult<Vec<LibraryObjectEntry>> {
        Ok(self.lock().kernel.server.list_library_objects(owner))
    }

    async fn list_library_mounts(&self, owner: &OwnerScope) -> StoreResult<Vec<LibraryMountEntry>> {
        Ok(self.lock().kernel.server.list_library_mounts(owner))
    }

    async fn list_pins_by_kind(
        &self,
        owner: &OwnerScope,
        kind: ExecutionPinKind,
    ) -> StoreResult<Vec<ExecutionPinEntry>> {
        Ok(self.lock().kernel.server.list_pins_by_kind(owner, kind))
    }

    async fn list_session_operations(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<OperationEntry>> {
        Ok(self
            .lock()
            .kernel
            .server
            .list_session_operations(owner, session_id))
    }

    async fn upsert_directory_session(
        &self,
        scope: SessionScope,
        agent: Option<String>,
        title: String,
        pending_op: Option<String>,
        archived: bool,
        state: SessionStateKind,
        is_create: bool,
        expected_rev: u64,
        next_rev: u64,
        settings: DirectoryPayload,
        created_ms: u64,
        updated_ms: u64,
    ) -> StoreResult<()> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_upsert_directory_session(
            scope,
            agent,
            title,
            pending_op,
            archived,
            state,
            is_create,
            expected_rev,
            next_rev,
            settings,
            created_ms,
            updated_ms,
        )?;
        self.execute_prepared(&mut g, prepared).map(|_| ())
    }

    async fn upsert_directory_operation(
        &self,
        binding: RequestBinding,
        phase: OperationPhase,
        is_create: bool,
        expected_rev: u64,
        next_rev: u64,
        result: Option<DirectoryPayload>,
        error_code: Option<String>,
        created_ms: u64,
        updated_ms: u64,
    ) -> StoreResult<()> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_upsert_directory_operation(
            binding,
            phase,
            is_create,
            expected_rev,
            next_rev,
            result,
            error_code,
            created_ms,
            updated_ms,
        )?;
        self.execute_prepared(&mut g, prepared).map(|_| ())
    }

    async fn verify_purge_eligible(
        &self,
        owner: &OwnerScope,
        root: &str,
    ) -> StoreResult<Vec<StreamKey>> {
        Ok(self.lock().kernel.verify_purge_eligible(owner, root)?.1)
    }

    async fn purge_retired_root(&self, owner: &OwnerScope, root: &str) -> StoreResult<()> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let (ids, pending) = g.kernel.verify_purge_eligible(owner, root)?;
        if !pending.is_empty() {
            return Err(StoreError::Pending(
                "project outstanding usage before purge".into(),
            ));
        }
        let _readers = leases::collection(&self.root)?;
        self.commit_deltas(
            &mut g,
            ids.iter()
                .map(|sid| {
                    AppWalDelta::Server(ServerDelta::PurgeSession {
                        owner: owner.owner.clone(),
                        sid: sid.clone(),
                    })
                })
                .collect(),
        )?;
        // The WAL tombstone is durable. Repack before reclaiming bytes, so
        // interrupted cleanup can always retry using the same identity fence.
        self.compact_locked(&mut g)?;
        for sid in ids {
            let base = self
                .root
                .join("contents")
                .join(short_hash_hex(&owner.owner));
            let directory = base.join(short_hash_hex(&sid));
            if directory.exists() {
                let canonical = directory
                    .canonicalize()
                    .map_err(|e| StoreError::Unavailable(e.to_string()))?;
                let root_path = self
                    .root
                    .canonicalize()
                    .map_err(|e| StoreError::Unavailable(e.to_string()))?;
                if canonical
                    != root_path
                        .join("contents")
                        .join(short_hash_hex(&owner.owner))
                        .join(short_hash_hex(&sid))
                {
                    return Err(StoreError::DeniedScope(
                        "session contents redirected".into(),
                    ));
                }
                std::fs::remove_dir_all(&canonical)
                    .map_err(|e| StoreError::Unavailable(format!("remove session bytes: {e}")))?;
            }
        }
        Ok(())
    }

    async fn retire_directory_session(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        expected_rev: u64,
        now_ms: u64,
    ) -> StoreResult<usize> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let prepared =
            g.kernel
                .prepare_retire_directory_session(owner, session_id, expected_rev, now_ms)?;
        Ok(self.execute_prepared(&mut g, prepared)?.value)
    }

    async fn get_dialogue_reply(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: &str,
        reply_id: &str,
    ) -> StoreResult<Option<DialogueReplyEntry>> {
        self.lock()
            .kernel
            .server
            .get_dialogue_reply(owner, session_id, agent, reply_id)
    }

    async fn ensure_child_session(&self, scope: SessionScope, now_ms: u64) -> StoreResult<()> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_ensure_child_session(scope, now_ms)?;
        self.execute_prepared(&mut g, prepared).map(|_| ())
    }

    async fn list_retiring_sessions(&self) -> StoreResult<Vec<(String, String)>> {
        Ok(self.lock().kernel.server.list_retiring_sessions())
    }

    async fn create_library_object_with_mounts(
        &self,
        entry: LibraryObjectEntry,
        bytes: Option<&[u8]>,
        max_user_entries: u64,
        max_user_bytes: u64,
        session_mount: Option<&str>,
        project_mount: Option<&str>,
    ) -> StoreResult<LibraryObjectEntry> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_create_library_object_with_mounts(
            entry,
            bytes,
            max_user_entries,
            max_user_bytes,
            session_mount,
            project_mount,
        )?;
        Ok(self.execute_prepared(&mut g, prepared)?.value)
    }

    async fn advance_dashboard_through(
        &self,
        key: &StreamKey,
        expected: Option<u64>,
        next_seq: u64,
    ) -> StoreResult<u64> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let prepared = g
            .kernel
            .prepare_advance_dashboard_through(key, expected, next_seq)?;
        Ok(self.execute_prepared(&mut g, prepared)?.value)
    }

    async fn cas_library_object(
        &self,
        entry: LibraryObjectEntry,
        bytes: Option<&[u8]>,
        quota_limit_bytes: u64,
        expected_revision: &str,
    ) -> StoreResult<CommitOutcome<LibraryObjectEntry>> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_cas_library_object(
            entry,
            bytes,
            quota_limit_bytes,
            expected_revision,
        )?;
        self.execute_prepared(&mut g, prepared)
    }

    async fn execute_owner_mutation_with_op(
        &self,
        binding: RequestBinding,
        mutation: OwnerMutation,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<OwnerReceipt>> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_execute_owner_mutation_with_op(binding, mutation, now_ms)?;
        self.execute_prepared(&mut g, prepared)
    }

    async fn project_usage_to_dashboard(
        &self,
        key: &StreamKey,
        expected_through: Option<u64>,
        next_through: u64,
        rows: Vec<DashboardEventRow>,
        cutoff_ms: u64,
        capacity: usize,
    ) -> StoreResult<u64> {
        self.ensure_writable()?;
        let mut g = self.lock();
        let prepared = g.kernel.prepare_project_usage_to_dashboard(
            key,
            expected_through,
            next_through,
            rows,
            cutoff_ms,
            capacity,
        )?;
        Ok(self.execute_prepared(&mut g, prepared)?.value)
    }

    async fn list_lagging_usage_streams(&self, limit: usize) -> StoreResult<Vec<StreamKey>> {
        Ok(self.lock().kernel.list_lagging_usage_streams(limit))
    }
}

#[async_trait]
impl RecoveryPort for FileStorageInstance {
    async fn projection_revision(
        &self,
        owner: &OwnerScope,
        sid: &str,
    ) -> StoreResult<Option<ProjectionRevision>> {
        self.lock().kernel.projection_revision(owner, sid)
    }
}

#[cfg(test)]
mod tests {
    use super::super::domain::operations::TargetKind;
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn torn_transaction_never_recovers_a_prefix() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("wal.log");
        append_wal_frames(
            &path,
            &[AppWalDelta::Server(ServerDelta::DashboardSince(7))],
        )
        .unwrap();
        let start = std::fs::metadata(&path).unwrap().len();
        append_wal_frames(
            &path,
            &[
                AppWalDelta::Server(ServerDelta::OwnerBytes {
                    owner: "alice".into(),
                    bytes: 10,
                }),
                AppWalDelta::Server(ServerDelta::DashboardSince(8)),
            ],
        )
        .unwrap();
        assert_eq!(replay_wal(&path, false).unwrap().len(), 3);
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        for cut in (start..file.metadata().unwrap().len()).rev() {
            file.set_len(cut).unwrap();
            assert!(matches!(
                replay_wal(&path, false).unwrap().as_slice(),
                [AppWalDelta::Server(ServerDelta::DashboardSince(7))]
            ));
        }
    }

    #[tokio::test]
    async fn file_store_reopens_compacts_generation_and_handles_torn_wal_tail() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path().join("store");
        let owner = OwnerScope::new("alice").expect("owner");
        let wal_before_replay;
        {
            let f = FileStorageInstance::open(&root, "ns-file", 64).expect("open");
            let scope = SessionScope {
                owner: "alice".into(),
                root_session: "s1".into(),
                session_id: "s1".into(),
                parent_session: None,
                project_id: None,
            };
            let binding = RequestBinding {
                op_id: "op-1".into(),
                owner: "alice".into(),
                target_kind: TargetKind::Session,
                session_id: Some("s1".into()),
                subject: None,
                method: "session.create".into(),
                input_hash: Digest32::of_bytes(b"in"),
            };
            let adm = f
                .admit_session(
                    scope,
                    None,
                    "t".into(),
                    Some(b"{}".to_vec()),
                    None,
                    binding.clone(),
                    1,
                )
                .await
                .expect("admit");
            assert!(!adm.replayed);
            let wal_after_first = f.wal_bytes_written();
            assert!(wal_after_first > 0);
            let replay = f
                .admit_session(
                    adm.value.0.scope.clone(),
                    None,
                    "t".into(),
                    Some(b"{}".to_vec()),
                    None,
                    binding,
                    2,
                )
                .await
                .expect("replay");
            assert!(replay.replayed);
            assert_eq!(f.wal_bytes_written(), wal_after_first);

            f.settle_session_operation(
                &owner,
                "op-1",
                adm.value.1.rev,
                adm.value.0.rev,
                SessionStateKind::Ready,
                None,
                OperationPhase::Succeeded,
                None,
                None,
                None,
                None,
                3,
            )
            .await
            .expect("settle");

            assert_eq!(f.compact_generation().expect("compact"), 1);
            wal_before_replay = f.wal_bytes_written();
        }
        assert!(wal_before_replay > 0);

        {
            let mut w = OpenOptions::new()
                .append(true)
                .open(root.join("wal.log"))
                .expect("open wal");
            w.write_all(b"MCF").expect("torn");
        }
        let len_with_torn = std::fs::metadata(root.join("wal.log")).expect("meta").len();
        let ro = FileStorageInstance::open_readonly(&root, "ns-file", 64).expect("ro");
        assert_eq!(
            std::fs::metadata(root.join("wal.log"))
                .expect("meta2")
                .len(),
            len_with_torn,
            "readonly must not repair or truncate WAL"
        );
        assert_eq!(
            ro.get_session(&owner, "s1")
                .await
                .expect("get")
                .expect("present")
                .state,
            SessionStateKind::Ready
        );
        let rw = FileStorageInstance::open(&root, "ns-file", 64).expect("rw repair");
        assert_eq!(
            std::fs::metadata(root.join("wal.log"))
                .expect("meta3")
                .len(),
            0,
            "writer open repairs torn tail after generation"
        );
        assert_eq!(rw.meta().await.expect("meta").writer_epoch, 2);
    }
}
