//! Single-instance SQLite 30-table adapter implementing `crate::storage::domain::ports::StorageInstance`.
//!
//! Architecture invariants:
//! - One bounded writer thread per canonical database path (`mpsc::sync_channel`).
//! - `PRAGMA foreign_keys = ON`, `journal_mode = WAL`, `synchronous = FULL`.
//! - Fresh-store bootstrap only: old, mixed or unknown schemas are refused before any write.
//! - Read-only inspection (`open_readonly`) never creates files, schemas or writers.

pub mod comms;
pub mod directory;
pub mod ext;
pub mod journal;
pub mod owner;

#[cfg(test)]
mod tests;

mod recovery;
use super::binding::{TargetReceipt, verify_open_binding};
use super::content::{
    ContentAssembly, DEFAULT_CHUNK_BYTES, MAX_ENCODED_FRAME_OVERHEAD, checked_chunk_count,
    prepare_content,
};
use super::schema::{Engine, SCHEMA_FORMAT_VERSION, render_ddl};
use crate::storage::domain::directory::DirectoryPort;
use crate::storage::sql::codecs::parse_session_state;
use async_trait::async_trait;
use microcrab_storage::ir::*;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, params};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::sync::{RwLock, Semaphore};

const DEFAULT_WRITER_QUEUE_CAP: usize = 256;
const DEFAULT_BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_READER_POOL_CAP: usize = 8;
const WAL_SIZE_LIMIT_BYTES: i64 = 16 * 1024 * 1024;
const WRITER_CACHE_KIB: i64 = -16384;
const READER_CACHE_KIB: i64 = -4096;
const MAINT_WRITE_INTERVAL: u32 = 8;
const FORCE_MAINT_WRITE_INTERVAL: u32 = 256;
const MAINT_VACUUM_PAGES: i64 = 64;
const DRAIN_VACUUM_PAGES: i64 = 256;

type WriteTask = Box<dyn FnOnce(&mut Connection) + Send + 'static>;

enum WriterCmd {
    Exec(WriteTask),
    Shutdown(oneshot::Sender<()>),
}

enum Shutdown {
    Pending(oneshot::Receiver<()>),
    Finished(StoreResult<()>),
}

/// Durable SQLite instance backing all 30 approved tables through one bounded writer.
#[derive(Clone)]
pub struct SqliteStorageInstance {
    db_path: PathBuf,
    namespace: String,
    frame_cap: usize,
    read_only: bool,
    writer_epoch: u64,
    writer: Option<mpsc::SyncSender<WriterCmd>>,
    readers: Arc<Semaphore>,
    reader_pool: Arc<std::sync::Mutex<Vec<Connection>>>,
    // A queued task keeps its read guard until the writer has finished.
    shutdown: Arc<RwLock<Option<Shutdown>>>,
}

impl SqliteStorageInstance {
    /// Open or bootstrap a fresh writable 30-table SQLite database (unmanaged declarative mode).
    pub fn open(
        db_path: impl AsRef<Path>,
        namespace: impl Into<String>,
        frame_cap: usize,
    ) -> StoreResult<Self> {
        Self::open_with_binding(db_path, namespace, frame_cap, None)
    }

    /// Open a managed SQLite database requiring an exact matching target-side binding receipt.
    pub fn open_managed(
        db_path: impl AsRef<Path>,
        namespace: impl Into<String>,
        frame_cap: usize,
        expected_binding: &TargetReceipt,
    ) -> StoreResult<Self> {
        Self::open_with_binding(db_path, namespace, frame_cap, Some(expected_binding))
    }

