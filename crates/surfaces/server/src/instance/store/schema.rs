use super::{InstanceStore, ManagedPaths, database, filesystem, recovery, uuid_from_blob};
use crate::config::ConfigError;
use microcrab_app_bootstrap::fs::sync_dir;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::{collections::BTreeSet, fs, io::Read, path::Path};
use uuid::Uuid;

const APPLICATION: i64 = 0x4d43494e; // MCIN
pub(crate) const SCHEMA_VERSION: i64 = 8;
const V1_SCHEMA_VERSION: i64 = 1;
const V2_SCHEMA_VERSION: i64 = 2;
const V3_SCHEMA_VERSION: i64 = 3;
const V4_SCHEMA_VERSION: i64 = 4;
const V5_SCHEMA_VERSION: i64 = 5;
const V6_SCHEMA_VERSION: i64 = 6;
const V7_SCHEMA_VERSION: i64 = 7;
const REQUIRED_TRIGGERS: [&str; 3] = [
    "installation_transition",
    "installation_singleton",
    "installation_retain",
];
fn schema() -> String {
    format!(
        include_str!("../schema.sql"),
        valid = include_str!("../valid.sql").trim()
    )
}
const BINDING_SCHEMA: &str = include_str!("../binding_schema.sql");
const LOCAL_ACCOUNT_SCHEMA: &str = include_str!("../local_account_schema.sql");
const OIDC_POLICY_SCHEMA: &str = include_str!("../oidc_policy_schema.sql");
const SETUP_SCHEMA: &str = include_str!("../setup_schema.sql");
const OPS_SCHEMA: &str = include_str!("../ops_schema.sql");
const AGENTS_SCHEMA: &str = include_str!("../agents_schema.sql");
const LIMITS_SCHEMA: &str = include_str!("../limits_schema.sql");
const TRANSITION: &str = include_str!("../update.sql");

const SINGLETON: &str = "CREATE TRIGGER installation_singleton BEFORE INSERT ON installation
    WHEN EXISTS(SELECT 1 FROM installation)
    BEGIN SELECT RAISE(ABORT, 'installation already exists'); END";
const RETAIN: &str = "CREATE TRIGGER installation_retain BEFORE DELETE ON installation
    BEGIN SELECT RAISE(ABORT, 'installation cannot be removed'); END";

pub(super) const RUNTIME_ENTRIES: [&str; 16] = [
    "logs",
    "aot-cache",
    "browser-sessions.wal",
    "keys",
    "blobs",
    "agents",
    "plugins",
    "projects.json",
    "sessions",
    "deleted-sessions",
    "attachment-staging",
    "host-connections.json",
    "host-bins",
    "model-metadata.json",
    "conversation-flavors",
    "ssh",
];
pub(super) const INSTANCE_WAL_SIDECARS: [&str; 2] = ["instance.sqlite-wal", "instance.sqlite-shm"];
pub(super) const INSTANCE_JOURNAL: &str = "instance.sqlite-journal";
pub(super) const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

pub(crate) fn prepare(paths: &ManagedPaths) -> Result<&'static str, ConfigError> {
    Ok(InstanceStore::open_or_create(paths)?.phase())
}

pub(super) fn create(root: &Path, path: &Path, startup: &Path) -> Result<(), ConfigError> {
    // A crash may leave a sibling file for recovery. Never publish an empty DB
    // or initialize over a pre-existing file, including a zero-length one.
    let temp = tempfile::NamedTempFile::new_in(root).map_err(filesystem)?;
    let mut db = Connection::open_with_flags(temp.path(), OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(database)?;
    db.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL;")
        .map_err(database)?;
    let tx = db.transaction().map_err(database)?;
    tx.pragma_update(None, "application_id", APPLICATION)
        .map_err(database)?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)
        .map_err(database)?;
    tx.execute_batch(&schema()).map_err(database)?;
    tx.execute_batch(TRANSITION).map_err(database)?;
    tx.execute_batch(SINGLETON).map_err(database)?;
    tx.execute_batch(RETAIN).map_err(database)?;
    tx.execute_batch(BINDING_SCHEMA).map_err(database)?;
    tx.execute_batch(LOCAL_ACCOUNT_SCHEMA).map_err(database)?;
    tx.execute_batch(OIDC_POLICY_SCHEMA).map_err(database)?;
    tx.execute_batch(SETUP_SCHEMA).map_err(database)?;
    tx.execute_batch(OPS_SCHEMA).map_err(database)?;
    tx.execute_batch(AGENTS_SCHEMA).map_err(database)?;
    tx.execute_batch(LIMITS_SCHEMA).map_err(database)?;
    tx.execute(
        "INSERT INTO installation(singleton, installation_id, startup, revision, phase)
         VALUES(1, ?1, ?2, 0, 'draft')",
        params![
            Uuid::new_v4().as_bytes(),
            startup.as_os_str().as_encoded_bytes()
        ],
    )
    .map_err(database)?;
    tx.commit().map_err(database)?;
    db.close().map_err(|(_, e)| database(e))?;
    temp.as_file().sync_all().map_err(filesystem)?;
    temp.persist_noclobber(path)
        .map_err(|e| filesystem(e.error))?;
    sync_dir(root).map_err(filesystem)
}

