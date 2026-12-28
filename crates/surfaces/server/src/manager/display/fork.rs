//! Fork owns immutable display references; it never duplicates thought bodies or
//! injects them into the freshly materialized model Context.
//! Synthesis runs in a single source scan using the checkpoint-backed graph and
//! persists destination records via batched transactions.
use super::{selected_attempts, source_with_storage};
use crate::manager::{Manager, safe};
use microcrab_protocol::application::WireError;
use microcrab_storage::display::ArchiveRecord;
use serde_json::json;
use std::collections::{HashMap, HashSet};

const FORK_APPEND_BATCH: usize = 512;

pub(in crate::manager) struct DisplayForkSource<'a> {
    pub(in crate::manager) source_id: &'a str,
    pub(in crate::manager) high_water: Option<u64>,
    pub(in crate::manager) history_head: Option<&'a str>,
    pub(in crate::manager) request_head: Option<&'a str>,
    /// When `Some(cp)`, truncate the forked display graph to the exact head
    /// recorded by `display_checkpoint` for `cp` (historical Turn-end fork).
    pub(in crate::manager) target_checkpoint_id: Option<&'a str>,
}

struct CandidatePointer {
    sequence: u64,
    attempt_id: String,
    graph_block: Option<String>,
    source_record_hash: String,
    graph_selected: bool,
}

