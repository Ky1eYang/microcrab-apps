//! SQLite `InboxPort` and `StreamPort` implementations (strict O(1) inbox & delta display).

use super::{SqliteStorageInstance, map_sql_err, put_content_tx, require_live_session_tx};
use crate::storage::domain::dialogue_reply::{DialogueReplyEntry, DialogueReplyPort};
use crate::storage::sql::codecs::{decode_digest32, display_link_kind_str, stream_kind_str};
use async_trait::async_trait;
use microcrab_storage::ir::*;
use rusqlite::{Connection, OptionalExtension, params};

fn load_inbox_head(
    conn: &Connection,
    owner: &str,
    sid: &str,
) -> StoreResult<Option<InboxHeadEntry>> {
    let row = conn
        .query_row(
            "SELECT agent, rev, next_ordinal FROM inbox_heads WHERE owner = ?1 AND sid = ?2",
            params![owner, sid],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()
        .map_err(map_sql_err)?;
    Ok(row.map(|(agent, rev, next_ordinal)| {
        crate::storage::sql::rows::inbox_head_from_row(
            owner.to_owned(),
            sid.to_owned(),
            agent,
            rev,
            next_ordinal,
        )
    }))
}

fn load_inbox_message(
    conn: &Connection,
    owner: &str,
    sid: &str,
    message_op: &str,
) -> StoreResult<Option<InboxMessageEntry>> {
    let row = conn
        .query_row(
            "SELECT agent, ordinal, receipt_seq, input, status, carrier, dialogue FROM inbox_messages WHERE owner = ?1 AND sid = ?2 AND message_op = ?3",
            params![owner, sid, message_op],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Vec<u8>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<Vec<u8>>>(5)?,
                    r.get::<_, Option<Vec<u8>>>(6)?,
                ))
            },
        )
        .optional()
        .map_err(map_sql_err)?;
    let Some((agent, ordinal, receipt_seq, input, status_s, carrier, dialogue_bytes)) = row else {
        return Ok(None);
    };
    Ok(Some(crate::storage::sql::rows::inbox_message_from_row(
        owner.to_owned(),
        sid.to_owned(),
        agent,
        message_op.to_owned(),
        ordinal,
        receipt_seq,
        input,
        &status_s,
        carrier,
        dialogue_bytes,
    )?))
}

fn load_stream_head(conn: &Connection, key: &StreamKey) -> StoreResult<Option<StreamHeadEntry>> {
    let row = conn
        .query_row(
            "SELECT seq, chain, checkpoint_seq, checkpoint, dashboard_through FROM streams WHERE owner = ?1 AND sid = ?2 AND kind = ?3 AND ledger = ?4",
            params![key.owner, key.session_id, stream_kind_str(key.kind), key.ledger],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<Vec<u8>>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, Option<Vec<u8>>>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                ))
            },
        )
        .optional()
        .map_err(map_sql_err)?;
    let Some((seq, chain, cp_seq, cp, dash)) = row else {
        return Ok(None);
    };
    Ok(Some(StreamHeadEntry {
        key: key.clone(),
        seq: seq as u64,
        chain: chain.map(decode_digest32).transpose()?,
        checkpoint_seq: cp_seq.map(|v| v as u64),
        checkpoint: cp.map(decode_digest32).transpose()?,
        dashboard_through: dash.map(|v| v as u64),
    }))
}

