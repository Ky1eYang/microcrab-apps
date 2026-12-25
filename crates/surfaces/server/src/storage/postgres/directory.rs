//! PostgreSQL `DirectoryPort` and `ExecutionPinPort` implementations.

use super::{PostgresStorageInstance, ensure_owner_pg, map_pg_err, put_content_pg};
use crate::storage::domain::directory::{
    DirectoryPayload, DirectoryPort, OperationEntry, SessionDescriptor,
};
use crate::storage::domain::execution::{ExecutionPinEntry, ExecutionPinKind, ExecutionPinPort};
use crate::storage::domain::operations::{
    OperationPhase, OwnerReceipt, RequestBinding, TargetKind,
};
use crate::storage::orchestrator::envelopes::encode_code;
use crate::storage::sql::codecs::{
    decode_digest32, phase_str, pin_kind_str, session_state_str, target_kind_str,
};
use async_trait::async_trait;
use microcrab_storage::ir::*;
use tokio_postgres::GenericClient;

pub(super) async fn put_directory_payload_pg(
    tx: &tokio_postgres::Transaction<'_>,
    domain: &ContentDomain,
    payload: &DirectoryPayload,
    frame_cap: usize,
    writes: &mut WriteCounts,
) -> StoreResult<ContentRef> {
    for segment in &payload.segments {
        put_content_pg(tx, domain, segment, frame_cap, writes).await?;
    }
    put_content_pg(tx, domain, &payload.manifest, frame_cap, writes).await
}

async fn load_session_row<C: GenericClient>(
    c: &C,
    sid: &str,
) -> StoreResult<Option<SessionDescriptor>> {
    let row = c
        .query_opt(
            "SELECT owner, sid, root, parent, project, agent, state, rev, archived, title, pending, settings, creator, created, updated FROM sessions WHERE sid = $1",
            &[&sid],
        )
        .await
        .map_err(map_pg_err)?;
    let Some(r) = row else {
        return Ok(None);
    };
    Ok(Some(
        crate::storage::sql::rows::session_descriptor_from_row(
            r.get(0),
            r.get(2),
            r.get(1),
            r.get(3),
            r.get(4),
            r.get(5),
            &r.get::<_, String>(6),
            r.get(7),
            r.get(8),
            r.get(9),
            r.get(10),
            r.get(11),
            r.get(12),
            r.get(13),
            r.get(14),
        )?,
    ))
}

const OP_SELECT: &str = "SELECT owner, sid, op, subject, method, input, phase, rev, result, error_code, created, updated, settled_commit, target_kind, owner_receipt FROM operations";

async fn load_op_row<C: GenericClient>(c: &C, op_id: &str) -> StoreResult<Option<OperationEntry>> {
    let query = format!("{OP_SELECT} WHERE op = $1");
    c.query_opt(query.as_str(), &[&op_id])
        .await
        .map_err(map_pg_err)?
        .map(parse_op_row)
        .transpose()
}

pub(super) async fn lock_op_row(
    tx: &tokio_postgres::Transaction<'_>,
    op_id: &str,
) -> StoreResult<Option<OperationEntry>> {
    let query = format!("{OP_SELECT} WHERE op = $1 FOR UPDATE");
    tx.query_opt(query.as_str(), &[&op_id])
        .await
        .map_err(map_pg_err)?
        .map(parse_op_row)
        .transpose()
}

pub(super) async fn session_op_rows<C: GenericClient>(
    c: &C,
    owner: &OwnerScope,
    session_id: &str,
) -> StoreResult<Vec<OperationEntry>> {
    let query = format!("{OP_SELECT} WHERE owner = $1 AND sid = $2 ORDER BY created ASC, op ASC");
    c.query(query.as_str(), &[&owner.owner, &session_id])
        .await
        .map_err(map_pg_err)?
        .into_iter()
        .map(parse_op_row)
        .collect()
}

fn parse_op_row(r: tokio_postgres::Row) -> StoreResult<OperationEntry> {
    crate::storage::sql::rows::operation_entry_from_row(
        r.get(0),
        r.get(1),
        r.get(2),
        r.get(3),
        r.get(4),
        r.get(5),
        &r.get::<_, String>(6),
        r.get(7),
        r.get(8),
        r.get(9),
        r.get(10),
        r.get(11),
        r.get(12),
        &r.get::<_, String>(13),
        r.get(14),
    )
}

