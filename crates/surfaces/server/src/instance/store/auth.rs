use super::ops::{check_receipt_replay_in_tx, insert_receipt_in_tx, receipt_payload_hash};
use super::{InstanceStore, database};
use crate::config::ConfigError;
use rusqlite::{OptionalExtension, params};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub(crate) struct ActingAdmin {
    pub grant_id: Uuid,
    pub owner: String,
    pub subject: String,
    pub actor_ref: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OidcGroupPolicyRecord {
    pub revision: i64,
    pub installation_id: Uuid,
    pub operation_id: Uuid,
    pub issuer: String,
    pub claim_name: String,
    pub admin_groups_json: String,
    pub status: String,
    pub activated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OidcLoginGrantRecord {
    pub grant_id: Uuid,
    pub owner: String,
    pub issuer: String,
    pub subject: String,
    pub policy_revision: Option<i64>,
    pub is_admin: bool,
    pub evaluated_at_ms: i64,
    pub eval_source: String,
    pub revoked_at_ms: Option<i64>,
}

pub(super) fn read_oidc_policy_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<OidcGroupPolicyRecord> {
    Ok(OidcGroupPolicyRecord {
        revision: row.get(0)?,
        installation_id: Uuid::from_bytes(row.get::<_, [u8; 16]>(1)?),
        operation_id: Uuid::from_bytes(row.get::<_, [u8; 16]>(2)?),
        issuer: row.get(3)?,
        claim_name: row.get(4)?,
        admin_groups_json: row.get(5)?,
        status: row.get(6)?,
        activated_at_ms: row.get(7)?,
    })
}

fn read_oidc_grant_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<OidcLoginGrantRecord> {
    Ok(OidcLoginGrantRecord {
        grant_id: Uuid::from_bytes(row.get::<_, [u8; 16]>(0)?),
        owner: row.get(1)?,
        issuer: row.get(2)?,
        subject: row.get(3)?,
        policy_revision: row.get(4)?,
        is_admin: row.get::<_, i64>(5)? == 1,
        evaluated_at_ms: row.get(6)?,
        eval_source: row.get(7)?,
        revoked_at_ms: row.get(8)?,
    })
}

/// Immutable local issuer URI bound to a specific managed installation ID.
pub(crate) fn local_issuer(installation_id: Uuid) -> String {
    format!("urn:microcrab:local:{installation_id}")
}

/// Stored local administrator record. `Debug` intentionally redacts `password_hash`.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct LocalAccountRecord {
    pub installation_id: Uuid,
    pub operation_id: Uuid,
    pub subject: String,
    pub username: String,
    pub display_name: String,
    pub password_hash: String,
    pub credential_version: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl std::fmt::Debug for LocalAccountRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalAccountRecord")
            .field("installation_id", &self.installation_id)
            .field("operation_id", &self.operation_id)
            .field("subject", &self.subject)
            .field("username", &self.username)
            .field("display_name", &self.display_name)
            .field("password_hash", &"[REDACTED]")
            .field("credential_version", &self.credential_version)
            .field("created_at_ms", &self.created_at_ms)
            .field("updated_at_ms", &self.updated_at_ms)
            .finish()
    }
}

pub(super) fn read_local_account_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<LocalAccountRecord> {
    Ok(LocalAccountRecord {
        installation_id: Uuid::from_bytes(row.get::<_, [u8; 16]>(0)?),
        operation_id: Uuid::from_bytes(row.get::<_, [u8; 16]>(1)?),
        subject: row.get(2)?,
        username: row.get(3)?,
        display_name: row.get(4)?,
        password_hash: row.get(5)?,
        credential_version: row.get(6)?,
        created_at_ms: row.get(7)?,
        updated_at_ms: row.get(8)?,
    })
}