#[async_trait]
impl InboxPort for SqliteStorageInstance {
    async fn init_agent(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: String,
    ) -> StoreResult<CommitOutcome<InboxHeadEntry>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        self.run_write(move |tx| {
            let _ = require_live_session_tx(tx, &owner, &sid, true)?;
            if let Some(existing) = load_inbox_head(tx, &owner, &sid)? {
                if existing.agent != agent {
                    return Err(StoreError::Conflict("inbox bound to different agent".into()));
                }
                return Ok(CommitOutcome {
                    value: existing,
                    replayed: true,
                    writes: WriteCounts::zero(),
                });
            }
            tx.execute(
                "INSERT INTO inbox_heads(owner, sid, agent, rev, next_ordinal) VALUES (?1, ?2, ?3, 0, 1)",
                params![owner, sid, agent],
            )
            .map_err(map_sql_err)?;
            Ok(CommitOutcome {
                value: InboxHeadEntry {
                    owner,
                    session_id: sid,
                    agent,
                    rev: 0,
                    next_ordinal: 1,
                },
                replayed: false,
                writes: WriteCounts {
                    rows_inserted: 1,
                    ..WriteCounts::zero()
                },
            })
        })
        .await
    }

    async fn get_head(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<InboxHeadEntry>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        self.run_read(move |conn| load_inbox_head(conn, &owner, &sid))
            .await
    }

    async fn admit_message(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: &str,
        message_op: String,
        input_hash: Digest32,
        carrier_bytes: &[u8],
        dialogue_bytes: Option<Vec<u8>>,
    ) -> StoreResult<CommitOutcome<(InboxHeadEntry, InboxMessageEntry)>> {
        validate_id("message_op", &message_op)?;
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        let agent = agent.to_owned();
        let carrier_bytes = carrier_bytes.to_vec();
        let cap = self.frame_cap();
        self.run_write(move |tx| {
            let _ = require_live_session_tx(tx, &owner, &sid, true)?;
            if let Some(existing) = load_inbox_message(tx, &owner, &sid, &message_op)? {
                if existing.input_hash != input_hash || existing.agent != agent {
                    return Err(StoreError::Conflict(
                        "message_op bound to different input or agent".into(),
                    ));
                }
                let head = load_inbox_head(tx, &owner, &sid)?
                    .ok_or_else(|| StoreError::Corrupt("missing inbox head".into()))?;
                return Ok(CommitOutcome {
                    value: (head, existing),
                    replayed: true,
                    writes: WriteCounts::zero(),
                });
            }
            let head = load_inbox_head(tx, &owner, &sid)?
                .ok_or_else(|| StoreError::NotFound("inbox head not initialized".into()))?;
            if head.agent != agent {
                return Err(StoreError::Conflict("inbox agent mismatch".into()));
            }
            let mut writes = WriteCounts::zero();
            let domain = ContentDomain::Session {
                owner: owner.clone(),
                session_id: sid.clone(),
            };
            let carrier = put_content_tx(tx, &domain, &carrier_bytes, cap, &mut writes)?.digest;
            let ordinal = head.next_ordinal;
            let next_rev = head.rev + 1;
            // Strict O(1): 1 inbox_heads UPDATE + 1 inbox_messages INSERT. No queue delete!
            tx.execute(
                "UPDATE inbox_heads SET rev = ?1, next_ordinal = ?2 WHERE owner = ?3 AND sid = ?4 AND rev = ?5",
                params![next_rev as i64, (ordinal + 1) as i64, owner, sid, head.rev as i64],
            )
            .map_err(map_sql_err)?;
            // Consumption advances rev without adding a receipt. A batch can
            // add several at once. Allocate from the scoped unique index.
            tx.execute(
                "INSERT INTO inbox_messages(owner, sid, agent, message_op, ordinal, receipt_seq, input, status, carrier, dialogue) \
                 VALUES (?1, ?2, ?3, ?4, ?5, \
                    (SELECT COALESCE(MAX(receipt_seq), 0) + 1 FROM inbox_messages WHERE owner = ?1 AND sid = ?2), \
                    ?6, 'queued', ?7, ?8)",
                params![
                    owner,
                    sid,
                    agent,
                    message_op,
                    ordinal as i64,
                    input_hash.as_bytes().as_slice(),
                    carrier.as_bytes().as_slice(),
                    dialogue_bytes,
                ],
            )
            .map_err(map_sql_err)?;
            writes.rows_updated += 1;
            writes.rows_inserted += 1;
            let next_head = InboxHeadEntry {
                owner: owner.clone(),
                session_id: sid.clone(),
                agent: agent.clone(),
                rev: next_rev,
                next_ordinal: ordinal + 1,
            };
            let msg = load_inbox_message(tx, &owner, &sid, &message_op)?
                .ok_or_else(|| StoreError::Corrupt("inserted message missing".into()))?;
            Ok(CommitOutcome {
                value: (next_head, msg),
                replayed: false,
                writes,
            })
        })
        .await
    }

    async fn consume_message(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        message_op: &str,
        expected_rev: u64,
    ) -> StoreResult<CommitOutcome<(InboxHeadEntry, InboxMessageEntry)>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        let message_op = message_op.to_owned();
        self.run_write(move |tx| {
            let _ = require_live_session_tx(tx, &owner, &sid, true)?;
            let msg = load_inbox_message(tx, &owner, &sid, &message_op)?
                .ok_or_else(|| StoreError::NotFound(format!("message {message_op} not found")))?;
            let head = load_inbox_head(tx, &owner, &sid)?
                .ok_or_else(|| StoreError::Corrupt("missing inbox head".into()))?;
            if msg.status == InboxStatus::Consumed {
                return Ok(CommitOutcome {
                    value: (head, msg),
                    replayed: true,
                    writes: WriteCounts::zero(),
                });
            }
            if head.rev != expected_rev {
                return Err(StoreError::Conflict(format!(
                    "stale inbox rev: expected {expected_rev}, actual {}",
                    head.rev
                )));
            }
            let next_rev = head.rev + 1;
            // Strict O(1): 1 inbox_messages UPDATE + 1 inbox_heads UPDATE.
            tx.execute(
                "UPDATE inbox_messages SET status = 'consumed', carrier = NULL WHERE owner = ?1 AND sid = ?2 AND message_op = ?3",
                params![owner, sid, message_op],
            )
            .map_err(map_sql_err)?;
            tx.execute(
                "UPDATE inbox_heads SET rev = ?1 WHERE owner = ?2 AND sid = ?3 AND rev = ?4",
                params![next_rev as i64, owner, sid, expected_rev as i64],
            )
            .map_err(map_sql_err)?;
            let next_msg = load_inbox_message(tx, &owner, &sid, &message_op)?
                .ok_or_else(|| StoreError::Corrupt("message missing after consume".into()))?;
            let next_head = InboxHeadEntry {
                rev: next_rev,
                ..head
            };
            Ok(CommitOutcome {
                value: (next_head, next_msg),
                replayed: false,
                writes: WriteCounts {
                    rows_updated: 2,
                    ..WriteCounts::zero()
                },
            })
        })
        .await
    }

    async fn get_message(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        message_op: &str,
    ) -> StoreResult<Option<InboxMessageEntry>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        let mop = message_op.to_owned();
        self.run_read(move |conn| load_inbox_message(conn, &owner, &sid, &mop))
            .await
    }

    async fn list_queued(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<InboxMessageEntry>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        self.run_read(move |conn| {
            let mut stmt = conn
                .prepare("SELECT message_op FROM inbox_messages WHERE owner = ?1 AND sid = ?2 AND status = 'queued' ORDER BY ordinal ASC")
                .map_err(map_sql_err)?;
            let ids: Vec<String> = stmt
                .query_map(params![owner, sid], |r| r.get(0))
                .map_err(map_sql_err)?
                .collect::<Result<_, _>>()
                .map_err(map_sql_err)?;
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(m) = load_inbox_message(conn, &owner, &sid, &id)? {
                    out.push(m);
                }
            }
            Ok(out)
        })
        .await
    }

    async fn list_inbox_messages(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: &str,
        limit: Option<usize>,
    ) -> StoreResult<Vec<InboxMessageEntry>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        let agent = agent.to_owned();
        let limit = limit
            .and_then(|n| i64::try_from(n).ok())
            .unwrap_or(i64::MAX);
        self.run_read(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT message_op, ordinal, receipt_seq, input, status, carrier, dialogue \
                     FROM inbox_messages WHERE owner = ?1 AND sid = ?2 AND agent = ?3 \
                     ORDER BY ordinal ASC LIMIT ?4",
                )
                .map_err(map_sql_err)?;
            let mut rows = stmt
                .query(params![&owner, &sid, &agent, limit])
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            while let Some(r) = rows.next().map_err(map_sql_err)? {
                let status_s: String = r.get(4).map_err(map_sql_err)?;
                let status = match status_s.as_str() {
                    "queued" => InboxStatus::Queued,
                    "consumed" => InboxStatus::Consumed,
                    other => {
                        return Err(StoreError::Corrupt(format!(
                            "unknown inbox status: {other}"
                        )));
                    }
                };
                out.push(InboxMessageEntry {
                    owner: owner.clone(),
                    session_id: sid.clone(),
                    agent: agent.clone(),
                    message_op: r.get(0).map_err(map_sql_err)?,
                    ordinal: r.get::<_, i64>(1).map_err(map_sql_err)? as u64,
                    receipt_seq: r.get::<_, i64>(2).map_err(map_sql_err)? as u64,
                    input_hash: decode_digest32(r.get(3).map_err(map_sql_err)?)?,
                    status,
                    carrier: r
                        .get::<_, Option<Vec<u8>>>(5)
                        .map_err(map_sql_err)?
                        .map(decode_digest32)
                        .transpose()?,
                    dialogue_bytes: r.get(6).map_err(map_sql_err)?,
                });
            }
            Ok(out)
        })
        .await
    }

    async fn apply_inbox_batch(
        &self,
        batch: microcrab_storage::ir::InboxBatchCommit,
    ) -> StoreResult<()> {
        let next_db_ordinal = batch
            .next_ordinal
            .checked_add(1)
            .ok_or_else(|| StoreError::InvalidInput("inbox next_ordinal overflow".into()))?;
        let mut seen_ops = std::collections::HashSet::with_capacity(batch.rows.len());
        let mut seen_ords = std::collections::HashSet::with_capacity(batch.rows.len());
        for row in &batch.rows {
            validate_id("message_op", &row.message_op)?;
            if row.ordinal == 0
                || row.ordinal > batch.next_ordinal
                || !seen_ops.insert(row.message_op.as_str())
                || !seen_ords.insert(row.ordinal)
            {
                return Err(StoreError::InvalidInput(
                    "invalid inbox batch receipt".into(),
                ));
            }
        }
        let cap = self.frame_cap();
        self.run_write(move |tx| {
            require_live_session_tx(tx, &batch.owner.owner, &batch.session_id, true)?;
            let head: Option<(String, i64, i64)> = tx
                .query_row(
                    "SELECT agent, rev, next_ordinal FROM inbox_heads WHERE owner = ?1 AND sid = ?2",
                    params![&batch.owner.owner, &batch.session_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(map_sql_err)?;
            if let Some((ref a, _, _)) = head
                && a != &batch.agent
            {
                return Err(StoreError::DeniedScope("inbox agent mismatch".into()));
            }
            let prior_rev = head.as_ref().map_or(0, |h| h.1 as u64);
            let prior_high_water = head.as_ref().map_or(0, |h| (h.2 as u64).saturating_sub(1));
            let is_idempotent_retry = match batch.expected_rev {
                Some(exp) => {
                    if exp != prior_rev {
                        return Err(StoreError::Conflict("stale inbox rev".into()));
                    }
                    let expected_next = prior_rev
                        .checked_add(1)
                        .ok_or_else(|| StoreError::Conflict("inbox revision overflow".into()))?;
                    if batch.next_rev != expected_next {
                        return Err(StoreError::Conflict("stale inbox rev".into()));
                    }
                    false
                }
                None if batch.next_rev == prior_rev => {
                    if batch.next_ordinal != prior_high_water {
                        return Err(StoreError::Conflict("stale inbox ordinal".into()));
                    }
                    true
                }
                None => {
                    let expected_next = prior_rev
                        .checked_add(1)
                        .ok_or_else(|| StoreError::Conflict("inbox revision overflow".into()))?;
                    if batch.next_rev != expected_next {
                        return Err(StoreError::Conflict("stale inbox rev".into()));
                    }
                    false
                }
            };
            if batch.next_ordinal < prior_high_water {
                return Err(StoreError::Conflict("communication ordinal cannot regress".into()));
            }
            let db_count: usize = if batch.complete {
                tx.query_row(
                    "SELECT COUNT(*) FROM inbox_messages WHERE owner = ?1 AND sid = ?2",
                    params![&batch.owner.owner, &batch.session_id],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(map_sql_err)? as usize
            } else {
                0
            };
            let mut writes = WriteCounts::zero();
            let domain = ContentDomain::Session {
                owner: batch.owner.owner.clone(),
                session_id: batch.session_id.clone(),
            };
            let mut order: Vec<usize> = (0..batch.rows.len()).collect();
            order.sort_by_key(|&i| batch.rows[i].ordinal);
            let mut matched_existing = 0usize;
            let mut to_consume: Vec<&str> = Vec::new();
            let mut to_insert: Vec<&microcrab_storage::ir::InboxBatchRow> = Vec::new();
            for idx in order {
                let row = &batch.rows[idx];
                let existing: Option<(String, i64, Vec<u8>, String, Option<Vec<u8>>)> = tx
                    .query_row(
                        "SELECT agent, ordinal, input, status, dialogue FROM inbox_messages WHERE owner = ?1 AND sid = ?2 AND message_op = ?3",
                        params![&batch.owner.owner, &batch.session_id, &row.message_op],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )
                    .optional()
                    .map_err(map_sql_err)?;
                if let Some((prev_agent, prev_ord, prev_input, prev_status, prev_dialogue)) = existing {
                    matched_existing += 1;
                    if prev_agent != batch.agent
                        || prev_ord as u64 != row.ordinal
                        || prev_input.as_slice() != row.input_hash.as_bytes()
                        || prev_dialogue != row.dialogue_bytes
                    {
                        return Err(StoreError::Conflict(
                            "communication receipt cannot be replaced".into(),
                        ));
                    }
                    if prev_status == "consumed" && row.status == InboxStatus::Queued {
                        return Err(StoreError::Conflict(
                            "stale inbox cannot revert consumed message".into(),
                        ));
                    }
                    if prev_status == "queued" && row.status == InboxStatus::Consumed {
                        if is_idempotent_retry {
                            return Err(StoreError::Conflict("stale inbox rev".into()));
                        }
                        to_consume.push(&row.message_op);
                    }
                } else {
                    if is_idempotent_retry {
                        return Err(StoreError::Conflict("stale inbox rev".into()));
                    }
                    if !batch.complete && row.status == InboxStatus::Consumed {
                        return Err(StoreError::Conflict(
                            "cannot consume missing communication receipt".into(),
                        ));
                    }
                    if row.ordinal <= prior_high_water {
                        return Err(StoreError::Conflict(
                            "new communication receipt must advance the arrival ordinal".into(),
                        ));
                    }
                    if row.status == InboxStatus::Queued && row.carrier_bytes.is_none() {
                        return Err(StoreError::InvalidInput(
                            "queued inbox message requires carrier payload".into(),
                        ));
                    }
                    to_insert.push(row);
                }
            }
            if batch.complete && matched_existing != db_count {
                return Err(StoreError::Conflict(
                    "communication receipt cannot be forgotten".into(),
                ));
            }
            if !is_idempotent_retry && to_insert.is_empty() && batch.next_ordinal > prior_high_water {
                return Err(StoreError::Conflict(
                    "communication ordinal cannot advance without a new receipt".into(),
                ));
            }
            let has_change =
                !to_insert.is_empty() || !to_consume.is_empty() || (head.is_none() && batch.complete);
            if is_idempotent_retry || !has_change {
                return Ok(());
            }
            // Update/insert `inbox_heads` first inside the transaction so new
            // `inbox_messages` rows satisfy the FK `(owner, sid) -> inbox_heads`.
            if head.is_some() {
                tx.execute(
                    "UPDATE inbox_heads SET rev = ?1, next_ordinal = ?2 WHERE owner = ?3 AND sid = ?4 AND rev = ?5",
                    params![
                        batch.next_rev as i64,
                        next_db_ordinal as i64,
                        &batch.owner.owner,
                        &batch.session_id,
                        prior_rev as i64,
                    ],
                )
                .map_err(map_sql_err)?;
            } else {
                tx.execute(
                    "INSERT INTO inbox_heads(owner, sid, agent, rev, next_ordinal) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        &batch.owner.owner,
                        &batch.session_id,
                        &batch.agent,
                        batch.next_rev as i64,
                        next_db_ordinal as i64,
                    ],
                )
                .map_err(map_sql_err)?;
            }
            for op in to_consume {
                tx.execute(
                    "UPDATE inbox_messages SET status = 'consumed', carrier = NULL WHERE owner = ?1 AND sid = ?2 AND message_op = ?3",
                    params![&batch.owner.owner, &batch.session_id, op],
                )
                .map_err(map_sql_err)?;
            }
            if !to_insert.is_empty() {
                let mut next_receipt_seq: u64 = tx
                    .query_row(
                        "SELECT COALESCE(MAX(receipt_seq), 0) FROM inbox_messages WHERE owner = ?1 AND sid = ?2",
                        params![&batch.owner.owner, &batch.session_id],
                        |r| r.get::<_, i64>(0),
                    )
                    .map_err(map_sql_err)? as u64;
                for row in to_insert {
                    let (status_s, carrier_blob) = match row.status {
                        InboxStatus::Queued => {
                            let bytes = row.carrier_bytes.as_deref().ok_or_else(|| {
                                StoreError::InvalidInput(
                                    "queued inbox message requires carrier payload".into(),
                                )
                            })?;
                            let digest = put_content_tx(tx, &domain, bytes, cap, &mut writes)?.digest;
                            ("queued", Some(digest.as_bytes().to_vec()))
                        }
                        InboxStatus::Consumed => ("consumed", None),
                    };
                    next_receipt_seq = next_receipt_seq
                        .checked_add(1)
                        .ok_or_else(|| StoreError::Conflict("inbox receipt_seq overflow".into()))?;
                    tx.execute(
                        "INSERT INTO inbox_messages(owner, sid, agent, message_op, ordinal, receipt_seq, input, status, carrier, dialogue) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                        params![
                            &batch.owner.owner,
                            &batch.session_id,
                            &batch.agent,
                            &row.message_op,
                            row.ordinal as i64,
                            next_receipt_seq as i64,
                            row.input_hash.as_bytes().as_slice(),
                            status_s,
                            carrier_blob,
                            &row.dialogue_bytes,
                        ],
                    )
                    .map_err(map_sql_err)?;
                }
            }
            Ok(())
        })
        .await
    }
}

