//! Shared 30-table relational schema dictionary for SQLite and PostgreSQL.
//!
//! Single source of truth mirroring `docs/plans/261219/storage_ir_relational_design.md` §3–§4:
//! - 30 application tables
//! - 64 declared foreign-key relationships (only `content_chunks -> contents` cascades)
//! - 13 additional unique constraints (beyond PKs)
//! - 2 partial (conditional) unique indexes on `client_catalogs`

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Sqlite,
    Postgres,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColType {
    /// Exact UTF-8 identifier/text (`TEXT COLLATE BINARY` / `text COLLATE "C"`).
    Text,
    /// Nonnegative signed 64-bit integer counter, revision, length or ordinal.
    Num,
    /// Nonnegative UTC Unix milliseconds.
    Millis,
    /// Required boolean (`INTEGER CHECK (col IN (0,1))` / `boolean`).
    Bool,
    /// Full 32-byte SHA-256 digest (`BLOB` / `bytea`, length = 32).
    Hash32,
    /// Bounded raw byte sequence (`BLOB` / `bytea`).
    Blob,
    /// Bounded versioned typed encoding (`BLOB` / `bytea`).
    Encoded,
}

#[derive(Debug, Clone, Copy)]
pub struct ColumnDef {
    pub name: &'static str,
    pub ty: ColType,
    pub nullable: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct ForeignKeyDef {
    pub cols: &'static [&'static str],
    pub ref_table: &'static str,
    pub ref_cols: &'static [&'static str],
    pub cascade_delete: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct PartialUniqueDef {
    pub name: &'static str,
    pub table: &'static str,
    pub cols: &'static [&'static str],
    pub sqlite_where: &'static str,
    pub pg_where: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct IndexDef {
    pub name: &'static str,
    pub table: &'static str,
    pub cols: &'static [&'static str],
}

#[derive(Debug, Clone, Copy)]
pub struct TableDef {
    pub name: &'static str,
    pub columns: &'static [ColumnDef],
    pub pk: &'static [&'static str],
    pub uniques: &'static [&'static [&'static str]],
    pub fks: &'static [ForeignKeyDef],
    pub sqlite_checks: &'static [&'static str],
    pub pg_checks: &'static [&'static str],
}

/// Format version written into `store_meta.format` for the fresh 30-table SQLite/PostgreSQL v4 schema.
pub const SCHEMA_FORMAT_VERSION: i64 = 4;

const fn col(name: &'static str, ty: ColType, nullable: bool) -> ColumnDef {
    ColumnDef { name, ty, nullable }
}

const fn fk(
    cols: &'static [&'static str],
    ref_table: &'static str,
    ref_cols: &'static [&'static str],
) -> ForeignKeyDef {
    ForeignKeyDef {
        cols,
        ref_table,
        ref_cols,
        cascade_delete: false,
    }
}

const fn fk_cascade(
    cols: &'static [&'static str],
    ref_table: &'static str,
    ref_cols: &'static [&'static str],
) -> ForeignKeyDef {
    ForeignKeyDef {
        cols,
        ref_table,
        ref_cols,
        cascade_delete: true,
    }
}

