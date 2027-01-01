//! PostgreSQL 30-table parity adapter implementing `crate::storage::domain::ports::StorageInstance`.
//!
//! Architecture invariants (`storage_ir_relational_design.md` §6):
//! - Explicit validated schema qualification (`SET search_path TO "<schema>"`).
//! - Bounded connection pool with acquire timeout (`StoreError::ExhaustedBudget` on exhaustion).
//! - Writer epoch fencing: writable open increments `store_meta.writer_epoch`; every write
//!   transaction asserts it under `FOR SHARE` so a taken-over authority fails closed.
//! - Fresh-store bootstrap only: incompatible/mixed/unknown schemas refused before any write.

pub mod comms;
pub mod directory;
pub mod ext;
pub mod journal;
pub mod owner;

#[cfg(test)]
mod tests;

mod recovery;
use super::binding::{PgSchemaState, TargetReceipt, inspect_pg_schema, verify_open_binding};
use super::content::{
    ContentAssembly, DEFAULT_CHUNK_BYTES, MAX_ENCODED_FRAME_OVERHEAD, checked_chunk_count,
    prepare_content,
};
use super::schema::{Engine, SCHEMA_FORMAT_VERSION, render_ddl};
use crate::storage::domain::directory::DirectoryPort;
use crate::storage::sql::codecs::parse_session_state;
use async_trait::async_trait;
use microcrab_storage::ir::*;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};
use tokio_postgres::{Client, NoTls, Transaction, error::SqlState};

const DEFAULT_POOL_SIZE: usize = 8;
const DEFAULT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);

struct PoolInner {
    url: String,
    schema: String,
    idle: Mutex<Vec<Client>>,
    permits: Arc<Semaphore>,
    closed: Arc<tokio::sync::RwLock<bool>>,
}

pub(crate) struct PooledClient {
    client: Option<Client>,
    pool: Arc<PoolInner>,
    _permit: OwnedSemaphorePermit,
    _admission: tokio::sync::OwnedRwLockReadGuard<bool>,
}

impl std::ops::Deref for PooledClient {
    type Target = Client;
    fn deref(&self) -> &Self::Target {
        self.client
            .as_ref()
            .expect("pooled client present until drop")
    }
}

impl std::ops::DerefMut for PooledClient {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.client
            .as_mut()
            .expect("pooled client present until drop")
    }
}

impl Drop for PooledClient {
    fn drop(&mut self) {
        if let Some(client) = self.client.take()
            && !client.is_closed()
            && let Ok(mut guard) = self.pool.idle.try_lock()
        {
            guard.push(client);
        }
    }
}

/// Durable PostgreSQL instance backing all 30 approved tables in an isolated schema.
#[derive(Clone)]
pub struct PostgresStorageInstance {
    pool: Arc<PoolInner>,
    namespace: String,
    writer_epoch: i64,
    frame_cap: usize,
    read_only: bool,
}

pub(crate) fn validate_pg_schema(schema: &str) -> StoreResult<()> {
    if schema.is_empty() || schema.len() > 63 {
        return Err(StoreError::InvalidInput(
            "schema name must be 1..=63 bytes".into(),
        ));
    }
    let mut chars = schema.chars();
    let Some(first) = chars.next() else {
        return Err(StoreError::InvalidInput("empty schema name".into()));
    };
    if !(first.is_ascii_lowercase() || first == '_') {
        return Err(StoreError::InvalidInput(
            "schema name must start with lowercase ASCII letter or '_'".into(),
        ));
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
        return Err(StoreError::InvalidInput(
            "schema name may contain only lowercase ASCII, digits or '_'".into(),
        ));
    }
    Ok(())
}

/// Reject URLs/libpq strings requiring TLS when this adapter only connects with `NoTls`.
pub(crate) fn reject_required_sslmode(url: &str) -> StoreResult<()> {
    let check_pair = |pair: &str| -> StoreResult<()> {
        if let Some((k, v)) = pair.split_once('=')
            && k.eq_ignore_ascii_case("sslmode")
            && matches!(
                v.trim_matches(|c| c == '\'' || c == '"')
                    .to_ascii_lowercase()
                    .as_str(),
                "require" | "verify-ca" | "verify-full"
            )
        {
            return Err(StoreError::Unsupported(
                "postgres url requests TLS (sslmode), but adapter uses NoTls".into(),
            ));
        }
        Ok(())
    };
    if let Some(after_q) = url.split('?').nth(1) {
        let query = after_q.split('#').next().unwrap_or("");
        for pair in query.split('&') {
            check_pair(pair)?;
        }
    }
    for token in url.split_whitespace() {
        check_pair(token)?;
    }
    Ok(())
}

