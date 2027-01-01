//! PostgreSQL `ServerExtensionPort` covering the Server-only tables and domain queries.

use super::directory::put_directory_payload_pg;
use super::owner::bind_library_content_pg;
use super::{
    PostgresStorageInstance, ensure_owner_pg, map_pg_err, put_content_pg, read_content_pg,
    require_live_session_pg,
};
use crate::storage::domain::client_tools::{
    ClientCallRow, ClientCatalogRow, InteractionReceiptRow,
};
use crate::storage::domain::configuration::ConfigurationEntry;
use crate::storage::domain::dialogue_reply::DialogueReplyEntry;
use crate::storage::domain::directory::{DirectoryPayload, OperationEntry};
use crate::storage::domain::execution::{ExecutionPinEntry, ExecutionPinKind};
use crate::storage::domain::library::{LibraryMountEntry, LibraryObjectEntry};
use crate::storage::domain::operations::{
    OperationPhase, OwnerOutcomePayload, OwnerReceipt, RequestBinding, TargetKind,
};
use crate::storage::domain::ports::ServerExtensionPort;
use crate::storage::domain::server_rows::{DashboardEventRow, RelayKeyRow};
use crate::storage::domain::teamwork::TeamworkEntry;
use crate::storage::orchestrator::dashboard::{
    UsageWindowEvent, check_dashboard_watermark, decide_dashboard_row_insert,
    is_aggregate_usage_ledger, plan_dashboard_projection, validate_and_dedup_dashboard_rows,
};
use crate::storage::orchestrator::envelopes::{self as operation};
use crate::storage::orchestrator::lifecycle::{validate_purge_root, validate_session_retire};
use crate::storage::orchestrator::quota::{
    check_library_create_quota, library_revision_number, project_library_cas_quota,
};
use crate::storage::orchestrator::receipts::{
    OwnerMutation, decode_replayed_owner_receipt, prepare_teamwork_cleanup,
};
use crate::storage::sql::codecs::{
    dashboard_offset, decode_digest32, parse_session_state, parse_target_kind, pin_kind_str,
    session_state_str, target_kind_str,
};
use crate::storage::sql::queries::{
    DASHBOARD_INSERT_EVENT, DASHBOARD_PRUNE_BOTH_OWNERS, DASHBOARD_PRUNE_SINGLE_OWNER,
    DASHBOARD_TRIM_BOTH_OWNERS, DASHBOARD_TRIM_SINGLE_OWNER, DELETE_TEAMWORK,
    LIBRARY_COUNT_BY_OWNER, LIBRARY_INSERT_OBJECT, LIBRARY_UPDATE_OBJECT_CAS, LIST_CONFIGURATIONS,
    LIST_LAGGING_USAGE_STREAMS, LIST_LIBRARY_MOUNTS, LIST_LIBRARY_OBJECTS, LIST_PINS_BY_KIND,
    LIST_TEAMWORKS, OWNER_UPDATE_LIBRARY_BYTES, PURGE_SESSION, RETIRE_DELETE_UNREFERENCED_OPS,
    RETIRE_MARK_SESSION, ROOT_PENDING_USAGE, UPDATE_DASHBOARD_WATERMARK,
};
use crate::storage::sql::rows::{
    library_mount_from_row, library_object_from_row, teamwork_entry_from_row,
};
use async_trait::async_trait;
use microcrab_storage::ir::*;

async fn apply_library_create_pg(
    tx: &tokio_postgres::Transaction<'_>,
    mut entry: LibraryObjectEntry,
    bytes: Option<&[u8]>,
    max_user_entries: u64,
    max_user_bytes: u64,
    session_mount: Option<&str>,
    project_mount: Option<&str>,
    frame_cap: usize,
    writes: &mut WriteCounts,
) -> StoreResult<LibraryObjectEntry> {
    // Lock owner quota row BEFORE checking object existence to keep lock order
    // consistent across concurrent LibraryCreate/LibraryCas submissions.
    let used: i64 = tx
        .query_one(
            "SELECT library_bytes FROM owners WHERE owner=$1 FOR UPDATE",
            &[&entry.owner],
        )
        .await
        .map_err(map_pg_err)?
        .get(0);
    if let Some(sid) = session_mount {
        require_live_session_pg(tx, &entry.owner, sid, true).await?;
    }
    if tx
        .query_opt(
            "SELECT 1 FROM library_objects WHERE owner=$1 AND object_id=$2 FOR UPDATE",
            &[&entry.owner, &entry.object_id],
        )
        .await
        .map_err(map_pg_err)?
        .is_some()
    {
        return Err(StoreError::Conflict(
            "library reference id already exists".into(),
        ));
    }
    let count: i64 = tx
        .query_one(LIBRARY_COUNT_BY_OWNER, &[&entry.owner])
        .await
        .map_err(map_pg_err)?
        .get(0);
    let new_bytes = bytes.map_or(entry.logical_bytes, |b| b.len() as u64);
    let projected = check_library_create_quota(
        count as u64,
        max_user_entries,
        used as u64,
        new_bytes,
        max_user_bytes,
    )?;
    bind_library_content_pg(tx, &mut entry, bytes, frame_cap, writes).await?;
    let proj_i = projected as i64;
    tx.execute(OWNER_UPDATE_LIBRARY_BYTES, &[&proj_i, &entry.owner])
        .await
        .map_err(map_pg_err)?;
    let d_opt: Option<&[u8]> = entry.digest.as_ref().map(|d| d.as_bytes().as_slice());
    let lb_i = entry.logical_bytes as i64;
    let md: &[u8] = &entry.metadata_bytes;
    let cr_i = entry.created_ms as i64;
    let up_i = entry.updated_ms as i64;
    tx.execute(
        LIBRARY_INSERT_OBJECT,
        &[
            &entry.owner,
            &entry.object_id,
            &entry.revision,
            &d_opt,
            &entry.title,
            &entry.media_type,
            &lb_i,
            &md,
            &cr_i,
            &up_i,
        ],
    )
    .await
    .map_err(map_pg_err)?;
    if let Some(sid) = session_mount {
        tx.execute(
            "INSERT INTO library_mounts(owner, target_kind, target_id, object_id) VALUES ($1,'session',$2,$3) ON CONFLICT DO NOTHING",
            &[&entry.owner, &sid, &entry.object_id],
        )
        .await
        .map_err(map_pg_err)?;
    }
    if let Some(pid) = project_mount {
        tx.execute(
            "INSERT INTO library_mounts(owner, target_kind, target_id, object_id) VALUES ($1,'project',$2,$3) ON CONFLICT DO NOTHING",
            &[&entry.owner, &pid, &entry.object_id],
        )
        .await
        .map_err(map_pg_err)?;
    }
    writes.rows_inserted += 1;
    Ok(entry)
}

async fn apply_library_cas_pg(
    tx: &tokio_postgres::Transaction<'_>,
    mut entry: LibraryObjectEntry,
    bytes: Option<&[u8]>,
    quota_limit_bytes: u64,
    expected_revision: &str,
    frame_cap: usize,
    writes: &mut WriteCounts,
) -> StoreResult<LibraryObjectEntry> {
    let used: i64 = tx
        .query_one(
            "SELECT library_bytes FROM owners WHERE owner=$1 FOR UPDATE",
            &[&entry.owner],
        )
        .await
        .map_err(map_pg_err)?
        .get(0);
    let old = tx
        .query_opt(
            "SELECT logical_bytes, revision FROM library_objects WHERE owner=$1 AND object_id=$2 FOR UPDATE",
            &[&entry.owner, &entry.object_id],
        )
        .await
        .map_err(map_pg_err)?
        .ok_or_else(|| StoreError::NotFound("library reference not found".into()))?;
    let old_bytes = old.get::<_, i64>(0) as u64;
    let cur_rev: String = old.get(1);
    if cur_rev != expected_revision {
        return Err(StoreError::Conflict(
            "library reference revision conflict".into(),
        ));
    }
    let new_bytes = bytes.map_or(entry.logical_bytes, |b| b.len() as u64);
    let projected =
        project_library_cas_quota(used as u64, old_bytes, new_bytes, quota_limit_bytes)?;
    bind_library_content_pg(tx, &mut entry, bytes, frame_cap, writes).await?;
    let d_opt: Option<&[u8]> = entry.digest.as_ref().map(|d| d.as_bytes().as_slice());
    let lb_i = entry.logical_bytes as i64;
    let md: &[u8] = &entry.metadata_bytes;
    let up_i = entry.updated_ms as i64;
    let updated = tx
        .execute(
            LIBRARY_UPDATE_OBJECT_CAS,
            &[
                &entry.revision,
                &d_opt,
                &entry.title,
                &entry.media_type,
                &lb_i,
                &md,
                &up_i,
                &entry.owner,
                &entry.object_id,
                &expected_revision,
            ],
        )
        .await
        .map_err(map_pg_err)?;
    if updated != 1 {
        return Err(StoreError::Conflict(
            "library reference revision conflict".into(),
        ));
    }
    let proj_i = projected as i64;
    tx.execute(OWNER_UPDATE_LIBRARY_BYTES, &[&proj_i, &entry.owner])
        .await
        .map_err(map_pg_err)?;
    writes.rows_updated += 2;
    Ok(entry)
}

async fn pending_root_usage<C: tokio_postgres::GenericClient>(
    client: &C,
    owner: &str,
    root: &str,
) -> StoreResult<Vec<StreamKey>> {
    let rows = client
        .query(ROOT_PENDING_USAGE, &[&owner, &root])
        .await
        .map_err(map_pg_err)?;
    let mut keys = Vec::new();
    for row in rows {
        let ledger: String = row.get(1);
        if !is_aggregate_usage_ledger(&ledger) {
            keys.push(StreamKey {
                owner: owner.to_owned(),
                session_id: row.get(0),
                kind: StreamKind::Usage,
                ledger,
            });
        }
    }
    Ok(keys)
}

#[async_trait]
impl ServerExtensionPort for PostgresStorageInstance {
    async fn get_or_init_dashboard_since(&self, default_ms: u64) -> StoreResult<u64> {
        let mut client = self.acquire().await?;
        if self.is_read_only() {
            let row = client
                .query_one(
                    "SELECT dashboard_since FROM store_meta WHERE singleton = 1",
                    &[],
                )
                .await
                .map_err(map_pg_err)?;
            let val: Option<i64> = row.get(0);
            return Ok(val.map_or(default_ms, |v| v as u64));
        }
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let current: Option<i64> = tx
            .query_one(
                "SELECT dashboard_since FROM store_meta WHERE singleton = 1 FOR UPDATE",
                &[],
            )
            .await
            .map_err(map_pg_err)?
            .get(0);
        let out = if let Some(ms) = current {
            ms as u64
        } else {
            let d = default_ms as i64;
            tx.execute(
                "UPDATE store_meta SET dashboard_since = $1 WHERE singleton = 1",
                &[&d],
            )
            .await
            .map_err(map_pg_err)?;
            default_ms
        };
        super::commit_write_pg(tx).await?;
        Ok(out)
    }