fn verify_triggers(db: &Connection) -> Result<(), ConfigError> {
    let mut stmt = db
        .prepare("SELECT name FROM sqlite_master WHERE type='trigger'")
        .map_err(database)?;
    let existing: BTreeSet<String> = stmt
        .query_map([], |row| row.get(0))
        .map_err(database)?
        .collect::<Result<_, _>>()
        .map_err(database)?;
    for required in REQUIRED_TRIGGERS {
        if !existing.contains(required) {
            return Err(recovery("missing_instance_trigger"));
        }
    }
    Ok(())
}

pub(super) fn inspect_or_migrate(
    path: &Path,
    startup: &Path,
    has_instance_journal: bool,
) -> Result<(&'static str, Uuid), ConfigError> {
    // Reject anything except SQLite's rollback-journal read/write format before opening.
    let mut header = [0; 20];
    fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .map_err(|e| {
            ConfigError::with_cause(
                "instance_recovery",
                "unreadable_header",
                &filesystem(e).cause,
            )
        })?;
    if &header[..16] != b"SQLite format 3\0" || header[18..20] != [1, 1] {
        return Err(recovery("unsupported_instance_format"));
    }

    // If a rollback journal is present under the exclusive .server.lock, open RW once
    // so SQLite cleanly rolls back the interrupted transaction before inspection.
    if has_instance_journal {
        let recover = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(database)?;
        recover.busy_timeout(BUSY_TIMEOUT).map_err(database)?;
        recover
            .execute_batch(
                "PRAGMA trusted_schema=OFF; PRAGMA journal_mode=DELETE; BEGIN IMMEDIATE; ROLLBACK;",
            )
            .map_err(database)?;
        let integrity: String = recover
            .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
            .map_err(database)?;
        recover.close().map_err(|(_, e)| database(e))?;
        if integrity != "ok" {
            return Err(recovery("instance_integrity_failure"));
        }
        // A zero-byte leftover journal is ignored by SQLite rollback; clean it once
        // quick_check succeeds under the exclusive .server.lock.
        let journal = path.with_file_name(INSTANCE_JOURNAL);
        if fs::symlink_metadata(&journal)
            .map(|m| m.is_file() && m.len() == 0)
            .unwrap_or(false)
        {
            fs::remove_file(&journal).map_err(filesystem)?;
        }
    }

    let mut db =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(database)?;
    db.busy_timeout(BUSY_TIMEOUT).map_err(database)?;
    db.execute_batch("PRAGMA trusted_schema=OFF;")
        .map_err(database)?;
    let app_id: i64 = db
        .query_row("PRAGMA application_id", [], |r| r.get(0))
        .map_err(database)?;
    if app_id != APPLICATION {
        return Err(recovery("unrecognized_instance_database"));
    }
    let integrity: String = db
        .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
        .map_err(database)?;
    if integrity != "ok" {
        return Err(recovery("instance_integrity_failure"));
    }
    let version: i64 = db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(database)?;
    match version {
        SCHEMA_VERSION => (),
        V1_SCHEMA_VERSION | V2_SCHEMA_VERSION | V3_SCHEMA_VERSION | V4_SCHEMA_VERSION
        | V5_SCHEMA_VERSION | V6_SCHEMA_VERSION | V7_SCHEMA_VERSION => {
            // Validate core invariants before performing locked stepwise migration to v8.
            verify_triggers(&db)?;
            if version >= V2_SCHEMA_VERSION {
                verify_binding_objects(&db)?;
            }
            if version >= V3_SCHEMA_VERSION {
                verify_local_account_objects(&db)?;
            }
            if version >= V4_SCHEMA_VERSION {
                verify_oidc_policy_objects(&db)?;
            }
            if version >= V5_SCHEMA_VERSION {
                verify_setup_objects(&db)?;
            }
            if version >= V6_SCHEMA_VERSION {
                verify_ops_objects(&db)?;
            }
            if version >= V7_SCHEMA_VERSION {
                verify_agents_objects(&db)?;
            }
            validate_installation_row(&db, startup)?;
            db.close().map_err(|(_, e)| database(e))?;

            let mut rw = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
                .map_err(database)?;
            rw.busy_timeout(BUSY_TIMEOUT).map_err(database)?;
            rw.execute_batch(
                "PRAGMA trusted_schema=OFF; PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL;",
            )
            .map_err(database)?;
            let tx = rw
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(database)?;
            let current: i64 = tx
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .map_err(database)?;
            if current != version {
                return Err(recovery("unsupported_instance_schema"));
            }
            if current == V1_SCHEMA_VERSION {
                tx.execute_batch(BINDING_SCHEMA).map_err(database)?;
            }
            if current <= V2_SCHEMA_VERSION {
                tx.execute_batch(LOCAL_ACCOUNT_SCHEMA).map_err(database)?;
            }
            if current <= V3_SCHEMA_VERSION {
                tx.execute_batch(OIDC_POLICY_SCHEMA).map_err(database)?;
            }
            if current <= V4_SCHEMA_VERSION {
                tx.execute_batch(SETUP_SCHEMA).map_err(database)?;
            }
            if current <= V5_SCHEMA_VERSION {
                tx.execute_batch(OPS_SCHEMA).map_err(database)?;
            }
            if current <= V6_SCHEMA_VERSION {
                tx.execute_batch(AGENTS_SCHEMA).map_err(database)?;
            }
            if current <= V7_SCHEMA_VERSION {
                tx.execute_batch(LIMITS_SCHEMA).map_err(database)?;
            }
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)
                .map_err(database)?;
            tx.commit().map_err(database)?;
            rw.close().map_err(|(_, e)| database(e))?;

            db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(database)?;
            db.busy_timeout(BUSY_TIMEOUT).map_err(database)?;
            db.execute_batch("PRAGMA trusted_schema=OFF;")
                .map_err(database)?;
            let post_integrity: String = db
                .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
                .map_err(database)?;
            if post_integrity != "ok" {
                return Err(recovery("instance_integrity_failure"));
            }
        }
        n if n > SCHEMA_VERSION => return Err(recovery("newer_instance_schema")),
        _ => return Err(recovery("unsupported_instance_schema")),
    }

    verify_triggers(&db)?;
    verify_binding_objects(&db)?;
    verify_local_account_objects(&db)?;
    verify_oidc_policy_objects(&db)?;
    verify_setup_objects(&db)?;
    verify_ops_objects(&db)?;
    verify_agents_objects(&db)?;
    verify_limits_objects(&db)?;
    validate_installation_row(&db, startup)
}

