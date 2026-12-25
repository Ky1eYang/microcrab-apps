//! PostgreSQL `InboxPort` and `StreamPort` implementations.

use super::{PostgresStorageInstance, map_pg_err, put_content_pg, require_live_session_pg};
use crate::storage::domain::dialogue_reply::{DialogueReplyEntry, DialogueReplyPort};
use crate::storage::sql::codecs::{decode_digest32, display_link_kind_str, stream_kind_str};
use async_trait::async_trait;
use microcrab_storage::ir::*;
use tokio_postgres::GenericClient;

async fn load_inbox_head<C: GenericClient>(
    c: &C,
    owner: &str,
    sid: &str,
    for_update: bool,
) -> StoreResult<Option<InboxHeadEntry>> {
    let sql = if for_update {
        "SELECT agent, rev, next_ordinal FROM inbox_heads WHERE owner=$1 AND sid=$2 FOR UPDATE"
    } else {
        "SELECT agent, rev, next_ordinal FROM inbox_heads WHERE owner=$1 AND sid=$2"
    };
    let row = c
        .query_opt(sql, &[&owner, &sid])
        .await
        .map_err(map_pg_err)?;
    Ok(row.map(|r| {
        crate::storage::sql::rows::inbox_head_from_row(
            owner.to_owned(),
            sid.to_owned(),
            r.get(0),
            r.get(1),
            r.get(2),
        )
    }))
}

async fn load_inbox_message<C: GenericClient>(
    c: &C,
    owner: &str,
    sid: &str,
    message_op: &str,
) -> StoreResult<Option<InboxMessageEntry>> {
    let row = c
        .query_opt(
            "SELECT agent, ordinal, receipt_seq, input, status, carrier, dialogue FROM inbox_messages WHERE owner=$1 AND sid=$2 AND message_op=$3",
            &[&owner, &sid, &message_op],
        )
        .await
        .map_err(map_pg_err)?;
    let Some(r) = row else {
        return Ok(None);
    };
    Ok(Some(crate::storage::sql::rows::inbox_message_from_row(
        owner.to_owned(),
        sid.to_owned(),
        r.get(0),
        message_op.to_owned(),
        r.get(1),
        r.get(2),
        r.get(3),
        &r.get::<_, String>(4),
        r.get(5),
        r.get(6),
    )?))
}

async fn load_stream_head<C: GenericClient>(
    c: &C,
    key: &StreamKey,
    for_update: bool,
) -> StoreResult<Option<StreamHeadEntry>> {
    let sql = if for_update {
        "SELECT seq, chain, checkpoint_seq, checkpoint, dashboard_through FROM streams WHERE owner=$1 AND sid=$2 AND kind=$3 AND ledger=$4 FOR UPDATE"
    } else {
        "SELECT seq, chain, checkpoint_seq, checkpoint, dashboard_through FROM streams WHERE owner=$1 AND sid=$2 AND kind=$3 AND ledger=$4"
    };
    let row = c
        .query_opt(
            sql,
            &[
                &key.owner,
                &key.session_id,
                &stream_kind_str(key.kind),
                &key.ledger,
            ],
        )
        .await
        .map_err(map_pg_err)?;
    let Some(r) = row else {
        return Ok(None);
    };
    let chain: Option<Vec<u8>> = r.get(1);
    let cp: Option<Vec<u8>> = r.get(3);
    Ok(Some(StreamHeadEntry {
        key: key.clone(),
        seq: r.get::<_, i64>(0) as u64,
        chain: chain.map(decode_digest32).transpose()?,
        checkpoint_seq: r.get::<_, Option<i64>>(2).map(|v| v as u64),
        checkpoint: cp.map(decode_digest32).transpose()?,
        dashboard_through: r.get::<_, Option<i64>>(4).map(|v| v as u64),
    }))
}

