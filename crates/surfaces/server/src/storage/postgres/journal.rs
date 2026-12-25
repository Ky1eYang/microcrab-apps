//! PostgreSQL `JournalPort` with O(1) persistent linked redo stack inside `contents`.

use super::{
    PostgresStorageInstance, map_pg_err, put_content_pg, read_content_pg, require_live_session_pg,
};
use crate::storage::sql::codecs::{decode_digest32, evidence_kind_str, node_kind_str};
use crate::storage::sql::queries::{
    HISTORY_NODE_EXISTS, INSERT_HISTORY_NODE, INSERT_JOURNAL_COMMIT, INSERT_JOURNAL_HEAD,
    INSERT_MUTATION_BARRIER, SELECT_EVIDENCE_SLOT, SELECT_FILE_VERSIONS, SELECT_HISTORY_NODE,
    SELECT_JOURNAL_HEAD, SELECT_JOURNAL_WITNESS, SELECT_LATEST_TRAVEL_INTENT,
    SELECT_MUTATION_BARRIERS, UPDATE_JOURNAL_HEAD, UPSERT_FILE_VERSION, UPSERT_MUTATION_STATE,
};
use crate::storage::sql::rows::{
    RedoLinkNode, evidence_slot_from_row, history_node_from_row, journal_commit_witness_from_row,
    journal_head_from_row,
};
use async_trait::async_trait;
use microcrab_storage::ir::*;
use tokio_postgres::{GenericClient, Transaction};

async fn read_redo_link(
    tx: &Transaction<'_>,
    domain: &ContentDomain,
    link_digest: Digest32,
    frame_cap: usize,
) -> StoreResult<RedoLinkNode> {
    let bytes = read_content_pg(tx, domain, link_digest, frame_cap)
        .await?
        .ok_or_else(|| StoreError::Corrupt("missing redo link manifest".into()))?;
    serde_json::from_slice(&bytes)
        .map_err(|e| StoreError::Corrupt(format!("invalid redo link: {e}")))
}

async fn load_evidence_slot<C: GenericClient>(
    client: &C,
    owner: &str,
    session_id: &str,
    source_kind: EvidenceSourceKind,
    source_id: &str,
    slot: &str,
) -> StoreResult<Option<(Digest32, u64)>> {
    let row = client
        .query_opt(
            SELECT_EVIDENCE_SLOT,
            &[
                &owner,
                &session_id,
                &evidence_kind_str(source_kind),
                &source_id,
                &slot,
            ],
        )
        .await
        .map_err(map_pg_err)?;
    row.map(|r| Ok((decode_digest32(r.get(0))?, r.get::<_, i64>(1) as u64)))
        .transpose()
}

async fn load_witness<C: GenericClient>(
    c: &C,
    owner: &str,
    sid: &str,
    commit_id: &str,
) -> StoreResult<Option<JournalCommitWitness>> {
    let row = c
        .query_opt(SELECT_JOURNAL_WITNESS, &[&owner, &sid, &commit_id])
        .await
        .map_err(map_pg_err)?;
    let Some(r) = row else {
        return Ok(None);
    };
    Ok(Some(journal_commit_witness_from_row(
        owner.to_owned(),
        sid.to_owned(),
        commit_id.to_owned(),
        r.get(0),
        r.get(1),
        r.get(2),
        r.get(3),
        r.get(4),
        r.get(5),
        r.get(6),
        r.get(7),
        r.get(8),
    )?))
}