/// Produce a diagnostic message from a `tokio_postgres::Error` without echoing URLs/credentials.
pub(crate) fn sanitize_pg_err(err: &tokio_postgres::Error) -> String {
    if let Some(db) = err.as_db_error() {
        return format!("postgres error {}: {}", db.code().code(), db.message());
    }
    let raw = err.to_string();
    if raw.contains("://") || raw.contains('@') || raw.to_ascii_lowercase().contains("password=") {
        return "postgres connection or URL error (details redacted)".into();
    }
    raw
}

/// Connect a single PostgreSQL client and pin `search_path` to `schema`.
///
/// Transport security: uses `NoTls`, so this adapter is restricted to trusted
/// loopback/local/VPN deployments unless TLS transport is configured explicitly.
async fn connect_one(url: &str, schema: &str) -> StoreResult<Client> {
    reject_required_sslmode(url)?;
    let (client, connection) = tokio_postgres::connect(url, NoTls).await.map_err(|e| {
        StoreError::Unavailable(format!("postgres connect failed: {}", sanitize_pg_err(&e)))
    })?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
        .batch_execute(&format!("SET search_path TO \"{schema}\""))
        .await
        .map_err(map_pg_err)?;
    Ok(client)
}

impl PostgresStorageInstance {
    /// Open or bootstrap a fresh writable 30-table PostgreSQL schema (unmanaged declarative mode).
    pub async fn open(
        url: impl Into<String>,
        schema: impl Into<String>,
        namespace: impl Into<String>,
        frame_cap: usize,
        max_conns: usize,
    ) -> StoreResult<Self> {
        Self::open_with_binding(url, schema, namespace, frame_cap, max_conns, None).await
    }

    /// Open a managed PostgreSQL schema requiring an exact matching target-side binding receipt.
    pub async fn open_managed(
        url: impl Into<String>,
        schema: impl Into<String>,
        namespace: impl Into<String>,
        frame_cap: usize,
        max_conns: usize,
        expected_binding: &TargetReceipt,
    ) -> StoreResult<Self> {
        Self::open_with_binding(
            url,
            schema,
            namespace,
            frame_cap,
            max_conns,
            Some(expected_binding),
        )
        .await
    }

    async fn open_with_binding(
        url: impl Into<String>,
        schema: impl Into<String>,
        namespace: impl Into<String>,
        frame_cap: usize,
        max_conns: usize,
        expected_binding: Option<&TargetReceipt>,
    ) -> StoreResult<Self> {
        let url = url.into();
        let schema = schema.into();
        let namespace = namespace.into();
        validate_pg_schema(&schema)?;
        if namespace.is_empty() || namespace.contains('\0') {
            return Err(StoreError::InvalidInput(
                "namespace must be non-empty".into(),
            ));
        }
        if frame_cap == 0 || max_conns == 0 {
            return Err(StoreError::InvalidInput(
                "frame_cap and max_conns must be positive".into(),
            ));
        }
        let mut client = connect_one(&url, &schema).await?;
        let writer_epoch =
            bootstrap_or_verify_pg(&mut client, &schema, &namespace, true, expected_binding)
                .await?;
        let pool = Arc::new(PoolInner {
            url,
            schema,
            idle: Mutex::new(vec![client]),
            closed: Arc::new(tokio::sync::RwLock::new(false)),
            permits: Arc::new(Semaphore::new(max_conns)),
        });
        Ok(Self {
            pool,
            namespace,
            writer_epoch,
            frame_cap,
            read_only: false,
        })
    }

    pub async fn open_default(
        url: impl Into<String>,
        schema: impl Into<String>,
        namespace: impl Into<String>,
    ) -> StoreResult<Self> {
        Self::open(
            url,
            schema,
            namespace,
            DEFAULT_CHUNK_BYTES,
            DEFAULT_POOL_SIZE,
        )
        .await
    }

