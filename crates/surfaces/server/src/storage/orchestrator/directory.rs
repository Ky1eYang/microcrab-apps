//! `crate::storage::domain::Directory` adapter over `AppStorage`.
//!
//! Session settings and operation results are scoped manifests. Frozen prompts,
//! permission overrides and reusable results share their directory transaction.
//! Retired session IDs remain fenced.

use super::envelopes::{SegmentedBodyEnvelope, SettingsEnvelope};
use super::{map_store_error, unix_ms};
use crate::storage::app::AppStorage;
use crate::storage::domain::directory::{
    Directory, DirectoryPayload, OperationEntry, OperationRecord, OperationSettlement,
    RECORD_VERSION, SessionDescriptor, SessionEntry, SessionRecord,
};
use crate::storage::domain::operations::{OperationPhase, RequestBinding, TargetKind};
use async_trait::async_trait;
use microcrab_session::Error;
use microcrab_storage::bodies::{self, Segments};
use microcrab_storage::ir::{
    ContentDomain, Digest32, OwnerScope, SessionScope, SessionStateKind, StoreError,
};
use serde_json::Value;

fn settings_payload(mut record: SessionRecord) -> Result<(SessionRecord, DirectoryPayload), Error> {
    if record.prompt_config.is_none() && record.permissions.is_empty() {
        let bytes = serde_json::to_vec(&SettingsEnvelope::Inline { record: &record })?;
        return Ok((record, bytes.into()));
    }
    let prompt = record.prompt_config.take();
    let overrides = std::mem::take(&mut record.permissions);
    let mut segments = Segments::default();
    // Match Journal's exact PromptConfig encoding in the same Session domain.
    let env = SettingsEnvelope::Segmented {
        prompt: prompt
            .as_ref()
            .map(|p| segments.insert(serde_json::to_vec(p)?))
            .transpose()?,
        overrides: if overrides.is_empty() {
            None
        } else {
            Some(segments.insert(serde_json::to_vec(&overrides)?)?)
        },
        shell: &record,
    };
    let manifest = serde_json::to_vec(&env)?;
    record.prompt_config = prompt;
    record.permissions = overrides;
    Ok((
        record,
        DirectoryPayload {
            manifest,
            segments: segments.into_bytes(),
        },
    ))
}

fn result_payload(value: &Value) -> Result<DirectoryPayload, Error> {
    let raw = serde_json::to_vec(value)?;
    let mut segments = Segments::default();
    let Some(envelope) = bodies::split(&raw, &mut segments)? else {
        let inline = serde_json::to_vec(&SegmentedBodyEnvelope::Inline {
            value: value.clone(),
        })?;
        return Ok(inline.into());
    };
    let body: Value = serde_json::from_slice(&envelope)?;
    let manifest = serde_json::to_vec(&SegmentedBodyEnvelope::Segmented { body })?;
    Ok(DirectoryPayload {
        manifest,
        segments: segments.into_bytes(),
    })
}

#[derive(Clone)]
pub struct AppDirectory {
    storage: AppStorage,
}

impl AppDirectory {
    pub fn new(storage: AppStorage) -> Self {
        Self { storage }
    }

    async fn settings_body(
        &self,
        domain: &ContentDomain,
        digest: Digest32,
        missing: &'static str,
        mismatch: &'static str,
    ) -> Result<Vec<u8>, Error> {
        let body = self
            .storage
            .backend()
            .get_bytes(domain, digest)
            .await
            .map_err(map_store_error)?
            .ok_or_else(|| Error::audit(missing))?;
        if Digest32::of_bytes(&body) != digest {
            return Err(Error::audit(mismatch));
        }
        Ok(body)
    }

