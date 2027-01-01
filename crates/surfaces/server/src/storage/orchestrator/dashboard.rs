//! Single-point Dashboard validation, watermark rules, and `AppDashboardStore` orchestration.

use super::map_store_error;
use crate::storage::app::AppStorage;
use crate::storage::domain::server_rows::DashboardEventRow;
use microcrab_session::Error;
use microcrab_storage::ir::{Digest32, OwnerScope, StoreError, StoreResult, StreamKey};
use std::collections::{BTreeMap, BTreeSet};

/// Reject aggregate usage ledgers from Dashboard projection to avoid double counting.
pub(crate) fn is_aggregate_usage_ledger(ledger: &str) -> bool {
    matches!(
        ledger,
        "all" | "aggregate" | "__aggregate__" | "aggregate_usage" | "aggregate_usage.jsonl"
    ) || ledger.starts_with("aggregate:")
        || ledger.starts_with("aggregate_")
}

/// Minimal persisted `stream_events` projection record used to verify contiguous intervals.
#[derive(Clone, Debug)]
pub(crate) struct UsageWindowEvent {
    pub seq: u64,
    pub origin: String,
    pub metrics_bytes: Option<Vec<u8>>,
}

/// Validate that a `dashboard_through` watermark transition matches CAS expectations and bounds.
pub(crate) fn check_dashboard_watermark(
    stored: Option<u64>,
    expected: Option<u64>,
    next_seq: u64,
    head_seq: u64,
) -> StoreResult<()> {
    if stored != expected {
        return Err(StoreError::Conflict(
            "stale dashboard_through watermark".into(),
        ));
    }
    if next_seq > head_seq || expected.is_some_and(|e| next_seq < e) {
        return Err(StoreError::InvalidInput(
            "dashboard_through watermark out of bounds".into(),
        ));
    }
    Ok(())
}

/// Whether a Dashboard event falls outside the retention cutoff window.
pub(crate) fn is_dashboard_event_expired(
    occurred_ms: u64,
    expires_ms: u64,
    cutoff_ms: u64,
) -> bool {
    occurred_ms < cutoff_ms || expires_ms < cutoff_ms
}

/// Single-point insert/replay/conflict/expiry decision for one Dashboard event row.
/// Returns `Ok(true)` if the caller should insert the row, `Ok(false)` to skip idempotently.
pub(crate) fn decide_dashboard_row_insert(
    existing_input_hash: Option<&[u8]>,
    row: &DashboardEventRow,
    replay_only: bool,
    cutoff_ms: u64,
) -> StoreResult<bool> {
    if let Some(existing) = existing_input_hash {
        if existing != row.input_hash.as_bytes() {
            return Err(StoreError::Conflict(
                "dashboard event origin already exists with different input_hash".into(),
            ));
        }
        return Ok(false);
    }
    if replay_only || is_dashboard_event_expired(row.occurred_ms, row.expires_ms, cutoff_ms) {
        return Ok(false);
    }
    Ok(true)
}

/// Validated, deduplicated projection plan shared by Kernel, SQLite, and PostgreSQL.
pub(crate) struct DashboardProjectionPlan {
    pub dash_owner: String,
    pub hashed_owner: String,
    pub replay_only: bool,
    pub cleanup_both: bool,
    pub rows: Vec<DashboardEventRow>,
}

/// Validate a usage-to-dashboard batch and derive target owner and cleanup mode once.
pub(crate) fn plan_dashboard_projection(
    key: &StreamKey,
    expected_through: Option<u64>,
    next_through: u64,
    window_events: &[UsageWindowEvent],
    rows: Vec<DashboardEventRow>,
) -> StoreResult<DashboardProjectionPlan> {
    let start_seq = expected_through.unwrap_or(0);
    let deduped = validate_and_dedup_dashboard_batch(
        key,
        expected_through,
        next_through,
        window_events,
        rows,
    )?;
    let hashed_owner = microcrab_host_protocol::sha256(key.owner.as_bytes());
    let replay_only = next_through == start_seq;
    let cleanup_both = deduped.is_empty();
    let dash_owner = deduped
        .first()
        .map_or_else(|| hashed_owner.clone(), |r| r.owner.clone());
    Ok(DashboardProjectionPlan {
        dash_owner,
        hashed_owner,
        replay_only,
        cleanup_both,
        rows: deduped,
    })
}