    /// Open an existing PostgreSQL schema strictly read-only.
    pub async fn open_readonly(
        url: impl Into<String>,
        schema: impl Into<String>,
        namespace: impl Into<String>,
        frame_cap: usize,
    ) -> StoreResult<Self> {
        let url = url.into();
        let schema = schema.into();
        let namespace = namespace.into();
        validate_pg_schema(&schema)?;
        if frame_cap == 0 {
            return Err(StoreError::InvalidInput(
                "frame_cap must be positive".into(),
            ));
        }
        let mut client = connect_one(&url, &schema).await?;
        let writer_epoch =
            bootstrap_or_verify_pg(&mut client, &schema, &namespace, false, None).await?;
        let pool = Arc::new(PoolInner {
            url,
            schema,
            idle: Mutex::new(vec![client]),
            closed: Arc::new(tokio::sync::RwLock::new(false)),
            permits: Arc::new(Semaphore::new(4)),
        });
        Ok(Self {
            pool,
            namespace,
            writer_epoch,
            frame_cap,
            read_only: true,
        })
    }

    pub(crate) fn frame_cap(&self) -> usize {
        self.frame_cap
    }

    #[cfg(test)]
    pub(crate) fn writer_epoch(&self) -> i64 {
        self.writer_epoch
    }

    pub(crate) fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub(crate) async fn acquire(&self) -> StoreResult<PooledClient> {
        let acquire = self.pool.permits.clone().acquire_owned();
        #[cfg(test)]
        let acquire = super::load_metrics::pool_permit(acquire);
        let permit = tokio::time::timeout(DEFAULT_ACQUIRE_TIMEOUT, acquire)
            .await
            .map_err(|_| StoreError::ExhaustedBudget("postgres pool exhausted".into()))?
            .map_err(|_| StoreError::Unavailable("postgres pool closed".into()))?;
        let admission = self.pool.closed.clone().read_owned().await;
        if *admission {
            return Err(StoreError::Unavailable("postgres instance drained".into()));
        }
        let existing = {
            let mut g = self.pool.idle.lock().await;
            g.pop().filter(|c| !c.is_closed())
        };
        let client = match existing {
            Some(c) => c,
            None => connect_one(&self.pool.url, &self.pool.schema).await?,
        };
        #[cfg(test)]
        if super::load_metrics::report_config() {
            super::load_metrics::postgres_config(&client, DEFAULT_ACQUIRE_TIMEOUT).await;
        }
        Ok(PooledClient {
            client: Some(client),
            pool: self.pool.clone(),
            _permit: permit,
            _admission: admission,
        })
    }

    pub(crate) fn ensure_writable(&self) -> StoreResult<()> {
        if self.read_only {
            return Err(StoreError::DeniedScope(
                "read-only postgres handle cannot perform writes".into(),
            ));
        }
        Ok(())
    }

    pub(crate) async fn check_writer_epoch(&self, tx: &Transaction<'_>) -> StoreResult<()> {
        self.ensure_writable()?;
        let current: i64 = tx
            .query_one(
                "SELECT writer_epoch FROM store_meta WHERE singleton = 1 FOR SHARE",
                &[],
            )
            .await
            .map_err(map_pg_err)?
            .get(0);
        if current != self.writer_epoch {
            return Err(StoreError::Conflict(format!(
                "stale writer_epoch: held {}, active {current}",
                self.writer_epoch
            )));
        }
        Ok(())
    }
}

