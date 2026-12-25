//! SQLite `DirectoryPort` and `ExecutionPinPort` implementations.

use super::{SqliteStorageInstance, ensure_owner_tx, map_sql_err, put_content_tx};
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
use rusqlite::{Connection, OptionalExtension, params};

pub(super) fn put_directory_payload_tx(
    tx: &rusqlite::Transaction<'_>,
    domain: &ContentDomain,
    payload: &DirectoryPayload,
    frame_cap: usize,
    writes: &mut WriteCounts,
) -> StoreResult<ContentRef> {
    for segment in &payload.segments {
        put_content_tx(tx, domain, segment, frame_cap, writes)?;
    }
    put_content_tx(tx, domain, &payload.manifest, frame_cap, writes)
}

fn load_session_row(conn: &Connection, sid: &str) -> StoreResult<Option<SessionDescriptor>> {
    let row = conn
        .query_row(
            "SELECT owner, sid, root, parent, project, agent, state, rev, archived, title, pending, settings, creator, created, updated FROM sessions WHERE sid = ?1",
            params![sid],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, i64>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, Option<String>>(10)?,
                    r.get::<_, Option<Vec<u8>>>(11)?,
                    r.get::<_, Option<Vec<u8>>>(12)?,
                    r.get::<_, i64>(13)?,
                    r.get::<_, i64>(14)?,
                ))
            },
        )
        .optional()
        .map_err(map_sql_err)?;
    let Some((
        owner,
        session_id,
        root_session,
        parent_session,
        project_id,
        agent,
        state_s,
        rev,
        archived,
        title,
        pending_op,
        settings,
        creator,
        created_ms,
        updated_ms,
    )) = row
    else {
        return Ok(None);
    };
    Ok(Some(
        crate::storage::sql::rows::session_descriptor_from_row(
            owner,
            root_session,
            session_id,
            parent_session,
            project_id,
            agent,
            &state_s,
            rev,
            archived != 0,
            title,
            pending_op,
            settings,
            creator,
            created_ms,
            updated_ms,
        )?,
    ))
}

pub(crate) fn load_op_row_pub(
    conn: &Connection,
    op_id: &str,
) -> StoreResult<Option<OperationEntry>> {
    load_op_row(conn, op_id)
}

fn load_op_row(conn: &Connection, op_id: &str) -> StoreResult<Option<OperationEntry>> {
    let row = conn
        .query_row(
            "SELECT owner, sid, op, subject, method, input, phase, rev, result, error_code, created, updated, settled_commit, target_kind, owner_receipt FROM operations WHERE op = ?1",
            params![op_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Vec<u8>>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, Option<Vec<u8>>>(8)?,
                    r.get::<_, Option<String>>(9)?,
                    r.get::<_, i64>(10)?,
                    r.get::<_, i64>(11)?,
                    r.get::<_, Option<String>>(12)?,
                    r.get::<_, String>(13)?,
                    r.get::<_, Option<Vec<u8>>>(14)?,
                ))
            },
        )
        .optional()
        .map_err(map_sql_err)?;
    let Some((
        owner,
        session_id,
        op,
        subject,
        method,
        input,
        phase_s,
        rev,
        result,
        error_code,
        created_ms,
        updated_ms,
        settled_commit,
        target_kind_s,
        owner_receipt_bytes,
    )) = row
    else {
        return Ok(None);
    };
    Ok(Some(crate::storage::sql::rows::operation_entry_from_row(
        owner,
        session_id,
        op,
        subject,
        method,
        input,
        &phase_s,
        rev,
        result,
        error_code,
        created_ms,
        updated_ms,
        settled_commit,
        &target_kind_s,
        owner_receipt_bytes,
    )?))
}

