//! Outcome-only durable receipts. Pending approvals are never restored.
#[cfg(test)]
#[path = "decision_tests.rs"]
mod tests;
use super::model::{bounded, invalid};
use microcrab_session::Error;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, hash_map::Entry},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

#[derive(Clone)]
pub(super) struct DecisionStore {
    path: PathBuf,
    wal_path: PathBuf,
    receipts: Arc<Mutex<HashMap<String, Value>>>,
    by_session: Arc<Mutex<HashMap<String, Vec<String>>>>,
    write_lock: Arc<Mutex<()>>,
}
impl DecisionStore {
    pub fn open(directory: &Path) -> Result<Self, Error> {
        let path = directory.join("interaction_outcomes.json");
        let wal_path = directory.join("interaction_outcomes.wal");
        super::store::reject_symlink(&path)?;
        let mut receipts: HashMap<String, Value> = match std::fs::File::open(&path) {
            Ok(mut file) => {
                use std::io::Read;
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes)?;
                let legacy: BTreeMap<String, Value> = serde_json::from_slice(&bytes)?;
                legacy.into_iter().collect()
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
            Err(error) => return Err(error.into()),
        };
        for (key, value) in crate::wal::read_frames::<(String, Value)>(&wal_path)? {
            match receipts.entry(key) {
                Entry::Vacant(entry) => {
                    entry.insert(value);
                }
                Entry::Occupied(entry) if entry.get() == &value => {}
                Entry::Occupied(_) => return Err(invalid("interaction outcome is immutable")),
            }
        }
        let mut by_session: HashMap<String, Vec<String>> = HashMap::new();
        for (key, value) in &receipts {
            if key.len() > 256 {
                return Err(invalid("interaction receipt identity exceeds limit"));
            }
            bounded(value, 16 * 1024)?;
            if let Some(session_id) = value.get("session_id").and_then(Value::as_str) {
                by_session
                    .entry(session_id.to_owned())
                    .or_default()
                    .push(key.clone());
            }
        }
        Ok(Self {
            path,
            wal_path,
            receipts: Arc::new(Mutex::new(receipts)),
            by_session: Arc::new(Mutex::new(by_session)),
            write_lock: Arc::new(Mutex::new(())),
        })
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
        super::store::reject_symlink(&self.path)?;
        if self.path.is_dir() {
            return Err(std::io::Error::other(
                "interaction receipt store path cannot be a directory",
            )
            .into());
        }
        crate::wal::append_frame(&self.wal_path, &(&key, value))?;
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
