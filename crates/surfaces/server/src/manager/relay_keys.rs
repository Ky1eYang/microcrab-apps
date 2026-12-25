//! Durable relay-only credential authority backed by the single `AppStorage` instance.
//! Browser principals never enter this store.
#[cfg(test)]
mod tests;

use crate::storage::app::AppStorage;
use crate::storage::orchestrator::relay_keys::AppRelayKeyStore;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use microcrab_session::Error;
use microcrab_storage::ModelSelection;
use microcrab_storage::ir::StoreError;
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio::sync::Semaphore;

const KEY_PREFIX: &str = "mc_sk_";
const SECRET_BYTES: usize = 32;
const MAX_KEYS_PER_OWNER: usize = 128;
const MAX_RECORD_BYTES: usize = 16 * 1024;
const MAX_PROVIDERS: usize = 32;

#[derive(Debug, thiserror::Error)]
pub(crate) enum KeyError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("Relay key not found")]
    NotFound,
    #[error("Relay key revision changed")]
    Conflict,
    #[error("Relay key retention limit reached")]
    Capacity,
    #[error("Relay key authority is busy")]
    Busy,
    #[error("Relay key authority is closed")]
    Closed,
    #[error("Relay key random generation failed")]
    Random,
    #[error("Relay key storage invariant failed: {0}")]
    Storage(String),
    #[error("Relay key storage JSON failed")]
    Json(#[from] serde_json::Error),
}

