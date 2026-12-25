//! Atomic, independently revisioned recovery sidecars on one session.
use async_trait::async_trait;
use microcrab_storage::ir::*;
pub use microcrab_storage::ir::{
    RecoveryChanges as Changes, RecoveryRead, RecoveryWrite, prepare_recovery_write as prepare,
};

/// A consistent, bounded read of all mutable inputs of a detached projection.
/// The journal revision also fences redo changes and returning to an older node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionRevision {
    pub owner: String,
    pub selected: Digest32,
    pub journal: u64,
    pub inbox: u64,
    pub ledger: u64,
    pub versions: u64,
}

#[async_trait]
pub trait RecoveryPort: Send + Sync {
    async fn projection_revision(
        &self,
        owner: &OwnerScope,
        sid: &str,
    ) -> StoreResult<Option<ProjectionRevision>>;
}
