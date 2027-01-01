//! Zero-write probing, race-safe binding, and observation for business storage targets.
//!
//! All three adapters (`Sqlite`, `File`, `Postgres`) share one `TargetReceipt` identity:
//! `(installation_id, binding_id, operation_id)`. Unmanaged declarative stores leave the
//! target receipt `NULL` / `None`.

#[cfg(test)]
mod tests;

use microcrab_storage::ir::{StoreError, StoreResult};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

/// Target-side ownership receipt stored alongside `store_meta` (SQL v4) or `FileMeta` (File v3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetReceipt {
    pub installation_id: Uuid,
    pub binding_id: Uuid,
    pub operation_id: Uuid,
}

impl TargetReceipt {
    pub fn validate(&self) -> StoreResult<()> {
        if self.installation_id.is_nil() {
            return Err(StoreError::InvalidInput(
                "installation_id must not be nil".into(),
            ));
        }
        if self.binding_id.is_nil() {
            return Err(StoreError::InvalidInput(
                "binding_id must not be nil".into(),
            ));
        }
        if self.operation_id.is_nil() {
            return Err(StoreError::InvalidInput(
                "operation_id must not be nil".into(),
            ));
        }
        Ok(())
    }

    pub fn from_bytes(
        installation: Option<&[u8]>,
        binding: Option<&[u8]>,
        operation: Option<&[u8]>,
    ) -> StoreResult<Option<Self>> {
        match (installation, binding, operation) {
            (None, None, None) => Ok(None),
            (Some(i), Some(b), Some(o)) => {
                let to_uuid = |raw: &[u8], field: &str| -> StoreResult<Uuid> {
                    let arr: [u8; 16] = raw.try_into().map_err(|_| {
                        StoreError::Corrupt(format!("invalid {field} length in store_meta"))
                    })?;
                    let id = Uuid::from_bytes(arr);
                    if id.is_nil() {
                        return Err(StoreError::Corrupt(format!(
                            "nil {field} in store_meta binding receipt"
                        )));
                    }
                    Ok(id)
                };
                Ok(Some(Self {
                    installation_id: to_uuid(i, "installation_id")?,
                    binding_id: to_uuid(b, "binding_id")?,
                    operation_id: to_uuid(o, "binding_operation_id")?,
                }))
            }
            _ => Err(StoreError::Corrupt(
                "partial binding receipt columns in store_meta".into(),
            )),
        }
    }
}

/// Typed business storage target descriptor (redacts PostgreSQL credentials in `Debug`).
#[derive(Clone)]
pub enum BusinessTarget {
    Sqlite {
        db_path: PathBuf,
    },
    File {
        root: PathBuf,
    },
    Postgres {
        url: String,
        schema: String,
        max_conns: usize,
        require_tls: bool,
    },
}

impl std::fmt::Debug for BusinessTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sqlite { db_path } => f.debug_struct("Sqlite").field("db_path", db_path).finish(),
            Self::File { root } => f.debug_struct("File").field("root", root).finish(),
            Self::Postgres {
                schema,
                max_conns,
                require_tls,
                ..
            } => f
                .debug_struct("Postgres")
                .field("url", &"<redacted>")
                .field("schema", schema)
                .field("max_conns", max_conns)
                .field("require_tls", require_tls)
                .finish(),
        }
    }
}