#[async_trait]
impl InboxPort for PostgresStorageInstance {
    async fn init_agent(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: String,
    ) -> StoreResult<CommitOutcome<InboxHeadEntry>> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let _ = require_live_session_pg(&tx, &owner.owner, session_id, true).await?;
        let inserted = tx
            .execute(
                "INSERT INTO inbox_heads(owner, sid, agent, rev, next_ordinal) VALUES ($1,$2,$3,0,1) ON CONFLICT (owner, sid) DO NOTHING",
                &[&owner.owner, &session_id, &agent],
            )
            .await
            .map_err(map_pg_err)?;
        let head = load_inbox_head(&tx, &owner.owner, session_id, false)
            .await?
            .ok_or_else(|| StoreError::Corrupt("inbox head vanished".into()))?;
        if head.agent != agent {
            return Err(StoreError::Conflict(
                "inbox bound to different agent".into(),
            ));
        }
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: head,
            replayed: inserted == 0,
            writes: WriteCounts {
                rows_inserted: inserted,
                ..WriteCounts::zero()
            },
        })
    }

    async fn get_head(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<InboxHeadEntry>> {
        let client = self.acquire().await?;
        load_inbox_head(&*client, &owner.owner, session_id, false).await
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
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        #[cfg(test)]
        use crate::storage::load_metrics::start;
        #[cfg(test)]
        let epoch = start("pg_epoch_for_share");
        self.check_writer_epoch(&tx).await?;
        #[cfg(test)]
        drop(epoch);
        #[cfg(test)]
        let session = start("pg_session_for_share");
        let _ = require_live_session_pg(&tx, &owner.owner, session_id, true).await?;
        #[cfg(test)]
        drop(session);

        if let Some(existing) =
            load_inbox_message(&tx, &owner.owner, session_id, &message_op).await?
        {
            if existing.input_hash != input_hash || existing.agent != agent {
                return Err(StoreError::Conflict("message_op mismatch".into()));
            }
            let head = load_inbox_head(&tx, &owner.owner, session_id, false)
                .await?
                .ok_or_else(|| StoreError::Corrupt("missing inbox head".into()))?;
            return Ok(CommitOutcome {
                value: (head, existing),
                replayed: true,
                writes: WriteCounts::zero(),
            });
        }
        #[cfg(test)]
        let inbox = start("pg_inbox_for_update");
        let head = load_inbox_head(&tx, &owner.owner, session_id, true)
            .await?
            .ok_or_else(|| StoreError::NotFound("inbox head not initialized".into()))?;
        #[cfg(test)]
        drop(inbox);
        if head.agent != agent {
            return Err(StoreError::Conflict("inbox agent mismatch".into()));
        }
        let mut writes = WriteCounts::zero();
        let domain = ContentDomain::Session {
            owner: owner.owner.clone(),
            session_id: session_id.to_owned(),
        };
        #[cfg(test)]
        let content = start("pg_put_content_total");
        let carrier = put_content_pg(&tx, &domain, carrier_bytes, self.frame_cap(), &mut writes)
            .await?
            .digest;
        #[cfg(test)]
        drop(content);
        let ordinal = head.next_ordinal;
        let next_rev = head.rev + 1;
        let nrev_i = next_rev as i64;
        let ord_i = ordinal as i64;
        let nord_i = (ordinal + 1) as i64;
        let prev_i = head.rev as i64;
        let inp: &[u8] = input_hash.as_bytes();
        let c_slice: &[u8] = carrier.as_bytes();
        let d_opt: Option<&[u8]> = dialogue_bytes.as_deref();
        #[cfg(test)]
        let update = start("pg_head_update");
        tx.execute(
            "UPDATE inbox_heads SET rev=$1, next_ordinal=$2 WHERE owner=$3 AND sid=$4 AND rev=$5",
            &[&nrev_i, &nord_i, &owner.owner, &session_id, &prev_i],
        )
        .await
        .map_err(map_pg_err)?;
        #[cfg(test)]
        drop(update);
        #[cfg(test)]
        let insert = start("pg_message_insert");
        // The locked inbox head serializes both admission paths. Revision
        // also counts consumption, so only the receipt index defines sequence.
        tx.execute(
            "INSERT INTO inbox_messages(owner, sid, agent, message_op, ordinal, receipt_seq, input, status, carrier, dialogue) \
             VALUES ($1,$2,$3,$4,$5, \
                (SELECT COALESCE(MAX(receipt_seq), 0) + 1 FROM inbox_messages WHERE owner=$1 AND sid=$2), \
                $6,'queued',$7,$8)",
            &[&owner.owner, &session_id, &agent, &message_op, &ord_i, &inp, &c_slice, &d_opt],
        )
        .await
        .map_err(map_pg_err)?;
        #[cfg(test)]
        drop(insert);
        writes.rows_updated += 1;
        writes.rows_inserted += 1;
        let next_head = InboxHeadEntry {
            owner: owner.owner.clone(),
            session_id: session_id.to_owned(),
            agent: agent.to_owned(),
            rev: next_rev,
            next_ordinal: ordinal + 1,
        };
        let msg = load_inbox_message(&tx, &owner.owner, session_id, &message_op)
            .await?
            .ok_or_else(|| StoreError::Corrupt("inserted message vanished".into()))?;
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: (next_head, msg),
            replayed: false,
            writes,
        })
    }

    async fn consume_message(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        message_op: &str,
        expected_rev: u64,
    ) -> StoreResult<CommitOutcome<(InboxHeadEntry, InboxMessageEntry)>> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let _ = require_live_session_pg(&tx, &owner.owner, session_id, true).await?;
        let msg = load_inbox_message(&tx, &owner.owner, session_id, message_op)
            .await?
            .ok_or_else(|| StoreError::NotFound("message not found".into()))?;
        let head = load_inbox_head(&tx, &owner.owner, session_id, true)
            .await?
            .ok_or_else(|| StoreError::Corrupt("missing inbox head".into()))?;
        if msg.status == InboxStatus::Consumed {
            return Ok(CommitOutcome {
                value: (head, msg),
                replayed: true,
                writes: WriteCounts::zero(),
            });
        }
        if head.rev != expected_rev {
            return Err(StoreError::Conflict("stale inbox rev".into()));
        }
        let next_rev = head.rev + 1;
        let nrev_i = next_rev as i64;
        let erev_i = expected_rev as i64;
        tx.execute(
            "UPDATE inbox_messages SET status='consumed', carrier=NULL WHERE owner=$1 AND sid=$2 AND message_op=$3",
            &[&owner.owner, &session_id, &message_op],
        )
        .await
        .map_err(map_pg_err)?;
        tx.execute(
            "UPDATE inbox_heads SET rev=$1 WHERE owner=$2 AND sid=$3 AND rev=$4",
            &[&nrev_i, &owner.owner, &session_id, &erev_i],
        )
        .await
        .map_err(map_pg_err)?;
        let next_msg = load_inbox_message(&tx, &owner.owner, session_id, message_op)
            .await?
            .ok_or_else(|| StoreError::Corrupt("message vanished".into()))?;
        let next_head = InboxHeadEntry {
            rev: next_rev,
            ..head
        };
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: (next_head, next_msg),
            replayed: false,
            writes: WriteCounts {
                rows_updated: 2,
                ..WriteCounts::zero()
            },
        })
    }

    async fn get_message(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        message_op: &str,
    ) -> StoreResult<Option<InboxMessageEntry>> {
        let client = self.acquire().await?;
        load_inbox_message(&*client, &owner.owner, session_id, message_op).await
    }

    async fn list_queued(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<InboxMessageEntry>> {
        let client = self.acquire().await?;
        let rows = client
            .query(
                "SELECT message_op FROM inbox_messages WHERE owner=$1 AND sid=$2 AND status='queued' ORDER BY ordinal ASC",
                &[&owner.owner, &session_id],
            )
            .await
            .map_err(map_pg_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            if let Some(m) =
                load_inbox_message(&*client, &owner.owner, session_id, &r.get::<_, String>(0))
                    .await?
            {
                out.push(m);
            }
        }
        Ok(out)
    }

    async fn list_inbox_messages(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: &str,
        limit: Option<usize>,
    ) -> StoreResult<Vec<InboxMessageEntry>> {
        let client = self.acquire().await?;
        let limit = limit
            .and_then(|n| i64::try_from(n).ok())
            .unwrap_or(i64::MAX);
        let rows = client
            .query(
                "SELECT message_op, ordinal, receipt_seq, input, status, carrier, dialogue \
                 FROM inbox_messages WHERE owner = $1 AND sid = $2 AND agent = $3 \
                 ORDER BY ordinal ASC LIMIT $4",
                &[&owner.owner, &session_id, &agent, &limit],
            )
            .await
            .map_err(map_pg_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let status_s: String = r.get(4);
            let status = match status_s.as_str() {
                "queued" => InboxStatus::Queued,
                "consumed" => InboxStatus::Consumed,
                other => {
                    return Err(StoreError::Corrupt(format!(
                        "unknown inbox status: {other}"
                    )));
                }
            };
            let carrier: Option<Vec<u8>> = r.get(5);
            out.push(InboxMessageEntry {
                owner: owner.owner.clone(),
                session_id: session_id.to_owned(),
                agent: agent.to_owned(),
                message_op: r.get(0),
                ordinal: r.get::<_, i64>(1) as u64,
                receipt_seq: r.get::<_, i64>(2) as u64,
                input_hash: decode_digest32(r.get(3))?,
                status,
                carrier: carrier.map(decode_digest32).transpose()?,
                dialogue_bytes: r.get(6),
            });
        }
        Ok(out)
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
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        require_live_session_pg(&tx, &batch.owner.owner, &batch.session_id, true).await?;
        let head = tx
            .query_opt(
                "SELECT agent, rev, next_ordinal FROM inbox_heads WHERE owner = $1 AND sid = $2 FOR UPDATE",
                &[&batch.owner.owner, &batch.session_id],
            )
            .await
            .map_err(map_pg_err)?;
        if let Some(ref h) = head {
            let row_agent: String = h.get(0);
            if row_agent != batch.agent {
                return Err(StoreError::DeniedScope("inbox agent mismatch".into()));
            }
        }
        let prior_rev = head.as_ref().map_or(0, |h| h.get::<_, i64>(1) as u64);
        let prior_high_water = head
            .as_ref()
            .map_or(0, |h| (h.get::<_, i64>(2) as u64).saturating_sub(1));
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
            return Err(StoreError::Conflict(
                "communication ordinal cannot regress".into(),
            ));
        }
        let db_count: usize = if batch.complete {
            tx.query_one(
                "SELECT COUNT(*) FROM inbox_messages WHERE owner = $1 AND sid = $2",
                &[&batch.owner.owner, &batch.session_id],
            )
            .await
            .map_err(map_pg_err)?
            .get::<_, i64>(0) as usize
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
            let existing = tx
                .query_opt(
                    "SELECT agent, ordinal, input, status, dialogue FROM inbox_messages WHERE owner = $1 AND sid = $2 AND message_op = $3 FOR UPDATE",
                    &[&batch.owner.owner, &batch.session_id, &row.message_op],
                )
                .await
                .map_err(map_pg_err)?;
            if let Some(prev) = existing {
                matched_existing += 1;
                let prev_agent: String = prev.get(0);
                let prev_ord: i64 = prev.get(1);
                let prev_input: Vec<u8> = prev.get(2);
                let prev_status: String = prev.get(3);
                let prev_dialogue: Option<Vec<u8>> = prev.get(4);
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
        let nrev_i = batch.next_rev as i64;
        let nord_i = next_db_ordinal as i64;
        let prev_i = prior_rev as i64;
        if head.is_some() {
            tx.execute(
                "UPDATE inbox_heads SET rev = $1, next_ordinal = $2 WHERE owner = $3 AND sid = $4 AND rev = $5",
                &[&nrev_i, &nord_i, &batch.owner.owner, &batch.session_id, &prev_i],
            )
            .await
            .map_err(map_pg_err)?;
        } else {
            tx.execute(
                "INSERT INTO inbox_heads(owner, sid, agent, rev, next_ordinal) VALUES ($1, $2, $3, $4, $5)",
                &[&batch.owner.owner, &batch.session_id, &batch.agent, &nrev_i, &nord_i],
            )
            .await
            .map_err(map_pg_err)?;
        }
        for op in to_consume {
            tx.execute(
                "UPDATE inbox_messages SET status = 'consumed', carrier = NULL WHERE owner = $1 AND sid = $2 AND message_op = $3",
                &[&batch.owner.owner, &batch.session_id, &op],
            )
            .await
            .map_err(map_pg_err)?;
        }
        if !to_insert.is_empty() {
            let mut next_receipt_seq: u64 = tx
                .query_one(
                    "SELECT COALESCE(MAX(receipt_seq), 0) FROM inbox_messages WHERE owner = $1 AND sid = $2",
                    &[&batch.owner.owner, &batch.session_id],
                )
                .await
                .map_err(map_pg_err)?
                .get::<_, i64>(0) as u64;
            for row in to_insert {
                let (status_s, carrier_blob) = match row.status {
                    InboxStatus::Queued => {
                        let bytes = row.carrier_bytes.as_deref().ok_or_else(|| {
                            StoreError::InvalidInput(
                                "queued inbox message requires carrier payload".into(),
                            )
                        })?;
                        let digest =
                            put_content_pg(&tx, &domain, bytes, self.frame_cap(), &mut writes)
                                .await?
                                .digest;
                        ("queued", Some(digest.as_bytes().to_vec()))
                    }
                    InboxStatus::Consumed => ("consumed", None),
                };
                next_receipt_seq = next_receipt_seq
                    .checked_add(1)
                    .ok_or_else(|| StoreError::Conflict("inbox receipt_seq overflow".into()))?;
                let ord_i = row.ordinal as i64;
                let rseq_i = next_receipt_seq as i64;
                let inp_slice = row.input_hash.as_bytes().as_slice();
                let c_opt: Option<&[u8]> = carrier_blob.as_deref();
                let d_opt: Option<&[u8]> = row.dialogue_bytes.as_deref();
                tx.execute(
                    "INSERT INTO inbox_messages(owner, sid, agent, message_op, ordinal, receipt_seq, input, status, carrier, dialogue) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
                    &[
                        &batch.owner.owner,
                        &batch.session_id,
                        &batch.agent,
                        &row.message_op,
                        &ord_i,
                        &rseq_i,
                        &inp_slice,
                        &status_s,
                        &c_opt,
                        &d_opt,
                    ],
                )
                .await
                .map_err(map_pg_err)?;
            }
        }
        super::commit_write_pg(tx).await?;
        Ok(())
    }
}

#[async_trait]
impl DialogueReplyPort for PostgresStorageInstance {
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
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let _ = require_live_session_pg(&tx, &owner.owner, session_id, true).await?;
        let existing = tx
            .query_opt(
                "SELECT rev FROM dialogue_replies WHERE owner=$1 AND sid=$2 AND reply=$3 FOR UPDATE",
                &[&owner.owner, &session_id, &reply_id],
            )
            .await
            .map_err(map_pg_err)?;
        let cur_rev = existing.as_ref().map_or(0, |r| r.get::<_, i64>(0));
        if cur_rev as u64 != expected_rev {
            return Err(StoreError::Conflict("stale reply rev".into()));
        }
        let mut writes = WriteCounts::zero();
        let domain = ContentDomain::Session {
            owner: owner.owner.clone(),
            session_id: session_id.to_owned(),
        };
        let body = put_content_pg(&tx, &domain, body_bytes, self.frame_cap(), &mut writes)
            .await?
            .digest;
        let b_slice: &[u8] = body.as_bytes();
        let next_rev = cur_rev + 1;
        if existing.is_some() {
            tx.execute(
                "UPDATE dialogue_replies SET rev=$1, state=$2, body=$3 WHERE owner=$4 AND sid=$5 AND reply=$6",
                &[&next_rev, &next_state, &b_slice, &owner.owner, &session_id, &reply_id],
            )
            .await
            .map_err(map_pg_err)?;
            writes.rows_updated += 1;
        } else {
            tx.execute(
                "INSERT INTO dialogue_replies(owner, sid, agent, reply, rev, state, body) VALUES ($1,$2,$3,$4,$5,$6,$7)",
                &[&owner.owner, &session_id, &agent, &reply_id, &next_rev, &next_state, &b_slice],
            )
            .await
            .map_err(map_pg_err)?;
            writes.rows_inserted += 1;
        }
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: DialogueReplyEntry {
                owner: owner.owner.clone(),
                session_id: session_id.to_owned(),
                agent: agent.to_owned(),
                reply_id,
                rev: next_rev as u64,
                state: next_state,
                body,
            },
            replayed: false,
            writes,
        })
    }
}