    fn open_with_binding(
        db_path: impl AsRef<Path>,
        namespace: impl Into<String>,
        frame_cap: usize,
        expected_binding: Option<&TargetReceipt>,
    ) -> StoreResult<Self> {
        let db_path = db_path.as_ref().to_path_buf();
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
        let mut conn = if expected_binding.is_some() {
            // Managed opens must never create a parent directory or empty replacement DB file.
            Connection::open_with_flags(
                &db_path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(|e| StoreError::Unavailable(format!("open managed sqlite failed: {e}")))?
        } else {
            if let Some(parent) = db_path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent).map_err(|e| {
                    StoreError::Unavailable(format!("create db parent failed: {e}"))
                })?;
            }
            Connection::open(&db_path)
                .map_err(|e| StoreError::Unavailable(format!("open sqlite failed: {e}")))?
        };
        configure_connection(&conn, true)?;
        // Verify format and binding BEFORE mutating journal_mode/PRAGMAs so refused legacy DBs stay byte-identical.
        let writer_epoch = bootstrap_or_verify(&mut conn, &namespace, true, expected_binding)?;
        configure_connection(&conn, false)?;

        let wal_path = {
            let mut os = db_path.as_os_str().to_os_string();
            os.push("-wal");
            PathBuf::from(os)
        };
        let (tx, rx) = mpsc::sync_channel::<WriterCmd>(DEFAULT_WRITER_QUEUE_CAP);
        thread::Builder::new()
            .name("microcrab-sqlite-writer".into())
            .spawn(move || {
                let mut writes_since_maint: u32 = 0;
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        WriterCmd::Exec(job) => {
                            job(&mut conn);
                            writes_since_maint = writes_since_maint.saturating_add(1);
                            if writes_since_maint.is_multiple_of(MAINT_WRITE_INTERVAL) {
                                let wal_bytes =
                                    std::fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
                                let over_limit = wal_bytes > WAL_SIZE_LIMIT_BYTES as u64;
                                if over_limit || writes_since_maint >= FORCE_MAINT_WRITE_INTERVAL {
                                    best_effort_maintain(&conn, &wal_path, false);
                                    writes_since_maint = 0;
                                }
                            }
                        }
                        WriterCmd::Shutdown(done) => {
                            best_effort_maintain(&conn, &wal_path, true);
                            drop(conn);
                            let _ = done.send(());
                            return;
                        }
                    }
                }
            })
            .map_err(|e| StoreError::Unavailable(format!("spawn sqlite writer failed: {e}")))?;

        Ok(Self {
            db_path,
            namespace,
            frame_cap,
            read_only: false,
            writer_epoch,
            writer: Some(tx),
            readers: Arc::new(Semaphore::new(DEFAULT_READER_POOL_CAP)),
            reader_pool: Arc::new(std::sync::Mutex::new(Vec::with_capacity(
                DEFAULT_READER_POOL_CAP,
            ))),
            shutdown: Arc::new(RwLock::new(None)),
        })
    }

    pub fn open_default(
        db_path: impl AsRef<Path>,
        namespace: impl Into<String>,
    ) -> StoreResult<Self> {
        Self::open(db_path, namespace, DEFAULT_CHUNK_BYTES)
    }

    /// Open an existing 30-table database strictly read-only (never creates files or schema).
    pub fn open_readonly(
        db_path: impl AsRef<Path>,
        namespace: impl Into<String>,
        frame_cap: usize,
    ) -> StoreResult<Self> {
        let db_path = db_path.as_ref().to_path_buf();
        let namespace = namespace.into();
        if frame_cap == 0 {
            return Err(StoreError::InvalidInput(
                "frame_cap must be positive".into(),
            ));
        }
        if !db_path.exists() {
            return Err(StoreError::NotFound(
                "sqlite database does not exist".into(),
            ));
        }
        let mut conn = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| StoreError::Unavailable(format!("open readonly sqlite failed: {e}")))?;
        configure_connection(&conn, true)?;
        let writer_epoch = bootstrap_or_verify(&mut conn, &namespace, false, None)?;
        Ok(Self {
            db_path,
            namespace,
            frame_cap,
            read_only: true,
            writer_epoch,
            writer: None,
            readers: Arc::new(Semaphore::new(DEFAULT_READER_POOL_CAP)),
            reader_pool: Arc::new(std::sync::Mutex::new(Vec::with_capacity(
                DEFAULT_READER_POOL_CAP,
            ))),
            shutdown: Arc::new(RwLock::new(None)),
        })
    }

    pub(crate) fn frame_cap(&self) -> usize {
        self.frame_cap
    }

    pub(crate) fn is_read_only(&self) -> bool {
        self.read_only
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) async fn checkpoint_truncate(&self) -> StoreResult<()> {
        if self.read_only {
            return Err(StoreError::DeniedScope(
                "read-only inspection handle cannot checkpoint WAL".into(),
            ));
        }
        let Some(tx_chan) = self.writer.clone() else {
            return Err(StoreError::Unavailable("sqlite writer closed".into()));
        };
        let admission = self.shutdown.clone().read_owned().await;
        if admission.is_some() {
            return Err(StoreError::Unavailable("sqlite instance drained".into()));
        }
        let (resp_tx, resp_rx) = oneshot::channel();
        let task: WriteTask = Box::new(move |conn| {
            let _admission = admission;
            let res = (|| {
                // Reclaim free pages BEFORE truncating WAL so vacuum writes are checkpointed too.
                conn.execute_batch(&format!("PRAGMA incremental_vacuum({DRAIN_VACUUM_PAGES});"))
                    .map_err(map_sql_err)?;
                let (busy, log, checkpointed): (i64, i64, i64) = conn
                    .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })
                    .map_err(map_sql_err)?;
                if busy != 0 {
                    tracing::warn!(
                        busy,
                        log,
                        checkpointed,
                        "sqlite wal_checkpoint(TRUNCATE) did not finish cleanly"
                    );
                }
                Ok(())
            })();
            let _ = resp_tx.send(res);
        });
        tx_chan
            .try_send(WriterCmd::Exec(task))
            .map_err(|_| StoreError::Unavailable("sqlite writer queue unavailable".into()))?;
        resp_rx
            .await
            .map_err(|_| StoreError::Unknown("sqlite writer dropped checkpoint response".into()))?
    }

    pub(crate) async fn run_write<T, F>(&self, f: F) -> StoreResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>) -> StoreResult<T> + Send + 'static,
    {
        if self.read_only {
            return Err(StoreError::DeniedScope(
                "read-only inspection handle cannot perform writes".into(),
            ));
        }
        let Some(tx_chan) = self.writer.clone() else {
            return Err(StoreError::Unavailable("sqlite writer closed".into()));
        };
        let admission = self.shutdown.clone().read_owned().await;
        if admission.is_some() {
            return Err(StoreError::Unavailable("sqlite instance drained".into()));
        }
        let expected_epoch = self.writer_epoch;
        let (resp_tx, resp_rx) = oneshot::channel();
        #[cfg(test)]
        let (on_sent, on_writer_entry) = super::load_metrics::sqlite_dispatch();
        #[cfg(test)]
        let report_config = super::load_metrics::report_config();
        let task: WriteTask = Box::new(move |conn| {
            #[cfg(test)]
            let begin = on_writer_entry();
            #[cfg(test)]
            if report_config {
                super::load_metrics::sqlite_config(conn, DEFAULT_WRITER_QUEUE_CAP);
            }
            let _admission = admission;
            if !resp_tx.is_closed() {
                let result = (|| {
                    let tx = conn
                        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                        .map_err(map_sql_err)?;
                    #[cfg(test)]
                    drop(begin);
                    let epoch: i64 = tx
                        .query_row(
                            "SELECT writer_epoch FROM store_meta WHERE singleton = 1",
                            [],
                            |r| r.get(0),
                        )
                        .map_err(map_sql_err)?;
                    if epoch as u64 != expected_epoch {
                        return Err(StoreError::Conflict(format!(
                            "sqlite writer_epoch superseded: expected {expected_epoch}, actual {epoch}"
                        )));
                    }
                    let out = f(&tx)?;
                    tx.commit().map_err(map_sql_err)?;
                    Ok(out)
                })();
                let _ = resp_tx.send(result);
            }
        });
        tx_chan
            .try_send(WriterCmd::Exec(task))
            .map_err(|e| match e {
                mpsc::TrySendError::Full(_) => {
                    StoreError::Unavailable("sqlite writer queue saturated".into())
                }
                mpsc::TrySendError::Disconnected(_) => {
                    StoreError::Unavailable("sqlite writer terminated".into())
                }
            })?;
        #[cfg(test)]
        on_sent();
        resp_rx
            .await
            .map_err(|_| StoreError::Unknown("sqlite writer dropped response".into()))?
    }

    pub(crate) async fn run_read<T, F>(&self, f: F) -> StoreResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> StoreResult<T> + Send + 'static,
    {
        let permit =
            tokio::time::timeout(DEFAULT_BUSY_TIMEOUT, self.readers.clone().acquire_owned())
                .await
                .map_err(|_| StoreError::ExhaustedBudget("sqlite reader pool exhausted".into()))?
                .map_err(|_| StoreError::Unavailable("sqlite readers closed".into()))?;
        let admission = self.shutdown.clone().read_owned().await;
        if admission.is_some() {
            return Err(StoreError::Unavailable("sqlite instance drained".into()));
        }
        let path = self.db_path.clone();
        let pool = self.reader_pool.clone();
        tokio::task::spawn_blocking(move || {
            // Return the slot before releasing the admission guard observed by drain.
            let _lifetime = (permit, admission);
            let conn = match pool.lock().unwrap_or_else(|e| e.into_inner()).pop() {
                Some(conn) => conn,
                None => {
                    let conn = Connection::open_with_flags(
                        &path,
                        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                    )
                    .map_err(|e| {
                        StoreError::Unavailable(format!("open snapshot reader failed: {e}"))
                    })?;
                    configure_connection(&conn, true)?;
                    conn.pragma_update(None, "query_only", "ON")
                        .map_err(map_sql_err)?;
                    conn
                }
            };
            let result = f(&conn);
            let reusable = !matches!(
                &result,
                Err(StoreError::Unavailable(_) | StoreError::Corrupt(_))
            );
            if reusable {
                let mut idle = pool.lock().unwrap_or_else(|e| e.into_inner());
                if idle.len() < DEFAULT_READER_POOL_CAP {
                    idle.push(conn);
                }
            }
            result
        })
        .await
        .map_err(|e| StoreError::Unavailable(format!("reader task failed: {e}")))?
    }
}