impl BusinessTarget {
    pub fn backend_kind(&self) -> &'static str {
        match self {
            Self::Sqlite { .. } => "sqlite",
            Self::File { .. } => "file",
            Self::Postgres { .. } => "postgres",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetCapabilities {
    pub durable: bool,
    pub supports_tls: bool,
    pub supports_advisory_lock: bool,
    pub read_only_probe: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeClassification {
    Empty,
    Matching,
    Foreign,
    Inaccessible,
    Incompatible,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeReport {
    pub reachable: bool,
    pub backend_kind: String,
    pub classification: ProbeClassification,
    pub capabilities: TargetCapabilities,
    pub namespace: Option<String>,
    pub format: Option<i64>,
    pub writer_epoch: Option<u64>,
    pub binding: Option<TargetReceipt>,
    pub reason: Option<String>,
}

impl ProbeReport {
    fn inaccessible(
        kind: &'static str,
        caps: TargetCapabilities,
        reason: impl Into<String>,
    ) -> Self {
        Self::inaccessible_with_reachability(kind, false, caps, reason)
    }

    #[cfg(feature = "storage-postgres")]
    fn inaccessible_reachable(
        kind: &'static str,
        caps: TargetCapabilities,
        reason: impl Into<String>,
    ) -> Self {
        Self::inaccessible_with_reachability(kind, true, caps, reason)
    }

    fn inaccessible_with_reachability(
        kind: &'static str,
        reachable: bool,
        caps: TargetCapabilities,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            reachable,
            backend_kind: kind.to_owned(),
            classification: ProbeClassification::Inaccessible,
            capabilities: caps,
            namespace: None,
            format: None,
            writer_epoch: None,
            binding: None,
            reason: Some(reason.into()),
        }
    }

    fn incompatible(
        kind: &'static str,
        reachable: bool,
        caps: TargetCapabilities,
        format: Option<i64>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            reachable,
            backend_kind: kind.to_owned(),
            classification: ProbeClassification::Incompatible,
            capabilities: caps,
            namespace: None,
            format,
            writer_epoch: None,
            binding: None,
            reason: Some(reason.into()),
        }
    }
}

/// Shared binding verification helper used by SQLite, File, and PostgreSQL open paths.
pub(crate) fn verify_open_binding(
    actual: Option<TargetReceipt>,
    expected: Option<&TargetReceipt>,
) -> StoreResult<()> {
    match (actual, expected) {
        (None, None) => Ok(()),
        (Some(_), None) => Err(StoreError::DeniedScope(
            "managed-bound business store cannot be opened in declarative unmanaged mode".into(),
        )),
        (None, Some(_)) => Err(StoreError::DeniedScope(
            "unmanaged business store cannot be opened in managed mode without matching binding"
                .into(),
        )),
        (Some(a), Some(e)) if &a == e => Ok(()),
        (Some(_), Some(_)) => Err(StoreError::DeniedScope(
            "business store binding receipt does not match this installation".into(),
        )),
    }
}

/// Classify an existing store receipt against expected `(installation, binding, namespace)`.
fn classify_receipt(
    actual_ns: &str,
    actual_binding: Option<TargetReceipt>,
    expected_installation: Uuid,
    expected_binding: Option<&TargetReceipt>,
    expected_namespace: &str,
) -> (ProbeClassification, Option<String>) {
    let Some(actual) = actual_binding else {
        return (
            ProbeClassification::Foreign,
            Some("existing store has no managed binding receipt".into()),
        );
    };
    if actual.installation_id != expected_installation {
        return (
            ProbeClassification::Foreign,
            Some("existing store belongs to a different installation".into()),
        );
    }
    if let Some(expected) = expected_binding
        && &actual != expected
    {
        return (
            ProbeClassification::Foreign,
            Some("existing store binding receipt differs from expected binding".into()),
        );
    }
    if actual_ns != expected_namespace {
        return (
            ProbeClassification::Foreign,
            Some("existing store namespace does not match expected namespace".into()),
        );
    }
    (ProbeClassification::Matching, None)
}

#[cfg(feature = "storage-postgres")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PgSchemaState {
    Missing,
    Inaccessible(String),
    Empty {
        can_create: bool,
    },
    HasTables {
        has_store_meta: bool,
        can_read_store_meta: bool,
    },
}

/// Inspect PostgreSQL schema existence, object presence, and privileges directly via
/// `pg_namespace` / `pg_class` / `has_schema_privilege` / `has_table_privilege` instead
/// of `information_schema.tables`, which silently hides tables without privileges.
#[cfg(feature = "storage-postgres")]
pub(crate) async fn inspect_pg_schema(
    client: &tokio_postgres::Client,
    schema: &str,
) -> StoreResult<PgSchemaState> {
    let ns_row = client
        .query_opt(
            "SELECT oid, has_schema_privilege(current_user, oid, 'USAGE'), has_schema_privilege(current_user, oid, 'CREATE')
             FROM pg_namespace WHERE nspname = $1",
            &[&schema],
        )
        .await
        .map_err(super::postgres::map_pg_err)?;
    let Some(ns) = ns_row else {
        return Ok(PgSchemaState::Missing);
    };
    let ns_oid: u32 = ns.get(0);
    let can_usage: bool = ns.get(1);
    let can_create: bool = ns.get(2);
    if !can_usage {
        return Ok(PgSchemaState::Inaccessible(
            "missing USAGE privilege on target schema".into(),
        ));
    }
    let object_count: i64 = client
        .query_one(
            "SELECT
                (SELECT count(*) FROM pg_class WHERE relnamespace = $1 AND relkind IN ('r', 'p', 'v', 'm', 'S', 'f'))
              + (SELECT count(*) FROM pg_type WHERE typnamespace = $1 AND (typtype IN ('d', 'e') OR (typtype = 'c' AND typrelid = 0)))",
            &[&ns_oid],
        )
        .await
        .map_err(super::postgres::map_pg_err)?
        .get(0);
    if object_count == 0 {
        return Ok(PgSchemaState::Empty { can_create });
    }
    let meta_row = client
        .query_opt(
            "SELECT has_table_privilege(current_user, oid, 'SELECT')
             FROM pg_class WHERE relnamespace = $1 AND relname = 'store_meta' AND relkind IN ('r', 'p')",
            &[&ns_oid],
        )
        .await
        .map_err(super::postgres::map_pg_err)?;
    match meta_row {
        None => Ok(PgSchemaState::HasTables {
            has_store_meta: false,
            can_read_store_meta: false,
        }),
        Some(r) => Ok(PgSchemaState::HasTables {
            has_store_meta: true,
            can_read_store_meta: r.get(0),
        }),
    }
}

/// Strictly zero-write probe: never creates files, directories, WAL sidecars, tables,
/// or advances `writer_epoch`.
pub async fn probe_target(
    target: &BusinessTarget,
    expected_installation: Uuid,
    expected_binding: Option<&TargetReceipt>,
    expected_namespace: &str,
) -> ProbeReport {
    match target {
        BusinessTarget::Sqlite { db_path } => {
            #[cfg(feature = "storage-sqlite")]
            {
                probe_sqlite(
                    db_path,
                    expected_installation,
                    expected_binding,
                    expected_namespace,
                )
            }
            #[cfg(not(feature = "storage-sqlite"))]
            {
                let _ = (
                    db_path,
                    expected_installation,
                    expected_binding,
                    expected_namespace,
                );
                ProbeReport::incompatible(
                    "sqlite",
                    false,
                    TargetCapabilities {
                        durable: true,
                        supports_tls: false,
                        supports_advisory_lock: false,
                        read_only_probe: true,
                    },
                    None,
                    "storage-sqlite feature not enabled",
                )
            }
        }
        BusinessTarget::File { root } => {
            #[cfg(feature = "storage-file")]
            {
                probe_file(
                    root,
                    expected_installation,
                    expected_binding,
                    expected_namespace,
                )
            }
            #[cfg(not(feature = "storage-file"))]
            {
                let _ = (
                    root,
                    expected_installation,
                    expected_binding,
                    expected_namespace,
                );
                ProbeReport::incompatible(
                    "file",
                    false,
                    TargetCapabilities {
                        durable: true,
                        supports_tls: false,
                        supports_advisory_lock: false,
                        read_only_probe: true,
                    },
                    None,
                    "storage-file feature not enabled",
                )
            }
        }
        BusinessTarget::Postgres {
            url,
            schema,
            require_tls,
            ..
        } => {
            #[cfg(feature = "storage-postgres")]
            {
                probe_postgres(
                    url,
                    schema,
                    *require_tls,
                    expected_installation,
                    expected_binding,
                    expected_namespace,
                )
                .await
            }
            #[cfg(not(feature = "storage-postgres"))]
            {
                let _ = (
                    url,
                    schema,
                    require_tls,
                    expected_installation,
                    expected_binding,
                    expected_namespace,
                );
                ProbeReport::incompatible(
                    "postgres",
                    false,
                    TargetCapabilities {
                        durable: true,
                        supports_tls: false,
                        supports_advisory_lock: true,
                        read_only_probe: true,
                    },
                    None,
                    "storage-postgres feature not enabled",
                )
            }
        }
    }
}

/// Atomically bind an empty target (or confirm an identical receipt idempotently).
/// Foreign targets and losing concurrent racers fail closed without touching existing data.
pub async fn bind_target(
    target: &BusinessTarget,
    receipt: &TargetReceipt,
    namespace: &str,
    frame_cap: usize,
) -> StoreResult<ProbeReport> {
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
    receipt.validate()?;
    match target {
        BusinessTarget::Sqlite { db_path } => {
            #[cfg(feature = "storage-sqlite")]
            {
                bind_sqlite(db_path, receipt, namespace)
            }
            #[cfg(not(feature = "storage-sqlite"))]
            {
                let _ = (db_path, receipt, namespace);
                Err(StoreError::Unsupported(
                    "storage-sqlite feature not enabled".into(),
                ))
            }
        }
        BusinessTarget::File { root } => {
            #[cfg(feature = "storage-file")]
            {
                bind_file(root, receipt, namespace)
            }
            #[cfg(not(feature = "storage-file"))]
            {
                let _ = (root, receipt, namespace);
                Err(StoreError::Unsupported(
                    "storage-file feature not enabled".into(),
                ))
            }
        }
        BusinessTarget::Postgres {
            url,
            schema,
            require_tls,
            ..
        } => {
            #[cfg(feature = "storage-postgres")]
            {
                bind_postgres(url, schema, *require_tls, receipt, namespace).await
            }
            #[cfg(not(feature = "storage-postgres"))]
            {
                let _ = (url, schema, require_tls, receipt, namespace);
                Err(StoreError::Unsupported(
                    "storage-postgres feature not enabled".into(),
                ))
            }
        }
    }
}

/// Reconcile an uncertain/lost-acknowledgement bind strictly via read-only observation.
pub async fn observe_target_binding(
    target: &BusinessTarget,
    expected_receipt: &TargetReceipt,
    expected_namespace: &str,
) -> ProbeReport {
    probe_target(
        target,
        expected_receipt.installation_id,
        Some(expected_receipt),
        expected_namespace,
    )
    .await
}

#[cfg(feature = "storage-sqlite")]
fn sqlite_caps() -> TargetCapabilities {
    TargetCapabilities {
        durable: true,
        supports_tls: false,
        supports_advisory_lock: false,
        read_only_probe: true,
    }
}

#[cfg(feature = "storage-sqlite")]
fn sqlite_readonly_uri(path: &std::path::Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let stripped = raw.strip_prefix("//?/").unwrap_or(&raw);
    let mut encoded = String::with_capacity(stripped.len() + 16);
    if stripped.starts_with('/') {
        encoded.push_str("file://");
    } else {
        encoded.push_str("file:///");
    }
    for byte in stripped.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'/' | b':' => {
                encoded.push(byte as char)
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded.push_str("?immutable=1");
    encoded
}

#[cfg(feature = "storage-sqlite")]
fn probe_sqlite(
    db_path: &std::path::Path,
    expected_installation: Uuid,
    expected_binding: Option<&TargetReceipt>,
    expected_namespace: &str,
) -> ProbeReport {
    use rusqlite::{Connection, OpenFlags, OptionalExtension};
    use std::io::Read;

    let caps = sqlite_caps();
    let meta = match std::fs::symlink_metadata(db_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return ProbeReport {
                reachable: true,
                backend_kind: "sqlite".into(),
                classification: ProbeClassification::Empty,
                capabilities: caps,
                namespace: None,
                format: None,
                writer_epoch: None,
                binding: None,
                reason: None,
            };
        }
        Err(e) => return ProbeReport::inaccessible("sqlite", caps, e.to_string()),
    };
    if !meta.is_file() {
        return ProbeReport::inaccessible("sqlite", caps, "target path is not a regular file");
    }
    if meta.len() == 0 {
        return ProbeReport {
            reachable: true,
            backend_kind: "sqlite".into(),
            classification: ProbeClassification::Empty,
            capabilities: caps,
            namespace: None,
            format: None,
            writer_epoch: None,
            binding: None,
            reason: None,
        };
    }
    let mut header = [0u8; 16];
    if let Err(e) = std::fs::File::open(db_path).and_then(|mut f| f.read_exact(&mut header)) {
        return ProbeReport::inaccessible("sqlite", caps, e.to_string());
    }
    if &header != b"SQLite format 3\0" {
        return ProbeReport::incompatible(
            "sqlite",
            true,
            caps,
            None,
            "target file is not a SQLite format 3 database",
        );
    }

    // If a non-empty `-wal` or rollback `-journal` exists, copy DB + sidecars into a
    // private tempdir so read-only inspection sees uncommitted/pending state without
    // mutating the target directory. Never pass `?immutable=1` over a hot `-journal`.
    let sidecar_path = |suffix: &str| {
        let mut os = db_path.as_os_str().to_os_string();
        os.push(suffix);
        PathBuf::from(os)
    };
    let wal_path = sidecar_path("-wal");
    let journal_path = sidecar_path("-journal");
    let has_nonempty_wal = std::fs::metadata(&wal_path)
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false);
    let has_nonempty_journal = std::fs::metadata(&journal_path)
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false);

    let _scratch;
    let conn = if has_nonempty_wal || has_nonempty_journal {
        let dir = match tempfile::tempdir() {
            Ok(d) => d,
            Err(e) => return ProbeReport::inaccessible("sqlite", caps, e.to_string()),
        };
        let copy_db = dir.path().join("probe.sqlite");
        if let Err(e) = std::fs::copy(db_path, &copy_db) {
            return ProbeReport::inaccessible("sqlite", caps, e.to_string());
        }
        if has_nonempty_wal {
            let copy_wal = dir.path().join("probe.sqlite-wal");
            if let Err(e) = std::fs::copy(&wal_path, &copy_wal) {
                return ProbeReport::inaccessible("sqlite", caps, e.to_string());
            }
        }
        if has_nonempty_journal {
            let copy_journal = dir.path().join("probe.sqlite-journal");
            if let Err(e) = std::fs::copy(&journal_path, &copy_journal) {
                return ProbeReport::inaccessible("sqlite", caps, e.to_string());
            }
            if !has_nonempty_wal {
                // Roll back the hot journal strictly inside our private temp copy.
                let recover = match Connection::open_with_flags(
                    &copy_db,
                    OpenFlags::SQLITE_OPEN_READ_WRITE,
                ) {
                    Ok(c) => c,
                    Err(e) => return ProbeReport::inaccessible("sqlite", caps, e.to_string()),
                };
                if let Err(e) =
                    recover.execute_batch("PRAGMA trusted_schema=OFF; BEGIN IMMEDIATE; ROLLBACK;")
                {
                    return ProbeReport::incompatible("sqlite", true, caps, None, e.to_string());
                }
                let _ = recover.close();
            }
        }
        _scratch = Some(dir);
        match Connection::open_with_flags(&copy_db, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(c) => c,
            Err(e) => return ProbeReport::inaccessible("sqlite", caps, e.to_string()),
        }
    } else {
        _scratch = None;
        let uri = sqlite_readonly_uri(db_path);
        match Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        ) {
            Ok(c) => c,
            Err(e) => return ProbeReport::inaccessible("sqlite", caps, e.to_string()),
        }
    };

    let table_count: i64 = match conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
        [],
        |r| r.get(0),
    ) {
        Ok(n) => n,
        Err(e) => return ProbeReport::incompatible("sqlite", true, caps, None, e.to_string()),
    };
    if table_count == 0 {
        return ProbeReport {
            reachable: true,
            backend_kind: "sqlite".into(),
            classification: ProbeClassification::Empty,
            capabilities: caps,
            namespace: None,
            format: None,
            writer_epoch: None,
            binding: None,
            reason: None,
        };
    }

    let has_meta: i64 = match conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='store_meta'",
        [],
        |r| r.get(0),
    ) {
        Ok(n) => n,
        Err(e) => return ProbeReport::incompatible("sqlite", true, caps, None, e.to_string()),
    };
    if has_meta != 1 {
        return ProbeReport {
            reachable: true,
            backend_kind: "sqlite".into(),
            classification: ProbeClassification::Foreign,
            capabilities: caps,
            namespace: None,
            format: None,
            writer_epoch: None,
            binding: None,
            reason: Some("non-empty database has no store_meta table".into()),
        };
    }

    let format: Option<i64> = match conn
        .query_row(
            "SELECT format FROM store_meta WHERE singleton = 1",
            [],
            |r| r.get(0),
        )
        .optional()
    {
        Ok(f) => f,
        Err(e) => return ProbeReport::incompatible("sqlite", true, caps, None, e.to_string()),
    };
    let Some(format) = format else {
        return ProbeReport::incompatible(
            "sqlite",
            true,
            caps,
            None,
            "store_meta singleton row missing",
        );
    };
    if format != super::schema::SCHEMA_FORMAT_VERSION {
        return ProbeReport::incompatible(
            "sqlite",
            true,
            caps,
            Some(format),
            format!(
                "unsupported sqlite store format {format}; expected {}",
                super::schema::SCHEMA_FORMAT_VERSION
            ),
        );
    }

    let row = match conn
        .query_row(
            "SELECT namespace, writer_epoch, installation_id, binding_id, binding_operation_id FROM store_meta WHERE singleton = 1",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<Vec<u8>>>(2)?,
                    r.get::<_, Option<Vec<u8>>>(3)?,
                    r.get::<_, Option<Vec<u8>>>(4)?,
                ))
            },
        )
        .optional()
    {
        Ok(Some(r)) => r,
        Ok(None) => {
            return ProbeReport::incompatible(
                "sqlite",
                true,
                caps,
                Some(format),
                "store_meta singleton row missing",
            );
        }
        Err(e) => {
            return ProbeReport::incompatible("sqlite", true, caps, Some(format), e.to_string());
        }
    };
    let receipt =
        match TargetReceipt::from_bytes(row.2.as_deref(), row.3.as_deref(), row.4.as_deref()) {
            Ok(r) => r,
            Err(e) => {
                return ProbeReport::incompatible(
                    "sqlite",
                    true,
                    caps,
                    Some(format),
                    e.to_string(),
                );
            }
        };
    let (classification, reason) = classify_receipt(
        &row.0,
        receipt,
        expected_installation,
        expected_binding,
        expected_namespace,
    );
    if row.1 < 0 {
        return ProbeReport::incompatible(
            "sqlite",
            true,
            caps,
            Some(format),
            "negative writer_epoch in store_meta",
        );
    }
    ProbeReport {
        reachable: true,
        backend_kind: "sqlite".into(),
        classification,
        capabilities: caps,
        namespace: Some(row.0),
        format: Some(format),
        writer_epoch: Some(row.1 as u64),
        binding: receipt,
        reason,
    }
}

