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
pub(crate) const RETIRE_DELETE_UNREFERENCED_OPS: &str = "DELETE FROM operations WHERE owner = $1 AND sid = $2 AND phase NOT IN ('running', 'uncertain') \
     AND NOT EXISTS (SELECT 1 FROM journal_commits jc WHERE jc.owner = operations.owner AND jc.sid = operations.sid AND jc.op = operations.op)";
pub(crate) const RETIRE_MARK_SESSION: &str = "UPDATE sessions SET state = 'retired', rev = rev + 1, updated = $1 WHERE owner = $2 AND sid = $3";

// ---- Journal ----
pub(crate) const SELECT_EVIDENCE_SLOT: &str = "SELECT digest, length FROM evidence_refs WHERE owner = $1 AND sid = $2 AND source_kind = $3 AND source_id = $4 AND slot = $5";
pub(crate) const SELECT_JOURNAL_WITNESS: &str = "SELECT op, step, input, before_rev, after_rev, prior, target, action, travel FROM journal_commits WHERE owner = $1 AND sid = $2 AND commit_id = $3";
pub(crate) const SELECT_JOURNAL_HEAD: &str =
    "SELECT rev, selected, redo, witness FROM journal_heads WHERE owner = $1 AND sid = $2";
pub(crate) const SELECT_HISTORY_NODE: &str = "SELECT parent_node, epoch, request_head, kind, payload, header, replay_nodes, replay_bytes FROM history_nodes WHERE owner = $1 AND sid = $2 AND node = $3";
pub(crate) const HISTORY_NODE_EXISTS: &str =
    "SELECT 1 FROM history_nodes WHERE owner = $1 AND sid = $2 AND node = $3";
pub(crate) const INSERT_HISTORY_NODE: &str = "INSERT INTO history_nodes(owner, sid, node, parent_node, epoch, request_head, kind, payload, header, replay_nodes, replay_bytes) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)";
pub(crate) const INSERT_JOURNAL_COMMIT: &str = "INSERT INTO journal_commits(owner, sid, commit_id, op, step, input, before_rev, after_rev, prior, target, action, travel) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)";
pub(crate) const UPDATE_JOURNAL_HEAD: &str =
    "UPDATE journal_heads SET rev=$1, selected=$2, redo=$3, witness=$4 WHERE owner=$5 AND sid=$6";
pub(crate) const INSERT_JOURNAL_HEAD: &str = "INSERT INTO journal_heads(owner, sid, rev, selected, redo, witness) VALUES ($1,$2,$3,$4,$5,$6)";
pub(crate) const SELECT_LATEST_TRAVEL_INTENT: &str = "SELECT travel FROM journal_commits WHERE owner = $1 AND sid = $2 AND travel IS NOT NULL ORDER BY after_rev DESC LIMIT 1";

// ---- Recovery ----
pub(crate) const SELECT_MUTATION_STATE: &str = "SELECT rev, ledger, version_rev, generation, salt, authority FROM mutation_state WHERE owner = $1 AND sid = $2";
pub(crate) const SELECT_PROJECTION_REVISION: &str = "SELECT j.selected, j.rev, COALESCE(i.rev,0), COALESCE(m.rev,0), COALESCE(m.version_rev,0) \
     FROM journal_heads j JOIN sessions s USING(owner,sid) \
     LEFT JOIN inbox_heads i USING(owner,sid) LEFT JOIN mutation_state m USING(owner,sid) \
     WHERE j.owner=$1 AND j.sid=$2 AND j.selected IS NOT NULL AND s.state IN ('creating','ready')";
pub(crate) const SELECT_FILE_VERSIONS: &str =
    "SELECT alias, entry FROM file_versions WHERE owner = $1 AND sid = $2";
pub(crate) const SELECT_MUTATION_BARRIERS: &str =
    "SELECT seq, barrier FROM mutation_barriers WHERE owner = $1 AND sid = $2 ORDER BY seq";
pub(crate) const UPSERT_MUTATION_STATE: &str = "INSERT INTO mutation_state(owner,sid,rev,ledger,version_rev,generation,salt,authority) VALUES($1,$2,$3,$4,$5,$6,$7,$8) \
     ON CONFLICT(owner,sid) DO UPDATE SET rev=excluded.rev,ledger=excluded.ledger,version_rev=excluded.version_rev,generation=excluded.generation,salt=excluded.salt,authority=excluded.authority";
pub(crate) const UPSERT_FILE_VERSION: &str = "INSERT INTO file_versions(owner,sid,alias,entry) VALUES($1,$2,$3,$4) \
     ON CONFLICT(owner,sid,alias) DO UPDATE SET entry=excluded.entry";
pub(crate) const INSERT_MUTATION_BARRIER: &str =
    "INSERT INTO mutation_barriers(owner,sid,seq,barrier) VALUES($1,$2,$3,$4)";

// ---- Owner Stores ----
pub(crate) const SELECT_CONFIGURATION_REV: &str =
    "SELECT rev FROM configuration WHERE owner = $1 AND kind = $2 AND target = $3";
pub(crate) const SELECT_CONFIGURATION: &str =
    "SELECT rev, deleted, value FROM configuration WHERE owner = $1 AND kind = $2 AND target = $3";
pub(crate) const LIST_CONFIGURATIONS: &str = "SELECT target, rev, deleted, value FROM configuration WHERE owner = $1 AND kind = $2 ORDER BY target ASC";
pub(crate) const UPDATE_CONFIGURATION: &str = "UPDATE configuration SET rev = $1, deleted = $2, value = $3 WHERE owner = $4 AND kind = $5 AND target = $6";
pub(crate) const INSERT_CONFIGURATION: &str = "INSERT INTO configuration(owner, kind, target, rev, deleted, value) VALUES ($1,$2,$3,$4,$5,$6)";
pub(crate) const SELECT_TEAMWORK_REV: &str =
    "SELECT rev FROM teamworks WHERE owner = $1 AND team = $2";
