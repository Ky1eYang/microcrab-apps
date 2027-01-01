//! Desktop application state: mutually exclusive work modes, multi-server profiles,
//! cookie-free Bearer tokens (backed by OS Keychain / consented session memory), and Vault keys.

use crate::keychain::{KeychainError, KeychainStatus, SecretStore};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkMode {
    LocalDaemon,
    RemoteServer,
}

impl Default for WorkMode {
    fn default() -> Self {
        // User-confirmed default on first launch: Local Daemon mode.
        Self::LocalDaemon
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerAuthState {
    SignedOut,
    WaitingBrowser {
        authorize_url: String,
        started_at_ms: u64,
        expires_at_ms: u64,
    },
    SignedIn {
        display_name: String,
        owner: String,
        expires_at: u64,
    },
    Failed {
        reason: String,
    },
    Expired {
        display_name: Option<String>,
    },
}

impl Default for ServerAuthState {
    fn default() -> Self {
        Self::SignedOut
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerProfile {
    pub id: String,
    pub label: String,
    /// Exact scheme + host (+ optional port), e.g. "https://mc.example.com"
    pub origin: String,
    /// Optional explicit Origin override for advanced setups
    #[serde(default)]
    pub custom_origin: Option<String>,
    /// Optional SHA-256 certificate fingerprint pin (hex)
    #[serde(default)]
    pub cert_sha256_pin: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerSecretMaterial {
    pub bearer_token: Option<String>,
    pub vault_key: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopSnapshot {
    pub work_mode: WorkMode,
    pub active_server_id: Option<String>,
    pub servers: Vec<ServerProfile>,
    pub auth_states: HashMap<String, ServerAuthState>,
    pub keychain_status: KeychainStatus,
    pub memory_only_consented: bool,
    pub daemon_status: String,
    pub daemon: Option<crate::daemon::DaemonInfo>,
}

#[derive(Default)]
struct InnerState {
    mode: WorkMode,
    active_server_id: Option<String>,
    servers: HashMap<String, ServerProfile>,
    auth_states: HashMap<String, ServerAuthState>,
    secrets: HashMap<String, ServerSecretMaterial>,
    daemon_status: String,
}

#[derive(Clone)]
pub struct DesktopState {
    inner: Arc<RwLock<InnerState>>,
    secret_store: SecretStore,
}

impl Default for DesktopState {
    fn default() -> Self {
        Self::new()
    }
}

impl DesktopState {
    pub fn new() -> Self {
        let mut inner = InnerState::default();
        inner.daemon_status = "stopped".into();
        Self {
            inner: Arc::new(RwLock::new(inner)),
            secret_store: SecretStore::new(),
        }
    }

    pub fn snapshot(&self) -> DesktopSnapshot {
        let g = self.inner.read().expect("state lock");
        let mut servers: Vec<ServerProfile> = g.servers.values().cloned().collect();
        servers.sort_by(|a, b| a.label.cmp(&b.label).then_with(|| a.id.cmp(&b.id)));
        DesktopSnapshot {
            work_mode: g.mode.clone(),
            active_server_id: g.active_server_id.clone(),
            servers,
            auth_states: g.auth_states.clone(),
            keychain_status: self.secret_store.status(),
            memory_only_consented: self.secret_store.memory_only_consented(),
            daemon_status: g.daemon_status.clone(),
            daemon: None,
        }
    }

    /// Local vault access never silently falls back to plaintext storage.
    pub fn local_vault_key(&self) -> Option<String> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let seed = self.secret_store.ensure_vault_seed("local:desktop-local-user").ok()?;
        let bytes = STANDARD.decode(seed).ok()?;
        Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
    }

    pub fn secret_store(&self) -> &SecretStore {
        &self.secret_store
    }

    pub fn work_mode(&self) -> WorkMode {
        self.inner
            .read()
            .map(|g| g.mode.clone())
            .unwrap_or_default()
    }

    pub fn set_work_mode(&self, mode: WorkMode) {
        if let Ok(mut g) = self.inner.write() {
            g.mode = mode;
        }
    }

    pub fn set_active_server(&self, server_id: Option<String>) {
        if let Ok(mut g) = self.inner.write() {
            g.active_server_id = server_id;
        }
    }

    pub fn upsert_server(&self, profile: ServerProfile) {
        if let Ok(mut g) = self.inner.write() {
            if g.active_server_id.is_none() {
                g.active_server_id = Some(profile.id.clone());
            }
            g.auth_states
                .entry(profile.id.clone())
                .or_insert(ServerAuthState::SignedOut);
            g.servers.insert(profile.id.clone(), profile);
        }
    }

    pub fn delete_server(&self, server_id: &str) {
        self.secret_store
            .delete_secret(&SecretStore::bearer_account(server_id));
        if let Ok(mut g) = self.inner.write() {
            g.servers.remove(server_id);
            g.auth_states.remove(server_id);
            g.secrets.remove(server_id);
            if g.active_server_id.as_deref() == Some(server_id) {
                g.active_server_id = g.servers.keys().next().cloned();
            }
        }
    }

    pub fn list_servers(&self) -> Vec<ServerProfile> {
        self.inner
            .read()
            .map(|g| g.servers.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn get_server(&self, server_id: Option<&str>) -> Option<ServerProfile> {
        let g = self.inner.read().ok()?;
        let id = server_id.or(g.active_server_id.as_deref())?;
        g.servers.get(id).cloned()
    }

    pub fn set_auth_state(&self, server_id: &str, state: ServerAuthState) {
        if let Ok(mut g) = self.inner.write() {
            g.auth_states.insert(server_id.to_owned(), state);
        }
    }

    pub fn set_bearer_token(&self, server_id: &str, token: Option<String>) {
        if let Some(ref t) = token {
            let _ = self
                .secret_store
                .set_secret(&SecretStore::bearer_account(server_id), t);
        } else {
            self.secret_store
                .delete_secret(&SecretStore::bearer_account(server_id));
        }
        if let Ok(mut g) = self.inner.write() {
            let entry = g
                .secrets
                .entry(server_id.to_owned())
                .or_insert(ServerSecretMaterial {
                    bearer_token: None,
                    vault_key: None,
                });
            entry.bearer_token = token;
        }
    }

    pub fn persist_bearer_token(&self, server_id: &str, token: &str) -> Result<(), KeychainError> {
        self.secret_store
            .set_secret(&SecretStore::bearer_account(server_id), token)?;
        if let Ok(mut g) = self.inner.write() {
            let entry = g
                .secrets
                .entry(server_id.to_owned())
                .or_insert(ServerSecretMaterial {
                    bearer_token: None,
                    vault_key: None,
                });
            entry.bearer_token = Some(token.to_owned());
        }
        Ok(())
    }

    pub fn ensure_vault_key(&self, server_id: &str, owner: &str) -> Result<String, KeychainError> {
        let seed = self
            .secret_store
            .ensure_vault_seed(&format!("{server_id}:{owner}"))?;
        self.set_vault_key(server_id, Some(seed.clone()));
        Ok(seed)
    }

    pub fn set_vault_key(&self, server_id: &str, vault_key: Option<String>) {
        if let Ok(mut g) = self.inner.write() {
            let entry = g
                .secrets
                .entry(server_id.to_owned())
                .or_insert(ServerSecretMaterial {
                    bearer_token: None,
                    vault_key: None,
                });
            entry.vault_key = vault_key;
        }
    }

    pub fn get_secrets(&self, server_id: Option<&str>) -> Option<ServerSecretMaterial> {
        let id = {
            let g = self.inner.read().ok()?;
            server_id.or(g.active_server_id.as_deref())?.to_owned()
        };
        let mut mat = self
            .inner
            .read()
            .ok()?
            .secrets
            .get(&id)
            .cloned()
            .unwrap_or(ServerSecretMaterial {
                bearer_token: None,
                vault_key: None,
            });
        if mat.bearer_token.is_none() {
            if let Ok(Some(saved)) = self
                .secret_store
                .get_secret(&SecretStore::bearer_account(&id))
            {
                mat.bearer_token = Some(saved);
            }
        }
        Some(mat)
    }
}
