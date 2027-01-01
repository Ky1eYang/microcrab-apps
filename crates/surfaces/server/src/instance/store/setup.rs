use super::auth::{
    LocalAccountRecord, OidcGroupPolicyRecord, read_local_account_row, read_oidc_policy_row,
    verify_acting_admin_in_tx,
};
use super::ops::{check_receipt_replay_in_tx, insert_receipt_in_tx};
use super::{BindingStatus, InstanceBindingRecord, InstanceStore, database, recovery};
use crate::config::ConfigError;
use rusqlite::{OptionalExtension, params};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SetupDraftRecord {
    pub draft_revision: i64,
    pub public_origin: Option<String>,
    pub storage_backend: String,
    pub storage_target_json: String,
    pub storage_secret_ref: Option<String>,
    pub storage_checked_hash: Option<String>,
    pub provider_mode: String,
    pub provider_draft_json: Option<String>,
    pub provider_secret_ref: Option<String>,
    pub provider_checked_hash: Option<String>,
    pub pending_apply_operation_id: Option<Uuid>,
    pub pending_binding_id: Option<Uuid>,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SetupOperationRecord {
    pub operation_id: Uuid,
    pub kind: String,
    pub status: String,
    pub binding_id: Option<Uuid>,
    pub result_json: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

fn read_binding_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<InstanceBindingRecord> {
    Ok(InstanceBindingRecord {
        revision: row.get(0)?,
        installation_id: Uuid::from_bytes(row.get::<_, [u8; 16]>(1)?),
        operation_id: Uuid::from_bytes(row.get::<_, [u8; 16]>(2)?),
        binding_id: Uuid::from_bytes(row.get::<_, [u8; 16]>(3)?),
        backend_kind: row.get(4)?,
        target_json: row.get(5)?,
        secret_ref: row.get(6)?,
        namespace: row.get(7)?,
        status: match row.get::<_, String>(8)?.as_str() {
            "prepared" => BindingStatus::Prepared,
            "bound" => BindingStatus::Bound,
            "active" => BindingStatus::Active,
            _ => return Err(rusqlite::Error::InvalidQuery),
        },
        created_at_ms: row.get(9)?,
    })
}

impl InstanceStore {
    pub(crate) fn load_setup_draft(&self) -> Result<Option<SetupDraftRecord>, ConfigError> {
        let db = self.open_ro()?;
        db.query_row(
            "SELECT draft_revision, public_origin, storage_backend, storage_target_json,
                    storage_secret_ref, storage_checked_hash, provider_mode,
                    provider_draft_json, provider_secret_ref, provider_checked_hash,
                    pending_apply_operation_id, pending_binding_id, updated_at_ms
             FROM setup_draft WHERE singleton = 1",
            [],
            |r| {
                let opt_uuid = |idx: usize| -> rusqlite::Result<Option<Uuid>> {
                    let bytes: Option<Vec<u8>> = r.get(idx)?;
                    Ok(bytes.and_then(|b| b.try_into().ok().map(Uuid::from_bytes)))
                };
                Ok(SetupDraftRecord {
                    draft_revision: r.get(0)?,
                    public_origin: r.get(1)?,
                    storage_backend: r.get(2)?,
                    storage_target_json: r.get(3)?,
                    storage_secret_ref: r.get(4)?,
                    storage_checked_hash: r.get(5)?,
                    provider_mode: r.get(6)?,
                    provider_draft_json: r.get(7)?,
                    provider_secret_ref: r.get(8)?,
                    provider_checked_hash: r.get(9)?,
                    pending_apply_operation_id: opt_uuid(10)?,
                    pending_binding_id: opt_uuid(11)?,
                    updated_at_ms: r.get(12)?,
                })
            },
        )
        .optional()
        .map_err(database)
    }

    pub(crate) fn load_setup_operation(
        &self,
        operation_id: Uuid,
    ) -> Result<Option<SetupOperationRecord>, ConfigError> {
        let db = self.open_ro()?;
        db.query_row(
            "SELECT operation_id, kind, status, binding_id, result_json, created_at_ms, updated_at_ms
             FROM setup_operations WHERE operation_id = ?1",
            params![operation_id.as_bytes()],
            |r| {
                let binding: Option<Vec<u8>> = r.get(3)?;
                Ok(SetupOperationRecord {
                    operation_id: Uuid::from_bytes(r.get::<_, [u8; 16]>(0)?),
                    kind: r.get(1)?,
                    status: r.get(2)?,
                    binding_id: binding.and_then(|b| b.try_into().ok().map(Uuid::from_bytes)),
                    result_json: r.get(4)?,
                    created_at_ms: r.get(5)?,
                    updated_at_ms: r.get(6)?,
                })
            },
        )
        .optional()
        .map_err(database)
    }

    /// Atomically claim fresh managed setup with a Local Account, storing encrypted
    /// JWT secret, `instance_settings`, initial `setup_draft`, and advancing `installation`
    /// from `draft` to `configuring`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn claim_setup_local(
        &self,
        operation_id: Uuid,
        subject: Uuid,
        username: &str,
        display_name: &str,
        password_hash: &str,
        public_origin: Option<&str>,
        cookie_secure: bool,
        jwt_secret_ref: &str,
        jwt_nonce: &[u8],
        jwt_ciphertext: &[u8],
        default_storage_target_json: &str,
        now_ms: i64,
    ) -> Result<LocalAccountRecord, ConfigError> {
        if operation_id.is_nil() || subject.is_nil() || now_ms < 0 {
            return Err(ConfigError::new("setup", "invalid_setup_input"));
        }
        let mut db = self.open_rw()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database)?;
        if let Some(existing) = tx
            .query_row(
                "SELECT installation_id, operation_id, subject, username, display_name,
                        password_hash, credential_version, created_at_ms, updated_at_ms
                 FROM local_account WHERE singleton = 1",
                [],
                read_local_account_row,
            )
            .optional()
            .map_err(database)?
        {
            if existing.installation_id == self.installation_id
                && existing.operation_id == operation_id
                && existing.username == username
            {
                return Ok(existing);
            }
            if existing.operation_id == operation_id {
                return Err(ConfigError::new("local_account", "operation_id_conflict"));
            }
            return Err(ConfigError::new("setup", "already_initialized"));
        }
        let (revision, phase): (i64, String) = tx
            .query_row(
                "SELECT revision, phase FROM installation WHERE singleton = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(database)?;
        if phase != "draft" {
            return Err(ConfigError::new("setup", "already_initialized"));
        }
        tx.execute(
            "INSERT INTO instance_secrets(secret_ref, purpose, nonce, ciphertext, created_at_ms, updated_at_ms)
             VALUES (?1, 'jwt_secret', ?2, ?3, ?4, ?4)",
            params![jwt_secret_ref, jwt_nonce, jwt_ciphertext, now_ms],
        )
        .map_err(database)?;
        let subject_str = subject.to_string();
        tx.execute(
            "INSERT INTO local_account(
                singleton, installation_id, operation_id, subject, username, display_name,
                password_hash, credential_version, created_at_ms, updated_at_ms
             ) VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?7)",
            params![
                self.installation_id.as_bytes(),
                operation_id.as_bytes(),
                subject_str,
                username,
                display_name,
                password_hash,
                now_ms,
            ],
        )
        .map_err(database)?;
        tx.execute(
            "INSERT INTO instance_settings(
                singleton, installation_id, revision, public_origin, cookie_secure,
                jwt_secret_ref, oidc_config_json, oidc_client_secret_ref, updated_at_ms
             ) VALUES (1, ?1, 1, ?2, ?3, ?4, NULL, NULL, ?5)",
            params![
                self.installation_id.as_bytes(),
                public_origin,
                i64::from(cookie_secure),
                jwt_secret_ref,
                now_ms,
            ],
        )
        .map_err(database)?;
        tx.execute(
            "INSERT INTO setup_draft(
                singleton, draft_revision, public_origin, storage_backend, storage_target_json,
                storage_secret_ref, storage_checked_hash, provider_mode, provider_draft_json,
                provider_secret_ref, provider_checked_hash, pending_apply_operation_id,
                pending_binding_id, updated_at_ms
             ) VALUES (1, 1, ?1, 'sqlite', ?2, NULL, NULL, 'skip', NULL, NULL, NULL, NULL, NULL, ?3)",
            params![public_origin, default_storage_target_json, now_ms],
        )
        .map_err(database)?;
        tx.execute(
            "INSERT INTO setup_operations(operation_id, kind, status, binding_id, result_json, created_at_ms, updated_at_ms)
             VALUES (?1, 'claim_local', 'completed', NULL, ?2, ?3, ?3)",
            params![
                operation_id.as_bytes(),
                serde_json::json!({"authority_kind": "local", "phase": "configuring"}).to_string(),
                now_ms,
            ],
        )
        .map_err(database)?;
        let changed = tx
            .execute(
                "UPDATE installation
                 SET revision = ?1, phase = 'configuring', authority_kind = 'local', authority_id = ?2
                 WHERE singleton = 1 AND phase = 'draft' AND revision = ?3",
                params![revision + 1, subject.as_bytes(), revision],
            )
            .map_err(database)?;
        if changed != 1 {
            return Err(ConfigError::new("setup", "already_initialized"));
        }
        tx.commit().map_err(database)?;
        Ok(LocalAccountRecord {
            installation_id: self.installation_id,
            operation_id,
            subject: subject_str,
            username: username.to_owned(),
            display_name: display_name.to_owned(),
            password_hash: password_hash.to_owned(),
            credential_version: 1,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        })
    }

    /// Atomically claim fresh managed setup with External OIDC using verified draft evidence.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn claim_setup_oidc(
        &self,
        operation_id: Uuid,
        evidence_id: Uuid,
        issuer: &str,
        claim_name: &str,
        admin_groups_json: &str,
        public_origin: Option<&str>,
        cookie_secure: bool,
        jwt_secret_ref: &str,
        jwt_nonce: &[u8],
        jwt_ciphertext: &[u8],
        oidc_config_json: &str,
        oidc_client_secret: Option<(&str, &[u8], &[u8])>,
        default_storage_target_json: &str,
        now_ms: i64,
    ) -> Result<OidcGroupPolicyRecord, ConfigError> {
        if operation_id.is_nil() || evidence_id.is_nil() || now_ms < 0 {
            return Err(ConfigError::new("setup", "invalid_setup_input"));
        }
        let mut db = self.open_rw()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database)?;
        if let Some(existing) = tx
            .query_row(
                "SELECT revision, installation_id, operation_id, issuer, claim_name, admin_groups_json, status, activated_at_ms
                 FROM oidc_group_policy WHERE status = 'active'",
                [],
                read_oidc_policy_row,
            )
            .optional()
            .map_err(database)?
        {
            if existing.installation_id == self.installation_id
                && existing.operation_id == operation_id
                && existing.issuer == issuer
                && existing.claim_name == claim_name
                && existing.admin_groups_json == admin_groups_json
            {
                return Ok(existing);
            }
            if existing.operation_id == operation_id {
                return Err(ConfigError::new("oidc_policy", "operation_id_conflict"));
            }
            return Err(ConfigError::new("setup", "already_initialized"));
        }
        let (revision, phase): (i64, String) = tx
            .query_row(
                "SELECT revision, phase FROM installation WHERE singleton = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(database)?;
        if phase != "draft" {
            return Err(ConfigError::new("setup", "already_initialized"));
        }
        let updated_ev = tx
            .execute(
                "UPDATE oidc_policy_test_evidence
                 SET consumed_at_ms = ?1
                 WHERE evidence_id = ?2
                   AND issuer = ?3
                   AND claim_name = ?4
                   AND admin_groups_json = ?5
                   AND base_policy_revision IS NULL
                   AND consumed_at_ms IS NULL
                   AND expires_at_ms > ?1",
                params![
                    now_ms,
                    evidence_id.as_bytes(),
                    issuer,
                    claim_name,
                    admin_groups_json
                ],
            )
            .map_err(database)?;
        if updated_ev != 1 {
            return Err(ConfigError::new(
                "oidc_policy",
                "invalid_or_expired_evidence",
            ));
        }
        // Expire all other draft test evidence rows once identity is claimed.
        tx.execute(
            "UPDATE oidc_policy_test_evidence SET consumed_at_ms = ?1 WHERE base_policy_revision IS NULL AND consumed_at_ms IS NULL",
            params![now_ms],
        )
        .map_err(database)?;
        tx.execute(
            "INSERT INTO instance_secrets(secret_ref, purpose, nonce, ciphertext, created_at_ms, updated_at_ms)
             VALUES (?1, 'jwt_secret', ?2, ?3, ?4, ?4)",
            params![jwt_secret_ref, jwt_nonce, jwt_ciphertext, now_ms],
        )
        .map_err(database)?;
        let oidc_secret_ref = if let Some((sref, nonce, ct)) = oidc_client_secret {
            tx.execute(
                "INSERT INTO instance_secrets(secret_ref, purpose, nonce, ciphertext, created_at_ms, updated_at_ms)
                 VALUES (?1, 'oidc_client_secret', ?2, ?3, ?4, ?4)",
                params![sref, nonce, ct, now_ms],
            )
            .map_err(database)?;
            Some(sref)
        } else {
            None
        };
        tx.execute(
            "INSERT INTO oidc_group_policy(
                revision, installation_id, operation_id, issuer, claim_name,
                admin_groups_json, status, activated_at_ms
             ) VALUES (1, ?1, ?2, ?3, ?4, ?5, 'active', ?6)",
            params![
                self.installation_id.as_bytes(),
                operation_id.as_bytes(),
                issuer,
                claim_name,
                admin_groups_json,
                now_ms,
            ],
        )
        .map_err(database)?;
        tx.execute(
            "INSERT INTO instance_settings(
                singleton, installation_id, revision, public_origin, cookie_secure,
                jwt_secret_ref, oidc_config_json, oidc_client_secret_ref, updated_at_ms
             ) VALUES (1, ?1, 1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                self.installation_id.as_bytes(),
                public_origin,
                i64::from(cookie_secure),
                jwt_secret_ref,
                oidc_config_json,
                oidc_secret_ref,
                now_ms,
            ],
        )
        .map_err(database)?;
        tx.execute(
            "INSERT INTO setup_draft(
                singleton, draft_revision, public_origin, storage_backend, storage_target_json,
                storage_secret_ref, storage_checked_hash, provider_mode, provider_draft_json,
                provider_secret_ref, provider_checked_hash, pending_apply_operation_id,
                pending_binding_id, updated_at_ms
             ) VALUES (1, 1, ?1, 'sqlite', ?2, NULL, NULL, 'skip', NULL, NULL, NULL, NULL, NULL, ?3)",
            params![public_origin, default_storage_target_json, now_ms],
        )
        .map_err(database)?;
        tx.execute(
            "INSERT INTO setup_operations(operation_id, kind, status, binding_id, result_json, created_at_ms, updated_at_ms)
             VALUES (?1, 'claim_oidc', 'completed', NULL, ?2, ?3, ?3)",
            params![
                operation_id.as_bytes(),
                serde_json::json!({"authority_kind": "oidc", "phase": "configuring"}).to_string(),
                now_ms,
            ],
        )
        .map_err(database)?;
        let authority_id = {
            use sha2::{Digest, Sha256};
            let mut hasher = Sha256::new();
            hasher.update(self.installation_id.as_bytes());
            hasher.update(issuer.as_bytes());
            let digest = hasher.finalize();
            let mut bytes = [0u8; 16];
            bytes.copy_from_slice(&digest[..16]);
            bytes[6] = (bytes[6] & 0x0f) | 0x50;
            bytes[8] = (bytes[8] & 0x3f) | 0x80;
            Uuid::from_bytes(bytes)
        };
        let changed = tx
            .execute(
                "UPDATE installation
                 SET revision = ?1, phase = 'configuring', authority_kind = 'oidc', authority_id = ?2
                 WHERE singleton = 1 AND phase = 'draft' AND revision = ?3",
                params![revision + 1, authority_id.as_bytes(), revision],
            )
            .map_err(database)?;
        if changed != 1 {
            return Err(ConfigError::new("setup", "already_initialized"));
        }
        tx.commit().map_err(database)?;
        Ok(OidcGroupPolicyRecord {
            revision: 1,
            installation_id: self.installation_id,
            operation_id,
            issuer: issuer.to_owned(),
            claim_name: claim_name.to_owned(),
            admin_groups_json: admin_groups_json.to_owned(),
            status: "active".to_owned(),
            activated_at_ms: now_ms,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update_setup_draft_storage(
        &self,
        expected_draft_revision: i64,
        backend: &str,
        target_json: &str,
        secret: Option<(&str, &[u8], &[u8])>,
        clear_secret: bool,
        checked_hash: Option<&str>,
        now_ms: i64,
    ) -> Result<i64, ConfigError> {
        let mut db = self.open_rw()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database)?;
        let phase: String = tx
            .query_row(
                "SELECT phase FROM installation WHERE singleton = 1",
                [],
                |r| r.get(0),
            )
            .map_err(database)?;
        if phase != "configuring" {
            return Err(ConfigError::new("setup", "setup_phase_conflict"));
        }
        let current_rev: i64 = tx
            .query_row(
                "SELECT draft_revision FROM setup_draft WHERE singleton = 1",
                [],
                |r| r.get(0),
            )
            .map_err(database)?;
        if current_rev != expected_draft_revision {
            return Err(ConfigError::new("setup", "stale_draft_revision"));
        }
        let next_secret_ref: Option<String> = if let Some((sref, nonce, ct)) = secret {
            tx.execute(
                "INSERT INTO instance_secrets(secret_ref, purpose, nonce, ciphertext, created_at_ms, updated_at_ms)
                 VALUES (?1, 'postgres_url', ?2, ?3, ?4, ?4)
                 ON CONFLICT(secret_ref) DO UPDATE SET nonce = excluded.nonce, ciphertext = excluded.ciphertext, updated_at_ms = excluded.updated_at_ms",
                params![sref, nonce, ct, now_ms],
            )
            .map_err(database)?;
            Some(sref.to_owned())
        } else if clear_secret {
            let old_ref: Option<String> = tx
                .query_row(
                    "SELECT storage_secret_ref FROM setup_draft WHERE singleton = 1",
                    [],
                    |r| r.get(0),
                )
                .map_err(database)?;
            if let Some(old) = old_ref {
                tx.execute(
                    "DELETE FROM instance_secrets WHERE secret_ref = ?1 AND purpose = 'postgres_url'",
                    params![old],
                )
                .map_err(database)?;
            }
            None
        } else {
            tx.query_row(
                "SELECT storage_secret_ref FROM setup_draft WHERE singleton = 1",
                [],
                |r| r.get(0),
            )
            .map_err(database)?
        };
        let next_rev = current_rev + 1;
        tx.execute(
            "UPDATE setup_draft
             SET draft_revision = ?1, storage_backend = ?2, storage_target_json = ?3,
                 storage_secret_ref = ?4, storage_checked_hash = ?5, updated_at_ms = ?6
             WHERE singleton = 1",
            params![
                next_rev,
                backend,
                target_json,
                next_secret_ref,
                checked_hash,
                now_ms
            ],
        )
        .map_err(database)?;
        tx.commit().map_err(database)?;
        Ok(next_rev)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update_setup_draft_provider(
        &self,
        expected_draft_revision: i64,
        provider_mode: &str,
        provider_draft_json: Option<&str>,
        secret: Option<(&str, &[u8], &[u8])>,
        clear_secret: bool,
        checked_hash: Option<&str>,
        now_ms: i64,
    ) -> Result<i64, ConfigError> {
        let mut db = self.open_rw()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database)?;
        let phase: String = tx
            .query_row(
                "SELECT phase FROM installation WHERE singleton = 1",
                [],
                |r| r.get(0),
            )
            .map_err(database)?;
        if phase != "configuring" {
            return Err(ConfigError::new("setup", "setup_phase_conflict"));
        }
        let current_rev: i64 = tx
            .query_row(
                "SELECT draft_revision FROM setup_draft WHERE singleton = 1",
                [],
                |r| r.get(0),
            )
            .map_err(database)?;
        if current_rev != expected_draft_revision {
            return Err(ConfigError::new("setup", "stale_draft_revision"));
        }
        let next_secret_ref: Option<String> = if let Some((sref, nonce, ct)) = secret {
            tx.execute(
                "INSERT INTO instance_secrets(secret_ref, purpose, nonce, ciphertext, created_at_ms, updated_at_ms)
                 VALUES (?1, 'shared_provider_api_key', ?2, ?3, ?4, ?4)
                 ON CONFLICT(secret_ref) DO UPDATE SET nonce = excluded.nonce, ciphertext = excluded.ciphertext, updated_at_ms = excluded.updated_at_ms",
                params![sref, nonce, ct, now_ms],
            )
            .map_err(database)?;
            Some(sref.to_owned())
        } else if clear_secret {
            let old_ref: Option<String> = tx
                .query_row(
                    "SELECT provider_secret_ref FROM setup_draft WHERE singleton = 1",
                    [],
                    |r| r.get(0),
                )
                .map_err(database)?;
            if let Some(old) = old_ref {
                tx.execute(
                    "DELETE FROM instance_secrets WHERE secret_ref = ?1 AND purpose = 'shared_provider_api_key'",
                    params![old],
                )
                .map_err(database)?;
            }
            None
        } else {
            tx.query_row(
                "SELECT provider_secret_ref FROM setup_draft WHERE singleton = 1",
                [],
                |r| r.get(0),
            )
            .map_err(database)?
        };
        let next_rev = current_rev + 1;
        tx.execute(
            "UPDATE setup_draft
             SET draft_revision = ?1, provider_mode = ?2, provider_draft_json = ?3,
                 provider_secret_ref = ?4, provider_checked_hash = ?5, updated_at_ms = ?6
             WHERE singleton = 1",
            params![
                next_rev,
                provider_mode,
                provider_draft_json,
                next_secret_ref,
                checked_hash,
                now_ms
            ],
        )
        .map_err(database)?;
        tx.commit().map_err(database)?;
        Ok(next_rev)
    }

    /// Persist `applying` phase, prepared `storage_binding`, staged `shared_providers`
    /// row (when configured), and `setup_operations` receipt before any external bind I/O.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_setup_apply(
        &self,
        operation_id: Uuid,
        binding_id: Uuid,
        backend_kind: &str,
        storage_target_json: &str,
        storage_secret_ref: Option<&str>,
        namespace: &str,
        staged_provider: Option<(&str, &str, Option<&str>)>,
        now_ms: i64,
    ) -> Result<(Uuid, Uuid), ConfigError> {
        if operation_id.is_nil() || binding_id.is_nil() || now_ms < 0 {
            return Err(ConfigError::new("setup", "invalid_setup_input"));
        }
        let mut db = self.open_rw()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database)?;
        let (revision, phase, existing_op, existing_binding): (i64, String, Option<Vec<u8>>, Option<Vec<u8>>) = tx
            .query_row(
                "SELECT revision, phase, operation_id, binding_id FROM installation WHERE singleton = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .map_err(database)?;
        match phase.as_str() {
            "ready" => {
                let bound_op = existing_op.and_then(|b| b.try_into().ok().map(Uuid::from_bytes));
                let bound_id =
                    existing_binding.and_then(|b| b.try_into().ok().map(Uuid::from_bytes));
                if bound_op == Some(operation_id)
                    && let Some(bid) = bound_id
                {
                    return Ok((operation_id, bid));
                }
                return Err(ConfigError::new("setup", "already_initialized"));
            }
            "applying" => {
                let active_op = existing_op
                    .and_then(|b| b.try_into().ok().map(Uuid::from_bytes))
                    .ok_or_else(|| recovery("inconsistent_instance_record"))?;
                if active_op != operation_id {
                    return Err(ConfigError::new("setup", "apply_in_progress"));
                }
                let bid: Uuid = tx
                    .query_row(
                        "SELECT binding_id FROM storage_binding WHERE operation_id = ?1",
                        params![active_op.as_bytes()],
                        |r| Ok(Uuid::from_bytes(r.get::<_, [u8; 16]>(0)?)),
                    )
                    .map_err(database)?;
                return Ok((active_op, bid));
            }
            "configuring" => {}
            _ => return Err(ConfigError::new("setup", "setup_phase_conflict")),
        }
        let next_bind_rev: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(revision), 0) + 1 FROM storage_binding",
                [],
                |r| r.get(0),
            )
            .map_err(database)?;
        tx.execute(
            "INSERT INTO storage_binding(
                revision, installation_id, operation_id, binding_id,
                backend_kind, target_json, secret_ref, namespace, status, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'prepared', ?9)",
            params![
                next_bind_rev,
                self.installation_id.as_bytes(),
                operation_id.as_bytes(),
                binding_id.as_bytes(),
                backend_kind,
                storage_target_json,
                storage_secret_ref,
                namespace,
                now_ms,
            ],
        )
        .map_err(database)?;
        if let Some((provider_id, config_json, api_key_secret_ref)) = staged_provider {
            tx.execute(
                "INSERT INTO shared_providers(
                    provider_id, revision, status, is_default, config_json,
                    api_key_secret_ref, operation_id, updated_at_ms
                 ) VALUES (?1, 1, 'staged', 1, ?2, ?3, ?4, ?5)",
                params![
                    provider_id,
                    config_json,
                    api_key_secret_ref,
                    operation_id.as_bytes(),
                    now_ms,
                ],
            )
            .map_err(database)?;
        }
        tx.execute(
            "UPDATE setup_draft SET pending_apply_operation_id = ?1, pending_binding_id = ?2, updated_at_ms = ?3 WHERE singleton = 1",
            params![operation_id.as_bytes(), binding_id.as_bytes(), now_ms],
        )
        .map_err(database)?;
        tx.execute(
            "INSERT INTO setup_operations(operation_id, kind, status, binding_id, result_json, created_at_ms, updated_at_ms)
             VALUES (?1, 'apply', 'binding', ?2, NULL, ?3, ?3)",
            params![operation_id.as_bytes(), binding_id.as_bytes(), now_ms],
        )
        .map_err(database)?;
        let changed = tx
            .execute(
                "UPDATE installation SET revision = ?1, phase = 'applying', operation_id = ?2
                 WHERE singleton = 1 AND phase = 'configuring' AND revision = ?3",
                params![revision + 1, operation_id.as_bytes(), revision],
            )
            .map_err(database)?;
        if changed != 1 {
            return Err(ConfigError::new("setup", "setup_phase_conflict"));
        }
        tx.commit().map_err(database)?;
        Ok((operation_id, binding_id))
    }

    /// Atomically activate the verified storage binding, promote any staged shared
    /// provider for `operation_id`, record the completed operation receipt, and
    /// advance `installation` from `applying` to `ready`.
    pub(crate) fn complete_setup_apply(
        &self,
        operation_id: Uuid,
        binding_id: Uuid,
        result_json: &str,
        now_ms: i64,
    ) -> Result<(), ConfigError> {
        let mut db = self.open_rw()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database)?;
        let (revision, phase, active_op, existing_binding): (i64, String, Option<Vec<u8>>, Option<Vec<u8>>) = tx
            .query_row(
                "SELECT revision, phase, operation_id, binding_id FROM installation WHERE singleton = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .map_err(database)?;
        if phase == "ready" {
            let op_ok = active_op.and_then(|b| b.try_into().ok().map(Uuid::from_bytes))
                == Some(operation_id);
            let bind_ok = existing_binding.and_then(|b| b.try_into().ok().map(Uuid::from_bytes))
                == Some(binding_id);
            if op_ok && bind_ok {
                return Ok(());
            }
            return Err(ConfigError::new("setup", "already_initialized"));
        }
        if phase != "applying"
            || active_op.and_then(|b| b.try_into().ok().map(Uuid::from_bytes)) != Some(operation_id)
        {
            return Err(ConfigError::new("setup", "setup_phase_conflict"));
        }
        tx.execute(
            "UPDATE storage_binding SET status = 'bound' WHERE status = 'active'",
            [],
        )
        .map_err(database)?;
        let bind_updated = tx
            .execute(
                "UPDATE storage_binding SET status = 'active' WHERE operation_id = ?1 AND binding_id = ?2",
                params![operation_id.as_bytes(), binding_id.as_bytes()],
            )
            .map_err(database)?;
        if bind_updated != 1 {
            return Err(ConfigError::new("setup", "binding_not_found"));
        }
        tx.execute(
            "UPDATE shared_providers SET status = 'active', updated_at_ms = ?1
             WHERE operation_id = ?2 AND status = 'staged'",
            params![now_ms, operation_id.as_bytes()],
        )
        .map_err(database)?;
        tx.execute(
            "UPDATE setup_operations SET status = 'completed', result_json = ?1, updated_at_ms = ?2
             WHERE operation_id = ?3",
            params![result_json, now_ms, operation_id.as_bytes()],
        )
        .map_err(database)?;
        let changed = tx
            .execute(
                "UPDATE installation SET revision = ?1, phase = 'ready', binding_id = ?2
                 WHERE singleton = 1 AND phase = 'applying' AND revision = ?3",
                params![revision + 1, binding_id.as_bytes(), revision],
            )
            .map_err(database)?;
        if changed != 1 {
            return Err(ConfigError::new("setup", "setup_phase_conflict"));
        }
        tx.commit().map_err(database)?;
        Ok(())
    }

    pub(crate) fn record_setup_apply_failure(
        &self,
        operation_id: Uuid,
        result_json: &str,
        now_ms: i64,
    ) -> Result<(), ConfigError> {
        let db = self.open_rw()?;
        db.execute(
            "UPDATE setup_operations SET result_json = ?1, updated_at_ms = ?2 WHERE operation_id = ?3",
            params![result_json, now_ms, operation_id.as_bytes()],
        )
        .map_err(database)?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn repair_active_storage_binding_secret(
        &self,
        operation_id: Uuid,
        expected_revision: i64,
        acting_grant_id: Uuid,
        acting_owner: &str,
        acting_subject: &str,
        actor_ref: &str,
        payload_hash: &str,
        secret: Option<(&str, &[u8], &[u8])>,
        target_json: &str,
        now_ms: i64,
    ) -> Result<InstanceBindingRecord, ConfigError> {
        if operation_id.is_nil() || acting_grant_id.is_nil() || expected_revision < 1 || now_ms < 0
        {
            return Err(ConfigError::new("instance", "invalid_setup_input"));
        }
        let mut db = self.open_rw()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database)?;
        verify_acting_admin_in_tx(
            &tx,
            self.installation_id,
            acting_grant_id,
            acting_owner,
            acting_subject,
        )?;
        let phase: String = tx
            .query_row(
                "SELECT phase FROM installation WHERE singleton = 1",
                [],
                |r| r.get(0),
            )
            .map_err(database)?;
        if phase != "ready" {
            return Err(ConfigError::new("instance", "instance_not_ready"));
        }
        let current = tx
            .query_row(
                "SELECT revision, installation_id, operation_id, binding_id, backend_kind, target_json, secret_ref, namespace, status, created_at_ms
                 FROM storage_binding WHERE status = 'active'",
                [],
                read_binding_row,
            )
            .optional()
            .map_err(database)?
            .ok_or_else(|| ConfigError::new("instance", "missing_active_binding"))?;
        if check_receipt_replay_in_tx(&tx, operation_id, "storage.repair", payload_hash)? {
            return Ok(current);
        }
        if current.revision != expected_revision {
            return Err(ConfigError::new("instance", "stale_binding_revision"));
        }
        let next_secret_ref = if let Some((sref, nonce, ct)) = secret {
            tx.execute(
                "INSERT INTO instance_secrets(secret_ref, purpose, nonce, ciphertext, created_at_ms, updated_at_ms)
                 VALUES (?1, 'postgres_url', ?2, ?3, ?4, ?4)
                 ON CONFLICT(secret_ref) DO UPDATE SET nonce = excluded.nonce, ciphertext = excluded.ciphertext, updated_at_ms = excluded.updated_at_ms",
                params![sref, nonce, ct, now_ms],
            )
            .map_err(database)?;
            Some(sref.to_owned())
        } else {
            current.secret_ref.clone()
        };
        // Preserve `installation_id`, `binding_id`, `operation_id`, `backend_kind`, and `namespace`
        // so the target-side `TargetReceipt` remains strictly intact across credential/pool repair.
        let next_rev = current.revision + 1;
        tx.execute(
            "UPDATE storage_binding
             SET revision = ?1, target_json = ?2, secret_ref = ?3
             WHERE status = 'active' AND revision = ?4",
            params![next_rev, target_json, next_secret_ref, expected_revision],
        )
        .map_err(database)?;
        insert_receipt_in_tx(
            &tx,
            operation_id,
            "storage.repair",
            &format!("binding:{}", current.backend_kind),
            actor_ref,
            "succeeded",
            next_rev,
            payload_hash,
            now_ms,
        )?;
        tx.commit().map_err(database)?;
        Ok(InstanceBindingRecord {
            revision: next_rev,
            target_json: target_json.to_owned(),
            secret_ref: next_secret_ref,
            ..current
        })
    }

    pub(crate) fn active_storage_binding(
        &self,
    ) -> Result<Option<InstanceBindingRecord>, ConfigError> {
        let db = self.open_ro()?;
        db.query_row(
            "SELECT revision, installation_id, operation_id, binding_id, backend_kind, target_json, secret_ref, namespace, status, created_at_ms
             FROM storage_binding WHERE status = 'active'",
            [],
            read_binding_row,
        )
        .optional()
        .map_err(database)
    }
}
