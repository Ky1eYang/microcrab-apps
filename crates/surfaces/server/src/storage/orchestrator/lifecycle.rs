//! Single-point FK-safe session retirement and root purge eligibility rules.

use crate::storage::domain::operations::OperationPhase;
use microcrab_storage::ir::{SessionStateKind, StoreError, StoreResult};

/// Only non-active operations unreferenced by `journal_commits` may be pruned on retire.
/// Referenced terminal witnesses stay intact until `PURGE_SESSION`.
pub(crate) fn is_operation_removable_on_retire(
    phase: OperationPhase,
    referenced_by_journal: bool,
) -> bool {
    !matches!(phase, OperationPhase::Running | OperationPhase::Uncertain) && !referenced_by_journal
}

/// Validate that a session may be retired by `expected_owner` at `expected_rev`.
pub(crate) fn validate_session_retire(
    expected_owner: &str,
    row_owner: &str,
    cur_rev: u64,
    expected_rev: u64,
    cur_state: SessionStateKind,
) -> StoreResult<()> {
    if row_owner != expected_owner
        || cur_rev != expected_rev
        || cur_state == SessionStateKind::Retired
    {
        return Err(StoreError::Conflict(
            "session revision or ownership conflict".into(),
        ));
    }
    Ok(())
}

/// Validate that a purge root is owned, self-rooted, and already retired.
pub(crate) fn validate_purge_root(
    root: &str,
    owner: &str,
    row_owner: &str,
    row_root: &str,
    row_state: SessionStateKind,
) -> StoreResult<()> {
    if root.is_empty()
        || row_owner != owner
        || row_root != root
        || row_state != SessionStateKind::Retired
    {
        return Err(StoreError::Conflict(
            "cleanup requires an owned retired root".into(),
        ));
    }
    Ok(())
}