/// Exact 30 application tables in dependency order.
pub const TABLES: &[TableDef] = &[
    // 3.1 store_meta
    TableDef {
        name: "store_meta",
        columns: &[
            col("singleton", ColType::Num, false),
            col("namespace", ColType::Text, false),
            col("format", ColType::Num, false),
            col("writer_epoch", ColType::Num, false),
            col("dashboard_since", ColType::Millis, true),
            col("installation_id", ColType::Blob, true),
            col("binding_id", ColType::Blob, true),
            col("binding_operation_id", ColType::Blob, true),
        ],
        pk: &["singleton"],
        uniques: &[&["namespace"]],
        fks: &[],
        sqlite_checks: &[
            "singleton = 1",
            "length(namespace) > 0",
            "format > 0",
            "(installation_id IS NULL AND binding_id IS NULL AND binding_operation_id IS NULL) OR (typeof(installation_id) = 'blob' AND length(installation_id) = 16 AND installation_id != zeroblob(16) AND typeof(binding_id) = 'blob' AND length(binding_id) = 16 AND binding_id != zeroblob(16) AND typeof(binding_operation_id) = 'blob' AND length(binding_operation_id) = 16 AND binding_operation_id != zeroblob(16))",
        ],
        pg_checks: &[
            "singleton = 1",
            "octet_length(namespace) > 0",
            "format > 0",
            "(installation_id IS NULL AND binding_id IS NULL AND binding_operation_id IS NULL) OR (octet_length(installation_id) = 16 AND installation_id <> decode('00000000000000000000000000000000', 'hex') AND octet_length(binding_id) = 16 AND binding_id <> decode('00000000000000000000000000000000', 'hex') AND octet_length(binding_operation_id) = 16 AND binding_operation_id <> decode('00000000000000000000000000000000', 'hex'))",
        ],
    },
    // 3.2 owners
    TableDef {
        name: "owners",
        columns: &[
            col("owner", ColType::Text, false),
            col("rev", ColType::Num, false),
            col("library_bytes", ColType::Num, false),
        ],
        pk: &["owner"],
        uniques: &[],
        fks: &[],
        sqlite_checks: &["length(owner) > 0"],
        pg_checks: &["octet_length(owner) > 0"],
    },
    // 3.6 contents (placed before tables that FK into it)
    TableDef {
        name: "contents",
        columns: &[
            col("owner", ColType::Text, false),
            col("scope", ColType::Text, false),
            col("digest", ColType::Hash32, false),
            col("length", ColType::Num, false),
            col("inline_bytes", ColType::Blob, true),
            col("chunk_count", ColType::Num, false),
        ],
        pk: &["owner", "scope", "digest"],
        uniques: &[],
        fks: &[fk(&["owner"], "owners", &["owner"])],
        sqlite_checks: &[
            "(chunk_count = 0 AND inline_bytes IS NOT NULL AND length(inline_bytes) >= 1 AND length(inline_bytes) <= length + 1) OR (chunk_count > 0 AND inline_bytes IS NULL AND length > 0)",
        ],
        pg_checks: &[
            "(chunk_count = 0 AND inline_bytes IS NOT NULL AND octet_length(inline_bytes) >= 1 AND octet_length(inline_bytes) <= length + 1) OR (chunk_count > 0 AND inline_bytes IS NULL AND length > 0)",
        ],
    },
    // 3.7 content_chunks
    TableDef {
        name: "content_chunks",
        columns: &[
            col("owner", ColType::Text, false),
            col("scope", ColType::Text, false),
            col("digest", ColType::Hash32, false),
            col("ordinal", ColType::Num, false),
            col("chunk", ColType::Blob, false),
        ],
        pk: &["owner", "scope", "digest", "ordinal"],
        uniques: &[],
        fks: &[
            fk(&["owner"], "owners", &["owner"]),
            fk_cascade(
                &["owner", "scope", "digest"],
                "contents",
                &["owner", "scope", "digest"],
            ),
        ],
        sqlite_checks: &["length(chunk) > 0"],
        pg_checks: &["octet_length(chunk) > 0"],
    },
    // 3.3 sessions
    TableDef {
        name: "sessions",
        columns: &[
            col("owner", ColType::Text, false),
            col("sid", ColType::Text, false),
            col("root", ColType::Text, false),
            col("parent", ColType::Text, true),
            col("project", ColType::Text, true),
            col("agent", ColType::Text, true),
            col("state", ColType::Text, false),
            col("rev", ColType::Num, false),
            col("archived", ColType::Bool, false),
            col("title", ColType::Text, false),
            col("pending", ColType::Text, true),
            col("settings", ColType::Hash32, true),
            col("creator", ColType::Hash32, true),
            col("created", ColType::Millis, false),
            col("updated", ColType::Millis, false),
        ],
        pk: &["sid"],
        uniques: &[&["owner", "sid"], &["owner", "root", "sid"]],
        fks: &[
            fk(&["owner"], "owners", &["owner"]),
            fk(&["owner", "root"], "sessions", &["owner", "sid"]),
            fk(
                &["owner", "root", "parent"],
                "sessions",
                &["owner", "root", "sid"],
            ),
            fk(
                &["owner", "sid", "settings"],
                "contents",
                &["owner", "scope", "digest"],
            ),
            fk(
                &["owner", "sid", "creator"],
                "contents",
                &["owner", "scope", "digest"],
            ),
        ],
        sqlite_checks: &[
            "length(sid) > 0",
            "(root = sid AND parent IS NULL) OR (root <> sid AND parent IS NOT NULL AND parent <> sid)",
            "state IN ('creating','ready','retiring','retired')",
            "settings IS NOT NULL OR state IN ('creating','retired')",
        ],
        pg_checks: &[
            "octet_length(sid) > 0",
            "(root = sid AND parent IS NULL) OR (root <> sid AND parent IS NOT NULL AND parent <> sid)",
            "state IN ('creating','ready','retiring','retired')",
            "settings IS NOT NULL OR state IN ('creating','retired')",
        ],
    },
    // 3.4 operations
    TableDef {
        name: "operations",
        columns: &[
            col("owner", ColType::Text, false),
            col("sid", ColType::Text, true),
            col("op", ColType::Text, false),
            col("subject", ColType::Text, true),
            col("method", ColType::Text, false),
            col("input", ColType::Hash32, false),
            col("phase", ColType::Text, false),
            col("rev", ColType::Num, false),
            col("result", ColType::Hash32, true),
            col("error_code", ColType::Text, true),
            col("created", ColType::Millis, false),
            col("updated", ColType::Millis, false),
            col("settled_commit", ColType::Text, true),
            col("target_kind", ColType::Text, false),
            col("owner_receipt", ColType::Encoded, true),
        ],
        pk: &["op"],
        uniques: &[&["owner", "sid", "op"]],
        fks: &[
            fk(&["owner"], "owners", &["owner"]),
            fk(&["owner", "sid"], "sessions", &["owner", "sid"]),
            fk(
                &["owner", "sid", "result"],
                "contents",
                &["owner", "scope", "digest"],
            ),
        ],
        sqlite_checks: &[
            "phase IN ('admitted','running','uncertain','succeeded','failed')",
            "target_kind IN ('session','configuration','library','teamwork','relay_key')",
            "(target_kind = 'session' AND sid IS NOT NULL AND owner_receipt IS NULL) OR (target_kind <> 'session' AND sid IS NULL AND subject IS NOT NULL AND result IS NULL AND settled_commit IS NULL)",
            "error_code IS NULL OR phase IN ('succeeded','failed')",
        ],
        pg_checks: &[
            "phase IN ('admitted','running','uncertain','succeeded','failed')",
            "target_kind IN ('session','configuration','library','teamwork','relay_key')",
            "(target_kind = 'session' AND sid IS NOT NULL AND owner_receipt IS NULL) OR (target_kind <> 'session' AND sid IS NULL AND subject IS NOT NULL AND result IS NULL AND settled_commit IS NULL)",
            "error_code IS NULL OR phase IN ('succeeded','failed')",
        ],
    },
    // 3.5 execution_pins
    TableDef {
        name: "execution_pins",
        columns: &[
            col("owner", ColType::Text, false),
            col("kind", ColType::Text, false),
            col("binding", ColType::Text, false),
            col("scope", ColType::Text, false),
            col("digest", ColType::Hash32, false),
            col("pin", ColType::Encoded, false),
        ],
        pk: &["owner", "kind", "binding"],
        uniques: &[],
        fks: &[fk(&["owner"], "owners", &["owner"])],
        sqlite_checks: &["length(kind) > 0", "length(binding) > 0"],
        pg_checks: &["octet_length(kind) > 0", "octet_length(binding) > 0"],
    },
    // 3.8 history_nodes
    TableDef {
        name: "history_nodes",
        columns: &[
            col("owner", ColType::Text, false),
            col("sid", ColType::Text, false),
            col("node", ColType::Hash32, false),
            col("parent_node", ColType::Hash32, true),
            col("epoch", ColType::Num, false),
            col("request_head", ColType::Hash32, true),
            col("kind", ColType::Text, false),
            col("payload", ColType::Hash32, false),
            col("header", ColType::Encoded, false),
            col("replay_nodes", ColType::Num, false),
            col("replay_bytes", ColType::Num, false),
        ],
        pk: &["owner", "sid", "node"],
        uniques: &[],
        fks: &[
            fk(&["owner", "sid"], "sessions", &["owner", "sid"]),
            fk(
                &["owner", "sid", "parent_node"],
                "history_nodes",
                &["owner", "sid", "node"],
            ),
            fk(
                &["owner", "sid", "payload"],
                "contents",
                &["owner", "scope", "digest"],
            ),
        ],
        sqlite_checks: &["kind IN ('epoch_baseline','session_patch','skip_baseline')"],
        pg_checks: &["kind IN ('epoch_baseline','session_patch','skip_baseline')"],
    },
    // 3.10 journal_commits (placed before journal_heads)
    TableDef {
        name: "journal_commits",
        columns: &[
            col("owner", ColType::Text, false),
            col("sid", ColType::Text, false),
            col("commit_id", ColType::Text, false),
            col("op", ColType::Text, true),
            col("step", ColType::Num, false),
            col("input", ColType::Hash32, false),
            col("before_rev", ColType::Num, false),
            col("after_rev", ColType::Num, false),
            col("prior", ColType::Hash32, true),
            col("target", ColType::Hash32, false),
            col("action", ColType::Text, false),
            col("travel", ColType::Encoded, true),
        ],
        pk: &["owner", "sid", "commit_id"],
        uniques: &[
            &["owner", "sid", "after_rev"],
            &["owner", "sid", "op", "step"],
        ],
        fks: &[
            fk(&["owner", "sid"], "sessions", &["owner", "sid"]),
            fk(
                &["owner", "sid", "op"],
                "operations",
                &["owner", "sid", "op"],
            ),
            fk(
                &["owner", "sid", "prior"],
                "history_nodes",
                &["owner", "sid", "node"],
            ),
            fk(
                &["owner", "sid", "target"],
                "history_nodes",
                &["owner", "sid", "node"],
            ),
        ],
        sqlite_checks: &[
            "after_rev = before_rev + 1",
            "travel IS NULL OR (op IS NOT NULL)",
        ],
        pg_checks: &[
            "after_rev = before_rev + 1",
            "travel IS NULL OR (op IS NOT NULL)",
        ],
    },
    // 3.9 journal_heads
    TableDef {
        name: "journal_heads",
        columns: &[
            col("owner", ColType::Text, false),
            col("sid", ColType::Text, false),
            col("rev", ColType::Num, false),
            col("selected", ColType::Hash32, true),
            col("redo", ColType::Hash32, true),
            col("witness", ColType::Text, true),
        ],
        pk: &["owner", "sid"],
        uniques: &[],
        fks: &[
            fk(&["owner", "sid"], "sessions", &["owner", "sid"]),
            fk(
                &["owner", "sid", "selected"],
                "history_nodes",
                &["owner", "sid", "node"],
            ),
            fk(
                &["owner", "sid", "witness"],
                "journal_commits",
                &["owner", "sid", "commit_id"],
            ),
            fk(
                &["owner", "sid", "redo"],
                "contents",
                &["owner", "scope", "digest"],
            ),
        ],
        sqlite_checks: &[],
        pg_checks: &[],
    },
    // 3.11 evidence_refs
    TableDef {
        name: "evidence_refs",
        columns: &[
            col("owner", ColType::Text, false),
            col("sid", ColType::Text, false),
            col("source_kind", ColType::Text, false),
            col("source_id", ColType::Text, false),
            col("slot", ColType::Text, false),
            col("digest", ColType::Hash32, false),
            col("length", ColType::Num, false),
        ],
        pk: &["owner", "sid", "source_kind", "source_id", "slot"],
        uniques: &[],
        fks: &[
            fk(&["owner", "sid"], "sessions", &["owner", "sid"]),
            fk(
                &["owner", "sid", "digest"],
                "contents",
                &["owner", "scope", "digest"],
            ),
        ],
        sqlite_checks: &["source_kind IN ('operation','checkpoint','ledger')"],
        pg_checks: &["source_kind IN ('operation','checkpoint','ledger')"],
    },
    // 3.12 mutation_state
    TableDef {
        name: "mutation_state",
        columns: &[
            col("owner", ColType::Text, false),
            col("sid", ColType::Text, false),
            col("rev", ColType::Num, false),
            col("ledger", ColType::Hash32, false),
            col("version_rev", ColType::Num, false),
            col("generation", ColType::Num, false),
            col("salt", ColType::Text, false),
            col("authority", ColType::Encoded, true),
        ],
        pk: &["owner", "sid"],
        uniques: &[],
        fks: &[
            fk(&["owner", "sid"], "sessions", &["owner", "sid"]),
            fk(
                &["owner", "sid", "ledger"],
                "contents",
                &["owner", "scope", "digest"],
            ),
        ],
        sqlite_checks: &[],
        pg_checks: &[],
    },
    // 3.13 mutation_barriers
    TableDef {
        name: "mutation_barriers",
        columns: &[
            col("owner", ColType::Text, false),
            col("sid", ColType::Text, false),
            col("seq", ColType::Num, false),
            col("barrier", ColType::Text, false),
        ],
        pk: &["owner", "sid", "seq"],
        uniques: &[],
        fks: &[
            fk(&["owner", "sid"], "sessions", &["owner", "sid"]),
            fk(&["owner", "sid"], "mutation_state", &["owner", "sid"]),
        ],
        sqlite_checks: &[],
        pg_checks: &[],
    },
    // 3.14 file_versions
    TableDef {
        name: "file_versions",
        columns: &[
            col("owner", ColType::Text, false),
            col("sid", ColType::Text, false),
            col("alias", ColType::Text, false),
            col("entry", ColType::Hash32, false),
        ],
        pk: &["owner", "sid", "alias"],
        uniques: &[],
        fks: &[
            fk(&["owner", "sid"], "sessions", &["owner", "sid"]),
            fk(&["owner", "sid"], "mutation_state", &["owner", "sid"]),
            fk(
                &["owner", "sid", "entry"],
                "contents",
                &["owner", "scope", "digest"],
            ),
        ],
        sqlite_checks: &[],
        pg_checks: &[],
    },
    // 3.15 inbox_heads
    TableDef {
        name: "inbox_heads",
        columns: &[
            col("owner", ColType::Text, false),
            col("sid", ColType::Text, false),
            col("agent", ColType::Text, false),
            col("rev", ColType::Num, false),
            col("next_ordinal", ColType::Num, false),
        ],
        pk: &["owner", "sid"],
        uniques: &[&["owner", "sid", "agent"]],
        fks: &[fk(&["owner", "sid"], "sessions", &["owner", "sid"])],
        sqlite_checks: &["next_ordinal >= 1"],
        pg_checks: &["next_ordinal >= 1"],
    },
    // 3.16 inbox_messages
    TableDef {
        name: "inbox_messages",
        columns: &[
            col("owner", ColType::Text, false),
            col("sid", ColType::Text, false),
            col("agent", ColType::Text, false),
            col("message_op", ColType::Text, false),
            col("ordinal", ColType::Num, false),
            col("receipt_seq", ColType::Num, false),
            col("input", ColType::Hash32, false),
            col("status", ColType::Text, false),
            col("carrier", ColType::Hash32, true),
            col("dialogue", ColType::Encoded, true),
        ],
        pk: &["owner", "sid", "message_op"],
        uniques: &[
            &["owner", "sid", "ordinal"],
            &["owner", "sid", "receipt_seq"],
        ],
        fks: &[
            fk(&["owner", "sid"], "sessions", &["owner", "sid"]),
            fk(
                &["owner", "sid", "agent"],
                "inbox_heads",
                &["owner", "sid", "agent"],
            ),
            fk(
                &["owner", "sid", "carrier"],
                "contents",
                &["owner", "scope", "digest"],
            ),
        ],
        sqlite_checks: &[
            "ordinal > 0",
            "(status = 'queued' AND carrier IS NOT NULL) OR (status = 'consumed' AND carrier IS NULL)",
        ],
        pg_checks: &[
            "ordinal > 0",
            "(status = 'queued' AND carrier IS NOT NULL) OR (status = 'consumed' AND carrier IS NULL)",
        ],
    },
    // 3.17 dialogue_replies
    TableDef {
        name: "dialogue_replies",
        columns: &[
            col("owner", ColType::Text, false),
            col("sid", ColType::Text, false),
            col("agent", ColType::Text, false),
            col("reply", ColType::Text, false),
            col("rev", ColType::Num, false),
            col("state", ColType::Text, false),
            col("body", ColType::Hash32, false),
        ],
        pk: &["owner", "sid", "reply"],
        uniques: &[],
        fks: &[
            fk(&["owner", "sid"], "sessions", &["owner", "sid"]),
            fk(
                &["owner", "sid", "agent"],
                "inbox_heads",
                &["owner", "sid", "agent"],
            ),
            fk(
                &["owner", "sid", "body"],
                "contents",
                &["owner", "scope", "digest"],
            ),
        ],
        sqlite_checks: &[],
        pg_checks: &[],
    },
    // 3.18 streams
    TableDef {
        name: "streams",
        columns: &[
            col("owner", ColType::Text, false),
            col("sid", ColType::Text, false),
            col("kind", ColType::Text, false),
            col("ledger", ColType::Text, false),
            col("seq", ColType::Num, false),
            col("chain", ColType::Hash32, true),
            col("checkpoint_seq", ColType::Num, true),
            col("checkpoint", ColType::Hash32, true),
            col("dashboard_through", ColType::Num, true),
        ],
        pk: &["owner", "sid", "kind", "ledger"],
        uniques: &[],
        fks: &[
            fk(&["owner", "sid"], "sessions", &["owner", "sid"]),
            fk(
                &["owner", "sid", "checkpoint"],
                "contents",
                &["owner", "scope", "digest"],
            ),
        ],
        sqlite_checks: &[
            "(kind IN ('audit','display') AND ledger = '') OR (kind = 'usage' AND length(ledger) > 0)",
            "(checkpoint_seq IS NULL) = (checkpoint IS NULL)",
            "checkpoint_seq IS NULL OR checkpoint_seq <= seq",
            "dashboard_through IS NULL OR (kind = 'usage' AND dashboard_through <= seq)",
        ],
        pg_checks: &[
            "(kind IN ('audit','display') AND ledger = '') OR (kind = 'usage' AND octet_length(ledger) > 0)",
            "(checkpoint_seq IS NULL) = (checkpoint IS NULL)",
            "checkpoint_seq IS NULL OR checkpoint_seq <= seq",
            "dashboard_through IS NULL OR (kind = 'usage' AND dashboard_through <= seq)",
        ],
    },
    // 3.19 stream_events
    TableDef {
        name: "stream_events",
        columns: &[
            col("owner", ColType::Text, false),
            col("sid", ColType::Text, false),
            col("kind", ColType::Text, false),
            col("ledger", ColType::Text, false),
            col("seq", ColType::Num, false),
            col("origin", ColType::Text, false),
            col("input", ColType::Hash32, false),
            col("body", ColType::Hash32, false),
            col("event_kind", ColType::Text, false),
            col("prev_hash", ColType::Hash32, true),
            col("record_hash", ColType::Hash32, true),
            col("epoch", ColType::Num, true),
            col("turn_no", ColType::Num, true),
            col("round_no", ColType::Num, true),
            col("call_id", ColType::Text, true),
            col("request_hash", ColType::Hash32, true),
            col("attempt", ColType::Text, true),
            col("occurred", ColType::Millis, false),
            col("metrics", ColType::Encoded, true),
        ],
        pk: &["owner", "sid", "kind", "ledger", "seq"],
        uniques: &[&["owner", "sid", "kind", "ledger", "origin"]],
        fks: &[
            fk(&["owner", "sid"], "sessions", &["owner", "sid"]),
            fk(
                &["owner", "sid", "kind", "ledger"],
                "streams",
                &["owner", "sid", "kind", "ledger"],
            ),
            fk(
                &["owner", "sid", "body"],
                "contents",
                &["owner", "scope", "digest"],
            ),
        ],
        sqlite_checks: &[
            "seq >= 1",
            "kind IN ('audit','display','usage')",
            "kind <> 'display' OR attempt IS NOT NULL",
        ],
        pg_checks: &[
            "seq >= 1",
            "kind IN ('audit','display','usage')",
            "kind <> 'display' OR attempt IS NOT NULL",
        ],
    },
    // 3.20 display_blocks
    TableDef {
        name: "display_blocks",
        columns: &[
            col("owner", ColType::Text, false),
            col("sid", ColType::Text, false),
            col("block", ColType::Text, false),
            col("parent_block", ColType::Text, true),
            col("block_type", ColType::Text, false),
            col("content_ref", ColType::Text, false),
            col("content_bytes", ColType::Num, false),
            col("seq", ColType::Num, false),
            col("occurred", ColType::Millis, false),
            col("attempt", ColType::Text, false),
            col("stream_key", ColType::Text, false),
            col("origin_scope", ColType::Encoded, true),
        ],
        pk: &["owner", "sid", "block"],
        uniques: &[],
        fks: &[fk(&["owner", "sid"], "sessions", &["owner", "sid"])],
        sqlite_checks: &[],
        pg_checks: &[],
    },
    // 3.21 display_links
    TableDef {
        name: "display_links",
        columns: &[
            col("owner", ColType::Text, false),
            col("sid", ColType::Text, false),
            col("kind", ColType::Text, false),
            col("link_key", ColType::Text, false),
            col("target", ColType::Text, true),
            col("intent", ColType::Encoded, true),
        ],
        pk: &["owner", "sid", "kind", "link_key"],
        uniques: &[],
        fks: &[fk(&["owner", "sid"], "sessions", &["owner", "sid"])],
        sqlite_checks: &[
            "kind IN ('checkpoint','attempt_parent','selection_intent')",
            "(kind = 'selection_intent' AND intent IS NOT NULL AND target IS NULL) OR (kind <> 'selection_intent' AND intent IS NULL)",
        ],
        pg_checks: &[
            "kind IN ('checkpoint','attempt_parent','selection_intent')",
            "(kind = 'selection_intent' AND intent IS NOT NULL AND target IS NULL) OR (kind <> 'selection_intent' AND intent IS NULL)",
        ],
    },
    // 3.22 dashboard_events
    TableDef {
        name: "dashboard_events",
        columns: &[
            col("owner", ColType::Text, false),
            col("source", ColType::Text, false),
            col("origin", ColType::Text, false),
            col("input", ColType::Hash32, false),
            col("occurred", ColType::Millis, false),
            col("session_ref", ColType::Text, true),
            col("source_id", ColType::Text, false),
            col("metrics", ColType::Encoded, false),
            col("expires", ColType::Millis, false),
        ],
        pk: &["owner", "source", "origin"],
        uniques: &[],
        fks: &[fk(&["owner"], "owners", &["owner"])],
        sqlite_checks: &[],
        pg_checks: &[],
    },
    // 3.23 configuration
    TableDef {
        name: "configuration",
        columns: &[
            col("owner", ColType::Text, false),
            col("kind", ColType::Text, false),
            col("target", ColType::Text, false),
            col("rev", ColType::Num, false),
            col("deleted", ColType::Bool, false),
            col("value", ColType::Encoded, true),
        ],
        pk: &["owner", "kind", "target"],
        uniques: &[],
        fks: &[fk(&["owner"], "owners", &["owner"])],
        sqlite_checks: &["(deleted = 1 AND value IS NULL) OR (deleted = 0 AND value IS NOT NULL)"],
        pg_checks: &[
            "(deleted = true AND value IS NULL) OR (deleted = false AND value IS NOT NULL)",
        ],
    },
    // 3.24 teamworks
    TableDef {
        name: "teamworks",
        columns: &[
            col("owner", ColType::Text, false),
            col("team", ColType::Text, false),
            col("team_session", ColType::Text, false),
            col("project", ColType::Text, false),
            col("rev", ColType::Num, false),
            col("name", ColType::Text, false),
            col("description", ColType::Text, false),
            col("members", ColType::Encoded, false),
            col("created", ColType::Millis, false),
            col("updated", ColType::Millis, false),
        ],
        pk: &["owner", "team"],
        uniques: &[&["owner", "team_session"]],
        fks: &[
            fk(&["owner"], "owners", &["owner"]),
            fk(&["owner", "team_session"], "sessions", &["owner", "sid"]),
        ],
        sqlite_checks: &[],
        pg_checks: &[],
    },
    // 3.25 library_objects
    TableDef {
        name: "library_objects",
        columns: &[
            col("owner", ColType::Text, false),
            col("object_id", ColType::Text, false),
            col("revision", ColType::Text, false),
            col("scope", ColType::Text, false),
            col("digest", ColType::Hash32, true),
            col("title", ColType::Text, false),
            col("media_type", ColType::Text, false),
            col("logical_bytes", ColType::Num, false),
            col("metadata", ColType::Encoded, false),
            col("created", ColType::Millis, false),
            col("updated", ColType::Millis, false),
        ],
        pk: &["owner", "object_id"],
        uniques: &[],
        fks: &[
            fk(&["owner"], "owners", &["owner"]),
            fk(
                &["owner", "scope", "digest"],
                "contents",
                &["owner", "scope", "digest"],
            ),
        ],
        sqlite_checks: &["scope = ''"],
        pg_checks: &["scope = ''"],
    },
    // 3.26 library_mounts
    TableDef {
        name: "library_mounts",
        columns: &[
            col("owner", ColType::Text, false),
            col("target_kind", ColType::Text, false),
            col("target_id", ColType::Text, false),
            col("object_id", ColType::Text, false),
        ],
        pk: &["owner", "target_kind", "target_id", "object_id"],
        uniques: &[],
        fks: &[
            fk(&["owner"], "owners", &["owner"]),
            fk(
                &["owner", "object_id"],
                "library_objects",
                &["owner", "object_id"],
            ),
        ],
        sqlite_checks: &["target_kind IN ('session','project')"],
        pg_checks: &["target_kind IN ('session','project')"],
    },
    // 3.27 relay_keys
    TableDef {
        name: "relay_keys",
        columns: &[
            col("owner", ColType::Text, false),
            col("key_id", ColType::Text, false),
            col("digest", ColType::Hash32, false),
            col("rev", ColType::Num, false),
            col("credential", ColType::Encoded, false),
        ],
        pk: &["owner", "key_id"],
        uniques: &[&["digest"]],
        fks: &[fk(&["owner"], "owners", &["owner"])],
        sqlite_checks: &[],
        pg_checks: &[],
    },
    // 3.28 client_catalogs
    TableDef {
        name: "client_catalogs",
        columns: &[
            col("owner", ColType::Text, false),
            col("sid", ColType::Text, false),
            col("epoch", ColType::Num, false),
            col("digest", ColType::Hash32, false),
            col("definitions", ColType::Hash32, false),
            col("configured", ColType::Bool, false),
            col("staged", ColType::Bool, false),
        ],
        pk: &["owner", "sid", "epoch", "digest"],
        uniques: &[],
        fks: &[
            fk(&["owner", "sid"], "sessions", &["owner", "sid"]),
            fk(
                &["owner", "sid", "definitions"],
                "contents",
                &["owner", "scope", "digest"],
            ),
        ],
        sqlite_checks: &[],
        pg_checks: &[],
    },
    // 3.29 client_calls
    TableDef {
        name: "client_calls",
        columns: &[
            col("owner", ColType::Text, false),
            col("sid", ColType::Text, false),
            col("invocation", ColType::Text, false),
            col("epoch", ColType::Num, false),
            col("catalog", ColType::Hash32, false),
            col("call_id", ColType::Text, false),
            col("attempt", ColType::Text, false),
            col("status", ColType::Text, false),
            col("rev", ColType::Num, false),
            col("request", ColType::Hash32, false),
            col("outcome", ColType::Hash32, true),
            col("created", ColType::Millis, false),
            col("deadline", ColType::Millis, false),
            col("settled", ColType::Millis, true),
            col("flags", ColType::Encoded, false),
        ],
        pk: &["owner", "sid", "invocation"],
        uniques: &[&["owner", "sid", "epoch", "attempt", "call_id"]],
        fks: &[
            fk(&["owner", "sid"], "sessions", &["owner", "sid"]),
            fk(
                &["owner", "sid", "epoch", "catalog"],
                "client_catalogs",
                &["owner", "sid", "epoch", "digest"],
            ),
            fk(
                &["owner", "sid", "request"],
                "contents",
                &["owner", "scope", "digest"],
            ),
            fk(
                &["owner", "sid", "outcome"],
                "contents",
                &["owner", "scope", "digest"],
            ),
        ],
        sqlite_checks: &[],
        pg_checks: &[],
    },
    // 3.30 interaction_receipts
    TableDef {
        name: "interaction_receipts",
        columns: &[
            col("owner", ColType::Text, false),
            col("sid", ColType::Text, false),
            col("kind", ColType::Text, false),
            col("decision_id", ColType::Text, false),
            col("invocation", ColType::Text, true),
            col("input", ColType::Hash32, false),
            col("status", ColType::Text, false),
            col("outcome", ColType::Hash32, true),
        ],
        pk: &["owner", "sid", "kind", "decision_id"],
        uniques: &[],
        fks: &[
            fk(&["owner", "sid"], "sessions", &["owner", "sid"]),
            fk(
                &["owner", "sid", "invocation"],
                "client_calls",
                &["owner", "sid", "invocation"],
            ),
            fk(
                &["owner", "sid", "outcome"],
                "contents",
                &["owner", "scope", "digest"],
            ),
        ],
        sqlite_checks: &[
            "kind IN ('decision','secret_operation')",
            "(kind = 'decision' AND outcome IS NOT NULL) OR (kind = 'secret_operation' AND invocation IS NOT NULL)",
        ],
        pg_checks: &[
            "kind IN ('decision','secret_operation')",
            "(kind = 'decision' AND outcome IS NOT NULL) OR (kind = 'secret_operation' AND invocation IS NOT NULL)",
        ],
    },
];

