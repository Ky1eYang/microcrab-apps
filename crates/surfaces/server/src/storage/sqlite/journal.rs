//! SQLite `JournalPort` with O(1) persistent linked redo stack inside `contents`.

use super::{
    SqliteStorageInstance, blob_to_digest, map_sql_err, put_content_tx, read_content_conn,
    require_live_session_tx,
};
use async_trait::async_trait;
use crate::storage::sql::codecs::{evidence_kind_str, node_kind_str, parse_node_kind};
use microcrab_storage::ir::*;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct RedoLinkNode {
    node: Digest32,
    prev: Option<Digest32>,
}

fn read_redo_link(
    conn: &Connection,
    domain: &ContentDomain,
    link_digest: Digest32,
    frame_cap: usize,
) -> StoreResult<RedoLinkNode> {
    let bytes = read_content_conn(conn, domain, link_digest, frame_cap)?
        .ok_or_else(|| StoreError::Corrupt("missing redo stack link manifest".into()))?;
    serde_json::from_slice(&bytes)
        .map_err(|e| StoreError::Corrupt(format!("invalid redo stack link node: {e}")))
}

fn load_witness(
    conn: &Connection,
    owner: &str,
    sid: &str,
    commit_id: &str,
) -> StoreResult<Option<JournalCommitWitness>> {
    let row = conn
        .query_row(
            crate::storage::sql::queries::SELECT_JOURNAL_WITNESS,
            params![owner, sid, commit_id],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, Option<Vec<u8>>>(5)?,
                    r.get::<_, Vec<u8>>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, Option<Vec<u8>>>(8)?,
                ))
            },
        )
        .optional()
        .map_err(map_sql_err)?;
    let Some((op_id, step, input, before_rev, after_rev, prior, target, action, travel_b)) = row
    else {
        return Ok(None);
    };
    let travel = match travel_b {
        Some(b) => Some(
            serde_json::from_slice(&b)
                .map_err(|e| StoreError::Corrupt(format!("bad travel intent: {e}")))?,
        ),
        None => None,
    };
    Ok(Some(JournalCommitWitness {
        owner: owner.to_owned(),
        session_id: sid.to_owned(),
        commit_id: commit_id.to_owned(),
        op_id,
        step: step as u64,
        input_hash: blob_to_digest(input)?,
        before_rev: before_rev as u64,
        after_rev: after_rev as u64,
        prior: prior.map(blob_to_digest).transpose()?,
        target: blob_to_digest(target)?,
        action,
        travel,
    }))
}