/// Validate owner match and deduplicate same-batch `(source, origin)` keys for
/// direct Dashboard writes (Relay ingress), rejecting conflicting duplicate payloads.
pub(crate) fn validate_and_dedup_dashboard_rows(
    owner: &str,
    rows: Vec<DashboardEventRow>,
) -> StoreResult<Vec<DashboardEventRow>> {
    let mut seen: BTreeMap<(String, String), Digest32> = BTreeMap::new();
    let mut deduped = Vec::with_capacity(rows.len());
    for row in rows {
        if row.owner != owner {
            return Err(StoreError::InvalidInput(
                "dashboard event row owner does not match scope owner".into(),
            ));
        }
        let dk = (row.source.clone(), row.origin.clone());
        if let Some(prev_hash) = seen.get(&dk) {
            if *prev_hash != row.input_hash {
                return Err(StoreError::Conflict(
                    "conflicting duplicate dashboard row in batch".into(),
                ));
            }
            continue;
        }
        seen.insert(dk, row.input_hash);
        deduped.push(row);
    }
    Ok(deduped)
}

/// Validate row ownership, deduplicate same-batch `(source, origin)` keys (rejecting
/// conflicting payloads), and prove contiguous coverage against persisted `stream_events`.
pub(crate) fn validate_and_dedup_dashboard_batch(
    key: &StreamKey,
    expected_through: Option<u64>,
    next_through: u64,
    window_events: &[UsageWindowEvent],
    rows: Vec<DashboardEventRow>,
) -> StoreResult<Vec<DashboardEventRow>> {
    let start_seq = expected_through.unwrap_or(0);
    let hashed_owner = microcrab_host_protocol::sha256(key.owner.as_bytes());
    let mut target_owner: Option<String> = None;
    let mut seen: BTreeMap<(String, String), Digest32> = BTreeMap::new();
    let mut deduped = Vec::with_capacity(rows.len());
    for row in rows {
        if row.owner != key.owner && row.owner != hashed_owner {
            return Err(StoreError::InvalidInput(
                "dashboard event row owner does not match usage stream owner".into(),
            ));
        }
        if let Some(prev_owner) = &target_owner {
            if prev_owner != &row.owner {
                return Err(StoreError::InvalidInput(
                    "dashboard projection batch mixes raw and hashed owners".into(),
                ));
            }
        } else {
            target_owner = Some(row.owner.clone());
        }
        let dk = (row.source.clone(), row.origin.clone());
        if let Some(prev_hash) = seen.get(&dk) {
            if *prev_hash != row.input_hash {
                return Err(StoreError::Conflict(
                    "conflicting duplicate dashboard row in batch".into(),
                ));
            }
            continue;
        }
        seen.insert(dk, row.input_hash);
        deduped.push(row);
    }

    let eligible: BTreeMap<&str, &[u8]> = window_events
        .iter()
        .filter_map(|e| e.metrics_bytes.as_deref().map(|m| (e.origin.as_str(), m)))
        .collect();

    if next_through > start_seq {
        let mut expected_seq = start_seq.saturating_add(1);
        for ev in window_events {
            if ev.seq != expected_seq {
                return Err(StoreError::InvalidInput(
                    "usage stream interval contains a sequence gap".into(),
                ));
            }
            expected_seq = expected_seq.saturating_add(1);
        }
        if expected_seq != next_through.saturating_add(1) {
            return Err(StoreError::InvalidInput(
                "usage stream interval does not reach next_through contiguously".into(),
            ));
        }
    }

    let mut covered_origins: BTreeSet<&str> = BTreeSet::new();
    for row in &deduped {
        let Some(persisted_metrics) = eligible.get(row.origin.as_str()) else {
            return Err(StoreError::InvalidInput(
                "dashboard row origin absent or lacks metrics in usage stream interval".into(),
            ));
        };
        if row.metrics_bytes.as_slice() != *persisted_metrics {
            let dims_match = (|| {
                let persisted_dims: crate::manager::dashboard::DimensionMetrics =
                    serde_json::from_slice(persisted_metrics).ok()?;
                let projected_event: crate::manager::dashboard::Event =
                    serde_json::from_slice(&row.metrics_bytes).ok()?;
                let projected_dims =
                    crate::manager::dashboard::DimensionMetrics::from(&projected_event);
                let a = serde_json::to_value(&persisted_dims).ok()?;
                let b = serde_json::to_value(&projected_dims).ok()?;
                Some(a == b)
            })()
            .unwrap_or(false);
            if !dims_match {
                return Err(StoreError::Conflict(
                    "dashboard row metrics do not match persisted usage stream event".into(),
                ));
            }
        }
        if !covered_origins.insert(row.origin.as_str()) {
            return Err(StoreError::Conflict(
                "dashboard batch reuses the same usage origin under multiple sources".into(),
            ));
        }
    }

    if next_through > start_seq {
        for origin in eligible.keys() {
            if !covered_origins.contains(origin) {
                return Err(StoreError::InvalidInput(
                    "dashboard projection batch skips eligible usage event in interval".into(),
                ));
            }
        }
    }

    Ok(deduped)
}