/// Two conditional (partial) unique indexes on `client_catalogs`.
pub const PARTIAL_UNIQUE_INDEXES: &[PartialUniqueDef] = &[
    PartialUniqueDef {
        name: "uq_client_catalogs_configured",
        table: "client_catalogs",
        cols: &["owner", "sid"],
        sqlite_where: "configured = 1",
        pg_where: "configured = true",
    },
    PartialUniqueDef {
        name: "uq_client_catalogs_staged",
        table: "client_catalogs",
        cols: &["owner", "sid"],
        sqlite_where: "staged = 1",
        pg_where: "staged = true",
    },
];

/// Additional nonunique access indexes from annex §4.3.
pub const ACCESS_INDEXES: &[IndexDef] = &[
    IndexDef {
        name: "ix_sessions_owner_dir",
        table: "sessions",
        cols: &["owner", "archived", "updated", "sid"],
    },
    IndexDef {
        name: "ix_sessions_owner_desc",
        table: "sessions",
        cols: &["owner", "root", "parent", "sid"],
    },
    IndexDef {
        name: "ix_operations_pending",
        table: "operations",
        cols: &["owner", "sid", "phase", "updated"],
    },
    IndexDef {
        name: "ix_execution_pins_scope",
        table: "execution_pins",
        cols: &["owner", "scope", "kind"],
    },
    IndexDef {
        name: "ix_history_parent",
        table: "history_nodes",
        cols: &["owner", "sid", "parent_node"],
    },
    IndexDef {
        name: "ix_history_epoch_req",
        table: "history_nodes",
        cols: &["owner", "sid", "epoch", "request_head"],
    },
    IndexDef {
        name: "ix_history_payload",
        table: "history_nodes",
        cols: &["owner", "sid", "payload"],
    },
    IndexDef {
        name: "ix_evidence_digest",
        table: "evidence_refs",
        cols: &["owner", "sid", "digest"],
    },
    IndexDef {
        name: "ix_inbox_status_ord",
        table: "inbox_messages",
        cols: &["owner", "sid", "status", "ordinal"],
    },
    IndexDef {
        name: "ix_replies_agent_state",
        table: "dialogue_replies",
        cols: &["owner", "sid", "agent", "state"],
    },
    IndexDef {
        name: "ix_stream_body",
        table: "stream_events",
        cols: &["owner", "sid", "body"],
    },
    IndexDef {
        name: "ix_display_seq",
        table: "display_blocks",
        cols: &["owner", "sid", "seq", "block"],
    },
    IndexDef {
        name: "ix_dashboard_owner_time",
        table: "dashboard_events",
        cols: &["owner", "occurred", "source", "origin"],
    },
    IndexDef {
        name: "ix_dashboard_expires",
        table: "dashboard_events",
        cols: &["expires"],
    },
    IndexDef {
        name: "ix_library_mounts_obj",
        table: "library_mounts",
        cols: &["owner", "object_id"],
    },
    IndexDef {
        name: "ix_client_calls_active",
        table: "client_calls",
        cols: &["owner", "sid", "status", "deadline"],
    },
    IndexDef {
        name: "ix_interaction_inv",
        table: "interaction_receipts",
        cols: &["owner", "sid", "invocation"],
    },
];

