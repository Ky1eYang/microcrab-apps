//! OS Keychain persistence for Bearer tokens and 32-byte CSPRNG Vault seeds.
//! Never silently falls back to plaintext files on disk.
//! On Linux without Secret Service, returns KeychainError::Unavailable so the UI
//! can prompt the user for explicit session-memory-only consent.

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

pub const KEYCHAIN_SERVICE: &str = "site.zhihou.microcrab.desktop";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum KeychainStatus {
    Available,
    Unavailable { reason: String },
}

#[derive(Debug, thiserror::Error)]
pub enum KeychainError {
    #[error("OS keychain unavailable: {0}")]
    Unavailable(String),
    #[error("keychain operation failed: {0}")]
    Operation(String),
    #[error("user has not consented to session-memory-only secret storage")]
    ConsentRequired,
}

#[derive(Clone)]
pub struct SecretStore {
    status: Arc<RwLock<KeychainStatus>>,
    memory_only_consented: Arc<RwLock<bool>>,
    memory: Arc<RwLock<HashMap<String, String>>>,
}

impl Default for SecretStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SecretStore {
    pub fn new() -> Self {
        let probe = Self::probe_os_keychain();
        Self {
            status: Arc::new(RwLock::new(probe)),
            memory_only_consented: Arc::new(RwLock::new(false)),
            memory: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Create a store explicitly marked unavailable (used for testing consent gating).
    #[cfg(test)]
    pub fn new_unavailable(reason: &str) -> Self {
        Self {
            status: Arc::new(RwLock::new(KeychainStatus::Unavailable {
                reason: reason.to_owned(),
            })),
            memory_only_consented: Arc::new(RwLock::new(false)),
            memory: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    fn probe_os_keychain() -> KeychainStatus {
        match keyring::Entry::new(KEYCHAIN_SERVICE, "__microcrab_probe__") {
            Ok(entry) => match entry.get_password() {
                Ok(_) | Err(keyring::Error::NoEntry) => KeychainStatus::Available,
                Err(keyring::Error::PlatformFailure(e)) => KeychainStatus::Unavailable {
                    reason: format!("Secret Service / Keychain unavailable: {e}"),
                },
                Err(keyring::Error::NoStorageAccess(e)) => KeychainStatus::Unavailable {
                    reason: format!("No keychain storage access: {e}"),
                },
                Err(other) => KeychainStatus::Unavailable {
                    reason: other.to_string(),
                },
            },
            Err(err) => KeychainStatus::Unavailable {
                reason: err.to_string(),
            },
        }
    }

    pub fn status(&self) -> KeychainStatus {
        self.status
            .read()
            .map(|g| g.clone())
            .unwrap_or(KeychainStatus::Unavailable {
                reason: "lock poisoned".into(),
            })
    }

    pub fn memory_only_consented(&self) -> bool {
        self.memory_only_consented
            .read()
            .map(|g| *g)
            .unwrap_or(false)
    }

    pub fn accept_memory_only_consent(&self) {
        if let Ok(mut g) = self.memory_only_consented.write() {
            *g = true;
        }
    }

    pub fn set_secret(&self, account: &str, value: &str) -> Result<(), KeychainError> {
        if matches!(self.status(), KeychainStatus::Available) {
            if let Ok(entry) = keyring::Entry::new(KEYCHAIN_SERVICE, account) {
                if entry.set_password(value).is_ok() {
                    if let Ok(mut mem) = self.memory.write() {
                        mem.insert(account.to_owned(), value.to_owned());
                    }
                    return Ok(());
                }
            }
        }
        if !self.memory_only_consented() {
            return Err(KeychainError::ConsentRequired);
        }
        if let Ok(mut mem) = self.memory.write() {
            mem.insert(account.to_owned(), value.to_owned());
        }
        Ok(())
    }

    pub fn get_secret(&self, account: &str) -> Result<Option<String>, KeychainError> {
        if let Ok(mem) = self.memory.read() {
            if let Some(v) = mem.get(account) {
                return Ok(Some(v.clone()));
            }
        }
        if matches!(self.status(), KeychainStatus::Available) {
            if let Ok(entry) = keyring::Entry::new(KEYCHAIN_SERVICE, account) {
                match entry.get_password() {
                    Ok(v) => {
                        if let Ok(mut mem) = self.memory.write() {
                            mem.insert(account.to_owned(), v.clone());
                        }
                        return Ok(Some(v));
                    }
                    Err(keyring::Error::NoEntry) => return Ok(None),
                    Err(e) => return Err(KeychainError::Operation(e.to_string())),
                }
            }
        }
        Ok(None)
    }

    pub fn delete_secret(&self, account: &str) {
        if let Ok(mut mem) = self.memory.write() {
            mem.remove(account);
        }
        if matches!(self.status(), KeychainStatus::Available) {
            if let Ok(entry) = keyring::Entry::new(KEYCHAIN_SERVICE, account) {
                let _ = entry.delete_credential();
            }
        }
    }

    pub fn ensure_vault_seed(&self, scope: &str) -> Result<String, KeychainError> {
        let account = format!("vault-seed:{scope}");
        if let Some(existing) = self.get_secret(&account)? {
            return Ok(existing);
        }
        let mut raw = [0u8; 32];
        getrandom::fill(&mut raw).map_err(|e| KeychainError::Operation(format!("CSPRNG: {e}")))?;
        let encoded = STANDARD.encode(raw);
        self.set_secret(&account, &encoded)?;
        Ok(encoded)
    }

    pub fn bearer_account(server_id: &str) -> String {
        format!("bearer:{server_id}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_keychain_requires_explicit_consent_before_memory_storage() {
        let store = SecretStore::new_unavailable("no secret service");
        assert!(matches!(store.status(), KeychainStatus::Unavailable { .. }));
        assert!(!store.memory_only_consented());

        let err = store.set_secret("bearer:s1", "jwt").unwrap_err();
        assert!(matches!(err, KeychainError::ConsentRequired));

        store.accept_memory_only_consent();
        store.set_secret("bearer:s1", "jwt").unwrap();
        assert_eq!(store.get_secret("bearer:s1").unwrap().as_deref(), Some("jwt"));

        let seed1 = store.ensure_vault_seed("s1:owner1").unwrap();
        let seed2 = store.ensure_vault_seed("s1:owner1").unwrap();
        assert_eq!(seed1, seed2);
        assert_eq!(STANDARD.decode(&seed1).unwrap().len(), 32);
    }
}