#[async_trait]
impl DialogueReplyPort for SqliteStorageInstance {
    async fn transition_reply(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: &str,
        reply_id: String,
        expected_rev: u64,
        next_state: String,
        body_bytes: &[u8],
    ) -> StoreResult<CommitOutcome<DialogueReplyEntry>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        let agent = agent.to_owned();
        let bytes = body_bytes.to_vec();
        let cap = self.frame_cap();
        self.run_write(move |tx| {
            let _ = require_live_session_tx(tx, &owner, &sid, true)?;
            let current: Option<i64> = tx
                .query_row(
                    "SELECT rev FROM dialogue_replies WHERE owner = ?1 AND sid = ?2 AND reply = ?3",
                    params![owner, sid, reply_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sql_err)?;
            let cur_rev = current.unwrap_or(0);
            if cur_rev as u64 != expected_rev {
                return Err(StoreError::Conflict(format!(
                    "stale reply rev: expected {expected_rev}, actual {cur_rev}"
                )));
            }
            let mut writes = WriteCounts::zero();
            let domain = ContentDomain::Session {
                owner: owner.clone(),
                session_id: sid.clone(),
            };
            let body = put_content_tx(tx, &domain, &bytes, cap, &mut writes)?.digest;
            let next_rev = cur_rev + 1;
            if current.is_some() {
                tx.execute(
                    "UPDATE dialogue_replies SET rev = ?1, state = ?2, body = ?3 WHERE owner = ?4 AND sid = ?5 AND reply = ?6",
                    params![next_rev, next_state, body.as_bytes().as_slice(), owner, sid, reply_id],
                )
                .map_err(map_sql_err)?;
                writes.rows_updated += 1;
            } else {
                tx.execute(
                    "INSERT INTO dialogue_replies(owner, sid, agent, reply, rev, state, body) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![owner, sid, agent, reply_id, next_rev, next_state, body.as_bytes().as_slice()],
                )
                .map_err(map_sql_err)?;
                writes.rows_inserted += 1;
            }
            Ok(CommitOutcome {
                value: DialogueReplyEntry {
                    owner,
                    session_id: sid,
                    agent,
                    reply_id,
                    rev: next_rev as u64,
                    state: next_state,
                    body,
                },
                replayed: false,
                writes,
            })
        })
        .await
    }
}