fn load_head(
    conn: &Connection,
    owner: &str,
    sid: &str,
    frame_cap: usize,
) -> StoreResult<Option<(JournalHeadEntry, Option<Digest32>)>> {
    let row = conn
        .query_row(
            "SELECT rev, selected, redo, witness FROM journal_heads WHERE owner = ?1 AND sid = ?2",
            params![owner, sid],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<Vec<u8>>>(1)?,
                    r.get::<_, Option<Vec<u8>>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()
        .map_err(map_sql_err)?;
    let Some((rev, selected, redo_ref, witness)) = row else {
        return Ok(None);
    };
    let redo_manifest = redo_ref.map(blob_to_digest).transpose()?;
    let redo_top = match redo_manifest {
        Some(d) => {
            let domain = ContentDomain::Session {
                owner: owner.to_owned(),
                session_id: sid.to_owned(),
            };
            Some(read_redo_link(conn, &domain, d, frame_cap)?.node)
        }
        None => None,
    };
    Ok(Some((
        JournalHeadEntry {
            owner: owner.to_owned(),
            session_id: sid.to_owned(),
            rev: rev as u64,
            selected: selected.map(blob_to_digest).transpose()?,
            redo_top,
            redo_depth: 0,
            witness,
        },
        redo_manifest,
    )))
}

#[async_trait]
impl JournalPort for SqliteStorageInstance {
    async fn get_head(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<JournalHeadEntry>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        let cap = self.frame_cap();
        self.run_read(move |conn| Ok(load_head(conn, &owner, &sid, cap)?.map(|(h, _)| h)))
        .await
    }

    async fn get_node(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        node: Digest32,
    ) -> StoreResult<Option<HistoryNodeEntry>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        self.run_read(move |conn| {
            let row = conn
                .query_row(
                    "SELECT parent_node, epoch, request_head, kind, payload, header, replay_nodes, replay_bytes FROM history_nodes WHERE owner = ?1 AND sid = ?2 AND node = ?3",
                    params![owner, sid, node.as_bytes().as_slice()],
                    |r| {
                        Ok((
                            r.get::<_, Option<Vec<u8>>>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, Option<Vec<u8>>>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, Vec<u8>>(4)?,
                            r.get::<_, Vec<u8>>(5)?,
                            r.get::<_, i64>(6)?,
                            r.get::<_, i64>(7)?,
                        ))
                    },
                )
                .optional()
                .map_err(map_sql_err)?;
            let Some((parent, epoch, req_head, kind_s, payload, header_bytes, replay_nodes, replay_bytes)) = row
            else {
                return Ok(None);
            };
            Ok(Some(HistoryNodeEntry {
                owner,
                session_id: sid,
                node,
                parent_node: parent.map(blob_to_digest).transpose()?,
                epoch: epoch as u64,
                request_head: req_head.map(blob_to_digest).transpose()?,
                kind: parse_node_kind(&kind_s)?,
                payload: blob_to_digest(payload)?,
                header_bytes,
                replay_nodes: replay_nodes as u64,
                replay_bytes: replay_bytes as u64,
            }))
        })
        .await
    }

    async fn get_commit_witness(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        commit_id: &str,
    ) -> StoreResult<Option<JournalCommitWitness>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        let cid = commit_id.to_owned();
        self.run_read(move |conn| load_witness(conn, &owner, &sid, &cid))
            .await
    }

    async fn get_redo_stack(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        limit: usize,
    ) -> StoreResult<Vec<Digest32>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        let cap = self.frame_cap();
        self.run_read(move |conn| {
            let Some((_, mut cursor)) = load_head(conn, &owner, &sid, cap)? else {
                return Ok(Vec::new());
            };
            let domain = ContentDomain::Session {
                owner,
                session_id: sid,
            };
            let mut out = Vec::new();
            while let Some(link_digest) = cursor {
                if out.len() >= limit {
                    break;
                }
                let link = read_redo_link(conn, &domain, link_digest, cap)?;
                out.push(link.node);
                cursor = link.prev;
            }
            Ok(out)
        })
        .await
    }

    async fn commit_history(
        &self,
        commit: HistoryCommit,
    ) -> StoreResult<CommitOutcome<(JournalHeadEntry, JournalCommitWitness)>> {
        commit.validate_input()?;
        let cap = self.frame_cap();
        self.run_write(move |tx| {
            let _ = require_live_session_tx(tx, &commit.owner, &commit.session_id, true)?;

            if let Some(existing) = load_witness(tx, &commit.owner, &commit.session_id, &commit.commit_id)? {
                existing.verify_replay(&commit)?;
                let (head, _) = load_head(tx, &commit.owner, &commit.session_id, cap)?
                    .ok_or_else(|| StoreError::Corrupt("witness without head".into()))?;
                return Ok(CommitOutcome {
                    value: (head, existing),
                    replayed: true,
                    writes: WriteCounts::zero(),
                });
            }

            let prior = load_head(tx, &commit.owner, &commit.session_id, cap)?;
            let (before_rev, prior_selected, prior_redo_manifest, prior_witness) = match &prior {
                Some((h, rm)) => (h.rev, h.selected, *rm, h.witness.clone()),
                None => (0, None, None, None),
            };
            if before_rev != commit.expected_rev || prior_selected != commit.expected_selected {
                return Err(StoreError::Conflict(format!(
                    "head fence/ABA mismatch: expected {}/ {:?}, actual {}/ {:?}",
                    commit.expected_rev, commit.expected_selected, before_rev, prior_selected
                )));
            }

            let mut writes = WriteCounts::zero();
            let domain = ContentDomain::Session {
                owner: commit.owner.clone(),
                session_id: commit.session_id.clone(),
            };
            let node_exists: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM history_nodes WHERE owner = ?1 AND sid = ?2 AND node = ?3",
                    params![commit.owner, commit.session_id, commit.node.node.as_bytes().as_slice()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sql_err)?;
            if node_exists.is_none() {
                for segment in &commit.segments {
                    put_content_tx(tx, &domain, segment, cap, &mut writes)?;
                }
                let cref = put_content_tx(tx, &domain, &commit.payload_bytes, cap, &mut writes)?;
                if cref.digest != commit.node.payload {
                    return Err(StoreError::Corrupt("history payload digest mismatch".into()));
                }
                tx.execute(
                    "INSERT INTO history_nodes(owner, sid, node, parent_node, epoch, request_head, kind, payload, header, replay_nodes, replay_bytes) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        commit.owner,
                        commit.session_id,
                        commit.node.node.as_bytes().as_slice(),
                        commit.node.parent_node.map(|d| d.0.to_vec()),
                        commit.node.epoch as i64,
                        commit.node.request_head.map(|d| d.0.to_vec()),
                        node_kind_str(commit.node.kind),
                        commit.node.payload.as_bytes().as_slice(),
                        commit.node.header_bytes,
                        commit.node.replay_nodes as i64,
                        commit.node.replay_bytes as i64,
                    ],
                )
                .map_err(map_sql_err)?;
                writes.rows_inserted += 1;
            }

            // O(1) persistent linked redo stack update: constant ~70-byte link node per push.
            let next_redo_manifest = match commit.redo_update {
                RedoUpdate::Keep => prior_redo_manifest,
                RedoUpdate::Clear => None,
                RedoUpdate::Push(node) => {
                    let link = RedoLinkNode {
                        node,
                        prev: prior_redo_manifest,
                    };
                    let bytes = serde_json::to_vec(&link)
                        .map_err(|e| StoreError::InvalidInput(format!("encode redo link: {e}")))?;
                    Some(put_content_tx(tx, &domain, &bytes, cap, &mut writes)?.digest)
                }
                RedoUpdate::Pop => match prior_redo_manifest {
                    Some(d) => read_redo_link(tx, &domain, d, cap)?.prev,
                    None => None,
                },
            };

            let after_rev = before_rev + 1;
            let travel_bytes = commit
                .travel
                .as_ref()
                .map(serde_json::to_vec)
                .transpose()
                .map_err(|e| StoreError::InvalidInput(format!("encode travel: {e}")))?;
            tx.execute(
                "INSERT INTO journal_commits(owner, sid, commit_id, op, step, input, before_rev, after_rev, prior, target, action, travel) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    commit.owner,
                    commit.session_id,
                    commit.commit_id,
                    commit.op_id,
                    commit.step as i64,
                    commit.input_hash.as_bytes().as_slice(),
                    before_rev as i64,
                    after_rev as i64,
                    prior_selected.map(|d| d.0.to_vec()),
                    commit.node.node.as_bytes().as_slice(),
                    commit.action,
                    travel_bytes,
                ],
            )
            .map_err(map_sql_err)?;
            writes.rows_inserted += 1;

            let next_witness = if commit.travel.is_some() {
                Some(commit.commit_id.clone())
            } else {
                prior_witness
            };
            if prior.is_some() {
                tx.execute(
                    "UPDATE journal_heads SET rev = ?1, selected = ?2, redo = ?3, witness = ?4 WHERE owner = ?5 AND sid = ?6",
                    params![
                        after_rev as i64,
                        commit.node.node.as_bytes().as_slice(),
                        next_redo_manifest.map(|d| d.0.to_vec()),
                        next_witness,
                        commit.owner,
                        commit.session_id,
                    ],
                )
                .map_err(map_sql_err)?;
                writes.rows_updated += 1;
            } else {
                tx.execute(
                    "INSERT INTO journal_heads(owner, sid, rev, selected, redo, witness) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        commit.owner,
                        commit.session_id,
                        after_rev as i64,
                        commit.node.node.as_bytes().as_slice(),
                        next_redo_manifest.map(|d| d.0.to_vec()),
                        next_witness,
                    ],
                )
                .map_err(map_sql_err)?;
                writes.rows_inserted += 1;
            }

            let witness = load_witness(tx, &commit.owner, &commit.session_id, &commit.commit_id)?
                .ok_or_else(|| StoreError::Corrupt("inserted witness missing".into()))?;
            let (head, _) = load_head(tx, &commit.owner, &commit.session_id, cap)?
                .ok_or_else(|| StoreError::Corrupt("head missing after commit".into()))?;
            Ok(CommitOutcome {
                value: (head, witness),
                replayed: false,
                writes,
            })
        })
        .await
    }

    async fn put_evidence(
        &self,
        evidence: EvidenceSlotRef,
        bytes: &[u8],
    ) -> StoreResult<CommitOutcome<EvidenceSlotRef>> {
        let bytes = bytes.to_vec();
        let cap = self.frame_cap();
        self.run_write(move |tx| {
            let _ = require_live_session_tx(tx, &evidence.owner, &evidence.session_id, true)?;
            let sk = evidence_kind_str(evidence.source_kind);
            let existing = tx
                .query_row(
                    crate::storage::sql::queries::SELECT_EVIDENCE_SLOT,
                    params![evidence.owner, evidence.session_id, sk, evidence.source_id, evidence.slot],
                    |r| Ok((r.get(0)?, r.get::<_, i64>(1)?)),
                )
                .optional()
                .map_err(map_sql_err)?
                .map(|(d, l)| blob_to_digest(d).map(|digest| (digest, l as u64)))
                .transpose()?;
            if evidence.validate_put(&bytes, existing)? {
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
            put_content_tx(tx, &domain, &bytes, cap, &mut writes)?;
            tx.execute(
                "INSERT INTO evidence_refs(owner, sid, source_kind, source_id, slot, digest, length) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    evidence.owner,
                    evidence.session_id,
                    sk,
                    evidence.source_id,
                    evidence.slot,
                    evidence.digest.as_bytes().as_slice(),
                    evidence.length as i64
                ],
            )
            .map_err(map_sql_err)?;
            writes.rows_inserted += 1;
            Ok(CommitOutcome {
                value: evidence,
                replayed: false,
                writes,
            })
        })
        .await
    }

    async fn get_evidence(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        source_kind: EvidenceSourceKind,
        source_id: &str,
        slot: &str,
    ) -> StoreResult<Option<EvidenceSlotRef>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        let sk = evidence_kind_str(source_kind).to_owned();
        let src = source_id.to_owned();
        let slot = slot.to_owned();
        self.run_read(move |conn| {
            let row: Option<(Vec<u8>, i64)> = conn
                .query_row(
                    crate::storage::sql::queries::SELECT_EVIDENCE_SLOT,
                    params![owner, sid, sk, src, slot],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(map_sql_err)?;
            let Some((d, l)) = row else {
                return Ok(None);
            };
            Ok(Some(EvidenceSlotRef {
                owner,
                session_id: sid,
                source_kind,
                source_id: src,
                slot,
                digest: blob_to_digest(d)?,
                length: l as u64,
            }))
        })
        .await
    }


    async fn get_latest_travel_intent(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<microcrab_storage::ir::TravelIntent>> {
        let owner = owner.owner.clone();
        let sid = session_id.to_owned();
        self.run_read(move |conn| {
            let raw: Option<Vec<u8>> = conn
                .query_row(
                    "SELECT travel FROM journal_commits WHERE owner = ?1 AND sid = ?2 AND travel IS NOT NULL ORDER BY after_rev DESC LIMIT 1",
                    params![&owner, &sid],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sql_err)?;
            let Some(bytes) = raw else {
                return Ok(None);
            };
            let intent = serde_json::from_slice(&bytes)
                .map_err(|e| StoreError::Corrupt(format!("bad travel intent: {e}")))?;
            Ok(Some(intent))
        })
        .await
    }


    async fn read_recovery(&self, owner: &OwnerScope, sid: &str, versions: bool) -> StoreResult<Option<RecoveryRead>> {
        let o=owner.owner.clone();
        let sid=sid.to_owned();
        self.run_read(move|conn|{
        let tx=conn.unchecked_transaction().map_err(map_sql_err)?;
        let Some(state)=super::recovery::state(&tx,&o,&sid)? else {return Ok(None)};
        let mut data=RecoveryRead {state,barriers:vec![],versions:vec![]};
        let sql=if versions {"SELECT alias,entry FROM file_versions WHERE owner=?1 AND sid=?2"} else {"SELECT seq,barrier FROM mutation_barriers WHERE owner=?1 AND sid=?2 ORDER BY seq"};
        {
        let mut stmt=tx.prepare(sql).map_err(map_sql_err)?;
        let mut rows=stmt.query(params![o,sid]).map_err(map_sql_err)?;
        while let Some(r)=rows.next().map_err(map_sql_err)?{
            if versions {data.versions.push((r.get(0).map_err(map_sql_err)?,blob_to_digest(r.get(1).map_err(map_sql_err)?)?));}
            else {let seq:i64=r.get(0).map_err(map_sql_err)?;data.barriers.push((seq as u64,r.get(1).map_err(map_sql_err)?));}
        }}
        tx.commit().map_err(map_sql_err)?;
        Ok(Some(data))
        }).await
    }

    async fn write_recovery(&self, owner:&OwnerScope, sid:&str, update: RecoveryWrite)->StoreResult<()>{
        let o=owner.owner.clone();
        let sid=sid.to_owned();
        let cap=self.frame_cap();
        self.run_write(move |tx| {
        require_live_session_tx(tx,&o,&sid,true)?;
        let domain=ContentDomain::Session{owner:o.clone(),session_id:sid.clone()};
        let prior=super::recovery::state(tx,&o,&sid)?;
        let (delta,mut bodies)=crate::storage::recovery::prepare(&o,&sid,prior,update,Digest32::of_bytes(&[]))?;
        let h=delta.state;
        if h.rev==0 && h.version_rev==1{bodies.push(vec![]);}
        let mut writes=WriteCounts::zero();
        for body in bodies {put_content_tx(tx,&domain,&body,cap,&mut writes)?;}
        tx.execute("INSERT INTO mutation_state(owner,sid,rev,ledger,version_rev,generation,salt,authority) VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(owner,sid) DO UPDATE SET rev=excluded.rev,ledger=excluded.ledger,version_rev=excluded.version_rev,generation=excluded.generation,salt=excluded.salt,authority=excluded.authority",params![&o,&sid,&(h.rev as i64),&h.ledger.as_bytes().as_slice(),&(h.version_rev as i64),&(h.generation as i64),&h.salt,&h.authority_bytes]).map_err(map_sql_err)?;
        for row in delta.versions {tx.execute("INSERT INTO file_versions(owner,sid,alias,entry) VALUES(?1,?2,?3,?4) ON CONFLICT(owner,sid,alias) DO UPDATE SET entry=excluded.entry",params![&o,&sid,&row.alias,&row.entry.as_bytes().as_slice()]).map_err(map_sql_err)?;}
        for row in delta.barriers {tx.execute("INSERT INTO mutation_barriers(owner,sid,seq,barrier) VALUES(?1,?2,?3,?4)",params![&o,&sid,&(row.seq as i64),&row.barrier]).map_err(map_sql_err)?;}
        Ok(())
        }).await
    }
}
