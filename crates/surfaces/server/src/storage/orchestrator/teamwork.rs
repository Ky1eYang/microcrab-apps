//! `crate::storage::domain::TeamworkStore` adapter over `AppStorage`.

use super::map_store_error;
use crate::storage::app::AppStorage;
use async_trait::async_trait;
use microcrab_session::Error;
use crate::storage::domain::ir::TeamworkEntry;
use microcrab_storage::ir::{OwnerScope, StoreError};
use crate::storage::domain::teamwork::TEAMWORK_RECORD_VERSION;
use crate::storage::domain::{TeamworkMember, TeamworkRecord, TeamworkStore};

#[derive(Clone)]
pub struct AppTeamworkStore {
    storage: AppStorage,
}

impl AppTeamworkStore {
    pub fn new(storage: AppStorage) -> Self {
        Self { storage }
    }

    /// Create or replace a teamwork record atomically with an idempotent `OwnerReceipt`.
    pub async fn put_with_op(
        &self,
        op_id: &str,
        owner: &str,
        expected_revision: u64,
        record: TeamworkRecord,
        now_ms: u64,
    ) -> Result<(crate::storage::domain::ir::OwnerReceipt, bool), Error> {
        self.put_with_op_hash(op_id, owner, expected_revision, record, None, None, now_ms)
            .await
    }

    pub async fn put_with_op_hash(
        &self,
        op_id: &str,
        owner: &str,
        expected_revision: u64,
        record: TeamworkRecord,
        speakers: Option<crate::storage::orchestrator::receipts::SpeakerUpdate>,
        request_hash: Option<microcrab_storage::ir::Digest32>,
        now_ms: u64,
    ) -> Result<(crate::storage::domain::ir::OwnerReceipt, bool), Error> {
        record.validate()?;
        if record.owner != owner {
            return Err(Error::denied("teamwork owner mismatch"));
        }
        let members_bytes = serde_json::to_vec(&record.members)?;
        let entry = TeamworkEntry {
            owner: record.owner.clone(),
            team_id: record.id.clone(),
            team_session_id: record.teamwork_session_id.clone(),
            project_id: record.host_project_id.clone(),
            rev: expected_revision.saturating_add(1),
            name: record.name.clone(),
            description: record.description.clone(),
            members_bytes,
            created_ms: record.created_at_ms,
            updated_ms: record.updated_at_ms,
        };
        let mutation = crate::storage::orchestrator::receipts::OwnerMutation::TeamworkPut {
            speakers,
            entry,
            expected_rev: expected_revision,
            request_hash,
        };
        let binding = mutation
            .canonical_binding(op_id, owner)
            .map_err(map_store_error)?;
        let outcome = self
            .storage
            .backend()
            .execute_owner_mutation_with_op(binding, mutation, now_ms)
            .await
            .map_err(map_store_error)?;
        Ok((outcome.value, outcome.replayed))
    }

    /// Read-only observation of a committed teamwork operation receipt after a lost ACK.
    /// Rejects observations whose persisted `RequestBinding` differs from `expected`.
    pub async fn observe_operation(
        &self,
        owner: &str,
        op_id: &str,
        expected: &crate::storage::domain::ir::RequestBinding,
    ) -> Result<Option<crate::storage::domain::ir::OwnerReceipt>, Error> {
        expected.validate().map_err(map_store_error)?;
        if expected.owner != owner
            || expected.op_id != op_id
            || expected.target_kind != crate::storage::domain::ir::TargetKind::Teamwork
        {
            return Err(map_store_error(StoreError::InvalidInput(
                "teamwork observe_operation binding mismatch".into(),
            )));
        }
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        let Some(entry) = self
            .storage
            .backend()
            .get_operation(&scope, op_id)
            .await
            .map_err(map_store_error)?
        else {
            return Ok(None);
        };
        if entry.binding != *expected {
            return Err(map_store_error(StoreError::Conflict(
                "owner operation id bound to different request".into(),
            )));
        }
        Ok(entry.owner_receipt)
    }
}

fn decode_row(
    owner: String,
    team_id: String,
    team_session: String,
    project_id: String,
    rev: u64,
    name: String,
    description: String,
    members_bytes: Vec<u8>,
    created_ms: u64,
    updated_ms: u64,
) -> Result<TeamworkRecord, Error> {
    let members: Vec<TeamworkMember> = serde_json::from_slice(&members_bytes)?;
    let rec = TeamworkRecord {
        version: TEAMWORK_RECORD_VERSION,
        id: team_id,
        owner,
        name,
        description,
        host_project_id: project_id,
        teamwork_session_id: team_session,
        members,
        revision: rev,
        created_at_ms: created_ms,
        updated_at_ms: updated_ms,
    };
    rec.validate()?;
    Ok(rec)
}

