//! Revisioned owner-scoped configuration records. A reset is a tombstone, so an
//! old client cannot recreate a removed secret or default with a stale revision.
use async_trait::async_trait;
use microcrab_session::Error;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigurationEntry {
    pub owner: String,
    pub kind: String,
    pub target: String,
    pub rev: u64,
    pub deleted: bool,
    pub value_bytes: Option<Vec<u8>>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigurationRecord {
    pub owner: String,
    pub kind: String,
    pub target: String,
    pub revision: u64,
    pub value: Option<Value>,
}
#[async_trait]
pub trait Configuration: Send + Sync {
    async fn close(&self) -> Result<(), Error>;
    async fn get(
        &self,
        owner: &str,
        kind: &str,
        target: &str,
    ) -> Result<Option<ConfigurationRecord>, Error>;
    async fn list(&self, owner: &str, kind: &str) -> Result<Vec<ConfigurationRecord>, Error>;
    /// Publication is durable before acknowledgement. The operation changes only
    /// this exact record; it never replaces the caller's complete configuration.
    async fn compare_exchange(
        &self,
        owner: &str,
        kind: &str,
        target: &str,
        expected_revision: u64,
        value: Option<Value>,
    ) -> Result<ConfigurationRecord, Error>;
}
