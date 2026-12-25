//! Single-point domain orchestration over `AppStorage`.
//!
//! Centralizes typed payload envelopes, canonical owner-mutation bindings & receipts,
//! Library quota accounting, Dashboard watermark/dedup rules, FK-safe lifecycle checks,
//! and Server domain store views (`AppDirectory`, `AppConfiguration`, `AppExecutionPins`,
//! `AppPersonalLibrary`, `AppTeamworkStore`, `AppDashboardStore`, `AppRelayKeyStore`,
//! `AppDialogueReplies`).

pub mod configuration;
pub mod dashboard;
pub mod directory;
pub mod envelopes;
pub mod execution;
pub mod library;
pub mod lifecycle;
pub mod quota;
pub mod receipts;
pub mod relay_keys;
pub mod replies;
pub mod teamwork;

pub(crate) use microcrab_storage::ir::map_store_error;

pub(crate) fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}
