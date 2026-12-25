//! Shared 30-table SQL query templates and lifecycle statements across SQLite and PostgreSQL.
//!
//! Only dialect-neutral SQL templates live here. SQLite's bounded single-writer queue and
//! PostgreSQL's `FOR UPDATE` / `FOR SHARE` lock clauses, conflict-winner convergence, and
//! uncertain-commit classification stay explicitly inside `sqlite/` and `postgres/`.

/// Complete suffix containing only metrics-free events needs no projection.
/// A gap or an invalid watermark still passes through the validating projector.
/// Callers exclude aggregate ledgers with `orchestrator::dashboard::is_aggregate_usage_ledger`.
pub(crate) const ROOT_PENDING_USAGE: &str = "
    SELECT h.sid, h.ledger FROM sessions s
    JOIN streams h ON h.owner = s.owner AND h.sid = s.sid
    WHERE s.owner = $1 AND s.root = $2 AND h.kind = 'usage'
      AND h.seq <> COALESCE(h.dashboard_through, 0)
      AND h.seq - COALESCE(h.dashboard_through, 0) <> (
        SELECT COUNT(*) FROM stream_events e
        WHERE e.owner = h.owner AND e.sid = h.sid AND e.kind = h.kind AND e.ledger = h.ledger
          AND e.seq > COALESCE(h.dashboard_through, 0) AND e.seq <= h.seq AND e.metrics IS NULL
      )
    ORDER BY h.sid, h.ledger";

/// Bind `owner` then `session_id`. Both SQLite and PostgreSQL accept `$1`/`$2`.
/// Tombstones retain identity, input binding, and final status only.
pub(crate) const PURGE_SESSION: &[&str] = &[
    "UPDATE sessions SET state='retired',settings=NULL,creator=NULL,pending=NULL,title='',agent=NULL,project=NULL WHERE owner=$1 AND sid=$2",
    "UPDATE operations SET result=NULL,settled_commit=NULL WHERE owner=$1 AND sid=$2",
    "DELETE FROM interaction_receipts WHERE owner=$1 AND sid=$2",
    "DELETE FROM client_calls WHERE owner=$1 AND sid=$2",
    "DELETE FROM client_catalogs WHERE owner=$1 AND sid=$2",
    "DELETE FROM display_links WHERE owner=$1 AND sid=$2",
    "DELETE FROM display_blocks WHERE owner=$1 AND sid=$2",
    "DELETE FROM stream_events WHERE owner=$1 AND sid=$2",
    "DELETE FROM streams WHERE owner=$1 AND sid=$2",
    "DELETE FROM dialogue_replies WHERE owner=$1 AND sid=$2",
    "DELETE FROM inbox_messages WHERE owner=$1 AND sid=$2",
    "DELETE FROM inbox_heads WHERE owner=$1 AND sid=$2",
    "DELETE FROM file_versions WHERE owner=$1 AND sid=$2",
    "DELETE FROM mutation_barriers WHERE owner=$1 AND sid=$2",
    "DELETE FROM mutation_state WHERE owner=$1 AND sid=$2",
    "DELETE FROM evidence_refs WHERE owner=$1 AND sid=$2",
    "DELETE FROM journal_heads WHERE owner=$1 AND sid=$2",
    "DELETE FROM journal_commits WHERE owner=$1 AND sid=$2",
    "UPDATE history_nodes SET parent_node=NULL WHERE owner=$1 AND sid=$2",
    "DELETE FROM history_nodes WHERE owner=$1 AND sid=$2",
    "DELETE FROM library_mounts WHERE owner=$1 AND target_kind='session' AND target_id=$2",
    "DELETE FROM execution_pins WHERE owner=$1 AND scope=$2 AND scope<>''",
    "DELETE FROM contents WHERE owner=$1 AND scope=$2 AND scope<>''",
];

// ---- Lifecycle ----
pub(crate) const SELECT_RUNTIME_SCOPE: &str =
    "SELECT root, parent, project, state FROM sessions WHERE owner = $1 AND sid = $2";
pub(crate) const RETIRE_DELETE_UNREFERENCED_OPS: &str =
    "DELETE FROM operations WHERE owner = $1 AND sid = $2 AND phase NOT IN ('running', 'uncertain') \
     AND NOT EXISTS (SELECT 1 FROM journal_commits jc WHERE jc.owner = operations.owner AND jc.sid = operations.sid AND jc.op = operations.op)";
pub(crate) const RETIRE_MARK_SESSION: &str =
    "UPDATE sessions SET state = 'retired', rev = rev + 1, updated = $1 WHERE owner = $2 AND sid = $3";

