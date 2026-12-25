//! `crate::storage::domain::configuration::Configuration` adapter over `AppStorage`.

use super::map_store_error;
use crate::storage::app::AppStorage;
use async_trait::async_trait;
use microcrab_session::Error;
use crate::storage::domain::configuration::{Configuration, ConfigurationRecord};
use microcrab_storage::ir::{OwnerScope, StoreError};
use serde_json::Value;

#[derive(Clone)]
pub struct AppConfiguration {
    storage: AppStorage,
}

impl AppConfiguration {
    pub fn new(storage: AppStorage) -> Self {
        Self { storage }
    }

    /// Compare-and-exchange a configuration row atomically with an idempotent `OwnerReceipt`.
    pub async fn compare_exchange_with_op(
        &self,
        op_id: &str,
        owner: &str,
        kind: &str,
        target: &str,
        expected_revision: u64,
        value: Option<Value>,
        now_ms: u64,
    ) -> Result<(crate::storage::domain::ir::OwnerReceipt, bool), Error> {
        let _ = validate_key(owner, kind, target)?;
        let (deleted, encoded) = match &value {
            Some(v) => (false, Some(serde_json::to_vec(v)?)),
            None => (true, None),
        };
        let mutation = crate::storage::orchestrator::receipts::OwnerMutation::ConfigurationCas {
            kind: kind.to_owned(),
            target: target.to_owned(),
            expected_rev: expected_revision,
            deleted,
            value_bytes: encoded,
        };
        let binding = mutation
            .canonical_binding(op_id, owner)
            .map_err(map_store_error)?;
        let outcome = self
            .storage
            .backend()
            .execute_owner_mutation_with_op(binding, mutation, now_ms)
            .await
            .map_err(map_store_error)?;
        Ok((outcome.value, outcome.replayed))
    }

    /// Read-only observation of a committed configuration operation receipt after a lost ACK.
    /// Rejects observations whose persisted `RequestBinding` differs from `expected`.
    pub async fn observe_operation(
        &self,
        owner: &str,
        op_id: &str,
        expected: &crate::storage::domain::ir::RequestBinding,
    ) -> Result<Option<crate::storage::domain::ir::OwnerReceipt>, Error> {
        expected.validate().map_err(map_store_error)?;
        if expected.owner != owner
            || expected.op_id != op_id
            || expected.target_kind != crate::storage::domain::ir::TargetKind::Configuration
        {
            return Err(map_store_error(StoreError::InvalidInput(
                "configuration observe_operation binding mismatch".into(),
            )));
        }
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        let Some(entry) = self
            .storage
            .backend()
            .get_operation(&scope, op_id)
            .await
            .map_err(map_store_error)?
        else {
            return Ok(None);
        };
        if entry.binding != *expected {
            return Err(map_store_error(StoreError::Conflict(
                "owner operation id bound to different request".into(),
            )));
        }
        Ok(entry.owner_receipt)
    }
}

fn validate_key(owner: &str, kind: &str, target: &str) -> Result<OwnerScope, Error> {
    for (name, text, max) in [
        ("owner", owner, 1024),
        ("kind", kind, 64),
        ("target", target, 1024),
    ] {
        if text.is_empty() || text.len() > max || text.contains('\0') {
            return Err(Error::Config(
                format!("configuration {name} is empty or exceeds its identity bound").into(),
            ));
        }
    }
    OwnerScope::new(owner).map_err(map_store_error)
}

#[async_trait]
impl Configuration for AppConfiguration {
    async fn close(&self) -> Result<(), Error> {
        self.storage.drain().await.map_err(map_store_error)
    }

    async fn get(
        &self,
        owner: &str,
        kind: &str,
        target: &str,
    ) -> Result<Option<ConfigurationRecord>, Error> {
        let scope = validate_key(owner, kind, target)?;
        let entry = self
            .storage
            .backend()
            .get_configuration(&scope, kind, target)
            .await
            .map_err(map_store_error)?;
        let Some(entry) = entry else {
            return Ok(None);
        };
        let value = match (entry.deleted, entry.value_bytes) {
            (true, _) => None,
            (false, Some(bytes)) => Some(serde_json::from_slice::<Value>(&bytes)?),
            (false, None) => {
                return Err(Error::audit(
                    "configuration row is active without encoded value",
                ));
            }
        };
        Ok(Some(ConfigurationRecord {
            owner: entry.owner,
            kind: entry.kind,
            target: entry.target,
            revision: entry.rev,
            value,
        }))
    }

    async fn list(&self, owner: &str, kind: &str) -> Result<Vec<ConfigurationRecord>, Error> {
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        let rows = self
            .storage
            .backend()
            .list_configurations(&scope, kind)
            .await
            .map_err(map_store_error)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let value = match (row.deleted, row.value_bytes) {
                (true, _) => None,
                (false, Some(bytes)) => Some(serde_json::from_slice::<Value>(&bytes)?),
                (false, None) => {
                    return Err(Error::audit(
                        "configuration row is active without encoded value",
                    ));
                }
            };
            out.push(ConfigurationRecord {
                owner: row.owner,
                kind: row.kind,
                target: row.target,
                revision: row.rev,
                value,
            });
        }
        Ok(out)
    }

    async fn compare_exchange(
        &self,
        owner: &str,
        kind: &str,
        target: &str,
        expected_revision: u64,
        value: Option<Value>,
    ) -> Result<ConfigurationRecord, Error> {
        let scope = validate_key(owner, kind, target)?;
        let (deleted, encoded) = match &value {
            Some(v) => (false, Some(serde_json::to_vec(v)?)),
            None => (true, None),
        };
        let outcome = self
            .storage
            .backend()
            .cas_configuration(
                &scope,
                kind.to_owned(),
                target.to_owned(),
                expected_revision,
                deleted,
                encoded,
            )
            .await
            .map_err(|err| match err {
                StoreError::Conflict(_) => {
                    Error::Protocol("configuration revision conflict; reload before saving".into())
                }
                other => map_store_error(other),
            })?;
        Ok(ConfigurationRecord {
            owner: outcome.value.owner,
            kind: outcome.value.kind,
            target: outcome.value.target,
            revision: outcome.value.rev,
            value,
        })
    }
}