    async fn record_dashboard_events(
        &self,
        owner: &OwnerScope,
        rows: Vec<DashboardEventRow>,
        cutoff_ms: u64,
        capacity: usize,
    ) -> StoreResult<u64> {
        self.ensure_writable()?;
        let deduped = validate_and_dedup_dashboard_rows(&owner.owner, rows)?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let mut inserted = 0u64;
        for row in deduped {
            let existing = tx
                .query_opt(
                    "SELECT input FROM dashboard_events WHERE owner = $1 AND source = $2 AND origin = $3 FOR UPDATE",
                    &[&owner.owner, &row.source, &row.origin],
                )
                .await
                .map_err(map_pg_err)?
                .map(|r| r.get::<_, Vec<u8>>(0));
            if !decide_dashboard_row_insert(existing.as_deref(), &row, false, cutoff_ms)? {
                continue;
            }
            if inserted == 0 {
                ensure_owner_pg(&tx, &owner.owner, &mut WriteCounts::zero()).await?;
            }
            let input_b: &[u8] = row.input_hash.as_bytes();
            let occ = row.occurred_ms as i64;
            let exp = row.expires_ms as i64;
            let n = tx
                .execute(
                    DASHBOARD_INSERT_EVENT,
                    &[
                        &owner.owner,
                        &row.source,
                        &row.origin,
                        &input_b,
                        &occ,
                        &row.session_ref,
                        &row.source_id,
                        &row.metrics_bytes,
                        &exp,
                    ],
                )
                .await
                .map_err(map_pg_err)?;
            inserted += n;
        }
        let cutoff_i = cutoff_ms as i64;
        tx.execute(DASHBOARD_PRUNE_SINGLE_OWNER, &[&owner.owner, &cutoff_i])
            .await
            .map_err(map_pg_err)?;
        let cap_i = dashboard_offset(capacity);
        tx.execute(DASHBOARD_TRIM_SINGLE_OWNER, &[&owner.owner, &cap_i])
            .await
            .map_err(map_pg_err)?;
        super::commit_write_pg(tx).await?;
        Ok(inserted)
    }

    async fn read_dashboard_events(
        &self,
        owner: &OwnerScope,
        cutoff_ms: u64,
        limit: usize,
    ) -> StoreResult<Vec<DashboardEventRow>> {
        let client = self.acquire().await?;
        let cutoff_i = cutoff_ms as i64;
        let lim_i = limit as i64;
        let rows = client
            .query(
                "SELECT owner, source, origin, input, occurred, session_ref, source_id, metrics, expires \
                 FROM dashboard_events WHERE owner = $1 AND occurred >= $2 \
                 ORDER BY occurred DESC, source DESC, origin DESC LIMIT $3",
                &[&owner.owner, &cutoff_i, &lim_i],
            )
            .await
            .map_err(map_pg_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(DashboardEventRow {
                owner: r.get(0),
                source: r.get(1),
                origin: r.get(2),
                input_hash: decode_digest32(r.get(3))?,
                occurred_ms: r.get::<_, i64>(4) as u64,
                session_ref: r.get(5),
                source_id: r.get(6),
                metrics_bytes: r.get(7),
                expires_ms: r.get::<_, i64>(8) as u64,
            });
        }
        Ok(out)
    }

    async fn read_all_dashboard_events(
        &self,
        cutoff_ms: u64,
        limit: usize,
    ) -> StoreResult<Vec<crate::storage::domain::server_rows::AggregateDashboardEventRow>> {
        let client = self.acquire().await?;
        let cutoff_i = cutoff_ms as i64;
        let lim_i = limit as i64;
        let rows = client
            .query(
                "SELECT occurred, metrics \
                 FROM dashboard_events WHERE occurred >= $1 \
                 ORDER BY occurred DESC, source DESC, origin DESC LIMIT $2",
                &[&cutoff_i, &lim_i],
            )
            .await
            .map_err(map_pg_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(
                crate::storage::domain::server_rows::AggregateDashboardEventRow {
                    occurred_ms: r.get::<_, i64>(0) as u64,
                    metrics_bytes: r.get(1),
                },
            );
        }
        Ok(out)
    }

    async fn count_sessions_aggregate(
        &self,
    ) -> StoreResult<crate::storage::domain::server_rows::SessionAggregateCounts> {
        let client = self.acquire().await?;
        let row = client
            .query_one(
                "SELECT COUNT(*)::bigint, \
                        COALESCE(SUM(CASE WHEN NOT archived THEN 1 ELSE 0 END), 0)::bigint, \
                        COALESCE(SUM(CASE WHEN archived THEN 1 ELSE 0 END), 0)::bigint \
                 FROM sessions WHERE state != 'retired'",
                &[],
            )
            .await
            .map_err(map_pg_err)?;
        let total: i64 = row.get(0);
        let active: i64 = row.get(1);
        let archived: i64 = row.get(2);
        Ok(
            crate::storage::domain::server_rows::SessionAggregateCounts {
                total: total.max(0) as u64,
                active: active.max(0) as u64,
                archived: archived.max(0) as u64,
            },
        )
    }