    async fn load_session_record(
        &self,
        desc: SessionDescriptor,
    ) -> Result<Option<SessionRecord>, Error> {
        // The creator directory lists roots only. Child session descriptors carry
        // their lineage in the storage IR and do not own root settings manifests.
        if desc.state == SessionStateKind::Retired
            || desc.scope.parent_session.is_some()
            || desc.scope.root_session != desc.scope.session_id
        {
            return Ok(None);
        }
        let Some(digest) = desc.settings else {
            return Err(Error::audit(
                "session row missing canonical settings manifest",
            ));
        };
        let domain = ContentDomain::Session {
            owner: desc.scope.owner,
            session_id: desc.scope.session_id,
        };
        let bytes = self
            .storage
            .backend()
            .get_bytes(&domain, digest)
            .await
            .map_err(map_store_error)?
            .ok_or_else(|| Error::audit("session settings manifest missing from contents"))?;
        let env: SettingsEnvelope<Value> = serde_json::from_slice(&bytes)?;
        let record = match env {
            SettingsEnvelope::Inline { record } => {
                crate::storage::domain::directory::decode_session(&serde_json::to_vec(&record)?)?
            }
            SettingsEnvelope::Segmented {
                prompt,
                overrides,
                mut shell,
            } => {
                if shell["owner"].as_str() != Some(domain.owner())
                    || shell["id"].as_str() != Some(domain.scope_key())
                {
                    return Err(Error::audit("session settings manifest scope mismatch"));
                }
                if (prompt.is_none() && overrides.is_none())
                    || shell.get("prompt_config").is_some()
                    || !shell["permissions"].as_array().is_some_and(Vec::is_empty)
                {
                    return Err(Error::audit("invalid or duplicate session settings body"));
                }
                if let Some(digest) = overrides {
                    let body = self
                        .settings_body(
                            &domain,
                            digest,
                            "session permission overrides missing from contents",
                            "session permission overrides digest mismatch",
                        )
                        .await?;
                    let rules: Value = serde_json::from_slice(&body)?;
                    if rules.as_array().is_none_or(Vec::is_empty) {
                        return Err(Error::audit(
                            "invalid session permission override reference",
                        ));
                    }
                    shell["permissions"] = rules;
                }
                // Keep Core's indexed permission diagnostics and legacy-field checks.
                let mut record = crate::storage::domain::directory::decode_session(
                    &serde_json::to_vec(&shell)?,
                )?;
                if let Some(digest) = prompt {
                    let body = self
                        .settings_body(
                            &domain,
                            digest,
                            "session prompt missing from contents",
                            "session prompt digest mismatch",
                        )
                        .await?;
                    record.prompt_config = Some(serde_json::from_slice(&body)?);
                }
                record
            }
        };
        record.validate()?;
        if record.owner != domain.owner() || record.id != domain.scope_key() {
            return Err(Error::audit("session settings manifest scope mismatch"));
        }
        Ok(Some(record))
    }

    async fn load_op_record(
        &self,
        op: OperationEntry,
        fail_on_expired: bool,
    ) -> Result<OperationRecord, Error> {
        if fail_on_expired && op.result_expired {
            return Err(Error::ExpiredResult(
                format!("operation result expired: {}", op.binding.op_id).into(),
            ));
        }
        let sid = op
            .binding
            .session_id
            .clone()
            .ok_or_else(|| Error::audit("session operation missing sid"))?;
        let result = match op.result {
            Some(digest) => {
                let domain = ContentDomain::Session {
                    owner: op.binding.owner.clone(),
                    session_id: sid.clone(),
                };
                let bytes = self
                    .storage
                    .backend()
                    .get_bytes(&domain, digest)
                    .await
                    .map_err(map_store_error)?
                    .ok_or_else(|| Error::audit("operation result manifest missing"))?;
                let env: SegmentedBodyEnvelope = serde_json::from_slice(&bytes)?;
                let value = match env {
                    SegmentedBodyEnvelope::Inline { value } => value,
                    SegmentedBodyEnvelope::Segmented { body } => {
                        let encoded = serde_json::to_vec(&body)?;
                        let hydrated = bodies::hydrate(
                            self.storage.runtime_port().as_ref(),
                            &domain,
                            &encoded,
                        )
                        .await?;
                        serde_json::from_slice::<Value>(&hydrated)?
                    }
                };
                Some(value)
            }
            None => None,
        };
        let status = op
            .error_code
            .as_deref()
            .and_then(|s| s.strip_prefix("status:"))
            .unwrap_or(match op.phase {
                OperationPhase::Admitted => "accepted",
                OperationPhase::Running => "running",
                OperationPhase::Uncertain if op.binding.method == "history.travel" => {
                    "recovery_pending"
                }
                OperationPhase::Uncertain => "unknown",
                OperationPhase::Succeeded => "completed",
                OperationPhase::Failed => "failed",
            })
            .to_owned();
        Ok(OperationRecord {
            version: RECORD_VERSION,
            id: op.binding.op_id,
            session_id: sid,
            owner: op.binding.owner,
            method: op.binding.method,
            payload_hash: op.binding.input_hash.to_hex(),
            status,
            result,
            revision: op.rev,
            created_at_ms: op.created_ms,
            updated_at_ms: op.updated_ms,
        })
    }
}