fn render_col(c: &ColumnDef, engine: Engine) -> String {
    let null = if c.nullable { "" } else { " NOT NULL" };
    match (engine, c.ty) {
        (Engine::Sqlite, ColType::Text) => {
            format!("\"{}\" TEXT COLLATE BINARY{null}", c.name)
        }
        (Engine::Postgres, ColType::Text) => {
            format!("\"{}\" text COLLATE \"C\"{null}", c.name)
        }
        (Engine::Sqlite, ColType::Num | ColType::Millis) => {
            format!(
                "\"{}\" INTEGER{null} CHECK (\"{}\" IS NULL OR (typeof(\"{}\") = 'integer' AND \"{}\" >= 0))",
                c.name, c.name, c.name, c.name
            )
        }
        (Engine::Postgres, ColType::Num | ColType::Millis) => {
            format!("\"{}\" bigint{null} CHECK (\"{}\" >= 0)", c.name, c.name)
        }
        (Engine::Sqlite, ColType::Bool) => {
            format!(
                "\"{}\" INTEGER{null} CHECK (\"{}\" IN (0, 1))",
                c.name, c.name
            )
        }
        (Engine::Postgres, ColType::Bool) => {
            format!("\"{}\" boolean{null}", c.name)
        }
        (Engine::Sqlite, ColType::Hash32) => {
            format!(
                "\"{}\" BLOB{null} CHECK (\"{}\" IS NULL OR (typeof(\"{}\") = 'blob' AND length(\"{}\") = 32))",
                c.name, c.name, c.name, c.name
            )
        }
        (Engine::Postgres, ColType::Hash32) => {
            format!(
                "\"{}\" bytea{null} CHECK (octet_length(\"{}\") = 32)",
                c.name, c.name
            )
        }
        (Engine::Sqlite, ColType::Blob | ColType::Encoded) => {
            format!(
                "\"{}\" BLOB{null} CHECK (\"{}\" IS NULL OR typeof(\"{}\") = 'blob')",
                c.name, c.name, c.name
            )
        }
        (Engine::Postgres, ColType::Blob | ColType::Encoded) => {
            format!("\"{}\" bytea{null}", c.name)
        }
    }
}