struct EventWrite {
    key: StreamKey,
    expected_seq: u64,
    origin: String,
    input_hash: Digest32,
    body_bytes: Vec<u8>,
    extra_blobs: Vec<Vec<u8>>,
    event_kind: String,
    prev_hash: Option<Digest32>,
    record_hash: Option<Digest32>,
    attempt: Option<String>,
    occurred_ms: u64,
    metrics_bytes: Option<Vec<u8>>,
    display_blocks: Vec<DisplayBlockEntry>,
    display_links: Vec<DisplayLinkEntry>,
    checkpoint_bytes: Option<Vec<u8>>,
}

fn append_event_tx(
    tx: &rusqlite::Transaction<'_>,
    cap: usize,
    item: EventWrite,
) -> StoreResult<CommitOutcome<(StreamHeadEntry, StreamEventEntry)>> {
    let EventWrite {
        key,
        expected_seq,
        origin,
        input_hash,
        body_bytes,
        extra_blobs,
        event_kind,
        prev_hash,
        record_hash,
        attempt,
        occurred_ms,
        metrics_bytes,
        display_blocks,
        display_links,
        checkpoint_bytes,
    } = item;
    require_live_session_tx(tx, &key.owner, &key.session_id, true)?;
    key.validate_display(attempt.as_deref(), &display_blocks, &display_links)?;
    let kind_s = stream_kind_str(key.kind);

    let existing = tx
        .prepare_cached(
            "SELECT seq, input, body, event_kind, prev_hash, record_hash, attempt, occurred, metrics FROM stream_events WHERE owner = ?1 AND sid = ?2 AND kind = ?3 AND ledger = ?4 AND origin = ?5",
        )
        .map_err(map_sql_err)?
        .query_row(
            params![key.owner, key.session_id, kind_s, key.ledger, origin],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<Vec<u8>>>(4)?,
                    r.get::<_, Option<Vec<u8>>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, Option<Vec<u8>>>(8)?,
                ))
            },
        )
        .optional()
        .map_err(map_sql_err)?;
    if let Some((seq, inp, body, ek, ph, rh, att, occ, met)) = existing {
        if inp.as_slice() != input_hash.as_bytes() || ek != event_kind {
            return Err(StoreError::Conflict(
                "stream origin bound to different input/event_kind".into(),
            ));
        }
        let head = load_stream_head(tx, &key)?
            .ok_or_else(|| StoreError::Corrupt("event without stream head".into()))?;
        return Ok(CommitOutcome {
            value: (
                head,
                StreamEventEntry {
                    key,
                    seq: seq as u64,
                    origin,
                    input_hash,
                    body: decode_digest32(body)?,
                    event_kind: ek,
                    prev_hash: ph.map(decode_digest32).transpose()?,
                    record_hash: rh.map(decode_digest32).transpose()?,
                    epoch: None,
                    turn_no: None,
                    round_no: None,
                    call_id: None,
                    request_hash: None,
                    attempt: att,
                    occurred_ms: occ as u64,
                    metrics_bytes: met,
                },
            ),
            replayed: true,
            writes: WriteCounts::zero(),
        });
    }

    let prior = load_stream_head(tx, &key)?;
    let cur_seq = prior.as_ref().map_or(0, |h| h.seq);
    if cur_seq != expected_seq {
        return Err(StoreError::Conflict(format!(
            "stale stream seq: expected {expected_seq}, actual {cur_seq}"
        )));
    }
    let mut writes = WriteCounts::zero();
    let domain = ContentDomain::Session {
        owner: key.owner.clone(),
        session_id: key.session_id.clone(),
    };
    let body = put_content_tx(tx, &domain, &body_bytes, cap, &mut writes)?.digest;
    for blob in &extra_blobs {
        let _ = put_content_tx(tx, &domain, blob, cap, &mut writes)?;
    }
    let has_new_checkpoint = checkpoint_bytes.is_some();
    let checkpoint = match checkpoint_bytes {
        Some(b) => Some(put_content_tx(tx, &domain, &b, cap, &mut writes)?.digest),
        None => prior.as_ref().and_then(|h| h.checkpoint),
    };
    let next_seq = cur_seq + 1;
    let next_chain = record_hash.or_else(|| prior.as_ref().and_then(|h| h.chain));
    let next_cp_seq = if has_new_checkpoint && key.kind == StreamKind::Display {
        Some(next_seq)
    } else {
        prior.as_ref().and_then(|h| h.checkpoint_seq)
    };
    let dash_through = prior.as_ref().and_then(|h| h.dashboard_through);

    if prior.is_some() {
        tx.prepare_cached(
            "UPDATE streams SET seq = ?1, chain = ?2, checkpoint_seq = ?3, checkpoint = ?4 WHERE owner = ?5 AND sid = ?6 AND kind = ?7 AND ledger = ?8",
        )
        .map_err(map_sql_err)?
        .execute(params![
            next_seq as i64,
            next_chain.map(|d| d.0.to_vec()),
            next_cp_seq.map(|v| v as i64),
            checkpoint.map(|d| d.0.to_vec()),
            key.owner,
            key.session_id,
            kind_s,
            key.ledger
        ])
        .map_err(map_sql_err)?;
        writes.rows_updated += 1;
    } else {
        tx.prepare_cached(
            "INSERT INTO streams(owner, sid, kind, ledger, seq, chain, checkpoint_seq, checkpoint, dashboard_through) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL)",
        )
        .map_err(map_sql_err)?
        .execute(params![
            key.owner,
            key.session_id,
            kind_s,
            key.ledger,
            next_seq as i64,
            next_chain.map(|d| d.0.to_vec()),
            next_cp_seq.map(|v| v as i64),
            checkpoint.map(|d| d.0.to_vec()),
        ])
        .map_err(map_sql_err)?;
        writes.rows_inserted += 1;
    }
    tx.prepare_cached(
        "INSERT INTO stream_events(owner, sid, kind, ledger, seq, origin, input, body, event_kind, prev_hash, record_hash, attempt, occurred, metrics) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
    )
    .map_err(map_sql_err)?
    .execute(params![
        key.owner,
        key.session_id,
        kind_s,
        key.ledger,
        next_seq as i64,
        origin,
        input_hash.as_bytes().as_slice(),
        body.as_bytes().as_slice(),
        event_kind,
        prev_hash.map(|d| d.0.to_vec()),
        record_hash.map(|d| d.0.to_vec()),
        attempt,
        occurred_ms as i64,
        metrics_bytes,
    ])
    .map_err(map_sql_err)?;
    writes.rows_inserted += 1;

    if key.kind == StreamKind::Display {
        for b in display_blocks {
            tx.prepare_cached(
                "INSERT INTO display_blocks(owner, sid, block, parent_block, block_type, content_ref, content_bytes, seq, occurred, attempt, stream_key, origin_scope) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(owner, sid, block) DO UPDATE SET parent_block=excluded.parent_block, block_type=excluded.block_type, content_ref=excluded.content_ref, content_bytes=excluded.content_bytes, seq=excluded.seq, occurred=excluded.occurred, attempt=excluded.attempt, stream_key=excluded.stream_key, origin_scope=excluded.origin_scope",
            )
            .map_err(map_sql_err)?
            .execute(params![
                b.owner,
                b.session_id,
                b.block_id,
                b.parent_block,
                b.block_type,
                b.content_ref,
                b.content_bytes as i64,
                b.seq as i64,
                b.occurred_ms as i64,
                b.attempt,
                b.stream_key,
                b.origin_scope,
            ])
            .map_err(map_sql_err)?;
            writes.rows_inserted += 1;
        }
        for l in display_links {
            if l.kind == DisplayLinkKind::SelectionIntent
                && l.intent_bytes.is_none()
                && l.target.is_none()
            {
                tx.prepare_cached(
                    "DELETE FROM display_links WHERE owner=?1 AND sid=?2 AND kind='selection_intent' AND link_key=?3",
                )
                .map_err(map_sql_err)?
                .execute(params![key.owner, key.session_id, l.link_key])
                .map_err(map_sql_err)?;
                continue;
            }
            tx.prepare_cached(
                "INSERT INTO display_links(owner, sid, kind, link_key, target, intent) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(owner, sid, kind, link_key) DO UPDATE SET target=excluded.target, intent=excluded.intent",
            )
            .map_err(map_sql_err)?
            .execute(params![
                l.owner,
                l.session_id,
                display_link_kind_str(l.kind),
                l.link_key,
                l.target,
                l.intent_bytes,
            ])
            .map_err(map_sql_err)?;
            writes.rows_inserted += 1;
        }
    }

    Ok(CommitOutcome {
        value: (
            StreamHeadEntry {
                key: key.clone(),
                seq: next_seq,
                chain: next_chain,
                checkpoint_seq: next_cp_seq,
                checkpoint,
                dashboard_through: dash_through,
            },
            StreamEventEntry {
                key,
                seq: next_seq,
                origin,
                input_hash,
                body,
                event_kind,
                prev_hash,
                record_hash,
                epoch: None,
                turn_no: None,
                round_no: None,
                call_id: None,
                request_hash: None,
                attempt,
                occurred_ms,
                metrics_bytes,
            },
        ),
        replayed: false,
        writes,
    })
}

