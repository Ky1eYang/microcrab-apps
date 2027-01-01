use super::auth::{ActingAdmin, verify_acting_admin_in_tx};
use super::ops::{check_receipt_replay_in_tx, insert_receipt_in_tx};
use super::{InstanceStore, database};
use crate::config::ConfigError;
use rusqlite::{OptionalExtension, params};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SharedAgentRecord {
    pub agent_id: String,
    pub revision: i64,
    pub status: String,
    pub is_default: bool,
    pub sha256: String,
    pub blob_path: String,
    pub source_kind: String,
    pub display_name: String,
    pub abi_version: Option<String>,
    pub declared_imports_json: String,
    pub modes_json: String,
    pub operation_id: Uuid,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SharedProviderRecord {
    pub provider_id: String,
    pub revision: i64,
    pub status: String,
    pub is_default: bool,
    pub config_json: String,
    pub api_key_secret_ref: Option<String>,
    pub operation_id: Uuid,
    pub updated_at_ms: i64,
}

fn demote_other_default_agent_in_tx(
    tx: &rusqlite::Transaction<'_>,
    target_agent_id: &str,
    operation_id: Uuid,
    now_ms: i64,
) -> Result<(), ConfigError> {
    let former: Option<SharedAgentRecord> = tx
        .query_row(
            "SELECT agent_id, revision, status, is_default, sha256, blob_path, source_kind,
                    display_name, abi_version, declared_imports_json, modes_json, operation_id, updated_at_ms
             FROM shared_agents WHERE status = 'active' AND is_default = 1 AND agent_id != ?1 LIMIT 1",
            params![target_agent_id],
            read_shared_agent_row,
        )
        .optional()
        .map_err(database)?;
    let Some(former) = former else {
        return Ok(());
    };
    let next_rev: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(revision), 0) + 1 FROM shared_agents WHERE agent_id = ?1",
            params![former.agent_id],
            |r| r.get(0),
        )
        .map_err(database)?;
    tx.execute(
        "UPDATE shared_agents SET status = 'superseded', is_default = 0, updated_at_ms = ?1
         WHERE agent_id = ?2 AND revision = ?3",
        params![now_ms, former.agent_id, former.revision],
    )
    .map_err(database)?;
    tx.execute(
        "INSERT INTO shared_agents(
            agent_id, revision, status, is_default, sha256, blob_path, source_kind,
            display_name, abi_version, declared_imports_json, modes_json, operation_id, updated_at_ms
         ) VALUES (?1, ?2, 'active', 0, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            former.agent_id,
            next_rev,
            former.sha256,
            former.blob_path,
            former.source_kind,
            former.display_name,
            former.abi_version,
            former.declared_imports_json,
            former.modes_json,
            operation_id.as_bytes(),
            now_ms,
        ],
    )
    .map_err(database)?;
    Ok(())
}

fn demote_other_default_provider_in_tx(
    tx: &rusqlite::Transaction<'_>,
    target_provider_id: &str,
    operation_id: Uuid,
    now_ms: i64,
) -> Result<(), ConfigError> {
    let former: Option<SharedProviderRecord> = tx
        .query_row(
            "SELECT provider_id, revision, status, is_default, config_json, api_key_secret_ref, operation_id, updated_at_ms
             FROM shared_providers WHERE status = 'active' AND is_default = 1 AND provider_id != ?1 LIMIT 1",
            params![target_provider_id],
            read_shared_provider_row,
        )
        .optional()
        .map_err(database)?;
    let Some(former) = former else {
        return Ok(());
    };
    let next_rev: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(revision), 0) + 1 FROM shared_providers WHERE provider_id = ?1",
            params![former.provider_id],
            |r| r.get(0),
        )
        .map_err(database)?;
    tx.execute(
        "UPDATE shared_providers SET status = 'superseded', is_default = 0, updated_at_ms = ?1
         WHERE provider_id = ?2 AND revision = ?3",
        params![now_ms, former.provider_id, former.revision],
    )
    .map_err(database)?;
    tx.execute(
        "INSERT INTO shared_providers(
            provider_id, revision, status, is_default, config_json, api_key_secret_ref, operation_id, updated_at_ms
         ) VALUES (?1, ?2, 'active', 0, ?3, ?4, ?5, ?6)",
        params![
            former.provider_id,
            next_rev,
            former.config_json,
            former.api_key_secret_ref,
            operation_id.as_bytes(),
            now_ms,
        ],
    )
    .map_err(database)?;
    Ok(())
}

