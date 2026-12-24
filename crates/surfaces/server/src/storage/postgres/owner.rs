//! PostgreSQL `OwnerStorePort` implementation.

use super::{PostgresStorageInstance, bytes_to_digest, ensure_owner_pg, map_pg_err, put_content_pg};
use async_trait::async_trait;
use crate::storage::domain::ir::*;
use crate::storage::orchestrator::quota::{
    project_library_cas_quota, verify_library_content_length,
};
use crate::storage::sql::codecs::mount_target_str;
use crate::storage::sql::queries::LIBRARY_CONTENT_LENGTH;
use microcrab_storage::ir::*;

// Use the same owner lock as quota writers. An empty mount set has no rows
// to lock, and reading it before acquiring this lock would allow a stale diff.
pub(super) async fn lock_library_owner(
    tx: &tokio_postgres::Transaction<'_>,
    owner: &str,
) -> StoreResult<bool> {
    Ok(tx
        .query_opt("SELECT 1 FROM owners WHERE owner=$1 FOR UPDATE", &[&owner])
        .await
        .map_err(map_pg_err)?
        .is_some())
}

pub(super) async fn bind_library_content_pg(
    tx: &tokio_postgres::Transaction<'_>,
    entry: &mut LibraryObjectEntry,
    bytes: Option<&[u8]>,
    cap: usize,
    writes: &mut WriteCounts,
) -> StoreResult<()> {
    if let Some(data) = bytes {
        let domain = ContentDomain::OwnerLibrary {
            owner: entry.owner.clone(),
        };
        let cref = put_content_pg(tx, &domain, data, cap, writes).await?;
        entry.digest = Some(cref.digest);
        entry.logical_bytes = cref.length;
    } else if let Some(digest) = entry.digest {
        let actual = tx
            .query_opt(
                LIBRARY_CONTENT_LENGTH,
                &[&entry.owner, &digest.as_bytes().as_slice()],
            )
            .await
            .map_err(map_pg_err)?
            .map(|row| row.get::<_, i64>(0) as u64);
        verify_library_content_length(actual, entry.logical_bytes)?;
    }
    Ok(())
}

