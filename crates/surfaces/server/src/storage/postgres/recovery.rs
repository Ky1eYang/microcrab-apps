use super::*;
use crate::storage::recovery::RecoveryPort;
use microcrab_storage::ir::*;

pub(super) async fn state(tx:&Transaction<'_>,o:&str,sid:&str)->StoreResult<Option<MutationStateEntry>> {
 let Some(r)=tx.query_opt("SELECT rev,ledger,version_rev,generation,salt,authority FROM mutation_state WHERE owner=$1 AND sid=$2",&[&o,&sid]).await.map_err(map_pg_err)? else{return Ok(None)};
 let rev:i64=r.get(0);
 let ledger:Vec<u8>=r.get(1);
 let version_rev:i64=r.get(2);
 let generation:i64=r.get(3);
 let salt=r.get(4);
 let authority_bytes=r.get(5);
 Ok(Some(MutationStateEntry{owner:o.into(),session_id:sid.into(),rev:rev as u64,ledger:bytes_to_digest(ledger)?,version_rev:version_rev as u64,generation:generation as u64,salt,authority_bytes}))
}
#[async_trait]
impl RecoveryPort for PostgresStorageInstance {
    async fn projection_revision(&self, owner: &OwnerScope, sid: &str) -> StoreResult<Option<crate::storage::recovery::ProjectionRevision>> {
        let client = self.acquire().await?;
        let row = client.query_opt(
            "SELECT j.selected, j.rev, COALESCE(i.rev,0), COALESCE(m.rev,0), COALESCE(m.version_rev,0)
             FROM journal_heads j JOIN sessions s USING(owner,sid)
             LEFT JOIN inbox_heads i USING(owner,sid) LEFT JOIN mutation_state m USING(owner,sid)
             WHERE j.owner=$1 AND j.sid=$2 AND j.selected IS NOT NULL AND s.state IN ('creating','ready')",
            &[&owner.owner, &sid],
        ).await.map_err(map_pg_err)?;
        row.map(|r| Ok(crate::storage::recovery::ProjectionRevision {
            owner: owner.owner.clone(), selected: bytes_to_digest(r.get(0))?,
            journal: r.get::<_, i64>(1) as u64, inbox: r.get::<_, i64>(2) as u64,
            ledger: r.get::<_, i64>(3) as u64, versions: r.get::<_, i64>(4) as u64,
        })).transpose()
    }

}
