//! Desktop application state: mutually exclusive work modes, multi-server profiles,
//! cookie-free Bearer tokens, and per-(server, owner) Vault keys.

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

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerProfile {
    pub id: String,
    pub label: String,
    /// Exact scheme + host (+ optional port), e.g. "https://mc.example.com"
    pub origin: String,
    /// Optional SHA-256 certificate fingerprint pin (hex)
    #[serde(default)]
    pub cert_sha256_pin: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerSecretMaterial {
    /// Revocable session JWT obtained via POST /api/auth/desktop/exchange.
    /// Kept strictly in Rust; never returned to WebView JS.
    pub bearer_token: Option<String>,
    /// Base64 Vault key sent via X-MicroCrab-Vault-Key.
    pub vault_key: Option<String>,
}

#[derive(Default)]
struct InnerState {
    mode: WorkMode,
    active_server_id: Option<String>,
    servers: HashMap<String, ServerProfile>,
    secrets: HashMap<String, ServerSecretMaterial>,
}

#[derive(Clone, Default)]
pub struct DesktopState {
    inner: Arc<RwLock<InnerState>>,
}

impl DesktopState {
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

    pub fn upsert_server(&self, profile: ServerProfile) {
        if let Ok(mut g) = self.inner.write() {
            if g.active_server_id.is_none() {
                g.active_server_id = Some(profile.id.clone());
            }
            g.servers.insert(profile.id.clone(), profile);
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

    pub fn set_bearer_token(&self, server_id: &str, token: Option<String>) {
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
        let g = self.inner.read().ok()?;
        let id = server_id.or(g.active_server_id.as_deref())?;
        g.secrets.get(id).cloned()
    }
}
