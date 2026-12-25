//! SQLite `OwnerStorePort` implementation (`configuration`, `teamworks`, `library_*`).

use super::{SqliteStorageInstance, ensure_owner_tx, map_sql_err, put_content_tx};
use crate::storage::domain::configuration::ConfigurationEntry;
use crate::storage::domain::library::{LibraryMountEntry, LibraryObjectEntry, MountTargetKind};
use crate::storage::domain::ports::OwnerStorePort;
use crate::storage::domain::teamwork::TeamworkEntry;
use crate::storage::orchestrator::quota::{
    project_library_cas_quota, verify_library_content_length,
};
use crate::storage::sql::codecs::mount_target_str;
use crate::storage::sql::queries::{
    DELETE_LIBRARY_MOUNT, DELETE_LIBRARY_MOUNTS_BY_OBJECT, INSERT_CONFIGURATION, INSERT_TEAMWORK,
    LIBRARY_CONTENT_LENGTH, LIBRARY_INSERT_OBJECT, OWNER_UPDATE_LIBRARY_BYTES,
    SELECT_CONFIGURATION, SELECT_CONFIGURATION_REV, SELECT_LIBRARY_OBJECT,
    SELECT_LIBRARY_OBJECT_BYTES, SELECT_OWNER_LIBRARY_BYTES, SELECT_TEAMWORK, SELECT_TEAMWORK_REV,
    UPDATE_CONFIGURATION, UPDATE_LIBRARY_OBJECT, UPDATE_TEAMWORK,
};
use crate::storage::sql::rows::{library_object_from_row, teamwork_entry_from_row};
use async_trait::async_trait;
use microcrab_storage::ir::*;
use rusqlite::{OptionalExtension, params};