#[cfg(feature = "storage-sqlite")]
fn bind_sqlite(
    db_path: &std::path::Path,
    receipt: &TargetReceipt,
    namespace: &str,
) -> StoreResult<ProbeReport> {
    use super::schema::{Engine, SCHEMA_FORMAT_VERSION, render_ddl};
    use rusqlite::{Connection, TransactionBehavior, params};

    if let Some(parent) = db_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| StoreError::Unavailable(format!("create db parent failed: {e}")))?;
    }
    let is_fresh_file = match std::fs::metadata(db_path) {
        Ok(m) => m.len() == 0,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    };
    let mut conn = Connection::open(db_path)
        .map_err(|e| StoreError::Unavailable(format!("open sqlite failed: {e}")))?;
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(super::sqlite::map_sql_err)?;
    if is_fresh_file {
        // Must run outside a transaction before creating the first table on fresh DBs.
        let _ = conn.pragma_update(None, "auto_vacuum", "INCREMENTAL");
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Exclusive)
        .map_err(super::sqlite::map_sql_err)?;
    let table_count: i64 = tx
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            [],
            |r| r.get(0),
        )
        .map_err(super::sqlite::map_sql_err)?;
    if table_count == 0 {
        tx.execute_batch(&render_ddl(Engine::Sqlite))
            .map_err(super::sqlite::map_sql_err)?;
        tx.execute(
            "INSERT INTO store_meta(singleton, namespace, format, writer_epoch, dashboard_since, installation_id, binding_id, binding_operation_id)
             VALUES (1, ?1, ?2, 1, NULL, ?3, ?4, ?5)",
            params![
                namespace,
                SCHEMA_FORMAT_VERSION,
                receipt.installation_id.as_bytes(),
                receipt.binding_id.as_bytes(),
                receipt.operation_id.as_bytes(),
            ],
        )
        .map_err(super::sqlite::map_sql_err)?;
        tx.commit().map_err(super::sqlite::map_sql_err)?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(super::sqlite::map_sql_err)?;
        conn.pragma_update(None, "synchronous", "FULL")
            .map_err(super::sqlite::map_sql_err)?;
        return Ok(ProbeReport {
            reachable: true,
            backend_kind: "sqlite".into(),
            classification: ProbeClassification::Matching,
            capabilities: sqlite_caps(),
            namespace: Some(namespace.to_owned()),
            format: Some(SCHEMA_FORMAT_VERSION),
            writer_epoch: Some(1),
            binding: Some(*receipt),
            reason: None,
        });
    }
    drop(tx);
    let report = probe_sqlite(db_path, receipt.installation_id, Some(receipt), namespace);
    if report.classification == ProbeClassification::Matching {
        Ok(report)
    } else {
        Err(StoreError::Conflict(report.reason.unwrap_or_else(|| {
            "target sqlite database already bound or foreign".into()
        })))
    }
}