fn verify_limits_objects(db: &Connection) -> Result<(), ConfigError> {
    let tables: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='instance_limits'",
            [],
            |r| r.get(0),
        )
        .map_err(database)?;
    let cols: Vec<String> = db
        .prepare("PRAGMA table_info(instance_limits)")
        .map_err(database)?
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(database)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(database)?;
    let required = [
        "singleton",
        "revision",
        "limits_json",
        "operation_id",
        "updated_at_ms",
    ];
    if tables != 1 || !required.iter().all(|c| cols.iter().any(|x| x == c)) {
        return Err(recovery("corrupt_instance_limits_schema"));
    }
    Ok(())
}

fn verify_agents_objects(db: &Connection) -> Result<(), ConfigError> {
    let tables: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='shared_agents'",
            [],
            |r| r.get(0),
        )
        .map_err(database)?;
    let has_idx: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='index' AND tbl_name='shared_agents' AND name='ix_shared_agents_single_default'",
            [],
            |r| r.get(0),
        )
        .map_err(database)?;
    let cols: Vec<String> = db
        .prepare("PRAGMA table_info(shared_agents)")
        .map_err(database)?
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(database)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(database)?;
    let required = [
        "agent_id",
        "revision",
        "status",
        "is_default",
        "sha256",
        "blob_path",
        "source_kind",
        "display_name",
        "abi_version",
        "declared_imports_json",
        "modes_json",
        "operation_id",
        "updated_at_ms",
    ];
    if tables != 1 || has_idx != 1 || !required.iter().all(|n| cols.iter().any(|c| c == n)) {
        return Err(recovery("unexpected_instance_schema"));
    }
    Ok(())
}