fn phase_from_status(status: &str) -> OperationPhase {
    match status {
        "accepted" => OperationPhase::Admitted,
        "running" => OperationPhase::Running,
        "unknown" | "uncertain" => OperationPhase::Uncertain,
        "succeeded" | "completed" => OperationPhase::Succeeded,
        "recovery_pending" => OperationPhase::Uncertain,
        "applied" => OperationPhase::Succeeded,
        _ => OperationPhase::Failed,
    }
}

fn status_code(record: &OperationRecord) -> Option<String> {
    // A travel operation can also report a generic unknown outcome. Only
    // recovery_pending permits the history observer to try witness recovery.
    (phase_from_status(&record.status).is_terminal()
        || (record.method == "history.travel" && record.status == "unknown"))
        .then(|| format!("status:{}", record.status))
}

fn parse_hash_or_digest(payload_hash: &str) -> Digest32 {
    Digest32::from_hex(payload_hash).unwrap_or_else(|_| Digest32::of_bytes(payload_hash.as_bytes()))
}

fn session_state_for(record: &SessionRecord) -> SessionStateKind {
    if record.pending_resolution.is_some() {
        SessionStateKind::Creating
    } else {
        SessionStateKind::Ready
    }
}

#[async_trait]
impl Directory for AppDirectory {
    async fn unavailable_unowned_count(&self) -> Result<usize, Error> {
        Ok(0)
    }

    async fn list_entries(&self, owner: &str) -> Result<Vec<SessionEntry>, Error> {
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        let rows = self
            .storage
            .backend()
            .list_sessions(&scope)
            .await
            .map_err(map_store_error)?;
        let mut out = Vec::new();
        for desc in rows {
            if desc.state == SessionStateKind::Retired {
                continue;
            }
            let sid = desc.scope.session_id.clone();
            match self.load_session_record(desc).await {
                Ok(Some(record)) => out.push(SessionEntry::Available { record }),
                Ok(None) => {}
                Err(error) => out.push(SessionEntry::Unavailable {
                    id: sid,
                    reason: error.to_string(),
                }),
            }
        }
        Ok(out)
    }

    async fn session_owner(&self, id: &str) -> Result<Option<String>, Error> {
        self.storage
            .backend()
            .session_owner_global(id)
            .await
            .map_err(map_store_error)
    }

    async fn get(&self, owner: &str, id: &str) -> Result<Option<SessionRecord>, Error> {
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        // Directory lookups expose only the owner's namespace. Do not reveal
        // whether an inaccessible identifier exists in another namespace.
        let desc = match self.storage.backend().get_session(&scope, id).await {
            Ok(Some(desc)) => desc,
            Ok(None) | Err(StoreError::DeniedScope(_)) => return Ok(None),
            Err(error) => return Err(map_store_error(error)),
        };
        self.load_session_record(desc).await
    }

    async fn list(&self, owner: &str) -> Result<Vec<SessionRecord>, Error> {
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        let rows = self
            .storage
            .backend()
            .list_sessions(&scope)
            .await
            .map_err(map_store_error)?;
        let mut out = Vec::new();
        for desc in rows {
            if let Some(rec) = self.load_session_record(desc).await? {
                out.push(rec);
            }
        }
        Ok(out)
    }

    async fn create(&self, record: SessionRecord) -> Result<SessionRecord, Error> {
        record.validate()?;
        let (record, settings) = settings_payload(record)?;
        let scope = SessionScope {
            owner: record.owner.clone(),
            root_session: record.id.clone(),
            session_id: record.id.clone(),
            parent_session: None,
            project_id: record.project_id.clone(),
        };
        self.storage
            .backend()
            .upsert_directory_session(
                scope,
                record.agent.clone(),
                record.title.clone(),
                record.pending_resolution.clone(),
                record.archived,
                session_state_for(&record),
                true,
                0,
                record.revision,
                settings,
                record.created_at_ms,
                record.updated_at_ms,
            )
            .await
            .map_err(map_store_error)?;
        Ok(record)
    }

    async fn replace(
        &self,
        owner: &str,
        expected_revision: u64,
        record: SessionRecord,
    ) -> Result<SessionRecord, Error> {
        record.validate()?;
        if record.owner != owner {
            return Err(Error::denied("session owner mismatch"));
        }
        let (record, settings) = settings_payload(record)?;
        let scope = SessionScope {
            owner: record.owner.clone(),
            root_session: record.id.clone(),
            session_id: record.id.clone(),
            parent_session: None,
            project_id: record.project_id.clone(),
        };
        self.storage
            .backend()
            .upsert_directory_session(
                scope,
                record.agent.clone(),
                record.title.clone(),
                record.pending_resolution.clone(),
                record.archived,
                session_state_for(&record),
                false,
                expected_revision,
                record.revision,
                settings,
                record.created_at_ms,
                record.updated_at_ms,
            )
            .await
            .map_err(map_store_error)?;
        Ok(record)
    }

