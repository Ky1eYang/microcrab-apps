//! `relay_keys` authority adapter over `AppStorage` (replaces separate SQLite/File stores).

use crate::storage::app::AppStorage;
use crate::storage::domain::ir::RelayKeyRow;
use microcrab_storage::ir::{Digest32, OwnerScope, StoreResult};

#[derive(Clone)]
pub struct AppRelayKeyStore {
    storage: AppStorage,
}

impl AppRelayKeyStore {
    pub fn new(storage: AppStorage) -> Self {
        Self { storage }
    }

    pub async fn lookup(&self, hash: &[u8; 32]) -> StoreResult<Option<RelayKeyRow>> {
        self.storage
            .backend()
            .lookup_relay_key(Digest32(*hash))
            .await
    }

    pub async fn list(&self, owner: &str, limit: usize) -> StoreResult<Vec<RelayKeyRow>> {
        let scope = OwnerScope::new(owner)?;
        self.storage.backend().list_relay_keys(&scope, limit).await
    }

    pub async fn create(
        &self,
        owner: String,
        key_id: String,
        hash: [u8; 32],
        rev: u64,
        credential_bytes: Vec<u8>,
        max_per_owner: usize,
    ) -> StoreResult<()> {
        self.storage
            .backend()
            .create_relay_key(
                RelayKeyRow {
                    owner,
                    key_id,
                    digest: Digest32(hash),
                    rev,
                    credential_bytes,
                },
                max_per_owner,
            )
            .await
    }

    pub async fn update(
        &self,
        owner: &str,
        key_id: &str,
        expected_rev: u64,
        credential_bytes: Vec<u8>,
    ) -> StoreResult<RelayKeyRow> {
        let scope = OwnerScope::new(owner)?;
        self.storage
            .backend()
            .update_relay_key(&scope, key_id, expected_rev, credential_bytes)
            .await
    }

    pub async fn delete(
        &self,
        owner: &str,
        key_id: &str,
        expected_rev: u64,
    ) -> StoreResult<()> {
        let scope = OwnerScope::new(owner)?;
        self.storage
            .backend()
            .delete_relay_key(&scope, key_id, expected_rev)
            .await
    }

    pub async fn touch(
        &self,
        owner: &str,
        key_id: &str,
        updater: Box<dyn FnOnce(Vec<u8>) -> Option<Vec<u8>> + Send + 'static>,
    ) -> StoreResult<bool> {
        let scope = OwnerScope::new(owner)?;
        self.storage
            .backend()
            .touch_relay_key(&scope, key_id, updater)
            .await
    }

    pub async fn close(&self) -> StoreResult<()> {
        self.storage.drain().await
    }
}
