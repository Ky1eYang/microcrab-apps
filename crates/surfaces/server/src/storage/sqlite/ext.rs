//! SQLite `ServerExtensionPort` covering the Server-only tables and domain queries.

use super::directory::put_directory_payload_tx;
use super::owner::bind_library_content_tx;
use super::{
    SqliteStorageInstance, ensure_owner_tx, map_sql_err, put_content_tx, read_content_conn,
    require_live_session_tx,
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
    RETIRE_MARK_SESSION, ROOT_PENDING_USAGE, SELECT_TEAMWORK_REV, UPDATE_DASHBOARD_WATERMARK,
};
use crate::storage::sql::rows::{
    library_mount_from_row, library_object_from_row, teamwork_entry_from_row,
};
use async_trait::async_trait;
use microcrab_storage::ir::*;
use rusqlite::{OptionalExtension, params};

fn apply_library_create_tx(
    tx: &rusqlite::Transaction<'_>,
    mut entry: LibraryObjectEntry,
    bytes: Option<&[u8]>,
    max_user_entries: u64,
    max_user_bytes: u64,
    session_mount: Option<&str>,
    project_mount: Option<&str>,
    cap: usize,
    writes: &mut WriteCounts,
) -> StoreResult<LibraryObjectEntry> {
    if let Some(sid) = session_mount {
        require_live_session_tx(tx, &entry.owner, sid, true)?;
    }
    let exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM library_objects WHERE owner = ?1 AND object_id = ?2)",
            params![&entry.owner, &entry.object_id],
            |r| r.get(0),
        )
        .map_err(map_sql_err)?;
    if exists {
        return Err(StoreError::Conflict(
            "library reference id already exists".into(),
        ));
    }
    let count: i64 = tx
        .query_row(LIBRARY_COUNT_BY_OWNER, params![&entry.owner], |r| r.get(0))
        .map_err(map_sql_err)?;
    let used: i64 = tx
        .query_row(
            "SELECT library_bytes FROM owners WHERE owner = ?1",
            params![&entry.owner],
            |r| r.get(0),
        )
        .map_err(map_sql_err)?;
    let new_bytes = bytes.map_or(entry.logical_bytes, |b| b.len() as u64);
    let projected = check_library_create_quota(
        count as u64,
        max_user_entries,
        used as u64,
        new_bytes,
        max_user_bytes,
    )?;
    bind_library_content_tx(tx, &mut entry, bytes, cap, writes)?;
    tx.execute(
        OWNER_UPDATE_LIBRARY_BYTES,
        params![projected as i64, &entry.owner],
    )
    .map_err(map_sql_err)?;
    tx.execute(
        LIBRARY_INSERT_OBJECT,
        params![
            &entry.owner,
            &entry.object_id,
            &entry.revision,
            entry.digest.map(|d| d.0.to_vec()),
            &entry.title,
            &entry.media_type,
            entry.logical_bytes as i64,
            &entry.metadata_bytes,
            entry.created_ms as i64,
            entry.updated_ms as i64,
        ],
    )
    .map_err(map_sql_err)?;
    if let Some(sid) = session_mount {
        tx.execute(
            "INSERT OR IGNORE INTO library_mounts(owner, target_kind, target_id, object_id) VALUES (?1, 'session', ?2, ?3)",
            params![&entry.owner, sid, &entry.object_id],
        )
        .map_err(map_sql_err)?;
    }
    if let Some(pid) = project_mount {
        tx.execute(
            "INSERT OR IGNORE INTO library_mounts(owner, target_kind, target_id, object_id) VALUES (?1, 'project', ?2, ?3)",
            params![&entry.owner, pid, &entry.object_id],
        )
        .map_err(map_sql_err)?;
    }
    writes.rows_inserted += 1;
    Ok(entry)
}