pub(crate) const SELECT_TEAMWORK: &str = "SELECT team_session, project, rev, name, description, members, created, updated FROM teamworks WHERE owner = $1 AND team = $2";
pub(crate) const LIST_TEAMWORKS: &str = "SELECT team, team_session, project, rev, name, description, members, created, updated FROM teamworks WHERE owner = $1 ORDER BY team ASC";
pub(crate) const UPDATE_TEAMWORK: &str = "UPDATE teamworks SET team_session = $1, project = $2, rev = $3, name = $4, description = $5, members = $6, updated = $7 WHERE owner = $8 AND team = $9";
pub(crate) const INSERT_TEAMWORK: &str = "INSERT INTO teamworks(owner, team, team_session, project, rev, name, description, members, created, updated) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)";
pub(crate) const DELETE_TEAMWORK: &str = "DELETE FROM teamworks WHERE owner = $1 AND team = $2";

// ---- Personal Library ----
pub(crate) const SELECT_OWNER_LIBRARY_BYTES: &str =
    "SELECT library_bytes FROM owners WHERE owner = $1";
pub(crate) const SELECT_LIBRARY_OBJECT_BYTES: &str =
    "SELECT logical_bytes FROM library_objects WHERE owner = $1 AND object_id = $2";
pub(crate) const SELECT_LIBRARY_OBJECT: &str = "SELECT revision, digest, title, media_type, logical_bytes, metadata, created, updated FROM library_objects WHERE owner = $1 AND object_id = $2";
pub(crate) const LIST_LIBRARY_OBJECTS: &str = "SELECT object_id, revision, digest, title, media_type, logical_bytes, metadata, created, updated FROM library_objects WHERE owner = $1 ORDER BY object_id ASC";
pub(crate) const LIST_LIBRARY_MOUNTS: &str =
    "SELECT target_kind, target_id, object_id FROM library_mounts WHERE owner = $1";
pub(crate) const UPDATE_LIBRARY_OBJECT: &str = "UPDATE library_objects SET revision = $1, digest = $2, title = $3, media_type = $4, logical_bytes = $5, metadata = $6, updated = $7 WHERE owner = $8 AND object_id = $9";
pub(crate) const DELETE_LIBRARY_MOUNTS_BY_OBJECT: &str =
    "DELETE FROM library_mounts WHERE owner = $1 AND object_id = $2";
pub(crate) const DELETE_LIBRARY_MOUNT: &str = "DELETE FROM library_mounts WHERE owner = $1 AND target_kind = $2 AND target_id = $3 AND object_id = $4";
pub(crate) const LIST_PINS_BY_KIND: &str = "SELECT binding, scope, digest, pin FROM execution_pins WHERE owner = $1 AND kind = $2 ORDER BY binding ASC";
pub(crate) const LIBRARY_CONTENT_LENGTH: &str =
    "SELECT length FROM contents WHERE owner = $1 AND scope = '' AND digest = $2";
pub(crate) const LIBRARY_COUNT_BY_OWNER: &str =
    "SELECT COUNT(*) FROM library_objects WHERE owner = $1";
pub(crate) const OWNER_UPDATE_LIBRARY_BYTES: &str =
    "UPDATE owners SET library_bytes = $1, rev = rev + 1 WHERE owner = $2";
pub(crate) const LIBRARY_INSERT_OBJECT: &str = "INSERT INTO library_objects(owner, object_id, revision, scope, digest, title, media_type, logical_bytes, metadata, created, updated) \
     VALUES ($1, $2, $3, '', $4, $5, $6, $7, $8, $9, $10)";
pub(crate) const LIBRARY_UPDATE_OBJECT_CAS: &str = "UPDATE library_objects SET revision = $1, digest = $2, title = $3, media_type = $4, logical_bytes = $5, metadata = $6, updated = $7 \
     WHERE owner = $8 AND object_id = $9 AND revision = $10";

// ---- Dashboard ----
pub(crate) const DASHBOARD_INSERT_EVENT: &str = "INSERT INTO dashboard_events(owner, source, origin, input, occurred, session_ref, source_id, metrics, expires) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)";
pub(crate) const DASHBOARD_PRUNE_SINGLE_OWNER: &str =
    "DELETE FROM dashboard_events WHERE owner = $1 AND (occurred < $2 OR expires < $2)";
pub(crate) const DASHBOARD_PRUNE_BOTH_OWNERS: &str = "DELETE FROM dashboard_events WHERE (owner = $1 OR owner = $2) AND (occurred < $3 OR expires < $3)";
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
pub(crate) const UPDATE_DASHBOARD_WATERMARK: &str = "UPDATE streams SET dashboard_through = $1 WHERE owner = $2 AND sid = $3 AND kind = 'usage' AND ledger = $4";
pub(crate) const LIST_LAGGING_USAGE_STREAMS: &str = "SELECT owner, sid, ledger FROM streams \
     WHERE kind = 'usage' AND seq > 0 AND (dashboard_through IS NULL OR dashboard_through < seq) \
     AND ledger NOT IN ('all', 'aggregate', '__aggregate__', 'aggregate_usage', 'aggregate_usage.jsonl') \
     AND ledger NOT LIKE 'aggregate:%' AND ledger NOT LIKE 'aggregate\\_%' ESCAPE '\\' \
     ORDER BY owner, sid, ledger LIMIT $1";