#[cfg(feature = "storage-file")]
fn file_caps() -> TargetCapabilities {
    TargetCapabilities {
        durable: true,
        supports_tls: false,
        supports_advisory_lock: false,
        read_only_probe: true,
    }
}

#[cfg(feature = "storage-file")]
fn probe_file(
    root: &std::path::Path,
    expected_installation: Uuid,
    expected_binding: Option<&TargetReceipt>,
    expected_namespace: &str,
) -> ProbeReport {
    let caps = file_caps();
    let meta_path = root.join("meta.json");
    match std::fs::symlink_metadata(root) {
        Ok(m) if !m.is_dir() => {
            return ProbeReport::inaccessible("file", caps, "target path is not a directory");
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return ProbeReport {
                reachable: true,
                backend_kind: "file".into(),
                classification: ProbeClassification::Empty,
                capabilities: caps,
                namespace: None,
                format: None,
                writer_epoch: None,
                binding: None,
                reason: None,
            };
        }
        Err(e) => return ProbeReport::inaccessible("file", caps, e.to_string()),
        Ok(_) => {}
    }
    match std::fs::symlink_metadata(&meta_path) {
        Ok(m) if !m.is_file() => {
            return ProbeReport::inaccessible("file", caps, "meta.json is not a regular file");
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let entries = match std::fs::read_dir(root) {
                Ok(rd) => rd,
                Err(e) => return ProbeReport::inaccessible("file", caps, e.to_string()),
            };
            for item in entries {
                let entry = match item {
                    Ok(e) => e,
                    Err(e) => return ProbeReport::inaccessible("file", caps, e.to_string()),
                };
                let is_guard = matches!(
                    entry.file_name().to_str(),
                    Some(".writer.lock" | ".readers.lock")
                );
                if !is_guard {
                    return ProbeReport {
                        reachable: true,
                        backend_kind: "file".into(),
                        classification: ProbeClassification::Foreign,
                        capabilities: caps,
                        namespace: None,
                        format: None,
                        writer_epoch: None,
                        binding: None,
                        reason: Some("non-empty directory without meta.json".into()),
                    };
                }
            }
            return ProbeReport {
                reachable: true,
                backend_kind: "file".into(),
                classification: ProbeClassification::Empty,
                capabilities: caps,
                namespace: None,
                format: None,
                writer_epoch: None,
                binding: None,
                reason: None,
            };
        }
        Err(e) => return ProbeReport::inaccessible("file", caps, e.to_string()),
        Ok(_) => {}
    }

    let bytes = match std::fs::read(&meta_path) {
        Ok(b) => b,
        Err(e) => return ProbeReport::inaccessible("file", caps, e.to_string()),
    };
    let parsed: super::file::FileMeta = match serde_json::from_slice(&bytes) {
        Ok(m) => m,
        Err(e) => return ProbeReport::incompatible("file", true, caps, None, e.to_string()),
    };
    if parsed.format != super::file::FILE_STORE_FORMAT_VERSION {
        return ProbeReport::incompatible(
            "file",
            true,
            caps,
            Some(parsed.format),
            format!(
                "unsupported file format {}, expected {}",
                parsed.format,
                super::file::FILE_STORE_FORMAT_VERSION
            ),
        );
    }
    if let Some(binding) = parsed.binding
        && let Err(e) = binding.validate()
    {
        return ProbeReport::incompatible("file", true, caps, Some(parsed.format), e.to_string());
    }
    let (classification, reason) = classify_receipt(
        &parsed.namespace,
        parsed.binding,
        expected_installation,
        expected_binding,
        expected_namespace,
    );
    ProbeReport {
        reachable: true,
        backend_kind: "file".into(),
        classification,
        capabilities: caps,
        namespace: Some(parsed.namespace),
        format: Some(parsed.format),
        writer_epoch: Some(parsed.writer_epoch),
        binding: parsed.binding,
        reason,
    }
}