#[async_trait]
impl DirectoryPort for PostgresStorageInstance {
    async fn admit_session(
        &self,
        scope: SessionScope,
        agent: Option<String>,
        title: String,
        settings_bytes: Option<Vec<u8>>,
        creator_bytes: Option<Vec<u8>>,
        binding: RequestBinding,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<(SessionDescriptor, OperationEntry)>> {
        scope.validate()?;
        binding.validate()?;
        if binding.target_kind != TargetKind::Session
            || binding.owner != scope.owner
            || binding.session_id.as_deref() != Some(scope.session_id.as_str())
        {
            return Err(StoreError::DeniedScope(
                "admission binding does not match session scope".into(),
            ));
        }
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;

        // Targeted unique conflict handling via ON CONFLICT DO NOTHING on operations.op.
        let mut writes = WriteCounts::zero();
        ensure_owner_pg(&tx, &scope.owner, &mut writes).await?;
        let now_i = now_ms as i64;
        let sess_inserted = tx
            .execute(
                "INSERT INTO sessions(owner, sid, root, parent, project, agent, state, rev, archived, title, pending, settings, creator, created, updated) VALUES ($1,$2,$3,$4,$5,$6,'creating',1,false,$7,$8,NULL,NULL,$9,$9) ON CONFLICT (sid) DO NOTHING",
                &[
                    &scope.owner,
                    &scope.session_id,
                    &scope.root_session,
                    &scope.parent_session,
                    &scope.project_id,
                    &agent,
                    &title,
                    &binding.op_id,
                    &now_i,
                ],
            )
            .await
            .map_err(map_pg_err)?;
        let inp: &[u8] = binding.input_hash.as_bytes();
        let op_inserted = tx
            .execute(
                "INSERT INTO operations(owner, sid, op, subject, method, input, phase, rev, result, error_code, created, updated, settled_commit, target_kind, owner_receipt) VALUES ($1,$2,$3,$4,$5,$6,'admitted',1,NULL,NULL,$7,$7,NULL,'session',NULL) ON CONFLICT (op) DO NOTHING",
                &[
                    &binding.owner,
                    &binding.session_id,
                    &binding.op_id,
                    &binding.subject,
                    &binding.method,
                    &inp,
                    &now_i,
                ],
            )
            .await
            .map_err(map_pg_err)?;

        if op_inserted == 0 {
            // Read winning binding; exact match -> zero-write replay, else Conflict.
            let existing = load_op_row(&tx, &binding.op_id)
                .await?
                .ok_or_else(|| StoreError::Corrupt("op conflict missing row".into()))?;
            if existing.binding != binding {
                return Err(StoreError::Conflict(
                    "operation id bound to different request".into(),
                ));
            }
            let sid = binding.session_id.as_deref().unwrap_or_default();
            let sess = load_session_row(&tx, sid)
                .await?
                .ok_or_else(|| StoreError::Corrupt("op references missing session".into()))?;
            tx.rollback().await.map_err(map_pg_err)?;
            return Ok(CommitOutcome {
                value: (sess, existing),
                replayed: true,
                writes: WriteCounts::zero(),
            });
        }
        if sess_inserted == 0 {
            return Err(StoreError::Conflict(format!(
                "session {} already exists",
                scope.session_id
            )));
        }
        writes.rows_inserted += 2;

        let domain = ContentDomain::Session {
            owner: scope.owner.clone(),
            session_id: scope.session_id.clone(),
        };
        let settings = match settings_bytes {
            Some(b) => Some(
                put_content_pg(&tx, &domain, &b, self.frame_cap(), &mut writes)
                    .await?
                    .digest,
            ),
            None => None,
        };
        let creator = match creator_bytes {
            Some(b) => Some(
                put_content_pg(&tx, &domain, &b, self.frame_cap(), &mut writes)
                    .await?
                    .digest,
            ),
            None => None,
        };
        if settings.is_some() || creator.is_some() {
            let s_opt: Option<&[u8]> = settings.as_ref().map(|d| d.as_bytes().as_slice());
            let c_opt: Option<&[u8]> = creator.as_ref().map(|d| d.as_bytes().as_slice());
            tx.execute(
                "UPDATE sessions SET settings = $1, creator = $2 WHERE sid = $3",
                &[&s_opt, &c_opt, &scope.session_id],
            )
            .await
            .map_err(map_pg_err)?;
        }
        let sess = load_session_row(&tx, &scope.session_id)
            .await?
            .ok_or_else(|| StoreError::Corrupt("inserted session missing".into()))?;
        let op = load_op_row(&tx, &binding.op_id)
            .await?
            .ok_or_else(|| StoreError::Corrupt("inserted op missing".into()))?;
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: (sess, op),
            replayed: false,
            writes,
        })
    }

    async fn get_session(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<SessionDescriptor>> {
        let client = self.acquire().await?;
        let Some(s) = load_session_row(&*client, session_id).await? else {
            return Ok(None);
        };
        if s.scope.owner != owner.owner {
            return Err(StoreError::DeniedScope(
                "cross-owner session read denied".into(),
            ));
        }
        Ok(Some(s))
    }

    async fn list_sessions(&self, owner: &OwnerScope) -> StoreResult<Vec<SessionDescriptor>> {
        let client = self.acquire().await?;
        let rows = client
            .query(
                "SELECT sid FROM sessions WHERE owner = $1 ORDER BY updated DESC, sid ASC",
                &[&owner.owner],
            )
            .await
            .map_err(map_pg_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            if let Some(s) = load_session_row(&*client, &r.get::<_, String>(0)).await? {
                out.push(s);
            }
        }
        Ok(out)
    }

    async fn list_descendants(
        &self,
        owner: &OwnerScope,
        root_session: &str,
    ) -> StoreResult<Vec<SessionDescriptor>> {
        let client = self.acquire().await?;
        let rows = client
            .query(
                "SELECT sid FROM sessions WHERE owner = $1 AND root = $2 ORDER BY sid ASC",
                &[&owner.owner, &root_session],
            )
            .await
            .map_err(map_pg_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            if let Some(s) = load_session_row(&*client, &r.get::<_, String>(0)).await? {
                out.push(s);
            }
        }
        Ok(out)
    }

    async fn get_operation(
        &self,
        owner: &OwnerScope,
        op_id: &str,
    ) -> StoreResult<Option<OperationEntry>> {
        let client = self.acquire().await?;
        let Some(op) = load_op_row(&*client, op_id).await? else {
            return Ok(None);
        };
        if op.binding.owner != owner.owner {
            return Err(StoreError::DeniedScope("cross-owner op read denied".into()));
        }
        Ok(Some(op))
    }

    async fn settle_session_operation(
        &self,
        owner: &OwnerScope,
        op_id: &str,
        expected_op_rev: u64,
        expected_session_rev: u64,
        new_session_state: SessionStateKind,
        settings: Option<DirectoryPayload>,
        phase: OperationPhase,
        result: Option<DirectoryPayload>,
        error_code: Option<String>,
        settled_commit: Option<String>,
        expected_journal_rev: Option<u64>,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<(SessionDescriptor, OperationEntry)>> {
        if !phase.is_terminal() {
            return Err(StoreError::InvalidInput(
                "settlement requires terminal phase".into(),
            ));
        }
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;

        let op = load_op_row(&tx, op_id)
            .await?
            .ok_or_else(|| StoreError::NotFound(format!("operation {op_id} not found")))?;
        if op.binding.owner != owner.owner {
            return Err(StoreError::DeniedScope(
                "cross-owner settlement denied".into(),
            ));
        }
        let sid = op.binding.session_id.clone().unwrap_or_default();
        if op.phase.is_terminal() {
            if op.result_expired && phase == OperationPhase::Succeeded {
                return Err(StoreError::ExpiredResult(op_id.into()));
            }
            let incoming_result = result.as_ref().map(DirectoryPayload::digest);
            if op.phase != phase
                || op.error_code != error_code
                || op.settled_commit != settled_commit
                || op.result != incoming_result
            {
                return Err(StoreError::Conflict(
                    "operation settled with different outcome".into(),
                ));
            }
            let sess = load_session_row(&tx, &sid)
                .await?
                .ok_or_else(|| StoreError::Corrupt("settled op missing session".into()))?;
            return Ok(CommitOutcome {
                value: (sess, op),
                replayed: true,
                writes: WriteCounts::zero(),
            });
        }
        if op.rev != expected_op_rev {
            return Err(StoreError::Conflict("stale operation revision".into()));
        }
        let sess = load_session_row(&tx, &sid)
            .await?
            .ok_or_else(|| StoreError::NotFound("session not found".into()))?;
        if sess.rev != expected_session_rev {
            return Err(StoreError::Conflict("stale session revision".into()));
        }
        if matches!(
            sess.state,
            SessionStateKind::Retiring | SessionStateKind::Retired
        ) {
            return Err(StoreError::Conflict(
                "session is retiring or retired".into(),
            ));
        }
        if let Some(jrev) = expected_journal_rev {
            let actual: Option<i64> = tx
                .query_opt(
                    "SELECT rev FROM journal_heads WHERE owner = $1 AND sid = $2 FOR SHARE",
                    &[&owner.owner, &sid],
                )
                .await
                .map_err(map_pg_err)?
                .map(|r| r.get(0));
            if actual != Some(jrev as i64) {
                return Err(StoreError::Conflict("journal head fence conflict".into()));
            }
        }
        if let Some(cid) = &settled_commit {
            let row = tx
                .query_opt(
                    "SELECT op FROM journal_commits WHERE owner = $1 AND sid = $2 AND commit_id = $3",
                    &[&owner.owner, &sid, cid],
                )
                .await
                .map_err(map_pg_err)?;
            let Some(r) = row else {
                return Err(StoreError::Conflict(
                    "missing journal commit witness".into(),
                ));
            };
            if r.get::<_, Option<String>>(0).as_deref() != Some(op_id) {
                return Err(StoreError::Conflict(
                    "witness belongs to different op".into(),
                ));
            }
        }

        let mut writes = WriteCounts::zero();
        let domain = ContentDomain::Session {
            owner: owner.owner.clone(),
            session_id: sid.clone(),
        };
        let settings = match settings {
            Some(b) => Some(
                put_directory_payload_pg(&tx, &domain, &b, self.frame_cap(), &mut writes)
                    .await?
                    .digest,
            ),
            None => sess.settings,
        };
        let result = match result {
            Some(b) => Some(
                put_directory_payload_pg(&tx, &domain, &b, self.frame_cap(), &mut writes)
                    .await?
                    .digest,
            ),
            None => None,
        };
        let s_opt: Option<&[u8]> = settings.as_ref().map(|d| d.as_bytes().as_slice());
        let r_opt: Option<&[u8]> = result.as_ref().map(|d| d.as_bytes().as_slice());
        let now_i = now_ms as i64;
        let es_rev = expected_session_rev as i64;
        let eo_rev = expected_op_rev as i64;
        let s_upd = tx
            .execute(
                "UPDATE sessions SET state=$1, rev=rev+1, settings=$2, pending=CASE WHEN pending=$3 THEN NULL ELSE pending END, updated=$4 WHERE owner=$5 AND sid=$6 AND rev=$7",
                &[&session_state_str(new_session_state), &s_opt, &op_id, &now_i, &owner.owner, &sid, &es_rev],
            )
            .await
            .map_err(map_pg_err)?;
        let error_code = encode_code(error_code, false);
        let o_upd = tx
            .execute(
                "UPDATE operations SET phase=$1, rev=rev+1, result=$2, error_code=$3, settled_commit=$4, updated=$5 WHERE owner=$6 AND op=$7 AND rev=$8",
                &[&phase_str(phase), &r_opt, &error_code, &settled_commit, &now_i, &owner.owner, &op_id, &eo_rev],
            )
            .await
            .map_err(map_pg_err)?;
        if s_upd != 1 || o_upd != 1 {
            return Err(StoreError::Conflict(
                "concurrent settlement conflict".into(),
            ));
        }
        writes.rows_updated += 2;
        if let Some(cid) = &settled_commit {
            let rel = tx
                .execute(
                    "UPDATE journal_heads SET witness = NULL WHERE owner=$1 AND sid=$2 AND witness=$3",
                    &[&owner.owner, &sid, cid],
                )
                .await
                .map_err(map_pg_err)?;
            writes.rows_updated += rel;
        }
        let next_sess = load_session_row(&tx, &sid)
            .await?
            .ok_or_else(|| StoreError::Corrupt("session vanished".into()))?;
        let next_op = load_op_row(&tx, op_id)
            .await?
            .ok_or_else(|| StoreError::Corrupt("op vanished".into()))?;
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: (next_sess, next_op),
            replayed: false,
            writes,
        })
    }

    async fn expire_operation_result(
        &self,
        owner: &OwnerScope,
        op_id: &str,
    ) -> StoreResult<CommitOutcome<OperationEntry>> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let op = lock_op_row(&tx, op_id)
            .await?
            .ok_or_else(|| StoreError::NotFound("op not found".into()))?;
        if op.binding.owner != owner.owner {
            return Err(StoreError::DeniedScope("cross-owner expiry denied".into()));
        }
        if !op.phase.is_terminal() {
            return Err(StoreError::Conflict(
                "cannot expire non-terminal operation".into(),
            ));
        }
        if op.result_expired {
            return Ok(CommitOutcome {
                value: op,
                replayed: true,
                writes: WriteCounts::zero(),
            });
        }
        let expired = encode_code(op.error_code, true);
        tx.execute(
            "UPDATE operations SET result=NULL, error_code=$3, rev=rev+1 WHERE owner=$1 AND op=$2",
            &[&owner.owner, &op_id, &expired],
        )
        .await
        .map_err(map_pg_err)?;
        let out = load_op_row(&tx, op_id)
            .await?
            .ok_or_else(|| StoreError::Corrupt("op vanished".into()))?;
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: out,
            replayed: false,
            writes: WriteCounts {
                rows_updated: 1,
                ..WriteCounts::zero()
            },
        })
    }

    async fn execute_owner_operation(
        &self,
        binding: RequestBinding,
        receipt: OwnerReceipt,
        phase: OperationPhase,
        error_code: Option<String>,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<OperationEntry>> {
        binding.validate()?;
        if binding.target_kind == TargetKind::Session || !phase.is_terminal() {
            return Err(StoreError::InvalidInput("invalid owner operation".into()));
        }
        self.ensure_writable()?;
        let receipt_bytes =
            serde_json::to_vec(&receipt).map_err(|e| StoreError::InvalidInput(e.to_string()))?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let mut writes = WriteCounts::zero();
        ensure_owner_pg(&tx, &binding.owner, &mut writes).await?;
        let inp: &[u8] = binding.input_hash.as_bytes();
        let rb: &[u8] = &receipt_bytes;
        let now_i = now_ms as i64;
        let error_code = encode_code(error_code, false);
        let inserted = tx
            .execute(
                "INSERT INTO operations(owner, sid, op, subject, method, input, phase, rev, result, error_code, created, updated, settled_commit, target_kind, owner_receipt) VALUES ($1,NULL,$2,$3,$4,$5,$6,1,NULL,$7,$8,$8,NULL,$9,$10) ON CONFLICT (op) DO NOTHING",
                &[
                    &binding.owner,
                    &binding.op_id,
                    &binding.subject,
                    &binding.method,
                    &inp,
                    &phase_str(phase),
                    &error_code,
                    &now_i,
                    &target_kind_str(binding.target_kind),
                    &rb,
                ],
            )
            .await
            .map_err(map_pg_err)?;
        if inserted == 0 {
            let existing = load_op_row(&tx, &binding.op_id)
                .await?
                .ok_or_else(|| StoreError::Corrupt("missing conflicting owner op".into()))?;
            if existing.binding != binding {
                return Err(StoreError::Conflict("owner op id mismatch".into()));
            }
            return Ok(CommitOutcome {
                value: existing,
                replayed: true,
                writes: WriteCounts::zero(),
            });
        }
        writes.rows_inserted += 1;
        let op = load_op_row(&tx, &binding.op_id)
            .await?
            .ok_or_else(|| StoreError::Corrupt("inserted owner op missing".into()))?;
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: op,
            replayed: false,
            writes,
        })
    }

    async fn transition_session_lifecycle(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        expected_rev: u64,
        target: SessionStateKind,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<SessionDescriptor>> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let sess = load_session_row(&tx, session_id)
            .await?
            .ok_or_else(|| StoreError::NotFound("session not found".into()))?;
        if sess.scope.owner != owner.owner {
            return Err(StoreError::DeniedScope(
                "cross-owner lifecycle denied".into(),
            ));
        }
        if sess.rev != expected_rev {
            return Err(StoreError::Conflict("stale session rev".into()));
        }
        let now_i = now_ms as i64;
        let erev = expected_rev as i64;
        let upd = if target == SessionStateKind::Retired {
            tx.execute(
                "UPDATE sessions SET state='retired', rev=rev+1, settings=NULL, creator=NULL, pending=NULL, updated=$1 WHERE owner=$2 AND sid=$3 AND rev=$4",
                &[&now_i, &owner.owner, &session_id, &erev],
            )
            .await
        } else {
            tx.execute(
                "UPDATE sessions SET state=$1, rev=rev+1, updated=$2 WHERE owner=$3 AND sid=$4 AND rev=$5",
                &[&session_state_str(target), &now_i, &owner.owner, &session_id, &erev],
            )
            .await
        }
        .map_err(map_pg_err)?;
        if upd != 1 {
            return Err(StoreError::Conflict("concurrent lifecycle change".into()));
        }
        let next = load_session_row(&tx, session_id)
            .await?
            .ok_or_else(|| StoreError::Corrupt("session vanished".into()))?;
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: next,
            replayed: false,
            writes: WriteCounts {
                rows_updated: 1,
                ..WriteCounts::zero()
            },
        })
    }
}