impl SqliteStorageInstance {
    #[allow(clippy::too_many_arguments)]
    async fn append_event_with_blobs(
        &self,
        key: StreamKey,
        expected_seq: u64,
        origin: String,
        input_hash: Digest32,
        body_bytes: &[u8],
        extra_blobs: Vec<Vec<u8>>,
        event_kind: String,
        prev_hash: Option<Digest32>,
        record_hash: Option<Digest32>,
        attempt: Option<String>,
        occurred_ms: u64,
        metrics_bytes: Option<Vec<u8>>,
        display_blocks: Vec<DisplayBlockEntry>,
        display_links: Vec<DisplayLinkEntry>,
        checkpoint_bytes: Option<Vec<u8>>,
    ) -> StoreResult<CommitOutcome<(StreamHeadEntry, StreamEventEntry)>> {
        key.validate()?;
        validate_id("origin", &origin)?;
        let item = EventWrite {
            key,
            expected_seq,
            origin,
            input_hash,
            body_bytes: body_bytes.to_vec(),
            extra_blobs,
            event_kind,
            prev_hash,
            record_hash,
            attempt,
            occurred_ms,
            metrics_bytes,
            display_blocks,
            display_links,
            checkpoint_bytes,
        };
        let cap = self.frame_cap();
        self.run_write(move |tx| append_event_tx(tx, cap, item))
            .await
    }
}

