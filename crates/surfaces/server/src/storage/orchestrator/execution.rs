//! Apps-owned immutable `ExecutionPins` backed by the `execution_pins` table in `AppStorage`.

use super::map_store_error;
use crate::storage::app::AppStorage;
use microcrab_session::Error;
use crate::storage::domain::execution::{
    ConversationBinding, ConversationGrant, ConversationSessionBinding, ProjectBinding,
    ProjectGrant, SessionBinding, SessionComponent,
};
use crate::storage::domain::ir::{ExecutionPinEntry, ExecutionPinKind};
use microcrab_storage::ir::{Digest32, OwnerScope, StoreError};
use serde::{Serialize, de::DeserializeOwned};

/// Owner key reserved for server-global execution pins (`backend_id`).
const SYSTEM_OWNER: &str = "__system__";

#[derive(Clone)]
pub struct AppExecutionPins {
    storage: AppStorage,
}

impl AppExecutionPins {
    pub fn new(storage: AppStorage) -> Self {
        Self { storage }
    }

    async fn read<T: DeserializeOwned>(
        &self,
        owner: &str,
        kind: ExecutionPinKind,
        binding: &str,
    ) -> Result<Option<T>, Error> {
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        let Some(entry) = self
            .storage
            .backend()
            .get_pin(&scope, kind, binding)
            .await
            .map_err(map_store_error)?
        else {
            return Ok(None);
        };
        let val = serde_json::from_slice(&entry.pin_bytes)?;
        Ok(Some(val))
    }

    async fn read_any_owner<T: DeserializeOwned>(
        &self,
        kind: ExecutionPinKind,
        binding: &str,
    ) -> Result<Option<T>, Error> {
        // Execution pin bindings (project/session/conversation IDs) are globally unique.
        // Try system scope first; fall back to scanning nothing when callers pass owner.
        self.read(SYSTEM_OWNER, kind, binding).await
    }

    async fn pin<T: Serialize + DeserializeOwned + PartialEq>(
        &self,
        owner: &str,
        kind: ExecutionPinKind,
        binding: &str,
        value: T,
    ) -> Result<T, Error> {
        let bytes = serde_json::to_vec(&value)?;
        if bytes.len() > 128 * 1024 {
            return Err(Error::config("execution identity exceeds budget"));
        }
        let entry = ExecutionPinEntry {
            owner: owner.to_owned(),
            kind,
            binding: binding.to_owned(),
            scope: String::new(),
            digest: Digest32::of_bytes(&bytes),
            pin_bytes: bytes,
        };
        match self.storage.backend().put_pin(entry).await {
            Ok(outcome) => Ok(serde_json::from_slice(&outcome.value.pin_bytes)?),
            Err(StoreError::Conflict(msg)) => Err(Error::Protocol(msg.into())),
            Err(other) => Err(map_store_error(other)),
        }
    }

    pub async fn backend_id(&self) -> Result<String, Error> {
        if let Some(id) = self
            .read::<String>(SYSTEM_OWNER, ExecutionPinKind::Backend, "identity")
            .await?
        {
            return Ok(id);
        }
        let generated = uuid::Uuid::new_v4().to_string();
        match self
            .pin(
                SYSTEM_OWNER,
                ExecutionPinKind::Backend,
                "identity",
                generated,
            )
            .await
        {
            Ok(id) => Ok(id),
            Err(err) => self
                .read(SYSTEM_OWNER, ExecutionPinKind::Backend, "identity")
                .await?
                .ok_or(err),
        }
    }

    pub async fn conversation_grant(&self, id: &str) -> Result<Option<ConversationGrant>, Error> {
        self.read_any_owner(ExecutionPinKind::ConversationGrant, id)
            .await
    }

