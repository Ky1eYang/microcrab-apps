//! Mode-A Teamwork Broker: dormant member waking, read-only PersonalLibrary mounts,
//! internal subscriber liveness bridge, initial yield waiting, and cross-turn +1 reply forwarding.
use super::super::{Manager, external_inbox::ExternalInboxReceipt, safe};
use microcrab_protocol::application::WireError;
use microcrab_storage::TeamworkRecord;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug)]
pub(in crate::manager) struct ActiveDialogueEntry {
    pub(crate) teamwork_id: String,
    pub(crate) alias: String,
    pub(crate) target_session_id: String,
    pub(crate) dialogue_id: String,
    pub(crate) admitted_turn: Option<u64>,
    pub(crate) chunks_received: usize,
    pub(crate) closed: bool,
    pub(crate) cancel: CancellationToken,
}

#[derive(Default)]
pub(in crate::manager) struct BrokerState {
    dialogues: Mutex<HashMap<(String, String), ActiveDialogueEntry>>,
}

impl BrokerState {
    pub(in crate::manager) fn open_dialogues_for_teamwork(
        &self,
        teamwork_id: &str,
    ) -> Vec<ActiveDialogueEntry> {
        self.dialogues
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|entry| entry.teamwork_id == teamwork_id && !entry.closed)
            .cloned()
            .collect()
    }

    pub(in crate::manager) fn insert(&self, entry: ActiveDialogueEntry) {
        self.dialogues.lock().unwrap_or_else(|e| e.into_inner()).insert(
            (entry.teamwork_id.clone(), entry.dialogue_id.clone()),
            entry,
        );
    }

    pub(in crate::manager) fn update_progress(
        &self,
        teamwork_id: &str,
        dialogue_id: &str,
        chunks_received: usize,
        closed: bool,
    ) {
        let mut map = self.dialogues.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = map.get_mut(&(teamwork_id.to_owned(), dialogue_id.to_owned())) {
            entry.chunks_received = chunks_received;
            if closed {
                entry.closed = true;
            }
        }
    }

    pub(in crate::manager) fn take_dialogue(
        &self,
        teamwork_id: &str,
        dialogue_id: &str,
    ) -> Option<ActiveDialogueEntry> {
        self.dialogues
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(teamwork_id.to_owned(), dialogue_id.to_owned()))
    }

    pub(in crate::manager) fn cancel_teamwork(&self, teamwork_id: &str) -> Vec<(String, String)> {
        let mut map = self.dialogues.lock().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<(String, String)> = map
            .keys()
            .filter(|(tw, _)| tw == teamwork_id)
            .cloned()
            .collect();
        let mut removed = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some(entry) = map.remove(&key) {
                entry.cancel.cancel();
                removed.push((entry.target_session_id, entry.dialogue_id));
            }
        }
        removed
    }

    pub(in crate::manager) fn stop_all(&self) {
        let mut map = self.dialogues.lock().unwrap_or_else(|e| e.into_inner());
        for entry in map.values() {
            entry.cancel.cancel();
        }
        map.clear();
    }
}

#[derive(Clone, Serialize)]
pub(crate) struct DispatchedChunk {
    pub(crate) index: u64,
    pub(crate) message: String,
    pub(crate) is_final: bool,
    pub(crate) at_ms: u64,
}

#[derive(Serialize)]
pub(crate) struct DispatchOutcome {
    pub(crate) status: &'static str,
    pub(crate) alias: String,
    pub(crate) project_id: String,
    pub(crate) session_id: String,
    pub(crate) dialogue_id: String,
    pub(crate) mounted_references: Vec<String>,
    pub(crate) chunks: Vec<DispatchedChunk>,
    pub(crate) is_final: bool,
    pub(crate) pending: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) next_step: Option<&'static str>,
}