#[async_trait]
impl TeamworkStore for AppTeamworkStore {
    async fn list(&self, owner: &str) -> Result<Vec<TeamworkRecord>, Error> {
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        let rows = self
            .storage
            .backend()
            .list_teamworks(&scope)
            .await
            .map_err(map_store_error)?;
        rows.into_iter()
            .map(|r| {
                decode_row(
                    r.owner,
                    r.team_id,
                    r.team_session,
                    r.project_id,
                    r.rev,
                    r.name,
                    r.description,
                    r.members_bytes,
                    r.created_ms,
                    r.updated_ms,
                )
            })
            .collect()
    }

    async fn get(&self, owner: &str, id: &str) -> Result<Option<TeamworkRecord>, Error> {
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        let entry = self
            .storage
            .backend()
            .get_teamwork(&scope, id)
            .await
            .map_err(map_store_error)?;
        entry
            .map(|t| {
                decode_row(
                    t.owner,
                    t.team_id,
                    t.team_session_id,
                    t.project_id,
                    t.rev,
                    t.name,
                    t.description,
                    t.members_bytes,
                    t.created_ms,
                    t.updated_ms,
                )
            })
            .transpose()
    }

    async fn get_by_session(
        &self,
        owner: &str,
        session_id: &str,
    ) -> Result<Option<TeamworkRecord>, Error> {
        let all = self.list(owner).await?;
        Ok(all
            .into_iter()
            .find(|r| r.teamwork_session_id == session_id))
    }

    async fn create(&self, record: TeamworkRecord) -> Result<TeamworkRecord, Error> {
        record.validate()?;
        if record.revision != 1 {
            return Err(Error::config("new teamwork revision must be 1"));
        }
        let members_bytes = serde_json::to_vec(&record.members)?;
        let entry = TeamworkEntry {
            owner: record.owner.clone(),
            team_id: record.id.clone(),
            team_session_id: record.teamwork_session_id.clone(),
            project_id: record.host_project_id.clone(),
            rev: 1,
            name: record.name.clone(),
            description: record.description.clone(),
            members_bytes,
            created_ms: record.created_at_ms,
            updated_ms: record.updated_at_ms,
        };
        self.storage
            .backend()
            .put_teamwork(entry, 0)
            .await
            .map_err(|err| match err {
                StoreError::Conflict(_) => {
                    Error::Protocol("teamwork revision conflict; reload before saving".into())
                }
                other => map_store_error(other),
            })?;
        Ok(record)
    }

    async fn replace(
        &self,
        owner: &str,
        expected_revision: u64,
        record: TeamworkRecord,
    ) -> Result<TeamworkRecord, Error> {
        record.validate()?;
        if record.owner != owner {
            return Err(Error::denied("teamwork owner mismatch"));
        }
        let members_bytes = serde_json::to_vec(&record.members)?;
        let entry = TeamworkEntry {
            owner: record.owner.clone(),
            team_id: record.id.clone(),
            team_session_id: record.teamwork_session_id.clone(),
            project_id: record.host_project_id.clone(),
            rev: record.revision,
            name: record.name.clone(),
            description: record.description.clone(),
            members_bytes,
            created_ms: record.created_at_ms,
            updated_ms: record.updated_at_ms,
        };
        let out = self
            .storage
            .backend()
            .put_teamwork(entry, expected_revision)
            .await
            .map_err(|err| match err {
                StoreError::Conflict(_) => {
                    Error::Protocol("teamwork revision conflict; reload before saving".into())
                }
                other => map_store_error(other),
            })?;
        let mut updated = record;
        updated.revision = out.value.rev;
        Ok(updated)
    }

    async fn delete(&self, owner: &str, id: &str) -> Result<bool, Error> {
        let Some(existing) = self.get(owner, id).await? else {
            return Ok(false);
        };
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        self.storage
            .backend()
            .delete_teamwork(&scope, id, existing.revision)
            .await
            .map_err(map_store_error)
    }

    async fn close(&self) -> Result<(), Error> {
        self.storage.drain().await.map_err(map_store_error)
    }
}