impl PostgresStorageInstance {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn append_event_with_blobs(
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
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        require_live_session_pg(&tx, &key.owner, &key.session_id, true).await?;
        key.validate_display(attempt.as_deref(), &display_blocks, &display_links)?;
        let kind_s = stream_kind_str(key.kind);

        // Serialize appenders for this stream before checking its origin. The session
        // row lock above is compatible across writers, so two first-time appends can
        // otherwise both miss the origin and race on the stream head. A transaction
        // advisory lock keeps the recheck constant-time and makes a same-origin
        // contender observe the committed receipt before comparing expected_seq.
        // Length-prefix each component so distinct stream identities cannot alias.
        let mut stream_lock_key = String::new();
        for part in [
            self.pool.schema.as_str(),
            self.namespace.as_str(),
            key.owner.as_str(),
            key.session_id.as_str(),
            kind_s,
            key.ledger.as_str(),
        ] {
            stream_lock_key.push_str(&part.len().to_string());
            stream_lock_key.push(':');
            stream_lock_key.push_str(part);
        }
        tx.query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            &[&stream_lock_key],
        )
        .await
        .map_err(map_pg_err)?;

        if let Some(r) = tx
            .query_opt(
                "SELECT seq, input, body, event_kind, prev_hash, record_hash, attempt, occurred, metrics FROM stream_events WHERE owner=$1 AND sid=$2 AND kind=$3 AND ledger=$4 AND origin=$5",
                &[&key.owner, &key.session_id, &kind_s, &key.ledger, &origin],
            )
            .await
            .map_err(map_pg_err)?
        {
            let inp: Vec<u8> = r.get(1);
            let ek: String = r.get(3);
            if inp.as_slice() != input_hash.as_bytes() || ek != event_kind {
                return Err(StoreError::Conflict("stream origin mismatch".into()));
            }
            let head = load_stream_head(&tx, &key, false)
                .await?
                .ok_or_else(|| StoreError::Corrupt("event without stream head".into()))?;
            let ph: Option<Vec<u8>> = r.get(4);
            let rh: Option<Vec<u8>> = r.get(5);
            return Ok(CommitOutcome {
                value: (
                    head,
                    StreamEventEntry {
                        key,
                        seq: r.get::<_, i64>(0) as u64,
                        origin,
                        input_hash,
                        body: decode_digest32(r.get(2))?,
                        event_kind: ek,
                        prev_hash: ph.map(decode_digest32).transpose()?,
                        record_hash: rh.map(decode_digest32).transpose()?,
                        epoch: None,
                        turn_no: None,
                        round_no: None,
                        call_id: None,
                        request_hash: None,
                        attempt: r.get(6),
                        occurred_ms: r.get::<_, i64>(7) as u64,
                        metrics_bytes: r.get(8),
                    },
                ),
                replayed: true,
                writes: WriteCounts::zero(),
            });
        }

