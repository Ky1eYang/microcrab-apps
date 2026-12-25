//! Outcome-only durable receipts backed by `AppStorage` (`interaction_receipts`).
//! Pending approvals are never restored.
#[cfg(test)]
#[path = "decision_tests.rs"]
mod tests;
use super::model::{bounded, invalid};
use crate::storage::app::AppStorage;
use crate::storage::domain::client_tools::InteractionReceiptRow;
use crate::storage::orchestrator::map_store_error;
use microcrab_session::Error;
use microcrab_storage::ir::{Digest32, OwnerScope};
use serde_json::Value;
#[cfg(test)]
use std::path::Path;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

#[derive(Clone)]
pub(super) struct DecisionStore {
    storage: AppStorage,
    owner: String,
    session_id: String,
    receipts: Arc<Mutex<HashMap<String, Value>>>,
    by_session: Arc<Mutex<HashMap<String, Vec<String>>>>,
    write_lock: Arc<Mutex<()>>,
    #[cfg(test)]
    fail_writes: Arc<std::sync::atomic::AtomicBool>,
}

impl DecisionStore {
    pub(super) async fn open_with_storage(
        storage: AppStorage,
        owner: impl Into<String>,
        session_id: impl Into<String>,
    ) -> Result<Self, Error> {
        let owner = owner.into();
        let session_id = session_id.into();
        let owner_scope = OwnerScope::new(&owner).map_err(map_store_error)?;
        let rows = storage
            .backend()
            .list_interaction_receipts(&owner_scope, &session_id, None)
            .await
            .map_err(map_store_error)?;
        let mut receipts = HashMap::new();
        let mut by_session: HashMap<String, Vec<String>> = HashMap::new();
        for row in rows {
            if row.kind != "decision" {
                continue;
            }
            let Some(bytes) = row.outcome_bytes else {
                continue;
            };
            let value: Value = serde_json::from_slice(&bytes)?;
            let key = row.decision_id;
            if key.len() > 256 {
                return Err(invalid("interaction receipt identity exceeds limit"));
            }
            bounded(&value, 16 * 1024)?;
            if let Some(sid) = value.get("session_id").and_then(Value::as_str) {
                by_session
                    .entry(sid.to_owned())
                    .or_default()
                    .push(key.clone());
            }
            receipts.insert(key, value);
        }
        Ok(Self {
            storage,
            owner,
            session_id,
            receipts: Arc::new(Mutex::new(receipts)),
            by_session: Arc::new(Mutex::new(by_session)),
            write_lock: Arc::new(Mutex::new(())),
            #[cfg(test)]
            fail_writes: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        })
    }

    #[cfg(test)]
    pub(super) fn set_fail_writes(&self, fail: bool) {
        self.fail_writes
            .store(fail, std::sync::atomic::Ordering::Release);
    }

    #[cfg(test)]
    pub fn open(directory: &Path) -> Result<Self, Error> {
        let storage = super::store::Store::open_test_sqlite(directory, "decision-test")?;
        super::store::run_sync(Self::open_with_storage(storage, "owner", "decision-test"))
    }

    pub fn record(&self, kind: &str, id: &str, value: &Value) -> Result<(), Error> {
        let key = format!("{kind}:{id}");
        if key.len() > 256 {
            return Err(invalid("interaction receipt identity exceeds limit"));
        }
        bounded(value, 16 * 1024)?;
        let _write = self
            .write_lock
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        {
            let receipts = self
                .receipts
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some(previous) = receipts.get(&key) {
                return if previous == value {
                    Ok(())
                } else {
                    Err(invalid("interaction outcome is immutable"))
                };
            }
        }
        #[cfg(test)]
        if self.fail_writes.load(std::sync::atomic::Ordering::Acquire) {
            return Err(Error::Io(std::io::Error::other(
                "injected decision store failure",
            )));
        }
        let bytes = serde_json::to_vec(value)?;
        let row = InteractionReceiptRow {
            owner: self.owner.clone(),
            session_id: self.session_id.clone(),
            kind: "decision".into(),
            decision_id: key.clone(),
            invocation: None,
            input_hash: Digest32::of_bytes(&bytes),
            status: "settled".into(),
            outcome_bytes: Some(bytes),
        };
        let storage = self.storage.clone();
        super::store::run_sync(async move {
            storage
                .backend()
                .record_interaction_receipt(row)
                .await
                .map_err(map_store_error)
        })?;
        self.receipts
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(key.clone(), value.clone());
        if let Some(session_id) = value.get("session_id").and_then(Value::as_str) {
            let mut by_session = self
                .by_session
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            by_session
                .entry(session_id.to_owned())
                .or_default()
                .push(key);
        }
        Ok(())
    }

    #[cfg(test)]
    pub async fn record_async(&self, kind: &str, id: &str, value: &Value) -> Result<(), Error> {
        let store = self.clone();
        let kind = kind.to_owned();
        let id = id.to_owned();
        let value = value.clone();
        tokio::task::spawn_blocking(move || store.record(&kind, &id, &value))
            .await
            .map_err(|error| {
                Error::protocol_with_private_reason(
                    "interaction receipt worker failed",
                    error.to_string(),
                )
            })?
    }

    pub fn get(&self, kind: &str, id: &str) -> Option<Value> {
        self.receipts
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&format!("{kind}:{id}"))
            .cloned()
    }

    pub fn for_session(&self, kind: &str, session_id: &str) -> Vec<Value> {
        let prefix = format!("{kind}:");
        let keys = self
            .by_session
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(session_id)
            .cloned()
            .unwrap_or_default();
        let receipts = self
            .receipts
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        keys.into_iter()
            .filter(|key| key.starts_with(&prefix))
            .filter_map(|key| receipts.get(&key).cloned())
            .collect()
    }
}