    async fn get_operation(&self, owner: &str, id: &str) -> Result<Option<OperationRecord>, Error> {
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        let op = match self.storage.backend().get_operation(&scope, id).await {
            Ok(Some(op)) => op,
            Ok(None) | Err(StoreError::DeniedScope(_)) => return Ok(None),
            Err(error) => return Err(map_store_error(error)),
        };
        Ok(Some(self.load_op_record(op, true).await?))
    }

    async fn list_operations(
        &self,
        owner: &str,
        session_id: &str,
    ) -> Result<Vec<OperationRecord>, Error> {
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        let ops = self
            .storage
            .backend()
            .list_session_operations(&scope, session_id)
            .await
            .map_err(map_store_error)?;
        let mut out = Vec::with_capacity(ops.len());
        for op in ops {
            out.push(self.load_op_record(op, false).await?);
        }
        Ok(out)
    }

    async fn create_operation(&self, record: OperationRecord) -> Result<OperationRecord, Error> {
        record.validate()?;
        let result = record.result.as_ref().map(result_payload).transpose()?;
        let binding = RequestBinding {
            op_id: record.id.clone(),
            owner: record.owner.clone(),
            target_kind: TargetKind::Session,
            session_id: Some(record.session_id.clone()),
            subject: None,
            method: record.method.clone(),
            input_hash: parse_hash_or_digest(&record.payload_hash),
        };
        self.storage
            .backend()
            .upsert_directory_operation(
                binding,
                phase_from_status(&record.status),
                true,
                0,
                record.revision,
                result,
                status_code(&record),
                record.created_at_ms,
                record.updated_at_ms,
            )
            .await
            .map_err(map_store_error)?;
        Ok(record)
    }

    async fn replace_operation(
        &self,
        owner: &str,
        expected_revision: u64,
        record: OperationRecord,
    ) -> Result<OperationRecord, Error> {
        record.validate()?;
        if record.owner != owner {
            return Err(Error::denied("operation owner mismatch"));
        }
        let result = record.result.as_ref().map(result_payload).transpose()?;
        let binding = RequestBinding {
            op_id: record.id.clone(),
            owner: record.owner.clone(),
            target_kind: TargetKind::Session,
            session_id: Some(record.session_id.clone()),
            subject: None,
            method: record.method.clone(),
            input_hash: parse_hash_or_digest(&record.payload_hash),
        };
        self.storage
            .backend()
            .upsert_directory_operation(
                binding,
                phase_from_status(&record.status),
                false,
                expected_revision,
                record.revision,
                result,
                status_code(&record),
                record.created_at_ms,
                record.updated_at_ms,
            )
            .await
            .map_err(map_store_error)?;
        Ok(record)
    }

