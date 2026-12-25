use super::*;
use crate::storage::recovery::RecoveryPort;
use microcrab_storage::ir::*;

pub(super) fn state(tx:&Transaction<'_>,o:&str,sid:&str)->StoreResult<Option<MutationStateEntry>> {
 let Some((rev,ledger,version_rev,generation,salt,authority_bytes))=tx.query_row("SELECT rev,ledger,version_rev,generation,salt,authority FROM mutation_state WHERE owner=?1 AND sid=?2",params![o,sid],|r| Ok((r.get::<_,i64>(0)?,r.get::<_,Vec<u8>>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?,r.get(4)?,r.get(5)?))).optional().map_err(map_sql_err)? else{return Ok(None)};
 Ok(Some(MutationStateEntry{owner:o.into(),session_id:sid.into(),rev:rev as u64,ledger:blob_to_digest(ledger)?,version_rev:version_rev as u64,generation:generation as u64,salt,authority_bytes}))
}
#[async_trait]
impl RecoveryPort for SqliteStorageInstance {
    async fn projection_revision(&self, owner: &OwnerScope, sid: &str) -> StoreResult<Option<crate::storage::recovery::ProjectionRevision>> {
        let owner = owner.owner.clone();
        let sid = sid.to_owned();
        self.run_read(move |conn| {
            let row = conn.query_row(
                "SELECT j.selected, j.rev, COALESCE(i.rev,0), COALESCE(m.rev,0), COALESCE(m.version_rev,0)
                 FROM journal_heads j JOIN sessions s USING(owner,sid)
                 LEFT JOIN inbox_heads i USING(owner,sid) LEFT JOIN mutation_state m USING(owner,sid)
                 WHERE j.owner=?1 AND j.sid=?2 AND j.selected IS NOT NULL AND s.state IN ('creating','ready')",
                params![owner, sid],
                |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, u64>(1)?, r.get::<_, u64>(2)?, r.get::<_, u64>(3)?, r.get::<_, u64>(4)?)),
            ).optional().map_err(map_sql_err)?;
            row.map(|(bytes, journal, inbox, ledger, versions)| Ok(crate::storage::recovery::ProjectionRevision {
                owner, selected: blob_to_digest(bytes)?, journal, inbox, ledger, versions,
            })).transpose()
        }).await
    }

}