fn read_shared_agent_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SharedAgentRecord> {
    Ok(SharedAgentRecord {
        agent_id: r.get(0)?,
        revision: r.get(1)?,
        status: r.get(2)?,
        is_default: r.get::<_, i64>(3)? == 1,
        sha256: r.get(4)?,
        blob_path: r.get(5)?,
        source_kind: r.get(6)?,
        display_name: r.get(7)?,
        abi_version: r.get(8)?,
        declared_imports_json: r.get(9)?,
        modes_json: r.get(10)?,
        operation_id: Uuid::from_bytes(r.get::<_, [u8; 16]>(11)?),
        updated_at_ms: r.get(12)?,
    })
}

fn read_shared_provider_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SharedProviderRecord> {
    Ok(SharedProviderRecord {
        provider_id: r.get(0)?,
        revision: r.get(1)?,
        status: r.get(2)?,
        is_default: r.get::<_, i64>(3)? == 1,
        config_json: r.get(4)?,
        api_key_secret_ref: r.get(5)?,
        operation_id: Uuid::from_bytes(r.get::<_, [u8; 16]>(6)?),
        updated_at_ms: r.get(7)?,
    })
}

impl InstanceStore {
    pub(crate) fn list_shared_agents(&self) -> Result<Vec<SharedAgentRecord>, ConfigError> {
        let db = self.open_ro()?;
        let mut stmt = db
            .prepare(
                "SELECT agent_id, revision, status, is_default, sha256, blob_path, source_kind,
                        display_name, abi_version, declared_imports_json, modes_json, operation_id, updated_at_ms
                 FROM shared_agents WHERE status IN ('active', 'retired')
                 ORDER BY is_default DESC, status ASC, agent_id ASC, revision DESC",
            )
            .map_err(database)?;
        let rows = stmt
            .query_map([], read_shared_agent_row)
            .map_err(database)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(database)?;
        Ok(rows)
    }

    /// Return all non-superseded shared agents plus every historical digest row so
    /// pinned Sessions continue reopening after replacements or retirements.
    pub(crate) fn list_all_shared_agent_revisions(
        &self,
    ) -> Result<Vec<SharedAgentRecord>, ConfigError> {
        let db = self.open_ro()?;
        let mut stmt = db
            .prepare(
                "SELECT agent_id, revision, status, is_default, sha256, blob_path, source_kind,
                        display_name, abi_version, declared_imports_json, modes_json, operation_id, updated_at_ms
                 FROM shared_agents
                 ORDER BY CASE status WHEN 'active' THEN 0 WHEN 'retired' THEN 1 ELSE 2 END,
                          is_default DESC, agent_id ASC, revision DESC",
            )
            .map_err(database)?;
        let rows = stmt
            .query_map([], read_shared_agent_row)
            .map_err(database)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(database)?;
        Ok(rows)
    }

    pub(crate) fn get_latest_shared_agent(
        &self,
        agent_id: &str,
    ) -> Result<Option<SharedAgentRecord>, ConfigError> {
        let db = self.open_ro()?;
        db.query_row(
            "SELECT agent_id, revision, status, is_default, sha256, blob_path, source_kind,
                    display_name, abi_version, declared_imports_json, modes_json, operation_id, updated_at_ms
             FROM shared_agents WHERE agent_id = ?1
             ORDER BY revision DESC LIMIT 1",
            params![agent_id],
            read_shared_agent_row,
        )
        .optional()
        .map_err(database)
    }