pub(super) fn bind_library_content_tx(
    tx: &rusqlite::Transaction<'_>,
    entry: &mut LibraryObjectEntry,
    bytes: Option<&[u8]>,
    cap: usize,
    writes: &mut WriteCounts,
) -> StoreResult<()> {
    if let Some(data) = bytes {
        let domain = ContentDomain::OwnerLibrary {
            owner: entry.owner.clone(),
        };
        let cref = put_content_tx(tx, &domain, data, cap, writes)?;
        entry.digest = Some(cref.digest);
        entry.logical_bytes = cref.length;
    } else if let Some(digest) = entry.digest {
        let actual = tx
            .query_row(
                LIBRARY_CONTENT_LENGTH,
                params![&entry.owner, digest.as_bytes().as_slice()],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(map_sql_err)?
            .map(|len| len as u64);
        verify_library_content_length(actual, entry.logical_bytes)?;
    }
    Ok(())
}

#[async_trait]
impl OwnerStorePort for SqliteStorageInstance {
    async fn cas_configuration(
        &self,
        owner: &OwnerScope,
        kind: String,
        target: String,
        expected_rev: u64,
        deleted: bool,
        value_bytes: Option<Vec<u8>>,
    ) -> StoreResult<CommitOutcome<ConfigurationEntry>> {
        validate_id("kind", &kind)?;
        validate_id("target", &target)?;
        let owner = owner.owner.clone();
        self.run_write(move |tx| {
            let mut writes = WriteCounts::zero();
            ensure_owner_tx(tx, &owner, &mut writes)?;
            let current: Option<i64> = tx
                .query_row(
                    SELECT_CONFIGURATION_REV,
                    params![owner, kind, target],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sql_err)?;
            let cur_rev = current.unwrap_or(0);
            if cur_rev as u64 != expected_rev {
                return Err(StoreError::Conflict(format!(
                    "stale configuration rev: expected {expected_rev}, actual {cur_rev}"
                )));
            }
            let next_rev = cur_rev + 1;
            if current.is_some() {
                tx.execute(
                    UPDATE_CONFIGURATION,
                    params![
                        next_rev,
                        i64::from(deleted),
                        value_bytes,
                        owner,
                        kind,
                        target
                    ],
                )
                .map_err(map_sql_err)?;
                writes.rows_updated += 1;
            } else {
                tx.execute(
                    INSERT_CONFIGURATION,
                    params![
                        owner,
                        kind,
                        target,
                        next_rev,
                        i64::from(deleted),
                        value_bytes
                    ],
                )
                .map_err(map_sql_err)?;
                writes.rows_inserted += 1;
            }
            Ok(CommitOutcome {
                value: ConfigurationEntry {
                    owner,
                    kind,
                    target,
                    rev: next_rev as u64,
                    deleted,
                    value_bytes,
                },
                replayed: false,
                writes,
            })
        })
        .await
    }

    async fn get_configuration(
        &self,
        owner: &OwnerScope,
        kind: &str,
        target: &str,
    ) -> StoreResult<Option<ConfigurationEntry>> {
        let owner = owner.owner.clone();
        let kind = kind.to_owned();
        let target = target.to_owned();
        self.run_read(move |conn| {
            let row = conn
                .query_row(SELECT_CONFIGURATION, params![owner, kind, target], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Option<Vec<u8>>>(2)?,
                    ))
                })
                .optional()
                .map_err(map_sql_err)?;
            Ok(row.map(|(rev, deleted, value_bytes)| ConfigurationEntry {
                owner,
                kind,
                target,
                rev: rev as u64,
                deleted: deleted != 0,
                value_bytes,
            }))
        })
        .await
    }

    async fn put_teamwork(
        &self,
        mut entry: TeamworkEntry,
        expected_rev: u64,
    ) -> StoreResult<CommitOutcome<TeamworkEntry>> {
        validate_id("owner", &entry.owner)?;
        validate_id("team_id", &entry.team_id)?;
        self.run_write(move |tx| {
            let current: Option<i64> = tx
                .query_row(
                    SELECT_TEAMWORK_REV,
                    params![entry.owner, entry.team_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sql_err)?;
            let cur_rev = current.unwrap_or(0);
            if cur_rev as u64 != expected_rev {
                return Err(StoreError::Conflict(format!(
                    "stale teamwork rev: expected {expected_rev}, actual {cur_rev}"
                )));
            }
            entry.rev = (cur_rev + 1) as u64;
            let mut writes = WriteCounts::zero();
            if current.is_some() {
                tx.execute(
                    UPDATE_TEAMWORK,
                    params![
                        entry.team_session_id,
                        entry.project_id,
                        entry.rev as i64,
                        entry.name,
                        entry.description,
                        entry.members_bytes,
                        entry.updated_ms as i64,
                        entry.owner,
                        entry.team_id,
                    ],
                )
                .map_err(map_sql_err)?;
                writes.rows_updated += 1;
            } else {
                tx.execute(
                    INSERT_TEAMWORK,
                    params![
                        entry.owner,
                        entry.team_id,
                        entry.team_session_id,
                        entry.project_id,
                        entry.rev as i64,
                        entry.name,
                        entry.description,
                        entry.members_bytes,
                        entry.created_ms as i64,
                        entry.updated_ms as i64,
                    ],
                )
                .map_err(map_sql_err)?;
                writes.rows_inserted += 1;
            }
            Ok(CommitOutcome {
                value: entry,
                replayed: false,
                writes,
            })
        })
        .await
    }

    async fn get_teamwork(
        &self,
        owner: &OwnerScope,
        team_id: &str,
    ) -> StoreResult<Option<TeamworkEntry>> {
        let owner = owner.owner.clone();
        let tid = team_id.to_owned();
        self.run_read(move |conn| {
            let row = conn
                .query_row(SELECT_TEAMWORK, params![owner, tid], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Vec<u8>>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, i64>(7)?,
                    ))
                })
                .optional()
                .map_err(map_sql_err)?;
            Ok(row.map(
                |(
                    team_session_id,
                    project_id,
                    rev,
                    name,
                    description,
                    members_bytes,
                    created_ms,
                    updated_ms,
                )| {
                    teamwork_entry_from_row(
                        owner,
                        tid,
                        team_session_id,
                        project_id,
                        rev,
                        name,
                        description,
                        members_bytes,
                        created_ms,
                        updated_ms,
                    )
                },
            ))
        })
        .await
    }

    async fn put_library_object(
        &self,
        mut entry: LibraryObjectEntry,
        bytes: Option<&[u8]>,
        quota_limit_bytes: u64,
    ) -> StoreResult<CommitOutcome<LibraryObjectEntry>> {
        validate_id("owner", &entry.owner)?;
        validate_id("object_id", &entry.object_id)?;
        let raw = bytes.map(|b| b.to_vec());
        let cap = self.frame_cap();
        self.run_write(move |tx| {
            let mut writes = WriteCounts::zero();
            ensure_owner_tx(tx, &entry.owner, &mut writes)?;
            let used: i64 = tx
                .query_row(SELECT_OWNER_LIBRARY_BYTES, params![entry.owner], |r| {
                    r.get(0)
                })
                .map_err(map_sql_err)?;
            let old_bytes: Option<i64> = tx
                .query_row(
                    SELECT_LIBRARY_OBJECT_BYTES,
                    params![entry.owner, entry.object_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sql_err)?;
            let new_bytes = raw.as_ref().map_or(entry.logical_bytes, |b| b.len() as u64);
            let projected = project_library_cas_quota(
                used as u64,
                old_bytes.unwrap_or(0) as u64,
                new_bytes,
                quota_limit_bytes,
            )?;
            bind_library_content_tx(tx, &mut entry, raw.as_deref(), cap, &mut writes)?;
            tx.execute(
                OWNER_UPDATE_LIBRARY_BYTES,
                params![projected as i64, entry.owner],
            )
            .map_err(map_sql_err)?;
            writes.rows_updated += 1;
            if old_bytes.is_some() {
                tx.execute(
                    UPDATE_LIBRARY_OBJECT,
                    params![
                        entry.revision,
                        entry.digest.map(|d| d.0.to_vec()),
                        entry.title,
                        entry.media_type,
                        entry.logical_bytes as i64,
                        entry.metadata_bytes,
                        entry.updated_ms as i64,
                        entry.owner,
                        entry.object_id,
                    ],
                )
                .map_err(map_sql_err)?;
                writes.rows_updated += 1;
            } else {
                tx.execute(
                    LIBRARY_INSERT_OBJECT,
                    params![
                        entry.owner,
                        entry.object_id,
                        entry.revision,
                        entry.digest.map(|d| d.0.to_vec()),
                        entry.title,
                        entry.media_type,
                        entry.logical_bytes as i64,
                        entry.metadata_bytes,
                        entry.created_ms as i64,
                        entry.updated_ms as i64,
                    ],
                )
                .map_err(map_sql_err)?;
                writes.rows_inserted += 1;
            }
            Ok(CommitOutcome {
                value: entry,
                replayed: false,
                writes,
            })
        })
        .await
    }

    async fn get_library_object(
        &self,
        owner: &OwnerScope,
        object_id: &str,
    ) -> StoreResult<Option<LibraryObjectEntry>> {
        let owner = owner.owner.clone();
        let oid = object_id.to_owned();
        self.run_read(move |conn| {
            let row = conn
                .query_row(SELECT_LIBRARY_OBJECT, params![owner, oid], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<Vec<u8>>>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, Vec<u8>>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, i64>(7)?,
                    ))
                })
                .optional()
                .map_err(map_sql_err)?;
            let Some((
                revision,
                digest,
                title,
                media_type,
                logical_bytes,
                metadata_bytes,
                created_ms,
                updated_ms,
            )) = row
            else {
                return Ok(None);
            };
            Ok(Some(library_object_from_row(
                owner,
                oid,
                revision,
                digest,
                title,
                media_type,
                logical_bytes,
                metadata_bytes,
                created_ms,
                updated_ms,
            )?))
        })
        .await
    }

    async fn delete_library_object(
        &self,
        owner: &OwnerScope,
        object_id: &str,
    ) -> StoreResult<CommitOutcome<bool>> {
        let owner = owner.owner.clone();
        let oid = object_id.to_owned();
        self.run_write(move |tx| {
            let old_bytes: Option<i64> = tx
                .query_row(
                    SELECT_LIBRARY_OBJECT_BYTES,
                    params![owner, oid],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sql_err)?;
            let Some(lb) = old_bytes else {
                return Ok(CommitOutcome {
                    value: false,
                    replayed: true,
                    writes: WriteCounts::zero(),
                });
            };
            tx.execute(
                DELETE_LIBRARY_MOUNTS_BY_OBJECT,
                params![owner, oid],
            )
            .map_err(map_sql_err)?;
            tx.execute(
                "DELETE FROM library_objects WHERE owner = ?1 AND object_id = ?2",
                params![owner, oid],
            )
            .map_err(map_sql_err)?;
            tx.execute(
                "UPDATE owners SET library_bytes = MAX(0, library_bytes - ?1), rev = rev + 1 WHERE owner = ?2",
                params![lb, owner],
            )
            .map_err(map_sql_err)?;
            Ok(CommitOutcome {
                value: true,
                replayed: false,
                writes: WriteCounts {
                    rows_deleted: 1,
                    rows_updated: 1,
                    ..WriteCounts::zero()
                },
            })
        })
        .await
    }

    async fn mount_library(
        &self,
        mount: LibraryMountEntry,
    ) -> StoreResult<CommitOutcome<LibraryMountEntry>> {
        self.run_write(move |tx| {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM library_objects WHERE owner = ?1 AND object_id = ?2)",
                params![mount.owner, mount.object_id],
                |row| row.get(0),
            ).map_err(map_sql_err)?;
            if !exists {
                return Err(StoreError::NotFound("library reference not found".into()));
            }
            if mount.target_kind == MountTargetKind::Session {
                super::require_live_session_tx(tx, &mount.owner, &mount.target_id, true)?;
            }
            let inserted = tx
                .execute(
                    "INSERT OR IGNORE INTO library_mounts(owner, target_kind, target_id, object_id) VALUES (?1, ?2, ?3, ?4)",
                    params![
                        mount.owner,
                        mount_target_str(mount.target_kind),
                        mount.target_id,
                        mount.object_id
                    ],
                )
                .map_err(map_sql_err)?;
            Ok(CommitOutcome {
                value: mount,
                replayed: inserted == 0,
                writes: WriteCounts {
                    rows_inserted: inserted as u64,
                    ..WriteCounts::zero()
                },
            })
        })
        .await
    }

    async fn unmount_library(
        &self,
        owner: &OwnerScope,
        target_kind: MountTargetKind,
        target_id: &str,
        object_id: &str,
    ) -> StoreResult<CommitOutcome<bool>> {
        let owner = owner.owner.clone();
        let tid = target_id.to_owned();
        let oid = object_id.to_owned();
        self.run_write(move |tx| {
            let deleted = tx
                .execute(
                    DELETE_LIBRARY_MOUNT,
                    params![owner, mount_target_str(target_kind), tid, oid],
                )
                .map_err(map_sql_err)?;
            Ok(CommitOutcome {
                value: deleted > 0,
                replayed: deleted == 0,
                writes: WriteCounts {
                    rows_deleted: deleted as u64,
                    ..WriteCounts::zero()
                },
            })
        })
        .await
    }

    async fn owner_library_bytes(&self, owner: &OwnerScope) -> StoreResult<u64> {
        let owner = owner.owner.clone();
        self.run_read(move |conn| {
            let bytes: Option<i64> = conn
                .query_row(SELECT_OWNER_LIBRARY_BYTES, params![owner], |r| r.get(0))
                .optional()
                .map_err(map_sql_err)?;
            Ok(bytes.unwrap_or(0) as u64)
        })
        .await
    }
}