async fn bootstrap_or_verify_pg(
    client: &mut Client,
    schema: &str,
    expected_namespace: &str,
    allow_bootstrap: bool,
    expected_binding: Option<&TargetReceipt>,
) -> StoreResult<i64> {
    match inspect_pg_schema(client, schema).await? {
        PgSchemaState::Missing => {
            return Err(StoreError::NotFound(
                "target postgres schema does not exist".into(),
            ));
        }
        PgSchemaState::Inaccessible(reason) => {
            return Err(StoreError::DeniedScope(reason));
        }
        PgSchemaState::Empty { can_create } => {
            if !allow_bootstrap || expected_binding.is_some() {
                return Err(StoreError::Unsupported(
                    "empty postgres schema cannot be opened without explicit bootstrap or binding"
                        .into(),
                ));
            }
            if !can_create {
                return Err(StoreError::DeniedScope(
                    "missing CREATE privilege on empty target postgres schema".into(),
                ));
            }
            let ddl = render_ddl(Engine::Postgres);
            let tx = client.transaction().await.map_err(map_pg_err)?;
            tx.batch_execute(&ddl).await.map_err(map_pg_err)?;
            tx.execute(
                "INSERT INTO store_meta(singleton, namespace, format, writer_epoch, dashboard_since, installation_id, binding_id, binding_operation_id) VALUES (1, $1, $2, 1, NULL, NULL, NULL, NULL)",
                &[&expected_namespace, &SCHEMA_FORMAT_VERSION],
            )
            .await
            .map_err(map_pg_err)?;
            commit_write_pg(tx).await?;
            return Ok(1);
        }
        PgSchemaState::HasTables {
            has_store_meta: false,
            ..
        } => {
            return Err(StoreError::Unsupported(
                "incompatible or foreign postgres schema (missing store_meta); refusing before any write".into(),
            ));
        }
        PgSchemaState::HasTables {
            has_store_meta: true,
            can_read_store_meta: false,
        } => {
            return Err(StoreError::DeniedScope(
                "missing SELECT privilege on target store_meta table".into(),
            ));
        }
        PgSchemaState::HasTables {
            has_store_meta: true,
            can_read_store_meta: true,
        } => {}
    }

    let format_row = client
        .query_opt("SELECT format FROM store_meta WHERE singleton = 1", &[])
        .await
        .map_err(map_pg_err)?;
    let Some(format_meta) = format_row else {
        return Err(StoreError::Corrupt(
            "store_meta singleton row missing in postgres schema".into(),
        ));
    };
    let format: i64 = format_meta.try_get(0).map_err(map_pg_err)?;
    if format != SCHEMA_FORMAT_VERSION {
        return Err(StoreError::Unsupported(format!(
            "unsupported postgres store format {format}; expected {SCHEMA_FORMAT_VERSION} (archive or reset the v{format} schema before starting microcrab-server)"
        )));
    }

    let row = client
        .query_opt(
            "SELECT namespace, format, writer_epoch, installation_id, binding_id, binding_operation_id FROM store_meta WHERE singleton = 1",
            &[],
        )
        .await
        .map_err(map_pg_err)?;
    let Some(meta) = row else {
        return Err(StoreError::Corrupt(
            "store_meta singleton row missing in postgres schema".into(),
        ));
    };
    let ns: String = meta.get(0);
    let _format: i64 = meta.get(1);
    let epoch: i64 = meta.get(2);
    let inst: Option<Vec<u8>> = meta.get(3);
    let bind: Option<Vec<u8>> = meta.get(4);
    let op: Option<Vec<u8>> = meta.get(5);
    let actual_binding =
        TargetReceipt::from_bytes(inst.as_deref(), bind.as_deref(), op.as_deref())?;
    verify_open_binding(actual_binding, expected_binding)?;
    if ns != expected_namespace {
        return Err(StoreError::DeniedScope(
            "postgres store namespace does not match".into(),
        ));
    }
    if allow_bootstrap {
        let tx = client.transaction().await.map_err(map_pg_err)?;
        let next_epoch: i64 = tx
            .query_one(
                "UPDATE store_meta SET writer_epoch = writer_epoch + 1 WHERE singleton = 1 RETURNING writer_epoch",
                &[],
            )
            .await
            .map_err(map_pg_err)?
            .get(0);
        commit_write_pg(tx).await?;
        Ok(next_epoch)
    } else {
        Ok(epoch)
    }
}

/// After sending COMMIT, a lost response cannot prove a rollback. Leave
/// reconciliation to the caller holding the original operation identity.
/// Ordinary statements, explicit rollback and read snapshots use map_pg_err.
async fn commit_write_pg(tx: Transaction<'_>) -> StoreResult<()> {
    tx.commit().await.map_err(|err| match err.code() {
        None => StoreError::Unknown(format!("postgres commit acknowledgement lost: {err}")),
        Some(code)
            if *code == SqlState::TRANSACTION_RESOLUTION_UNKNOWN
                || *code == SqlState::T_R_STATEMENT_COMPLETION_UNKNOWN
                || *code == SqlState::CONNECTION_FAILURE =>
        {
            StoreError::Unknown(format!("postgres commit outcome unknown ({})", code.code()))
        }
        Some(_) => map_pg_err(err),
    })
}

pub(crate) fn map_pg_err(err: tokio_postgres::Error) -> StoreError {
    let msg = sanitize_pg_err(&err);
    if let Some(code) = err.code() {
        if *code == SqlState::UNIQUE_VIOLATION
            || *code == SqlState::FOREIGN_KEY_VIOLATION
            || *code == SqlState::CHECK_VIOLATION
            || *code == SqlState::T_R_SERIALIZATION_FAILURE
            || *code == SqlState::T_R_DEADLOCK_DETECTED
        {
            return StoreError::Conflict(msg);
        }
    }
    StoreError::Unavailable(msg)
}