#[async_trait]
impl OwnerStorePort for PostgresStorageInstance {
    async fn cas_configuration(
        &self,
        owner: &OwnerScope,
        kind: String,
        target: String,
        expected_rev: u64,
        deleted: bool,
        value_bytes: Option<Vec<u8>>,
    ) -> StoreResult<CommitOutcome<ConfigurationEntry>> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let mut writes = WriteCounts::zero();
        ensure_owner_pg(&tx, &owner.owner, &mut writes).await?;
        let cur = tx
            .query_opt(
                "SELECT rev FROM configuration WHERE owner=$1 AND kind=$2 AND target=$3 FOR UPDATE",
                &[&owner.owner, &kind, &target],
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
                &[&next_rev, &deleted, &val_opt, &owner.owner, &kind, &target],
            )
            .await
            .map_err(map_pg_err)?;
            writes.rows_updated += 1;
        } else {
            tx.execute(
                "INSERT INTO configuration(owner, kind, target, rev, deleted, value) VALUES ($1,$2,$3,$4,$5,$6)",
                &[&owner.owner, &kind, &target, &next_rev, &deleted, &val_opt],
            )
            .await
            .map_err(map_pg_err)?;
            writes.rows_inserted += 1;
        }
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: ConfigurationEntry {
                owner: owner.owner.clone(),
                kind,
                target,
                rev: next_rev as u64,
                deleted,
                value_bytes,
            },
            replayed: false,
            writes,
        })
    }

    async fn get_configuration(
        &self,
        owner: &OwnerScope,
        kind: &str,
        target: &str,
    ) -> StoreResult<Option<ConfigurationEntry>> {
        let client = self.acquire().await?;
        let row = client
            .query_opt(
                "SELECT rev, deleted, value FROM configuration WHERE owner=$1 AND kind=$2 AND target=$3",
                &[&owner.owner, &kind, &target],
            )
            .await
            .map_err(map_pg_err)?;
        Ok(row.map(|r| ConfigurationEntry {
            owner: owner.owner.clone(),
            kind: kind.to_owned(),
            target: target.to_owned(),
            rev: r.get::<_, i64>(0) as u64,
            deleted: r.get(1),
            value_bytes: r.get(2),
        }))
    }

    async fn put_teamwork(
        &self,
        mut entry: TeamworkEntry,
        expected_rev: u64,
    ) -> StoreResult<CommitOutcome<TeamworkEntry>> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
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
        entry.rev = (cur_rev + 1) as u64;
        let rev_i = entry.rev as i64;
        let mb: &[u8] = &entry.members_bytes;
        let cr_i = entry.created_ms as i64;
        let up_i = entry.updated_ms as i64;
        let mut writes = WriteCounts::zero();
        if cur.is_some() {
            tx.execute(
                "UPDATE teamworks SET team_session=$1, project=$2, rev=$3, name=$4, description=$5, members=$6, updated=$7 WHERE owner=$8 AND team=$9",
                &[&entry.team_session_id, &entry.project_id, &rev_i, &entry.name, &entry.description, &mb, &up_i, &entry.owner, &entry.team_id],
            )
            .await
            .map_err(map_pg_err)?;
            writes.rows_updated += 1;
        } else {
            tx.execute(
                "INSERT INTO teamworks(owner, team, team_session, project, rev, name, description, members, created, updated) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
                &[&entry.owner, &entry.team_id, &entry.team_session_id, &entry.project_id, &rev_i, &entry.name, &entry.description, &mb, &cr_i, &up_i],
            )
            .await
            .map_err(map_pg_err)?;
            writes.rows_inserted += 1;
        }
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: entry,
            replayed: false,
            writes,
        })
    }

    async fn get_teamwork(
        &self,
        owner: &OwnerScope,
        team_id: &str,
    ) -> StoreResult<Option<TeamworkEntry>> {
        let client = self.acquire().await?;
        let row = client
            .query_opt(
                "SELECT team_session, project, rev, name, description, members, created, updated FROM teamworks WHERE owner=$1 AND team=$2",
                &[&owner.owner, &team_id],
            )
            .await
            .map_err(map_pg_err)?;
        Ok(row.map(|r| TeamworkEntry {
            owner: owner.owner.clone(),
            team_id: team_id.to_owned(),
            team_session_id: r.get(0),
            project_id: r.get(1),
            rev: r.get::<_, i64>(2) as u64,
            name: r.get(3),
            description: r.get(4),
            members_bytes: r.get(5),
            created_ms: r.get::<_, i64>(6) as u64,
            updated_ms: r.get::<_, i64>(7) as u64,
        }))
    }

    async fn put_library_object(
        &self,
        mut entry: LibraryObjectEntry,
        bytes: Option<&[u8]>,
        quota_limit_bytes: u64,
    ) -> StoreResult<CommitOutcome<LibraryObjectEntry>> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let mut writes = WriteCounts::zero();
        ensure_owner_pg(&tx, &entry.owner, &mut writes).await?;
        let used: i64 = tx
            .query_one("SELECT library_bytes FROM owners WHERE owner=$1 FOR UPDATE", &[&entry.owner])
            .await
            .map_err(map_pg_err)?
            .get(0);
        let old = tx
            .query_opt(
                "SELECT logical_bytes FROM library_objects WHERE owner=$1 AND object_id=$2",
                &[&entry.owner, &entry.object_id],
            )
            .await
            .map_err(map_pg_err)?;
        let old_bytes = old.as_ref().map_or(0, |r| r.get::<_, i64>(0)) as u64;
        let new_bytes = bytes.map_or(entry.logical_bytes, |b| b.len() as u64);
        let projected =
            project_library_cas_quota(used as u64, old_bytes, new_bytes, quota_limit_bytes)?;
        bind_library_content_pg(&tx, &mut entry, bytes, self.frame_cap(), &mut writes).await?;
        let proj_i = projected as i64;
        tx.execute(
            "UPDATE owners SET library_bytes=$1, rev=rev+1 WHERE owner=$2",
            &[&proj_i, &entry.owner],
        )
        .await
        .map_err(map_pg_err)?;
        writes.rows_updated += 1;
        let d_opt: Option<&[u8]> = entry.digest.as_ref().map(|d| d.as_bytes().as_slice());
        let lb_i = entry.logical_bytes as i64;
        let md: &[u8] = &entry.metadata_bytes;
        let cr_i = entry.created_ms as i64;
        let up_i = entry.updated_ms as i64;
        if old.is_some() {
            tx.execute(
                "UPDATE library_objects SET revision=$1, digest=$2, title=$3, media_type=$4, logical_bytes=$5, metadata=$6, updated=$7 WHERE owner=$8 AND object_id=$9",
                &[&entry.revision, &d_opt, &entry.title, &entry.media_type, &lb_i, &md, &up_i, &entry.owner, &entry.object_id],
            )
            .await
            .map_err(map_pg_err)?;
            writes.rows_updated += 1;
        } else {
            tx.execute(
                "INSERT INTO library_objects(owner, object_id, revision, scope, digest, title, media_type, logical_bytes, metadata, created, updated) VALUES ($1,$2,$3,'',$4,$5,$6,$7,$8,$9,$10)",
                &[&entry.owner, &entry.object_id, &entry.revision, &d_opt, &entry.title, &entry.media_type, &lb_i, &md, &cr_i, &up_i],
            )
            .await
            .map_err(map_pg_err)?;
            writes.rows_inserted += 1;
        }
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: entry,
            replayed: false,
            writes,
        })
    }

    async fn get_library_object(
        &self,
        owner: &OwnerScope,
        object_id: &str,
    ) -> StoreResult<Option<LibraryObjectEntry>> {
        let client = self.acquire().await?;
        let row = client
            .query_opt(
                "SELECT revision, digest, title, media_type, logical_bytes, metadata, created, updated FROM library_objects WHERE owner=$1 AND object_id=$2",
                &[&owner.owner, &object_id],
            )
            .await
            .map_err(map_pg_err)?;
        let Some(r) = row else {
            return Ok(None);
        };
        let d: Option<Vec<u8>> = r.get(1);
        Ok(Some(LibraryObjectEntry {
            owner: owner.owner.clone(),
            object_id: object_id.to_owned(),
            revision: r.get(0),
            digest: d.map(bytes_to_digest).transpose()?,
            title: r.get(2),
            media_type: r.get(3),
            logical_bytes: r.get::<_, i64>(4) as u64,
            metadata_bytes: r.get(5),
            created_ms: r.get::<_, i64>(6) as u64,
            updated_ms: r.get::<_, i64>(7) as u64,
        }))
    }

    async fn delete_library_object(
        &self,
        owner: &OwnerScope,
        object_id: &str,
    ) -> StoreResult<CommitOutcome<bool>> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let missing = CommitOutcome {
            value: false,
            replayed: true,
            writes: WriteCounts::zero(),
        };
        // Serialize with puts, CAS updates and operation-bound deletes before
        // touching mounts. A missing owner must stay a zero-write replay.
        if !lock_library_owner(&tx, &owner.owner).await? {
            return Ok(missing);
        }
        tx.execute(
            "DELETE FROM library_mounts WHERE owner=$1 AND object_id=$2",
            &[&owner.owner, &object_id],
        )
        .await
        .map_err(map_pg_err)?;
        let Some(deleted) = tx
            .query_opt(
                "DELETE FROM library_objects WHERE owner=$1 AND object_id=$2 RETURNING logical_bytes",
                &[&owner.owner, &object_id],
            )
            .await
            .map_err(map_pg_err)?
        else {
            return Ok(missing);
        };
        let lb: i64 = deleted.get(0);
        tx.execute(
            "UPDATE owners SET library_bytes=GREATEST(0, library_bytes - $1), rev=rev+1 WHERE owner=$2",
            &[&lb, &owner.owner],
        )
        .await
        .map_err(map_pg_err)?;
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: true,
            replayed: false,
            writes: WriteCounts {
                rows_deleted: 1,
                rows_updated: 1,
                ..WriteCounts::zero()
            },
        })
    }

    async fn mount_library(
        &self,
        mount: LibraryMountEntry,
    ) -> StoreResult<CommitOutcome<LibraryMountEntry>> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        if !lock_library_owner(&tx, &mount.owner).await? {
            return Err(StoreError::NotFound("library reference not found".into()));
        }
        if tx.query_opt(
            "SELECT 1 FROM library_objects WHERE owner = $1 AND object_id = $2",
            &[&mount.owner, &mount.object_id],
        ).await.map_err(map_pg_err)?.is_none() {
            return Err(StoreError::NotFound("library reference not found".into()));
        }
        if mount.target_kind == MountTargetKind::Session {
            super::require_live_session_pg(&tx, &mount.owner, &mount.target_id, true).await?;
        }
        let inserted = tx
            .execute(
                "INSERT INTO library_mounts(owner, target_kind, target_id, object_id) VALUES ($1,$2,$3,$4) ON CONFLICT (owner, target_kind, target_id, object_id) DO NOTHING",
                &[&mount.owner, &mount_target_str(mount.target_kind), &mount.target_id, &mount.object_id],
            )
            .await
            .map_err(map_pg_err)?;
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: mount,
            replayed: inserted == 0,
            writes: WriteCounts {
                rows_inserted: inserted,
                ..WriteCounts::zero()
            },
        })
    }

    async fn unmount_library(
        &self,
        owner: &OwnerScope,
        target_kind: MountTargetKind,
        target_id: &str,
        object_id: &str,
    ) -> StoreResult<CommitOutcome<bool>> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        if !lock_library_owner(&tx, &owner.owner).await? {
            return Ok(CommitOutcome {
                value: false,
                replayed: true,
                writes: WriteCounts::zero(),
            });
        }
        let deleted = tx
            .execute(
                "DELETE FROM library_mounts WHERE owner=$1 AND target_kind=$2 AND target_id=$3 AND object_id=$4",
                &[&owner.owner, &mount_target_str(target_kind), &target_id, &object_id],
            )
            .await
            .map_err(map_pg_err)?;
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: deleted > 0,
            replayed: deleted == 0,
            writes: WriteCounts {
                rows_deleted: deleted,
                ..WriteCounts::zero()
            },
        })
    }

    async fn owner_library_bytes(&self, owner: &OwnerScope) -> StoreResult<u64> {
        let client = self.acquire().await?;
        let row = client
            .query_opt("SELECT library_bytes FROM owners WHERE owner=$1", &[&owner.owner])
            .await
            .map_err(map_pg_err)?;
        Ok(row.map_or(0, |r| r.get::<_, i64>(0) as u64))
    }
}