#[async_trait]
impl DirectoryPort for SqliteStorageInstance {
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
        let cap = self.frame_cap();
        self.run_write(move |tx| {
            if let Some(existing_op) = load_op_row(tx, &binding.op_id)? {
                if existing_op.binding != binding {
                    return Err(StoreError::Conflict(
                        "operation id bound to different request".into(),
                    ));
                }
                let sid = binding.session_id.as_deref().unwrap_or_default();
                let sess = load_session_row(tx, sid)?.ok_or_else(|| {
                    StoreError::Corrupt("operation references missing session".into())
                })?;
                return Ok(CommitOutcome {
                    value: (sess, existing_op),
                    replayed: true,
                    writes: WriteCounts::zero(),
                });
            }
            if load_session_row(tx, &scope.session_id)?.is_some() {
                return Err(StoreError::Conflict(format!(
                    "session {} already exists",
                    scope.session_id
                )));
            }
            let mut writes = WriteCounts::zero();
            ensure_owner_tx(tx, &scope.owner, &mut writes)?;

            // Insert creating session first so content FKs referencing (owner, sid) succeed.
            tx.execute(
                "INSERT INTO sessions(owner, sid, root, parent, project, agent, state, rev, archived, title, pending, settings, creator, created, updated) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'creating', 1, 0, ?7, ?8, NULL, NULL, ?9, ?9)",
                params![
                    scope.owner,
                    scope.session_id,
                    scope.root_session,
                    scope.parent_session,
                    scope.project_id,
                    agent,
                    title,
                    binding.op_id,
                    now_ms as i64,
                ],
            )
            .map_err(map_sql_err)?;
            writes.rows_inserted += 1;

            let domain = ContentDomain::Session {
                owner: scope.owner.clone(),
                session_id: scope.session_id.clone(),
            };
            let settings = match settings_bytes {
                Some(b) => Some(put_content_tx(tx, &domain, &b, cap, &mut writes)?.digest),
                None => None,
            };
            let creator = match creator_bytes {
                Some(b) => Some(put_content_tx(tx, &domain, &b, cap, &mut writes)?.digest),
                None => None,
            };
            if settings.is_some() || creator.is_some() {
                tx.execute(
                    "UPDATE sessions SET settings = ?1, creator = ?2 WHERE sid = ?3",
                    params![
                        settings.map(|d| d.0.to_vec()),
                        creator.map(|d| d.0.to_vec()),
                        scope.session_id
                    ],
                )
                .map_err(map_sql_err)?;
            }

            tx.execute(
                "INSERT INTO operations(owner, sid, op, subject, method, input, phase, rev, result, error_code, created, updated, settled_commit, target_kind, owner_receipt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'admitted', 1, NULL, NULL, ?7, ?7, NULL, 'session', NULL)",
                params![
                    binding.owner,
                    binding.session_id,
                    binding.op_id,
                    binding.subject,
                    binding.method,
                    binding.input_hash.as_bytes().as_slice(),
                    now_ms as i64,
                ],
            )
            .map_err(map_sql_err)?;
            writes.rows_inserted += 1;

            let sess = load_session_row(tx, &scope.session_id)?
                .ok_or_else(|| StoreError::Corrupt("inserted session missing".into()))?;
            let op = load_op_row(tx, &binding.op_id)?
                .ok_or_else(|| StoreError::Corrupt("inserted op missing".into()))?;
            Ok(CommitOutcome {
                value: (sess, op),
                replayed: false,
                writes,
            })
        })
        .await
    }

    async fn get_session(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<SessionDescriptor>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        self.run_read(move |conn| {
            let Some(sess) = load_session_row(conn, &sid)? else {
                return Ok(None);
            };
            if sess.scope.owner != owner {
                return Err(StoreError::DeniedScope(
                    "cross-owner session read denied".into(),
                ));
            }
            Ok(Some(sess))
        })
        .await
    }

    async fn list_sessions(&self, owner: &OwnerScope) -> StoreResult<Vec<SessionDescriptor>> {
        let owner = owner.owner.clone();
        self.run_read(move |conn| {
            let mut stmt = conn
                .prepare("SELECT sid FROM sessions WHERE owner = ?1 ORDER BY updated DESC, sid ASC")
                .map_err(map_sql_err)?;
            let ids: Vec<String> = stmt
                .query_map(params![owner], |r| r.get(0))
                .map_err(map_sql_err)?
                .collect::<Result<_, _>>()
                .map_err(map_sql_err)?;
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(s) = load_session_row(conn, &id)? {
                    out.push(s);
                }
            }
            Ok(out)
        })
        .await
    }

    async fn list_descendants(
        &self,
        owner: &OwnerScope,
        root_session: &str,
    ) -> StoreResult<Vec<SessionDescriptor>> {
        let owner = owner.owner.clone();
        let root = root_session.to_owned();
        self.run_read(move |conn| {
            let mut stmt = conn
                .prepare("SELECT sid FROM sessions WHERE owner = ?1 AND root = ?2 ORDER BY sid ASC")
                .map_err(map_sql_err)?;
            let ids: Vec<String> = stmt
                .query_map(params![owner, root], |r| r.get(0))
                .map_err(map_sql_err)?
                .collect::<Result<_, _>>()
                .map_err(map_sql_err)?;
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(s) = load_session_row(conn, &id)? {
                    out.push(s);
                }
            }
            Ok(out)
        })
        .await
    }

    async fn get_operation(
        &self,
        owner: &OwnerScope,
        op_id: &str,
    ) -> StoreResult<Option<OperationEntry>> {
        let owner = owner.owner.clone();
        let op_id = op_id.to_owned();
        self.run_read(move |conn| {
            let Some(op) = load_op_row(conn, &op_id)? else {
                return Ok(None);
            };
            if op.binding.owner != owner {
                return Err(StoreError::DeniedScope(
                    "cross-owner operation read denied".into(),
                ));
            }
            Ok(Some(op))
        })
        .await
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
                "settlement requires terminal operation phase".into(),
            ));
        }
        let owner = owner.owner.clone();
        let op_id = op_id.to_owned();
        let cap = self.frame_cap();
        self.run_write(move |tx| {
            let op = load_op_row(tx, &op_id)?
                .ok_or_else(|| StoreError::NotFound(format!("operation {op_id} not found")))?;
            if op.binding.owner != owner {
                return Err(StoreError::DeniedScope("cross-owner settlement denied".into()));
            }
            if op.binding.target_kind != TargetKind::Session {
                return Err(StoreError::InvalidInput(
                    "session settlement cannot target owner-only operation".into(),
                ));
            }
            let sid = op.binding.session_id.clone().unwrap_or_default();
            if op.phase.is_terminal() {
                if op.result_expired && phase == OperationPhase::Succeeded {
                    return Err(StoreError::ExpiredResult(op_id));
                }
                let incoming_result = result.as_ref().map(DirectoryPayload::digest);
                if op.phase != phase
                    || op.error_code != error_code
                    || op.settled_commit != settled_commit
                    || op.result != incoming_result
                {
                    return Err(StoreError::Conflict(
                        "operation already settled with different outcome".into(),
                    ));
                }
                let sess = load_session_row(tx, &sid)?
                    .ok_or_else(|| StoreError::Corrupt("settled op missing session".into()))?;
                return Ok(CommitOutcome {
                    value: (sess, op),
                    replayed: true,
                    writes: WriteCounts::zero(),
                });
            }
            if op.rev != expected_op_rev {
                return Err(StoreError::Conflict(format!(
                    "stale operation revision: expected {expected_op_rev}, actual {}",
                    op.rev
                )));
            }
            let sess = load_session_row(tx, &sid)?
                .ok_or_else(|| StoreError::NotFound(format!("session {sid} not found")))?;
            if sess.rev != expected_session_rev {
                return Err(StoreError::Conflict(format!(
                    "stale session revision: expected {expected_session_rev}, actual {}",
                    sess.rev
                )));
            }
            if matches!(
                sess.state,
                SessionStateKind::Retiring | SessionStateKind::Retired
            ) {
                return Err(StoreError::Conflict("session is retiring or retired".into()));
            }
            if let Some(jrev) = expected_journal_rev {
                let actual: Option<i64> = tx
                    .query_row(
                        "SELECT rev FROM journal_heads WHERE owner = ?1 AND sid = ?2",
                        params![owner, sid],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(map_sql_err)?;
                if actual != Some(jrev as i64) {
                    return Err(StoreError::Conflict("journal head fence conflict".into()));
                }
            }
            if let Some(cid) = &settled_commit {
                let w_op: Option<Option<String>> = tx
                    .query_row(
                        "SELECT op FROM journal_commits WHERE owner = ?1 AND sid = ?2 AND commit_id = ?3",
                        params![owner, sid, cid],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(map_sql_err)?;
                let Some(bound_op) = w_op else {
                    return Err(StoreError::Conflict("missing journal commit witness".into()));
                };
                if bound_op.as_deref() != Some(op_id.as_str()) {
                    return Err(StoreError::Conflict(
                        "journal commit witness belongs to a different operation".into(),
                    ));
                }
            }

            let mut writes = WriteCounts::zero();
            let domain = ContentDomain::Session {
                owner: owner.clone(),
                session_id: sid.clone(),
            };
            let settings = match settings {
                Some(b) => Some(put_directory_payload_tx(tx, &domain, &b, cap, &mut writes)?.digest),
                None => sess.settings,
            };
            let result = match result {
                Some(b) => Some(put_directory_payload_tx(tx, &domain, &b, cap, &mut writes)?.digest),
                None => None,
            };

            let s_upd = tx
                .execute(
                    "UPDATE sessions SET state = ?1, rev = rev + 1, settings = ?2, pending = CASE WHEN pending = ?3 THEN NULL ELSE pending END, updated = ?4 WHERE owner = ?5 AND sid = ?6 AND rev = ?7",
                    params![
                        session_state_str(new_session_state),
                        settings.map(|d| d.0.to_vec()),
                        op_id,
                        now_ms as i64,
                        owner,
                        sid,
                        expected_session_rev as i64,
                    ],
                )
                .map_err(map_sql_err)?;
            let error_code = encode_code(error_code, false);
            let o_upd = tx
                .execute(
                    "UPDATE operations SET phase = ?1, rev = rev + 1, result = ?2, error_code = ?3, settled_commit = ?4, updated = ?5 WHERE owner = ?6 AND op = ?7 AND rev = ?8",
                    params![
                        phase_str(phase),
                        result.map(|d| d.0.to_vec()),
                        error_code,
                        settled_commit,
                        now_ms as i64,
                        owner,
                        op_id,
                        expected_op_rev as i64,
                    ],
                )
                .map_err(map_sql_err)?;
            if s_upd != 1 || o_upd != 1 {
                return Err(StoreError::Conflict(
                    "concurrent settlement revision mismatch".into(),
                ));
            }
            writes.rows_updated += 2;

            if let Some(cid) = &settled_commit {
                let released = tx
                    .execute(
                        "UPDATE journal_heads SET witness = NULL WHERE owner = ?1 AND sid = ?2 AND witness = ?3",
                        params![owner, sid, cid],
                    )
                    .map_err(map_sql_err)?;
                writes.rows_updated += released as u64;
            }

            let next_sess = load_session_row(tx, &sid)?
                .ok_or_else(|| StoreError::Corrupt("session missing after settlement".into()))?;
            let next_op = load_op_row(tx, &op_id)?
                .ok_or_else(|| StoreError::Corrupt("op missing after settlement".into()))?;
            Ok(CommitOutcome {
                value: (next_sess, next_op),
                replayed: false,
                writes,
            })
        })
        .await
    }

    async fn expire_operation_result(
        &self,
        owner: &OwnerScope,
        op_id: &str,
    ) -> StoreResult<CommitOutcome<OperationEntry>> {
        let owner = owner.owner.clone();
        let op_id = op_id.to_owned();
        self.run_write(move |tx| {
            let op = load_op_row(tx, &op_id)?
                .ok_or_else(|| StoreError::NotFound(format!("operation {op_id} not found")))?;
            if op.binding.owner != owner {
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
                "UPDATE operations SET result = NULL, error_code = ?3, rev = rev + 1 WHERE owner = ?1 AND op = ?2",
                params![owner, op_id, expired],
            )
            .map_err(map_sql_err)?;
            let out = load_op_row(tx, &op_id)?
                .ok_or_else(|| StoreError::Corrupt("op missing after expiry".into()))?;
            Ok(CommitOutcome {
                value: out,
                replayed: false,
                writes: WriteCounts {
                    rows_updated: 1,
                    ..WriteCounts::zero()
                },
            })
        })
        .await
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
        if binding.target_kind == TargetKind::Session {
            return Err(StoreError::InvalidInput(
                "owner operation cannot use target_kind=session".into(),
            ));
        }
        if !phase.is_terminal() {
            return Err(StoreError::InvalidInput(
                "owner operation requires terminal phase".into(),
            ));
        }
        let receipt_bytes = serde_json::to_vec(&receipt)
            .map_err(|e| StoreError::InvalidInput(format!("encode owner_receipt: {e}")))?;
        let error_code = encode_code(error_code, false);
        self.run_write(move |tx| {
            if let Some(existing) = load_op_row(tx, &binding.op_id)? {
                if existing.binding != binding {
                    return Err(StoreError::Conflict(
                        "owner operation id bound to different request".into(),
                    ));
                }
                return Ok(CommitOutcome {
                    value: existing,
                    replayed: true,
                    writes: WriteCounts::zero(),
                });
            }
            let mut writes = WriteCounts::zero();
            ensure_owner_tx(tx, &binding.owner, &mut writes)?;
            tx.execute(
                "INSERT INTO operations(owner, sid, op, subject, method, input, phase, rev, result, error_code, created, updated, settled_commit, target_kind, owner_receipt) VALUES (?1, NULL, ?2, ?3, ?4, ?5, ?6, 1, NULL, ?7, ?8, ?8, NULL, ?9, ?10)",
                params![
                    binding.owner,
                    binding.op_id,
                    binding.subject,
                    binding.method,
                    binding.input_hash.as_bytes().as_slice(),
                    phase_str(phase),
                    error_code,
                    now_ms as i64,
                    target_kind_str(binding.target_kind),
                    receipt_bytes,
                ],
            )
            .map_err(map_sql_err)?;
            writes.rows_inserted += 1;
            let op = load_op_row(tx, &binding.op_id)?
                .ok_or_else(|| StoreError::Corrupt("inserted owner op missing".into()))?;
            Ok(CommitOutcome {
                value: op,
                replayed: false,
                writes,
            })
        })
        .await
    }

    async fn transition_session_lifecycle(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        expected_rev: u64,
        target: SessionStateKind,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<SessionDescriptor>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        self.run_write(move |tx| {
            let sess = load_session_row(tx, &sid)?
                .ok_or_else(|| StoreError::NotFound(format!("session {sid} not found")))?;
            if sess.scope.owner != owner {
                return Err(StoreError::DeniedScope(
                    "cross-owner lifecycle change denied".into(),
                ));
            }
            if sess.rev != expected_rev {
                return Err(StoreError::Conflict(format!(
                    "stale session revision: expected {expected_rev}, actual {}",
                    sess.rev
                )));
            }
            let legal = matches!(
                (sess.state, target),
                (
                    SessionStateKind::Creating | SessionStateKind::Ready,
                    SessionStateKind::Retiring
                ) | (SessionStateKind::Retiring, SessionStateKind::Retired)
            );
            if !legal {
                return Err(StoreError::Conflict(format!(
                    "illegal lifecycle transition {:?} -> {:?}",
                    sess.state, target
                )));
            }
            if target == SessionStateKind::Retired {
                tx.execute(
                    "UPDATE sessions SET state = 'retired', rev = rev + 1, settings = NULL, creator = NULL, pending = NULL, updated = ?1 WHERE owner = ?2 AND sid = ?3 AND rev = ?4",
                    params![now_ms as i64, owner, sid, expected_rev as i64],
                )
                .map_err(map_sql_err)?;
            } else {
                tx.execute(
                    "UPDATE sessions SET state = ?1, rev = rev + 1, updated = ?2 WHERE owner = ?3 AND sid = ?4 AND rev = ?5",
                    params![
                        session_state_str(target),
                        now_ms as i64,
                        owner,
                        sid,
                        expected_rev as i64
                    ],
                )
                .map_err(map_sql_err)?;
            }
            let next = load_session_row(tx, &sid)?
                .ok_or_else(|| StoreError::Corrupt("session missing after transition".into()))?;
            Ok(CommitOutcome {
                value: next,
                replayed: false,
                writes: WriteCounts {
                    rows_updated: 1,
                    ..WriteCounts::zero()
                },
            })
        })
        .await
    }
}