pub(crate) async fn ensure_owner_pg(
    tx: &Transaction<'_>,
    owner: &str,
    writes: &mut WriteCounts,
) -> StoreResult<()> {
    let n = tx
        .execute(
            "INSERT INTO owners(owner, rev, library_bytes) VALUES ($1, 0, 0) ON CONFLICT (owner) DO NOTHING",
            &[&owner],
        )
        .await
        .map_err(map_pg_err)?;
    writes.rows_inserted += n;
    Ok(())
}

pub(crate) async fn require_live_session_pg(
    tx: &Transaction<'_>,
    owner: &str,
    session_id: &str,
    allow_creating: bool,
) -> StoreResult<SessionStateKind> {
    let row = tx
        .query_opt(
            "SELECT owner, state FROM sessions WHERE sid = $1 FOR SHARE",
            &[&session_id],
        )
        .await
        .map_err(map_pg_err)?;
    crate::storage::sql::rows::require_live_session_row(
        row.map(|r| (r.get(0), r.get(1))),
        owner,
        session_id,
        allow_creating,
    )
}

pub(crate) async fn read_content_pg(
    tx: &Transaction<'_>,
    domain: &ContentDomain,
    digest: Digest32,
    frame_cap: usize,
) -> StoreResult<Option<Vec<u8>>> {
    use futures_util::TryStreamExt;
    use tokio_postgres::types::ToSql;

    let d_slice: &[u8] = digest.as_bytes();
    let cap =
        i64::try_from(frame_cap.saturating_add(MAX_ENCODED_FRAME_OVERHEAD)).unwrap_or(i64::MAX);
    let params: [&(dyn ToSql + Sync); 4] = [&domain.owner(), &domain.scope_key(), &d_slice, &cap];
    // Keep manifest and chunks in one statement snapshot. Suppress oversized
    // bytea values on the server before the driver can buffer them.
    let rows = tx
        .query_raw(
            "SELECT c.length, c.chunk_count, \
                    CASE WHEN x.ordinal IS NULL AND octet_length(c.inline_bytes) <= $4::bigint \
                         THEN c.inline_bytes END, \
                    x.ordinal, CASE WHEN c.inline_bytes IS NULL AND octet_length(x.chunk) <= $4::bigint \
                         THEN x.chunk END \
             FROM contents c LEFT JOIN content_chunks x USING (owner, scope, digest) \
             WHERE c.owner = $1 AND c.scope = $2 AND c.digest = $3 ORDER BY x.ordinal",
            params,
        )
        .await
        .map_err(map_pg_err)?;
    let mut rows = std::pin::pin!(rows);
    let mut assembly = None;
    while let Some(row) = rows.try_next().await.map_err(map_pg_err)? {
        if assembly.is_none() {
            assembly = Some(ContentAssembly::new(
                row.get(0),
                row.get(1),
                row.get(2),
                frame_cap,
            )?);
        }
        if let (Some(value), Some(ordinal)) = (&mut assembly, row.get(3)) {
            value.push(ordinal, row.get(4))?;
        }
    }
    assembly
        .map(|value| value.finish(digest.as_bytes()))
        .transpose()
}

pub(crate) async fn put_content_pg(
    tx: &Transaction<'_>,
    domain: &ContentDomain,
    bytes: &[u8],
    frame_cap: usize,
    writes: &mut WriteCounts,
) -> StoreResult<ContentRef> {
    domain.validate()?;
    ensure_owner_pg(tx, domain.owner(), writes).await?;
    let prepared = prepare_content(bytes, frame_cap).map_err(StoreError::InvalidInput)?;
    let d = Digest32(prepared.digest);
    if let Some(existing) = read_content_pg(tx, domain, d, frame_cap).await? {
        if existing != bytes {
            return Err(StoreError::Corrupt(
                "content digest collision or corrupt manifest in scope".into(),
            ));
        }
        writes.content_reused_hits += 1;
        return Ok(ContentRef {
            domain: domain.clone(),
            digest: d,
            length: prepared.length as u64,
        });
    }
    let owner = domain.owner();
    let scope = domain.scope_key();
    let d_slice: &[u8] = &prepared.digest;
    let chunk_count = prepared.chunks.len() as i64;
    let inline_param: Option<&[u8]> = prepared.inline_bytes.as_deref();
    let inserted = tx
        .execute(
            "INSERT INTO contents(owner, scope, digest, length, inline_bytes, chunk_count) VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (owner, scope, digest) DO NOTHING",
            &[&owner, &scope, &d_slice, &prepared.length, &inline_param, &chunk_count],
        )
        .await
        .map_err(map_pg_err)?;
    if inserted == 0 {
        let existing = read_content_pg(tx, domain, d, frame_cap)
            .await?
            .ok_or_else(|| StoreError::Corrupt("concurrent manifest vanished".into()))?;
        if existing != bytes {
            return Err(StoreError::Corrupt(
                "digest collision on concurrent insert".into(),
            ));
        }
        writes.content_reused_hits += 1;
        return Ok(ContentRef {
            domain: domain.clone(),
            digest: d,
            length: prepared.length as u64,
        });
    }
    for (idx, chunk) in prepared.chunks.iter().enumerate() {
        let ord = idx as i64;
        let chunk_slice: &[u8] = chunk.as_slice();
        tx.execute(
            "INSERT INTO content_chunks(owner, scope, digest, ordinal, chunk) VALUES ($1, $2, $3, $4, $5)",
            &[&owner, &scope, &d_slice, &ord, &chunk_slice],
        )
        .await
        .map_err(map_pg_err)?;
    }
    writes.rows_inserted += 1 + prepared.chunks.len() as u64;
    writes.content_manifests_added += 1;
    writes.content_chunks_added += prepared.chunks.len() as u64;
    writes.content_bytes_added += bytes.len() as u64;
    Ok(ContentRef {
        domain: domain.clone(),
        digest: d,
        length: prepared.length as u64,
    })
}