fn apply_library_cas_tx(
    tx: &rusqlite::Transaction<'_>,
    mut entry: LibraryObjectEntry,
    bytes: Option<&[u8]>,
    quota_limit_bytes: u64,
    expected_revision: &str,
    cap: usize,
    writes: &mut WriteCounts,
) -> StoreResult<LibraryObjectEntry> {
    let cur: Option<(i64, String)> = tx
        .query_row(
            "SELECT logical_bytes, revision FROM library_objects WHERE owner = ?1 AND object_id = ?2",
            params![&entry.owner, &entry.object_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(map_sql_err)?;
    let Some((old_bytes, cur_rev)) = cur else {
        return Err(StoreError::NotFound("library reference not found".into()));
    };
    if cur_rev != expected_revision {
        return Err(StoreError::Conflict(
            "library reference revision conflict".into(),
        ));
    }
    let used: i64 = tx
        .query_row(
            "SELECT library_bytes FROM owners WHERE owner = ?1",
            params![&entry.owner],
            |r| r.get(0),
        )
        .map_err(map_sql_err)?;
    let new_bytes = bytes.map_or(entry.logical_bytes, |b| b.len() as u64);
    let projected =
        project_library_cas_quota(used as u64, old_bytes as u64, new_bytes, quota_limit_bytes)?;
    bind_library_content_tx(tx, &mut entry, bytes, cap, writes)?;
    let updated = tx
        .execute(
            LIBRARY_UPDATE_OBJECT_CAS,
            params![
                &entry.revision,
                entry.digest.map(|d| d.0.to_vec()),
                &entry.title,
                &entry.media_type,
                entry.logical_bytes as i64,
                &entry.metadata_bytes,
                entry.updated_ms as i64,
                &entry.owner,
                &entry.object_id,
                expected_revision,
            ],
        )
        .map_err(map_sql_err)?;
    if updated != 1 {
        return Err(StoreError::Conflict(
            "library reference revision conflict".into(),
        ));
    }
    tx.execute(
        OWNER_UPDATE_LIBRARY_BYTES,
        params![projected as i64, &entry.owner],
    )
    .map_err(map_sql_err)?;
    writes.rows_updated += 2;
    Ok(entry)
}

fn pending_root_usage(
    conn: &rusqlite::Connection,
    owner: &str,
    root: &str,
) -> StoreResult<Vec<StreamKey>> {
    let mut stmt = conn
        .prepare_cached(ROOT_PENDING_USAGE)
        .map_err(map_sql_err)?;
    let mut rows = stmt.query(params![owner, root]).map_err(map_sql_err)?;
    let mut keys = Vec::new();
    while let Some(row) = rows.next().map_err(map_sql_err)? {
        let ledger: String = row.get(1).map_err(map_sql_err)?;
        if !is_aggregate_usage_ledger(&ledger) {
            keys.push(StreamKey {
                owner: owner.to_owned(),
                session_id: row.get(0).map_err(map_sql_err)?,
                kind: StreamKind::Usage,
                ledger,
            });
        }
    }
    Ok(keys)
}

#[async_trait]
impl ServerExtensionPort for SqliteStorageInstance {
    async fn get_or_init_dashboard_since(&self, default_ms: u64) -> StoreResult<u64> {
        if self.is_read_only() {
            return self
                .run_read(move |conn| {
                    let val: Option<i64> = conn
                        .query_row(
                            "SELECT dashboard_since FROM store_meta WHERE singleton = 1",
                            [],
                            |r| r.get(0),
                        )
                        .map_err(map_sql_err)?;
                    Ok(val.map_or(default_ms, |v| v as u64))
                })
                .await;
        }
        self.run_write(move |tx| {
            let current: Option<i64> = tx
                .query_row(
                    "SELECT dashboard_since FROM store_meta WHERE singleton = 1",
                    [],
                    |r| r.get(0),
                )
                .map_err(map_sql_err)?;
            let out = if let Some(ms) = current {
                ms as u64
            } else {
                tx.execute(
                    "UPDATE store_meta SET dashboard_since = ?1 WHERE singleton = 1",
                    params![default_ms as i64],
                )
                .map_err(map_sql_err)?;
                default_ms
            };

            Ok(out)
        })
        .await
    }

    async fn record_dashboard_events(
        &self,
        owner: &OwnerScope,
        rows: Vec<DashboardEventRow>,
        cutoff_ms: u64,
        capacity: usize,
    ) -> StoreResult<u64> {
        let owner = owner.owner.clone();
        let deduped = validate_and_dedup_dashboard_rows(&owner, rows)?;
        self.run_write(move |tx| {
            let mut inserted = 0u64;
            {
                let mut check_stmt = tx
                    .prepare_cached(
                        "SELECT input FROM dashboard_events WHERE owner = ?1 AND source = ?2 AND origin = ?3",
                    )
                    .map_err(map_sql_err)?;
                let mut stmt = tx
                    .prepare_cached(DASHBOARD_INSERT_EVENT)
                    .map_err(map_sql_err)?;
                for row in deduped {
                    let existing = check_stmt
                        .query_row(params![&owner, &row.source, &row.origin], |r| {
                            r.get::<_, Vec<u8>>(0)
                        })
                        .optional()
                        .map_err(map_sql_err)?;
                    if !decide_dashboard_row_insert(existing.as_deref(), &row, false, cutoff_ms)? {
                        continue;
                    }
                    if inserted == 0 {
                        ensure_owner_tx(tx, &owner, &mut WriteCounts::zero())?;
                    }
                    let n = stmt
                        .execute(params![
                            &owner,
                            row.source,
                            row.origin,
                            row.input_hash.as_bytes().as_slice(),
                            row.occurred_ms as i64,
                            row.session_ref,
                            row.source_id,
                            row.metrics_bytes,
                            row.expires_ms as i64,
                        ])
                        .map_err(map_sql_err)?;
                    inserted += n as u64;
                }
            }
            // Drop expired rows first.
            tx.execute(
                DASHBOARD_PRUNE_SINGLE_OWNER,
                params![&owner, cutoff_ms as i64],
            )
            .map_err(map_sql_err)?;
            tx.execute(DASHBOARD_TRIM_SINGLE_OWNER, params![&owner, dashboard_offset(capacity)])
                .map_err(map_sql_err)?;
            Ok(inserted)
        })
        .await
    }

    async fn read_dashboard_events(
        &self,
        owner: &OwnerScope,
        cutoff_ms: u64,
        limit: usize,
    ) -> StoreResult<Vec<DashboardEventRow>> {
        let owner = owner.owner.clone();
        self.run_read(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT owner, source, origin, input, occurred, session_ref, source_id, metrics, expires \
                     FROM dashboard_events WHERE owner = ?1 AND occurred >= ?2 \
                     ORDER BY occurred DESC, source DESC, origin DESC LIMIT ?3",
                )
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            let mut rows = stmt
                .query(params![owner, cutoff_ms as i64, limit as i64])
                .map_err(map_sql_err)?;
            while let Some(r) = rows.next().map_err(map_sql_err)? {
                out.push(DashboardEventRow {
                    owner: r.get(0).map_err(map_sql_err)?,
                    source: r.get(1).map_err(map_sql_err)?,
                    origin: r.get(2).map_err(map_sql_err)?,
                    input_hash: decode_digest32(r.get(3).map_err(map_sql_err)?)?,
                    occurred_ms: r.get::<_, i64>(4).map_err(map_sql_err)? as u64,
                    session_ref: r.get(5).map_err(map_sql_err)?,
                    source_id: r.get(6).map_err(map_sql_err)?,
                    metrics_bytes: r.get(7).map_err(map_sql_err)?,
                    expires_ms: r.get::<_, i64>(8).map_err(map_sql_err)? as u64,
                });
            }
            Ok(out)
        })
        .await
    }

    async fn read_all_dashboard_events(
        &self,
        cutoff_ms: u64,
        limit: usize,
    ) -> StoreResult<Vec<crate::storage::domain::server_rows::AggregateDashboardEventRow>> {
        self.run_read(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT occurred, metrics \
                     FROM dashboard_events WHERE occurred >= ?1 \
                     ORDER BY occurred DESC, source DESC, origin DESC LIMIT ?2",
                )
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            let mut rows = stmt
                .query(params![cutoff_ms as i64, limit as i64])
                .map_err(map_sql_err)?;
            while let Some(r) = rows.next().map_err(map_sql_err)? {
                out.push(
                    crate::storage::domain::server_rows::AggregateDashboardEventRow {
                        occurred_ms: r.get::<_, i64>(0).map_err(map_sql_err)? as u64,
                        metrics_bytes: r.get(1).map_err(map_sql_err)?,
                    },
                );
            }
            Ok(out)
        })
        .await
    }

    async fn count_sessions_aggregate(
        &self,
    ) -> StoreResult<crate::storage::domain::server_rows::SessionAggregateCounts> {
        self.run_read(move |conn| {
            let (total, active, archived): (i64, i64, i64) = conn
                .query_row(
                    "SELECT COUNT(*), \
                            COALESCE(SUM(CASE WHEN archived = 0 THEN 1 ELSE 0 END), 0), \
                            COALESCE(SUM(CASE WHEN archived != 0 THEN 1 ELSE 0 END), 0) \
                     FROM sessions WHERE state != 'retired'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(map_sql_err)?;
            Ok(
                crate::storage::domain::server_rows::SessionAggregateCounts {
                    total: total.max(0) as u64,
                    active: active.max(0) as u64,
                    archived: archived.max(0) as u64,
                },
            )
        })
        .await
    }

    async fn prune_dashboard_events(&self, cutoff_ms: u64) -> StoreResult<u64> {
        self.run_write(move |tx| {
            let n = tx
                .execute(
                    "DELETE FROM dashboard_events WHERE occurred < ?1 OR expires < ?1",
                    params![cutoff_ms as i64],
                )
                .map_err(map_sql_err)?;
            Ok(n as u64)
        })
        .await
    }

    async fn lookup_relay_key(&self, digest: Digest32) -> StoreResult<Option<RelayKeyRow>> {
        self.run_read(move |conn| {
            let row = conn
                .query_row(
                    "SELECT owner, key_id, digest, rev, credential FROM relay_keys WHERE digest = ?1",
                    params![digest.as_bytes().as_slice()],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Vec<u8>>(2)?,
                            r.get::<_, i64>(3)?,
                            r.get::<_, Vec<u8>>(4)?,
                        ))
                    },
                )
                .optional()
                .map_err(map_sql_err)?;
            let Some((owner, key_id, d, rev, credential_bytes)) = row else {
                return Ok(None);
            };
            Ok(Some(RelayKeyRow {
                owner,
                key_id,
                digest: decode_digest32(d)?,
                rev: rev as u64,
                credential_bytes,
            }))
        })
        .await
    }

    async fn list_relay_keys(
        &self,
        owner: &OwnerScope,
        limit: usize,
    ) -> StoreResult<Vec<RelayKeyRow>> {
        let owner = owner.owner.clone();
        self.run_read(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT owner, key_id, digest, rev, credential FROM relay_keys WHERE owner = ?1 LIMIT ?2",
                )
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            let mut rows = stmt
                .query(params![owner, (limit + 1) as i64])
                .map_err(map_sql_err)?;
            while let Some(r) = rows.next().map_err(map_sql_err)? {
                out.push(RelayKeyRow {
                    owner: r.get(0).map_err(map_sql_err)?,
                    key_id: r.get(1).map_err(map_sql_err)?,
                    digest: decode_digest32(r.get(2).map_err(map_sql_err)?)?,
                    rev: r.get::<_, i64>(3).map_err(map_sql_err)? as u64,
                    credential_bytes: r.get(4).map_err(map_sql_err)?,
                });
            }
            if out.len() > limit {
                return Err(StoreError::Corrupt("oversized relay key owner index".into()));
            }
            Ok(out)
        })
        .await
    }

    async fn create_relay_key(&self, row: RelayKeyRow, max_per_owner: usize) -> StoreResult<()> {
        self.run_write(move |tx| {
            let mut writes = WriteCounts::zero();
            ensure_owner_tx(tx, &row.owner, &mut writes)?;
            let at_capacity: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM relay_keys WHERE owner = ?1 LIMIT 1 OFFSET ?2)",
                    params![&row.owner, max_per_owner.saturating_sub(1) as i64],
                    |r| r.get(0),
                )
                .map_err(map_sql_err)?;
            if at_capacity {
                return Err(StoreError::ExhaustedBudget(
                    "relay key retention limit reached".into(),
                ));
            }
            tx.execute(
                "INSERT INTO relay_keys(owner, key_id, digest, rev, credential) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    row.owner,
                    row.key_id,
                    row.digest.as_bytes().as_slice(),
                    row.rev as i64,
                    row.credential_bytes
                ],
            )
            .map_err(map_sql_err)?;

            Ok(())
        })
        .await
    }

    async fn update_relay_key(
        &self,
        owner: &OwnerScope,
        key_id: &str,
        expected_rev: u64,
        credential_bytes: Vec<u8>,
    ) -> StoreResult<RelayKeyRow> {
        let owner = owner.owner.clone();
        let key_id = key_id.to_owned();
        self.run_write(move |tx| {
            let row = tx
                .query_row(
                    "SELECT digest, rev FROM relay_keys WHERE owner = ?1 AND key_id = ?2",
                    params![&owner, &key_id],
                    |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, i64>(1)?)),
                )
                .optional()
                .map_err(map_sql_err)?
                .ok_or_else(|| StoreError::NotFound("relay key not found".into()))?;
            let (digest_b, cur_rev) = row;
            if cur_rev as u64 != expected_rev {
                return Err(StoreError::Conflict("relay key revision changed".into()));
            }
            let next_rev = expected_rev
                .checked_add(1)
                .ok_or_else(|| StoreError::Conflict("relay key revision overflow".into()))?;
            tx.execute(
                "UPDATE relay_keys SET rev = ?1, credential = ?2 WHERE owner = ?3 AND key_id = ?4",
                params![next_rev as i64, &credential_bytes, &owner, &key_id],
            )
            .map_err(map_sql_err)?;

            Ok(RelayKeyRow {
                owner,
                key_id,
                digest: decode_digest32(digest_b)?,
                rev: next_rev,
                credential_bytes,
            })
        })
        .await
    }

    async fn delete_relay_key(
        &self,
        owner: &OwnerScope,
        key_id: &str,
        expected_rev: u64,
    ) -> StoreResult<()> {
        let owner = owner.owner.clone();
        let key_id = key_id.to_owned();
        self.run_write(move |tx| {
            let cur_rev: Option<i64> = tx
                .query_row(
                    "SELECT rev FROM relay_keys WHERE owner = ?1 AND key_id = ?2",
                    params![&owner, &key_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sql_err)?;
            let Some(cur_rev) = cur_rev else {
                return Err(StoreError::NotFound("relay key not found".into()));
            };
            if cur_rev as u64 != expected_rev {
                return Err(StoreError::Conflict("relay key revision changed".into()));
            }
            tx.execute(
                "DELETE FROM relay_keys WHERE owner = ?1 AND key_id = ?2",
                params![&owner, &key_id],
            )
            .map_err(map_sql_err)?;

            Ok(())
        })
        .await
    }

    async fn touch_relay_key(
        &self,
        owner: &OwnerScope,
        key_id: &str,
        updater: Box<dyn FnOnce(Vec<u8>) -> Option<Vec<u8>> + Send + 'static>,
    ) -> StoreResult<bool> {
        let owner = owner.owner.clone();
        let key_id = key_id.to_owned();
        self.run_write(move |tx| {
            let current: Option<Vec<u8>> = tx
                .query_row(
                    "SELECT credential FROM relay_keys WHERE owner = ?1 AND key_id = ?2",
                    params![&owner, &key_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sql_err)?;
            let Some(bytes) = current else {
                return Ok(false);
            };
            if let Some(updated) = updater(bytes) {
                tx.execute(
                    "UPDATE relay_keys SET credential = ?1 WHERE owner = ?2 AND key_id = ?3",
                    params![updated, &owner, &key_id],
                )
                .map_err(map_sql_err)?;

                return Ok(true);
            }
            Ok(false)
        })
        .await
    }

    async fn put_client_catalog(&self, row: ClientCatalogRow) -> StoreResult<()> {
        let cap = self.frame_cap();
        self.run_write(move |tx| {
            require_live_session_tx(tx, &row.owner, &row.session_id, true)?;
            let mut writes = WriteCounts::zero();
            let domain = ContentDomain::Session { owner: row.owner.clone(), session_id: row.session_id.clone() };
            let def_ref = put_content_tx(tx, &domain, &row.definitions_bytes, cap, &mut writes)?;
            if row.configured {
                tx.execute(
                    "UPDATE client_catalogs SET configured = 0 WHERE owner = ?1 AND sid = ?2 AND configured = 1",
                    params![&row.owner, &row.session_id],
                )
                .map_err(map_sql_err)?;
            }
            if row.staged {
                tx.execute(
                    "UPDATE client_catalogs SET staged = 0 WHERE owner = ?1 AND sid = ?2 AND staged = 1",
                    params![&row.owner, &row.session_id],
                )
                .map_err(map_sql_err)?;
            }
            tx.execute(
                "INSERT INTO client_catalogs(owner, sid, epoch, digest, definitions, configured, staged) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                 ON CONFLICT(owner, sid, epoch, digest) DO UPDATE SET configured = excluded.configured, staged = excluded.staged",
                params![
                    row.owner,
                    row.session_id,
                    row.epoch as i64,
                    row.digest.as_bytes().as_slice(),
                    def_ref.digest.as_bytes().as_slice(),
                    i64::from(row.configured),
                    i64::from(row.staged),
                ],
            )
            .map_err(map_sql_err)?;

            Ok(())
        })
        .await
    }

    async fn list_client_catalogs(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<ClientCatalogRow>> {
        let owner = owner.owner.clone();
        let session_id = session_id.to_owned();
        let cap = self.frame_cap();
        self.run_read(move |conn| {
            let domain = ContentDomain::Session {
                owner: owner.clone(),
                session_id: session_id.clone(),
            };
            let mut stmt = conn
                .prepare(
                    "SELECT epoch, digest, definitions, configured, staged FROM client_catalogs \
                     WHERE owner = ?1 AND sid = ?2 ORDER BY epoch ASC, digest ASC",
                )
                .map_err(map_sql_err)?;
            let mut rows = stmt
                .query(params![&owner, &session_id])
                .map_err(map_sql_err)?;
            let mut meta = Vec::new();
            while let Some(r) = rows.next().map_err(map_sql_err)? {
                meta.push((
                    r.get::<_, i64>(0).map_err(map_sql_err)? as u64,
                    decode_digest32(r.get(1).map_err(map_sql_err)?)?,
                    decode_digest32(r.get(2).map_err(map_sql_err)?)?,
                    r.get::<_, i64>(3).map_err(map_sql_err)? != 0,
                    r.get::<_, i64>(4).map_err(map_sql_err)? != 0,
                ));
            }
            drop(rows);
            drop(stmt);
            let mut out = Vec::with_capacity(meta.len());
            for (epoch, digest, def_digest, configured, staged) in meta {
                let bytes =
                    read_content_conn(conn, &domain, def_digest, cap)?.ok_or_else(|| {
                        StoreError::Corrupt("missing client_catalogs definitions content".into())
                    })?;
                out.push(ClientCatalogRow {
                    owner: owner.clone(),
                    session_id: session_id.clone(),
                    epoch,
                    digest,
                    definitions_bytes: bytes,
                    configured,
                    staged,
                });
            }
            Ok(out)
        })
        .await
    }

    async fn commit_client_batch(
        &self,
        calls: Vec<ClientCallRow>,
        receipts: Vec<InteractionReceiptRow>,
    ) -> StoreResult<()> {
        let cap = self.frame_cap();
        self.run_write(move |tx| {
            for row in calls {
            require_live_session_tx(tx, &row.owner, &row.session_id, true)?;
            let existing_rev: Option<i64> = tx
                .query_row(
                    "SELECT rev FROM client_calls WHERE owner = ?1 AND sid = ?2 AND invocation = ?3",
                    params![&row.owner, &row.session_id, &row.invocation],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sql_err)?;
            if existing_rev.is_none() && row.rev != 1 {
                return Err(StoreError::Conflict("new client invocation must start at revision 1".into()));
            }
            let mut writes = WriteCounts::zero();
            let domain = ContentDomain::Session { owner: row.owner.clone(), session_id: row.session_id.clone() };
            let req_ref = put_content_tx(tx, &domain, &row.request_bytes, cap, &mut writes)?;
            let out_ref = match &row.outcome_bytes {
                Some(b) => Some(put_content_tx(tx, &domain, b, cap, &mut writes)?),
                None => None,
            };
            let changed = tx.execute(
                "INSERT INTO client_calls(owner, sid, invocation, epoch, catalog, call_id, attempt, status, rev, request, outcome, created, deadline, settled, flags) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15) \
                 ON CONFLICT(owner, sid, invocation) DO UPDATE SET \
                 status = excluded.status, rev = excluded.rev, request = excluded.request, outcome = excluded.outcome, settled = excluded.settled, flags = excluded.flags WHERE client_calls.rev + 1 = excluded.rev AND client_calls.request = excluded.request AND client_calls.catalog = excluded.catalog AND client_calls.call_id = excluded.call_id",
                params![
                    row.owner,
                    row.session_id,
                    row.invocation,
                    row.epoch as i64,
                    row.catalog.as_bytes().as_slice(),
                    row.call_id,
                    row.attempt,
                    row.status,
                    row.rev as i64,
                    req_ref.digest.as_bytes().as_slice(),
                    out_ref.as_ref().map(|r| r.digest.as_bytes().as_slice()),
                    row.created_ms as i64,
                    row.deadline_ms as i64,
                    row.settled_ms.map(|v| v as i64),
                    row.flags_bytes,
                ],
            )
            .map_err(map_sql_err)?;
            if changed != 1 {
                return Err(StoreError::Conflict("client invocation revision or input changed".into()));
            }
        }
        for row in receipts {
            require_live_session_tx(tx, &row.owner, &row.session_id, true)?;
            let existing: Option<Vec<u8>> = tx
                .query_row(
                    "SELECT input FROM interaction_receipts WHERE owner = ?1 AND sid = ?2 AND kind = ?3 AND decision_id = ?4",
                    params![&row.owner, &row.session_id, &row.kind, &row.decision_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sql_err)?;
            if let Some(prev_input) = existing {
                if prev_input == row.input_hash.as_bytes() {
                    continue;
                }
                return Err(StoreError::Conflict(
                    "interaction outcome is immutable".into(),
                ));
            }
            let mut writes = WriteCounts::zero();
            let domain = ContentDomain::Session { owner: row.owner.clone(), session_id: row.session_id.clone() };
            let out_ref = match &row.outcome_bytes {
                Some(b) => Some(put_content_tx(tx, &domain, b, cap, &mut writes)?),
                None => None,
            };
            tx.execute(
                "INSERT INTO interaction_receipts(owner, sid, kind, decision_id, invocation, input, status, outcome) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    row.owner,
                    row.session_id,
                    row.kind,
                    row.decision_id,
                    row.invocation,
                    row.input_hash.as_bytes().as_slice(),
                    row.status,
                    out_ref.as_ref().map(|r| r.digest.as_bytes().as_slice()),
                ],
            )
            .map_err(map_sql_err)?;
             }

            Ok(())
        })
        .await
    }

    async fn list_client_calls(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<ClientCallRow>> {
        let owner = owner.owner.clone();
        let session_id = session_id.to_owned();
        let cap = self.frame_cap();
        self.run_read(move |conn| {
            let domain = ContentDomain::Session { owner: owner.clone(), session_id: session_id.clone() };
            let mut stmt = conn
                .prepare(
                    "SELECT invocation, epoch, catalog, call_id, attempt, status, rev, request, outcome, created, deadline, settled, flags \
                     FROM client_calls WHERE owner = ?1 AND sid = ?2 ORDER BY created ASC, invocation ASC",
                )
                .map_err(map_sql_err)?;
            let mut meta = Vec::new();
            let mut rows = stmt.query(params![&owner, &session_id]).map_err(map_sql_err)?;
            while let Some(r) = rows.next().map_err(map_sql_err)? {
                meta.push((
                    r.get::<_, String>(0).map_err(map_sql_err)?,
                    r.get::<_, i64>(1).map_err(map_sql_err)? as u64,
                    decode_digest32(r.get(2).map_err(map_sql_err)?)?,
                    r.get::<_, String>(3).map_err(map_sql_err)?,
                    r.get::<_, String>(4).map_err(map_sql_err)?,
                    r.get::<_, String>(5).map_err(map_sql_err)?,
                    r.get::<_, i64>(6).map_err(map_sql_err)? as u64,
                    decode_digest32(r.get(7).map_err(map_sql_err)?)?,
                    r.get::<_, Option<Vec<u8>>>(8).map_err(map_sql_err)?.map(decode_digest32).transpose()?,
                    r.get::<_, i64>(9).map_err(map_sql_err)? as u64,
                    r.get::<_, i64>(10).map_err(map_sql_err)? as u64,
                    r.get::<_, Option<i64>>(11).map_err(map_sql_err)?.map(|v| v as u64),
                    r.get::<_, Vec<u8>>(12).map_err(map_sql_err)?,
                ));
            }
            drop(rows);
            drop(stmt);
            let mut out = Vec::with_capacity(meta.len());
            for (invocation, epoch, catalog, call_id, attempt, status, rev, req_d, out_d, created_ms, deadline_ms, settled_ms, flags_bytes) in meta {
                let request_bytes = read_content_conn(conn, &domain, req_d, cap)?
                    .ok_or_else(|| StoreError::Corrupt("missing client_calls request content".into()))?;
                let outcome_bytes = match out_d {
                    Some(d) => Some(
                        read_content_conn(conn, &domain, d, cap)?
                            .ok_or_else(|| StoreError::Corrupt("missing client_calls outcome content".into()))?,
                    ),
                    None => None,
                };
                out.push(ClientCallRow {
                    owner: owner.clone(),
                    session_id: session_id.clone(),
                    invocation,
                    epoch,
                    catalog,
                    call_id,
                    attempt,
                    status,
                    rev,
                    request_bytes,
                    outcome_bytes,
                    created_ms,
                    deadline_ms,
                    settled_ms,
                    flags_bytes,
                });
            }
            Ok(out)
        })
        .await
    }

    async fn record_interaction_receipt(&self, row: InteractionReceiptRow) -> StoreResult<bool> {
        let cap = self.frame_cap();
        self.run_write(move |tx| {
            let existing: Option<Vec<u8>> = tx
                .query_row(
                    "SELECT input FROM interaction_receipts WHERE owner = ?1 AND sid = ?2 AND kind = ?3 AND decision_id = ?4",
                    params![&row.owner, &row.session_id, &row.kind, &row.decision_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sql_err)?;
            if let Some(prev_input) = existing {
                if prev_input == row.input_hash.as_bytes() {
                    return Ok(false);
                }
                return Err(StoreError::Conflict(
                    "interaction outcome is immutable".into(),
                ));
            }
            let mut writes = WriteCounts::zero();
            let domain = ContentDomain::Session { owner: row.owner.clone(), session_id: row.session_id.clone() };
            let out_ref = match &row.outcome_bytes {
                Some(b) => Some(put_content_tx(tx, &domain, b, cap, &mut writes)?),
                None => None,
            };
            tx.execute(
                "INSERT INTO interaction_receipts(owner, sid, kind, decision_id, invocation, input, status, outcome) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    row.owner,
                    row.session_id,
                    row.kind,
                    row.decision_id,
                    row.invocation,
                    row.input_hash.as_bytes().as_slice(),
                    row.status,
                    out_ref.as_ref().map(|r| r.digest.as_bytes().as_slice()),
                ],
            )
            .map_err(map_sql_err)?;

            Ok(true)
        })
        .await
    }

    async fn get_interaction_receipt(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        kind: &str,
        decision_id: &str,
    ) -> StoreResult<Option<InteractionReceiptRow>> {
        let owner = owner.owner.clone();
        let session_id = session_id.to_owned();
        let kind = kind.to_owned();
        let decision_id = decision_id.to_owned();
        let cap = self.frame_cap();
        self.run_read(move |conn| {
            let row = conn
                .query_row(
                    "SELECT invocation, input, status, outcome FROM interaction_receipts \
                     WHERE owner = ?1 AND sid = ?2 AND kind = ?3 AND decision_id = ?4",
                    params![&owner, &session_id, &kind, &decision_id],
                    |r| {
                        Ok((
                            r.get::<_, Option<String>>(0)?,
                            r.get::<_, Vec<u8>>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, Option<Vec<u8>>>(3)?,
                        ))
                    },
                )
                .optional()
                .map_err(map_sql_err)?;
            let Some((invocation, input_b, status, out_b)) = row else {
                return Ok(None);
            };
            let domain = ContentDomain::Session {
                owner: owner.clone(),
                session_id: session_id.clone(),
            };
            let outcome_bytes = match out_b {
                Some(b) => Some(
                    read_content_conn(conn, &domain, decode_digest32(b)?, cap)?.ok_or_else(
                        || StoreError::Corrupt("missing interaction outcome content".into()),
                    )?,
                ),
                None => None,
            };
            Ok(Some(InteractionReceiptRow {
                owner,
                session_id,
                kind,
                decision_id,
                invocation,
                input_hash: decode_digest32(input_b)?,
                status,
                outcome_bytes,
            }))
        })
        .await
    }

    async fn list_interaction_receipts(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        kind: Option<&str>,
    ) -> StoreResult<Vec<InteractionReceiptRow>> {
        let owner = owner.owner.clone();
        let session_id = session_id.to_owned();
        let kind = kind.map(ToOwned::to_owned);
        let cap = self.frame_cap();
        self.run_read(move |conn| {
            let domain = ContentDomain::Session { owner: owner.clone(), session_id: session_id.clone() };
            let mut meta = Vec::new();
            match &kind {
                Some(k) => {
                    let mut stmt = conn
                        .prepare(
                            "SELECT kind, decision_id, invocation, input, status, outcome FROM interaction_receipts \
                             WHERE owner = ?1 AND sid = ?2 AND kind = ?3 ORDER BY decision_id ASC",
                        )
                        .map_err(map_sql_err)?;
                    let mut rows = stmt.query(params![&owner, &session_id, k]).map_err(map_sql_err)?;
                    while let Some(r) = rows.next().map_err(map_sql_err)? {
                        meta.push((
                            r.get::<_, String>(0).map_err(map_sql_err)?,
                            r.get::<_, String>(1).map_err(map_sql_err)?,
                            r.get::<_, Option<String>>(2).map_err(map_sql_err)?,
                            decode_digest32(r.get(3).map_err(map_sql_err)?)?,
                            r.get::<_, String>(4).map_err(map_sql_err)?,
                            r.get::<_, Option<Vec<u8>>>(5).map_err(map_sql_err)?.map(decode_digest32).transpose()?,
                        ));
                    }
                }
                None => {
                    let mut stmt = conn
                        .prepare(
                            "SELECT kind, decision_id, invocation, input, status, outcome FROM interaction_receipts \
                             WHERE owner = ?1 AND sid = ?2 ORDER BY kind ASC, decision_id ASC",
                        )
                        .map_err(map_sql_err)?;
                    let mut rows = stmt.query(params![&owner, &session_id]).map_err(map_sql_err)?;
                    while let Some(r) = rows.next().map_err(map_sql_err)? {
                        meta.push((
                            r.get::<_, String>(0).map_err(map_sql_err)?,
                            r.get::<_, String>(1).map_err(map_sql_err)?,
                            r.get::<_, Option<String>>(2).map_err(map_sql_err)?,
                            decode_digest32(r.get(3).map_err(map_sql_err)?)?,
                            r.get::<_, String>(4).map_err(map_sql_err)?,
                            r.get::<_, Option<Vec<u8>>>(5).map_err(map_sql_err)?.map(decode_digest32).transpose()?,
                        ));
                    }
                }
            }
            let mut out = Vec::with_capacity(meta.len());
            for (k, decision_id, invocation, input_hash, status, out_d) in meta {
                let outcome_bytes = match out_d {
                    Some(d) => Some(
                        read_content_conn(conn, &domain, d, cap)?
                            .ok_or_else(|| StoreError::Corrupt("missing interaction outcome content".into()))?,
                    ),
                    None => None,
                };
                out.push(InteractionReceiptRow {
                    owner: owner.clone(),
                    session_id: session_id.clone(),
                    kind: k,
                    decision_id,
                    invocation,
                    input_hash,
                    status,
                    outcome_bytes,
                });
            }
            Ok(out)
        })
        .await
    }

    async fn session_owner_global(&self, session_id: &str) -> StoreResult<Option<String>> {
        let sid = session_id.to_owned();
        self.run_read(move |conn| {
            conn.query_row(
                "SELECT owner FROM sessions WHERE sid = ?1",
                params![sid],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sql_err)
        })
        .await
    }

    async fn list_children_page(
        &self,
        owner: &OwnerScope,
        parent_session: &str,
        after_sid: Option<&str>,
        limit: usize,
    ) -> StoreResult<Vec<String>> {
        let owner = owner.owner.clone();
        let parent = parent_session.to_owned();
        let after = after_sid.map(ToOwned::to_owned);
        self.run_read(move |conn| {
            let mut out = Vec::new();
            match after {
                Some(cursor) => {
                    let mut stmt = conn
                        .prepare(
                            "SELECT sid FROM sessions WHERE owner = ?1 AND parent = ?2 AND sid > ?3 \
                             ORDER BY sid ASC LIMIT ?4",
                        )
                        .map_err(map_sql_err)?;
                    let mut rows = stmt
                        .query(params![owner, parent, cursor, limit as i64])
                        .map_err(map_sql_err)?;
                    while let Some(r) = rows.next().map_err(map_sql_err)? {
                        out.push(r.get(0).map_err(map_sql_err)?);
                    }
                }
                None => {
                    let mut stmt = conn
                        .prepare(
                            "SELECT sid FROM sessions WHERE owner = ?1 AND parent = ?2 \
                             ORDER BY sid ASC LIMIT ?3",
                        )
                        .map_err(map_sql_err)?;
                    let mut rows = stmt
                        .query(params![owner, parent, limit as i64])
                        .map_err(map_sql_err)?;
                    while let Some(r) = rows.next().map_err(map_sql_err)? {
                        out.push(r.get(0).map_err(map_sql_err)?);
                    }
                }
            }
            Ok(out)
        })
        .await
    }

    async fn list_configurations(
        &self,
        owner: &OwnerScope,
        kind: &str,
    ) -> StoreResult<Vec<ConfigurationEntry>> {
        let owner = owner.owner.clone();
        let kind = kind.to_owned();
        self.run_read(move |conn| {
            let mut stmt = conn.prepare(LIST_CONFIGURATIONS).map_err(map_sql_err)?;
            let mut out = Vec::new();
            let mut rows = stmt.query(params![&owner, &kind]).map_err(map_sql_err)?;
            while let Some(r) = rows.next().map_err(map_sql_err)? {
                out.push(ConfigurationEntry {
                    owner: owner.clone(),
                    kind: kind.clone(),
                    target: r.get(0).map_err(map_sql_err)?,
                    rev: r.get::<_, i64>(1).map_err(map_sql_err)? as u64,
                    deleted: r.get::<_, i64>(2).map_err(map_sql_err)? != 0,
                    value_bytes: r.get(3).map_err(map_sql_err)?,
                });
            }
            Ok(out)
        })
        .await
    }

    async fn list_teamworks(&self, owner: &OwnerScope) -> StoreResult<Vec<TeamworkEntry>> {
        let owner = owner.owner.clone();
        self.run_read(move |conn| {
            let mut stmt = conn.prepare(LIST_TEAMWORKS).map_err(map_sql_err)?;
            let mut out = Vec::new();
            let mut rows = stmt.query(params![&owner]).map_err(map_sql_err)?;
            while let Some(r) = rows.next().map_err(map_sql_err)? {
                out.push(teamwork_entry_from_row(
                    owner.clone(),
                    r.get(0).map_err(map_sql_err)?,
                    r.get(1).map_err(map_sql_err)?,
                    r.get(2).map_err(map_sql_err)?,
                    r.get(3).map_err(map_sql_err)?,
                    r.get(4).map_err(map_sql_err)?,
                    r.get(5).map_err(map_sql_err)?,
                    r.get(6).map_err(map_sql_err)?,
                    r.get(7).map_err(map_sql_err)?,
                    r.get(8).map_err(map_sql_err)?,
                ));
            }
            Ok(out)
        })
        .await
    }

    async fn delete_teamwork(
        &self,
        owner: &OwnerScope,
        team_id: &str,
        expected_rev: u64,
    ) -> StoreResult<bool> {
        let owner = owner.owner.clone();
        let team_id = team_id.to_owned();
        self.run_write(move |tx| {
            let cur: Option<i64> = tx
                .query_row(SELECT_TEAMWORK_REV, params![&owner, &team_id], |r| r.get(0))
                .optional()
                .map_err(map_sql_err)?;
            let Some(cur_rev) = cur else {
                return Ok(false);
            };
            if cur_rev as u64 != expected_rev {
                return Err(StoreError::Conflict("teamwork revision conflict".into()));
            }
            tx.execute(DELETE_TEAMWORK, params![&owner, &team_id])
                .map_err(map_sql_err)?;

            Ok(true)
        })
        .await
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
        let id = id.to_owned();
        let cap = self.frame_cap();
        self.run_read(move |conn| {
            let tx = conn.unchecked_transaction().map_err(map_sql_err)?;
            let row: Option<(Option<Vec<u8>>, i64)> = tx.query_row(
                "SELECT digest, logical_bytes FROM library_objects WHERE owner=?1 AND object_id=?2 AND scope=''",
                params![domain.owner(), id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional().map_err(map_sql_err)?;
            let Some((Some(digest), length)) = row else { return Ok(None) };
            let data = read_content_conn(&tx, &domain, decode_digest32(digest)?, cap)?;
            tx.commit().map_err(map_sql_err)?;
            crate::storage::content::library_payload(data, length as u64).map(Some)
        }).await
    }

    async fn collect_library_content(
        &self,
        owner: &OwnerScope,
        digest: Digest32,
    ) -> StoreResult<bool> {
        let owner = OwnerScope::new(owner.owner.clone())?.owner;
        self.run_write(move |tx| {
            tx.execute(
                "DELETE FROM contents WHERE owner=?1 AND scope='' AND digest=?2 \
                 AND NOT EXISTS (SELECT 1 FROM library_objects WHERE owner=?1 AND scope='' AND digest=?2)",
                params![owner, digest.as_bytes().as_slice()],
            ).map(|n| n == 1).map_err(map_sql_err)
        }).await
    }

    async fn list_library_objects(
        &self,
        owner: &OwnerScope,
    ) -> StoreResult<Vec<LibraryObjectEntry>> {
        let owner = owner.owner.clone();
        self.run_read(move |conn| {
            let mut stmt = conn.prepare(LIST_LIBRARY_OBJECTS).map_err(map_sql_err)?;
            let mut out = Vec::new();
            let mut rows = stmt.query(params![&owner]).map_err(map_sql_err)?;
            while let Some(r) = rows.next().map_err(map_sql_err)? {
                out.push(library_object_from_row(
                    owner.clone(),
                    r.get(0).map_err(map_sql_err)?,
                    r.get(1).map_err(map_sql_err)?,
                    r.get(2).map_err(map_sql_err)?,
                    r.get(3).map_err(map_sql_err)?,
                    r.get(4).map_err(map_sql_err)?,
                    r.get(5).map_err(map_sql_err)?,
                    r.get(6).map_err(map_sql_err)?,
                    r.get(7).map_err(map_sql_err)?,
                    r.get(8).map_err(map_sql_err)?,
                )?);
            }
            Ok(out)
        })
        .await
    }

    async fn list_library_mounts(&self, owner: &OwnerScope) -> StoreResult<Vec<LibraryMountEntry>> {
        let owner = owner.owner.clone();
        self.run_read(move |conn| {
            let mut stmt = conn.prepare(LIST_LIBRARY_MOUNTS).map_err(map_sql_err)?;
            let mut out = Vec::new();
            let mut rows = stmt.query(params![&owner]).map_err(map_sql_err)?;
            while let Some(r) = rows.next().map_err(map_sql_err)? {
                let target_kind: String = r.get(0).map_err(map_sql_err)?;
                out.push(library_mount_from_row(
                    owner.clone(),
                    &target_kind,
                    r.get(1).map_err(map_sql_err)?,
                    r.get(2).map_err(map_sql_err)?,
                )?);
            }
            Ok(out)
        })
        .await
    }

    async fn list_pins_by_kind(
        &self,
        owner: &OwnerScope,
        kind: ExecutionPinKind,
    ) -> StoreResult<Vec<ExecutionPinEntry>> {
        let owner = owner.owner.clone();
        let kind_s = pin_kind_str(kind);
        self.run_read(move |conn| {
            let mut stmt = conn.prepare(LIST_PINS_BY_KIND).map_err(map_sql_err)?;
            let mut out = Vec::new();
            let mut rows = stmt.query(params![&owner, kind_s]).map_err(map_sql_err)?;
            while let Some(r) = rows.next().map_err(map_sql_err)? {
                out.push(ExecutionPinEntry {
                    owner: owner.clone(),
                    kind,
                    binding: r.get(0).map_err(map_sql_err)?,
                    scope: r.get(1).map_err(map_sql_err)?,
                    digest: decode_digest32(r.get(2).map_err(map_sql_err)?)?,
                    pin_bytes: r.get(3).map_err(map_sql_err)?,
                });
            }
            Ok(out)
        })
        .await
    }

    async fn list_session_operations(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<OperationEntry>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        self.run_read(move |conn| {
            let mut stmt = conn
                .prepare("SELECT op FROM operations WHERE owner = ?1 AND sid = ?2 ORDER BY created ASC, op ASC")
                .map_err(map_sql_err)?;
            let ids: Vec<String> = stmt
                .query_map(params![owner, sid], |r| r.get(0))
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(op) = super::directory::load_op_row_pub(conn, &id)? {
                    out.push(op);
                }
            }
            Ok(out)
        })
        .await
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
        let cap = self.frame_cap();
        self.run_write(move |tx| {
            let mut writes = WriteCounts::zero();
            ensure_owner_tx(tx, &scope.owner, &mut writes)?;
            let domain = ContentDomain::Session {
                owner: scope.owner.clone(),
                session_id: scope.session_id.clone(),
            };
            let current: Option<(String, i64, String)> = tx
                .query_row(
                    "SELECT owner, rev, state FROM sessions WHERE sid = ?1",
                    params![&scope.session_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(map_sql_err)?;
            let state_s = session_state_str(state);
            if is_create {
                if current.is_some() {
                    return Err(StoreError::Conflict("session already exists".into()));
                }
                // Insert Creating row first so settings content FK into sessions passes cleanly.
                tx.execute(
                    "INSERT INTO sessions(owner, sid, root, parent, project, agent, state, rev, archived, title, pending, settings, creator, created, updated) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'creating', ?7, ?8, ?9, ?10, NULL, NULL, ?11, ?12)",
                    params![
                        &scope.owner,
                        &scope.session_id,
                        &scope.root_session,
                        &scope.parent_session,
                        &scope.project_id,
                        &agent,
                        next_rev as i64,
                        i64::from(archived),
                        &title,
                        &pending_op,
                        created_ms as i64,
                        updated_ms as i64,
                    ],
                )
                .map_err(map_sql_err)?;
                let cref = put_directory_payload_tx(tx, &domain, &settings, cap, &mut writes)?;
                tx.execute(
                    "UPDATE sessions SET state = ?1, settings = ?2 WHERE owner = ?3 AND sid = ?4",
                    params![state_s, cref.digest.as_bytes().as_slice(), &scope.owner, &scope.session_id],
                )
                .map_err(map_sql_err)?;
            } else {
                let Some((row_owner, cur_rev, cur_state)) = current else {
                    return Err(StoreError::NotFound("session not found".into()));
                };
                if row_owner != scope.owner || cur_rev as u64 != expected_rev || cur_state == "retired" {
                    return Err(StoreError::Conflict("session revision or ownership conflict".into()));
                }
                let cref = put_directory_payload_tx(tx, &domain, &settings, cap, &mut writes)?;
                tx.execute(
                    "UPDATE sessions SET project = ?1, agent = ?2, state = ?3, rev = ?4, archived = ?5, title = ?6, pending = ?7, settings = ?8, updated = ?9 \
                     WHERE owner = ?10 AND sid = ?11",
                    params![
                        &scope.project_id,
                        &agent,
                        state_s,
                        next_rev as i64,
                        i64::from(archived),
                        &title,
                        &pending_op,
                        cref.digest.as_bytes().as_slice(),
                        updated_ms as i64,
                        &scope.owner,
                        &scope.session_id,
                    ],
                )
                .map_err(map_sql_err)?;
            }

            Ok(())
        })
        .await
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
        let cap = self.frame_cap();
        self.run_write(move |tx| {
            let mut writes = WriteCounts::zero();
            ensure_owner_tx(tx, &binding.owner, &mut writes)?;
            let sid = operation::session_id(&binding)?;
            if is_create {
                let _ = require_live_session_tx(tx, &binding.owner, sid, true)?;
            } else if phase == OperationPhase::Uncertain {
                let state_s: Option<String> = tx
                    .query_row(
                        "SELECT state FROM sessions WHERE owner = ?1 AND sid = ?2",
                        params![&binding.owner, sid],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(map_sql_err)?;
                if state_s.as_deref() == Some("retired") {
                    return Err(StoreError::Conflict(
                        "cannot mark operation uncertain on retired session".into(),
                    ));
                }
            }
            if !is_create {
                let current = super::directory::load_op_row_pub(tx, &binding.op_id)?
                    .ok_or_else(|| StoreError::NotFound("operation not found".into()))?;
                operation::check_replacement(
                    &current, &binding, expected_rev, next_rev, created_ms,
                )?;
            }
            let error_code = operation::encode_code(error_code, false);
            let result_ref = match &result {
                Some(b) => {
                    let domain = ContentDomain::Session {
                        owner: binding.owner.clone(),
                        session_id: sid.to_owned(),
                    };
                    Some(put_directory_payload_tx(tx, &domain, b, cap, &mut writes)?)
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
            if is_create {
                let exists: Option<i64> = tx
                    .query_row("SELECT 1 FROM operations WHERE op = ?1", params![&binding.op_id], |r| r.get(0))
                    .optional()
                    .map_err(map_sql_err)?;
                if exists.is_some() {
                    return Err(StoreError::Conflict("operation already exists".into()));
                }
                tx.execute(
                    "INSERT INTO operations(owner, sid, op, subject, method, input, phase, rev, result, error_code, created, updated, settled_commit, target_kind, owner_receipt) \
                     VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, NULL, 'session', NULL)",
                    params![
                        &binding.owner,
                        sid,
                        &binding.op_id,
                        &binding.method,
                        binding.input_hash.as_bytes().as_slice(),
                        phase_s,
                        next_rev as i64,
                        result_ref.as_ref().map(|r| r.digest.as_bytes().as_slice()),
                        &error_code,
                        created_ms as i64,
                        updated_ms as i64,
                    ],
                )
                .map_err(map_sql_err)?;
            } else {
                tx.execute(
                    "UPDATE operations SET phase = ?1, rev = ?2, result = ?3, error_code = ?4, updated = ?5 WHERE owner = ?6 AND op = ?7",
                    params![
                        phase_s,
                        next_rev as i64,
                        result_ref.as_ref().map(|r| r.digest.as_bytes().as_slice()),
                        &error_code,
                        updated_ms as i64,
                        &binding.owner,
                        &binding.op_id,
                    ],
                )
                .map_err(map_sql_err)?;
            }

            Ok(())
        })
        .await
    }

    async fn verify_purge_eligible(
        &self,
        owner: &OwnerScope,
        root: &str,
    ) -> StoreResult<Vec<StreamKey>> {
        let owner = owner.owner.clone();
        let root = root.to_owned();
        self.run_read(move |conn| {
            let sessions = conn.prepare("SELECT sid,state FROM sessions WHERE owner=$1 AND root=$2 ORDER BY sid")
                .map_err(map_sql_err)?
                .query_map(params![owner, root], |r| Ok((r.get::<_,String>(0)?, r.get::<_,String>(1)?)))
                .map_err(map_sql_err)?.collect::<Result<Vec<_>, _>>().map_err(map_sql_err)?;
            let root_state = sessions
                .iter()
                .find(|(sid, _)| sid == &root)
                .map(|(_, st)| parse_session_state(st))
                .transpose()?;
            match root_state {
                Some(st) => validate_purge_root(&root, &owner, &owner, &root, st)?,
                None => return Err(StoreError::Conflict("cleanup requires an owned retired root".into())),
            }
            for (sid, _) in sessions {
                let pending: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM operations WHERE owner=$1 AND sid=$2 AND phase='uncertain')",
                    params![owner,sid], |r| r.get(0)).map_err(map_sql_err)?;
                if pending {
                    return Err(StoreError::Pending("reconcile uncertain operation before purge".into()));
                }
            }
            pending_root_usage(conn, &owner, &root)
        }).await
    }

    async fn purge_retired_root(&self, owner: &OwnerScope, root: &str) -> StoreResult<()> {
        let owner = owner.owner.clone();
        let root = root.to_owned();
        self.run_write(move |tx| {
            let sessions = tx.prepare("SELECT sid,state FROM sessions WHERE owner=$1 AND root=$2 ORDER BY sid")
                .map_err(map_sql_err)?
                .query_map(params![owner, root], |r| Ok((r.get::<_,String>(0)?, r.get::<_,String>(1)?)))
                .map_err(map_sql_err)?.collect::<Result<Vec<_>, _>>().map_err(map_sql_err)?;
            let root_state = sessions
                .iter()
                .find(|(sid, _)| sid == &root)
                .map(|(_, st)| parse_session_state(st))
                .transpose()?;
            match root_state {
                Some(st) => validate_purge_root(&root, &owner, &owner, &root, st)?,
                None => return Err(StoreError::Conflict("cleanup requires an owned retired root".into())),
            }
            if !pending_root_usage(tx, &owner, &root)?.is_empty() {
                return Err(StoreError::Pending("project outstanding usage before purge".into()));
            }
            for (sid, _) in sessions {
                let pending: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM operations WHERE owner=$1 AND sid=$2 AND phase='uncertain')",
                    params![owner,sid], |r| r.get(0)).map_err(map_sql_err)?;
                if pending {
                    return Err(StoreError::Pending("reconcile uncertain operation before purge".into()));
                }
                for sql in PURGE_SESSION {
                    tx.execute(sql, params![owner,sid]).map_err(map_sql_err)?;
                }
            }
            Ok(())
        }).await
    }

    async fn retire_directory_session(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        expected_rev: u64,
        now_ms: u64,
    ) -> StoreResult<usize> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        self.run_write(move |tx| {
            let cur: Option<(String, i64, String)> = tx
                .query_row(
                    "SELECT owner, rev, state FROM sessions WHERE sid = ?1",
                    params![&sid],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(map_sql_err)?;
            let Some((row_owner, cur_rev, cur_state)) = cur else {
                return Err(StoreError::NotFound("session not found".into()));
            };
            validate_session_retire(
                &owner,
                &row_owner,
                cur_rev as u64,
                expected_rev,
                parse_session_state(&cur_state)?,
            )?;
            let op_count = tx
                .execute(RETIRE_DELETE_UNREFERENCED_OPS, params![&owner, &sid])
                .map_err(map_sql_err)?;
            // Retire instead of deleting the `sessions` row so the identity fence remains permanent.
            tx.execute(RETIRE_MARK_SESSION, params![now_ms as i64, &owner, &sid])
                .map_err(map_sql_err)?;

            Ok(op_count)
        })
        .await
    }

    async fn get_dialogue_reply(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: &str,
        reply_id: &str,
    ) -> StoreResult<Option<DialogueReplyEntry>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        let agent = agent.to_owned();
        let rid = reply_id.to_owned();
        self.run_read(move |conn| {
            let row = conn
                .query_row(
                    "SELECT agent, rev, state, body FROM dialogue_replies WHERE owner = ?1 AND sid = ?2 AND reply = ?3",
                    params![&owner, &sid, &rid],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, Vec<u8>>(3)?,
                        ))
                    },
                )
                .optional()
                .map_err(map_sql_err)?;
            let Some((row_agent, rev, state, body)) = row else {
                return Ok(None);
            };
            if row_agent != agent {
                return Err(StoreError::DeniedScope("dialogue reply agent mismatch".into()));
            }
            Ok(Some(DialogueReplyEntry {
                owner,
                session_id: sid,
                agent: row_agent,
                reply_id: rid,
                rev: rev as u64,
                state,
                body: decode_digest32(body)?,
            }))
        })
        .await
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
        self.run_write(move |tx| {
            let mut writes = WriteCounts::zero();
            ensure_owner_tx(tx, &scope.owner, &mut writes)?;
            let _ = require_live_session_tx(tx, &scope.owner, &parent, true)?;
            let (parent_root, parent_project): (String, Option<String>) = tx
                .query_row(
                    "SELECT root, project FROM sessions WHERE owner = ?1 AND sid = ?2",
                    params![&scope.owner, &parent],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(map_sql_err)?;
            if parent_root != scope.root_session || parent_project != scope.project_id {
                return Err(StoreError::DeniedScope(
                    "child scope does not match parent root and project".into(),
                ));
            }
            if scope.root_session != parent {
                let _ = require_live_session_tx(tx, &scope.owner, &scope.root_session, true)?;
            }
            let existing: Option<(String, String, Option<String>, Option<String>)> = tx
                .query_row(
                    "SELECT owner, root, parent, project FROM sessions WHERE sid = ?1",
                    params![&scope.session_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .map_err(map_sql_err)?;
            if let Some((row_owner, row_root, row_parent, row_project)) = existing {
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
            tx.execute(
                "INSERT INTO sessions(owner, sid, root, parent, project, agent, state, rev, archived, title, pending, settings, creator, created, updated) \
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, 'creating', 0, 0, '', NULL, NULL, NULL, ?6, ?6)",
                params![
                    &scope.owner,
                    &scope.session_id,
                    &scope.root_session,
                    &parent,
                    &scope.project_id,
                    now_ms as i64,
                ],
            )
            .map_err(map_sql_err)?;

            Ok(())
        })
        .await
    }

    async fn list_retiring_sessions(&self) -> StoreResult<Vec<(String, String)>> {
        self.run_read(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT owner, sid FROM sessions \
                     WHERE sid = root AND (state = 'retiring' OR (state = 'retired' AND settings IS NOT NULL)) \
                     ORDER BY owner ASC, sid ASC",
                )
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(rows)
        })
        .await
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
        validate_id("owner", &entry.owner)?;
        validate_id("object_id", &entry.object_id)?;
        let raw = bytes.map(|b| b.to_vec());
        let sm = session_mount.map(str::to_owned);
        let pm = project_mount.map(str::to_owned);
        let cap = self.frame_cap();
        self.run_write(move |tx| {
            let mut writes = WriteCounts::zero();
            ensure_owner_tx(tx, &entry.owner, &mut writes)?;
            apply_library_create_tx(
                tx,
                entry,
                raw.as_deref(),
                max_user_entries,
                max_user_bytes,
                sm.as_deref(),
                pm.as_deref(),
                cap,
                &mut writes,
            )
        })
        .await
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
        let key = key.clone();
        self.run_write(move |tx| {
            let row: Option<(i64, Option<i64>)> = tx
                .query_row(
                    "SELECT seq, dashboard_through FROM streams WHERE owner = ?1 AND sid = ?2 AND kind = 'usage' AND ledger = ?3",
                    params![key.owner, key.session_id, key.ledger],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(map_sql_err)?;
            let (seq, cur_opt) = row.ok_or_else(|| StoreError::NotFound("usage stream absent".into()))?;
            let cur = cur_opt.map(|v| v as u64);
            check_dashboard_watermark(cur, expected, next_seq, seq as u64)?;
            if cur == Some(next_seq) {
                return Ok(next_seq);
            }
            tx.execute(
                UPDATE_DASHBOARD_WATERMARK,
                params![next_seq as i64, key.owner, key.session_id, key.ledger],
            )
            .map_err(map_sql_err)?;
            Ok(next_seq)
        })
        .await
    }

    async fn cas_library_object(
        &self,
        entry: LibraryObjectEntry,
        bytes: Option<&[u8]>,
        quota_limit_bytes: u64,
        expected_revision: &str,
    ) -> StoreResult<CommitOutcome<LibraryObjectEntry>> {
        let raw = bytes.map(|b| b.to_vec());
        let expected_rev = expected_revision.to_owned();
        let cap = self.frame_cap();
        self.run_write(move |tx| {
            let mut writes = WriteCounts::zero();
            ensure_owner_tx(tx, &entry.owner, &mut writes)?;
            let updated = apply_library_cas_tx(
                tx,
                entry,
                raw.as_deref(),
                quota_limit_bytes,
                &expected_rev,
                cap,
                &mut writes,
            )?;
            Ok(CommitOutcome {
                value: updated,
                replayed: false,
                writes,
            })
        })
        .await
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
        let cap = self.frame_cap();
        let target_kind_s = target_kind_str(binding.target_kind);
        self.run_write(move |tx| {
            // Check existing idempotent operation receipt first inside the same IMMEDIATE tx.
            let existing: Option<(String, String, Option<String>, String, Vec<u8>, Option<Vec<u8>>)> = tx
                .query_row(
                    "SELECT owner, target_kind, subject, method, input, owner_receipt FROM operations WHERE op = ?1",
                    params![&binding.op_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                )
                .optional()
                .map_err(map_sql_err)?;
            if let Some((ex_owner, ex_kind, ex_subj, ex_method, ex_inp, ex_rcpt)) = existing {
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
            ensure_owner_tx(tx, &binding.owner, &mut writes)?;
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
                        tx.execute("INSERT INTO configuration(owner,kind,target,rev,deleted,value) VALUES (?1,?2,?3,1,FALSE,?4) ON CONFLICT(owner,kind,target) DO NOTHING", params![&binding.owner, &kind, &target, bytes]).map_err(map_sql_err)?
                    } else {
                        tx.execute("UPDATE configuration SET rev=rev+1,deleted=FALSE,value=?4 WHERE owner=?1 AND kind=?2 AND target=?3 AND rev=?5", params![&binding.owner, &kind, &target, bytes, &rev]).map_err(map_sql_err)?
                    };
                    if changed != 1 {
                        return Err(StoreError::Conflict("stale configuration rev".into()));
                    }
                    writes.rows_inserted += u64::from(revision == 0);
                    writes.rows_updated += u64::from(revision > 0);
                } else {
                    let current: i64 = tx.query_row(
                        "SELECT rev FROM configuration WHERE owner=?1 AND kind=?2 AND target=?3",
                        params![&binding.owner, &kind, &target], |row| row.get(0),
                    ).optional().map_err(map_sql_err)?.unwrap_or(0);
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
                    let current: Option<i64> = tx
                        .query_row(
                            "SELECT rev FROM configuration WHERE owner = ?1 AND kind = ?2 AND target = ?3",
                            params![&binding.owner, &kind, &target],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(map_sql_err)?;
                    let cur_rev = current.unwrap_or(0);
                    if cur_rev as u64 != expected_rev {
                        return Err(StoreError::Conflict("stale configuration rev".into()));
                    }
                    let next_rev = cur_rev + 1;
                    if current.is_some() {
                        tx.execute(
                            "UPDATE configuration SET rev = ?1, deleted = ?2, value = ?3 WHERE owner = ?4 AND kind = ?5 AND target = ?6",
                            params![next_rev, i64::from(deleted), value_bytes, &binding.owner, &kind, &target],
                        )
                        .map_err(map_sql_err)?;
                        writes.rows_updated += 1;
                    } else {
                        tx.execute(
                            "INSERT INTO configuration(owner, kind, target, rev, deleted, value) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                            params![&binding.owner, &kind, &target, next_rev, i64::from(deleted), value_bytes],
                        )
                        .map_err(map_sql_err)?;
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
                    let current: Option<i64> = tx
                        .query_row(
                            "SELECT rev FROM teamworks WHERE owner = ?1 AND team = ?2",
                            params![&entry.owner, &entry.team_id],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(map_sql_err)?;
                    let cur_rev = current.unwrap_or(0);
                    if cur_rev as u64 != expected_rev {
                        return Err(StoreError::Conflict("stale teamwork rev".into()));
                    }
                    let next_rev = cur_rev + 1;
                    if current.is_some() {
                        tx.execute(
                            "UPDATE teamworks SET team_session = ?1, project = ?2, rev = ?3, name = ?4, description = ?5, members = ?6, updated = ?7 WHERE owner = ?8 AND team = ?9",
                            params![
                                &entry.team_session_id, &entry.project_id, next_rev, &entry.name,
                                &entry.description, &entry.members_bytes, entry.updated_ms as i64,
                                &entry.owner, &entry.team_id,
                            ],
                        )
                        .map_err(map_sql_err)?;
                        writes.rows_updated += 1;
                    } else {
                        tx.execute(
                            "INSERT INTO teamworks(owner, team, team_session, project, rev, name, description, members, created, updated) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                            params![
                                &entry.owner, &entry.team_id, &entry.team_session_id, &entry.project_id,
                                next_rev, &entry.name, &entry.description, &entry.members_bytes,
                                entry.created_ms as i64, entry.updated_ms as i64,
                            ],
                        )
                        .map_err(map_sql_err)?;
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
                    let created = apply_library_create_tx(
                        tx,
                        entry,
                        bytes.as_deref(),
                        max_user_entries,
                        max_user_bytes,
                        session_mount.as_deref(),
                        project_mount.as_deref(),
                        cap,
                        &mut writes,
                    )?;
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
                    let updated = apply_library_cas_tx(
                        tx,
                        entry,
                        bytes.as_deref(),
                        quota_limit_bytes,
                        &expected_revision,
                        cap,
                        &mut writes,
                    )?;
                    let rev_n = library_revision_number(&updated.revision);
                    OwnerReceipt {
                        object_id: updated.object_id,
                        committed_rev: rev_n,
                        outcome: "updated".into(),
                        payload: OwnerOutcomePayload::None,
                    }
                }
                OwnerMutation::LibraryDelete { object_id } => {
                    let cur: Option<i64> = tx
                        .query_row(
                            "SELECT logical_bytes FROM library_objects WHERE owner = ?1 AND object_id = ?2",
                            params![&binding.owner, &object_id],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(map_sql_err)?;
                    let Some(old_bytes) = cur else {
                        return Err(StoreError::NotFound("library reference not found".into()));
                    };
                    tx.execute(
                        "DELETE FROM library_mounts WHERE owner = ?1 AND object_id = ?2",
                        params![&binding.owner, &object_id],
                    ).map_err(map_sql_err)?;
                    tx.execute(
                        "DELETE FROM library_objects WHERE owner = ?1 AND object_id = ?2",
                        params![&binding.owner, &object_id],
                    ).map_err(map_sql_err)?;
                    tx.execute(
                        "UPDATE owners SET library_bytes = MAX(0, library_bytes - ?1), rev = rev + 1 WHERE owner = ?2",
                        params![old_bytes, &binding.owner],
                    ).map_err(map_sql_err)?;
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
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM library_objects WHERE owner = ?1 AND object_id = ?2)",
                            params![&binding.owner, &object_id],
                            |r| r.get(0),
                        )
                        .map_err(map_sql_err)?;
                    if !exists {
                        return Err(StoreError::NotFound("library reference not found".into()));
                    }
                    if mount && target_kind == "session" {
                        require_live_session_tx(tx, &binding.owner, &target_id, true)?;
                    }
                    if mount {
                        let n = tx.execute(
                            "INSERT INTO library_mounts(owner, object_id, target_kind, target_id) VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
                            params![&binding.owner, &object_id, &target_kind, &target_id],
                        ).map_err(map_sql_err)?;
                        writes.rows_inserted += n as u64;
                    } else {
                        let n = tx.execute(
                            "DELETE FROM library_mounts WHERE owner = ?1 AND object_id = ?2 AND target_kind = ?3 AND target_id = ?4",
                            params![&binding.owner, &object_id, &target_kind, &target_id],
                        ).map_err(map_sql_err)?;
                        writes.rows_deleted += n as u64;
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
                    let row: Option<(String, Vec<u8>, i64)> = tx
                        .query_row(
                            "SELECT team_session, members, rev FROM teamworks WHERE owner = ?1 AND team = ?2",
                            params![&binding.owner, &team_id],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                        )
                        .optional()
                        .map_err(map_sql_err)?;
                    let Some((team_session, members_bytes, rev)) = row else {
                        return Err(StoreError::NotFound("teamwork not found".into()));
                    };
                    let payload = prepare_teamwork_cleanup(
                        team_session, rev as u64, expected_rev, &members_bytes, speakers.as_ref(),
                    )?;
                    let n = tx.execute(
                        "DELETE FROM teamworks WHERE owner = ?1 AND team = ?2",
                        params![&binding.owner, &team_id],
                    ).map_err(map_sql_err)?;
                    writes.rows_deleted += n as u64;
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
                            .query_row(
                                "SELECT EXISTS(SELECT 1 FROM library_objects WHERE owner = ?1 AND object_id = ?2)",
                                params![&binding.owner, rid],
                                |r| r.get(0),
                            )
                            .map_err(map_sql_err)?;
                        if !exists {
                            return Err(StoreError::NotFound(format!("library reference {rid} not found")));
                        }
                    }
                    let existing: Vec<String> = {
                        let mut stmt = tx
                            .prepare("SELECT object_id FROM library_mounts WHERE owner = ?1 AND target_kind = 'project' AND target_id = ?2")
                            .map_err(map_sql_err)?;
                        stmt.query_map(params![&binding.owner, &project_id], |r| r.get::<_, String>(0))
                            .map_err(map_sql_err)?
                            .collect::<Result<Vec<_>, _>>()
                            .map_err(map_sql_err)?
                    };
                    for rid in existing {
                        if !desired.contains(&rid) {
                            let n = tx.execute(
                                "DELETE FROM library_mounts WHERE owner = ?1 AND object_id = ?2 AND target_kind = 'project' AND target_id = ?3",
                                params![&binding.owner, &rid, &project_id],
                            ).map_err(map_sql_err)?;
                            writes.rows_deleted += n as u64;
                        }
                    }
                    for rid in desired {
                        let n = tx.execute(
                            "INSERT INTO library_mounts(owner, object_id, target_kind, target_id) VALUES (?1, ?2, 'project', ?3) ON CONFLICT DO NOTHING",
                            params![&binding.owner, &rid, &project_id],
                        ).map_err(map_sql_err)?;
                        writes.rows_inserted += n as u64;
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
            tx.execute(
                "INSERT INTO operations(owner, sid, op, subject, method, input, phase, rev, result, error_code, created, updated, settled_commit, target_kind, owner_receipt) VALUES (?1, NULL, ?2, ?3, ?4, ?5, 'succeeded', 1, NULL, NULL, ?6, ?6, NULL, ?7, ?8)",
                params![
                    &binding.owner, &binding.op_id, &binding.subject, &binding.method,
                    binding.input_hash.as_bytes().as_slice(), now_ms as i64, target_kind_s, receipt_bytes,
                ],
            )
            .map_err(map_sql_err)?;
            writes.rows_inserted += 1;
            Ok(CommitOutcome {
                value: receipt,
                replayed: false,
                writes,
            })
        })
        .await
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
        let key = key.clone();
        self.run_write(move |tx| {
            let row: Option<(i64, Option<i64>)> = tx
                .query_row(
                    "SELECT seq, dashboard_through FROM streams WHERE owner = ?1 AND sid = ?2 AND kind = 'usage' AND ledger = ?3",
                    params![&key.owner, &key.session_id, &key.ledger],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(map_sql_err)?;
            let (seq, cur_opt) = row.ok_or_else(|| StoreError::NotFound("usage stream absent".into()))?;
            let cur = cur_opt.map(|v| v as u64);
            check_dashboard_watermark(cur, expected_through, next_through, seq as u64)?;
            let start_seq = expected_through.unwrap_or(0);
            let mut window_events = Vec::new();
            if next_through > start_seq {
                let mut stmt = tx
                    .prepare_cached(
                        "SELECT seq, origin, metrics FROM stream_events WHERE owner = ?1 AND sid = ?2 AND kind = 'usage' AND ledger = ?3 AND seq > ?4 AND seq <= ?5 ORDER BY seq ASC",
                    )
                    .map_err(map_sql_err)?;
                let mut q = stmt
                    .query(params![&key.owner, &key.session_id, &key.ledger, start_seq as i64, next_through as i64])
                    .map_err(map_sql_err)?;
                while let Some(r) = q.next().map_err(map_sql_err)? {
                    window_events.push(UsageWindowEvent {
                        seq: r.get::<_, i64>(0).map_err(map_sql_err)? as u64,
                        origin: r.get(1).map_err(map_sql_err)?,
                        metrics_bytes: r.get(2).map_err(map_sql_err)?,
                    });
                }
            } else {
                let wanted: std::collections::BTreeSet<String> =
                    rows.iter().map(|r| r.origin.clone()).collect();
                let mut stmt = tx
                    .prepare_cached(
                        "SELECT seq, origin, metrics FROM stream_events WHERE owner = ?1 AND sid = ?2 AND kind = 'usage' AND ledger = ?3 AND seq <= ?4 AND origin = ?5",
                    )
                    .map_err(map_sql_err)?;
                for origin in wanted {
                    if let Some((s_seq, o, m)) = stmt
                        .query_row(
                            params![&key.owner, &key.session_id, &key.ledger, next_through as i64, &origin],
                            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<Vec<u8>>>(2)?)),
                        )
                        .optional()
                        .map_err(map_sql_err)?
                    {
                        window_events.push(UsageWindowEvent {
                            seq: s_seq as u64,
                            origin: o,
                            metrics_bytes: m,
                        });
                    }
                }
            }
            let plan = plan_dashboard_projection(
                &key,
                expected_through,
                next_through,
                &window_events,
                rows,
            )?;
            let hashed_owner = plan.hashed_owner;
            let replay_only = plan.replay_only;
            let cleanup_both = plan.cleanup_both;
            let dash_owner = plan.dash_owner;
            let mut inserted = 0u64;
            {
                let mut check_stmt = tx
                    .prepare_cached(
                        "SELECT input FROM dashboard_events WHERE owner = ?1 AND source = ?2 AND origin = ?3",
                    )
                    .map_err(map_sql_err)?;
                let mut insert_stmt = tx
                    .prepare_cached(DASHBOARD_INSERT_EVENT)
                    .map_err(map_sql_err)?;
                for row in plan.rows {
                    let existing = check_stmt
                        .query_row(params![&dash_owner, &row.source, &row.origin], |r| {
                            r.get::<_, Vec<u8>>(0)
                        })
                        .optional()
                        .map_err(map_sql_err)?;
                    if !decide_dashboard_row_insert(
                        existing.as_deref(),
                        &row,
                        replay_only,
                        cutoff_ms,
                    )? {
                        continue;
                    }
                    if inserted == 0 {
                        ensure_owner_tx(tx, &dash_owner, &mut WriteCounts::zero())?;
                    }
                    let n = insert_stmt
                        .execute(params![
                            &dash_owner, row.source, row.origin, row.input_hash.as_bytes().as_slice(),
                            row.occurred_ms as i64, row.session_ref, row.source_id, row.metrics_bytes,
                            row.expires_ms as i64,
                        ])
                        .map_err(map_sql_err)?;
                    inserted += n as u64;
                }
            }
            if cleanup_both {
                tx.execute(DASHBOARD_PRUNE_BOTH_OWNERS, params![&key.owner, &hashed_owner, cutoff_ms as i64])
                    .map_err(map_sql_err)?;
                tx.execute(DASHBOARD_TRIM_BOTH_OWNERS, params![&key.owner, &hashed_owner, dashboard_offset(capacity)])
                    .map_err(map_sql_err)?;
            } else {
                tx.execute(DASHBOARD_PRUNE_SINGLE_OWNER, params![&dash_owner, cutoff_ms as i64])
                    .map_err(map_sql_err)?;
                tx.execute(DASHBOARD_TRIM_SINGLE_OWNER, params![&dash_owner, dashboard_offset(capacity)])
                    .map_err(map_sql_err)?;
            }
            if cur != Some(next_through) {
                tx.execute(
                    UPDATE_DASHBOARD_WATERMARK,
                    params![next_through as i64, &key.owner, &key.session_id, &key.ledger],
                ).map_err(map_sql_err)?;
            }
            Ok(inserted)
        })
        .await
    }

    async fn list_lagging_usage_streams(&self, limit: usize) -> StoreResult<Vec<StreamKey>> {
        self.run_read(move |conn| {
            let mut stmt = conn
                .prepare_cached(LIST_LAGGING_USAGE_STREAMS)
                .map_err(map_sql_err)?;
            let mut rows = stmt.query(params![limit as i64]).map_err(map_sql_err)?;
            let mut out = Vec::new();
            while let Some(r) = rows.next().map_err(map_sql_err)? {
                let ledger: String = r.get(2).map_err(map_sql_err)?;
                if is_aggregate_usage_ledger(&ledger) {
                    continue;
                }
                out.push(StreamKey {
                    owner: r.get(0).map_err(map_sql_err)?,
                    session_id: r.get(1).map_err(map_sql_err)?,
                    kind: StreamKind::Usage,
                    ledger,
                });
                if out.len() >= limit {
                    break;
                }
            }
            Ok(out)
        })
        .await
    }
}