    async fn settle_operation(
        &self,
        owner: &str,
        settlement: OperationSettlement,
    ) -> Result<(SessionRecord, OperationRecord), Error> {
        if settlement.session.owner != owner || settlement.operation.owner != owner {
            return Err(Error::denied("settlement owner mismatch"));
        }
        settlement.session.validate()?;
        settlement.operation.validate()?;
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        let (session, settings) = settings_payload(settlement.session)?;
        let result = settlement
            .operation
            .result
            .as_ref()
            .map(result_payload)
            .transpose()?;
        let phase = phase_from_status(&settlement.operation.status);
        if !phase.is_terminal() {
            return Err(Error::protocol(
                "settlement requires a terminal operation status",
            ));
        }
        let sid = &session.id;
        if settlement.operation.session_id != *sid {
            return Err(Error::protocol("settlement session mismatch"));
        }
        let backend = self.storage.backend();
        let existing = backend
            .get_operation(&scope, &settlement.operation.id)
            .await
            .map_err(map_store_error)?;
        let expected_input = Digest32::from_hex(&settlement.operation.payload_hash)
            .map_err(|_| Error::protocol("invalid settlement payload hash"))?;
        if let Some(op) = &existing {
            if op.binding.owner != owner
                || op.binding.target_kind != TargetKind::Session
                || op.binding.subject.is_some()
                || op.binding.session_id.as_deref() != Some(sid.as_str())
                || op.binding.method != settlement.operation.method
                || op.binding.input_hash != expected_input
                || op.created_ms != settlement.operation.created_at_ms
            {
                return Err(Error::protocol("settlement operation binding mismatch"));
            }
            // The backend advances both row revisions by one. Reject an
            // inconsistent manifest before it can become the current record.
            // Replays return the latest session and the original receipt.
            if !op.phase.is_terminal()
                && (settlement.expected_session_revision.checked_add(1) != Some(session.revision)
                    || settlement.expected_operation_revision.checked_add(1)
                        != Some(settlement.operation.revision))
            {
                return Err(Error::protocol("settlement revision mismatch"));
            }
        }
        let (settled_commit, expected_journal_rev) = match existing
            .as_ref()
            .filter(|op| op.phase.is_terminal())
        {
            Some(op) => {
                // Replaying a terminal settlement preserves the original commit binding
                // and resolves any witness by operation identity independently of current head.
                match (&op.settled_commit, &settlement.journal_cursor) {
                    (Some(cid), Some(cursor)) => {
                        if cursor.session_id != *sid {
                            return Err(Error::protocol("settlement cursor session mismatch"));
                        }
                        let witness = backend
                            .get_commit_witness(&scope, sid, cid)
                            .await
                            .map_err(map_store_error)?
                            .ok_or_else(|| {
                                Error::protocol("missing original settlement witness")
                            })?;
                        let target_digest =
                            Digest32::from_hex(&cursor.checkpoint_id).map_err(map_store_error)?;
                        if witness.op_id.as_deref() != Some(op.binding.op_id.as_str())
                            || witness.target != target_digest
                        {
                            return Err(Error::protocol("settlement witness mismatch on replay"));
                        }
                    }
                    (Some(_), None) => {
                        return Err(Error::protocol(
                            "settlement replay missing bound journal cursor",
                        ));
                    }
                    (None, _) => {}
                }
                (op.settled_commit.clone(), None)
            }
            None => match &settlement.journal_cursor {
                None => (None, None),
                Some(cursor) => {
                    if cursor.session_id != *sid {
                        return Err(Error::protocol("settlement cursor session mismatch"));
                    }
                    let digest =
                        Digest32::from_hex(&cursor.checkpoint_id).map_err(map_store_error)?;
                    let head =
                        microcrab_storage::ir::JournalPort::get_head(&**backend, &scope, sid)
                            .await
                            .map_err(map_store_error)?
                            .ok_or_else(|| Error::protocol("missing settlement journal head"))?;
                    let node = backend
                        .get_node(&scope, sid, digest)
                        .await
                        .map_err(map_store_error)?
                        .ok_or_else(|| Error::protocol("missing settlement checkpoint"))?;
                    if head.selected != Some(digest) || node.epoch != cursor.epoch {
                        return Err(Error::protocol("settlement cursor no longer selected"));
                    }
                    // Ordinary turns acknowledge a cursor. Only operation-bound
                    // travel publishes a separate witness for the directory to release.
                    let bound = if let Some(id) = head.witness {
                        let witness = backend
                            .get_commit_witness(&scope, sid, &id)
                            .await
                            .map_err(map_store_error)?
                            .ok_or_else(|| Error::protocol("missing travel witness"))?;
                        (witness.op_id.as_deref() == Some(settlement.operation.id.as_str()))
                            .then_some(id)
                    } else {
                        None
                    };
                    (bound, Some(head.rev))
                }
            },
        };
        let outcome = backend
            .settle_session_operation(
                &scope,
                &settlement.operation.id,
                settlement.expected_operation_revision,
                settlement.expected_session_revision,
                session_state_for(&session),
                Some(settings),
                phase,
                result,
                Some(format!("status:{}", settlement.operation.status)),
                settled_commit,
                expected_journal_rev,
                settlement.operation.updated_at_ms,
            )
            .await
            .map_err(map_store_error)?;
        if outcome.replayed {
            let (session, operation) = outcome.value;
            let record = self
                .load_session_record(session)
                .await?
                .ok_or_else(|| Error::protocol("settled session retired"))?;
            return Ok((record, self.load_op_record(operation, true).await?));
        }
        Ok((session, settlement.operation))
    }

    async fn remove(&self, owner: &str, id: &str, expected_revision: u64) -> Result<usize, Error> {
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        self.storage
            .backend()
            .retire_directory_session(&scope, id, expected_revision, unix_ms())
            .await
            .map_err(map_store_error)
    }

    async fn close(&self) -> Result<(), Error> {
        self.storage.drain().await.map_err(map_store_error)
    }
}