async fn load_head_tx(
    tx: &Transaction<'_>,
    owner: &str,
    sid: &str,
    for_update: bool,
    frame_cap: usize,
) -> StoreResult<Option<(JournalHeadEntry, Option<Digest32>)>> {
    let sql = if for_update {
        "SELECT rev, selected, redo, witness FROM journal_heads WHERE owner=$1 AND sid=$2 FOR UPDATE"
    } else {
        SELECT_JOURNAL_HEAD
    };
    let row = tx
        .query_opt(sql, &[&owner, &sid])
        .await
        .map_err(map_pg_err)?;
    let Some(r) = row else {
        return Ok(None);
    };
    let selected: Option<Vec<u8>> = r.get(1);
    let redo_ref: Option<Vec<u8>> = r.get(2);
    let redo_manifest = redo_ref.map(decode_digest32).transpose()?;
    let redo_top = match redo_manifest {
        Some(d) => {
            let domain = ContentDomain::Session {
                owner: owner.to_owned(),
                session_id: sid.to_owned(),
            };
            Some(read_redo_link(tx, &domain, d, frame_cap).await?.node)
        }
        None => None,
    };
    Ok(Some((
        journal_head_from_row(
            owner.to_owned(),
            sid.to_owned(),
            r.get(0),
            selected,
            redo_top,
            r.get(3),
        )?,
        redo_manifest,
    )))
}

