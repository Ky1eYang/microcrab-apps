//! `DialogueReplyStore` adapter over `AppStorage`'s `InboxPort` (`dialogue_replies` table).

use super::map_store_error;
use crate::storage::app::AppStorage;
use microcrab_session::Error;
use microcrab_session::state::communication::AgentId;
use microcrab_session::state::communication::reply::{
    DialogueAdmissionKey, DialogueReplyMutation, DialogueReplyStore, DurableDialogueReply,
    ReplyWrite,
};
use microcrab_storage::ir::{ContentDomain, OwnerScope};
use tokio::sync::Mutex;

pub struct AppDialogueReplies {
    storage: AppStorage,
    owner: String,
    session_id: String,
    agent_id: AgentId,
    gate: Mutex<()>,
}

impl AppDialogueReplies {
    pub fn new(
        storage: AppStorage,
        owner: impl Into<String>,
        session_id: impl Into<String>,
        agent_id: AgentId,
    ) -> Self {
        Self {
            storage,
            owner: owner.into(),
            session_id: session_id.into(),
            agent_id,
            gate: Mutex::new(()),
        }
    }

    fn key_id(key: &DialogueAdmissionKey) -> String {
        key.id().to_string()
    }

    async fn load_durable(
        &self,
        reply_id: &str,
    ) -> Result<Option<(u64, DurableDialogueReply)>, Error> {
        let scope = OwnerScope::new(&self.owner).map_err(map_store_error)?;
        let Some(entry) = self
            .storage
            .backend()
            .get_dialogue_reply(&scope, &self.session_id, self.agent_id.as_str(), reply_id)
            .await
            .map_err(map_store_error)?
        else {
            return Ok(None);
        };
        let domain = ContentDomain::Session {
            owner: self.owner.clone(),
            session_id: self.session_id.clone(),
        };
        let bytes = self
            .storage
            .backend()
            .get_bytes(&domain, entry.body)
            .await
            .map_err(map_store_error)?
            .ok_or_else(|| Error::audit("dialogue reply body missing from contents"))?;
        let record = DurableDialogueReply::from_storage_bytes(&bytes)?;
        // Binding creates row revision 1 with an empty reply at logical revision 0.
        let state = if record.terminal().is_some() {
            "settled"
        } else {
            "open"
        };
        if entry.owner != self.owner
            || entry.session_id != self.session_id
            || entry.agent != self.agent_id.as_str()
            || entry.reply_id != reply_id
            || record.revision().checked_add(1) != Some(entry.rev)
            || entry.state != state
        {
            return Err(Error::audit(
                "dialogue reply metadata disagrees with the durable record",
            ));
        }
        Ok(Some((entry.rev, record)))
    }
}

#[async_trait::async_trait]
impl DialogueReplyStore for AppDialogueReplies {
    async fn load(
        &self,
        agent: &AgentId,
        key: &DialogueAdmissionKey,
    ) -> Result<Option<DurableDialogueReply>, Error> {
        if &self.agent_id != agent {
            return Err(Error::protocol("External dialogue reply owner mismatch"));
        }
        let rid = Self::key_id(key);
        let Some((_rev, record)) = self.load_durable(&rid).await? else {
            return Ok(None);
        };
        record.validate_exact(agent, key)?;
        Ok(Some(record))
    }

    async fn apply(&self, mutation: DialogueReplyMutation) -> Result<ReplyWrite, Error> {
        let binding = mutation.binding().clone();
        if binding.agent_id() != &self.agent_id {
            return Err(Error::protocol("External dialogue reply owner mismatch"));
        }
        let rid = binding.admission().id().to_string();
        let _guard = self.gate.lock().await;
        let current = self.load_durable(&rid).await?;
        let (expected_rev, previous) = match current.as_ref() {
            Some((rev, rec)) => (*rev, Some(rec)),
            None => (0, None),
        };
        let outcome = mutation.apply(previous)?;
        if let ReplyWrite::Applied(ref record) = outcome {
            let scope = OwnerScope::new(&self.owner).map_err(map_store_error)?;
            let body = record.storage_bytes()?;
            let next_state = if record.terminal().is_some() {
                "settled"
            } else {
                "open"
            };
            self.storage
                .backend()
                .transition_reply(
                    &scope,
                    &self.session_id,
                    self.agent_id.as_str(),
                    rid,
                    expected_rev,
                    next_state.into(),
                    &body,
                )
                .await
                .map_err(map_store_error)?;
        }
        Ok(outcome)
    }
}
