//! Single-point Personal Library quota accounting and revision extraction rules.

use microcrab_storage::ir::{StoreError, StoreResult};

/// A digest without new bytes must refer to this owner's immutable Library body.
/// Verify the charge before publishing any quota, object, mount, or receipt changes.
pub(crate) fn verify_library_content_length(actual: Option<u64>, expected: u64) -> StoreResult<()> {
    let actual = actual.ok_or_else(|| StoreError::NotFound("library content missing".into()))?;
    if actual != expected {
        return Err(StoreError::InvalidInput(
            "library content length mismatch".into(),
        ));
    }
    Ok(())
}

/// Validate owner entry count and byte quota for creating a new Library object.
pub(crate) fn check_library_create_quota(
    current_entries: u64,
    max_user_entries: u64,
    used_bytes: u64,
    new_bytes: u64,
    max_user_bytes: u64,
) -> StoreResult<u64> {
    if current_entries >= max_user_entries {
        return Err(StoreError::ExhaustedBudget(
            "library entry limit reached".into(),
        ));
    }
    let projected = used_bytes
        .checked_add(new_bytes)
        .ok_or_else(|| StoreError::ExhaustedBudget("library quota overflow".into()))?;
    if projected > max_user_bytes {
        return Err(StoreError::ExhaustedBudget("library quota exceeded".into()));
    }
    Ok(projected)
}

/// Compute and enforce projected owner byte usage when replacing an existing Library object.
pub(crate) fn project_library_cas_quota(
    used_bytes: u64,
    old_bytes: u64,
    new_bytes: u64,
    quota_limit_bytes: u64,
) -> StoreResult<u64> {
    let projected = used_bytes
        .saturating_sub(old_bytes)
        .checked_add(new_bytes)
        .ok_or_else(|| StoreError::ExhaustedBudget("library quota overflow".into()))?;
    if projected > quota_limit_bytes {
        return Err(StoreError::ExhaustedBudget("library quota exceeded".into()));
    }
    Ok(projected)
}

/// Compute remaining owner Library bytes after deleting an object.
pub(crate) fn project_library_delete_bytes(used_bytes: u64, removed_bytes: u64) -> u64 {
    used_bytes.saturating_sub(removed_bytes)
}

/// Extract the leading monotonic revision integer from a Library revision token (`"<n>_..."`).
pub(crate) fn library_revision_number(revision: &str) -> u64 {
    revision
        .split('_')
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(1)
}