#[async_trait]
impl ExecutionPinPort for PostgresStorageInstance {
    async fn put_pin(
        &self,
        entry: ExecutionPinEntry,
    ) -> StoreResult<CommitOutcome<ExecutionPinEntry>> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let mut writes = WriteCounts::zero();
        ensure_owner_pg(&tx, &entry.owner, &mut writes).await?;
        let kind_s = pin_kind_str(entry.kind);
        let d_slice: &[u8] = entry.digest.as_bytes();
        let p_slice: &[u8] = &entry.pin_bytes;
        let inserted = tx
            .execute(
                "INSERT INTO execution_pins(owner, kind, binding, scope, digest, pin) VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT (owner, kind, binding) DO NOTHING",
                &[&entry.owner, &kind_s, &entry.binding, &entry.scope, &d_slice, &p_slice],
            )
            .await
            .map_err(map_pg_err)?;
        if inserted == 0 {
            let r = tx
                .query_one(
                    "SELECT digest, pin FROM execution_pins WHERE owner=$1 AND kind=$2 AND binding=$3",
                    &[&entry.owner, &kind_s, &entry.binding],
                )
                .await
                .map_err(map_pg_err)?;
            let d: Vec<u8> = r.get(0);
            let p: Vec<u8> = r.get(1);
            if d.as_slice() != entry.digest.as_bytes() || p != entry.pin_bytes {
                return Err(StoreError::Conflict("execution pin mismatch".into()));
            }
            return Ok(CommitOutcome {
                value: entry,
                replayed: true,
                writes: WriteCounts::zero(),
            });
        }
        writes.rows_inserted += 1;
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: entry,
            replayed: false,
            writes,
        })
    }

    async fn get_pin(
        &self,
        owner: &OwnerScope,
        kind: ExecutionPinKind,
        binding: &str,
    ) -> StoreResult<Option<ExecutionPinEntry>> {
        let client = self.acquire().await?;
        let row = client
            .query_opt(
                "SELECT scope, digest, pin FROM execution_pins WHERE owner=$1 AND kind=$2 AND binding=$3",
                &[&owner.owner, &pin_kind_str(kind), &binding],
            )
            .await
            .map_err(map_pg_err)?;
        let Some(r) = row else {
            return Ok(None);
        };
        Ok(Some(ExecutionPinEntry {
            owner: owner.owner.clone(),
            kind,
            binding: binding.to_owned(),
            scope: r.get(0),
            digest: decode_digest32(r.get(1))?,
            pin_bytes: r.get(2),
        }))
    }
}