#[async_trait]
impl ExecutionPinPort for SqliteStorageInstance {
    async fn put_pin(
        &self,
        entry: ExecutionPinEntry,
    ) -> StoreResult<CommitOutcome<ExecutionPinEntry>> {
        validate_id("owner", &entry.owner)?;
        validate_id("binding", &entry.binding)?;
        self.run_write(move |tx| {
            let kind_s = pin_kind_str(entry.kind);
            let existing: Option<(Vec<u8>, Vec<u8>)> = tx
                .query_row(
                    "SELECT digest, pin FROM execution_pins WHERE owner = ?1 AND kind = ?2 AND binding = ?3",
                    params![entry.owner, kind_s, entry.binding],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(map_sql_err)?;
            if let Some((d, p)) = existing {
                if d.as_slice() != entry.digest.as_bytes() || p != entry.pin_bytes {
                    return Err(StoreError::Conflict("execution pin mismatch".into()));
                }
                return Ok(CommitOutcome {
                    value: entry,
                    replayed: true,
                    writes: WriteCounts::zero(),
                });
            }
            let mut writes = WriteCounts::zero();
            ensure_owner_tx(tx, &entry.owner, &mut writes)?;
            tx.execute(
                "INSERT INTO execution_pins(owner, kind, binding, scope, digest, pin) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    entry.owner,
                    kind_s,
                    entry.binding,
                    entry.scope,
                    entry.digest.as_bytes().as_slice(),
                    entry.pin_bytes
                ],
            )
            .map_err(map_sql_err)?;
            writes.rows_inserted += 1;
            Ok(CommitOutcome {
                value: entry,
                replayed: false,
                writes,
            })
        })
        .await
    }

    async fn get_pin(
        &self,
        owner: &OwnerScope,
        kind: ExecutionPinKind,
        binding: &str,
    ) -> StoreResult<Option<ExecutionPinEntry>> {
        let owner = owner.owner.clone();
        let kind_s = pin_kind_str(kind).to_owned();
        let binding = binding.to_owned();
        self.run_read(move |conn| {
            let row = conn
                .query_row(
                    "SELECT scope, digest, pin FROM execution_pins WHERE owner = ?1 AND kind = ?2 AND binding = ?3",
                    params![owner, kind_s, binding],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?, r.get::<_, Vec<u8>>(2)?)),
                )
                .optional()
                .map_err(map_sql_err)?;
            let Some((scope, digest, pin_bytes)) = row else {
                return Ok(None);
            };
            Ok(Some(ExecutionPinEntry {
                owner,
                kind,
                binding,
                scope,
                digest: decode_digest32(digest)?,
                pin_bytes,
            }))
        })
        .await
    }
}