    /// Insert an image-seed Agent ONLY if no revision already exists for `agent_id`.
    /// Never overwrites an existing managed choice across image/seed-directory updates.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn register_seed_agent_if_absent(
        &self,
        agent_id: &str,
        sha256: &str,
        blob_path: &str,
        display_name: &str,
        abi_version: Option<&str>,
        declared_imports_json: &str,
        modes_json: &str,
        make_default_if_empty: bool,
        now_ms: i64,
    ) -> Result<bool, ConfigError> {
        let mut db = self.open_rw()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database)?;
        let existing: i64 = tx
            .query_row(
                "SELECT count(*) FROM shared_agents WHERE agent_id = ?1",
                params![agent_id],
                |r| r.get(0),
            )
            .map_err(database)?;
        if existing > 0 {
            return Ok(false);
        }
        let has_default: i64 = tx
            .query_row(
                "SELECT count(*) FROM shared_agents WHERE status = 'active' AND is_default = 1",
                [],
                |r| r.get(0),
            )
            .map_err(database)?;
        let is_default = make_default_if_empty && has_default == 0;
        let op_id = Uuid::new_v4();
        tx.execute(
            "INSERT INTO shared_agents(
                agent_id, revision, status, is_default, sha256, blob_path, source_kind,
                display_name, abi_version, declared_imports_json, modes_json, operation_id, updated_at_ms
             ) VALUES (?1, 1, 'active', ?2, ?3, ?4, 'seed', ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                agent_id,
                i64::from(is_default),
                sha256,
                blob_path,
                display_name,
                abi_version,
                declared_imports_json,
                modes_json,
                op_id.as_bytes(),
                now_ms,
            ],
        )
        .map_err(database)?;
        tx.commit().map_err(database)?;
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn upsert_shared_agent(
        &self,
        operation_id: Uuid,
        agent_id: &str,
        expected_revision: i64,
        replace_existing: bool,
        is_default: bool,
        allow_clear_default: bool,
        sha256: &str,
        blob_path: &str,
        display_name: &str,
        abi_version: Option<&str>,
        declared_imports_json: &str,
        modes_json: &str,
        actor: &ActingAdmin,
        payload_hash: &str,
        now_ms: i64,
    ) -> Result<SharedAgentRecord, ConfigError> {
        if operation_id.is_nil()
            || actor.grant_id.is_nil()
            || agent_id.trim().is_empty()
            || sha256.len() != 64
            || expected_revision < 0
            || now_ms < 0
        {
            return Err(ConfigError::new("agent", "invalid_setup_input"));
        }
        let mut db = self.open_rw()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database)?;
        verify_acting_admin_in_tx(
            &tx,
            self.installation_id,
            actor.grant_id,
            &actor.owner,
            &actor.subject,
        )?;
        let current: Option<SharedAgentRecord> = tx
            .query_row(
                "SELECT agent_id, revision, status, is_default, sha256, blob_path, source_kind,
                        display_name, abi_version, declared_imports_json, modes_json, operation_id, updated_at_ms
                 FROM shared_agents WHERE agent_id = ?1 ORDER BY revision DESC LIMIT 1",
                params![agent_id],
                read_shared_agent_row,
            )
            .optional()
            .map_err(database)?;
        if check_receipt_replay_in_tx(&tx, operation_id, "agent.upload", payload_hash)? {
            return current.ok_or_else(|| ConfigError::new("agent", "agent_not_found"));
        }
        match (&current, expected_revision, replace_existing) {
            (None, 0, _) => {}
            (None, _, _) => return Err(ConfigError::new("agent", "agent_not_found")),
            (Some(_), 0, false) => {
                return Err(ConfigError::new("agent", "agent_already_exists"));
            }
            (Some(c), rev, _) if rev != c.revision => {
                return Err(ConfigError::new("agent", "stale_agent_revision"));
            }
            (Some(_), rev, false) if rev > 0 => {
                return Err(ConfigError::new("agent", "replace_confirmation_required"));
            }
            _ => {}
        }
        if let Some(prev) = &current
            && prev.is_default
            && !is_default
            && !allow_clear_default
        {
            return Err(ConfigError::new("agent", "default_agent_active"));
        }
        let next_rev = current.as_ref().map(|c| c.revision + 1).unwrap_or(1);
        if let Some(prev) = &current {
            tx.execute(
                "UPDATE shared_agents SET status = 'superseded', is_default = 0, updated_at_ms = ?1
                 WHERE agent_id = ?2 AND revision = ?3",
                params![now_ms, agent_id, prev.revision],
            )
            .map_err(database)?;
        }
        if is_default {
            demote_other_default_agent_in_tx(&tx, agent_id, operation_id, now_ms)?;
        }
        tx.execute(
            "INSERT INTO shared_agents(
                agent_id, revision, status, is_default, sha256, blob_path, source_kind,
                display_name, abi_version, declared_imports_json, modes_json, operation_id, updated_at_ms
             ) VALUES (?1, ?2, 'active', ?3, ?4, ?5, 'upload', ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                agent_id,
                next_rev,
                i64::from(is_default),
                sha256,
                blob_path,
                display_name,
                abi_version,
                declared_imports_json,
                modes_json,
                operation_id.as_bytes(),
                now_ms,
            ],
        )
        .map_err(database)?;
        insert_receipt_in_tx(
            &tx,
            operation_id,
            "agent.upload",
            &format!("agent:{agent_id}"),
            &actor.actor_ref,
            "succeeded",
            next_rev,
            payload_hash,
            now_ms,
        )?;
        tx.commit().map_err(database)?;
        Ok(SharedAgentRecord {
            agent_id: agent_id.to_owned(),
            revision: next_rev,
            status: "active".into(),
            is_default,
            sha256: sha256.to_owned(),
            blob_path: blob_path.to_owned(),
            source_kind: "upload".into(),
            display_name: display_name.to_owned(),
            abi_version: abi_version.map(str::to_owned),
            declared_imports_json: declared_imports_json.to_owned(),
            modes_json: modes_json.to_owned(),
            operation_id,
            updated_at_ms: now_ms,
        })
    }

    pub(crate) fn set_default_shared_agent(
        &self,
        operation_id: Uuid,
        agent_id: &str,
        expected_revision: i64,
        actor: &ActingAdmin,
        payload_hash: &str,
        now_ms: i64,
    ) -> Result<SharedAgentRecord, ConfigError> {
        if operation_id.is_nil() || actor.grant_id.is_nil() || expected_revision < 1 || now_ms < 0 {
            return Err(ConfigError::new("agent", "invalid_setup_input"));
        }
        let mut db = self.open_rw()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database)?;
        verify_acting_admin_in_tx(
            &tx,
            self.installation_id,
            actor.grant_id,
            &actor.owner,
            &actor.subject,
        )?;
        let current = tx
            .query_row(
                "SELECT agent_id, revision, status, is_default, sha256, blob_path, source_kind,
                        display_name, abi_version, declared_imports_json, modes_json, operation_id, updated_at_ms
                 FROM shared_agents WHERE agent_id = ?1 ORDER BY revision DESC LIMIT 1",
                params![agent_id],
                read_shared_agent_row,
            )
            .optional()
            .map_err(database)?
            .ok_or_else(|| ConfigError::new("agent", "agent_not_found"))?;
        if check_receipt_replay_in_tx(&tx, operation_id, "agent.set_default", payload_hash)? {
            return Ok(current);
        }
        if current.revision != expected_revision {
            return Err(ConfigError::new("agent", "stale_agent_revision"));
        }
        if current.status != "active" {
            return Err(ConfigError::new("agent", "agent_not_active"));
        }
        let next_rev = current.revision + 1;
        tx.execute(
            "UPDATE shared_agents SET status = 'superseded', is_default = 0, updated_at_ms = ?1
             WHERE agent_id = ?2 AND revision = ?3",
            params![now_ms, agent_id, current.revision],
        )
        .map_err(database)?;
        demote_other_default_agent_in_tx(&tx, agent_id, operation_id, now_ms)?;
        tx.execute(
            "INSERT INTO shared_agents(
                agent_id, revision, status, is_default, sha256, blob_path, source_kind,
                display_name, abi_version, declared_imports_json, modes_json, operation_id, updated_at_ms
             ) VALUES (?1, ?2, 'active', 1, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                agent_id,
                next_rev,
                current.sha256,
                current.blob_path,
                current.source_kind,
                current.display_name,
                current.abi_version,
                current.declared_imports_json,
                current.modes_json,
                operation_id.as_bytes(),
                now_ms,
            ],
        )
        .map_err(database)?;
        insert_receipt_in_tx(
            &tx,
            operation_id,
            "agent.set_default",
            &format!("agent:{agent_id}"),
            &actor.actor_ref,
            "succeeded",
            next_rev,
            payload_hash,
            now_ms,
        )?;
        tx.commit().map_err(database)?;
        Ok(SharedAgentRecord {
            revision: next_rev,
            is_default: true,
            operation_id,
            updated_at_ms: now_ms,
            ..current
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_shared_agent_status(
        &self,
        operation_id: Uuid,
        agent_id: &str,
        expected_revision: i64,
        target_status: &str,
        allow_clear_default: bool,
        actor: &ActingAdmin,
        payload_hash: &str,
        now_ms: i64,
    ) -> Result<SharedAgentRecord, ConfigError> {
        let action = match target_status {
            "retired" => "agent.retire",
            "active" => "agent.restore",
            _ => return Err(ConfigError::new("agent", "invalid_setup_input")),
        };
        if operation_id.is_nil() || actor.grant_id.is_nil() || expected_revision < 1 || now_ms < 0 {
            return Err(ConfigError::new("agent", "invalid_setup_input"));
        }
        let mut db = self.open_rw()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database)?;
        verify_acting_admin_in_tx(
            &tx,
            self.installation_id,
            actor.grant_id,
            &actor.owner,
            &actor.subject,
        )?;
        let current = tx
            .query_row(
                "SELECT agent_id, revision, status, is_default, sha256, blob_path, source_kind,
                        display_name, abi_version, declared_imports_json, modes_json, operation_id, updated_at_ms
                 FROM shared_agents WHERE agent_id = ?1 ORDER BY revision DESC LIMIT 1",
                params![agent_id],
                read_shared_agent_row,
            )
            .optional()
            .map_err(database)?
            .ok_or_else(|| ConfigError::new("agent", "agent_not_found"))?;
        if check_receipt_replay_in_tx(&tx, operation_id, action, payload_hash)? {
            return Ok(current);
        }
        if current.revision != expected_revision {
            return Err(ConfigError::new("agent", "stale_agent_revision"));
        }
        if current.status == target_status {
            return Err(ConfigError::new("agent", "agent_status_unchanged"));
        }
        if target_status == "retired" && current.is_default && !allow_clear_default {
            return Err(ConfigError::new("agent", "default_agent_active"));
        }
        let next_rev = current.revision + 1;
        tx.execute(
            "UPDATE shared_agents SET status = 'superseded', is_default = 0, updated_at_ms = ?1
             WHERE agent_id = ?2 AND revision = ?3",
            params![now_ms, agent_id, current.revision],
        )
        .map_err(database)?;
        tx.execute(
            "INSERT INTO shared_agents(
                agent_id, revision, status, is_default, sha256, blob_path, source_kind,
                display_name, abi_version, declared_imports_json, modes_json, operation_id, updated_at_ms
             ) VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                agent_id,
                next_rev,
                target_status,
                current.sha256,
                current.blob_path,
                current.source_kind,
                current.display_name,
                current.abi_version,
                current.declared_imports_json,
                current.modes_json,
                operation_id.as_bytes(),
                now_ms,
            ],
        )
        .map_err(database)?;
        insert_receipt_in_tx(
            &tx,
            operation_id,
            action,
            &format!("agent:{agent_id}"),
            &actor.actor_ref,
            "succeeded",
            next_rev,
            payload_hash,
            now_ms,
        )?;
        tx.commit().map_err(database)?;
        Ok(SharedAgentRecord {
            revision: next_rev,
            status: target_status.to_owned(),
            is_default: false,
            operation_id,
            updated_at_ms: now_ms,
            ..current
        })
    }

    pub(crate) fn load_active_shared_providers(
        &self,
    ) -> Result<Vec<SharedProviderRecord>, ConfigError> {
        let db = self.open_ro()?;
        let mut stmt = db
            .prepare(
                "SELECT provider_id, revision, status, is_default, config_json, api_key_secret_ref, operation_id, updated_at_ms
                 FROM shared_providers WHERE status = 'active' ORDER BY is_default DESC, provider_id ASC, revision DESC",
            )
            .map_err(database)?;
        let rows = stmt
            .query_map([], read_shared_provider_row)
            .map_err(database)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(database)?;
        Ok(rows)
    }

    pub(crate) fn list_shared_providers(&self) -> Result<Vec<SharedProviderRecord>, ConfigError> {
        let db = self.open_ro()?;
        let mut stmt = db
            .prepare(
                "SELECT provider_id, revision, status, is_default, config_json, api_key_secret_ref, operation_id, updated_at_ms
                 FROM shared_providers WHERE status IN ('active', 'disabled')
                 ORDER BY is_default DESC, status ASC, provider_id ASC, revision DESC",
            )
            .map_err(database)?;
        let rows = stmt
            .query_map([], read_shared_provider_row)
            .map_err(database)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(database)?;
        Ok(rows)
    }

    pub(crate) fn get_latest_shared_provider(
        &self,
        provider_id: &str,
    ) -> Result<Option<SharedProviderRecord>, ConfigError> {
        let db = self.open_ro()?;
        db.query_row(
            "SELECT provider_id, revision, status, is_default, config_json, api_key_secret_ref, operation_id, updated_at_ms
             FROM shared_providers WHERE provider_id = ?1 AND status IN ('active', 'disabled')
             ORDER BY revision DESC LIMIT 1",
            params![provider_id],
            read_shared_provider_row,
        )
        .optional()
        .map_err(database)
    }

    /// Create (`expected_revision == 0`) or update a managed shared provider atomically
    /// inside one `IMMEDIATE` transaction with in-tx admin verification, `operation_id`
    /// replay/conflict checking, optional secret rotation/removal, and receipt recording.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn upsert_shared_provider(
        &self,
        operation_id: Uuid,
        provider_id: &str,
        expected_revision: i64,
        actor: &ActingAdmin,
        payload_hash: &str,
        config_json: &str,
        is_default: bool,
        api_key_action: Option<Option<(&str, &[u8], &[u8])>>,
        now_ms: i64,
    ) -> Result<SharedProviderRecord, ConfigError> {
        if operation_id.is_nil()
            || actor.grant_id.is_nil()
            || provider_id.trim().is_empty()
            || provider_id.starts_with("user:")
            || expected_revision < 0
            || now_ms < 0
        {
            return Err(ConfigError::new("provider", "invalid_setup_input"));
        }
        let mut db = self.open_rw()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database)?;
        verify_acting_admin_in_tx(
            &tx,
            self.installation_id,
            actor.grant_id,
            &actor.owner,
            &actor.subject,
        )?;
        let current: Option<SharedProviderRecord> = tx
            .query_row(
                "SELECT provider_id, revision, status, is_default, config_json, api_key_secret_ref, operation_id, updated_at_ms
                 FROM shared_providers WHERE provider_id = ?1
                 ORDER BY revision DESC LIMIT 1",
                params![provider_id],
                read_shared_provider_row,
            )
            .optional()
            .map_err(database)?;
        if check_receipt_replay_in_tx(&tx, operation_id, "provider.upsert", payload_hash)? {
            return current.ok_or_else(|| ConfigError::new("provider", "provider_not_found"));
        }
        match (&current, expected_revision) {
            (None, 0) => {}
            (None, _) => return Err(ConfigError::new("provider", "provider_not_found")),
            (Some(c), 0) if c.status != "superseded" => {
                return Err(ConfigError::new("provider", "provider_already_exists"));
            }
            (Some(c), rev) if c.revision != rev => {
                return Err(ConfigError::new("provider", "stale_provider_revision"));
            }
            _ => {}
        }
        let next_rev = current.as_ref().map(|c| c.revision + 1).unwrap_or(1);
        let prev_secret_ref = current.as_ref().and_then(|c| c.api_key_secret_ref.clone());
        let next_secret_ref = match api_key_action {
            None => prev_secret_ref,
            Some(None) => {
                if let Some(old) = prev_secret_ref.as_deref() {
                    tx.execute(
                        "DELETE FROM instance_secrets WHERE secret_ref = ?1 AND purpose = 'shared_provider_api_key'",
                        params![old],
                    )
                    .map_err(database)?;
                }
                None
            }
            Some(Some((sref, nonce, ct))) => {
                if let Some(old) = prev_secret_ref.as_deref()
                    && old != sref
                {
                    tx.execute(
                        "DELETE FROM instance_secrets WHERE secret_ref = ?1 AND purpose = 'shared_provider_api_key'",
                        params![old],
                    )
                    .map_err(database)?;
                }
                tx.execute(
                    "INSERT INTO instance_secrets(secret_ref, purpose, nonce, ciphertext, created_at_ms, updated_at_ms)
                     VALUES (?1, 'shared_provider_api_key', ?2, ?3, ?4, ?4)
                     ON CONFLICT(secret_ref) DO UPDATE SET nonce = excluded.nonce, ciphertext = excluded.ciphertext, updated_at_ms = excluded.updated_at_ms",
                    params![sref, nonce, ct, now_ms],
                )
                .map_err(database)?;
                Some(sref.to_owned())
            }
        };
        let next_status = current
            .as_ref()
            .filter(|c| c.status == "disabled")
            .map(|_| "disabled")
            .unwrap_or("active");
        let next_is_default = if next_status == "active" {
            is_default
        } else {
            false
        };
        if let Some(prev) = &current {
            tx.execute(
                "UPDATE shared_providers SET status = 'superseded', is_default = 0, updated_at_ms = ?1
                 WHERE provider_id = ?2 AND revision = ?3",
                params![now_ms, provider_id, prev.revision],
            )
            .map_err(database)?;
        }
        if next_is_default {
            demote_other_default_provider_in_tx(&tx, provider_id, operation_id, now_ms)?;
        }
        tx.execute(
            "INSERT INTO shared_providers(
                provider_id, revision, status, is_default, config_json, api_key_secret_ref, operation_id, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                provider_id,
                next_rev,
                next_status,
                i64::from(next_is_default),
                config_json,
                next_secret_ref,
                operation_id.as_bytes(),
                now_ms,
            ],
        )
        .map_err(database)?;
        insert_receipt_in_tx(
            &tx,
            operation_id,
            "provider.upsert",
            &format!("provider:{provider_id}"),
            &actor.actor_ref,
            "succeeded",
            next_rev,
            payload_hash,
            now_ms,
        )?;
        tx.commit().map_err(database)?;
        Ok(SharedProviderRecord {
            provider_id: provider_id.to_owned(),
            revision: next_rev,
            status: next_status.into(),
            is_default: next_is_default,
            config_json: config_json.to_owned(),
            api_key_secret_ref: next_secret_ref,
            operation_id,
            updated_at_ms: now_ms,
        })
    }

    pub(crate) fn set_default_shared_provider(
        &self,
        operation_id: Uuid,
        provider_id: &str,
        expected_revision: i64,
        actor: &ActingAdmin,
        payload_hash: &str,
        now_ms: i64,
    ) -> Result<SharedProviderRecord, ConfigError> {
        if operation_id.is_nil() || actor.grant_id.is_nil() || expected_revision < 1 || now_ms < 0 {
            return Err(ConfigError::new("provider", "invalid_setup_input"));
        }
        let mut db = self.open_rw()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database)?;
        verify_acting_admin_in_tx(
            &tx,
            self.installation_id,
            actor.grant_id,
            &actor.owner,
            &actor.subject,
        )?;
        let current = tx
            .query_row(
                "SELECT provider_id, revision, status, is_default, config_json, api_key_secret_ref, operation_id, updated_at_ms
                 FROM shared_providers WHERE provider_id = ?1 ORDER BY revision DESC LIMIT 1",
                params![provider_id],
                read_shared_provider_row,
            )
            .optional()
            .map_err(database)?
            .ok_or_else(|| ConfigError::new("provider", "provider_not_found"))?;
        if check_receipt_replay_in_tx(&tx, operation_id, "provider.set_default", payload_hash)? {
            return Ok(current);
        }
        if current.revision != expected_revision {
            return Err(ConfigError::new("provider", "stale_provider_revision"));
        }
        if current.status != "active" {
            return Err(ConfigError::new("provider", "provider_not_active"));
        }
        // Re-check Decision protocol inside IMMEDIATE tx to close TOCTOU with concurrent upsert.
        let spec: crate::instance::runtime::ProviderDraftSpec =
            serde_json::from_str(&current.config_json)
                .map_err(|_| ConfigError::new("provider", "invalid_shared_provider"))?;
        if spec.protocol.is_decision() {
            return Err(ConfigError::new("provider", "unsupported_capability"));
        }
        let next_rev = current.revision + 1;
        tx.execute(
            "UPDATE shared_providers SET status = 'superseded', is_default = 0, updated_at_ms = ?1
             WHERE provider_id = ?2 AND revision = ?3",
            params![now_ms, provider_id, current.revision],
        )
        .map_err(database)?;
        demote_other_default_provider_in_tx(&tx, provider_id, operation_id, now_ms)?;
        tx.execute(
            "INSERT INTO shared_providers(
                provider_id, revision, status, is_default, config_json, api_key_secret_ref, operation_id, updated_at_ms
             ) VALUES (?1, ?2, 'active', 1, ?3, ?4, ?5, ?6)",
            params![
                provider_id,
                next_rev,
                current.config_json,
                current.api_key_secret_ref,
                operation_id.as_bytes(),
                now_ms,
            ],
        )
        .map_err(database)?;
        insert_receipt_in_tx(
            &tx,
            operation_id,
            "provider.set_default",
            &format!("provider:{provider_id}"),
            &actor.actor_ref,
            "succeeded",
            next_rev,
            payload_hash,
            now_ms,
        )?;
        tx.commit().map_err(database)?;
        Ok(SharedProviderRecord {
            revision: next_rev,
            is_default: true,
            operation_id,
            updated_at_ms: now_ms,
            ..current
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_shared_provider_status(
        &self,
        operation_id: Uuid,
        provider_id: &str,
        expected_revision: i64,
        target_status: &str,
        allow_clear_default: bool,
        actor: &ActingAdmin,
        payload_hash: &str,
        now_ms: i64,
    ) -> Result<SharedProviderRecord, ConfigError> {
        let action = match target_status {
            "disabled" => "provider.retire",
            "active" => "provider.restore",
            _ => return Err(ConfigError::new("provider", "invalid_setup_input")),
        };
        if operation_id.is_nil() || actor.grant_id.is_nil() || expected_revision < 1 || now_ms < 0 {
            return Err(ConfigError::new("provider", "invalid_setup_input"));
        }
        let mut db = self.open_rw()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database)?;
        verify_acting_admin_in_tx(
            &tx,
            self.installation_id,
            actor.grant_id,
            &actor.owner,
            &actor.subject,
        )?;
        let current = tx
            .query_row(
                "SELECT provider_id, revision, status, is_default, config_json, api_key_secret_ref, operation_id, updated_at_ms
                 FROM shared_providers WHERE provider_id = ?1 ORDER BY revision DESC LIMIT 1",
                params![provider_id],
                read_shared_provider_row,
            )
            .optional()
            .map_err(database)?
            .ok_or_else(|| ConfigError::new("provider", "provider_not_found"))?;
        if check_receipt_replay_in_tx(&tx, operation_id, action, payload_hash)? {
            return Ok(current);
        }
        if current.revision != expected_revision {
            return Err(ConfigError::new("provider", "stale_provider_revision"));
        }
        if current.status == target_status {
            return Err(ConfigError::new("provider", "provider_status_unchanged"));
        }
        if target_status == "disabled" && current.is_default && !allow_clear_default {
            return Err(ConfigError::new("provider", "default_provider_active"));
        }
        let next_rev = current.revision + 1;
        tx.execute(
            "UPDATE shared_providers SET status = 'superseded', is_default = 0, updated_at_ms = ?1
             WHERE provider_id = ?2 AND revision = ?3",
            params![now_ms, provider_id, current.revision],
        )
        .map_err(database)?;
        tx.execute(
            "INSERT INTO shared_providers(
                provider_id, revision, status, is_default, config_json, api_key_secret_ref, operation_id, updated_at_ms
             ) VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6, ?7)",
            params![
                provider_id,
                next_rev,
                target_status,
                current.config_json,
                current.api_key_secret_ref,
                operation_id.as_bytes(),
                now_ms,
            ],
        )
        .map_err(database)?;
        insert_receipt_in_tx(
            &tx,
            operation_id,
            action,
            &format!("provider:{provider_id}"),
            &actor.actor_ref,
            "succeeded",
            next_rev,
            payload_hash,
            now_ms,
        )?;
        tx.commit().map_err(database)?;
        Ok(SharedProviderRecord {
            revision: next_rev,
            status: target_status.to_owned(),
            is_default: false,
            operation_id,
            updated_at_ms: now_ms,
            ..current
        })
    }
}