pub(crate) async fn dispatch(
    manager: &Arc<Manager>,
    owner: &str,
    teamwork_id: &str,
    alias: &str,
    body: &str,
    ref_ids: &[String],
    yield_ms: u32,
) -> Result<DispatchOutcome, WireError> {
    if body.trim().is_empty() || body.len() > 8192 {
        return Err(WireError::new(
            "invalid_params",
            "Teamwork dispatch body must be 1..=8192 non-blank UTF-8 bytes",
        ));
    }
    if ref_ids.len() > 16 {
        return Err(WireError::new(
            "invalid_params",
            "Teamwork dispatch references cannot exceed 16 items",
        ));
    }
    let record = manager
        .teamworks
        .get(owner, teamwork_id)
        .await
        .map_err(safe)?
        .ok_or_else(|| WireError::new("not_found", "Teamwork record unavailable"))?;
    let member = record
        .members
        .iter()
        .find(|m| m.alias == alias)
        .ok_or_else(|| WireError::new("not_found", format!("Unknown Teamwork member '{alias}'")))?
        .clone();
    if !member.enabled {
        return Err(WireError::new(
            "disabled",
            format!("Teamwork member '{alias}' is disabled"),
        ));
    }
    let member_session = manager
        .directory
        .get(owner, &member.session_id)
        .await
        .map_err(safe)?
        .ok_or_else(|| WireError::new("not_found", "Member session no longer exists"))?;
    if member_session.archived
        || member_session.project_id.as_deref() != Some(member.project_id.as_str())
    {
        return Err(WireError::new(
            "unavailable",
            "Member session is archived or detached from its Project",
        ));
    }

    // 1. Verify and mount requested owner PersonalLibrary references read-only onto target session.
    let mut mounted_titles = Vec::with_capacity(ref_ids.len());
    for ref_id in ref_ids {
        let obj = manager
            .personal_library
            .get(owner, ref_id)
            .await
            .map_err(safe)?
            .ok_or_else(|| {
                WireError::new(
                    "not_found",
                    format!("PersonalLibrary object '{ref_id}' not found in owner library"),
                )
            })?;
        let _ = manager
            .personal_library
            .mount_session(owner, ref_id, &member.session_id)
            .await
            .map_err(safe)?;
        mounted_titles.push(format!("- {ref_id}: {}", obj.summary.title));
    }
    if !ref_ids.is_empty() {
        manager.try_refresh_session(&member.session_id).await;
    }

    let outbound_body = if mounted_titles.is_empty() {
        body.to_owned()
    } else {
        format!(
            "[Teamwork Shared References]\n{}\n\n{}",
            mounted_titles.join("\n"),
            body
        )
    };

    // 2. Resolve internal Server-managed bearer and enqueue via external inbox (activates dormant Session).
    let bearer = manager
        .resolve_teamwork_bearer(
            owner,
            &member.project_id,
            &member.session_id,
            &member.speaker_identity,
        )
        .await?;
    let operation_id = uuid::Uuid::new_v4().to_string();
    let receipt = manager
        .external_inbox(
            member.session_id.clone(),
            bearer.clone(),
            operation_id,
            Some(outbound_body),
        )
        .await?;
    let ExternalInboxReceipt::Dialogue(dialogue) = receipt else {
        return Err(WireError::new(
            "unsupported",
            "Member session produced a legacy receipt instead of external dialogue",
        ));
    };
    let dialogue_id = dialogue.dialogue_id.clone();

    // 3. Hold internal peer liveness open so cross-turn +1 replies remain valid until closed.
    manager.register_internal_dialogue_subscriber(&member.session_id, &dialogue_id);
    let cancel = CancellationToken::new();
    manager.teamwork_broker.insert(ActiveDialogueEntry {
        teamwork_id: record.id.clone(),
        alias: member.alias.clone(),
        target_session_id: member.session_id.clone(),
        dialogue_id: dialogue_id.clone(),
        admitted_turn: Some(dialogue.receipt.ordinal),
        chunks_received: 0,
        closed: false,
        cancel: cancel.clone(),
    });

    // 4. Observe committed reply chunks up to `yield_ms`.
    let reader = manager.external_reply_reader(
        member.session_id.clone(),
        bearer,
        dialogue_id.clone(),
    )?;
    let bounded_yield = Duration::from_millis(u64::from(yield_ms.min(30_000)));
    let deadline = Instant::now() + bounded_yield;
    let mut chunks = Vec::new();
    let mut is_final = false;

    loop {
        if cancel.is_cancelled() {
            break;
        }
        if let Ok(Some((observed_chunks, reached_final, has_terminal))) = reader
            .observe(|snapshot| {
                snapshot.reply.map(|reply| {
                    let mapped: Vec<DispatchedChunk> = reply
                        .chunks()
                        .iter()
                        .map(|chunk| DispatchedChunk {
                            index: chunk.index(),
                            message: chunk.message().to_owned(),
                            is_final: chunk.is_final(),
                            at_ms: chunk.at_ms(),
                        })
                        .collect();
                    let reached_final = mapped.iter().any(|chunk| chunk.is_final);
                    let has_terminal = reply.terminal().is_some();
                    (mapped, reached_final, has_terminal)
                })
            })
            .await
        {
            chunks = observed_chunks;
            is_final = reached_final;
            if is_final || (has_terminal && !chunks.is_empty()) {
                break;
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_millis(50)) => {}
        }
    }

    let next_expected_index: u64 = chunks.last().map_or(0, |c| c.index + 1);
    manager.teamwork_broker.update_progress(
        &record.id,
        &dialogue_id,
        chunks.len(),
        is_final,
    );

    if is_final {
        manager.unregister_internal_dialogue_subscriber(&member.session_id, &dialogue_id);
        manager.teamwork_broker.take_dialogue(&record.id, &dialogue_id);
    } else {
        // 5. Keep watching asynchronously for cross-turn +1 replies and forward them to Teamwork session.
        spawn_reply_forwarder(
            manager.clone(),
            record,
            member.alias.clone(),
            member.session_id.clone(),
            dialogue_id.clone(),
            reader,
            next_expected_index,
            cancel,
        );
    }

    Ok(DispatchOutcome {
        status: if is_final { "completed" } else { "open" },
        alias: member.alias,
        project_id: member.project_id,
        session_id: member.session_id,
        dialogue_id,
        mounted_references: ref_ids.to_vec(),
        chunks,
        is_final,
        pending: !is_final,
        next_step: if !is_final {
            Some("end_turn_to_receive_async_reply")
        } else {
            None
        },
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Background reply watcher owns independent Manager, Teamwork identity, Reader, cursor and cancellation handles"
)]
fn spawn_reply_forwarder(
    manager: Arc<Manager>,
    record: TeamworkRecord,
    alias: String,
    member_session_id: String,
    dialogue_id: String,
    reader: super::super::external_inbox::reply::ReplyReader,
    mut next_index: u64,
    cancel: CancellationToken,
) {
    let stop = reader.stop();
    let tracked_manager = manager.clone();
    let _ = manager.track(async move {
        let manager = tracked_manager;
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = stop.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_millis(120)) => {}
            }
            if cancel.is_cancelled() || stop.is_cancelled() {
                break;
            }
            let Ok(observation) = reader
                .observe(|snapshot| {
                    snapshot.reply.map(|reply| {
                        let new_chunks: Vec<DispatchedChunk> = reply
                            .chunks()
                            .iter()
                            .filter(|chunk| chunk.index() >= next_index)
                            .map(|chunk| DispatchedChunk {
                                index: chunk.index(),
                                message: chunk.message().to_owned(),
                                is_final: chunk.is_final(),
                                at_ms: chunk.at_ms(),
                            })
                            .collect();
                        let total_chunks = reply.chunks().len();
                        let reached_final = reply.chunks().iter().any(|c| c.is_final());
                        (new_chunks, total_chunks, reached_final)
                    })
                })
                .await
            else {
                break;
            };
            if let Some((new_chunks, total_chunks, reached_final)) = observation {
                if !new_chunks.is_empty() {
                    next_index = new_chunks.last().map_or(next_index, |c| c.index + 1);
                    manager.teamwork_broker.update_progress(
                        &record.id,
                        &dialogue_id,
                        total_chunks,
                        reached_final,
                    );
                    for chunk in &new_chunks {
                        let update = format!(
                            "[Teamwork Reply Update | member={alias} | dialogue_id={dialogue_id} | chunk_index={} | is_final={}]\n{}",
                            chunk.index, chunk.is_final, chunk.message
                        );
                        let _ = super::super::commands::enqueue_teamwork_update(
                            &manager,
                            &record.owner,
                            &record.teamwork_session_id,
                            super::teamwork_reply_source_identity(&alias),
                            update,
                        )
                        .await;
                    }
                }
                if reached_final {
                    manager.unregister_internal_dialogue_subscriber(&member_session_id, &dialogue_id);
                    manager.teamwork_broker.take_dialogue(&record.id, &dialogue_id);
                    break;
                }
            }
        }
    });
}