// ---- Journal ----
pub(crate) const SELECT_EVIDENCE_SLOT: &str =
    "SELECT digest, length FROM evidence_refs WHERE owner = $1 AND sid = $2 AND source_kind = $3 AND source_id = $4 AND slot = $5";
pub(crate) const SELECT_JOURNAL_WITNESS: &str =
    "SELECT op, step, input, before_rev, after_rev, prior, target, action, travel FROM journal_commits WHERE owner = $1 AND sid = $2 AND commit_id = $3";

// ---- Personal Library ----
pub(crate) const LIBRARY_CONTENT_LENGTH: &str =
    "SELECT length FROM contents WHERE owner = $1 AND scope = '' AND digest = $2";
pub(crate) const LIBRARY_COUNT_BY_OWNER: &str =
    "SELECT COUNT(*) FROM library_objects WHERE owner = $1";
pub(crate) const OWNER_UPDATE_LIBRARY_BYTES: &str =
    "UPDATE owners SET library_bytes = $1, rev = rev + 1 WHERE owner = $2";
pub(crate) const LIBRARY_INSERT_OBJECT: &str =
    "INSERT INTO library_objects(owner, object_id, revision, scope, digest, title, media_type, logical_bytes, metadata, created, updated) \
     VALUES ($1, $2, $3, '', $4, $5, $6, $7, $8, $9, $10)";
pub(crate) const LIBRARY_UPDATE_OBJECT_CAS: &str =
    "UPDATE library_objects SET revision = $1, digest = $2, title = $3, media_type = $4, logical_bytes = $5, metadata = $6, updated = $7 \
     WHERE owner = $8 AND object_id = $9 AND revision = $10";

// ---- Dashboard ----
pub(crate) const DASHBOARD_INSERT_EVENT: &str =
    "INSERT INTO dashboard_events(owner, source, origin, input, occurred, session_ref, source_id, metrics, expires) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)";
pub(crate) const DASHBOARD_PRUNE_SINGLE_OWNER: &str =
    "DELETE FROM dashboard_events WHERE owner = $1 AND (occurred < $2 OR expires < $2)";
pub(crate) const DASHBOARD_PRUNE_BOTH_OWNERS: &str =
    "DELETE FROM dashboard_events WHERE (owner = $1 OR owner = $2) AND (occurred < $3 OR expires < $3)";
// The first evicted key is included. An empty boundary yields NULL and removes nothing.
pub(crate) const DASHBOARD_TRIM_SINGLE_OWNER: &str = "
    DELETE FROM dashboard_events WHERE owner = $1 AND (occurred, source, origin) <= (
        SELECT occurred, source, origin FROM dashboard_events WHERE owner = $1
        ORDER BY occurred DESC, source DESC, origin DESC LIMIT 1 OFFSET $2
    )";
// Empty projections expire and cap raw and hashed rows together. Break ties by
// ascending owner, matching the kernel's ordered row keys even at capacity zero.
pub(crate) const DASHBOARD_TRIM_BOTH_OWNERS: &str = "
    WITH boundary AS (
        SELECT occurred, source, origin, owner FROM dashboard_events WHERE owner IN ($1, $2)
        ORDER BY occurred DESC, source DESC, origin DESC, owner ASC LIMIT 1 OFFSET $3
    )
    DELETE FROM dashboard_events WHERE owner IN ($1, $2) AND (
        (occurred, source, origin) < (SELECT occurred, source, origin FROM boundary)
        OR ((occurred, source, origin) = (SELECT occurred, source, origin FROM boundary)
            AND owner >= (SELECT owner FROM boundary))
    )";
pub(crate) const UPDATE_DASHBOARD_WATERMARK: &str =
    "UPDATE streams SET dashboard_through = $1 WHERE owner = $2 AND sid = $3 AND kind = 'usage' AND ledger = $4";
pub(crate) const LIST_LAGGING_USAGE_STREAMS: &str =
    "SELECT owner, sid, ledger FROM streams \
     WHERE kind = 'usage' AND seq > 0 AND (dashboard_through IS NULL OR dashboard_through < seq) \
     AND ledger NOT IN ('all', 'aggregate', '__aggregate__', 'aggregate_usage', 'aggregate_usage.jsonl') \
     AND ledger NOT LIKE 'aggregate:%' AND ledger NOT LIKE 'aggregate\\_%' ESCAPE '\\' \
     ORDER BY owner, sid, ledger LIMIT $1";