fn quote_cols(cols: &[&str]) -> String {
    cols.iter()
        .map(|c| format!("\"{c}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Generate the complete ordered DDL script for either SQLite or PostgreSQL.
pub fn render_ddl(engine: Engine) -> String {
    let mut out = String::new();
    for t in TABLES {
        let mut items: Vec<String> = t.columns.iter().map(|c| render_col(c, engine)).collect();
        items.push(format!("PRIMARY KEY ({})", quote_cols(t.pk)));
        for uq in t.uniques {
            items.push(format!("UNIQUE ({})", quote_cols(uq)));
        }
        for f in t.fks {
            let on_del = if f.cascade_delete {
                " ON DELETE CASCADE"
            } else {
                " ON DELETE RESTRICT"
            };
            items.push(format!(
                "FOREIGN KEY ({}) REFERENCES \"{}\" ({}){on_del}",
                quote_cols(f.cols),
                f.ref_table,
                quote_cols(f.ref_cols)
            ));
        }
        let checks = match engine {
            Engine::Sqlite => t.sqlite_checks,
            Engine::Postgres => t.pg_checks,
        };
        for chk in checks {
            items.push(format!("CHECK ({chk})"));
        }
        out.push_str(&format!(
            "CREATE TABLE \"{}\" (\n  {}\n);\n\n",
            t.name,
            items.join(",\n  ")
        ));
    }
    for pu in PARTIAL_UNIQUE_INDEXES {
        let pred = match engine {
            Engine::Sqlite => pu.sqlite_where,
            Engine::Postgres => pu.pg_where,
        };
        out.push_str(&format!(
            "CREATE UNIQUE INDEX \"{}\" ON \"{}\" ({}) WHERE {pred};\n",
            pu.name,
            pu.table,
            quote_cols(pu.cols)
        ));
    }
    out.push('\n');
    for ix in ACCESS_INDEXES {
        out.push_str(&format!(
            "CREATE INDEX \"{}\" ON \"{}\" ({});\n",
            ix.name,
            ix.table,
            quote_cols(ix.cols)
        ));
    }
    out
}

/// Summary counts guaranteed by the approved dictionary.
pub fn counts() -> (usize, usize, usize, usize) {
    let tables = TABLES.len();
    let fks: usize = TABLES.iter().map(|t| t.fks.len()).sum();
    let uqs: usize = TABLES.iter().map(|t| t.uniques.len()).sum();
    let partial_uqs = PARTIAL_UNIQUE_INDEXES.len();
    (tables, fks, uqs, partial_uqs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictionary_matches_approved_30_64_13_2_counts() {
        let (tables, fks, uqs, partial_uqs) = counts();
        assert_eq!(tables, 30, "expected exactly 30 application tables");
        assert_eq!(fks, 64, "expected exactly 64 declared foreign keys");
        assert_eq!(uqs, 13, "expected exactly 13 additional unique constraints");
        assert_eq!(partial_uqs, 2, "expected exactly 2 partial unique indexes");
    }

    #[test]
    fn only_content_chunks_cascades_delete() {
        for t in TABLES {
            for f in t.fks {
                if t.name == "content_chunks" && f.ref_table == "contents" {
                    assert!(f.cascade_delete);
                } else {
                    assert!(
                        !f.cascade_delete,
                        "unexpected CASCADE on {}.{} -> {}",
                        t.name,
                        f.cols.join(","),
                        f.ref_table
                    );
                }
            }
        }
    }

    #[cfg(feature = "storage-sqlite")]
    #[test]
    fn sqlite_fresh_schema_introspects_and_enforces_fks_and_partial_indexes() {
        let conn = rusqlite::Connection::open_in_memory().expect("open");
        conn.pragma_update(None, "foreign_keys", "ON")
            .expect("fk on");
        let ddl = render_ddl(Engine::Sqlite);
        conn.execute_batch(&ddl).expect("execute 30-table DDL");

        let table_count: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
                [],
                |r| r.get(0),
            )
            .expect("count tables");
        assert_eq!(table_count, 30);

        let mut total_fks = 0i64;
        for t in TABLES {
            let fk_rows: i64 = conn
                .query_row(
                    &format!(
                        "SELECT count(DISTINCT id) FROM pragma_foreign_key_list('{}')",
                        t.name
                    ),
                    [],
                    |r| r.get(0),
                )
                .expect("fk list");
            assert_eq!(fk_rows as usize, t.fks.len(), "fk mismatch on {}", t.name);
            total_fks += fk_rows;
        }
        assert_eq!(total_fks, 64);

        // Verify cross-owner FK rejection: owner alice session cannot reference bob's content.
        conn.execute(
            "INSERT INTO owners(owner, rev, library_bytes) VALUES ('alice',0,0),('bob',0,0)",
            [],
        )
        .expect("owners");
        let digest = [0xabu8; 32];
        conn.execute(
            "INSERT INTO contents(owner, scope, digest, length, inline_bytes, chunk_count) VALUES ('bob','s1',?1,3,X'00010203',0)",
            [digest.as_slice()],
        )
        .expect("bob content");
        let cross_owner = conn.execute(
            "INSERT INTO sessions(owner, sid, root, state, rev, archived, title, settings, created, updated) VALUES ('alice','s1','s1','ready',1,0,'t',?1,1,1)",
            [digest.as_slice()],
        );
        assert!(cross_owner.is_err(), "cross-owner FK must fail");

        // Verify nullable owner-only operation branch & partial unique index.
        conn.execute(
            "INSERT INTO operations(owner, sid, op, subject, method, input, phase, rev, created, updated, target_kind) VALUES ('alice', NULL, 'op-1', 'cfg:x', 'config.set', ?1, 'succeeded', 1, 1, 1, 'configuration')",
            [digest.as_slice()],
        )
        .expect("owner-only op");
        let bad_owner_op = conn.execute(
            "INSERT INTO operations(owner, sid, op, subject, method, input, phase, rev, created, updated, target_kind) VALUES ('alice', NULL, 'op-2', NULL, 'config.set', ?1, 'succeeded', 1, 1, 1, 'configuration')",
            [digest.as_slice()],
        );
        assert!(
            bad_owner_op.is_err(),
            "owner-only op without subject must fail CHECK"
        );

        // Partial unique index on client_catalogs.configured
        conn.execute(
            "INSERT INTO sessions(owner, sid, root, state, rev, archived, title, created, updated) VALUES ('alice','s1','s1','creating',1,0,'t',1,1)",
            [],
        )
        .expect("alice session");
        let def1 = [0x01u8; 32];
        let def2 = [0x02u8; 32];
        conn.execute(
            "INSERT INTO contents(owner, scope, digest, length, inline_bytes, chunk_count) VALUES ('alice','s1',?1,1,X'0001',0),('alice','s1',?2,1,X'0002',0)",
            [def1.as_slice(), def2.as_slice()],
        )
        .expect("defs");
        conn.execute(
            "INSERT INTO client_catalogs(owner,sid,epoch,digest,definitions,configured,staged) VALUES ('alice','s1',1,?1,?1,1,0)",
            [def1.as_slice()],
        )
        .expect("first configured");
        let dup_cfg = conn.execute(
            "INSERT INTO client_catalogs(owner,sid,epoch,digest,definitions,configured,staged) VALUES ('alice','s1',1,?1,?1,1,0)",
            [def2.as_slice()],
        );
        assert!(
            dup_cfg.is_err(),
            "second configured catalog must violate partial unique index"
        );
    }
}