#[async_trait]
impl JournalPort for PostgresStorageInstance {
    async fn get_head(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<JournalHeadEntry>> {
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        let out = load_head_tx(&tx, &owner.owner, session_id, false, self.frame_cap()).await?;
        tx.commit().await.map_err(map_pg_err)?;
        Ok(out.map(|(h, _)| h))
    }

    async fn get_node(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        node: Digest32,
    ) -> StoreResult<Option<HistoryNodeEntry>> {
        let client = self.acquire().await?;
        let n_slice: &[u8] = node.as_bytes();
        let row = client
            .query_opt(SELECT_HISTORY_NODE, &[&owner.owner, &session_id, &n_slice])
            .await
            .map_err(map_pg_err)?;
        let Some(r) = row else {
            return Ok(None);
        };
        let kind_s: String = r.get(3);
        Ok(Some(history_node_from_row(
            owner.owner.clone(),
            session_id.to_owned(),
            node,
            r.get(0),
            r.get(1),
            r.get(2),
            &kind_s,
            r.get(4),
            r.get(5),
            r.get(6),
            r.get(7),
        )?))
    }

    async fn get_commit_witness(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        commit_id: &str,
    ) -> StoreResult<Option<JournalCommitWitness>> {
        let client = self.acquire().await?;
        load_witness(&*client, &owner.owner, session_id, commit_id).await
    }

    async fn get_redo_stack(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        limit: usize,
    ) -> StoreResult<Vec<Digest32>> {
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        let Some((_, mut cursor)) =
            load_head_tx(&tx, &owner.owner, session_id, false, self.frame_cap()).await?
        else {
            return Ok(Vec::new());
        };
        let domain = ContentDomain::Session {
            owner: owner.owner.clone(),
            session_id: session_id.to_owned(),
        };
        let mut out = Vec::new();
        while let Some(d) = cursor {
            if out.len() >= limit {
                break;
            }
            let link = read_redo_link(&tx, &domain, d, self.frame_cap()).await?;
            out.push(link.node);
            cursor = link.prev;
        }
        tx.commit().await.map_err(map_pg_err)?;
        Ok(out)
    }

    async fn commit_history(
        &self,
        commit: HistoryCommit,
    ) -> StoreResult<CommitOutcome<(JournalHeadEntry, JournalCommitWitness)>> {
        commit.validate_input()?;
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        let _ = require_live_session_pg(&tx, &commit.owner, &commit.session_id, true).await?;

        if let Some(existing) =
            load_witness(&tx, &commit.owner, &commit.session_id, &commit.commit_id).await?
        {
            existing.verify_replay(&commit)?;
            let (head, _) = load_head_tx(
                &tx,
                &commit.owner,
                &commit.session_id,
                false,
                self.frame_cap(),
            )
            .await?
            .ok_or_else(|| StoreError::Corrupt("witness without head".into()))?;
            return Ok(CommitOutcome {
                value: (head, existing),
                replayed: true,
                writes: WriteCounts::zero(),
            });
        }

        let prior = load_head_tx(
            &tx,
            &commit.owner,
            &commit.session_id,
            true,
            self.frame_cap(),
        )
        .await?;
        let (before_rev, prior_sel, prior_redo, prior_witness) = match &prior {
            Some((h, rm)) => (h.rev, h.selected, *rm, h.witness.clone()),
            None => (0, None, None, None),
        };
        if before_rev != commit.expected_rev || prior_sel != commit.expected_selected {
            return Err(StoreError::Conflict("head ABA/fence conflict".into()));
        }

        let mut writes = WriteCounts::zero();
        let domain = ContentDomain::Session {
            owner: commit.owner.clone(),
            session_id: commit.session_id.clone(),
        };
        let n_slice: &[u8] = commit.node.node.as_bytes();
        let exists = tx
            .query_opt(
                HISTORY_NODE_EXISTS,
                &[&commit.owner, &commit.session_id, &n_slice],
            )
            .await
            .map_err(map_pg_err)?;
        if exists.is_none() {
            for segment in &commit.segments {
                put_content_pg(&tx, &domain, segment, self.frame_cap(), &mut writes).await?;
            }
            let cref = put_content_pg(
                &tx,
                &domain,
                &commit.payload_bytes,
                self.frame_cap(),
                &mut writes,
            )
            .await?;
            if cref.digest != commit.node.payload {
                return Err(StoreError::Corrupt("payload digest mismatch".into()));
            }
            let parent_opt: Option<&[u8]> = commit
                .node
                .parent_node
                .as_ref()
                .map(|d| d.as_bytes().as_slice());
            let req_opt: Option<&[u8]> = commit
                .node
                .request_head
                .as_ref()
                .map(|d| d.as_bytes().as_slice());
            let p_slice: &[u8] = commit.node.payload.as_bytes();
            let h_slice: &[u8] = &commit.node.header_bytes;
            let epoch_i = commit.node.epoch as i64;
            let rn_i = commit.node.replay_nodes as i64;
            let rb_i = commit.node.replay_bytes as i64;
            tx.execute(
                INSERT_HISTORY_NODE,
                &[
                    &commit.owner,
                    &commit.session_id,
                    &n_slice,
                    &parent_opt,
                    &epoch_i,
                    &req_opt,
                    &node_kind_str(commit.node.kind),
                    &p_slice,
                    &h_slice,
                    &rn_i,
                    &rb_i,
                ],
            )
            .await
            .map_err(map_pg_err)?;
            writes.rows_inserted += 1;
        }

        let next_redo = match commit.redo_update {
            RedoUpdate::Keep => prior_redo,
            RedoUpdate::Clear => None,
            RedoUpdate::Push(node) => {
                let bytes = serde_json::to_vec(&RedoLinkNode {
                    node,
                    prev: prior_redo,
                })
                .map_err(|e| StoreError::InvalidInput(e.to_string()))?;
                Some(
                    put_content_pg(&tx, &domain, &bytes, self.frame_cap(), &mut writes)
                        .await?
                        .digest,
                )
            }
            RedoUpdate::Pop => match prior_redo {
                Some(d) => {
                    read_redo_link(&tx, &domain, d, self.frame_cap())
                        .await?
                        .prev
                }
                None => None,
            },
        };

        let after_rev = before_rev + 1;
        let inp: &[u8] = commit.input_hash.as_bytes();
        let before_i = before_rev as i64;
        let after_i = after_rev as i64;
        let step_i = commit.step as i64;
        let prior_opt: Option<&[u8]> = prior_sel.as_ref().map(|d| d.as_bytes().as_slice());
        let travel_b = commit
            .travel
            .as_ref()
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|e| StoreError::InvalidInput(e.to_string()))?;
        let travel_opt: Option<&[u8]> = travel_b.as_deref();
        tx.execute(
            INSERT_JOURNAL_COMMIT,
            &[
                &commit.owner,
                &commit.session_id,
                &commit.commit_id,
                &commit.op_id,
                &step_i,
                &inp,
                &before_i,
                &after_i,
                &prior_opt,
                &n_slice,
                &commit.action,
                &travel_opt,
            ],
        )
        .await
        .map_err(map_pg_err)?;
        writes.rows_inserted += 1;

        let redo_opt: Option<&[u8]> = next_redo.as_ref().map(|d| d.as_bytes().as_slice());
        let next_witness = if commit.travel.is_some() {
            Some(commit.commit_id.clone())
        } else {
            prior_witness
        };
        if prior.is_some() {
            tx.execute(
                UPDATE_JOURNAL_HEAD,
                &[
                    &after_i,
                    &n_slice,
                    &redo_opt,
                    &next_witness,
                    &commit.owner,
                    &commit.session_id,
                ],
            )
            .await
            .map_err(map_pg_err)?;
            writes.rows_updated += 1;
        } else {
            tx.execute(
                INSERT_JOURNAL_HEAD,
                &[
                    &commit.owner,
                    &commit.session_id,
                    &after_i,
                    &n_slice,
                    &redo_opt,
                    &next_witness,
                ],
            )
            .await
            .map_err(map_pg_err)?;
            writes.rows_inserted += 1;
        }

        let witness = load_witness(&tx, &commit.owner, &commit.session_id, &commit.commit_id)
            .await?
            .ok_or_else(|| StoreError::Corrupt("witness vanished".into()))?;
        let (head, _) = load_head_tx(
            &tx,
            &commit.owner,
            &commit.session_id,
            false,
            self.frame_cap(),
        )
        .await?
        .ok_or_else(|| StoreError::Corrupt("head vanished".into()))?;
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: (head, witness),
            replayed: false,
            writes,
        })
    }

    async fn put_evidence(
        &self,
        evidence: EvidenceSlotRef,
        bytes: &[u8],
    ) -> StoreResult<CommitOutcome<EvidenceSlotRef>> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        require_live_session_pg(&tx, &evidence.owner, &evidence.session_id, true).await?;
        let read_slot = || {
            load_evidence_slot(
                &tx,
                &evidence.owner,
                &evidence.session_id,
                evidence.source_kind,
                &evidence.source_id,
                &evidence.slot,
            )
        };
        if evidence.validate_put(bytes, read_slot().await?)? {
            return Ok(CommitOutcome {
                value: evidence,
                replayed: true,
                writes: WriteCounts::zero(),
            });
        }
        let mut writes = WriteCounts::zero();
        let domain = ContentDomain::Session {
            owner: evidence.owner.clone(),
            session_id: evidence.session_id.clone(),
        };
        let _ = put_content_pg(&tx, &domain, bytes, self.frame_cap(), &mut writes).await?;
        let d_slice: &[u8] = evidence.digest.as_bytes();
        let len_i = evidence.length as i64;
        let inserted = tx
            .execute(
                "INSERT INTO evidence_refs(owner, sid, source_kind, source_id, slot, digest, length) VALUES ($1,$2,$3,$4,$5,$6,$7) ON CONFLICT (owner, sid, source_kind, source_id, slot) DO NOTHING",
                &[&evidence.owner, &evidence.session_id, &evidence_kind_str(evidence.source_kind), &evidence.source_id, &evidence.slot, &d_slice, &len_i],
            )
            .await
            .map_err(map_pg_err)?;
        if inserted == 0 {
            // A concurrent writer won the slot. Discard any tentative content first.
            let winner = read_slot().await?.ok_or_else(|| {
                StoreError::Corrupt("concurrent evidence binding vanished".into())
            })?;
            tx.rollback().await.map_err(map_pg_err)?;
            evidence.validate_put(bytes, Some(winner))?;
            return Ok(CommitOutcome {
                value: evidence,
                replayed: true,
                writes: WriteCounts::zero(),
            });
        }
        writes.rows_inserted += inserted;
        super::commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            value: evidence,
            replayed: false,
            writes,
        })
    }

    async fn get_evidence(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        source_kind: EvidenceSourceKind,
        source_id: &str,
        slot: &str,
    ) -> StoreResult<Option<EvidenceSlotRef>> {
        let client = self.acquire().await?;
        let Some((digest, length)) = load_evidence_slot(
            &*client,
            &owner.owner,
            session_id,
            source_kind,
            source_id,
            slot,
        )
        .await?
        else {
            return Ok(None);
        };
        Ok(Some(evidence_slot_from_row(
            owner.owner.clone(),
            session_id.to_owned(),
            source_kind,
            source_id.to_owned(),
            slot.to_owned(),
            digest,
            length,
        )))
    }

    async fn get_latest_travel_intent(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<microcrab_storage::ir::TravelIntent>> {
        let client = self.acquire().await?;
        let row = client
            .query_opt(SELECT_LATEST_TRAVEL_INTENT, &[&owner.owner, &session_id])
            .await
            .map_err(map_pg_err)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let bytes: Vec<u8> = row.get(0);
        let intent = serde_json::from_slice(&bytes)
            .map_err(|e| StoreError::Corrupt(format!("bad travel intent: {e}")))?;
        Ok(Some(intent))
    }

    async fn read_recovery(
        &self,
        owner: &OwnerScope,
        sid: &str,
        versions: bool,
    ) -> StoreResult<Option<RecoveryRead>> {
        let o = owner.owner.clone();
        let sid = sid.to_owned();
        let mut client = self.acquire().await?;
        let tx = client
            .build_transaction()
            .read_only(true)
            .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
            .start()
            .await
            .map_err(map_pg_err)?;
        let Some(state) = super::recovery::state(&tx, &o, &sid).await? else {
            return Ok(None);
        };
        let mut data = RecoveryRead {
            state,
            barriers: vec![],
            versions: vec![],
        };
        let sql = if versions {
            SELECT_FILE_VERSIONS
        } else {
            SELECT_MUTATION_BARRIERS
        };
        for r in tx.query(sql, &[&o, &sid]).await.map_err(map_pg_err)? {
            if versions {
                data.versions.push((r.get(0), decode_digest32(r.get(1))?));
            } else {
                let seq: i64 = r.get(0);
                data.barriers.push((seq as u64, r.get(1)));
            }
        }
        tx.commit().await.map_err(map_pg_err)?;
        Ok(Some(data))
    }

    async fn write_recovery(
        &self,
        owner: &OwnerScope,
        sid: &str,
        update: RecoveryWrite,
    ) -> StoreResult<()> {
        let o = owner.owner.clone();
        let sid = sid.to_owned();
        let cap = self.frame_cap();
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        // Serialize recovery state transitions, including the first creation.
        let row = tx
            .query_opt(
                "SELECT owner, state FROM sessions WHERE sid = $1 FOR UPDATE",
                &[&sid],
            )
            .await
            .map_err(map_pg_err)?;
        crate::storage::sql::rows::require_live_session_row(
            row.map(|r| (r.get(0), r.get(1))),
            &o,
            &sid,
            true,
        )?;
        let domain = ContentDomain::Session {
            owner: o.clone(),
            session_id: sid.clone(),
        };
        let prior = super::recovery::state(&tx, &o, &sid).await?;
        let (delta, mut bodies) =
            crate::storage::recovery::prepare(&o, &sid, prior, update, Digest32::of_bytes(&[]))?;
        let h = delta.state;
        if h.rev == 0 && h.version_rev == 1 {
            bodies.push(vec![]);
        }
        let mut writes = WriteCounts::zero();
        for body in bodies {
            put_content_pg(&tx, &domain, &body, cap, &mut writes).await?;
        }
        tx.execute(
            UPSERT_MUTATION_STATE,
            &[
                &o,
                &sid,
                &(h.rev as i64),
                &h.ledger.as_bytes().as_slice(),
                &(h.version_rev as i64),
                &(h.generation as i64),
                &h.salt,
                &h.authority_bytes,
            ],
        )
        .await
        .map_err(map_pg_err)?;
        for row in delta.versions {
            tx.execute(
                UPSERT_FILE_VERSION,
                &[&o, &sid, &row.alias, &row.entry.as_bytes().as_slice()],
            )
            .await
            .map_err(map_pg_err)?;
        }
        for row in delta.barriers {
            tx.execute(
                INSERT_MUTATION_BARRIER,
                &[&o, &sid, &(row.seq as i64), &row.barrier],
            )
            .await
            .map_err(map_pg_err)?;
        }
        super::commit_write_pg(tx).await
    }
}