fn configure_connection(conn: &Connection, read_only: bool) -> StoreResult<()> {
    conn.busy_timeout(DEFAULT_BUSY_TIMEOUT)
        .map_err(map_sql_err)?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(map_sql_err)?;
    if read_only {
        conn.pragma_update(None, "cache_size", READER_CACHE_KIB)
            .map_err(map_sql_err)?;
    } else {
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(map_sql_err)?;
        // Durability contract (docs/architecture/ownership.md): keep FULL synchronous in WAL mode.
        conn.pragma_update(None, "synchronous", "FULL")
            .map_err(map_sql_err)?;
        conn.pragma_update(None, "journal_size_limit", WAL_SIZE_LIMIT_BYTES)
            .map_err(map_sql_err)?;
        conn.pragma_update(None, "cache_size", WRITER_CACHE_KIB)
            .map_err(map_sql_err)?;
    }
    Ok(())
}

/// Best-effort WAL checkpoint and incremental vacuum on the writer thread.
/// Never fails committed writes; brief busy_timeout prevents blocking foreground work.
fn best_effort_maintain(conn: &Connection, wal_path: &Path, is_shutdown: bool) {
    if is_shutdown {
        // Vacuum BEFORE checkpointing so freed-page writes are included in the final TRUNCATE.
        let _ = conn.execute_batch(&format!("PRAGMA incremental_vacuum({DRAIN_VACUUM_PAGES});"));
        match conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        }) {
            Ok((busy, log, checkpointed)) if busy != 0 => {
                tracing::debug!(
                    busy,
                    log,
                    checkpointed,
                    "shutdown sqlite wal_checkpoint(TRUNCATE) blocked by reader"
                );
            }
            Err(err) => {
                tracing::debug!(error = %err, "shutdown sqlite wal_checkpoint(TRUNCATE) failed");
            }
            Ok(_) => {}
        }
        return;
    }
    let _ = conn.execute_batch(&format!("PRAGMA incremental_vacuum({MAINT_VACUUM_PAGES});"));
    let _ = conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    });
    let wal_bytes = std::fs::metadata(wal_path).map(|m| m.len()).unwrap_or(0);
    if wal_bytes > WAL_SIZE_LIMIT_BYTES as u64 {
        let _ = conn.busy_timeout(Duration::from_millis(50));
        let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        });
        let _ = conn.busy_timeout(DEFAULT_BUSY_TIMEOUT);
    }
}

