use super::*;
use crate::storage::recovery::RecoveryPort;
use crate::storage::sql::queries::{SELECT_MUTATION_STATE, SELECT_PROJECTION_REVISION};
use crate::storage::sql::rows::{mutation_state_from_row, projection_revision_from_row};
use microcrab_storage::ir::*;

pub(super) fn state(
    tx: &Transaction<'_>,
    o: &str,
    sid: &str,
) -> StoreResult<Option<MutationStateEntry>> {
    let Some((rev, ledger, version_rev, generation, salt, authority_bytes)) = tx
        .query_row(SELECT_MUTATION_STATE, params![o, sid], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Vec<u8>>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .optional()
        .map_err(map_sql_err)?
    else {
        return Ok(None);
    };
    Ok(Some(mutation_state_from_row(
        o.into(),
        sid.into(),
        rev,
        ledger,
        version_rev,
        generation,
        salt,
        authority_bytes,
    )?))
}
#[async_trait]
impl RecoveryPort for SqliteStorageInstance {
    async fn projection_revision(
        &self,
        owner: &OwnerScope,
        sid: &str,
    ) -> StoreResult<Option<crate::storage::recovery::ProjectionRevision>> {
        let owner = owner.owner.clone();
        let sid = sid.to_owned();
        self.run_read(move |conn| {
            let row = conn
                .query_row(SELECT_PROJECTION_REVISION, params![owner, sid], |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, i64>(1)? as u64,
                        r.get::<_, i64>(2)? as u64,
                        r.get::<_, i64>(3)? as u64,
                        r.get::<_, i64>(4)? as u64,
                    ))
                })
                .optional()
                .map_err(map_sql_err)?;
            row.map(|(bytes, journal, inbox, ledger, versions)| {
                projection_revision_from_row(owner, bytes, journal, inbox, ledger, versions)
            })
            .transpose()
        })
        .await
    }
}