#[async_trait]
impl InstanceAuthority for PostgresStorageInstance {
    async fn meta(&self) -> StoreResult<StoreMeta> {
        let client = self.acquire().await?;
        let r = client
            .query_one(
                "SELECT namespace, format, writer_epoch, dashboard_since FROM store_meta WHERE singleton = 1",
                &[],
            )
            .await
            .map_err(map_pg_err)?;
        let ns: String = r.get(0);
        if ns != self.namespace {
            return Err(StoreError::DeniedScope("namespace mismatch".into()));
        }
        Ok(StoreMeta {
            namespace: ns,
            format: r.get::<_, i64>(1) as u64,
            writer_epoch: r.get::<_, i64>(2) as u64,
            dashboard_since_ms: r.get::<_, Option<i64>>(3).map(|v| v as u64),
            durable: true,
        })
    }

    async fn is_durable(&self) -> bool {
        true
    }

    async fn drain(&self) -> StoreResult<()> {
        let mut closed = self.pool.closed.write().await;
        *closed = true;
        self.pool.permits.close();
        self.pool.idle.lock().await.clear();
        Ok(())
    }

    async fn get_session_scope(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<(SessionScope, SessionStateKind)>> {
        let client = self.acquire().await?;
        let row = client
            .query_opt(
                crate::storage::sql::queries::SELECT_RUNTIME_SCOPE,
                &[&owner.owner, &session_id],
            )
            .await
            .map_err(map_pg_err)?;
        row.map(|r| {
            let scope = SessionScope {
                owner: owner.owner.clone(),
                session_id: session_id.to_owned(),
                root_session: r.get(0),
                parent_session: r.get(1),
                project_id: r.get(2),
            };
            Ok((scope, parse_session_state(r.get(3))?))
        })
        .transpose()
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
impl ContentPort for PostgresStorageInstance {
    async fn put_bytes(
        &self,
        domain: &ContentDomain,
        bytes: &[u8],
    ) -> StoreResult<CommitOutcome<ContentRef>> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        if let ContentDomain::Session { owner, session_id } = domain {
            let _ = require_live_session_pg(&tx, owner, session_id, true).await?;
        }
        let mut writes = WriteCounts::zero();
        let cref = put_content_pg(&tx, domain, bytes, self.frame_cap, &mut writes).await?;
        commit_write_pg(tx).await?;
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
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        let out = read_content_pg(&tx, domain, digest, self.frame_cap).await?;
        tx.commit().await.map_err(map_pg_err)?;
        Ok(out)
    }

    async fn chunk_count(
        &self,
        domain: &ContentDomain,
        digest: Digest32,
    ) -> StoreResult<Option<u64>> {
        domain.validate()?;
        let client = self.acquire().await?;
        let d_slice: &[u8] = digest.as_bytes();
        let row = client
            .query_opt(
                "SELECT length, chunk_count FROM contents WHERE owner = $1 AND scope = $2 AND digest = $3",
                &[&domain.owner(), &domain.scope_key(), &d_slice],
            )
            .await
            .map_err(map_pg_err)?;
        row.map(|r| checked_chunk_count(r.get(0), r.get(1), self.frame_cap))
            .transpose()
    }
}