pub(in crate::manager) async fn record_fork(
    manager: &Manager,
    owner: &str,
    source: DisplayForkSource<'_>,
    target: &str,
    context: &microcrab_session::context::ContextSnapshot,
) -> Result<(), WireError> {
    let source_archive =
        source_with_storage(&manager.storage, owner, source.source_id, source.source_id);
    let target_archive = source_with_storage(&manager.storage, owner, target, target);
    let source_id = source.source_id.to_owned();
    let target = target.to_owned();
    let high_water = match source.high_water {
        Some(hw) => hw,
        None => match source_archive.revision().await.map_err(safe)? {
            Some(hw) if hw > 0 => hw,
            _ => return Ok(()),
        },
    };
    if high_water == 0 {
        return Ok(());
    }
    let graph = source_archive
        .graph_at(Some(high_water))
        .await
        .map_err(safe)?;
    let Some(graph) = graph else {
        return Ok(());
    };
    // Fail closed if historical ordering is unknown, pending, or missing the
    // requested Turn-end display checkpoint.
    let target_head_override: Option<Option<&str>> = match source.target_checkpoint_id {
        Some(checkpoint_id) => match graph.checkpoint_head(checkpoint_id) {
            Some(head) => Some(head),
            None => {
                let mut writer = target_archive.open().await.map_err(safe)?;
                if writer.revision().await.map_err(safe)? != 0 {
                    return Err(safe(microcrab_session::Error::audit(
                        "Fork display destination requires reconciliation",
                    )));
                }
                writer
                    .append(
                        0,
                        &ArchiveRecord {
                            sequence: 1,
                            attempt_id: format!("fork-unavailable:{target}"),
                            event: json!({"phase":"display_projection_unavailable", "display_graph_version":1,
                                "reason":"fork_historical_display_checkpoint_missing"}),
                        },
                    )
                    .await
                    .map_err(safe)?;
                writer.flush().await.map_err(safe)?;
                return Err(safe(microcrab_session::Error::audit(
                    "Fork historical display checkpoint is unavailable",
                )));
            }
        },
        None => None,
    };
    let graph_only = !graph.blocks.is_empty() && graph.legacy_content_records == 0;
    let mut heads: HashSet<String> = source.request_head.map(str::to_owned).into_iter().collect();
    let mut checkpoints = HashSet::new();
    if !graph_only && let Some(head) = source.history_head {
        let ancestry = microcrab_storage::inspect_request_heads(
            manager.storage.runtime_port(),
            owner,
            &source_id,
            head,
        )
        .await
        .map_err(safe)?;
        for (checkpoint, request_head) in ancestry {
            checkpoints.insert(checkpoint);
            heads.extend(request_head);
        }
    }
    let selected_head = match target_head_override {
        Some(head) => head,
        None => graph
            .selection_known
            .then_some(graph.selected_head.as_deref())
            .flatten(),
    };
    async {
        if !graph.selection_known {
            let mut writer = target_archive.open().await?;
            if writer.revision().await? != 0 {
                return Err(microcrab_session::Error::audit(
                    "Fork display destination requires reconciliation",
                ));
            }
            writer
                .append(
                    0,
                    &ArchiveRecord {
                        sequence: 1,
                        attempt_id: format!("fork-unavailable:{target}"),
                        event: json!({"phase":"display_projection_unavailable", "display_graph_version":1,
                            "reason":"fork_historical_display_ordering_unavailable"}),
                    },
                )
                .await?;
            writer.flush().await?;
            return Err(microcrab_session::Error::audit(
                "Fork historical display ordering is unavailable",
            ));
        }
        if graph.pending_selection.is_some() {
            return Err(microcrab_session::Error::audit(
                "Fork graph selection requires reconciliation",
            ));
        }
        let graph_envelope = super::graph::envelope_for_head(&graph, selected_head)?;
        let graph_ids: HashSet<String> = graph_envelope["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|node| node["block_id"].as_str().map(str::to_owned))
            .collect();
        let graph_attempts: HashSet<String> = graph_envelope["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|node| node["attempt_id"].as_str().map(str::to_owned))
            .collect();
        let graph_all_attempts: HashSet<String> = graph
            .blocks
            .values()
            .map(|block| block.attempt_id.clone())
            .collect();

        // Single scan of the source archive builds anchor certificates, checks
        // fork seals, gathers nested pointers, and collects destination candidates.
        // Build the anchor index incrementally from an empty graph so `completion_index`
        // observes the exact `selected_head` at each `display_binding` record.
        let mut index = super::anchors::Index::new(&source_archive);
        let mut starts = Vec::new();
        let mut nested_pointers = Vec::new();
        let mut candidates = Vec::new();
        let mut cursor = 0u64;
        while cursor < high_water {
            let page = source_archive
                .query(cursor, Some(high_water), 128)
                .await?
                .ok_or_else(|| {
                    microcrab_session::Error::audit("Fork display source disappeared")
                })?;
            if page.records.is_empty() {
                return Err(microcrab_session::Error::audit(
                    "Fork display source scan made no progress",
                ));
            }
            for row in page.records {
                cursor = row.sequence;
                index.observe_record(&row).map_err(|err| {
                    microcrab_session::Error::audit_with_private(
                        "Fork display certificate observation failed",
                        err,
                    )
                })?;
                let phase = row.event["phase"].as_str();
                if matches!(
                    phase,
                    Some(
                        "started"
                            | "fork_record"
                            | "fork_seal"
                            | "admission_binding"
                            | "selection_intent"
                            | "selection_commit"
                            | "selection_abort"
                    )
                ) {
                    starts.push(row.clone());
                }
                if phase == Some("fork_record") {
                    nested_pointers.push(row.clone());
                }
                let graph_block = row.event["display_block"]["block_id"]
                    .as_str()
                    .or_else(|| row.event["display_source_block_id"].as_str());
                let graph_selected = graph_block.is_some_and(|id| graph_ids.contains(id))
                    || (graph_block.is_none()
                        && graph_attempts.contains(&row.attempt_id)
                        && matches!(
                            phase,
                            Some(
                                "started"
                                    | "validated"
                                    | "invalidated"
                                    | "display_binding"
                                    | "fork_record"
                            )
                        ));
                let legacy_candidate = !graph_only
                    && graph_block.is_none()
                    && !graph_all_attempts.contains(&row.attempt_id);
                if graph_selected || legacy_candidate {
                    let source_record_hash = microcrab_storage::history::content_hash(&row)?;
                    candidates.push(CandidatePointer {
                        sequence: row.sequence,
                        attempt_id: row.attempt_id,
                        graph_block: graph_block.map(str::to_owned),
                        source_record_hash,
                        graph_selected,
                    });
                }
            }
            if page.next_cursor.is_none() {
                break;
            }
        }
        let mut pointer_counts = HashMap::new();
        for row in &starts {
            if row.event["phase"] == "fork_record" {
                let key = (
                    row.event["source_session_id"].as_str().map(str::to_owned),
                    row.event["source_high_water"].as_u64(),
                );
                *pointer_counts.entry(key).or_insert(0_u64) += 1;
            }
        }
        for (key, count) in &pointer_counts {
            if !starts.iter().any(|row| {
                row.event["phase"] == "fork_seal"
                    && row.event["source_session_id"].as_str() == key.0.as_deref()
                    && row.event["source_high_water"].as_u64() == key.1
                    && row.event["pointer_count"].as_u64() == Some(*count)
            }) {
                return Err(microcrab_session::Error::audit(
                    "Fork source display prefix is incomplete",
                ));
            }
        }
        let (unadmitted, selection_pending) = super::unadmitted_heads(&starts, &checkpoints, None);
        if selection_pending {
            return Err(microcrab_session::Error::audit(
                "Fork display selection requires reconciliation",
            ));
        }
        heads.extend(unadmitted);
        let selected = if graph_only {
            HashSet::new()
        } else {
            selected_attempts(&starts, &heads)
        };
        let legacy_fork_rows: HashSet<u64> = starts
            .iter()
            .filter(|row| row.event["phase"] == "fork_record")
            .map(|row| row.sequence)
            .collect();

        // Resolve nested fork certificates in batches while keeping local remaps authoritative.
        let local_remaps = index.take_remaps();
        if !nested_pointers.is_empty() {
            let resolved = super::query::resolve_fork_records_batch(manager, owner, nested_pointers)
                .await
                .map_err(|err| {
                    microcrab_session::Error::audit_with_private(
                        "Fork display nested pointer resolution failed",
                        err.message,
                    )
                })?;
            for item in resolved {
                index.apply_certificate(&item.event).map_err(|err| {
                    microcrab_session::Error::audit_with_private(
                        "Fork display nested certificate failed",
                        err,
                    )
                })?;
            }
        }
        index.extend_remaps(local_remaps);
        let selected_anchors = index.selected_at(selected_head).map_err(|err| {
            microcrab_session::Error::audit_with_private(
                "Fork display anchor selection failed",
                err,
            )
        })?;
        let mut remap =
            super::anchors::remap_selected(&selected_anchors, &source_id, &target, context)
                .map_err(|err| {
                    microcrab_session::Error::audit_with_private(
                        "Fork display anchor remap failed",
                        err,
                    )
                })?;
        remap["display_graph_version"] = json!(1);

        let mut writer = target_archive.open().await?;
        let mut sequence = writer.revision().await?;
        if sequence != 0 {
            return Err(microcrab_session::Error::audit(
                "Fork display destination requires reconciliation",
            ));
        }
        let mut batch = Vec::with_capacity(FORK_APPEND_BATCH);
        let mut batch_start = 0u64;
        for candidate in candidates {
            let legacy_selected = !graph_only
                && !candidate.graph_selected
                && (selected.contains(&candidate.attempt_id)
                    || legacy_fork_rows.contains(&candidate.sequence));
            if !candidate.graph_selected && !legacy_selected {
                continue;
            }
            let next = sequence.checked_add(1).ok_or_else(|| {
                microcrab_session::Error::audit("Fork display sequence exhausted")
            })?;
            batch.push(ArchiveRecord {
                sequence: next,
                attempt_id: candidate.attempt_id.clone(),
                event: json!({
                    "phase":"fork_record",
                    "display_graph_version":1,
                    "source_session_id":source_id,
                    "source_sequence":candidate.sequence,
                    "source_high_water":high_water,
                    "source_attempt_id":candidate.attempt_id,
                    "display_source_block_id":candidate.graph_block,
                    "source_record_hash":candidate.source_record_hash,
                }),
            });
            sequence = next;
            if batch.len() >= FORK_APPEND_BATCH {
                writer.append_batch(batch_start, &batch).await?;
                batch.clear();
                batch_start = sequence;
            }
        }
        let pointer_count = sequence;
        let seal_seq = sequence.checked_add(1).ok_or_else(|| {
            microcrab_session::Error::audit("Fork display sequence exhausted")
        })?;
        batch.push(ArchiveRecord {
            sequence: seal_seq,
            attempt_id: format!("fork:{target}"),
            event: json!({
                "phase":"fork_seal",
                "display_graph_version":1,
                "source_session_id":source_id,
                "source_high_water":high_water,
                "pointer_count":pointer_count,
            }),
        });
        sequence = seal_seq;
        if !graph.blocks.is_empty() && (target_head_override.is_none() || selected_head.is_some()) {
            let import_seq = sequence.checked_add(1).ok_or_else(|| {
                microcrab_session::Error::audit("Fork graph sequence exhausted")
            })?;
            batch.push(ArchiveRecord {
                sequence: import_seq,
                attempt_id: format!("fork-graph:{target}"),
                event: graph.import_event_for_head(selected_head, high_water)?,
            });
            sequence = import_seq;
        }
        let remap_seq = sequence
            .checked_add(1)
            .ok_or_else(|| microcrab_session::Error::audit("Fork remap sequence exhausted"))?;
        batch.push(ArchiveRecord {
            sequence: remap_seq,
            attempt_id: format!("fork-remap:{target}"),
            event: remap,
        });
        writer.append_batch(batch_start, &batch).await?;
        writer.flush().await
    }
    .await
    .map_err(safe)
}
