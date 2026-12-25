//! One owner fence for key replacement and one Session fence for lifecycle changes.
//! The selected checkpoint is immutable. Only reuse a verified frame for the same
//! owner, Session and digest. The inbox head and current credentials remain mutable.
use super::{CredentialUse, Manager, auth_error, backend, denied, missing};
use crate::storage::domain::SessionRecord;
use microcrab_protocol::application::WireError;
use microcrab_session::state::communication::{
    AgentId,
    inbox::{ExternalCredentialIncarnation, OperationReceipt},
};
use microcrab_storage::{
    history::{SelectedInbox, read_selected_inbox},
    ir::{
        Digest32, InboxHeadEntry, InboxPort, JournalHeadEntry, JournalPort, OwnerScope, StoreError,
    },
};
use std::sync::Arc;
use tokio::sync::OwnedMutexGuard;

/// Private, non-debuggable authorization snapshot. Neither this nor the bearer is a DTO.
#[derive(Clone)]
pub(crate) struct A2aSessionAuth {
    pub(crate) session_id: String,
    owner: String,
    project: String,
    pub(super) agent: Option<AgentId>,
    pub(super) identity: String,
    pub(crate) witness: Option<[u8; 32]>,
}

impl A2aSessionAuth {
    pub(super) fn incarnation(&self) -> Option<ExternalCredentialIncarnation> {
        self.witness.map(ExternalCredentialIncarnation::new)
    }
}

pub(super) struct Access {
    pub(super) record: SessionRecord,
    pub(super) auth: A2aSessionAuth,
    selected: Option<(Digest32, Arc<SelectedInbox>)>,
    _speaker: OwnedMutexGuard<()>,
    _lifecycle: OwnedMutexGuard<()>,
}

#[derive(Default)]
pub(super) struct ReadCache {
    pub(super) pinned: Option<A2aSessionAuth>,
    pub(super) selected: Option<(Digest32, Arc<SelectedInbox>)>,
    pub(super) operation: Option<String>,
}

fn unavailable(error: StoreError) -> WireError {
    backend(crate::storage::orchestrator::map_store_error(error))
}

#[derive(PartialEq, Eq)]
pub(super) struct Heads {
    journal: Option<JournalHeadEntry>,
    inbox: Option<InboxHeadEntry>,
}

impl Manager {
    pub(super) async fn external_heads(&self, record: &SessionRecord) -> Result<Heads, WireError> {
        let owner = OwnerScope::new(&record.owner).map_err(unavailable)?;
        let storage = self.storage.backend().as_ref();
        let journal = JournalPort::get_head(storage, &owner, &record.id)
            .await
            .map_err(unavailable)?;
        let inbox = InboxPort::get_head(storage, &owner, &record.id)
            .await
            .map_err(unavailable)?;
        Ok(Heads { journal, inbox })
    }

    async fn selected_root(
        &self,
        record: &SessionRecord,
        heads: &Heads,
        cached: Option<&(Digest32, Arc<SelectedInbox>)>,
    ) -> Result<Option<(Digest32, Arc<SelectedInbox>)>, WireError> {
        let Some(node) = heads.journal.as_ref().and_then(|head| head.selected) else {
            // A newly created directory root may still await its first checkpoint.
            return if heads.inbox.is_none() {
                Ok(None)
            } else {
                Err(denied())
            };
        };
        let selected = match cached {
            Some((digest, selected)) if *digest == node => selected.clone(),
            _ => {
                #[cfg(test)]
                super::read_probe::record(|r| r.checkpoint += 1);
                Arc::new(
                    read_selected_inbox(
                        self.storage.runtime_port(),
                        &record.owner,
                        &record.id,
                        node,
                    )
                    .await
                    .map_err(backend)?
                    .ok_or_else(denied)?,
                )
            }
        };
        if !selected.is_persistent_root()
            || heads.inbox.as_ref().is_some_and(|head| {
                head.agent != selected.agent_id().as_str()
                    || head.owner != record.owner
                    || head.session_id != record.id
            })
        {
            return Err(denied());
        }
        Ok(Some((node, selected)))
    }

