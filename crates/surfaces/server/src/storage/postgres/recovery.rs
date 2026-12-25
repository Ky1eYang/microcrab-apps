use super::*;
use crate::storage::recovery::RecoveryPort;
use crate::storage::sql::queries::{SELECT_MUTATION_STATE, SELECT_PROJECTION_REVISION};
use crate::storage::sql::rows::{mutation_state_from_row, projection_revision_from_row};
use microcrab_storage::ir::*;

pub(super) async fn state(
    tx: &Transaction<'_>,
    o: &str,
    sid: &str,
) -> StoreResult<Option<MutationStateEntry>> {
    let Some(r) = tx
        .query_opt(SELECT_MUTATION_STATE, &[&o, &sid])
        .await
        .map_err(map_pg_err)?
    else {
        return Ok(None);
    };
    Ok(Some(mutation_state_from_row(
        o.into(),
        sid.into(),
        r.get(0),
        r.get(1),
        r.get(2),
        r.get(3),
        r.get(4),
        r.get(5),
    )?))
}
#[async_trait]
impl RecoveryPort for PostgresStorageInstance {
    async fn projection_revision(
        &self,
        owner: &OwnerScope,
        sid: &str,
    ) -> StoreResult<Option<crate::storage::recovery::ProjectionRevision>> {
        let client = self.acquire().await?;
        let row = client
            .query_opt(SELECT_PROJECTION_REVISION, &[&owner.owner, &sid])
            .await
            .map_err(map_pg_err)?;
        row.map(|r| {
            projection_revision_from_row(
                owner.owner.clone(),
                r.get(0),
                r.get::<_, i64>(1) as u64,
                r.get::<_, i64>(2) as u64,
                r.get::<_, i64>(3) as u64,
                r.get::<_, i64>(4) as u64,
            )
        })
        .transpose()
    }
}