    pub async fn conversation_grants(&self) -> Result<Vec<ConversationGrant>, Error> {
        let scope = OwnerScope::new(SYSTEM_OWNER).map_err(map_store_error)?;
        let rows = self
            .storage
            .backend()
            .list_pins_by_kind(&scope, ExecutionPinKind::ConversationGrant)
            .await
            .map_err(map_store_error)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(serde_json::from_slice::<ConversationGrant>(&row.value_bytes)?);
        }
        Ok(out)
    }

    pub async fn pin_conversation_grant(
        &self,
        value: ConversationGrant,
    ) -> Result<ConversationGrant, Error> {
        self.pin(
            SYSTEM_OWNER,
            ExecutionPinKind::ConversationGrant,
            &value.conversation_id.clone(),
            value,
        )
        .await
    }

    pub async fn conversation(&self, id: &str) -> Result<Option<ConversationBinding>, Error> {
        self.read_any_owner(ExecutionPinKind::Conversation, id)
            .await
    }

    pub async fn pin_conversation(
        &self,
        value: ConversationBinding,
    ) -> Result<ConversationBinding, Error> {
        if self
            .conversation_grant(&value.conversation_id)
            .await?
            .is_none_or(|grant| {
                grant.owner != value.owner
                    || grant.browser_id != value.host_id
                    || grant.workspace_id != value.workspace_id
            })
        {
            return Err(Error::Protocol("conversation grant mismatch".into()));
        }
        self.pin(
            SYSTEM_OWNER,
            ExecutionPinKind::Conversation,
            &value.conversation_id.clone(),
            value,
        )
        .await
    }

    pub async fn pin_conversation_workspace(
        &self,
        key: &str,
        value: &ConversationBinding,
    ) -> Result<String, Error> {
        self.pin(
            SYSTEM_OWNER,
            ExecutionPinKind::ConversationWorkspace,
            key,
            value.conversation_id.clone(),
        )
        .await
    }

    pub async fn conversation_session(
        &self,
        id: &str,
    ) -> Result<Option<ConversationSessionBinding>, Error> {
        self.read_any_owner(ExecutionPinKind::ConversationSession, id)
            .await
    }

    pub async fn pin_conversation_session(
        &self,
        value: ConversationSessionBinding,
    ) -> Result<ConversationSessionBinding, Error> {
        if value.session_id != value.conversation.conversation_id
            || self.conversation(&value.session_id).await?.as_ref() != Some(&value.conversation)
        {
            return Err(Error::Protocol("conversation binding mismatch".into()));
        }
        self.pin(
            SYSTEM_OWNER,
            ExecutionPinKind::ConversationSession,
            &value.session_id.clone(),
            value,
        )
        .await
    }

    pub async fn grant(&self, project: &str) -> Result<Option<ProjectGrant>, Error> {
        self.read_any_owner(ExecutionPinKind::Grant, project).await
    }

    pub async fn pin_grant(&self, value: ProjectGrant) -> Result<ProjectGrant, Error> {
        self.pin(
            SYSTEM_OWNER,
            ExecutionPinKind::Grant,
            &value.project_id.clone(),
            value,
        )
        .await
    }

    pub async fn component(&self, session: &str) -> Result<Option<SessionComponent>, Error> {
        self.read_any_owner(ExecutionPinKind::Component, session)
            .await
    }

    pub async fn pin_component(&self, value: SessionComponent) -> Result<SessionComponent, Error> {
        self.pin(
            SYSTEM_OWNER,
            ExecutionPinKind::Component,
            &value.session_id.clone(),
            value,
        )
        .await
    }

    pub async fn project(&self, project: &str) -> Result<Option<ProjectBinding>, Error> {
        self.read_any_owner(ExecutionPinKind::Project, project)
            .await
    }

    pub async fn pin_project(&self, value: ProjectBinding) -> Result<ProjectBinding, Error> {
        self.pin(
            SYSTEM_OWNER,
            ExecutionPinKind::Project,
            &value.project_id.clone(),
            value,
        )
        .await
    }

    pub async fn session(&self, session: &str) -> Result<Option<SessionBinding>, Error> {
        self.read_any_owner(ExecutionPinKind::Session, session)
            .await
    }

    pub async fn pin_session(&self, value: SessionBinding) -> Result<SessionBinding, Error> {
        if self.project(&value.project.project_id).await?.as_ref() != Some(&value.project) {
            return Err(Error::Protocol("project binding mismatch".into()));
        }
        self.pin(
            SYSTEM_OWNER,
            ExecutionPinKind::Session,
            &value.session_id.clone(),
            value,
        )
        .await
    }
}