fn map_key_err(err: StoreError) -> KeyError {
    match err {
        StoreError::NotFound(_) => KeyError::NotFound,
        StoreError::Conflict(_) => KeyError::Conflict,
        StoreError::ExhaustedBudget(_) => KeyError::Capacity,
        other => KeyError::Storage(other.to_string()),
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct KeyMetadata {
    pub id: String,
    pub name: String,
    pub key_prefix: String,
    pub enabled: bool,
    pub revoked: bool,
    pub allowed_providers: Option<Vec<String>>,
    pub default_model_selection: Option<ModelSelection>,
    pub created_at_ms: u64,
    #[serde(default)]
    pub last_used_at_ms: Option<u64>,
    #[serde(default)]
    pub request_count: u64,
    pub revision: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Credential {
    pub owner: String,
    pub key: KeyMetadata,
}

#[derive(Serialize)]
pub(crate) struct CreatedKey {
    pub key: KeyMetadata,
    pub secret: String,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateKey {
    name: Option<String>,
    enabled: Option<bool>,
    allowed_providers: Option<Vec<String>>,
    default_model_selection: Option<ModelSelection>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateKey {
    expected_revision: u64,
    name: Option<String>,
    enabled: Option<bool>,
    #[serde(default, deserialize_with = "nullable_patch")]
    allowed_providers: Option<Option<Vec<String>>>,
    #[serde(default, deserialize_with = "nullable_patch")]
    default_model_selection: Option<Option<ModelSelection>>,
}

fn nullable_patch<'de, D, T>(input: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(input).map(Some)
}

pub(super) enum Change {
    Update(UpdateKey),
}
impl Change {
    fn apply(self, key: &mut KeyMetadata) -> Result<(), KeyError> {
        let Self::Update(update) = self;
        if key.revision != update.expected_revision || key.revoked {
            return Err(KeyError::Conflict);
        }
        if let Some(name) = update.name {
            key.name = name;
        }
        if let Some(enabled) = update.enabled {
            key.enabled = enabled;
        }
        if let Some(allowed_providers) = update.allowed_providers {
            key.allowed_providers = allowed_providers;
        }
        if let Some(default_model_selection) = update.default_model_selection {
            key.default_model_selection = default_model_selection;
        }
        validate_metadata(key)?;
        key.revision = key.revision.checked_add(1).ok_or(KeyError::Conflict)?;
        Ok(())
    }
}

fn valid_label(value: &str, max_bytes: usize) -> bool {
    !value.trim().is_empty()
        && value.len() <= max_bytes
        && !value.contains(KEY_PREFIX)
        && !value.chars().any(char::is_control)
}

fn valid_provider_id(value: &str) -> bool {
    valid_label(value, 128) && !value.contains('/')
}

fn validate_metadata(key: &KeyMetadata) -> Result<(), KeyError> {
    if !valid_label(&key.name, 128) {
        return Err(KeyError::Invalid("Invalid relay key name"));
    }
    if let Some(providers) = &key.allowed_providers
        && (providers.len() > MAX_PROVIDERS
            || providers.iter().enumerate().any(|(index, provider)| {
                !valid_provider_id(provider) || providers[..index].contains(provider)
            }))
    {
        return Err(KeyError::Invalid("Invalid allowed provider list"));
    }
    if let Some(selection) = &key.default_model_selection {
        if !valid_provider_id(&selection.provider_id)
            || !valid_label(&selection.model, 256)
            || selection
                .variant
                .as_deref()
                .is_some_and(|v| v != "default" && !valid_label(v, 64))
        {
            return Err(KeyError::Invalid("Invalid default relay model selection"));
        }
        if key
            .allowed_providers
            .as_ref()
            .is_some_and(|providers| !providers.contains(&selection.provider_id))
        {
            return Err(KeyError::Invalid(
                "Default relay provider is outside the key scope",
            ));
        }
    }
    Ok(())
}

fn digest(secret: &str) -> Option<[u8; 32]> {
    let encoded = secret.strip_prefix(KEY_PREFIX)?;
    if encoded.len() != 43 {
        return None;
    }
    let mut bytes = [0; SECRET_BYTES];
    if URL_SAFE_NO_PAD.decode_slice(encoded, &mut bytes).ok()? != SECRET_BYTES {
        return None;
    }
    Some(Sha256::digest(secret.as_bytes()).into())
}

fn encode(value: &Credential) -> Result<Vec<u8>, KeyError> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(KeyError::Invalid(
            "Relay key metadata exceeds storage limits",
        ));
    }
    Ok(bytes)
}

fn decode(bytes: &[u8]) -> Result<Credential, KeyError> {
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(KeyError::Storage("oversized record".into()));
    }
    Ok(serde_json::from_slice(bytes)?)
}

#[derive(Clone)]
pub(crate) struct RelayKeys {
    permits: Arc<Semaphore>,
    store: AppRelayKeyStore,
}

impl RelayKeys {
    pub(super) fn open_with_storage(storage: AppStorage) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(16)),
            store: AppRelayKeyStore::new(storage),
        }
    }

    #[cfg(test)]
    async fn open_at(
        storage: crate::config::Storage,
        data_dir: std::path::PathBuf,
    ) -> Result<Self, KeyError> {
        let app_storage = match storage {
            #[cfg(feature = "storage-file")]
            crate::config::Storage::File => {
                AppStorage::open_file(&data_dir, "relay-test", 1024 * 1024).map_err(map_key_err)?
            }
            #[cfg(feature = "storage-sqlite")]
            crate::config::Storage::Sqlite => {
                AppStorage::open_sqlite(data_dir.join("storage.sqlite"), "relay-test", 1024 * 1024)
                    .map_err(map_key_err)?
            }
            #[allow(unreachable_patterns)]
            _ => {
                return Err(KeyError::Storage(
                    "storage backend not compiled for test".into(),
                ));
            }
        };
        Ok(Self::open_with_storage(app_storage))
    }

    fn admit(&self) -> Result<tokio::sync::OwnedSemaphorePermit, KeyError> {
        self.permits
            .clone()
            .try_acquire_owned()
            .map_err(|error| match error {
                tokio::sync::TryAcquireError::Closed => KeyError::Closed,
                tokio::sync::TryAcquireError::NoPermits => KeyError::Busy,
            })
    }

    pub(super) async fn close(&self) -> Result<(), Error> {
        self.permits.close();
        self.store
            .close()
            .await
            .map_err(crate::storage::orchestrator::map_store_error)
    }

    pub(crate) async fn lookup(&self, secret: &str) -> Result<Option<Credential>, KeyError> {
        let _permit = self.admit()?;
        let Some(hash) = digest(secret) else {
            return Ok(None);
        };
        let Some(row) = self.store.lookup(&hash).await.map_err(map_key_err)? else {
            return Ok(None);
        };
        let credential = decode(&row.credential_bytes)?;
        Ok(Some(credential).filter(|found| found.key.enabled && !found.key.revoked))
    }

    pub(crate) async fn list(&self, owner: &str) -> Result<Vec<KeyMetadata>, KeyError> {
        let _permit = self.admit()?;
        let rows = self
            .store
            .list(owner, MAX_KEYS_PER_OWNER)
            .await
            .map_err(map_key_err)?;
        let mut keys = Vec::with_capacity(rows.len());
        for row in rows {
            let cred = decode(&row.credential_bytes)?;
            if !cred.key.revoked {
                keys.push(cred.key);
            }
        }
        keys.sort_unstable_by(|a, b| (b.created_at_ms, &b.id).cmp(&(a.created_at_ms, &a.id)));
        Ok(keys)
    }

    pub(crate) async fn create(
        &self,
        owner: &str,
        request: CreateKey,
    ) -> Result<CreatedKey, KeyError> {
        let _permit = self.admit()?;
        let mut random = [0u8; SECRET_BYTES];
        getrandom::fill(&mut random).map_err(|_| KeyError::Random)?;
        let secret = format!("{KEY_PREFIX}{}", URL_SAFE_NO_PAD.encode(random));
        let hash: [u8; 32] = Sha256::digest(secret.as_bytes()).into();
        let key = KeyMetadata {
            id: uuid::Uuid::new_v4().to_string(),
            name: request.name.unwrap_or_else(|| "Relay key".into()),
            key_prefix: secret[..12].to_owned(),
            enabled: request.enabled.unwrap_or(true),
            revoked: false,
            allowed_providers: request.allowed_providers,
            default_model_selection: request.default_model_selection,
            created_at_ms: super::now(),
            last_used_at_ms: None,
            request_count: 0,
            revision: 1,
        };
        validate_metadata(&key)?;
        let credential = Credential {
            owner: owner.to_owned(),
            key,
        };
        let bytes = encode(&credential)?;
        self.store
            .create(
                owner.to_owned(),
                credential.key.id.clone(),
                hash,
                1,
                bytes,
                MAX_KEYS_PER_OWNER,
            )
            .await
            .map_err(map_key_err)?;
        Ok(CreatedKey {
            key: credential.key,
            secret,
        })
    }

    pub(crate) async fn update(
        &self,
        owner: &str,
        id: &str,
        update: UpdateKey,
    ) -> Result<KeyMetadata, KeyError> {
        self.change(owner, id, Change::Update(update)).await
    }

    pub(crate) async fn revoke(
        &self,
        owner: &str,
        id: &str,
        expected_revision: u64,
    ) -> Result<(), KeyError> {
        let _permit = self.admit()?;
        if uuid::Uuid::parse_str(id)
            .ok()
            .is_none_or(|value| value.to_string() != id)
        {
            return Err(KeyError::NotFound);
        }
        self.store
            .delete(owner, id, expected_revision)
            .await
            .map_err(map_key_err)
    }

    /// Record a non-revision-bumping usage telemetry update for a key.
    pub(crate) async fn record_use(
        &self,
        owner: &str,
        id: &str,
        used_at_ms: u64,
    ) -> Result<(), KeyError> {
        let _permit = self.admit()?;
        self.store
            .touch(
                owner,
                id,
                Box::new(move |bytes| {
                    let mut cred = decode(&bytes).ok()?;
                    if cred.key.revoked {
                        return None;
                    }
                    cred.key.last_used_at_ms = Some(used_at_ms);
                    cred.key.request_count = cred.key.request_count.saturating_add(1);
                    encode(&cred).ok()
                }),
            )
            .await
            .map_err(map_key_err)?;
        Ok(())
    }

    async fn change(&self, owner: &str, id: &str, change: Change) -> Result<KeyMetadata, KeyError> {
        let _permit = self.admit()?;
        if uuid::Uuid::parse_str(id)
            .ok()
            .is_none_or(|value| value.to_string() != id)
        {
            return Err(KeyError::NotFound);
        }
        let rows = self
            .store
            .list(owner, MAX_KEYS_PER_OWNER)
            .await
            .map_err(map_key_err)?;
        let Some(row) = rows.into_iter().find(|r| r.key_id == id) else {
            return Err(KeyError::NotFound);
        };
        let mut credential = decode(&row.credential_bytes)?;
        let expected_rev = row.rev;
        change.apply(&mut credential.key)?;
        let bytes = encode(&credential)?;
        self.store
            .update(owner, id, expected_rev, bytes)
            .await
            .map_err(map_key_err)?;
        Ok(credential.key)
    }
}