fn bootstrap_or_verify(
    conn: &mut Connection,
    expected_namespace: &str,
    allow_bootstrap: bool,
    expected_binding: Option<&TargetReceipt>,
) -> StoreResult<u64> {
    let table_count: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            [],
            |r| r.get(0),
        )
        .map_err(map_sql_err)?;

    if table_count == 0 {
        if !allow_bootstrap || expected_binding.is_some() {
            return Err(StoreError::Unsupported(
                "empty database cannot be opened without explicit bootstrap or binding".into(),
            ));
        }
        // Enable incremental auto_vacuum before creating the first table on fresh DBs.
        conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")
            .map_err(map_sql_err)?;
        let ddl = render_ddl(Engine::Sqlite);
        let tx = conn.transaction().map_err(map_sql_err)?;
        tx.execute_batch(&ddl).map_err(map_sql_err)?;
        tx.execute(
            "INSERT INTO store_meta(singleton, namespace, format, writer_epoch, dashboard_since, installation_id, binding_id, binding_operation_id) VALUES (1, ?1, ?2, 1, NULL, NULL, NULL, NULL)",
            params![expected_namespace, SCHEMA_FORMAT_VERSION],
        )
        .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
        return Ok(1);
    }

    let has_store_meta: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='store_meta'",
            [],
            |r| r.get(0),
        )
        .map_err(map_sql_err)?;
    if has_store_meta != 1 {
        return Err(StoreError::Unsupported(
            "incompatible or foreign sqlite database (missing store_meta); refusing before any write".into(),
        ));
    }

    let format: Option<i64> = conn
        .query_row(
            "SELECT format FROM store_meta WHERE singleton = 1",
            [],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .map_err(map_sql_err)?;
    let Some(format) = format else {
        return Err(StoreError::Corrupt(
            "store_meta singleton row missing in initialized schema".into(),
        ));
    };
    if format != SCHEMA_FORMAT_VERSION {
        return Err(StoreError::Unsupported(format!(
            "unsupported store format {format}; expected {SCHEMA_FORMAT_VERSION} (archive or reset the v{format} SQLite store before starting microcrab-server)"
        )));
    }

    let meta: Option<(String, i64, Option<Vec<u8>>, Option<Vec<u8>>, Option<Vec<u8>>)> = conn
        .query_row(
            "SELECT namespace, format, installation_id, binding_id, binding_operation_id FROM store_meta WHERE singleton = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(map_sql_err)?;

    let Some((ns, _format, inst, bind, op)) = meta else {
        return Err(StoreError::Corrupt(
            "store_meta singleton row missing in initialized schema".into(),
        ));
    };
    let actual_binding =
        TargetReceipt::from_bytes(inst.as_deref(), bind.as_deref(), op.as_deref())?;
    verify_open_binding(actual_binding, expected_binding)?;
    if ns != expected_namespace {
        return Err(StoreError::DeniedScope(
            "store namespace does not match configured namespace".into(),
        ));
    }
    if allow_bootstrap {
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        tx.execute(
            "UPDATE store_meta SET writer_epoch = writer_epoch + 1 WHERE singleton = 1",
            [],
        )
        .map_err(map_sql_err)?;
        let epoch: i64 = tx
            .query_row(
                "SELECT writer_epoch FROM store_meta WHERE singleton = 1",
                [],
                |r| r.get(0),
            )
            .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
        return Ok(epoch as u64);
    }
    let epoch: i64 = conn
        .query_row(
            "SELECT writer_epoch FROM store_meta WHERE singleton = 1",
            [],
            |r| r.get(0),
        )
        .map_err(map_sql_err)?;
    Ok(epoch as u64)
}

pub(crate) fn map_sql_err(err: rusqlite::Error) -> StoreError {
    match &err {
        rusqlite::Error::SqliteFailure(ffi, msg) => match ffi.code {
            rusqlite::ErrorCode::ConstraintViolation => {
                StoreError::Conflict(msg.clone().unwrap_or_else(|| err.to_string()))
            }
            rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked => {
                StoreError::Unavailable(msg.clone().unwrap_or_else(|| err.to_string()))
            }
            _ => StoreError::Unavailable(err.to_string()),
        },
        _ => StoreError::Unavailable(err.to_string()),
    }
}

pub(crate) fn ensure_owner_tx(
    tx: &Transaction<'_>,
    owner: &str,
    writes: &mut WriteCounts,
) -> StoreResult<()> {
    let inserted = tx
        .execute(
            "INSERT OR IGNORE INTO owners(owner, rev, library_bytes) VALUES (?1, 0, 0)",
            params![owner],
        )
        .map_err(map_sql_err)?;
    writes.rows_inserted += inserted as u64;
    Ok(())
}

pub(crate) fn require_live_session_tx(
    tx: &Transaction<'_>,
    owner: &str,
    session_id: &str,
    allow_creating: bool,
) -> StoreResult<SessionStateKind> {
    let row: Option<(String, String)> = tx
        .query_row(
            "SELECT owner, state FROM sessions WHERE sid = ?1",
            params![session_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(map_sql_err)?;
    crate::storage::sql::rows::require_live_session_row(row, owner, session_id, allow_creating)
}

pub(crate) fn put_content_tx(
    tx: &Transaction<'_>,
    domain: &ContentDomain,
    bytes: &[u8],
    frame_cap: usize,
    writes: &mut WriteCounts,
) -> StoreResult<ContentRef> {
    domain.validate()?;
    ensure_owner_tx(tx, domain.owner(), writes)?;
    let prepared = prepare_content(bytes, frame_cap).map_err(StoreError::InvalidInput)?;
    let owner = domain.owner();
    let scope = domain.scope_key();

    if let Some(existing) = read_content_conn(tx, domain, Digest32(prepared.digest), frame_cap)? {
        if existing != bytes {
            return Err(StoreError::Corrupt(
                "content digest collision or corrupt manifest in scope".into(),
            ));
        }
        writes.content_reused_hits += 1;
        return Ok(ContentRef {
            domain: domain.clone(),
            digest: Digest32(prepared.digest),
            length: prepared.length as u64,
        });
    }

    let chunk_count = prepared.chunks.len() as i64;
    tx.execute(
        "INSERT INTO contents(owner, scope, digest, length, inline_bytes, chunk_count) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            owner,
            scope,
            prepared.digest.as_slice(),
            prepared.length,
            prepared.inline_bytes.as_deref(),
            chunk_count
        ],
    )
    .map_err(map_sql_err)?;
    for (idx, chunk) in prepared.chunks.iter().enumerate() {
        tx.execute(
            "INSERT INTO content_chunks(owner, scope, digest, ordinal, chunk) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![owner, scope, prepared.digest.as_slice(), idx as i64, chunk.as_slice()],
        )
        .map_err(map_sql_err)?;
    }
    writes.rows_inserted += 1 + prepared.chunks.len() as u64;
    writes.content_manifests_added += 1;
    writes.content_chunks_added += prepared.chunks.len() as u64;
    writes.content_bytes_added += bytes.len() as u64;
    Ok(ContentRef {
        domain: domain.clone(),
        digest: Digest32(prepared.digest),
        length: prepared.length as u64,
    })
}

pub(crate) fn read_content_conn(
    conn: &Connection,
    domain: &ContentDomain,
    digest: Digest32,
    frame_cap: usize,
) -> StoreResult<Option<Vec<u8>>> {
    // One snapshot. Project only bounded blobs and surface stray chunks even
    // when an inline manifest declares there are none.
    let mut stmt = conn
        .prepare_cached(
            "SELECT c.length, c.chunk_count, \
                    CASE WHEN x.ordinal IS NULL AND typeof(c.inline_bytes) = 'blob' \
                              AND length(c.inline_bytes) <= ?4 THEN c.inline_bytes END, \
                    x.ordinal, CASE WHEN c.inline_bytes IS NULL AND typeof(x.chunk) = 'blob' \
                              AND length(x.chunk) <= ?4 THEN x.chunk END \
             FROM contents c LEFT JOIN content_chunks x USING (owner, scope, digest) \
             WHERE c.owner = ?1 AND c.scope = ?2 AND c.digest = ?3 ORDER BY x.ordinal",
        )
        .map_err(map_sql_err)?;
    let mut rows = stmt
        .query(params![
            domain.owner(),
            domain.scope_key(),
            digest.as_bytes().as_slice(),
            i64::try_from(frame_cap.saturating_add(MAX_ENCODED_FRAME_OVERHEAD)).unwrap_or(i64::MAX)
        ])
        .map_err(map_sql_err)?;
    let mut assembly = None;
    while let Some(row) = rows.next().map_err(map_sql_err)? {
        if assembly.is_none() {
            let inline = row
                .get_ref(2)
                .map_err(map_sql_err)?
                .as_blob_or_null()
                .map_err(|e| StoreError::Corrupt(format!("invalid inline content: {e}")))?;
            assembly = Some(ContentAssembly::new(
                row.get(0).map_err(map_sql_err)?,
                row.get(1).map_err(map_sql_err)?,
                inline,
                frame_cap,
            )?);
        }
        if let (Some(value), Some(ordinal)) = (&mut assembly, row.get(3).map_err(map_sql_err)?) {
            let part = row
                .get_ref(4)
                .map_err(map_sql_err)?
                .as_blob_or_null()
                .map_err(|e| StoreError::Corrupt(format!("invalid content chunk: {e}")))?;
            value.push(ordinal, part)?;
        }
    }
    assembly
        .map(|value| value.finish(digest.as_bytes()))
        .transpose()
}

#[async_trait]
impl InstanceAuthority for SqliteStorageInstance {
    async fn meta(&self) -> StoreResult<StoreMeta> {
        let ns = self.namespace.clone();
        self.run_read(move |conn| {
            let (namespace, format, writer_epoch, dashboard_since): (String, i64, i64, Option<i64>) =
                conn.query_row(
                    "SELECT namespace, format, writer_epoch, dashboard_since FROM store_meta WHERE singleton = 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .map_err(map_sql_err)?;
            if namespace != ns {
                return Err(StoreError::DeniedScope("namespace mismatch".into()));
            }
            Ok(StoreMeta {
                namespace,
                format: format as u64,
                writer_epoch: writer_epoch as u64,
                dashboard_since_ms: dashboard_since.map(|v| v as u64),
                durable: true,
            })
        })
        .await
    }

    async fn is_durable(&self) -> bool {
        true
    }

    async fn drain(&self) -> StoreResult<()> {
        let mut shutdown = self.shutdown.write().await;
        // Close all idle pooled reader connections once in-flight readers have exited.
        let pooled =
            std::mem::take(&mut *self.reader_pool.lock().unwrap_or_else(|e| e.into_inner()));
        drop(pooled);
        // Keep the ACK in the instance if a caller cancels while the writer is closing.
        let state = shutdown.get_or_insert_with(|| {
            let Some(writer) = &self.writer else {
                return Shutdown::Finished(Ok(()));
            };
            let (done_tx, done_rx) = oneshot::channel();
            match writer.try_send(WriterCmd::Shutdown(done_tx)) {
                Ok(()) => Shutdown::Pending(done_rx),
                Err(_) => Shutdown::Finished(Err(StoreError::Unavailable(
                    "sqlite writer stopped before drain".into(),
                ))),
            }
        });
        let result = match state {
            Shutdown::Finished(result) => return result.clone(),
            Shutdown::Pending(done) => done
                .await
                .map_err(|_| StoreError::Unknown("sqlite drain acknowledgement lost".into())),
        };
        *state = Shutdown::Finished(result.clone());
        result
    }

    async fn get_session_scope(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<(SessionScope, SessionStateKind)>> {
        let owner = owner.owner.clone();
        let session_id = session_id.to_owned();
        self.run_read(move |conn| {
            let row = conn
                .query_row(
                    crate::storage::sql::queries::SELECT_RUNTIME_SCOPE,
                    params![owner, session_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, String>(3)?)),
                )
                .optional()
                .map_err(map_sql_err)?;
            row.map(|(root_session, parent_session, project_id, state)| {
                let scope = SessionScope {
                    owner,
                    session_id,
                    root_session,
                    parent_session,
                    project_id,
                };
                Ok((scope, parse_session_state(&state)?))
            })
            .transpose()
        })
        .await
    }

    async fn list_session_descendants(
        &self,
        owner: &OwnerScope,
        root_session: &str,
    ) -> StoreResult<Vec<SessionScope>> {
        Ok(DirectoryPort::list_descendants(self, owner, root_session)
            .await?
            .into_iter()
            .map(|d| d.scope)
            .collect())
    }
}

#[async_trait]
impl ContentPort for SqliteStorageInstance {
    async fn put_bytes(
        &self,
        domain: &ContentDomain,
        bytes: &[u8],
    ) -> StoreResult<CommitOutcome<ContentRef>> {
        let domain = domain.clone();
        let bytes = bytes.to_vec();
        let cap = self.frame_cap;
        self.run_write(move |tx| {
            if let ContentDomain::Session { owner, session_id } = &domain {
                let _ = require_live_session_tx(tx, owner, session_id, true)?;
            }
            let mut writes = WriteCounts::zero();
            let cref = put_content_tx(tx, &domain, &bytes, cap, &mut writes)?;
            let replayed = writes.content_manifests_added == 0;
            Ok(CommitOutcome {
                value: cref,
                replayed,
                writes,
            })
        })
        .await
    }

    async fn get_bytes(
        &self,
        domain: &ContentDomain,
        digest: Digest32,
    ) -> StoreResult<Option<Vec<u8>>> {
        let domain = domain.clone();
        domain.validate()?;
        let cap = self.frame_cap;
        self.run_read(move |conn| read_content_conn(conn, &domain, digest, cap))
            .await
    }

    async fn get_bytes_batch(
        &self,
        domain: &ContentDomain,
        digests: &[Digest32],
    ) -> StoreResult<std::collections::HashMap<Digest32, Vec<u8>>> {
        if digests.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let domain = domain.clone();
        domain.validate()?;
        let cap = self.frame_cap;
        let mut unique = Vec::with_capacity(digests.len());
        let mut seen = std::collections::HashSet::with_capacity(digests.len());
        for &d in digests {
            if seen.insert(d) {
                unique.push(d);
            }
        }
        self.run_read(move |conn| {
            let mut out = std::collections::HashMap::with_capacity(unique.len());
            for digest in unique {
                if let Some(bytes) = read_content_conn(conn, &domain, digest, cap)? {
                    out.insert(digest, bytes);
                }
            }
            Ok(out)
        })
        .await
    }

    async fn chunk_count(
        &self,
        domain: &ContentDomain,
        digest: Digest32,
    ) -> StoreResult<Option<u64>> {
        let domain = domain.clone();
        domain.validate()?;
        let cap = self.frame_cap;
        self.run_read(move |conn| {
            let metadata: Option<(i64, i64)> = conn
                .query_row(
                    "SELECT length, chunk_count FROM contents WHERE owner = ?1 AND scope = ?2 AND digest = ?3",
                    params![domain.owner(), domain.scope_key(), digest.as_bytes().as_slice()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(map_sql_err)?;
            metadata.map(|(len, n)| checked_chunk_count(len, n, cap)).transpose()
        })
        .await
    }
}
