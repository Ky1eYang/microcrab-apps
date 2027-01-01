//! Authoritative per-session client tool store backed by `AppStorage`
//! (`client_catalogs`, `client_calls`, and `interaction_receipts` with `kind = "secret_op"`).
use super::model::{CallRecord, CallStatus, Catalog, Durable, SecretOperation, identifier};
use crate::storage::app::AppStorage;
use crate::storage::domain::client_tools::{
    ClientCallRow, ClientCatalogRow, InteractionReceiptRow,
};
use crate::storage::orchestrator::map_store_error;
use microcrab_session::Error;
use microcrab_storage::ir::{Digest32, OwnerScope};
#[cfg(test)]
use microcrab_storage::ir::{SessionScope, SessionStateKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[cfg(test)]
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) enum ClientToolWalEntry {
    Catalogs {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        configured: Option<Catalog>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        staged: Option<Catalog>,
        catalogs: Vec<Catalog>,
    },
    Calls(Vec<CallRecord>),
    SecretOp(SecretOperation),
    Batch {
        calls: Vec<CallRecord>,
        secret_ops: Vec<SecretOperation>,
    },
}

fn call_status_str(status: CallStatus) -> &'static str {
    match status {
        CallStatus::Pending => "pending",
        CallStatus::Paused => "paused",
        CallStatus::Completed => "completed",
        CallStatus::Failed => "failed",
        CallStatus::Interrupted => "interrupted",
        CallStatus::Cancelled => "cancelled",
        CallStatus::Deadline => "deadline",
    }
}

fn parse_digest(hex: &str) -> Digest32 {
    Digest32::from_hex(hex).unwrap_or_else(|_| Digest32::of_bytes(hex.as_bytes()))
}

fn secret_status_rank(status: &str) -> u8 {
    match status {
        "committing" => 1,
        "completed" | "failed" | "interrupted" => 2,
        _ => 0,
    }
}

pub(super) fn run_sync<T: Send + 'static>(
    fut: impl std::future::Future<Output = T> + Send + 'static,
) -> T {
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("sync bridge runtime");
            rt.block_on(fut)
        })
        .join()
        .expect("sync bridge worker")
    } else {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("sync bridge runtime");
        rt.block_on(fut)
    }
}