pub(super) fn verify_acting_admin_in_tx(
    tx: &rusqlite::Transaction<'_>,
    installation_id: Uuid,
    acting_grant_id: Uuid,
    acting_owner: &str,
    acting_subject: &str,
) -> Result<(), ConfigError> {
    let authority: Option<String> = tx
        .query_row(
            "SELECT authority_kind FROM installation WHERE singleton = 1",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(database)?
        .flatten();
    match authority.as_deref() {
        Some("local") => {
            let row: Option<(String, i64)> = tx
                .query_row(
                    "SELECT subject, credential_version FROM local_account WHERE singleton = 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(database)?;
            let Some((subject, cred_ver)) = row else {
                return Err(ConfigError::new("instance", "acting_grant_not_admin"));
            };
            if subject != acting_subject {
                return Err(ConfigError::new("instance", "acting_grant_not_admin"));
            }
            let valid: i64 = tx
                .query_row(
                    "SELECT count(*) FROM local_browser_grants
                     WHERE grant_id = ?1 AND owner = ?2 AND credential_version = ?3 AND revoked_at_ms IS NULL",
                    params![acting_grant_id.as_bytes(), acting_owner, cred_ver],
                    |r| r.get(0),
                )
                .map_err(database)?;
            if valid != 1 {
                return Err(ConfigError::new("instance", "acting_grant_not_admin"));
            }
            Ok(())
        }
        Some("oidc") => {
            let active = tx
                .query_row(
                    "SELECT revision, installation_id, operation_id, issuer, claim_name, admin_groups_json, status, activated_at_ms
                     FROM oidc_group_policy WHERE status = 'active'",
                    [],
                    read_oidc_policy_row,
                )
                .optional()
                .map_err(database)?
                .ok_or_else(|| ConfigError::new("instance", "acting_grant_not_admin"))?;
            if active.installation_id != installation_id {
                return Err(ConfigError::new("instance", "installation_mismatch"));
            }
            let grant = tx
                .query_row(
                    "SELECT grant_id, owner, issuer, subject, policy_revision, is_admin, evaluated_at_ms, eval_source, revoked_at_ms
                     FROM oidc_login_grants WHERE grant_id = ?1",
                    params![acting_grant_id.as_bytes()],
                    read_oidc_grant_row,
                )
                .optional()
                .map_err(database)?
                .ok_or_else(|| ConfigError::new("instance", "acting_grant_not_admin"))?;
            if grant.owner != acting_owner
                || grant.issuer != active.issuer
                || grant.subject != acting_subject
                || grant.revoked_at_ms.is_some()
                || !grant.is_admin
                || grant.policy_revision != Some(active.revision)
            {
                return Err(ConfigError::new("instance", "acting_grant_not_admin"));
            }
            Ok(())
        }
        _ => Err(ConfigError::new("instance", "acting_grant_not_admin")),
    }
}

impl InstanceStore {
    pub(crate) fn load_local_account(&self) -> Result<Option<LocalAccountRecord>, ConfigError> {
        let db = self.open_ro()?;
        db.query_row(
            "SELECT installation_id, operation_id, subject, username, display_name, password_hash, credential_version, created_at_ms, updated_at_ms
             FROM local_account WHERE singleton = 1",
            [],
            read_local_account_row,
        )
        .optional()
        .map_err(database)
    }

    /// Update the local administrator's password hash, bump `credential_version`, and
    /// revoke all prior browser grants for that owner in one immediate transaction.
    pub(crate) fn change_local_password(
        &self,
        expected_owner: &str,
        expected_credential_version: i64,
        new_password_hash: &str,
        now_ms: i64,
    ) -> Result<LocalAccountRecord, ConfigError> {
        if new_password_hash.is_empty() || new_password_hash.len() > 512 || now_ms < 0 {
            return Err(ConfigError::new("local_account", "invalid_password_hash"));
        }
        let mut db = self.open_rw()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database)?;
        let mut account = tx
            .query_row(
                "SELECT installation_id, operation_id, subject, username, display_name, password_hash, credential_version, created_at_ms, updated_at_ms
                 FROM local_account WHERE singleton = 1",
                [],
                read_local_account_row,
            )
            .optional()
            .map_err(database)?
            .ok_or_else(|| ConfigError::new("local_account", "missing_local_account"))?;
        let derived_owner =
            crate::auth::derive_owner(&local_issuer(self.installation_id), &account.subject)
                .map_err(|_| ConfigError::new("local_account", "owner_derivation_failed"))?;
        if derived_owner != expected_owner {
            return Err(ConfigError::new("local_account", "owner_mismatch"));
        }
        if account.credential_version != expected_credential_version {
            return Err(ConfigError::new(
                "local_account",
                "credential_version_conflict",
            ));
        }
        let next_version = account
            .credential_version
            .checked_add(1)
            .ok_or_else(|| ConfigError::new("local_account", "credential_version_overflow"))?;
        tx.execute(
            "UPDATE local_account SET password_hash = ?1, credential_version = ?2, updated_at_ms = ?3 WHERE singleton = 1",
            params![new_password_hash, next_version, now_ms],
        )
        .map_err(database)?;
        tx.execute(
            "UPDATE local_browser_grants SET revoked_at_ms = ?1 WHERE owner = ?2 AND revoked_at_ms IS NULL",
            params![now_ms, expected_owner],
        )
        .map_err(database)?;
        tx.commit().map_err(database)?;
        account.password_hash = new_password_hash.to_owned();
        account.credential_version = next_version;
        account.updated_at_ms = now_ms;
        Ok(account)
    }

    pub(crate) fn issue_local_grant(
        &self,
        grant_id: Uuid,
        owner: &str,
        credential_version: i64,
        now_ms: i64,
    ) -> Result<(), ConfigError> {
        if grant_id.is_nil() || owner.is_empty() || credential_version < 1 || now_ms < 0 {
            return Err(ConfigError::new("local_account", "invalid_grant"));
        }
        let mut db = self.open_rw()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database)?;
        let account = tx
            .query_row(
                "SELECT installation_id, operation_id, subject, username, display_name, password_hash, credential_version, created_at_ms, updated_at_ms
                 FROM local_account WHERE singleton = 1",
                [],
                read_local_account_row,
            )
            .optional()
            .map_err(database)?
            .ok_or_else(|| ConfigError::new("local_account", "missing_local_account"))?;
        let derived_owner =
            crate::auth::derive_owner(&local_issuer(self.installation_id), &account.subject)
                .map_err(|_| ConfigError::new("local_account", "owner_derivation_failed"))?;
        if derived_owner != owner {
            return Err(ConfigError::new("local_account", "owner_mismatch"));
        }
        if account.credential_version != credential_version {
            return Err(ConfigError::new(
                "local_account",
                "credential_version_conflict",
            ));
        }
        tx.execute(
            "INSERT INTO local_browser_grants(grant_id, owner, credential_version, issued_at_ms, revoked_at_ms)
             VALUES (?1, ?2, ?3, ?4, NULL)",
            params![grant_id.as_bytes(), owner, credential_version, now_ms],
        )
        .map_err(database)?;
        tx.commit().map_err(database)?;
        Ok(())
    }

    /// Single read-only open returning `(subject, account_updated_at_ms)` when the
    /// local grant exists, belongs to `owner`, is not revoked, and matches the
    /// current `credential_version`.
    pub(crate) fn lookup_local_grant_with_account(
        &self,
        grant_id: Uuid,
        owner: &str,
    ) -> Result<Option<(String, i64)>, ConfigError> {
        if grant_id.is_nil() {
            return Ok(None);
        }
        let db = self.open_ro()?;
        let row: Option<(i64, Option<i64>, i64, String, i64)> = db
            .query_row(
                "SELECT g.credential_version, g.revoked_at_ms, a.credential_version, a.subject, a.updated_at_ms
                 FROM local_browser_grants g
                 JOIN local_account a ON a.singleton = 1
                 WHERE g.grant_id = ?1 AND g.owner = ?2",
                params![grant_id.as_bytes(), owner],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
            .map_err(database)?;
        Ok(match row {
            Some((grant_ver, None, account_ver, subject, updated_at_ms))
                if grant_ver == account_ver =>
            {
                Some((subject, updated_at_ms))
            }
            _ => None,
        })
    }

    pub(crate) fn is_local_grant_active(
        &self,
        grant_id: Uuid,
        owner: &str,
    ) -> Result<bool, ConfigError> {
        if grant_id.is_nil() {
            return Ok(false);
        }
        let db = self.open_ro()?;
        let row: Option<(i64, Option<i64>, i64)> = db
            .query_row(
                "SELECT g.credential_version, g.revoked_at_ms, a.credential_version
                 FROM local_browser_grants g
                 JOIN local_account a ON a.singleton = 1
                 WHERE g.grant_id = ?1 AND g.owner = ?2",
                params![grant_id.as_bytes(), owner],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(database)?;
        Ok(matches!(
            row,
            Some((grant_ver, None, account_ver)) if grant_ver == account_ver
        ))
    }

    pub(crate) fn revoke_local_grant(
        &self,
        grant_id: Uuid,
        now_ms: i64,
    ) -> Result<(), ConfigError> {
        if grant_id.is_nil() || now_ms < 0 {
            return Ok(());
        }
        let db = self.open_rw()?;
        db.execute(
            "UPDATE local_browser_grants SET revoked_at_ms = ?1 WHERE grant_id = ?2 AND revoked_at_ms IS NULL",
            params![now_ms, grant_id.as_bytes()],
        )
        .map_err(database)?;
        Ok(())
    }

    pub(crate) fn active_oidc_group_policy(
        &self,
    ) -> Result<Option<OidcGroupPolicyRecord>, ConfigError> {
        let db = self.open_ro()?;
        db.query_row(
            "SELECT revision, installation_id, operation_id, issuer, claim_name, admin_groups_json, status, activated_at_ms
             FROM oidc_group_policy WHERE status = 'active'",
            [],
            read_oidc_policy_row,
        )
        .optional()
        .map_err(database)
    }

    /// Record draft-only test callback evidence bound to `base_policy_revision`
    /// (`None` for initial draft setup, `Some(rev)` for policy replacement).
    /// Never creates or mutates any login grant.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_oidc_test_evidence(
        &self,
        evidence_id: Uuid,
        issuer: &str,
        subject: &str,
        owner: &str,
        claim_name: &str,
        admin_groups_json: &str,
        matched_group: &str,
        base_policy_revision: Option<i64>,
        evaluated_at_ms: i64,
        expires_at_ms: i64,
    ) -> Result<(), ConfigError> {
        if evidence_id.is_nil()
            || issuer.is_empty()
            || subject.is_empty()
            || owner.is_empty()
            || claim_name.is_empty()
            || admin_groups_json.len() < 2
            || matched_group.is_empty()
            || base_policy_revision.is_some_and(|r| r < 1)
            || evaluated_at_ms < 0
            || expires_at_ms <= evaluated_at_ms
        {
            return Err(ConfigError::new("oidc_policy", "invalid_test_evidence"));
        }
        let mut db = self.open_rw()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database)?;
        let active: Option<OidcGroupPolicyRecord> = tx
            .query_row(
                "SELECT revision, installation_id, operation_id, issuer, claim_name, admin_groups_json, status, activated_at_ms
                 FROM oidc_group_policy WHERE status = 'active'",
                [],
                read_oidc_policy_row,
            )
            .optional()
            .map_err(database)?;
        match (base_policy_revision, active.as_ref()) {
            (None, None) => {
                let phase: String = tx
                    .query_row(
                        "SELECT phase FROM installation WHERE singleton = 1",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(database)?;
                if phase != "draft" {
                    return Err(ConfigError::new("oidc_policy", "policy_revision_changed"));
                }
            }
            (Some(rev), Some(policy)) if policy.revision == rev && policy.issuer == issuer => {}
            _ => return Err(ConfigError::new("oidc_policy", "policy_revision_changed")),
        }
        tx.execute(
            "INSERT INTO oidc_policy_test_evidence(
                evidence_id, issuer, subject, owner, claim_name, admin_groups_json,
                matched_group, base_policy_revision, evaluated_at_ms, expires_at_ms, consumed_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL)",
            params![
                evidence_id.as_bytes(),
                issuer,
                subject,
                owner,
                claim_name,
                admin_groups_json,
                matched_group,
                base_policy_revision,
                evaluated_at_ms,
                expires_at_ms,
            ],
        )
        .map_err(database)?;
        tx.commit().map_err(database)?;
        Ok(())
    }

    /// Atomically replace the active OIDC group policy, re-verifying the acting
    /// administrator's grant inside the write transaction (no TOCTOU), requiring
    /// revision-bound draft evidence for the acting admin's exact `(issuer, subject, owner)`,
    /// expiring all older evidence, and downgrading all older admin grants.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn replace_oidc_group_policy(
        &self,
        operation_id: Uuid,
        expected_revision: i64,
        acting_grant_id: Uuid,
        acting_issuer: &str,
        acting_subject: &str,
        acting_owner: &str,
        actor_ref: &str,
        evidence_id: Uuid,
        issuer: &str,
        claim_name: &str,
        admin_groups_json: &str,
        now_ms: i64,
    ) -> Result<OidcGroupPolicyRecord, ConfigError> {
        if operation_id.is_nil()
            || evidence_id.is_nil()
            || acting_grant_id.is_nil()
            || expected_revision < 1
            || now_ms < 0
        {
            return Err(ConfigError::new("oidc_policy", "invalid_policy_input"));
        }
        let mut db = self.open_rw()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database)?;
        let active = tx
            .query_row(
                "SELECT revision, installation_id, operation_id, issuer, claim_name, admin_groups_json, status, activated_at_ms
                 FROM oidc_group_policy WHERE status = 'active'",
                [],
                read_oidc_policy_row,
            )
            .optional()
            .map_err(database)?
            .ok_or_else(|| ConfigError::new("oidc_policy", "missing_active_policy"))?;
        if active.installation_id != self.installation_id {
            return Err(ConfigError::new("oidc_policy", "installation_mismatch"));
        }
        if active.issuer != issuer || acting_issuer != issuer {
            return Err(ConfigError::new("oidc_policy", "issuer_change_forbidden"));
        }
        // Re-verify acting admin grant inside the write transaction to close TOCTOU,
        // before idempotency replay checks so revoked/non-admin callers cannot probe replays.
        let acting_grant = tx
            .query_row(
                "SELECT grant_id, owner, issuer, subject, policy_revision, is_admin, evaluated_at_ms, eval_source, revoked_at_ms
                 FROM oidc_login_grants WHERE grant_id = ?1",
                params![acting_grant_id.as_bytes()],
                read_oidc_grant_row,
            )
            .optional()
            .map_err(database)?
            .ok_or_else(|| ConfigError::new("oidc_policy", "acting_grant_not_admin"))?;
        if acting_grant.owner != acting_owner
            || acting_grant.issuer != acting_issuer
            || acting_grant.subject != acting_subject
            || acting_grant.revoked_at_ms.is_some()
            || !acting_grant.is_admin
            || acting_grant.policy_revision != Some(active.revision)
        {
            return Err(ConfigError::new("oidc_policy", "acting_grant_not_admin"));
        }
        let payload_hash = receipt_payload_hash(
            "oidc_policy.replace",
            &[
                &expected_revision.to_string(),
                issuer,
                claim_name,
                admin_groups_json,
                &evidence_id.to_string(),
            ],
        );
        if check_receipt_replay_in_tx(&tx, operation_id, "oidc_policy.replace", &payload_hash)? {
            return Ok(active);
        }
        let op_used_in_policy: i64 = tx
            .query_row(
                "SELECT count(*) FROM oidc_group_policy WHERE operation_id = ?1",
                params![operation_id.as_bytes()],
                |r| r.get(0),
            )
            .map_err(database)?;
        if op_used_in_policy > 0 {
            return Err(ConfigError::new("oidc_policy", "operation_id_conflict"));
        }
        if active.revision != expected_revision {
            return Err(ConfigError::new("oidc_policy", "stale_policy_revision"));
        }
        let updated_ev = tx
            .execute(
                "UPDATE oidc_policy_test_evidence
                 SET consumed_at_ms = ?1
                 WHERE evidence_id = ?2
                   AND issuer = ?3
                   AND subject = ?4
                   AND owner = ?5
                   AND claim_name = ?6
                   AND admin_groups_json = ?7
                   AND base_policy_revision = ?8
                   AND consumed_at_ms IS NULL
                   AND expires_at_ms > ?1",
                params![
                    now_ms,
                    evidence_id.as_bytes(),
                    issuer,
                    acting_subject,
                    acting_owner,
                    claim_name,
                    admin_groups_json,
                    expected_revision,
                ],
            )
            .map_err(database)?;
        if updated_ev != 1 {
            return Err(ConfigError::new(
                "oidc_policy",
                "invalid_or_expired_evidence",
            ));
        }
        let next_rev = active
            .revision
            .checked_add(1)
            .ok_or_else(|| ConfigError::new("oidc_policy", "policy_revision_overflow"))?;
        tx.execute(
            "UPDATE oidc_group_policy SET status = 'superseded' WHERE revision = ?1",
            params![active.revision],
        )
        .map_err(database)?;
        tx.execute(
            "INSERT INTO oidc_group_policy(
                revision, installation_id, operation_id, issuer, claim_name,
                admin_groups_json, status, activated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'active', ?7)",
            params![
                next_rev,
                self.installation_id.as_bytes(),
                operation_id.as_bytes(),
                issuer,
                claim_name,
                admin_groups_json,
                now_ms,
            ],
        )
        .map_err(database)?;
        // Expire all other unconsumed test evidence rows from prior revisions.
        tx.execute(
            "UPDATE oidc_policy_test_evidence SET consumed_at_ms = ?1 WHERE consumed_at_ms IS NULL",
            params![now_ms],
        )
        .map_err(database)?;
        // Invalidate all administrative grants tied to prior policy revisions while
        // keeping those logins active for ordinary personal access.
        tx.execute(
            "UPDATE oidc_login_grants
             SET is_admin = 0, eval_source = 'downgraded'
             WHERE is_admin = 1
               AND (policy_revision IS NULL OR policy_revision < ?1)
               AND revoked_at_ms IS NULL",
            params![next_rev],
        )
        .map_err(database)?;
        insert_receipt_in_tx(
            &tx,
            operation_id,
            "oidc_policy.replace",
            "oidc_group_policy",
            actor_ref,
            "succeeded",
            next_rev,
            &payload_hash,
            now_ms,
        )?;
        tx.commit().map_err(database)?;
        Ok(OidcGroupPolicyRecord {
            revision: next_rev,
            installation_id: self.installation_id,
            operation_id,
            issuer: issuer.to_owned(),
            claim_name: claim_name.to_owned(),
            admin_groups_json: admin_groups_json.to_owned(),
            status: "active".into(),
            activated_at_ms: now_ms,
        })
    }

    /// Evaluate group claims and record a new verified OIDC login grant atomically
    /// inside one `IMMEDIATE` transaction. Rejects stale in-flight callbacks whose
    /// `expected_policy_revision` no longer matches the active policy revision, and
    /// guards loss-of-membership downgrades by `evaluated_at_ms` and `policy_revision`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_oidc_login_grant_evaluated(
        &self,
        grant_id: Uuid,
        owner: &str,
        issuer: &str,
        subject: &str,
        expected_policy_revision: Option<i64>,
        raw_claims: Option<&serde_json::Value>,
        evaluated_at_ms: i64,
    ) -> Result<(), ConfigError> {
        if grant_id.is_nil()
            || owner.is_empty()
            || issuer.is_empty()
            || subject.is_empty()
            || evaluated_at_ms < 0
        {
            return Err(ConfigError::new("oidc_policy", "invalid_grant"));
        }
        let mut db = self.open_rw()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database)?;
        let active_policy: Option<OidcGroupPolicyRecord> = tx
            .query_row(
                "SELECT revision, installation_id, operation_id, issuer, claim_name, admin_groups_json, status, activated_at_ms
                 FROM oidc_group_policy WHERE status = 'active'",
                [],
                read_oidc_policy_row,
            )
            .optional()
            .map_err(database)?;
        let active_rev = active_policy.as_ref().map(|p| p.revision);
        if active_rev != expected_policy_revision {
            return Err(ConfigError::new("oidc_policy", "policy_revision_changed"));
        }
        let (policy_revision, is_admin, eval_source) = match (active_policy, raw_claims) {
            (Some(policy), Some(raw)) if policy.issuer == issuer => {
                let admin_groups: Vec<String> = serde_json::from_str(&policy.admin_groups_json)
                    .map_err(|_| ConfigError::new("oidc_policy", "corrupt_policy"))?;
                let eval =
                    crate::auth::groups::evaluate_groups(raw, &policy.claim_name, &admin_groups);
                let is_admin = matches!(eval, crate::auth::groups::GroupEvaluation::Admin { .. });
                (Some(policy.revision), is_admin, "id_token")
            }
            (Some(_), _) => return Err(ConfigError::new("oidc_policy", "issuer_change_forbidden")),
            (None, _) => (None, false, "unmapped"),
        };
        tx.execute(
            "INSERT INTO oidc_login_grants(
                grant_id, owner, issuer, subject, policy_revision,
                is_admin, evaluated_at_ms, eval_source, revoked_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL)",
            params![
                grant_id.as_bytes(),
                owner,
                issuer,
                subject,
                policy_revision,
                i64::from(is_admin),
                evaluated_at_ms,
                eval_source,
            ],
        )
        .map_err(database)?;
        if !is_admin && eval_source == "id_token" {
            let rev = policy_revision.unwrap_or(0);
            tx.execute(
                "UPDATE oidc_login_grants
                 SET is_admin = 0, eval_source = 'downgraded'
                 WHERE owner = ?1
                   AND is_admin = 1
                   AND revoked_at_ms IS NULL
                   AND evaluated_at_ms <= ?2
                   AND (policy_revision IS NULL OR policy_revision <= ?3)",
                params![owner, evaluated_at_ms, rev],
            )
            .map_err(database)?;
        }
        tx.commit().map_err(database)?;
        Ok(())
    }

    /// Single read-only open returning both the login grant and active policy.
    pub(crate) fn lookup_oidc_grant_with_active_policy(
        &self,
        grant_id: Uuid,
        owner: &str,
    ) -> Result<(Option<OidcLoginGrantRecord>, Option<OidcGroupPolicyRecord>), ConfigError> {
        if grant_id.is_nil() {
            return Ok((None, None));
        }
        let db = self.open_ro()?;
        let grant = db
            .query_row(
                "SELECT grant_id, owner, issuer, subject, policy_revision, is_admin, evaluated_at_ms, eval_source, revoked_at_ms
                 FROM oidc_login_grants WHERE grant_id = ?1 AND owner = ?2",
                params![grant_id.as_bytes(), owner],
                read_oidc_grant_row,
            )
            .optional()
            .map_err(database)?;
        let policy = db
            .query_row(
                "SELECT revision, installation_id, operation_id, issuer, claim_name, admin_groups_json, status, activated_at_ms
                 FROM oidc_group_policy WHERE status = 'active'",
                [],
                read_oidc_policy_row,
            )
            .optional()
            .map_err(database)?;
        Ok((grant, policy))
    }

    pub(crate) fn lookup_oidc_login_grant(
        &self,
        grant_id: Uuid,
        owner: &str,
    ) -> Result<Option<OidcLoginGrantRecord>, ConfigError> {
        if grant_id.is_nil() {
            return Ok(None);
        }
        let db = self.open_ro()?;
        db.query_row(
            "SELECT grant_id, owner, issuer, subject, policy_revision, is_admin, evaluated_at_ms, eval_source, revoked_at_ms
             FROM oidc_login_grants WHERE grant_id = ?1 AND owner = ?2",
            params![grant_id.as_bytes(), owner],
            read_oidc_grant_row,
        )
        .optional()
        .map_err(database)
    }

    pub(crate) fn revoke_oidc_login_grant(
        &self,
        grant_id: Uuid,
        now_ms: i64,
    ) -> Result<(), ConfigError> {
        if grant_id.is_nil() || now_ms < 0 {
            return Ok(());
        }
        let db = self.open_rw()?;
        db.execute(
            "UPDATE oidc_login_grants SET revoked_at_ms = ?1 WHERE grant_id = ?2 AND revoked_at_ms IS NULL",
            params![now_ms, grant_id.as_bytes()],
        )
        .map_err(database)?;
        Ok(())
    }
}