#[derive(Clone)]
pub struct AppDashboardStore {
    storage: AppStorage,
}

impl AppDashboardStore {
    pub fn new(storage: AppStorage) -> Self {
        Self { storage }
    }

    pub(crate) fn storage(&self) -> &AppStorage {
        &self.storage
    }

    pub async fn activation_since_ms(&self, default_ms: u64) -> Result<u64, Error> {
        self.storage
            .backend()
            .get_or_init_dashboard_since(default_ms)
            .await
            .map_err(map_store_error)
    }

    pub async fn record_batch(
        &self,
        owner: &str,
        rows: Vec<DashboardEventRow>,
        cutoff_ms: u64,
        capacity: usize,
    ) -> Result<u64, Error> {
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        self.storage
            .backend()
            .record_dashboard_events(&scope, rows, cutoff_ms, capacity)
            .await
            .map_err(map_store_error)
    }

    pub async fn read(
        &self,
        owner: &str,
        cutoff_ms: u64,
        limit: usize,
    ) -> Result<Vec<DashboardEventRow>, Error> {
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        self.storage
            .backend()
            .read_dashboard_events(&scope, cutoff_ms, limit)
            .await
            .map_err(map_store_error)
    }

    pub async fn read_all(
        &self,
        cutoff_ms: u64,
        limit: usize,
    ) -> Result<Vec<crate::storage::domain::server_rows::AggregateDashboardEventRow>, Error> {
        self.storage
            .backend()
            .read_all_dashboard_events(cutoff_ms, limit)
            .await
            .map_err(map_store_error)
    }

    pub async fn count_sessions_aggregate(
        &self,
    ) -> Result<crate::storage::domain::server_rows::SessionAggregateCounts, Error> {
        self.storage
            .backend()
            .count_sessions_aggregate()
            .await
            .map_err(map_store_error)
    }

    pub async fn prune(&self, cutoff_ms: u64) -> Result<u64, Error> {
        self.storage
            .backend()
            .prune_dashboard_events(cutoff_ms)
            .await
            .map_err(map_store_error)
    }

    pub async fn project_usage_batch(
        &self,
        key: &StreamKey,
        expected_through: Option<u64>,
        next_through: u64,
        rows: Vec<DashboardEventRow>,
        cutoff_ms: u64,
        capacity: usize,
    ) -> Result<u64, Error> {
        self.storage
            .backend()
            .project_usage_to_dashboard(
                key,
                expected_through,
                next_through,
                rows,
                cutoff_ms,
                capacity,
            )
            .await
            .map_err(map_store_error)
    }

    pub fn build_row(
        owner: &str,
        source: &str,
        origin: &str,
        occurred_ms: u64,
        session_ref: Option<String>,
        source_id: String,
        metrics_bytes: Vec<u8>,
        retention_ms: u64,
    ) -> DashboardEventRow {
        let input_hash = Digest32::of_bytes(&metrics_bytes);
        DashboardEventRow {
            owner: owner.to_owned(),
            source: source.to_owned(),
            origin: origin.to_owned(),
            input_hash,
            occurred_ms,
            session_ref,
            source_id,
            metrics_bytes,
            expires_ms: occurred_ms.saturating_add(retention_ms),
        }
    }
}