#[async_trait]
impl StreamPort for SqliteStorageInstance {
    async fn append_event(
        &self,
        key: StreamKey,
        expected_seq: u64,
        origin: String,
        input_hash: Digest32,
        body_bytes: &[u8],
        event_kind: String,
        prev_hash: Option<Digest32>,
        record_hash: Option<Digest32>,
        attempt: Option<String>,
        occurred_ms: u64,
        metrics_bytes: Option<Vec<u8>>,
        display_blocks: Vec<DisplayBlockEntry>,
        display_links: Vec<DisplayLinkEntry>,
        checkpoint_bytes: Option<Vec<u8>>,
    ) -> StoreResult<CommitOutcome<(StreamHeadEntry, StreamEventEntry)>> {
        self.append_event_with_blobs(
            key,
            expected_seq,
            origin,
            input_hash,
            body_bytes,
            Vec::new(),
            event_kind,
            prev_hash,
            record_hash,
            attempt,
            occurred_ms,
            metrics_bytes,
            display_blocks,
            display_links,
            checkpoint_bytes,
        )
        .await
    }

    async fn get_head(&self, key: &StreamKey) -> StoreResult<Option<StreamHeadEntry>> {
        key.validate()?;
        let key = key.clone();
        self.run_read(move |conn| load_stream_head(conn, &key))
            .await
    }

