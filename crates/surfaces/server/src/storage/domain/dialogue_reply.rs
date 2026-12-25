//! Private reply storage. The embedding owner must authorize the exact scope,
//! stop activations before purge, and prevent reactivation of deleted scopes.
//! Read descriptors do not acquire writer leases or create storage.

use async_trait::async_trait;
use microcrab_storage::ir::{CommitOutcome, Digest32, OwnerScope, StoreResult};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialogueReplyEntry {
    pub owner: String,
    pub session_id: String,
    pub agent: String,
    pub reply_id: String,
    pub rev: u64,
    pub state: String,
    pub body: Digest32,
}

#[async_trait]
pub trait DialogueReplyPort: Send + Sync {
    #[allow(clippy::too_many_arguments)]
    async fn transition_reply(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: &str,
        reply_id: String,
        expected_rev: u64,
        next_state: String,
        body_bytes: &[u8],
    ) -> StoreResult<CommitOutcome<DialogueReplyEntry>>;
}