    async fn prune_dashboard_events(&self, cutoff_ms: u64) -> StoreResult<u64> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let cutoff_i = cutoff_ms as i64;
        let n = tx
            .execute(
                "DELETE FROM dashboard_events WHERE occurred < $1 OR expires < $1",
                &[&cutoff_i],
            )
            .await
            .map_err(map_pg_err)?;
        super::commit_write_pg(tx).await?;
        Ok(n)
    }

    async fn lookup_relay_key(&self, digest: Digest32) -> StoreResult<Option<RelayKeyRow>> {
        let client = self.acquire().await?;
        let d_slice: &[u8] = digest.as_bytes();
        let row = client
            .query_opt(
                "SELECT owner, key_id, digest, rev, credential FROM relay_keys WHERE digest = $1",
                &[&d_slice],
            )
            .await
            .map_err(map_pg_err)?;
        let Some(r) = row else {
            return Ok(None);
        };
        Ok(Some(RelayKeyRow {
            owner: r.get(0),
            key_id: r.get(1),
            digest: decode_digest32(r.get(2))?,
            rev: r.get::<_, i64>(3) as u64,
            credential_bytes: r.get(4),
        }))
    }

    async fn list_relay_keys(
        &self,
        owner: &OwnerScope,
        limit: usize,
    ) -> StoreResult<Vec<RelayKeyRow>> {
        let client = self.acquire().await?;
        let lim_i = (limit + 1) as i64;
        let rows = client
            .query(
                "SELECT owner, key_id, digest, rev, credential FROM relay_keys WHERE owner = $1 LIMIT $2",
                &[&owner.owner, &lim_i],
            )
            .await
            .map_err(map_pg_err)?;
        if rows.len() > limit {
            return Err(StoreError::Corrupt(
                "oversized relay key owner index".into(),
            ));
        }
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(RelayKeyRow {
                owner: r.get(0),
                key_id: r.get(1),
                digest: decode_digest32(r.get(2))?,
                rev: r.get::<_, i64>(3) as u64,
                credential_bytes: r.get(4),
            });
        }
        Ok(out)
    }

    async fn create_relay_key(&self, row: RelayKeyRow, max_per_owner: usize) -> StoreResult<()> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let mut writes = WriteCounts::zero();
        ensure_owner_pg(&tx, &row.owner, &mut writes).await?;
        let offset = max_per_owner.saturating_sub(1) as i64;
        let at_cap: bool = tx
            .query_one(
                "SELECT EXISTS(SELECT 1 FROM relay_keys WHERE owner = $1 LIMIT 1 OFFSET $2)",
                &[&row.owner, &offset],
            )
            .await
            .map_err(map_pg_err)?
            .get(0);
        if at_cap {
            return Err(StoreError::ExhaustedBudget(
                "relay key retention limit reached".into(),
            ));
        }
        let d_slice: &[u8] = row.digest.as_bytes();
        let rev_i = row.rev as i64;
        tx.execute(
            "INSERT INTO relay_keys(owner, key_id, digest, rev, credential) VALUES ($1, $2, $3, $4, $5)",
            &[&row.owner, &row.key_id, &d_slice, &rev_i, &row.credential_bytes],
        )
        .await
        .map_err(map_pg_err)?;
        super::commit_write_pg(tx).await?;
        Ok(())
    }

    async fn update_relay_key(
        &self,
        owner: &OwnerScope,
        key_id: &str,
        expected_rev: u64,
        credential_bytes: Vec<u8>,
    ) -> StoreResult<RelayKeyRow> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let row = tx
            .query_opt(
                "SELECT digest, rev FROM relay_keys WHERE owner = $1 AND key_id = $2 FOR UPDATE",
                &[&owner.owner, &key_id],
            )
            .await
            .map_err(map_pg_err)?
            .ok_or_else(|| StoreError::NotFound("relay key not found".into()))?;
        let cur_rev: i64 = row.get(1);
        if cur_rev as u64 != expected_rev {
            return Err(StoreError::Conflict("relay key revision changed".into()));
        }
        let next_rev = expected_rev
            .checked_add(1)
            .ok_or_else(|| StoreError::Conflict("relay key revision overflow".into()))?;
        let next_i = next_rev as i64;
        tx.execute(
            "UPDATE relay_keys SET rev = $1, credential = $2 WHERE owner = $3 AND key_id = $4",
            &[&next_i, &credential_bytes, &owner.owner, &key_id],
        )
        .await
        .map_err(map_pg_err)?;
        super::commit_write_pg(tx).await?;
        Ok(RelayKeyRow {
            owner: owner.owner.clone(),
            key_id: key_id.to_owned(),
            digest: decode_digest32(row.get(0))?,
            rev: next_rev,
            credential_bytes,
        })
    }

    async fn delete_relay_key(
        &self,
        owner: &OwnerScope,
        key_id: &str,
        expected_rev: u64,
    ) -> StoreResult<()> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let row = tx
            .query_opt(
                "SELECT rev FROM relay_keys WHERE owner = $1 AND key_id = $2 FOR UPDATE",
                &[&owner.owner, &key_id],
            )
            .await
            .map_err(map_pg_err)?
            .ok_or_else(|| StoreError::NotFound("relay key not found".into()))?;
        let cur_rev: i64 = row.get(0);
        if cur_rev as u64 != expected_rev {
            return Err(StoreError::Conflict("relay key revision changed".into()));
        }
        tx.execute(
            "DELETE FROM relay_keys WHERE owner = $1 AND key_id = $2",
            &[&owner.owner, &key_id],
        )
        .await
        .map_err(map_pg_err)?;
        super::commit_write_pg(tx).await?;
        Ok(())
    }

    async fn touch_relay_key(
        &self,
        owner: &OwnerScope,
        key_id: &str,
        updater: Box<dyn FnOnce(Vec<u8>) -> Option<Vec<u8>> + Send + 'static>,
    ) -> StoreResult<bool> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let row = tx
            .query_opt(
                "SELECT credential FROM relay_keys WHERE owner = $1 AND key_id = $2 FOR UPDATE",
                &[&owner.owner, &key_id],
            )
            .await
            .map_err(map_pg_err)?;
        let Some(r) = row else {
            return Ok(false);
        };
        let bytes: Vec<u8> = r.get(0);
        if let Some(updated) = updater(bytes) {
            tx.execute(
                "UPDATE relay_keys SET credential = $1 WHERE owner = $2 AND key_id = $3",
                &[&updated, &owner.owner, &key_id],
            )
            .await
            .map_err(map_pg_err)?;
            super::commit_write_pg(tx).await?;
            return Ok(true);
        }
        Ok(false)
    }

    async fn put_client_catalog(&self, row: ClientCatalogRow) -> StoreResult<()> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        require_live_session_pg(&tx, &row.owner, &row.session_id, true).await?;
        let mut writes = WriteCounts::zero();
        let domain = ContentDomain::Session {
            owner: row.owner.clone(),
            session_id: row.session_id.clone(),
        };
        let def_ref = put_content_pg(
            &tx,
            &domain,
            &row.definitions_bytes,
            self.frame_cap(),
            &mut writes,
        )
        .await?;
        if row.configured {
            tx.execute(
                "UPDATE client_catalogs SET configured = false WHERE owner = $1 AND sid = $2 AND configured = true",
                &[&row.owner, &row.session_id],
            )
            .await
            .map_err(map_pg_err)?;
        }
        if row.staged {
            tx.execute(
                "UPDATE client_catalogs SET staged = false WHERE owner = $1 AND sid = $2 AND staged = true",
                &[&row.owner, &row.session_id],
            )
            .await
            .map_err(map_pg_err)?;
        }
        let epoch_i = row.epoch as i64;
        let d_slice: &[u8] = row.digest.as_bytes();
        let def_slice: &[u8] = def_ref.digest.as_bytes();
        tx.execute(
            "INSERT INTO client_catalogs(owner, sid, epoch, digest, definitions, configured, staged) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) \
             ON CONFLICT (owner, sid, epoch, digest) DO UPDATE SET configured = EXCLUDED.configured, staged = EXCLUDED.staged",
            &[
                &row.owner,
                &row.session_id,
                &epoch_i,
                &d_slice,
                &def_slice,
                &row.configured,
                &row.staged,
            ],
        )
        .await
        .map_err(map_pg_err)?;
        super::commit_write_pg(tx).await?;
        Ok(())
    }

    async fn list_client_catalogs(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<ClientCatalogRow>> {
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        let domain = ContentDomain::Session {
            owner: owner.owner.clone(),
            session_id: session_id.to_owned(),
        };
        let rows = tx
            .query(
                "SELECT epoch, digest, definitions, configured, staged FROM client_catalogs \
                 WHERE owner = $1 AND sid = $2 ORDER BY epoch ASC, digest ASC",
                &[&owner.owner, &session_id],
            )
            .await
            .map_err(map_pg_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let def_d = decode_digest32(r.get(2))?;
            let definitions_bytes = read_content_pg(&tx, &domain, def_d, self.frame_cap())
                .await?
                .ok_or_else(|| StoreError::Corrupt("missing client_catalogs definitions".into()))?;
            out.push(ClientCatalogRow {
                owner: owner.owner.clone(),
                session_id: session_id.to_owned(),
                epoch: r.get::<_, i64>(0) as u64,
                digest: decode_digest32(r.get(1))?,
                definitions_bytes,
                configured: r.get(3),
                staged: r.get(4),
            });
        }
        tx.commit().await.map_err(map_pg_err)?;
        Ok(out)
    }

    async fn commit_client_batch(
        &self,
        calls: Vec<ClientCallRow>,
        receipts: Vec<InteractionReceiptRow>,
    ) -> StoreResult<()> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        for row in calls {
            require_live_session_pg(&tx, &row.owner, &row.session_id, true).await?;
            let existing_rev = tx
                .query_opt(
                    "SELECT rev FROM client_calls WHERE owner = $1 AND sid = $2 AND invocation = $3 FOR UPDATE",
                    &[&row.owner, &row.session_id, &row.invocation],
                )
                .await
                .map_err(map_pg_err)?;
            if existing_rev.is_none() && row.rev != 1 {
                return Err(StoreError::Conflict(
                    "new client invocation must start at revision 1".into(),
                ));
            }
            let mut writes = WriteCounts::zero();
            let domain = ContentDomain::Session {
                owner: row.owner.clone(),
                session_id: row.session_id.clone(),
            };
            let req_ref = put_content_pg(
                &tx,
                &domain,
                &row.request_bytes,
                self.frame_cap(),
                &mut writes,
            )
            .await?;
            let out_digest = match &row.outcome_bytes {
                Some(b) => Some(
                    put_content_pg(&tx, &domain, b, self.frame_cap(), &mut writes)
                        .await?
                        .digest,
                ),
                None => None,
            };
            let epoch_i = row.epoch as i64;
            let rev_i = row.rev as i64;
            let created_i = row.created_ms as i64;
            let deadline_i = row.deadline_ms as i64;
            let settled_i = row.settled_ms.map(|v| v as i64);
            let cat_slice: &[u8] = row.catalog.as_bytes();
            let req_slice: &[u8] = req_ref.digest.as_bytes();
            let out_slice: Option<&[u8]> = out_digest.as_ref().map(|d| d.as_bytes().as_slice());
            let changed = tx.execute(
            "INSERT INTO client_calls(owner, sid, invocation, epoch, catalog, call_id, attempt, status, rev, request, outcome, created, deadline, settled, flags) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15) \
             ON CONFLICT (owner, sid, invocation) DO UPDATE SET \
             status = EXCLUDED.status, rev = EXCLUDED.rev, request = EXCLUDED.request, outcome = EXCLUDED.outcome, settled = EXCLUDED.settled, flags = EXCLUDED.flags WHERE client_calls.rev + 1 = EXCLUDED.rev AND client_calls.request = EXCLUDED.request AND client_calls.catalog = EXCLUDED.catalog AND client_calls.call_id = EXCLUDED.call_id",
            &[
                &row.owner,
                &row.session_id,
                &row.invocation,
                &epoch_i,
                &cat_slice,
                &row.call_id,
                &row.attempt,
                &row.status,
                &rev_i,
                &req_slice,
                &out_slice,
                &created_i,
                &deadline_i,
                &settled_i,
                &row.flags_bytes,
            ],
        )
        .await
        .map_err(map_pg_err)?;
            if changed != 1 {
                return Err(StoreError::Conflict(
                    "client invocation revision or input changed".into(),
                ));
            }
        }
        for row in receipts {
            require_live_session_pg(&tx, &row.owner, &row.session_id, true).await?;
            let existing = tx
            .query_opt(
                "SELECT input FROM interaction_receipts WHERE owner = $1 AND sid = $2 AND kind = $3 AND decision_id = $4 FOR SHARE",
                &[&row.owner, &row.session_id, &row.kind, &row.decision_id],
            )
            .await
            .map_err(map_pg_err)?;
            if let Some(prev) = existing {
                let prev_input: Vec<u8> = prev.get(0);
                if prev_input.as_slice() == row.input_hash.as_bytes() {
                    continue;
                }
                return Err(StoreError::Conflict(
                    "interaction outcome is immutable".into(),
                ));
            }
            let mut writes = WriteCounts::zero();
            let domain = ContentDomain::Session {
                owner: row.owner.clone(),
                session_id: row.session_id.clone(),
            };
            let out_digest = match &row.outcome_bytes {
                Some(b) => Some(
                    put_content_pg(&tx, &domain, b, self.frame_cap(), &mut writes)
                        .await?
                        .digest,
                ),
                None => None,
            };
            let input_slice: &[u8] = row.input_hash.as_bytes();
            let out_slice: Option<&[u8]> = out_digest.as_ref().map(|d| d.as_bytes().as_slice());
            tx.execute(
            "INSERT INTO interaction_receipts(owner, sid, kind, decision_id, invocation, input, status, outcome) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            &[
                &row.owner,
                &row.session_id,
                &row.kind,
                &row.decision_id,
                &row.invocation,
                &input_slice,
                &row.status,
                &out_slice,
            ],
        )
        .await
        .map_err(map_pg_err)?;
        }
        super::commit_write_pg(tx).await?;
        Ok(())
    }

    async fn list_client_calls(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<ClientCallRow>> {
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        let domain = ContentDomain::Session {
            owner: owner.owner.clone(),
            session_id: session_id.to_owned(),
        };
        let rows = tx
            .query(
                "SELECT invocation, epoch, catalog, call_id, attempt, status, rev, request, outcome, created, deadline, settled, flags \
                 FROM client_calls WHERE owner = $1 AND sid = $2 ORDER BY created ASC, invocation ASC",
                &[&owner.owner, &session_id],
            )
            .await
            .map_err(map_pg_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let req_d = decode_digest32(r.get(7))?;
            let out_d = r
                .get::<_, Option<Vec<u8>>>(8)
                .map(decode_digest32)
                .transpose()?;
            let request_bytes = read_content_pg(&tx, &domain, req_d, self.frame_cap())
                .await?
                .ok_or_else(|| {
                    StoreError::Corrupt("missing client_calls request content".into())
                })?;
            let outcome_bytes = match out_d {
                Some(d) => Some(
                    read_content_pg(&tx, &domain, d, self.frame_cap())
                        .await?
                        .ok_or_else(|| {
                            StoreError::Corrupt("missing client_calls outcome content".into())
                        })?,
                ),
                None => None,
            };
            out.push(ClientCallRow {
                owner: owner.owner.clone(),
                session_id: session_id.to_owned(),
                invocation: r.get(0),
                epoch: r.get::<_, i64>(1) as u64,
                catalog: decode_digest32(r.get(2))?,
                call_id: r.get(3),
                attempt: r.get(4),
                status: r.get(5),
                rev: r.get::<_, i64>(6) as u64,
                request_bytes,
                outcome_bytes,
                created_ms: r.get::<_, i64>(9) as u64,
                deadline_ms: r.get::<_, i64>(10) as u64,
                settled_ms: r.get::<_, Option<i64>>(11).map(|v| v as u64),
                flags_bytes: r.get(12),
            });
        }
        tx.commit().await.map_err(map_pg_err)?;
        Ok(out)
    }

    async fn record_interaction_receipt(&self, row: InteractionReceiptRow) -> StoreResult<bool> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let existing = tx
            .query_opt(
                "SELECT input FROM interaction_receipts WHERE owner = $1 AND sid = $2 AND kind = $3 AND decision_id = $4 FOR SHARE",
                &[&row.owner, &row.session_id, &row.kind, &row.decision_id],
            )
            .await
            .map_err(map_pg_err)?;
        if let Some(prev) = existing {
            let prev_input: Vec<u8> = prev.get(0);
            if prev_input.as_slice() == row.input_hash.as_bytes() {
                return Ok(false);
            }
            return Err(StoreError::Conflict(
                "interaction outcome is immutable".into(),
            ));
        }
        let mut writes = WriteCounts::zero();
        let domain = ContentDomain::Session {
            owner: row.owner.clone(),
            session_id: row.session_id.clone(),
        };
        let out_digest = match &row.outcome_bytes {
            Some(b) => Some(
                put_content_pg(&tx, &domain, b, self.frame_cap(), &mut writes)
                    .await?
                    .digest,
            ),
            None => None,
        };
        let input_slice: &[u8] = row.input_hash.as_bytes();
        let out_slice: Option<&[u8]> = out_digest.as_ref().map(|d| d.as_bytes().as_slice());
        tx.execute(
            "INSERT INTO interaction_receipts(owner, sid, kind, decision_id, invocation, input, status, outcome) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            &[
                &row.owner,
                &row.session_id,
                &row.kind,
                &row.decision_id,
                &row.invocation,
                &input_slice,
                &row.status,
                &out_slice,
            ],
        )
        .await
        .map_err(map_pg_err)?;
        super::commit_write_pg(tx).await?;
        Ok(true)
    }

    async fn get_interaction_receipt(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        kind: &str,
        decision_id: &str,
    ) -> StoreResult<Option<InteractionReceiptRow>> {
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        let row = tx
            .query_opt(
                "SELECT invocation, input, status, outcome FROM interaction_receipts \
                 WHERE owner = $1 AND sid = $2 AND kind = $3 AND decision_id = $4",
                &[&owner.owner, &session_id, &kind, &decision_id],
            )
            .await
            .map_err(map_pg_err)?;
        let Some(r) = row else {
            return Ok(None);
        };
        let domain = ContentDomain::Session {
            owner: owner.owner.clone(),
            session_id: session_id.to_owned(),
        };
        let out_d = r
            .get::<_, Option<Vec<u8>>>(3)
            .map(decode_digest32)
            .transpose()?;
        let outcome_bytes = match out_d {
            Some(d) => Some(
                read_content_pg(&tx, &domain, d, self.frame_cap())
                    .await?
                    .ok_or_else(|| {
                        StoreError::Corrupt("missing interaction outcome content".into())
                    })?,
            ),
            None => None,
        };
        tx.commit().await.map_err(map_pg_err)?;
        Ok(Some(InteractionReceiptRow {
            owner: owner.owner.clone(),
            session_id: session_id.to_owned(),
            kind: kind.to_owned(),
            decision_id: decision_id.to_owned(),
            invocation: r.get(0),
            input_hash: decode_digest32(r.get(1))?,
            status: r.get(2),
            outcome_bytes,
        }))
    }

    async fn list_interaction_receipts(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        kind: Option<&str>,
    ) -> StoreResult<Vec<InteractionReceiptRow>> {
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        let rows = match kind {
            Some(k) => {
                tx.query(
                    "SELECT kind, decision_id, invocation, input, status, outcome FROM interaction_receipts \
                     WHERE owner = $1 AND sid = $2 AND kind = $3 ORDER BY decision_id ASC",
                    &[&owner.owner, &session_id, &k],
                )
                .await
                .map_err(map_pg_err)?
            }
            None => {
                tx.query(
                    "SELECT kind, decision_id, invocation, input, status, outcome FROM interaction_receipts \
                     WHERE owner = $1 AND sid = $2 ORDER BY kind ASC, decision_id ASC",
                    &[&owner.owner, &session_id],
                )
                .await
                .map_err(map_pg_err)?
            }
        };
        let domain = ContentDomain::Session {
            owner: owner.owner.clone(),
            session_id: session_id.to_owned(),
        };
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let out_d = r
                .get::<_, Option<Vec<u8>>>(5)
                .map(decode_digest32)
                .transpose()?;
            let outcome_bytes = match out_d {
                Some(d) => Some(
                    read_content_pg(&tx, &domain, d, self.frame_cap())
                        .await?
                        .ok_or_else(|| {
                            StoreError::Corrupt("missing interaction outcome content".into())
                        })?,
                ),
                None => None,
            };
            out.push(InteractionReceiptRow {
                owner: owner.owner.clone(),
                session_id: session_id.to_owned(),
                kind: r.get(0),
                decision_id: r.get(1),
                invocation: r.get(2),
                input_hash: decode_digest32(r.get(3))?,
                status: r.get(4),
                outcome_bytes,
            });
        }
        tx.commit().await.map_err(map_pg_err)?;
        Ok(out)
    }

    async fn session_owner_global(&self, session_id: &str) -> StoreResult<Option<String>> {
        let client = self.acquire().await?;
        let row = client
            .query_opt("SELECT owner FROM sessions WHERE sid = $1", &[&session_id])
            .await
            .map_err(map_pg_err)?;
        Ok(row.map(|r| r.get(0)))
    }

    async fn list_children_page(
        &self,
        owner: &OwnerScope,
        parent_session: &str,
        after_sid: Option<&str>,
        limit: usize,
    ) -> StoreResult<Vec<String>> {
        let client = self.acquire().await?;
        let lim_i = limit as i64;
        let rows = match after_sid {
            Some(cursor) => client
                .query(
                    "SELECT sid FROM sessions WHERE owner = $1 AND parent = $2 AND sid > $3 \
                         ORDER BY sid ASC LIMIT $4",
                    &[&owner.owner, &parent_session, &cursor, &lim_i],
                )
                .await
                .map_err(map_pg_err)?,
            None => client
                .query(
                    "SELECT sid FROM sessions WHERE owner = $1 AND parent = $2 \
                         ORDER BY sid ASC LIMIT $3",
                    &[&owner.owner, &parent_session, &lim_i],
                )
                .await
                .map_err(map_pg_err)?,
        };
        Ok(rows.into_iter().map(|r| r.get(0)).collect())
    }

    async fn list_configurations(
        &self,
        owner: &OwnerScope,
        kind: &str,
    ) -> StoreResult<Vec<ConfigurationEntry>> {
        let client = self.acquire().await?;
        let rows = client
            .query(LIST_CONFIGURATIONS, &[&owner.owner, &kind])
            .await
            .map_err(map_pg_err)?;
        Ok(rows
            .into_iter()
            .map(|r| ConfigurationEntry {
                owner: owner.owner.clone(),
                kind: kind.to_owned(),
                target: r.get(0),
                rev: r.get::<_, i64>(1) as u64,
                deleted: r.get(2),
                value_bytes: r.get(3),
            })
            .collect())
    }

    async fn list_teamworks(&self, owner: &OwnerScope) -> StoreResult<Vec<TeamworkEntry>> {
        let client = self.acquire().await?;
        let rows = client
            .query(LIST_TEAMWORKS, &[&owner.owner])
            .await
            .map_err(map_pg_err)?;
        Ok(rows
            .into_iter()
            .map(|r| {
                teamwork_entry_from_row(
                    owner.owner.clone(),
                    r.get(0),
                    r.get(1),
                    r.get(2),
                    r.get(3),
                    r.get(4),
                    r.get(5),
                    r.get(6),
                    r.get(7),
                    r.get(8),
                )
            })
            .collect())
    }

    async fn delete_teamwork(
        &self,
        owner: &OwnerScope,
        team_id: &str,
        expected_rev: u64,
    ) -> StoreResult<bool> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let row = tx
            .query_opt(
                "SELECT rev FROM teamworks WHERE owner = $1 AND team = $2 FOR UPDATE",
                &[&owner.owner, &team_id],
            )
            .await
            .map_err(map_pg_err)?;
        let Some(r) = row else {
            return Ok(false);
        };
        let cur_rev: i64 = r.get(0);
        if cur_rev as u64 != expected_rev {
            return Err(StoreError::Conflict("teamwork revision conflict".into()));
        }
        tx.execute(DELETE_TEAMWORK, &[&owner.owner, &team_id])
            .await
            .map_err(map_pg_err)?;
        super::commit_write_pg(tx).await?;
        Ok(true)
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
        let mut client = self.acquire().await?;
        let tx = client
            .build_transaction()
            .read_only(true)
            .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
            .start()
            .await
            .map_err(map_pg_err)?;
        let Some(row) = tx.query_opt(
            "SELECT digest, logical_bytes FROM library_objects WHERE owner=$1 AND object_id=$2 AND scope=''",
            &[&owner.owner, &id],
        ).await.map_err(map_pg_err)? else { return Ok(None) };
        let Some(digest) = row.get::<_, Option<Vec<u8>>>(0) else {
            return Ok(None);
        };
        let length: i64 = row.get(1);
        let data =
            read_content_pg(&tx, &domain, decode_digest32(digest)?, self.frame_cap()).await?;
        tx.commit().await.map_err(map_pg_err)?;
        crate::storage::content::library_payload(data, length as u64).map(Some)
    }

    async fn collect_library_content(
        &self,
        owner: &OwnerScope,
        digest: Digest32,
    ) -> StoreResult<bool> {
        self.ensure_writable()?;
        let owner = OwnerScope::new(owner.owner.clone())?.owner;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        // Same lock order as create, CAS and delete. Use a fresh statement
        // snapshot after waiting for a concurrent object publication.
        tx.query_opt("SELECT 1 FROM owners WHERE owner=$1 FOR UPDATE", &[&owner])
            .await
            .map_err(map_pg_err)?;
        let bytes: &[u8] = digest.as_bytes();
        let removed = tx.execute(
            "DELETE FROM contents WHERE owner=$1 AND scope='' AND digest=$2 \
             AND NOT EXISTS (SELECT 1 FROM library_objects WHERE owner=$1 AND scope='' AND digest=$2)",
            &[&owner, &bytes],
        ).await.map_err(map_pg_err)?;
        super::commit_write_pg(tx).await?;
        Ok(removed == 1)
    }

    async fn list_library_objects(
        &self,
        owner: &OwnerScope,
    ) -> StoreResult<Vec<LibraryObjectEntry>> {
        let client = self.acquire().await?;
        let rows = client
            .query(LIST_LIBRARY_OBJECTS, &[&owner.owner])
            .await
            .map_err(map_pg_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(library_object_from_row(
                owner.owner.clone(),
                r.get(0),
                r.get(1),
                r.get(2),
                r.get(3),
                r.get(4),
                r.get(5),
                r.get(6),
                r.get(7),
                r.get(8),
            )?);
        }
        Ok(out)
    }

    async fn list_library_mounts(&self, owner: &OwnerScope) -> StoreResult<Vec<LibraryMountEntry>> {
        let client = self.acquire().await?;
        let rows = client
            .query(LIST_LIBRARY_MOUNTS, &[&owner.owner])
            .await
            .map_err(map_pg_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let target_kind: String = r.get(0);
            out.push(library_mount_from_row(
                owner.owner.clone(),
                &target_kind,
                r.get(1),
                r.get(2),
            )?);
        }
        Ok(out)
    }

    async fn list_pins_by_kind(
        &self,
        owner: &OwnerScope,
        kind: ExecutionPinKind,
    ) -> StoreResult<Vec<ExecutionPinEntry>> {
        let client = self.acquire().await?;
        let kind_s = pin_kind_str(kind);
        let rows = client
            .query(LIST_PINS_BY_KIND, &[&owner.owner, &kind_s])
            .await
            .map_err(map_pg_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(ExecutionPinEntry {
                owner: owner.owner.clone(),
                kind,
                binding: r.get(0),
                scope: r.get(1),
                digest: decode_digest32(r.get(2))?,
                pin_bytes: r.get(3),
            });
        }
        Ok(out)
    }

    async fn list_session_operations(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<OperationEntry>> {
        let client = self.acquire().await?;
        super::directory::session_op_rows(&*client, owner, session_id).await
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
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let mut writes = WriteCounts::zero();
        ensure_owner_pg(&tx, &scope.owner, &mut writes).await?;
        let domain = ContentDomain::Session {
            owner: scope.owner.clone(),
            session_id: scope.session_id.clone(),
        };
        let current = tx
            .query_opt(
                "SELECT owner, rev, state FROM sessions WHERE sid = $1 FOR UPDATE",
                &[&scope.session_id],
            )
            .await
            .map_err(map_pg_err)?;
        let state_s = session_state_str(state);
        let next_i = next_rev as i64;
        let created_i = created_ms as i64;
        let updated_i = updated_ms as i64;
        if is_create {
            if current.is_some() {
                return Err(StoreError::Conflict("session already exists".into()));
            }
            tx.execute(
                "INSERT INTO sessions(owner, sid, root, parent, project, agent, state, rev, archived, title, pending, settings, creator, created, updated) \
                 VALUES ($1, $2, $3, $4, $5, $6, 'creating', $7, $8, $9, $10, NULL, NULL, $11, $12)",
                &[
                    &scope.owner,
                    &scope.session_id,
                    &scope.root_session,
                    &scope.parent_session,
                    &scope.project_id,
                    &agent,
                    &next_i,
                    &archived,
                    &title,
                    &pending_op,
                    &created_i,
                    &updated_i,
                ],
            )
            .await
            .map_err(map_pg_err)?;
            let cref =
                put_directory_payload_pg(&tx, &domain, &settings, self.frame_cap(), &mut writes)
                    .await?;
            let d_slice: &[u8] = cref.digest.as_bytes();
            tx.execute(
                "UPDATE sessions SET state = $1, settings = $2 WHERE owner = $3 AND sid = $4",
                &[&state_s, &d_slice, &scope.owner, &scope.session_id],
            )
            .await
            .map_err(map_pg_err)?;
        } else {
            let Some(r) = current else {
                return Err(StoreError::NotFound("session not found".into()));
            };
            let row_owner: String = r.get(0);
            let cur_rev: i64 = r.get(1);
            let cur_state: String = r.get(2);
            if row_owner != scope.owner || cur_rev as u64 != expected_rev || cur_state == "retired"
            {
                return Err(StoreError::Conflict(
                    "session revision or ownership conflict".into(),
                ));
            }
            let cref =
                put_directory_payload_pg(&tx, &domain, &settings, self.frame_cap(), &mut writes)
                    .await?;
            let d_slice: &[u8] = cref.digest.as_bytes();
            tx.execute(
                "UPDATE sessions SET project = $1, agent = $2, state = $3, rev = $4, archived = $5, title = $6, pending = $7, settings = $8, updated = $9 \
                 WHERE owner = $10 AND sid = $11",
                &[
                    &scope.project_id,
                    &agent,
                    &state_s,
                    &next_i,
                    &archived,
                    &title,
                    &pending_op,
                    &d_slice,
                    &updated_i,
                    &scope.owner,
                    &scope.session_id,
                ],
            )
            .await
            .map_err(map_pg_err)?;
        }
        super::commit_write_pg(tx).await?;
        Ok(())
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
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let mut writes = WriteCounts::zero();
        ensure_owner_pg(&tx, &binding.owner, &mut writes).await?;
        let sid = operation::session_id(&binding)?;
        if is_create {
            let _ = require_live_session_pg(&tx, &binding.owner, sid, true).await?;
        } else if phase == OperationPhase::Uncertain
            && let Some(r) = tx
                .query_opt(
                    "SELECT state FROM sessions WHERE owner = $1 AND sid = $2 FOR UPDATE",
                    &[&binding.owner, &sid],
                )
                .await
                .map_err(map_pg_err)?
            && r.get::<_, String>(0) == "retired"
        {
            return Err(StoreError::Conflict(
                "cannot mark operation uncertain on retired session".into(),
            ));
        }
        if !is_create {
            let current = super::directory::lock_op_row(&tx, &binding.op_id)
                .await?
                .ok_or_else(|| StoreError::NotFound("operation not found".into()))?;
            operation::check_replacement(&current, &binding, expected_rev, next_rev, created_ms)?;
        }
        let error_code = operation::encode_code(error_code, false);
        let result_digest = match &result {
            Some(b) => {
                let domain = ContentDomain::Session {
                    owner: binding.owner.clone(),
                    session_id: sid.to_owned(),
                };
                Some(
                    put_directory_payload_pg(&tx, &domain, b, self.frame_cap(), &mut writes)
                        .await?
                        .digest,
                )
            }
            None => None,
        };
        let phase_s = match phase {
            OperationPhase::Admitted => "admitted",
            OperationPhase::Running => "running",
            OperationPhase::Uncertain => "uncertain",
            OperationPhase::Succeeded => "succeeded",
            OperationPhase::Failed => "failed",
        };
        let next_i = next_rev as i64;
        let created_i = created_ms as i64;
        let updated_i = updated_ms as i64;
        let input_slice: &[u8] = binding.input_hash.as_bytes();
        let res_slice: Option<&[u8]> = result_digest.as_ref().map(|d| d.as_bytes().as_slice());
        if is_create {
            let exists = tx
                .query_opt("SELECT 1 FROM operations WHERE op = $1", &[&binding.op_id])
                .await
                .map_err(map_pg_err)?;
            if exists.is_some() {
                return Err(StoreError::Conflict("operation already exists".into()));
            }
            tx.execute(
                "INSERT INTO operations(owner, sid, op, subject, method, input, phase, rev, result, error_code, created, updated, settled_commit, target_kind, owner_receipt) \
                 VALUES ($1, $2, $3, NULL, $4, $5, $6, $7, $8, $9, $10, $11, NULL, 'session', NULL)",
                &[
                    &binding.owner,
                    &sid,
                    &binding.op_id,
                    &binding.method,
                    &input_slice,
                    &phase_s,
                    &next_i,
                    &res_slice,
                    &error_code,
                    &created_i,
                    &updated_i,
                ],
            )
            .await
            .map_err(map_pg_err)?;
        } else {
            tx.execute(
                "UPDATE operations SET phase = $1, rev = $2, result = $3, error_code = $4, updated = $5 WHERE owner = $6 AND op = $7",
                &[
                    &phase_s,
                    &next_i,
                    &res_slice,
                    &error_code,
                    &updated_i,
                    &binding.owner,
                    &binding.op_id,
                ],
            )
            .await
            .map_err(map_pg_err)?;
        }
        super::commit_write_pg(tx).await?;
        Ok(())
    }

    async fn verify_purge_eligible(
        &self,
        owner: &OwnerScope,
        root: &str,
    ) -> StoreResult<Vec<StreamKey>> {
        let client = self.acquire().await?;
        let sessions = client
            .query(
                "SELECT sid,state FROM sessions WHERE owner=$1 AND root=$2 ORDER BY sid",
                &[&owner.owner, &root],
            )
            .await
            .map_err(map_pg_err)?;
        let root_state = sessions
            .iter()
            .find(|r| r.get::<_, String>(0) == root)
            .map(|r| parse_session_state(&r.get::<_, String>(1)))
            .transpose()?;
        match root_state {
            Some(st) => validate_purge_root(root, &owner.owner, &owner.owner, root, st)?,
            None => {
                return Err(StoreError::Conflict(
                    "cleanup requires an owned retired root".into(),
                ));
            }
        }
        for session in sessions {
            let sid: String = session.get(0);
            if client
                .query_opt("SELECT op FROM operations WHERE owner=$1 AND sid=$2 AND phase='uncertain' LIMIT 1", &[&owner.owner, &sid])
                .await
                .map_err(map_pg_err)?
                .is_some()
            {
                return Err(StoreError::Pending("reconcile uncertain operation before purge".into()));
            }
        }
        pending_root_usage(&*client, &owner.owner, root).await
    }

    async fn purge_retired_root(&self, owner: &OwnerScope, root: &str) -> StoreResult<()> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let sessions = tx
            .query(
                "SELECT sid,state FROM sessions WHERE owner=$1 AND root=$2 ORDER BY sid FOR UPDATE",
                &[&owner.owner, &root],
            )
            .await
            .map_err(map_pg_err)?;
        let root_state = sessions
            .iter()
            .find(|r| r.get::<_, String>(0) == root)
            .map(|r| parse_session_state(&r.get::<_, String>(1)))
            .transpose()?;
        match root_state {
            Some(st) => validate_purge_root(root, &owner.owner, &owner.owner, root, st)?,
            None => {
                return Err(StoreError::Conflict(
                    "cleanup requires an owned retired root".into(),
                ));
            }
        }
        // Session locks above serialize this check with all stream appenders.
        if !pending_root_usage(&tx, &owner.owner, root)
            .await?
            .is_empty()
        {
            return Err(StoreError::Pending(
                "project outstanding usage before purge".into(),
            ));
        }
        for session in sessions {
            let sid: String = session.get(0);
            if tx.query_opt("SELECT op FROM operations WHERE owner=$1 AND sid=$2 AND phase='uncertain' LIMIT 1 FOR UPDATE", &[&owner.owner, &sid]).await.map_err(map_pg_err)?.is_some() {
                return Err(StoreError::Pending("reconcile uncertain operation before purge".into()));
            }
            for sql in PURGE_SESSION {
                tx.execute(*sql, &[&owner.owner, &sid])
                    .await
                    .map_err(map_pg_err)?;
            }
        }
        super::commit_write_pg(tx).await
    }

    async fn retire_directory_session(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        expected_rev: u64,
        now_ms: u64,
    ) -> StoreResult<usize> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let row = tx
            .query_opt(
                "SELECT owner, rev, state FROM sessions WHERE sid = $1 FOR UPDATE",
                &[&session_id],
            )
            .await
            .map_err(map_pg_err)?
            .ok_or_else(|| StoreError::NotFound("session not found".into()))?;
        let row_owner: String = row.get(0);
        let cur_rev: i64 = row.get(1);
        let cur_state: String = row.get(2);
        validate_session_retire(
            &owner.owner,
            &row_owner,
            cur_rev as u64,
            expected_rev,
            parse_session_state(&cur_state)?,
        )?;
        let op_count = tx
            .execute(RETIRE_DELETE_UNREFERENCED_OPS, &[&owner.owner, &session_id])
            .await
            .map_err(map_pg_err)?;
        let now_i = now_ms as i64;
        tx.execute(RETIRE_MARK_SESSION, &[&now_i, &owner.owner, &session_id])
            .await
            .map_err(map_pg_err)?;
        super::commit_write_pg(tx).await?;
        Ok(op_count as usize)
    }

    async fn get_dialogue_reply(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: &str,
        reply_id: &str,
    ) -> StoreResult<Option<DialogueReplyEntry>> {
        let client = self.acquire().await?;
        let row = client
            .query_opt(
                "SELECT agent, rev, state, body FROM dialogue_replies WHERE owner = $1 AND sid = $2 AND reply = $3",
                &[&owner.owner, &session_id, &reply_id],
            )
            .await
            .map_err(map_pg_err)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let row_agent: String = row.get(0);
        if row_agent != agent {
            return Err(StoreError::DeniedScope(
                "dialogue reply agent mismatch".into(),
            ));
        }
        let rev: i64 = row.get(1);
        let state: String = row.get(2);
        let body: Vec<u8> = row.get(3);
        Ok(Some(DialogueReplyEntry {
            owner: owner.owner.clone(),
            session_id: session_id.to_owned(),
            agent: row_agent,
            reply_id: reply_id.to_owned(),
            rev: rev as u64,
            state,
            body: decode_digest32(body)?,
        }))
    }

    async fn ensure_child_session(&self, scope: SessionScope, now_ms: u64) -> StoreResult<()> {
        let parent = scope
            .parent_session
            .as_deref()
            .ok_or_else(|| StoreError::InvalidInput("child session requires parent".into()))?
            .to_owned();
        if scope.root_session == scope.session_id || parent == scope.session_id {
            return Err(StoreError::InvalidInput(
                "invalid child session scope".into(),
            ));
        }
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let mut writes = WriteCounts::zero();
        ensure_owner_pg(&tx, &scope.owner, &mut writes).await?;
        let _ = require_live_session_pg(&tx, &scope.owner, &parent, true).await?;
        let parent_row = tx
            .query_one(
                "SELECT root, project FROM sessions WHERE owner = $1 AND sid = $2",
                &[&scope.owner, &parent],
            )
            .await
            .map_err(map_pg_err)?;
        let parent_root: String = parent_row.get(0);
        let parent_project: Option<String> = parent_row.get(1);
        if parent_root != scope.root_session || parent_project != scope.project_id {
            return Err(StoreError::DeniedScope(
                "child scope does not match parent root and project".into(),
            ));
        }
        if scope.root_session != parent {
            let _ = require_live_session_pg(&tx, &scope.owner, &scope.root_session, true).await?;
        }
        if let Some(row) = tx
            .query_opt(
                "SELECT owner, root, parent, project FROM sessions WHERE sid = $1",
                &[&scope.session_id],
            )
            .await
            .map_err(map_pg_err)?
        {
            let row_owner: String = row.get(0);
            let row_root: String = row.get(1);
            let row_parent: Option<String> = row.get(2);
            let row_project: Option<String> = row.get(3);
            if row_owner != scope.owner
                || row_root != scope.root_session
                || row_parent.as_deref() != Some(parent.as_str())
                || row_project != scope.project_id
            {
                return Err(StoreError::DeniedScope(
                    "child session scope mismatch".into(),
                ));
            }
            return Ok(());
        }
        let now_i = now_ms as i64;
        tx.execute(
            "INSERT INTO sessions(owner, sid, root, parent, project, agent, state, rev, archived, title, pending, settings, creator, created, updated) \
             VALUES ($1, $2, $3, $4, $5, NULL, 'creating', 0, false, '', NULL, NULL, NULL, $6, $6)",
            &[
                &scope.owner,
                &scope.session_id,
                &scope.root_session,
                &parent,
                &scope.project_id,
                &now_i,
            ],
        )
        .await
        .map_err(map_pg_err)?;
        super::commit_write_pg(tx).await?;
        Ok(())
    }

    async fn list_retiring_sessions(&self) -> StoreResult<Vec<(String, String)>> {
        let client = self.acquire().await?;
        let rows = client
            .query(
                "SELECT owner, sid FROM sessions \
                 WHERE sid = root AND (state = 'retiring' OR (state = 'retired' AND settings IS NOT NULL)) \
                 ORDER BY owner ASC, sid ASC",
                &[],
            )
            .await
            .map_err(map_pg_err)?;
        Ok(rows.into_iter().map(|r| (r.get(0), r.get(1))).collect())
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
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let mut writes = WriteCounts::zero();
        ensure_owner_pg(&tx, &entry.owner, &mut writes).await?;
        let created = apply_library_create_pg(
            &tx,
            entry,
            bytes,
            max_user_entries,
            max_user_bytes,
            session_mount,
            project_mount,
            self.frame_cap(),
            &mut writes,
        )
        .await?;
        super::commit_write_pg(tx).await?;
        Ok(created)
    }

    async fn advance_dashboard_through(
        &self,
        key: &StreamKey,
        expected: Option<u64>,
        next_seq: u64,
    ) -> StoreResult<u64> {
        key.validate()?;
        if key.kind != StreamKind::Usage {
            return Err(StoreError::InvalidInput(
                "dashboard_through applies only to usage streams".into(),
            ));
        }
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let row = tx
            .query_opt(
                "SELECT seq, dashboard_through FROM streams WHERE owner = $1 AND sid = $2 AND kind = 'usage' AND ledger = $3 FOR UPDATE",
                &[&key.owner, &key.session_id, &key.ledger],
            )
            .await
            .map_err(map_pg_err)?
            .ok_or_else(|| StoreError::NotFound("usage stream absent".into()))?;
        let seq = row.get::<_, i64>(0) as u64;
        let cur = row.get::<_, Option<i64>>(1).map(|v| v as u64);
        check_dashboard_watermark(cur, expected, next_seq, seq)?;
        if cur == Some(next_seq) {
            return Ok(next_seq);
        }
        let ns_i = next_seq as i64;
        tx.execute(
            UPDATE_DASHBOARD_WATERMARK,
            &[&ns_i, &key.owner, &key.session_id, &key.ledger],
        )
        .await
        .map_err(map_pg_err)?;
        super::commit_write_pg(tx).await?;
        Ok(next_seq)
    }

    async fn cas_library_object(
        &self,
        entry: LibraryObjectEntry,
        bytes: Option<&[u8]>,
        quota_limit_bytes: u64,
        expected_revision: &str,
    ) -> StoreResult<CommitOutcome<LibraryObjectEntry>> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let mut writes = WriteCounts::zero();
        ensure_owner_pg(&tx, &entry.owner, &mut writes).await?;
        let updated = apply_library_cas_pg(
            &tx,
            entry,
            bytes,
            quota_limit_bytes,
            expected_revision,
            self.frame_cap(),
            &mut writes,
        )
        .await?;
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: updated,
            replayed: false,
            writes,
        })
    }

    async fn execute_owner_mutation_with_op(
        &self,
        binding: RequestBinding,
        mutation: OwnerMutation,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<OwnerReceipt>> {
        binding.validate()?;
        if binding.target_kind == TargetKind::Session {
            return Err(StoreError::InvalidInput(
                "owner mutation cannot use target_kind=session".into(),
            ));
        }
        let canonical = mutation.canonical_binding(&binding.op_id, &binding.owner)?;
        if binding != canonical {
            return Err(StoreError::InvalidInput(
                "owner operation binding does not match mutation".into(),
            ));
        }
        let target_kind_s = target_kind_str(binding.target_kind);
        self.ensure_writable()?;
        // Admission failure cannot be a quota race inside the transaction.
        // Keep a single permit through rollback and any winner lookup.
        let mut client = self.acquire().await?;
        let tx_res: StoreResult<CommitOutcome<OwnerReceipt>> = async {
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        if let Some(r) = tx
            .query_opt(
                "SELECT owner, target_kind, subject, method, input, owner_receipt FROM operations WHERE op = $1 FOR UPDATE",
                &[&binding.op_id],
            )
            .await
            .map_err(map_pg_err)?
        {
            let ex_owner: String = r.get(0);
            let ex_kind: String = r.get(1);
            let ex_subj: Option<String> = r.get(2);
            let ex_method: String = r.get(3);
            let ex_inp: Vec<u8> = r.get(4);
            let ex_rcpt: Option<Vec<u8>> = r.get(5);
            let existing_binding = RequestBinding {
                op_id: binding.op_id.clone(),
                owner: ex_owner,
                target_kind: parse_target_kind(&ex_kind)?,
                session_id: None,
                subject: ex_subj,
                method: ex_method,
                input_hash: decode_digest32(ex_inp)?,
            };
            let receipt = decode_replayed_owner_receipt(
                &existing_binding,
                &binding,
                ex_rcpt.as_deref(),
            )?;
            return Ok(CommitOutcome {
                value: receipt,
                replayed: true,
                writes: WriteCounts::zero(),
            });
        }
        let mut writes = WriteCounts::zero();
        ensure_owner_pg(&tx, &binding.owner, &mut writes).await?;
        // Serialize incremental mounts and full project replacements with
        // object creation, CAS and deletion, even for an initially empty set.
        if matches!(&mutation, OwnerMutation::LibraryMount { .. } | OwnerMutation::ProjectReferencesSet { .. })
            && !super::owner::lock_library_owner(&tx, &binding.owner).await?
        {
            return Err(StoreError::Corrupt("library owner missing after ensure".into()));
        }
        // The operation receipt is authoritative before either derived CAS runs.
        if let OwnerMutation::TeamworkPut { speakers: Some(update), .. }
            | OwnerMutation::TeamworkDelete { speakers: Some(update), .. } = &mutation
        {
            let kind = "external_speakers";
            let target = "resources";
            let revision = update.expected_rev;
            let rev = revision as i64;
            if let Some(bytes) = &update.bytes {
                let changed = if rev == 0 {
                    tx.execute("INSERT INTO configuration(owner,kind,target,rev,deleted,value) VALUES ($1,$2,$3,1,FALSE,$4) ON CONFLICT(owner,kind,target) DO NOTHING", &[&binding.owner, &kind, &target, bytes]).await.map_err(map_pg_err)?
                } else {
                    tx.execute("UPDATE configuration SET rev=rev+1,deleted=FALSE,value=$4 WHERE owner=$1 AND kind=$2 AND target=$3 AND rev=$5", &[&binding.owner, &kind, &target, bytes, &rev]).await.map_err(map_pg_err)?
                };
                if changed != 1 {
                    return Err(StoreError::Conflict("stale configuration rev".into()));
                }
                writes.rows_inserted += u64::from(revision == 0);
                writes.rows_updated += u64::from(revision > 0);
            } else {
                let current = tx.query_opt(
                    "SELECT rev FROM configuration WHERE owner=$1 AND kind=$2 AND target=$3 FOR UPDATE",
                    &[&binding.owner, &kind, &target],
                ).await.map_err(map_pg_err)?.map_or(0, |row| row.get::<_, i64>(0));
                if current != rev {
                    return Err(StoreError::Conflict("stale configuration rev".into()));
                }
            }
        }
        let receipt = match mutation {
            OwnerMutation::ConfigurationCas {
                kind,
                target,
                expected_rev,
                deleted,
                value_bytes,
            } => {
                let cur = tx
                    .query_opt(
                        "SELECT rev FROM configuration WHERE owner=$1 AND kind=$2 AND target=$3 FOR UPDATE",
                        &[&binding.owner, &kind, &target],
                    )
                    .await
                    .map_err(map_pg_err)?;
                let cur_rev = cur.as_ref().map_or(0, |r| r.get::<_, i64>(0));
                if cur_rev as u64 != expected_rev {
                    return Err(StoreError::Conflict("stale configuration rev".into()));
                }
                let next_rev = cur_rev + 1;
                let val_opt: Option<&[u8]> = value_bytes.as_deref();
                if cur.is_some() {
                    tx.execute(
                        "UPDATE configuration SET rev=$1, deleted=$2, value=$3 WHERE owner=$4 AND kind=$5 AND target=$6",
                        &[&next_rev, &deleted, &val_opt, &binding.owner, &kind, &target],
                    ).await.map_err(map_pg_err)?;
                    writes.rows_updated += 1;
                } else {
                    tx.execute(
                        "INSERT INTO configuration(owner, kind, target, rev, deleted, value) VALUES ($1,$2,$3,$4,$5,$6)",
                        &[&binding.owner, &kind, &target, &next_rev, &deleted, &val_opt],
                    ).await.map_err(map_pg_err)?;
                    writes.rows_inserted += 1;
                }
                OwnerReceipt {
                    object_id: format!("{kind}:{target}"),
                    committed_rev: next_rev as u64,
                    outcome: if deleted { "deleted" } else { "updated" }.into(),
                    payload: OwnerOutcomePayload::None,
                }
            }
            OwnerMutation::TeamworkPut { entry, expected_rev, .. } => {
                let cur = tx
                    .query_opt(
                        "SELECT rev FROM teamworks WHERE owner=$1 AND team=$2 FOR UPDATE",
                        &[&entry.owner, &entry.team_id],
                    )
                    .await
                    .map_err(map_pg_err)?;
                let cur_rev = cur.as_ref().map_or(0, |r| r.get::<_, i64>(0));
                if cur_rev as u64 != expected_rev {
                    return Err(StoreError::Conflict("stale teamwork rev".into()));
                }
                let next_rev = cur_rev + 1;
                let m_slice: &[u8] = &entry.members_bytes;
                let cr_i = entry.created_ms as i64;
                let up_i = entry.updated_ms as i64;
                if cur.is_some() {
                    tx.execute(
                        "UPDATE teamworks SET team_session=$1, project=$2, rev=$3, name=$4, description=$5, members=$6, updated=$7 WHERE owner=$8 AND team=$9",
                        &[&entry.team_session_id, &entry.project_id, &next_rev, &entry.name, &entry.description, &m_slice, &up_i, &entry.owner, &entry.team_id],
                    ).await.map_err(map_pg_err)?;
                    writes.rows_updated += 1;
                } else {
                    tx.execute(
                        "INSERT INTO teamworks(owner, team, team_session, project, rev, name, description, members, created, updated) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
                        &[&entry.owner, &entry.team_id, &entry.team_session_id, &entry.project_id, &next_rev, &entry.name, &entry.description, &m_slice, &cr_i, &up_i],
                    ).await.map_err(map_pg_err)?;
                    writes.rows_inserted += 1;
                }
                OwnerReceipt {
                    object_id: entry.team_id.clone(),
                    committed_rev: next_rev as u64,
                    outcome: if cur_rev == 0 { "created" } else { "updated" }.into(),
                    payload: if cur_rev == 0 {
                        OwnerOutcomePayload::GeneratedId { id: entry.team_id }
                    } else {
                        OwnerOutcomePayload::None
                    },
                }
            }
            OwnerMutation::LibraryCreate {
                entry,
                bytes,
                max_user_entries,
                max_user_bytes,
                session_mount,
                project_mount,
            } => {
                let created = apply_library_create_pg(
                    &tx,
                    entry,
                    bytes.as_deref(),
                    max_user_entries,
                    max_user_bytes,
                    session_mount.as_deref(),
                    project_mount.as_deref(),
                    self.frame_cap(),
                    &mut writes,
                )
                .await?;
                OwnerReceipt {
                    object_id: created.object_id.clone(),
                    committed_rev: 1,
                    outcome: "created".into(),
                    payload: OwnerOutcomePayload::GeneratedId { id: created.object_id },
                }
            }
            OwnerMutation::LibraryCas {
                entry,
                bytes,
                quota_limit_bytes,
                expected_revision,
                request_hash: _,
            } => {
                let updated = apply_library_cas_pg(
                    &tx,
                    entry,
                    bytes.as_deref(),
                    quota_limit_bytes,
                    &expected_revision,
                    self.frame_cap(),
                    &mut writes,
                )
                .await?;
                let rev_n = library_revision_number(&updated.revision);
                OwnerReceipt {
                    object_id: updated.object_id,
                    committed_rev: rev_n,
                    outcome: "updated".into(),
                    payload: OwnerOutcomePayload::None,
                }
            }
            OwnerMutation::LibraryDelete { object_id } => {
                let _used: i64 = tx
                    .query_one("SELECT library_bytes FROM owners WHERE owner=$1 FOR UPDATE", &[&binding.owner])
                    .await
                    .map_err(map_pg_err)?
                    .get(0);
                let cur = tx
                    .query_opt(
                        "SELECT logical_bytes FROM library_objects WHERE owner=$1 AND object_id=$2",
                        &[&binding.owner, &object_id],
                    )
                    .await
                    .map_err(map_pg_err)?;
                let Some(row) = cur else {
                    return Err(StoreError::NotFound("library reference not found".into()));
                };
                let old_bytes: i64 = row.get(0);
                tx.execute(
                    "DELETE FROM library_mounts WHERE owner=$1 AND object_id=$2",
                    &[&binding.owner, &object_id],
                ).await.map_err(map_pg_err)?;
                tx.execute(
                    "DELETE FROM library_objects WHERE owner=$1 AND object_id=$2",
                    &[&binding.owner, &object_id],
                ).await.map_err(map_pg_err)?;
                tx.execute(
                    "UPDATE owners SET library_bytes = GREATEST(0, library_bytes - $1), rev = rev + 1 WHERE owner=$2",
                    &[&old_bytes, &binding.owner],
                ).await.map_err(map_pg_err)?;
                writes.rows_deleted += 1;
                writes.rows_updated += 1;
                OwnerReceipt {
                    object_id,
                    committed_rev: 0,
                    outcome: "deleted".into(),
                    payload: OwnerOutcomePayload::None,
                }
            }
            OwnerMutation::LibraryMount {
                object_id,
                target_kind,
                target_id,
                mount,
            } => {
                let exists: bool = tx
                    .query_one(
                        "SELECT EXISTS(SELECT 1 FROM library_objects WHERE owner=$1 AND object_id=$2)",
                        &[&binding.owner, &object_id],
                    )
                    .await
                    .map_err(map_pg_err)?
                    .get(0);
                if !exists {
                    return Err(StoreError::NotFound("library reference not found".into()));
                }
                if mount && target_kind == "session" {
                    require_live_session_pg(&tx, &binding.owner, &target_id, true).await?;
                }
                if mount {
                    let n = tx.execute(
                        "INSERT INTO library_mounts(owner, object_id, target_kind, target_id) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
                        &[&binding.owner, &object_id, &target_kind, &target_id],
                    ).await.map_err(map_pg_err)?;
                    writes.rows_inserted += n;
                } else {
                    let n = tx.execute(
                        "DELETE FROM library_mounts WHERE owner=$1 AND object_id=$2 AND target_kind=$3 AND target_id=$4",
                        &[&binding.owner, &object_id, &target_kind, &target_id],
                    ).await.map_err(map_pg_err)?;
                    writes.rows_deleted += n;
                }
                OwnerReceipt {
                    object_id,
                    committed_rev: 0,
                    outcome: if mount { "mounted" } else { "unmounted" }.into(),
                    payload: OwnerOutcomePayload::None,
                }
            }
            OwnerMutation::TeamworkDelete {
                team_id,
                expected_rev, speakers, ..
            } => {
                let row = tx
                    .query_opt(
                        "SELECT team_session, members, rev FROM teamworks WHERE owner=$1 AND team=$2 FOR UPDATE",
                        &[&binding.owner, &team_id],
                    )
                    .await
                    .map_err(map_pg_err)?
                    .ok_or_else(|| StoreError::NotFound("teamwork not found".into()))?;
                let team_session: String = row.get(0);
                let members_bytes: Vec<u8> = row.get(1);
                let payload = prepare_teamwork_cleanup(
                    team_session, row.get::<_, i64>(2) as u64, expected_rev, &members_bytes, speakers.as_ref(),
                )?;
                let n = tx.execute(
                    "DELETE FROM teamworks WHERE owner=$1 AND team=$2",
                    &[&binding.owner, &team_id],
                ).await.map_err(map_pg_err)?;
                writes.rows_deleted += n;
                OwnerReceipt {
                    object_id: team_id,
                    committed_rev: 0,
                    outcome: "deleted".into(),
                    payload,
                }
            }
            OwnerMutation::ProjectReferencesSet {
                project_id,
                ref_ids,
            } => {
                let desired: std::collections::BTreeSet<String> = ref_ids.into_iter().collect();
                for rid in &desired {
                    let exists: bool = tx
                        .query_one(
                            "SELECT EXISTS(SELECT 1 FROM library_objects WHERE owner=$1 AND object_id=$2)",
                            &[&binding.owner, rid],
                        )
                        .await
                        .map_err(map_pg_err)?
                        .get(0);
                    if !exists {
                        return Err(StoreError::NotFound(format!("library reference {rid} not found")));
                    }
                }
                let existing_rows = tx
                    .query(
                        "SELECT object_id FROM library_mounts WHERE owner=$1 AND target_kind='project' AND target_id=$2",
                        &[&binding.owner, &project_id],
                    )
                    .await
                    .map_err(map_pg_err)?;
                for row in existing_rows {
                    let rid: String = row.get(0);
                    if !desired.contains(&rid) {
                        let n = tx.execute(
                            "DELETE FROM library_mounts WHERE owner=$1 AND object_id=$2 AND target_kind='project' AND target_id=$3",
                            &[&binding.owner, &rid, &project_id],
                        ).await.map_err(map_pg_err)?;
                        writes.rows_deleted += n;
                    }
                }
                for rid in desired {
                    let n = tx.execute(
                        "INSERT INTO library_mounts(owner, object_id, target_kind, target_id) VALUES ($1, $2, 'project', $3) ON CONFLICT DO NOTHING",
                        &[&binding.owner, &rid, &project_id],
                    ).await.map_err(map_pg_err)?;
                    writes.rows_inserted += n;
                }
                OwnerReceipt {
                    object_id: project_id,
                    committed_rev: 0,
                    outcome: "updated".into(),
                    payload: OwnerOutcomePayload::None,
                }
            }
        };
        let receipt_bytes = serde_json::to_vec(&receipt)
            .map_err(|e| StoreError::InvalidInput(format!("encode owner_receipt: {e}")))?;
        let now_i = now_ms as i64;
        let inp_b: &[u8] = binding.input_hash.as_bytes();
        let rcpt_b: &[u8] = &receipt_bytes;
        tx.execute(
            "INSERT INTO operations(owner, sid, op, subject, method, input, phase, rev, result, error_code, created, updated, settled_commit, target_kind, owner_receipt) VALUES ($1, NULL, $2, $3, $4, $5, 'succeeded', 1, NULL, NULL, $6, $6, NULL, $7, $8)",
            &[&binding.owner, &binding.op_id, &binding.subject, &binding.method, &inp_b, &now_i, &target_kind_s, &rcpt_b],
        )
        .await
        .map_err(map_pg_err)?;
        writes.rows_inserted += 1;
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: receipt,
            replayed: false,
            writes,
        })
        }.await;
        match tx_res {
            Ok(out) => Ok(out),
            Err(
                orig_err @ (StoreError::Conflict(_)
                | StoreError::ExhaustedBudget(_)
                | StoreError::NotFound(_)),
            ) => {
                // Concurrent first submission race (including last-slot/last-byte quota exhaustion):
                // after rollback, check whether a winner committed this exact `op_id` and converge.
                if let Some(r) = client
                    .query_opt(
                        "SELECT owner, target_kind, subject, method, input, owner_receipt FROM operations WHERE op = $1",
                        &[&binding.op_id],
                    )
                    .await
                    .map_err(map_pg_err)?
                {
                    let ex_owner: String = r.get(0);
                    let ex_kind: String = r.get(1);
                    let ex_subj: Option<String> = r.get(2);
                    let ex_method: String = r.get(3);
                    let ex_inp: Vec<u8> = r.get(4);
                    let ex_rcpt: Option<Vec<u8>> = r.get(5);
                    let existing_binding = RequestBinding {
                        op_id: binding.op_id.clone(),
                        owner: ex_owner,
                        target_kind: parse_target_kind(&ex_kind)?,
                        session_id: None,
                        subject: ex_subj,
                        method: ex_method,
                        input_hash: decode_digest32(ex_inp)?,
                    };
                    let receipt = decode_replayed_owner_receipt(
                        &existing_binding,
                        &binding,
                        ex_rcpt.as_deref(),
                    )?;
                    return Ok(CommitOutcome {
                        value: receipt,
                        replayed: true,
                        writes: WriteCounts::zero(),
                    });
                }
                Err(orig_err)
            }
            Err(e) => Err(e),
        }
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
        key.validate()?;
        if key.kind != StreamKind::Usage || is_aggregate_usage_ledger(&key.ledger) {
            return Err(StoreError::InvalidInput(
                "dashboard projection requires a non-aggregate usage stream".into(),
            ));
        }
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let row = tx
            .query_opt(
                "SELECT seq, dashboard_through FROM streams WHERE owner = $1 AND sid = $2 AND kind = 'usage' AND ledger = $3 FOR UPDATE",
                &[&key.owner, &key.session_id, &key.ledger],
            )
            .await
            .map_err(map_pg_err)?
            .ok_or_else(|| StoreError::NotFound("usage stream absent".into()))?;
        let seq = row.get::<_, i64>(0) as u64;
        let cur = row.get::<_, Option<i64>>(1).map(|v| v as u64);
        check_dashboard_watermark(cur, expected_through, next_through, seq)?;
        let start_seq = expected_through.unwrap_or(0);
        let mut window_events = Vec::new();
        if next_through > start_seq {
            let start_i = start_seq as i64;
            let next_i = next_through as i64;
            let ev_rows = tx
                .query(
                    "SELECT seq, origin, metrics FROM stream_events WHERE owner = $1 AND sid = $2 AND kind = 'usage' AND ledger = $3 AND seq > $4 AND seq <= $5 ORDER BY seq ASC",
                    &[&key.owner, &key.session_id, &key.ledger, &start_i, &next_i],
                )
                .await
                .map_err(map_pg_err)?;
            for r in ev_rows {
                window_events.push(UsageWindowEvent {
                    seq: r.get::<_, i64>(0) as u64,
                    origin: r.get(1),
                    metrics_bytes: r.get(2),
                });
            }
        } else {
            let wanted: Vec<String> = rows
                .iter()
                .map(|r| r.origin.clone())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            if !wanted.is_empty() {
                let next_i = next_through as i64;
                let ev_rows = tx
                    .query(
                        "SELECT seq, origin, metrics FROM stream_events WHERE owner = $1 AND sid = $2 AND kind = 'usage' AND ledger = $3 AND seq <= $4 AND origin = ANY($5)",
                        &[&key.owner, &key.session_id, &key.ledger, &next_i, &wanted],
                    )
                    .await
                    .map_err(map_pg_err)?;
                for r in ev_rows {
                    window_events.push(UsageWindowEvent {
                        seq: r.get::<_, i64>(0) as u64,
                        origin: r.get(1),
                        metrics_bytes: r.get(2),
                    });
                }
            }
        }
        let plan =
            plan_dashboard_projection(key, expected_through, next_through, &window_events, rows)?;
        let hashed_owner = plan.hashed_owner;
        let replay_only = plan.replay_only;
        let cleanup_both = plan.cleanup_both;
        let dash_owner = plan.dash_owner;
        let mut inserted = 0u64;
        for row in plan.rows {
            let existing = tx
                .query_opt(
                    "SELECT input FROM dashboard_events WHERE owner = $1 AND source = $2 AND origin = $3 FOR UPDATE",
                    &[&dash_owner, &row.source, &row.origin],
                )
                .await
                .map_err(map_pg_err)?
                .map(|r| r.get::<_, Vec<u8>>(0));
            if !decide_dashboard_row_insert(existing.as_deref(), &row, replay_only, cutoff_ms)? {
                continue;
            }
            if inserted == 0 {
                ensure_owner_pg(&tx, &dash_owner, &mut WriteCounts::zero()).await?;
            }
            let input_b: &[u8] = row.input_hash.as_bytes();
            let occ = row.occurred_ms as i64;
            let exp = row.expires_ms as i64;
            let n = tx
                .execute(
                    DASHBOARD_INSERT_EVENT,
                    &[
                        &dash_owner,
                        &row.source,
                        &row.origin,
                        &input_b,
                        &occ,
                        &row.session_ref,
                        &row.source_id,
                        &row.metrics_bytes,
                        &exp,
                    ],
                )
                .await
                .map_err(map_pg_err)?;
            inserted += n;
        }
        let cutoff_i = cutoff_ms as i64;
        let cap_i = dashboard_offset(capacity);
        if cleanup_both {
            tx.execute(
                DASHBOARD_PRUNE_BOTH_OWNERS,
                &[&key.owner, &hashed_owner, &cutoff_i],
            )
            .await
            .map_err(map_pg_err)?;
            tx.execute(
                DASHBOARD_TRIM_BOTH_OWNERS,
                &[&key.owner, &hashed_owner, &cap_i],
            )
            .await
            .map_err(map_pg_err)?;
        } else {
            tx.execute(DASHBOARD_PRUNE_SINGLE_OWNER, &[&dash_owner, &cutoff_i])
                .await
                .map_err(map_pg_err)?;
            tx.execute(DASHBOARD_TRIM_SINGLE_OWNER, &[&dash_owner, &cap_i])
                .await
                .map_err(map_pg_err)?;
        }
        if cur != Some(next_through) {
            let ns_i = next_through as i64;
            tx.execute(
                UPDATE_DASHBOARD_WATERMARK,
                &[&ns_i, &key.owner, &key.session_id, &key.ledger],
            )
            .await
            .map_err(map_pg_err)?;
        }
        super::commit_write_pg(tx).await?;
        Ok(inserted)
    }

    async fn list_lagging_usage_streams(&self, limit: usize) -> StoreResult<Vec<StreamKey>> {
        let client = self.acquire().await?;
        let lim_i = limit as i64;
        let rows = client
            .query(LIST_LAGGING_USAGE_STREAMS, &[&lim_i])
            .await
            .map_err(map_pg_err)?;
        let mut out = Vec::new();
        for r in rows {
            let ledger: String = r.get(2);
            if is_aggregate_usage_ledger(&ledger) {
                continue;
            }
            out.push(StreamKey {
                owner: r.get(0),
                session_id: r.get(1),
                kind: StreamKind::Usage,
                ledger,
            });
            if out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }
}