    /// Caller holds the speaker gate. This read must not take a lifecycle lock in reverse order.
    pub(in crate::manager) async fn external_root_eligible(
        &self,
        record: &SessionRecord,
    ) -> Result<bool, WireError> {
        if record.archived
            || record.project_id.is_none()
            || !self.record_allowed(record)
            || super::super::deletion::tombstone::read(self, &record.id)
                .await
                .is_some()
        {
            return Ok(false);
        }
        let heads = self.external_heads(record).await?;
        match self.selected_root(record, &heads, None).await {
            Ok(_) => Ok(true),
            Err(error) if error.code == "unauthenticated" => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn authenticate_a2a_session(
        &self,
        id: &str,
        bearer: &str,
    ) -> Result<A2aSessionAuth, WireError> {
        Ok(self.external_access(id, bearer, None).await?.auth)
    }

    /// A legacy bearer may obtain a persisted witness only on a validated new intent.
    /// An explicit occupied key cannot be claimed during the upgrade.
    pub(crate) async fn witness_for_submission(
        &self,
        auth: &mut A2aSessionAuth,
        bearer: &str,
        explicit: Option<&str>,
    ) -> Result<(), WireError> {
        if auth.witness.is_some() {
            return Ok(());
        }
        let access = self
            .external_access(&auth.session_id, bearer, Some(auth))
            .await?;
        if let Some(operation) = explicit
            && self
                .read_external_row(&access, &mut ReadCache::default(), Some(operation), None)
                .await?
                .is_some()
        {
            return Err(missing());
        }
        let proof = self
            .external_speaker_credential_locked(&access.record, bearer, CredentialUse::Admit)
            .await
            .map_err(auth_error)?
            .ok_or_else(denied)?;
        if proof.identity != auth.identity {
            return Err(denied());
        }
        auth.witness = Some(*proof.witness());
        Ok(())
    }

    pub(super) async fn external_access(
        &self,
        id: &str,
        bearer: &str,
        pinned: Option<&A2aSessionAuth>,
    ) -> Result<Access, WireError> {
        self.external_access_cached(id, bearer, pinned, None).await
    }

    pub(super) async fn external_access_cached(
        &self,
        id: &str,
        bearer: &str,
        pinned: Option<&A2aSessionAuth>,
        cache: Option<&ReadCache>,
    ) -> Result<Access, WireError> {
        if !crate::config::valid_id(id) {
            return Err(denied());
        }
        let lifecycle = self.journal_open_gate(id).lock_owned().await;
        let (record, speaker) = self
            .lock_external_speaker_session(id)
            .await
            .map_err(auth_error)?;
        if record.archived
            || !self.record_allowed(&record)
            || super::super::deletion::tombstone::read(self, id)
                .await
                .is_some()
        {
            return Err(denied());
        }
        let project = record.project_id.as_deref().ok_or_else(denied)?;
        let proof = self
            .external_speaker_credential_locked(&record, bearer, CredentialUse::Observe)
            .await
            .map_err(auth_error)?;
        let (identity, witness) = if let Some(proof) = proof {
            (proof.identity.clone(), Some(*proof.witness()))
        } else {
            (
                self.authenticate_external_speaker_at(&record.owner, Some(project), id, bearer)
                    .await
                    .map_err(auth_error)?
                    .identity,
                None,
            )
        };
        if pinned.is_some_and(|before| {
            before.owner != record.owner
                || before.session_id != id
                || before.project != project
                || before.identity != identity
                || before.witness != witness
        }) {
            return Err(denied());
        }
        let heads = self.external_heads(&record).await?;
        let selected = self
            .selected_root(
                &record,
                &heads,
                cache.and_then(|cache| cache.selected.as_ref()),
            )
            .await?;
        let agent = selected.as_ref().map(|(_, info)| info.agent_id().clone());
        if pinned.is_some_and(|before| before.agent.is_some() && before.agent != agent) {
            return Err(denied());
        }
        let auth = A2aSessionAuth {
            session_id: id.to_owned(),
            owner: record.owner.clone(),
            project: project.to_owned(),
            agent,
            identity,
            witness,
        };
        Ok(Access {
            record,
            auth,
            selected,
            _speaker: speaker,
            _lifecycle: lifecycle,
        })
    }

    /// Only an initial alias lookup may enumerate admission metadata. An operation
    /// observation always uses get_message. Retry reads only on a moving revision.
    pub(super) async fn read_external_row(
        &self,
        access: &Access,
        cache: &mut ReadCache,
        operation: Option<&str>,
        alias: Option<&str>,
    ) -> Result<Option<(OperationReceipt, Heads)>, WireError> {
        for _ in 0..4 {
            let heads = self.external_heads(&access.record).await?;
            let selected = self
                .selected_root(&access.record, &heads, access.selected.as_ref())
                .await?;
            let Some((_, inbox)) = &selected else {
                return Ok(None);
            };
            if access
                .auth
                .agent
                .as_ref()
                .is_some_and(|id| id != inbox.agent_id())
            {
                return Err(denied());
            }
            let row = match operation.or(cache.operation.as_deref()) {
                Some(id) => {
                    #[cfg(test)]
                    super::read_probe::record(|r| r.keyed += 1);
                    inbox.read_operation(id).await
                }
                None => {
                    #[cfg(test)]
                    super::read_probe::record(|r| r.alias_list += 1);
                    inbox.read_dialogue(alias.ok_or_else(missing)?).await
                }
            };
            if self.external_heads(&access.record).await? != heads {
                continue;
            }
            cache.selected = selected;
            return Ok(row.map_err(backend)?.map(|row| (row, heads)));
        }
        Err(WireError::new(
            "storage_unavailable",
            "Inbox and selected checkpoint changed during observation",
        ))
    }
}
