use super::auth::verify_acting_admin_in_tx;
use super::{InstanceStore, database};
use crate::config::ConfigError;
use rusqlite::{OptionalExtension, params};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstanceLimitsRecord {
    pub revision: i64,
    pub limits_json: String,
    pub operation_id: Uuid,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstanceChangeReceiptRecord {
    pub seq: i64,
    pub operation_id: Uuid,
    pub action: String,
    pub object_label: String,
    pub actor_ref: String,
    pub outcome: String,
    pub revision: i64,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstallationSnapshot {
    pub installation_id: Uuid,
    pub revision: i64,
    pub phase: String,
    pub authority_kind: Option<String>,
    pub authority_id: Option<Uuid>,
    pub operation_id: Option<Uuid>,
    pub binding_id: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstanceSettingsRecord {
    pub installation_id: Uuid,
    pub revision: i64,
    pub public_origin: Option<String>,
    pub cookie_secure: bool,
    pub jwt_secret_ref: String,
    pub oidc_config_json: Option<String>,
    pub oidc_client_secret_ref: Option<String>,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredSecret {
    pub secret_ref: String,
    pub purpose: String,
    pub nonce: Vec<u8>,
    pub ciphertext: Vec<u8>,
}

pub(crate) fn receipt_payload_hash(action: &str, parts: &[&str]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(action.as_bytes());
    hasher.update([0u8]);
    for part in parts {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

pub(super) fn check_receipt_replay_in_tx(
    tx: &rusqlite::Transaction<'_>,
    operation_id: Uuid,
    action: &str,
    payload_hash: &str,
) -> Result<bool, ConfigError> {
    let existing: Option<(String, String)> = tx
        .query_row(
            "SELECT outcome, payload_hash FROM instance_change_receipts WHERE operation_id = ?1 AND action = ?2",
            params![operation_id.as_bytes(), action],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(database)?;
    match existing {
        None => Ok(false),
        Some((outcome, existing_hash))
            if outcome == "succeeded" && existing_hash == payload_hash =>
        {
            Ok(true)
        }
        Some(_) => Err(ConfigError::new("instance", "operation_id_conflict")),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn insert_receipt_in_tx(
    tx: &rusqlite::Transaction<'_>,
    operation_id: Uuid,
    action: &str,
    object_label: &str,
    actor_ref: &str,
    outcome: &str,
    revision: i64,
    payload_hash: &str,
    now_ms: i64,
) -> Result<(), ConfigError> {
    tx.execute(
        "INSERT INTO instance_change_receipts(
            operation_id, action, object_label, actor_ref, outcome, revision, payload_hash, created_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            operation_id.as_bytes(),
            action,
            object_label,
            actor_ref,
            outcome,
            revision,
            payload_hash,
            now_ms,
        ],
    )
    .map_err(database)?;
    Ok(())
}

impl InstanceStore {
    pub(crate) fn load_secret(
        &self,
        secret_ref: &str,
    ) -> Result<Option<StoredSecret>, ConfigError> {
        let db = self.open_ro()?;
        db.query_row(
            "SELECT secret_ref, purpose, nonce, ciphertext FROM instance_secrets WHERE secret_ref = ?1",
            params![secret_ref],
            |r| {
                Ok(StoredSecret {
                    secret_ref: r.get(0)?,
                    purpose: r.get(1)?,
                    nonce: r.get(2)?,
                    ciphertext: r.get(3)?,
                })
            },
        )
        .optional()
        .map_err(database)
    }

    pub(crate) fn load_instance_settings(
        &self,
    ) -> Result<Option<InstanceSettingsRecord>, ConfigError> {
        let db = self.open_ro()?;
        db.query_row(
            "SELECT installation_id, revision, public_origin, cookie_secure, jwt_secret_ref,
                    oidc_config_json, oidc_client_secret_ref, updated_at_ms
             FROM instance_settings WHERE singleton = 1",
            [],
            |r| {
                Ok(InstanceSettingsRecord {
                    installation_id: Uuid::from_bytes(r.get::<_, [u8; 16]>(0)?),
                    revision: r.get(1)?,
                    public_origin: r.get(2)?,
                    cookie_secure: r.get::<_, i64>(3)? == 1,
                    jwt_secret_ref: r.get(4)?,
                    oidc_config_json: r.get(5)?,
                    oidc_client_secret_ref: r.get(6)?,
                    updated_at_ms: r.get(7)?,
                })
            },
        )
        .optional()
        .map_err(database)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update_instance_settings(
        &self,
        operation_id: Uuid,
        expected_revision: i64,
        acting_grant_id: Uuid,
        acting_owner: &str,
        acting_subject: &str,
        actor_ref: &str,
        payload_hash: &str,
        public_origin: Option<&str>,
        cookie_secure: bool,
        oidc_config_json: Option<&str>,
        oidc_secret_action: Option<Option<(&str, &[u8], &[u8])>>,
        now_ms: i64,
    ) -> Result<InstanceSettingsRecord, ConfigError> {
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
        let current = tx
            .query_row(
                "SELECT installation_id, revision, public_origin, cookie_secure, jwt_secret_ref,
                        oidc_config_json, oidc_client_secret_ref, updated_at_ms
                 FROM instance_settings WHERE singleton = 1",
                [],
                |r| {
                    Ok(InstanceSettingsRecord {
                        installation_id: Uuid::from_bytes(r.get::<_, [u8; 16]>(0)?),
                        revision: r.get(1)?,
                        public_origin: r.get(2)?,
                        cookie_secure: r.get::<_, i64>(3)? == 1,
                        jwt_secret_ref: r.get(4)?,
                        oidc_config_json: r.get(5)?,
                        oidc_client_secret_ref: r.get(6)?,
                        updated_at_ms: r.get(7)?,
                    })
                },
            )
            .optional()
            .map_err(database)?
            .ok_or_else(|| ConfigError::new("instance", "missing_instance_settings"))?;
        if check_receipt_replay_in_tx(&tx, operation_id, "settings.update", payload_hash)? {
            return Ok(current);
        }
        if current.revision != expected_revision {
            return Err(ConfigError::new("instance", "stale_settings_revision"));
        }
        let next_secret_ref = match oidc_secret_action {
            None => current.oidc_client_secret_ref.clone(),
            Some(None) => {
                if let Some(old) = current.oidc_client_secret_ref.as_deref() {
                    tx.execute(
                        "DELETE FROM instance_secrets WHERE secret_ref = ?1 AND purpose = 'oidc_client_secret'",
                        params![old],
                    )
                    .map_err(database)?;
                }
                None
            }
            Some(Some((sref, nonce, ct))) => {
                tx.execute(
                    "INSERT INTO instance_secrets(secret_ref, purpose, nonce, ciphertext, created_at_ms, updated_at_ms)
                     VALUES (?1, 'oidc_client_secret', ?2, ?3, ?4, ?4)
                     ON CONFLICT(secret_ref) DO UPDATE SET nonce = excluded.nonce, ciphertext = excluded.ciphertext, updated_at_ms = excluded.updated_at_ms",
                    params![sref, nonce, ct, now_ms],
                )
                .map_err(database)?;
                Some(sref.to_owned())
            }
        };
        let next_rev = current.revision + 1;
        let next_oidc = oidc_config_json
            .map(str::to_owned)
            .or(current.oidc_config_json);
        tx.execute(
            "UPDATE instance_settings
             SET revision = ?1, public_origin = ?2, cookie_secure = ?3,
                 oidc_config_json = ?4, oidc_client_secret_ref = ?5, updated_at_ms = ?6
             WHERE singleton = 1 AND revision = ?7",
            params![
                next_rev,
                public_origin,
                i64::from(cookie_secure),
                next_oidc,
                next_secret_ref,
                now_ms,
                expected_revision,
            ],
        )
        .map_err(database)?;
        insert_receipt_in_tx(
            &tx,
            operation_id,
            "settings.update",
            "instance_settings",
            actor_ref,
            "succeeded",
            next_rev,
            payload_hash,
            now_ms,
        )?;
        tx.commit().map_err(database)?;
        Ok(InstanceSettingsRecord {
            installation_id: current.installation_id,
            revision: next_rev,
            public_origin: public_origin.map(str::to_owned),
            cookie_secure,
            jwt_secret_ref: current.jwt_secret_ref,
            oidc_config_json: next_oidc,
            oidc_client_secret_ref: next_secret_ref,
            updated_at_ms: now_ms,
        })
    }

    pub(crate) fn has_change_receipt(
        &self,
        operation_id: Uuid,
        action: &str,
    ) -> Result<bool, ConfigError> {
        let db = self.open_ro()?;
        let count: i64 = db
            .query_row(
                "SELECT count(*) FROM instance_change_receipts WHERE operation_id = ?1 AND action = ?2",
                params![operation_id.as_bytes(), action],
                |r| r.get(0),
            )
            .map_err(database)?;
        Ok(count > 0)
    }

    pub(crate) fn load_instance_limits(&self) -> Result<Option<InstanceLimitsRecord>, ConfigError> {
        let db = self.open_ro()?;
        db.query_row(
            "SELECT revision, limits_json, operation_id, updated_at_ms
             FROM instance_limits WHERE singleton = 1",
            [],
            |r| {
                Ok(InstanceLimitsRecord {
                    revision: r.get(0)?,
                    limits_json: r.get(1)?,
                    operation_id: Uuid::from_bytes(r.get::<_, [u8; 16]>(2)?),
                    updated_at_ms: r.get(3)?,
                })
            },
        )
        .optional()
        .map_err(database)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update_instance_limits(
        &self,
        operation_id: Uuid,
        expected_revision: i64,
        limits_json: &str,
        acting_grant_id: Uuid,
        acting_owner: &str,
        acting_subject: &str,
        actor_ref: &str,
        payload_hash: &str,
        now_ms: i64,
    ) -> Result<InstanceLimitsRecord, ConfigError> {
        if operation_id.is_nil()
            || acting_grant_id.is_nil()
            || expected_revision < 0
            || limits_json.len() < 2
            || now_ms < 0
        {
            return Err(ConfigError::new("limits", "invalid_setup_input"));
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
        let current: Option<InstanceLimitsRecord> = tx
            .query_row(
                "SELECT revision, limits_json, operation_id, updated_at_ms
                 FROM instance_limits WHERE singleton = 1",
                [],
                |r| {
                    Ok(InstanceLimitsRecord {
                        revision: r.get(0)?,
                        limits_json: r.get(1)?,
                        operation_id: Uuid::from_bytes(r.get::<_, [u8; 16]>(2)?),
                        updated_at_ms: r.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(database)?;
        if check_receipt_replay_in_tx(&tx, operation_id, "limits.update", payload_hash)? {
            return current.ok_or_else(|| ConfigError::new("limits", "limits_not_found"));
        }
        let current_rev = current.as_ref().map(|c| c.revision).unwrap_or(0);
        if expected_revision != current_rev {
            return Err(ConfigError::new("limits", "stale_limits_revision"));
        }
        let next_rev = current_rev + 1;
        tx.execute(
            "INSERT INTO instance_limits(singleton, revision, limits_json, operation_id, updated_at_ms)
             VALUES(1, ?1, ?2, ?3, ?4)
             ON CONFLICT(singleton) DO UPDATE SET
               revision = excluded.revision,
               limits_json = excluded.limits_json,
               operation_id = excluded.operation_id,
               updated_at_ms = excluded.updated_at_ms",
            params![next_rev, limits_json, operation_id.as_bytes(), now_ms],
        )
        .map_err(database)?;
        insert_receipt_in_tx(
            &tx,
            operation_id,
            "limits.update",
            "limits:global",
            actor_ref,
            "succeeded",
            next_rev,
            payload_hash,
            now_ms,
        )?;
        tx.commit().map_err(database)?;
        Ok(InstanceLimitsRecord {
            revision: next_rev,
            limits_json: limits_json.to_owned(),
            operation_id,
            updated_at_ms: now_ms,
        })
    }

    pub(crate) fn list_instance_change_receipts(
        &self,
        limit: usize,
        before_seq: Option<i64>,
    ) -> Result<Vec<InstanceChangeReceiptRecord>, ConfigError> {
        let capped = i64::try_from(limit.clamp(1, 200)).unwrap_or(50);
        let db = self.open_ro()?;
        let mut out = Vec::new();
        let row_mapper = |r: &rusqlite::Row<'_>| -> rusqlite::Result<InstanceChangeReceiptRecord> {
            Ok(InstanceChangeReceiptRecord {
                seq: r.get(0)?,
                operation_id: Uuid::from_bytes(r.get::<_, [u8; 16]>(1)?),
                action: r.get(2)?,
                object_label: r.get(3)?,
                actor_ref: r.get(4)?,
                outcome: r.get(5)?,
                revision: r.get(6)?,
                created_at_ms: r.get(7)?,
            })
        };
        if let Some(before) = before_seq {
            let mut stmt = db
                .prepare(
                    "SELECT seq, operation_id, action, object_label, actor_ref, outcome, revision, created_at_ms
                     FROM instance_change_receipts WHERE seq < ?1 ORDER BY seq DESC LIMIT ?2",
                )
                .map_err(database)?;
            let rows = stmt
                .query_map(params![before, capped], row_mapper)
                .map_err(database)?;
            for row in rows {
                out.push(row.map_err(database)?);
            }
        } else {
            let mut stmt = db
                .prepare(
                    "SELECT seq, operation_id, action, object_label, actor_ref, outcome, revision, created_at_ms
                     FROM instance_change_receipts ORDER BY seq DESC LIMIT ?1",
                )
                .map_err(database)?;
            let rows = stmt
                .query_map(params![capped], row_mapper)
                .map_err(database)?;
            for row in rows {
                out.push(row.map_err(database)?);
            }
        }
        Ok(out)
    }
}