    async fn read_events(
        &self,
        key: &StreamKey,
        after_seq: u64,
        limit: usize,
    ) -> StoreResult<Vec<StreamEventEntry>> {
        key.validate()?;
        let key = key.clone();
        self.run_read(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT seq, origin, input, body, event_kind, prev_hash, record_hash, attempt, occurred, metrics FROM stream_events WHERE owner = ?1 AND sid = ?2 AND kind = ?3 AND ledger = ?4 AND seq > ?5 ORDER BY seq ASC LIMIT ?6",
                )
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map(
                    params![
                        key.owner,
                        key.session_id,
                        stream_kind_str(key.kind),
                        key.ledger,
                        after_seq as i64,
                        limit as i64
                    ],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Vec<u8>>(2)?,
                            r.get::<_, Vec<u8>>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, Option<Vec<u8>>>(5)?,
                            r.get::<_, Option<Vec<u8>>>(6)?,
                            r.get::<_, Option<String>>(7)?,
                            r.get::<_, i64>(8)?,
                            r.get::<_, Option<Vec<u8>>>(9)?,
                        ))
                    },
                )
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for row in rows {
                let (seq, origin, inp, body, event_kind, ph, rh, attempt, occ, met) =
                    row.map_err(map_sql_err)?;
                out.push(StreamEventEntry {
                    key: key.clone(),
                    seq: seq as u64,
                    origin,
                    input_hash: decode_digest32(inp)?,
                    body: decode_digest32(body)?,
                    event_kind,
                    prev_hash: ph.map(decode_digest32).transpose()?,
                    record_hash: rh.map(decode_digest32).transpose()?,
                    epoch: None,
                    turn_no: None,
                    round_no: None,
                    call_id: None,
                    request_hash: None,
                    attempt,
                    occurred_ms: occ as u64,
                    metrics_bytes: met,
                });
            }
            Ok(out)
        })
        .await
    }

    async fn advance_usage_checkpoint(
        &self,
        key: &StreamKey,
        expected_checkpoint_seq: u64,
        new_checkpoint_seq: u64,
        summary_bytes: &[u8],
    ) -> StoreResult<CommitOutcome<StreamHeadEntry>> {
        key.validate()?;
        if key.kind != StreamKind::Usage {
            return Err(StoreError::InvalidInput(
                "usage checkpoint applies only to usage streams".into(),
            ));
        }
        let key = key.clone();
        let bytes = summary_bytes.to_vec();
        let cap = self.frame_cap();
        self.run_write(move |tx| {
            require_live_session_tx(tx, &key.owner, &key.session_id, true)?;
            let mut head = load_stream_head(tx, &key)?
                .ok_or_else(|| StoreError::NotFound("usage stream not found".into()))?;
            if let Some(replay) = head.check_usage_checkpoint(
                expected_checkpoint_seq,
                new_checkpoint_seq,
                &bytes,
            )? {
                return Ok(replay);
            }
            let mut writes = WriteCounts::zero();
            let domain = ContentDomain::Session {
                owner: key.owner.clone(),
                session_id: key.session_id.clone(),
            };
            let digest = put_content_tx(tx, &domain, &bytes, cap, &mut writes)?.digest;
            tx.execute(
                "UPDATE streams SET checkpoint_seq = ?1, checkpoint = ?2 WHERE owner = ?3 AND sid = ?4 AND kind = 'usage' AND ledger = ?5",
                params![
                    new_checkpoint_seq as i64,
                    digest.as_bytes().as_slice(),
                    key.owner,
                    key.session_id,
                    key.ledger
                ],
            )
            .map_err(map_sql_err)?;
            writes.rows_updated += 1;
            head.checkpoint_seq = Some(new_checkpoint_seq);
            head.checkpoint = Some(digest);
            Ok(CommitOutcome {
                value: head,
                replayed: false,
                writes,
            })
        })
        .await
    }

    async fn read_display_block(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        block_id: &str,
    ) -> StoreResult<Option<DisplayBlockEntry>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        let bid = block_id.to_owned();
        self.run_read(move |conn| {
            let row = conn
                .query_row(
                    "SELECT parent_block, block_type, content_ref, content_bytes, seq, occurred, attempt, stream_key, origin_scope FROM display_blocks WHERE owner = ?1 AND sid = ?2 AND block = ?3",
                    params![owner, sid, bid],
                    |r| {
                        Ok((
                            r.get::<_, Option<String>>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, i64>(3)?,
                            r.get::<_, i64>(4)?,
                            r.get::<_, i64>(5)?,
                            r.get::<_, String>(6)?,
                            r.get::<_, String>(7)?,
                            r.get::<_, Option<Vec<u8>>>(8)?,
                        ))
                    },
                )
                .optional()
                .map_err(map_sql_err)?;
            Ok(row.map(
                |(parent_block, block_type, content_ref, content_bytes, seq, occ, attempt, stream_key, origin_scope)| {
                    DisplayBlockEntry {
                        owner,
                        session_id: sid,
                        block_id: bid,
                        parent_block,
                        block_type,
                        content_ref,
                        content_bytes: content_bytes as u64,
                        seq: seq as u64,
                        occurred_ms: occ as u64,
                        attempt,
                        stream_key,
                        origin_scope,
                    }
                },
            ))
        })
        .await
    }

    async fn read_display_link(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        kind: DisplayLinkKind,
        link_key: &str,
    ) -> StoreResult<Option<DisplayLinkEntry>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        let kind_s = display_link_kind_str(kind).to_owned();
        let lk = link_key.to_owned();
        self.run_read(move |conn| {
            let row = conn
                .query_row(
                    "SELECT target, intent FROM display_links WHERE owner = ?1 AND sid = ?2 AND kind = ?3 AND link_key = ?4",
                    params![owner, sid, kind_s, lk],
                    |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<Vec<u8>>>(1)?)),
                )
                .optional()
                .map_err(map_sql_err)?;
            Ok(row.map(|(target, intent_bytes)| DisplayLinkEntry {
                owner,
                session_id: sid,
                kind,
                link_key: lk,
                target,
                intent_bytes,
            }))
        })
        .await
    }

    async fn append_segmented_event(
        &self,
        event: microcrab_storage::ir::SegmentedEvent<'_>,
    ) -> StoreResult<CommitOutcome<(StreamHeadEntry, StreamEventEntry)>> {
        let fields = event.details.for_stream(event.key.kind, event.input_hash)?;
        self.append_event_with_blobs(
            event.key,
            event.expected_seq,
            event.origin,
            event.input_hash,
            event.envelope_bytes,
            event.extra_blobs,
            fields.event_kind,
            fields.prev_hash,
            fields.record_hash,
            fields.attempt,
            event.occurred_ms,
            None,
            fields.blocks,
            fields.links,
            fields.checkpoint,
        )
        .await
    }

    async fn append_segmented_events_batch(
        &self,
        events: Vec<microcrab_storage::ir::OwnedSegmentedEvent>,
    ) -> StoreResult<Vec<CommitOutcome<(StreamHeadEntry, StreamEventEntry)>>> {
        if events.is_empty() {
            return Ok(Vec::new());
        }
        let mut items = Vec::with_capacity(events.len());
        for event in events {
            let microcrab_storage::ir::OwnedSegmentedEvent {
                key,
                expected_seq,
                origin,
                input_hash,
                envelope_bytes,
                extra_blobs,
                occurred_ms,
                details,
            } = event;
            key.validate()?;
            validate_id("origin", &origin)?;
            let fields = details.for_stream(key.kind, input_hash)?;
            items.push(EventWrite {
                key,
                expected_seq,
                origin,
                input_hash,
                body_bytes: envelope_bytes,
                extra_blobs,
                event_kind: fields.event_kind,
                prev_hash: fields.prev_hash,
                record_hash: fields.record_hash,
                attempt: fields.attempt,
                occurred_ms,
                metrics_bytes: None,
                display_blocks: fields.blocks,
                display_links: fields.links,
                checkpoint_bytes: fields.checkpoint,
            });
        }
        let cap = self.frame_cap();
        self.run_write(move |tx| {
            let mut outcomes = Vec::with_capacity(items.len());
            for item in items {
                outcomes.push(append_event_tx(tx, cap, item)?);
            }
            Ok(outcomes)
        })
        .await
    }

    async fn list_display_blocks(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<DisplayBlockEntry>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        self.run_read(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT block, parent_block, block_type, content_ref, content_bytes, seq, occurred, attempt, stream_key, origin_scope \
                     FROM display_blocks WHERE owner = ?1 AND sid = ?2 ORDER BY seq ASC, block ASC",
                )
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map(params![&owner, &sid], |r| {
                    Ok(DisplayBlockEntry {
                        owner: owner.clone(),
                        session_id: sid.clone(),
                        block_id: r.get(0)?,
                        parent_block: r.get(1)?,
                        block_type: r.get(2)?,
                        content_ref: r.get(3)?,
                        content_bytes: r.get::<_, i64>(4)? as u64,
                        seq: r.get::<_, i64>(5)? as u64,
                        occurred_ms: r.get::<_, i64>(6)? as u64,
                        attempt: r.get(7)?,
                        stream_key: r.get(8)?,
                        origin_scope: r.get(9)?,
                    })
                })
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(rows)
        })
        .await
    }

    async fn list_display_links(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<DisplayLinkEntry>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        self.run_read(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT kind, link_key, target, intent FROM display_links WHERE owner = ?1 AND sid = ?2",
                )
                .map_err(map_sql_err)?;
            let mut rows = stmt.query(params![&owner, &sid]).map_err(map_sql_err)?;
            let mut out = Vec::new();
            while let Some(r) = rows.next().map_err(map_sql_err)? {
                let kind_s: String = r.get(0).map_err(map_sql_err)?;
                let kind = match kind_s.as_str() {
                    "checkpoint" => DisplayLinkKind::Checkpoint,
                    "attempt_parent" => DisplayLinkKind::AttemptParent,
                    "selection_intent" => DisplayLinkKind::SelectionIntent,
                    other => return Err(StoreError::Corrupt(format!("unknown display link kind: {other}"))),
                };
                out.push(DisplayLinkEntry {
                    owner: owner.clone(),
                    session_id: sid.clone(),
                    kind,
                    link_key: r.get(1).map_err(map_sql_err)?,
                    target: r.get(2).map_err(map_sql_err)?,
                    intent_bytes: r.get(3).map_err(map_sql_err)?,
                });
            }
            Ok(out)
        })
        .await
    }
}