#[cfg(feature = "storage-file")]
fn bind_file(
    root: &std::path::Path,
    receipt: &TargetReceipt,
    namespace: &str,
) -> StoreResult<ProbeReport> {
    match std::fs::symlink_metadata(root) {
        Ok(m) if !m.is_dir() => {
            return Err(StoreError::Unsupported(
                "file storage root is not a directory".into(),
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(StoreError::Unavailable(format!(
                "inspect File storage root: {e}"
            )));
        }
        Ok(_) => {
            let meta_path = root.join("meta.json");
            match std::fs::symlink_metadata(&meta_path) {
                Ok(m) if !m.is_file() => {
                    return Err(StoreError::Unsupported(
                        "file storage meta.json is not a regular file".into(),
                    ));
                }
                Ok(_) => {
                    // Idempotent confirmation never acquires `.writer.lock` or replays WAL.
                    let report =
                        probe_file(root, receipt.installation_id, Some(receipt), namespace);
                    if report.classification == ProbeClassification::Matching {
                        return Ok(report);
                    }
                    return Err(StoreError::Conflict(report.reason.unwrap_or_else(|| {
                        "target file store already bound or foreign".into()
                    })));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(StoreError::Unavailable(format!(
                        "inspect File storage meta.json: {e}"
                    )));
                }
            }
        }
    }
    let instance = super::file::FileStorageInstance::open_managed_bind(
        root,
        namespace,
        super::content::DEFAULT_CHUNK_BYTES,
        receipt,
    )?;
    let _ = instance;
    Ok(probe_file(
        root,
        receipt.installation_id,
        Some(receipt),
        namespace,
    ))
}

#[cfg(feature = "storage-postgres")]
fn pg_caps() -> TargetCapabilities {
    TargetCapabilities {
        durable: true,
        supports_tls: false,
        supports_advisory_lock: true,
        read_only_probe: true,
    }
}

#[cfg(feature = "storage-postgres")]
async fn probe_postgres(
    url: &str,
    schema: &str,
    require_tls: bool,
    expected_installation: Uuid,
    expected_binding: Option<&TargetReceipt>,
    expected_namespace: &str,
) -> ProbeReport {
    let caps = pg_caps();
    if require_tls {
        return ProbeReport::incompatible(
            "postgres",
            false,
            caps,
            None,
            "postgres TLS is required by target configuration, but adapter uses NoTls",
        );
    }
    if let Err(e) = super::postgres::validate_pg_schema(schema) {
        return ProbeReport::incompatible("postgres", false, caps, None, e.to_string());
    }
    if let Err(e) = super::postgres::reject_required_sslmode(url) {
        return ProbeReport::incompatible("postgres", false, caps, None, e.to_string());
    }
    let (client, connection) = match tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio_postgres::connect(url, tokio_postgres::NoTls),
    )
    .await
    {
        Ok(Ok(pair)) => pair,
        Ok(Err(e)) => {
            return ProbeReport::inaccessible(
                "postgres",
                caps,
                super::postgres::sanitize_pg_err(&e),
            );
        }
        Err(_) => {
            return ProbeReport::inaccessible(
                "postgres",
                caps,
                "postgres probe connection timed out",
            );
        }
    };
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let state = match tokio::time::timeout(
        std::time::Duration::from_secs(5),
        inspect_pg_schema(&client, schema),
    )
    .await
    {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return ProbeReport::inaccessible_reachable("postgres", caps, e.to_string()),
        Err(_) => {
            return ProbeReport::inaccessible_reachable(
                "postgres",
                caps,
                "postgres schema inspection timed out",
            );
        }
    };
    match state {
        PgSchemaState::Missing => {
            ProbeReport::inaccessible_reachable("postgres", caps, "target schema does not exist")
        }
        PgSchemaState::Inaccessible(reason) => {
            ProbeReport::inaccessible_reachable("postgres", caps, reason)
        }
        PgSchemaState::Empty { can_create } => {
            if can_create {
                ProbeReport {
                    reachable: true,
                    backend_kind: "postgres".into(),
                    classification: ProbeClassification::Empty,
                    capabilities: caps,
                    namespace: None,
                    format: None,
                    writer_epoch: None,
                    binding: None,
                    reason: None,
                }
            } else {
                ProbeReport::inaccessible_reachable(
                    "postgres",
                    caps,
                    "target schema is empty but lacks CREATE privilege",
                )
            }
        }
        PgSchemaState::HasTables {
            has_store_meta: false,
            ..
        } => ProbeReport {
            reachable: true,
            backend_kind: "postgres".into(),
            classification: ProbeClassification::Foreign,
            capabilities: caps,
            namespace: None,
            format: None,
            writer_epoch: None,
            binding: None,
            reason: Some("non-empty schema has no store_meta table".into()),
        },
        PgSchemaState::HasTables {
            has_store_meta: true,
            can_read_store_meta: false,
        } => ProbeReport::inaccessible_reachable(
            "postgres",
            caps,
            "missing SELECT privilege on target store_meta table",
        ),
        PgSchemaState::HasTables {
            has_store_meta: true,
            can_read_store_meta: true,
        } => {
            let meta_sql =
                format!("SELECT format FROM \"{schema}\".store_meta WHERE singleton = 1");
            let format: Option<i64> = match client.query_opt(&meta_sql, &[]).await {
                Ok(Some(r)) => match r.try_get::<_, i64>(0) {
                    Ok(f) => Some(f),
                    Err(e) => {
                        return ProbeReport::incompatible(
                            "postgres",
                            true,
                            caps,
                            None,
                            super::postgres::sanitize_pg_err(&e),
                        );
                    }
                },
                Ok(None) => None,
                Err(e) => {
                    return ProbeReport::incompatible(
                        "postgres",
                        true,
                        caps,
                        None,
                        super::postgres::sanitize_pg_err(&e),
                    );
                }
            };
            let Some(format) = format else {
                return ProbeReport::incompatible(
                    "postgres",
                    true,
                    caps,
                    None,
                    "store_meta singleton row missing",
                );
            };
            if format != super::schema::SCHEMA_FORMAT_VERSION {
                return ProbeReport::incompatible(
                    "postgres",
                    true,
                    caps,
                    Some(format),
                    format!(
                        "unsupported postgres store format {format}; expected {}",
                        super::schema::SCHEMA_FORMAT_VERSION
                    ),
                );
            }
            let row_sql = format!(
                "SELECT namespace, writer_epoch, installation_id, binding_id, binding_operation_id FROM \"{schema}\".store_meta WHERE singleton = 1"
            );
            let row = match client.query_opt(&row_sql, &[]).await {
                Ok(Some(r)) => r,
                Ok(None) => {
                    return ProbeReport::incompatible(
                        "postgres",
                        true,
                        caps,
                        Some(format),
                        "store_meta singleton row missing",
                    );
                }
                Err(e) => {
                    return ProbeReport::incompatible(
                        "postgres",
                        true,
                        caps,
                        Some(format),
                        super::postgres::sanitize_pg_err(&e),
                    );
                }
            };
            let ns: String = row.get(0);
            let epoch: i64 = row.get(1);
            if epoch < 0 {
                return ProbeReport::incompatible(
                    "postgres",
                    true,
                    caps,
                    Some(format),
                    "negative writer_epoch in store_meta",
                );
            }
            let inst: Option<Vec<u8>> = row.get(2);
            let bind: Option<Vec<u8>> = row.get(3);
            let op: Option<Vec<u8>> = row.get(4);
            let receipt =
                match TargetReceipt::from_bytes(inst.as_deref(), bind.as_deref(), op.as_deref()) {
                    Ok(r) => r,
                    Err(e) => {
                        return ProbeReport::incompatible(
                            "postgres",
                            true,
                            caps,
                            Some(format),
                            e.to_string(),
                        );
                    }
                };
            let (classification, reason) = classify_receipt(
                &ns,
                receipt,
                expected_installation,
                expected_binding,
                expected_namespace,
            );
            ProbeReport {
                reachable: true,
                backend_kind: "postgres".into(),
                classification,
                capabilities: caps,
                namespace: Some(ns),
                format: Some(format),
                writer_epoch: Some(epoch as u64),
                binding: receipt,
                reason,
            }
        }
    }
}

#[cfg(feature = "storage-postgres")]
async fn bind_postgres(
    url: &str,
    schema: &str,
    require_tls: bool,
    receipt: &TargetReceipt,
    namespace: &str,
) -> StoreResult<ProbeReport> {
    use super::schema::{Engine, SCHEMA_FORMAT_VERSION, render_ddl};

    if require_tls {
        return Err(StoreError::Unsupported(
            "postgres TLS is required by target configuration, but adapter uses NoTls".into(),
        ));
    }
    super::postgres::validate_pg_schema(schema)?;
    super::postgres::reject_required_sslmode(url)?;
    let (mut client, connection) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .map_err(|e| {
            StoreError::Unavailable(format!(
                "postgres connect failed: {}",
                super::postgres::sanitize_pg_err(&e)
            ))
        })?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
        .batch_execute(&format!("SET search_path TO \"{schema}\""))
        .await
        .map_err(super::postgres::map_pg_err)?;
    let lock_key = format!("microcrab_bind:{schema}");
    let tx = client
        .transaction()
        .await
        .map_err(super::postgres::map_pg_err)?;
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
        &[&lock_key],
    )
    .await
    .map_err(super::postgres::map_pg_err)?;

    let ns_row = tx
        .query_opt(
            "SELECT oid, has_schema_privilege(current_user, oid, 'USAGE'), has_schema_privilege(current_user, oid, 'CREATE')
             FROM pg_namespace WHERE nspname = $1",
            &[&schema],
        )
        .await
        .map_err(super::postgres::map_pg_err)?;
    let Some(ns) = ns_row else {
        return Err(StoreError::NotFound(
            "target postgres schema does not exist".into(),
        ));
    };
    let ns_oid: u32 = ns.get(0);
    let can_usage: bool = ns.get(1);
    let can_create: bool = ns.get(2);
    if !can_usage || !can_create {
        return Err(StoreError::DeniedScope(
            "missing USAGE or CREATE privilege on target postgres schema".into(),
        ));
    }
    let object_count: i64 = tx
        .query_one(
            "SELECT
                (SELECT count(*) FROM pg_class WHERE relnamespace = $1 AND relkind IN ('r', 'p', 'v', 'm', 'S', 'f'))
              + (SELECT count(*) FROM pg_type WHERE typnamespace = $1 AND (typtype IN ('d', 'e') OR (typtype = 'c' AND typrelid = 0)))",
            &[&ns_oid],
        )
        .await
        .map_err(super::postgres::map_pg_err)?
        .get(0);
    if object_count == 0 {
        tx.batch_execute(&render_ddl(Engine::Postgres))
            .await
            .map_err(super::postgres::map_pg_err)?;
        let inst_bytes: &[u8] = receipt.installation_id.as_bytes();
        let bind_bytes: &[u8] = receipt.binding_id.as_bytes();
        let op_bytes: &[u8] = receipt.operation_id.as_bytes();
        tx.execute(
            "INSERT INTO store_meta(singleton, namespace, format, writer_epoch, dashboard_since, installation_id, binding_id, binding_operation_id)
             VALUES (1, $1, $2, 1, NULL, $3, $4, $5)",
            &[
                &namespace,
                &SCHEMA_FORMAT_VERSION,
                &inst_bytes,
                &bind_bytes,
                &op_bytes,
            ],
        )
        .await
        .map_err(super::postgres::map_pg_err)?;
        tx.commit().await.map_err(|err| {
            StoreError::Unknown(format!(
                "postgres bind commit outcome unknown: {}",
                super::postgres::sanitize_pg_err(&err)
            ))
        })?;
        return Ok(ProbeReport {
            reachable: true,
            backend_kind: "postgres".into(),
            classification: ProbeClassification::Matching,
            capabilities: pg_caps(),
            namespace: Some(namespace.to_owned()),
            format: Some(SCHEMA_FORMAT_VERSION),
            writer_epoch: Some(1),
            binding: Some(*receipt),
            reason: None,
        });
    }
    drop(tx);
    let report = probe_postgres(
        url,
        schema,
        false,
        receipt.installation_id,
        Some(receipt),
        namespace,
    )
    .await;
    if report.classification == ProbeClassification::Matching {
        Ok(report)
    } else {
        Err(StoreError::Conflict(report.reason.unwrap_or_else(|| {
            "target postgres schema already bound or foreign".into()
        })))
    }
}