#[derive(Clone)]
pub(super) struct Store {
    revisions: std::sync::Arc<tokio::sync::Mutex<BTreeMap<String, u64>>>,
    storage: AppStorage,
    owner: String,
    session_id: String,
    #[cfg(test)]
    fail_writes: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Store {
    pub(super) fn from_storage(
        storage: AppStorage,
        owner: impl Into<String>,
        session_id: impl Into<String>,
    ) -> Result<Self, Error> {
        let session_id = session_id.into();
        identifier(&session_id)?;
        let owner = owner.into();
        OwnerScope::new(&owner).map_err(map_store_error)?;
        Ok(Self {
            revisions: Default::default(),
            storage,
            owner,
            session_id,
            #[cfg(test)]
            fail_writes: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        })
    }

    #[cfg(test)]
    pub(super) fn set_fail_writes(&self, fail: bool) {
        self.fail_writes
            .store(fail, std::sync::atomic::Ordering::Release);
    }

    pub async fn open_with_storage(
        storage: AppStorage,
        owner: impl Into<String>,
        session_id: &str,
    ) -> Result<(Self, Durable), Error> {
        let store = Self::from_storage(storage, owner, session_id)?;
        let durable = store.load_durable().await?;
        Ok((store, durable))
    }

    #[cfg(test)]
    pub(super) fn open_test_sqlite(root: &Path, session_id: &str) -> Result<AppStorage, Error> {
        identifier(session_id)?;
        std::fs::create_dir_all(root)?;
        #[cfg(feature = "storage-sqlite")]
        let storage = {
            let db = root.join("client_tools_test.sqlite");
            AppStorage::open_sqlite(&db, "client-tools-test", 1024 * 1024)
                .map_err(map_store_error)?
        };
        #[cfg(all(not(feature = "storage-sqlite"), feature = "storage-file"))]
        let storage = AppStorage::open_file(root, "client-tools-test", 1024 * 1024)
            .map_err(map_store_error)?;
        #[cfg(all(not(feature = "storage-sqlite"), not(feature = "storage-file")))]
        let storage = AppStorage::open_memory("client-tools-test", 1024 * 1024);
        let scope = SessionScope {
            owner: "owner".into(),
            root_session: session_id.to_owned(),
            session_id: session_id.to_owned(),
            parent_session: None,
            project_id: None,
        };
        let storage_c = storage.clone();
        let owner = OwnerScope::new("owner").map_err(map_store_error)?;
        let sid = session_id.to_owned();
        run_sync(async move {
            if storage_c
                .backend()
                .get_session(&owner, &sid)
                .await
                .map_err(map_store_error)?
                .is_none()
            {
                storage_c
                    .backend()
                    .upsert_directory_session(
                        scope,
                        None,
                        String::new(),
                        None,
                        false,
                        SessionStateKind::Creating,
                        true,
                        0,
                        0,
                        b"{}".to_vec().into(),
                        0,
                        0,
                    )
                    .await
                    .map_err(map_store_error)?;
            }
            Ok::<_, Error>(())
        })?;
        Ok(storage)
    }

    #[cfg(test)]
    pub fn open_readonly(root: &Path, session_id: &str) -> Result<(Self, Durable), Error> {
        identifier(session_id)?;
        #[cfg(feature = "storage-sqlite")]
        let storage = {
            let db = root.join("client_tools_test.sqlite");
            AppStorage::open_sqlite_readonly(&db, "client-tools-test", 1024 * 1024)
                .map_err(map_store_error)?
        };
        #[cfg(all(not(feature = "storage-sqlite"), feature = "storage-file"))]
        let storage = AppStorage::open_file_readonly(root, "client-tools-test", 1024 * 1024)
            .map_err(map_store_error)?;
        #[cfg(all(not(feature = "storage-sqlite"), not(feature = "storage-file")))]
        {
            let _ = root;
            return Err(map_store_error(
                microcrab_storage::ir::StoreError::Unsupported(
                    "no local durable storage compiled".into(),
                ),
            ));
        }
        #[cfg(any(feature = "storage-sqlite", feature = "storage-file"))]
        {
            let store = Self {
                revisions: Default::default(),
                storage,
                owner: "owner".to_owned(),
                session_id: session_id.to_owned(),
                fail_writes: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            };
            let store_c = store.clone();
            let durable = run_sync(async move { store_c.load_durable().await })?;
            Ok((store, durable))
        }
    }

    #[cfg(test)]
    pub fn open(root: &Path, session_id: &str) -> Result<(Self, Durable), Error> {
        let storage = Self::open_test_sqlite(root, session_id)?;
        let store = Self {
            revisions: Default::default(),
            storage,
            owner: "owner".to_owned(),
            session_id: session_id.to_owned(),
            fail_writes: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let store_c = store.clone();
        let durable = run_sync(async move { store_c.load_durable().await })?;
        Ok((store, durable))
    }

    pub(super) async fn load_durable(&self) -> Result<Durable, Error> {
        let owner = OwnerScope::new(&self.owner).map_err(map_store_error)?;
        let backend = self.storage.backend();
        let catalog_rows = backend
            .list_client_catalogs(&owner, &self.session_id)
            .await
            .map_err(map_store_error)?;
        let mut durable = Durable::default();
        for row in catalog_rows {
            let catalog: Catalog = decode_catalog_bytes(&row.definitions_bytes, "catalogs")?;
            if row.configured {
                durable.configured = Some(catalog.clone());
            }
            if row.staged {
                durable.staged = Some(catalog.clone());
            }
            if !durable
                .catalogs
                .iter()
                .any(|c| c.epoch == catalog.epoch && c.digest == catalog.digest)
            {
                durable.catalogs.push(catalog);
            }
        }
        let call_rows = backend
            .list_client_calls(&owner, &self.session_id)
            .await
            .map_err(map_store_error)?;
        let mut revisions = BTreeMap::new();
        for row in call_rows {
            let mut request: serde_json::Map<String, serde_json::Value> =
                serde_json::from_slice(&row.request_bytes)?;
            let flags: serde_json::Map<String, serde_json::Value> =
                serde_json::from_slice(&row.flags_bytes)?;
            request.extend(flags);
            request.insert("status".into(), row.status.into());
            if let Some(bytes) = row.outcome_bytes {
                request.insert("result".into(), serde_json::from_slice(&bytes)?);
            }
            let call: CallRecord = serde_json::from_value(serde_json::Value::Object(request))?;
            revisions.insert(row.invocation, row.rev);
            durable.calls.push(call);
        }
        *self.revisions.lock().await = revisions;
        let secret_rows = backend
            .list_interaction_receipts(&owner, &self.session_id, Some("secret_operation"))
            .await
            .map_err(map_store_error)?;
        let mut best: BTreeMap<String, SecretOperation> = BTreeMap::new();
        for row in secret_rows {
            {
                let (id, _) = row
                    .decision_id
                    .rsplit_once(':')
                    .ok_or_else(|| Error::audit("invalid secret receipt identity"))?;
                let op = SecretOperation {
                    operation_id: id.into(),
                    invocation_id: row
                        .invocation
                        .ok_or_else(|| Error::audit("missing secret invocation"))?,
                    status: row.status,
                };
                let replace = best.get(&op.operation_id).is_none_or(|prev| {
                    secret_status_rank(&op.status) >= secret_status_rank(&prev.status)
                });
                if replace {
                    best.insert(op.operation_id.clone(), op);
                }
            }
        }
        durable.secret_operations = best.into_values().collect();
        Ok(durable)
    }

    pub async fn commit_entry_async(&self, entry: ClientToolWalEntry) -> Result<(), Error> {
        #[cfg(test)]
        if self.fail_writes.load(std::sync::atomic::Ordering::Acquire) {
            return Err(Error::Io(std::io::Error::other(
                "injected client tool store failure",
            )));
        }
        let backend = self.storage.backend();
        match entry {
            ClientToolWalEntry::Catalogs {
                configured,
                staged,
                catalogs,
            } => {
                let mut rows: BTreeMap<(u64, String), (Catalog, bool, bool)> = BTreeMap::new();
                for cat in catalogs {
                    rows.entry((cat.epoch, cat.digest.clone()))
                        .or_insert((cat, false, false));
                }
                if let Some(cat) = configured {
                    let e = rows
                        .entry((cat.epoch, cat.digest.clone()))
                        .or_insert((cat, false, false));
                    e.1 = true;
                }
                if let Some(cat) = staged {
                    let e = rows
                        .entry((cat.epoch, cat.digest.clone()))
                        .or_insert((cat, false, false));
                    e.2 = true;
                }
                for (_, (cat, is_cfg, is_stg)) in rows {
                    let bytes = serde_json::to_vec(&cat)?;
                    backend
                        .put_client_catalog(ClientCatalogRow {
                            owner: self.owner.clone(),
                            session_id: self.session_id.clone(),
                            epoch: cat.epoch,
                            digest: parse_digest(&cat.digest),
                            definitions_bytes: bytes,
                            configured: is_cfg,
                            staged: is_stg,
                        })
                        .await
                        .map_err(map_store_error)?;
                }
            }
            ClientToolWalEntry::Calls(calls) => self.persist_batch(calls, Vec::new()).await?,
            ClientToolWalEntry::SecretOp(op) => self.persist_batch(Vec::new(), vec![op]).await?,
            ClientToolWalEntry::Batch { calls, secret_ops } => {
                self.persist_batch(calls, secret_ops).await?
            }
        }
        Ok(())
    }

    async fn persist_batch(
        &self,
        calls: Vec<CallRecord>,
        secret_ops: Vec<SecretOperation>,
    ) -> Result<(), Error> {
        let mut revisions = self.revisions.lock().await;
        let mut changed = BTreeMap::new();
        let mut rows = Vec::new();
        for call in calls {
            let raw = serde_json::to_value(&call)?;
            let serde_json::Value::Object(object) = raw else {
                return Err(Error::audit("invalid call record"));
            };
            // Canonical BTreeMap ordering avoids serde_json/preserve_order IndexMap
            // swap_remove changing immutable request_bytes across Option transitions.
            let mut request = BTreeMap::new();
            let mut flags = BTreeMap::new();
            for (key, value) in object {
                match key.as_str() {
                    "result" | "status" => {}
                    "execution_id" | "settled_at_ms" | "error" | "failure" | "reclaimable"
                    | "prepared" | "timeout_applied" | "history_anchor" | "blocking_mode"
                    | "timeout_result" | "deadline_ms" | "responder_socket" => {
                        flags.insert(key, value);
                    }
                    _ => {
                        request.insert(key, value);
                    }
                }
            }
            let rev = revisions
                .get(&call.invocation_id)
                .copied()
                .unwrap_or(0)
                .checked_add(1)
                .ok_or_else(|| Error::protocol("client revision exhausted"))?;
            if changed.insert(call.invocation_id.clone(), rev).is_some() {
                return Err(Error::protocol("duplicate invocation in batch"));
            }
            rows.push(ClientCallRow {
                owner: self.owner.clone(),
                session_id: self.session_id.clone(),
                invocation: call.invocation_id.clone(),
                epoch: call.epoch,
                catalog: parse_digest(&call.catalog_digest),
                call_id: call.call_id.clone(),
                attempt: call.invocation_id.clone(),
                status: call_status_str(call.status).into(),
                rev,
                request_bytes: serde_json::to_vec(&request)?,
                outcome_bytes: call.result.as_ref().map(serde_json::to_vec).transpose()?,
                created_ms: call.created_at_ms,
                deadline_ms: call.deadline_ms,
                settled_ms: call.settled_at_ms,
                flags_bytes: serde_json::to_vec(&flags)?,
            });
        }
        let mut receipts = Vec::new();
        for op in secret_ops {
            let input_hash = Digest32::of_bytes(&serde_json::to_vec(&op)?);
            receipts.push(InteractionReceiptRow {
                owner: self.owner.clone(),
                session_id: self.session_id.clone(),
                kind: "secret_operation".into(),
                decision_id: format!("{}:{}", op.operation_id, op.status),
                invocation: Some(op.invocation_id),
                input_hash,
                status: op.status,
                outcome_bytes: None,
            });
        }
        self.storage
            .backend()
            .commit_client_batch(rows, receipts)
            .await
            .map_err(|err| match err {
                microcrab_storage::ir::StoreError::SessionRetired(_) => Error::Closed,
                other => map_store_error(other),
            })?;
        revisions.extend(changed);
        Ok(())
    }

    #[cfg(test)]
    pub fn commit_entry(&self, entry: &ClientToolWalEntry) -> Result<(), Error> {
        let store = self.clone();
        let entry = entry.clone();
        run_sync(async move { store.commit_entry_async(entry).await })
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(super) fn storage(&self) -> &AppStorage {
        &self.storage
    }
}

fn decode_catalog_bytes(bytes: &[u8], location: &str) -> Result<Catalog, Error> {
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|error| Error::Config(format!("client_catalogs.{location}: {error}").into()))?;
    decode_catalog(&value, location)?;
    serde_json::from_value(value)
        .map_err(|error| Error::Config(format!("client_catalogs.{location}: {error}").into()))
}

#[cfg(test)]
fn decode(bytes: &[u8]) -> Result<Durable, Error> {
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|error| Error::Config(format!("client_tools.json: {error}").into()))?;
    for field in ["configured", "staged"] {
        if let Some(catalog) = value.get(field).filter(|v| !v.is_null()) {
            decode_catalog(catalog, field)?;
        }
    }
    if let Some(catalogs) = value.get("catalogs").and_then(|v| v.as_array()) {
        for (index, catalog) in catalogs.iter().enumerate() {
            decode_catalog(catalog, &format!("catalogs[{index}]"))?;
        }
    }
    serde_json::from_value(value)
        .map_err(|error| Error::Config(format!("client_tools.json: {error}").into()))
}

fn decode_catalog(value: &serde_json::Value, location: &str) -> Result<(), Error> {
    if let Some(definitions) = value.get("definitions").and_then(|v| v.as_array()) {
        for (index, definition) in definitions.iter().enumerate() {
            if let Some(permissions) = definition.get("permissions").and_then(|v| v.as_array()) {
                for (rule_index, permission) in permissions.iter().enumerate() {
                    serde_json::from_value::<microcrab_permission::Permission>(permission.clone())
                        .map_err(|error| {
                            Error::Config(
                                format!(
                                    "client_tools.json.{location}.definitions[{index}].permissions[{rule_index}]: {error}"
                                )
                                .into(),
                            )
                        })?;
                }
            }
        }
    }
    let catalog: Catalog = serde_json::from_value(value.clone())
        .map_err(|error| Error::Config(format!("client_tools.json.{location}: {error}").into()))?;
    super::model::validate_catalog(&catalog.definitions).map_err(|error| {
        Error::Config(format!("client_tools.json.{location}.definitions: {error}").into())
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn legacy_store() -> Vec<u8> {
        serde_json::to_vec(&json!({
            "catalogs": [{"epoch": 0, "digest": "a".repeat(64), "definitions": [{
                "name": "lookup", "description": "lookup", "parameters": {},
                "permissions": [{"capability": "tool_invoke", "action": "allow"}]
            }]}], "calls": []
        }))
        .unwrap()
    }

    #[test]
    fn legacy_catalog_error_names_the_exact_rule_and_field() {
        let error = decode(&legacy_store()).unwrap_err().to_string();
        assert!(error.contains("catalogs[0].definitions[0].permissions[0]"));
        assert!(error.contains("capability"));
        assert!(decode(br#"{"catalogs":[],"calls":[]}"#).is_ok());
    }
}