        let prior = load_stream_head(&tx, &key, true).await?;
        let cur_seq = prior.as_ref().map_or(0, |h| h.seq);
        if cur_seq != expected_seq {
            return Err(StoreError::Conflict("stale stream seq".into()));
        }
        let mut writes = WriteCounts::zero();
        let domain = ContentDomain::Session {
            owner: key.owner.clone(),
            session_id: key.session_id.clone(),
        };
        let body = put_content_pg(&tx, &domain, body_bytes, self.frame_cap(), &mut writes)
            .await?
            .digest;
        for blob in &extra_blobs {
            let _ = put_content_pg(&tx, &domain, blob, self.frame_cap(), &mut writes).await?;
        }
        let checkpoint = match checkpoint_bytes {
            Some(b) => Some(
                put_content_pg(&tx, &domain, &b, self.frame_cap(), &mut writes)
                    .await?
                    .digest,
            ),
            None => prior.as_ref().and_then(|h| h.checkpoint),
        };
        let next_seq = cur_seq + 1;
        let nseq_i = next_seq as i64;
        let next_chain = record_hash.or_else(|| prior.as_ref().and_then(|h| h.chain));
        let next_cp_seq = if checkpoint.is_some() && key.kind == StreamKind::Display {
            Some(next_seq)
        } else {
            prior.as_ref().and_then(|h| h.checkpoint_seq)
        };
        let chain_opt: Option<&[u8]> = next_chain.as_ref().map(|d| d.as_bytes().as_slice());
        let cp_seq_i: Option<i64> = next_cp_seq.map(|v| v as i64);
        let cp_opt: Option<&[u8]> = checkpoint.as_ref().map(|d| d.as_bytes().as_slice());
        if prior.is_some() {
            tx.execute(
                "UPDATE streams SET seq=$1, chain=$2, checkpoint_seq=$3, checkpoint=$4 WHERE owner=$5 AND sid=$6 AND kind=$7 AND ledger=$8",
                &[&nseq_i, &chain_opt, &cp_seq_i, &cp_opt, &key.owner, &key.session_id, &kind_s, &key.ledger],
            )
            .await
            .map_err(map_pg_err)?;
            writes.rows_updated += 1;
        } else {
            tx.execute(
                "INSERT INTO streams(owner, sid, kind, ledger, seq, chain, checkpoint_seq, checkpoint, dashboard_through) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,NULL)",
                &[&key.owner, &key.session_id, &kind_s, &key.ledger, &nseq_i, &chain_opt, &cp_seq_i, &cp_opt],
            )
            .await
            .map_err(map_pg_err)?;
            writes.rows_inserted += 1;
        }
        let inp: &[u8] = input_hash.as_bytes();
        let b_slice: &[u8] = body.as_bytes();
        let ph_opt: Option<&[u8]> = prev_hash.as_ref().map(|d| d.as_bytes().as_slice());
        let rh_opt: Option<&[u8]> = record_hash.as_ref().map(|d| d.as_bytes().as_slice());
        let occ_i = occurred_ms as i64;
        let met_opt: Option<&[u8]> = metrics_bytes.as_deref();
        tx.execute(
            "INSERT INTO stream_events(owner, sid, kind, ledger, seq, origin, input, body, event_kind, prev_hash, record_hash, attempt, occurred, metrics) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)",
            &[&key.owner, &key.session_id, &kind_s, &key.ledger, &nseq_i, &origin, &inp, &b_slice, &event_kind, &ph_opt, &rh_opt, &attempt, &occ_i, &met_opt],
        )
        .await
        .map_err(map_pg_err)?;
        writes.rows_inserted += 1;
        if key.kind == StreamKind::Display {
            for b in display_blocks {
                let cb_i = b.content_bytes as i64;
                let sq_i = b.seq as i64;
                let oc_i = b.occurred_ms as i64;
                let os_opt: Option<&[u8]> = b.origin_scope.as_deref();
                tx.execute(
                    "INSERT INTO display_blocks(owner, sid, block, parent_block, block_type, content_ref, content_bytes, seq, occurred, attempt, stream_key, origin_scope) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)
                     ON CONFLICT (owner, sid, block) DO UPDATE SET parent_block=EXCLUDED.parent_block, block_type=EXCLUDED.block_type, content_ref=EXCLUDED.content_ref, content_bytes=EXCLUDED.content_bytes, seq=EXCLUDED.seq, occurred=EXCLUDED.occurred, attempt=EXCLUDED.attempt, stream_key=EXCLUDED.stream_key, origin_scope=EXCLUDED.origin_scope",
                    &[&b.owner, &b.session_id, &b.block_id, &b.parent_block, &b.block_type, &b.content_ref, &cb_i, &sq_i, &oc_i, &b.attempt, &b.stream_key, &os_opt],
                )
                .await
                .map_err(map_pg_err)?;
                writes.rows_inserted += 1;
            }
            for l in display_links {
                if l.kind == DisplayLinkKind::SelectionIntent
                    && l.intent_bytes.is_none()
                    && l.target.is_none()
                {
                    tx.execute("DELETE FROM display_links WHERE owner=$1 AND sid=$2 AND kind='selection_intent' AND link_key=$3", &[&key.owner, &key.session_id, &l.link_key]).await.map_err(map_pg_err)?;
                    continue;
                }
                let int_opt: Option<&[u8]> = l.intent_bytes.as_deref();
                tx.execute(
                    "INSERT INTO display_links(owner, sid, kind, link_key, target, intent) VALUES ($1,$2,$3,$4,$5,$6)
                     ON CONFLICT (owner, sid, kind, link_key) DO UPDATE SET target=EXCLUDED.target, intent=EXCLUDED.intent",
                    &[&l.owner, &l.session_id, &display_link_kind_str(l.kind), &l.link_key, &l.target, &int_opt],
                )
                .await
                .map_err(map_pg_err)?;
                writes.rows_inserted += 1;
            }
        }
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: (
                StreamHeadEntry {
                    key: key.clone(),
                    seq: next_seq,
                    chain: next_chain,
                    checkpoint_seq: next_cp_seq,
                    checkpoint,
                    dashboard_through: prior.as_ref().and_then(|h| h.dashboard_through),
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
}

#[async_trait]
impl StreamPort for PostgresStorageInstance {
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
        let client = self.acquire().await?;
        load_stream_head(&*client, key, false).await
    }

    async fn read_events(
        &self,
        key: &StreamKey,
        after_seq: u64,
        limit: usize,
    ) -> StoreResult<Vec<StreamEventEntry>> {
        let client = self.acquire().await?;
        let after_i = after_seq as i64;
        let lim_i = limit as i64;
        let rows = client
            .query(
                "SELECT seq, origin, input, body, event_kind, prev_hash, record_hash, attempt, occurred, metrics FROM stream_events WHERE owner=$1 AND sid=$2 AND kind=$3 AND ledger=$4 AND seq > $5 ORDER BY seq ASC LIMIT $6",
                &[&key.owner, &key.session_id, &stream_kind_str(key.kind), &key.ledger, &after_i, &lim_i],
            )
            .await
            .map_err(map_pg_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let ph: Option<Vec<u8>> = r.get(5);
            let rh: Option<Vec<u8>> = r.get(6);
            out.push(StreamEventEntry {
                key: key.clone(),
                seq: r.get::<_, i64>(0) as u64,
                origin: r.get(1),
                input_hash: decode_digest32(r.get(2))?,
                body: decode_digest32(r.get(3))?,
                event_kind: r.get(4),
                prev_hash: ph.map(decode_digest32).transpose()?,
                record_hash: rh.map(decode_digest32).transpose()?,
                epoch: None,
                turn_no: None,
                round_no: None,
                call_id: None,
                request_hash: None,
                attempt: r.get(7),
                occurred_ms: r.get::<_, i64>(8) as u64,
                metrics_bytes: r.get(9),
            });
        }
        Ok(out)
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
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        require_live_session_pg(&tx, &key.owner, &key.session_id, true).await?;
        let mut head = load_stream_head(&tx, key, true)
            .await?
            .ok_or_else(|| StoreError::NotFound("usage stream absent".into()))?;
        if let Some(replay) =
            head.check_usage_checkpoint(expected_checkpoint_seq, new_checkpoint_seq, summary_bytes)?
        {
            return Ok(replay);
        }
        let mut writes = WriteCounts::zero();
        let domain = ContentDomain::Session {
            owner: key.owner.clone(),
            session_id: key.session_id.clone(),
        };
        let cp = put_content_pg(&tx, &domain, summary_bytes, self.frame_cap(), &mut writes)
            .await?
            .digest;
        let cp_slice: &[u8] = cp.as_bytes();
        let ncp_i = new_checkpoint_seq as i64;
        tx.execute(
            "UPDATE streams SET checkpoint_seq=$1, checkpoint=$2 WHERE owner=$3 AND sid=$4 AND kind='usage' AND ledger=$5",
            &[&ncp_i, &cp_slice, &key.owner, &key.session_id, &key.ledger],
        )
        .await
        .map_err(map_pg_err)?;
        head.checkpoint_seq = Some(new_checkpoint_seq);
        head.checkpoint = Some(cp);
        writes.rows_updated += 1;
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: head,
            replayed: false,
            writes,
        })
    }

    async fn read_display_block(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        block_id: &str,
    ) -> StoreResult<Option<DisplayBlockEntry>> {
        let client = self.acquire().await?;
        let row = client
            .query_opt(
                "SELECT parent_block, block_type, content_ref, content_bytes, seq, occurred, attempt, stream_key, origin_scope FROM display_blocks WHERE owner=$1 AND sid=$2 AND block=$3",
                &[&owner.owner, &session_id, &block_id],
            )
            .await
            .map_err(map_pg_err)?;
        Ok(row.map(|r| DisplayBlockEntry {
            owner: owner.owner.clone(),
            session_id: session_id.to_owned(),
            block_id: block_id.to_owned(),
            parent_block: r.get(0),
            block_type: r.get(1),
            content_ref: r.get(2),
            content_bytes: r.get::<_, i64>(3) as u64,
            seq: r.get::<_, i64>(4) as u64,
            occurred_ms: r.get::<_, i64>(5) as u64,
            attempt: r.get(6),
            stream_key: r.get(7),
            origin_scope: r.get(8),
        }))
    }

    async fn read_display_link(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        kind: DisplayLinkKind,
        link_key: &str,
    ) -> StoreResult<Option<DisplayLinkEntry>> {
        let client = self.acquire().await?;
        let row = client
            .query_opt(
                "SELECT target, intent FROM display_links WHERE owner=$1 AND sid=$2 AND kind=$3 AND link_key=$4",
                &[&owner.owner, &session_id, &display_link_kind_str(kind), &link_key],
            )
            .await
            .map_err(map_pg_err)?;
        Ok(row.map(|r| DisplayLinkEntry {
            owner: owner.owner.clone(),
            session_id: session_id.to_owned(),
            kind,
            link_key: link_key.to_owned(),
            target: r.get(0),
            intent_bytes: r.get(1),
        }))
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

    async fn list_display_blocks(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<DisplayBlockEntry>> {
        let client = self.acquire().await?;
        let rows = client
            .query(
                "SELECT block, parent_block, block_type, content_ref, content_bytes, seq, occurred, attempt, stream_key, origin_scope \
                 FROM display_blocks WHERE owner = $1 AND sid = $2 ORDER BY seq ASC, block ASC",
                &[&owner.owner, &session_id],
            )
            .await
            .map_err(map_pg_err)?;
        Ok(rows
            .into_iter()
            .map(|r| DisplayBlockEntry {
                owner: owner.owner.clone(),
                session_id: session_id.to_owned(),
                block_id: r.get(0),
                parent_block: r.get(1),
                block_type: r.get(2),
                content_ref: r.get(3),
                content_bytes: r.get::<_, i64>(4) as u64,
                seq: r.get::<_, i64>(5) as u64,
                occurred_ms: r.get::<_, i64>(6) as u64,
                attempt: r.get(7),
                stream_key: r.get(8),
                origin_scope: r.get(9),
            })
            .collect())
    }

    async fn list_display_links(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<DisplayLinkEntry>> {
        let client = self.acquire().await?;
        let rows = client
            .query(
                "SELECT kind, link_key, target, intent FROM display_links WHERE owner = $1 AND sid = $2",
                &[&owner.owner, &session_id],
            )
            .await
            .map_err(map_pg_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let kind_s: String = r.get(0);
            let kind = match kind_s.as_str() {
                "checkpoint" => DisplayLinkKind::Checkpoint,
                "attempt_parent" => DisplayLinkKind::AttemptParent,
                "selection_intent" => DisplayLinkKind::SelectionIntent,
                other => {
                    return Err(StoreError::Corrupt(format!(
                        "unknown display link kind: {other}"
                    )));
                }
            };
            out.push(DisplayLinkEntry {
                owner: owner.owner.clone(),
                session_id: session_id.to_owned(),
                kind,
                link_key: r.get(1),
                target: r.get(2),
                intent_bytes: r.get(3),
            });
        }
        Ok(out)
    }
}
