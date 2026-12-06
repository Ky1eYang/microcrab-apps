//! Bounded per-session durable file, shared by every Journal storage mode.
//! Replacement is written and synced before rename; memory advances only after
//! commit, so a persistence failure never acknowledges an unrecorded result.
use super::model::{CallRecord, Catalog, Durable, SecretOperation, identifier, invalid};
use microcrab_session::Error;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::Read,
    path::{Path, PathBuf},
};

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

#[derive(Clone)]
pub(super) struct Store {
    path: PathBuf,
    wal_path: PathBuf,
}
impl Store {
    pub fn open(root: &Path, session_id: &str) -> Result<(Self, Durable), Error> {
        identifier(session_id)?;
        let sessions = root.join("sessions");
        reject_symlink(&sessions)?;
        let directory = sessions.join(session_id);
        reject_symlink(&directory)?;
        std::fs::create_dir_all(&directory)?;
        let store = Self {
            path: directory.join("client_tools.json"),
            wal_path: directory.join("client_tools.wal"),
        };
        reject_symlink(&store.path)?;
        let mut durable = match std::fs::File::open(&store.path) {
            Ok(mut file) => {
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes)?;
                decode(&bytes)?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Durable::default(),
            Err(error) => return Err(error.into()),
        };
        let frames: Vec<ClientToolWalEntry> = crate::wal::read_frames(&store.wal_path)?;
        if !frames.is_empty() {
            let mut call_idx: HashMap<String, usize> = durable
                .calls
                .iter()
                .enumerate()
                .map(|(i, c)| (c.invocation_id.clone(), i))
                .collect();
            let mut op_idx: HashMap<String, usize> = durable
                .secret_operations
                .iter()
                .enumerate()
                .map(|(i, o)| (o.operation_id.clone(), i))
                .collect();
            let mut apply_calls = |calls: Vec<CallRecord>| {
                for call in calls {
                    if let Some(&idx) = call_idx.get(&call.invocation_id) {
                        durable.calls[idx] = call;
                    } else {
                        let idx = durable.calls.len();
                        call_idx.insert(call.invocation_id.clone(), idx);
                        durable.calls.push(call);
                    }
                }
            };
            let mut apply_op = |op: SecretOperation| {
                if let Some(&idx) = op_idx.get(&op.operation_id) {
                    durable.secret_operations[idx] = op;
                } else {
                    let idx = durable.secret_operations.len();
                    op_idx.insert(op.operation_id.clone(), idx);
                    durable.secret_operations.push(op);
                }
            };
            for frame in frames {
                match frame {
                    ClientToolWalEntry::Catalogs {
                        configured,
                        staged,
                        catalogs,
                    } => {
                        durable.configured = configured;
                        durable.staged = staged;
                        durable.catalogs = catalogs;
                    }
                    ClientToolWalEntry::Calls(calls) => apply_calls(calls),
                    ClientToolWalEntry::SecretOp(op) => apply_op(op),
                    ClientToolWalEntry::Batch { calls, secret_ops } => {
                        apply_calls(calls);
                        for op in secret_ops {
                            apply_op(op);
                        }
                    }
                }
            }
        }
        Ok((store, durable))
    }
    pub fn commit_entry(&self, entry: &ClientToolWalEntry) -> Result<(), Error> {
        reject_symlink(&self.path)?;
        if self.path.is_dir() {
            return Err(invalid("client tool store path cannot be a directory"));
        }
        if !self.path.try_exists()? {
            microcrab_app_bootstrap::fs::write_atomic(&self.path, b"{\"catalogs\":[],\"calls\":[]}")?;
        }
        crate::wal::append_frame(&self.wal_path, entry)?;
        Ok(())
    }
    pub async fn commit_entry_async(&self, entry: ClientToolWalEntry) -> Result<(), Error> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.commit_entry(&entry))
            .await
            .map_err(|_| invalid("client tool store worker failed"))?
    }
}

/// Decode only the current catalog schema. Historical failures leave the entire
/// per-session store untouched; callers isolate that Session rather than dropping
/// a catalog, replaying a call, or acknowledging replacement bytes.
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
    // Decode individual rules first so unknown legacy fields carry their exact
    // frozen location instead of a blanket catalog/store error.
    if let Some(definitions) = value.get("definitions").and_then(|v| v.as_array()) {
        for (index, definition) in definitions.iter().enumerate() {
            if let Some(permissions) = definition.get("permissions").and_then(|v| v.as_array()) {
                for (rule_index, permission) in permissions.iter().enumerate() {
                    serde_json::from_value::<microcrab_permission::Permission>(permission.clone())
                        .map_err(|error| Error::Config(format!(
                            "client_tools.json.{location}.definitions[{index}].permissions[{rule_index}]: {error}"
                        ).into()))?;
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

pub(super) fn reject_symlink(path: &Path) -> Result<(), Error> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if microcrab_app_bootstrap::fs::is_symlink_or_reparse(&metadata) => Err(invalid(
            "client tool storage paths cannot be symbolic links",
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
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

    #[test]
    fn incompatible_session_store_is_not_rewritten_and_does_not_poison_neighbor() {
        let root = std::env::temp_dir().join(format!(
            "microcrab-client-tools-history-{}",
            uuid::Uuid::new_v4()
        ));
        let directory = root.join("sessions").join("old-session");
        std::fs::create_dir_all(&directory).unwrap();
        let bytes = legacy_store();
        let path = directory.join("client_tools.json");
        std::fs::write(&path, &bytes).unwrap();
        assert!(Store::open(&root, "old-session").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert!(Store::open(&root, "healthy-session").is_ok());
        std::fs::remove_dir_all(root).unwrap();
    }
}