fn verify_ops_objects(db: &Connection) -> Result<(), ConfigError> {
    let tables: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='instance_change_receipts'",
            [],
            |r| r.get(0),
        )
        .map_err(database)?;
    let has_idx: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='index' AND tbl_name='instance_change_receipts' AND name='ix_instance_change_receipts_op'",
            [],
            |r| r.get(0),
        )
        .map_err(database)?;
    let cols: Vec<String> = db
        .prepare("PRAGMA table_info(instance_change_receipts)")
        .map_err(database)?
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(database)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(database)?;
    let required = [
        "seq",
        "operation_id",
        "action",
        "object_label",
        "actor_ref",
        "outcome",
        "revision",
        "payload_hash",
        "created_at_ms",
    ];
    let all_present = required.iter().all(|name| cols.iter().any(|c| c == name));
    if tables != 1 || has_idx != 1 || !all_present {
        return Err(recovery("unexpected_instance_schema"));
    }
    Ok(())
}

fn verify_setup_objects(db: &Connection) -> Result<(), ConfigError> {
    let tables: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('instance_settings', 'instance_secrets', 'shared_providers', 'setup_draft', 'setup_operations')",
            [],
            |r| r.get(0),
        )
        .map_err(database)?;
    let has_default_idx: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='index' AND name='ix_shared_providers_single_default'",
            [],
            |r| r.get(0),
        )
        .map_err(database)?;
    if tables != 5 || has_default_idx != 1 {
        return Err(recovery("unexpected_instance_schema"));
    }
    Ok(())
}

fn verify_oidc_policy_objects(db: &Connection) -> Result<(), ConfigError> {
    let tables: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('oidc_group_policy', 'oidc_login_grants', 'oidc_policy_test_evidence')",
            [],
            |r| r.get(0),
        )
        .map_err(database)?;
    let has_policy_active_index: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='index' AND tbl_name='oidc_group_policy' AND name='ix_oidc_group_policy_single_active'",
            [],
            |r| r.get(0),
        )
        .map_err(database)?;
    let has_grants_owner_index: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='index' AND tbl_name='oidc_login_grants' AND name='ix_oidc_login_grants_owner'",
            [],
            |r| r.get(0),
        )
        .map_err(database)?;
    let has_base_policy_revision: bool = db
        .prepare("PRAGMA table_info(oidc_policy_test_evidence)")
        .map_err(database)?
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(database)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(database)?
        .iter()
        .any(|col| col == "base_policy_revision");
    if tables != 3
        || has_policy_active_index != 1
        || has_grants_owner_index != 1
        || !has_base_policy_revision
    {
        return Err(recovery("unexpected_instance_schema"));
    }
    Ok(())
}

fn verify_binding_objects(db: &Connection) -> Result<(), ConfigError> {
    let has_binding_table: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='storage_binding'",
            [],
            |row| row.get(0),
        )
        .map_err(database)?;
    let has_single_active_index: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='index' AND tbl_name='storage_binding' AND name='ix_storage_binding_single_active'",
            [],
            |row| row.get(0),
        )
        .map_err(database)?;
    if has_binding_table != 1 || has_single_active_index != 1 {
        return Err(recovery("unexpected_instance_schema"));
    }
    Ok(())
}