pub(crate) async fn close_dialogue(
    manager: &Manager,
    owner: &str,
    teamwork_id: &str,
    alias: Option<&str>,
    dialogue_id: &str,
) -> Result<Value, WireError> {
    let record = manager
        .teamworks
        .get(owner, teamwork_id)
        .await
        .map_err(safe)?
        .ok_or_else(|| WireError::new("not_found", "Teamwork record unavailable"))?;

    let target = if let Some(entry) = manager.teamwork_broker.take_dialogue(&record.id, dialogue_id)
    {
        if let Some(expected_alias) = alias
            && entry.alias != expected_alias
        {
            manager.teamwork_broker.insert(entry);
            return Err(WireError::new(
                "not_found",
                "Dialogue does not belong to the specified member alias",
            ));
        }
        entry.cancel.cancel();
        (entry.alias, entry.target_session_id)
    } else if let Some(expected_alias) = alias {
        let member = record
            .members
            .iter()
            .find(|m| m.alias == expected_alias)
            .ok_or_else(|| WireError::new("not_found", "Unknown Teamwork member alias"))?;
        (member.alias.clone(), member.session_id.clone())
    } else {
        return Err(WireError::new(
            "not_found",
            "Active Teamwork dialogue was not found",
        ));
    };

    manager
        .close_internal_dialogue(&target.1, dialogue_id)
        .await;

    Ok(json!({
        "status": "closed",
        "alias": target.0,
        "dialogue_id": dialogue_id,
    }))
}