fn verify_local_account_objects(db: &Connection) -> Result<(), ConfigError> {
    let has_account_table: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='local_account'",
            [],
            |row| row.get(0),
        )
        .map_err(database)?;
    let has_grants_table: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='local_browser_grants'",
            [],
            |row| row.get(0),
        )
        .map_err(database)?;
    let has_grants_index: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='index' AND tbl_name='local_browser_grants' AND name='ix_local_browser_grants_owner'",
            [],
            |row| row.get(0),
        )
        .map_err(database)?;
    if has_account_table != 1 || has_grants_table != 1 || has_grants_index != 1 {
        return Err(recovery("unexpected_instance_schema"));
    }
    Ok(())
}

fn validate_installation_row(
    db: &Connection,
    startup: &Path,
) -> Result<(&'static str, Uuid), ConfigError> {
    // Some platform SQLite builds do not evaluate CHECK constraints during
    // quick_check. Reuse the exact write predicate before trusting the phase.
    let count: i64 = db
        .query_row("SELECT count(*) FROM installation", [], |r| r.get(0))
        .map_err(database)?;
    let valid: i64 = db
        .query_row(
            concat!(
                "SELECT count(*) FROM installation WHERE ",
                include_str!("../valid.sql")
            ),
            [],
            |r| r.get(0),
        )
        .map_err(database)?;
    if count != 1 || valid != 1 {
        return Err(recovery("inconsistent_instance_record"));
    }
    let (id_bytes, namespace, phase, authority_kind, authority_id): (
        Vec<u8>,
        Vec<u8>,
        String,
        Option<String>,
        Option<Vec<u8>>,
    ) = db
        .query_row(
            "SELECT installation_id, startup, phase, authority_kind, authority_id FROM installation WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .map_err(database)?;
    let installation_id = uuid_from_blob(&id_bytes)?;
    if namespace != startup.as_os_str().as_encoded_bytes() {
        return Err(recovery("startup_namespace_changed"));
    }
    let has_local_account_table: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='local_account'",
            [],
            |r| r.get(0),
        )
        .map_err(database)?;
    if has_local_account_table == 1 {
        let local_row: Option<(Vec<u8>, String)> = db
            .query_row(
                "SELECT installation_id, subject FROM local_account WHERE singleton=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(database)?;
        match (
            authority_kind.as_deref(),
            authority_id.as_deref(),
            local_row,
        ) {
            (Some("local"), Some(auth_id), Some((acct_inst, subject))) => {
                if uuid_from_blob(&acct_inst)? != installation_id {
                    return Err(recovery("inconsistent_instance_record"));
                }
                let expected = uuid_from_blob(auth_id)?;
                if Uuid::parse_str(&subject).ok() != Some(expected) {
                    return Err(recovery("inconsistent_instance_record"));
                }
            }
            (Some("local"), _, None) => {
                return Err(recovery("inconsistent_instance_record"));
            }
            (_, _, Some(_)) => {
                return Err(recovery("inconsistent_instance_record"));
            }
            _ => (),
        }
    }
    let has_oidc_policy_table: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='oidc_group_policy'",
            [],
            |r| r.get(0),
        )
        .map_err(database)?;
    if has_oidc_policy_table == 1 {
        let total_policies: i64 = db
            .query_row("SELECT count(*) FROM oidc_group_policy", [], |r| r.get(0))
            .map_err(database)?;
        let active_policy_inst: Option<Vec<u8>> = db
            .query_row(
                "SELECT installation_id FROM oidc_group_policy WHERE status='active'",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(database)?;
        match (
            authority_kind.as_deref(),
            total_policies,
            active_policy_inst,
        ) {
            (Some("oidc"), n, Some(pol_inst)) if n >= 1 => {
                if uuid_from_blob(&pol_inst)? != installation_id {
                    return Err(recovery("inconsistent_instance_record"));
                }
            }
            (Some("oidc"), _, None) => {
                return Err(recovery("inconsistent_instance_record"));
            }
            (_, n, _) if n > 0 => {
                return Err(recovery("inconsistent_instance_record"));
            }
            _ => (),
        }
    }
    let phase = match phase.as_str() {
        "draft" => "draft",
        "configuring" => "configuring",
        "applying" => "applying",
        "ready" => "ready",
        _ => return Err(recovery("unrecognized_phase")),
    };
    Ok((phase, installation_id))
}
