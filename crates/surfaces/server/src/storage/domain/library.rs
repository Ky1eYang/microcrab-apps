//! Owner-isolated Personal Content Library persistence (metadata, blobs, and session/project mounts).
pub mod types;
pub use types::{
    CreateLibraryObject, DEFAULT_MAX_OBJECT_BYTES, DEFAULT_MAX_USER_BYTES,
    DEFAULT_MAX_USER_ENTRIES, LibraryObjectSummary, LibraryQuota, LibrarySource, LocalBlobOrigin,
    ShortcutTarget, UpdateLibraryObject, normalize_shortcut,
};

use async_trait::async_trait;
use microcrab_session::Error;
use microcrab_storage::ir::Digest32;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use staged::StagedLibraryImage;

mod staged;

pub const RECORD_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryObjectEntry {
    pub owner: String,
    pub object_id: String,
    pub revision: String,
    pub digest: Option<Digest32>,
    pub title: String,
    pub media_type: String,
    pub logical_bytes: u64,
    pub metadata_bytes: Vec<u8>,
    pub created_ms: u64,
    pub updated_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MountTargetKind {
    Session,
    Project,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryMountEntry {
    pub owner: String,
    pub target_kind: MountTargetKind,
    pub target_id: String,
    pub object_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryLimits {
    pub max_user_bytes: u64,
    pub max_user_entries: u64,
    pub max_object_bytes: usize,
}

impl Default for LibraryLimits {
    fn default() -> Self {
        Self {
            max_user_bytes: DEFAULT_MAX_USER_BYTES,
            max_user_entries: DEFAULT_MAX_USER_ENTRIES,
            max_object_bytes: DEFAULT_MAX_OBJECT_BYTES,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryObjectRecord {
    pub summary: LibraryObjectSummary,
    pub mounted_sessions: Vec<String>,
    pub mounted_projects: Vec<String>,
}

#[async_trait]
pub trait PersonalLibrary: Send + Sync + 'static {
    async fn quota(&self, owner: &str, limits: LibraryLimits) -> Result<LibraryQuota, Error>;

    async fn list(&self, owner: &str) -> Result<Vec<LibraryObjectRecord>, Error>;

    async fn get(&self, owner: &str, id: &str) -> Result<Option<LibraryObjectRecord>, Error>;

    async fn read_blob(&self, owner: &str, id: &str) -> Result<Option<Vec<u8>>, Error>;

    async fn create(
        &self,
        owner: &str,
        limits: LibraryLimits,
        request: CreateLibraryObject,
        session_mount: Option<&str>,
        project_mount: Option<&str>,
    ) -> Result<LibraryObjectRecord, Error>;

    /// Publish an upload and its Session mount together, reusing an existing
    /// mounted upload of the same encoded image on retry.
    async fn create_staged_image(
        &self,
        owner: &str,
        limits: LibraryLimits,
        image: StagedLibraryImage,
        session_id: &str,
    ) -> Result<LibraryObjectRecord, Error>;

    async fn update(
        &self,
        owner: &str,
        limits: LibraryLimits,
        id: &str,
        update: UpdateLibraryObject,
    ) -> Result<LibraryObjectRecord, Error>;

    async fn delete(&self, owner: &str, id: &str) -> Result<bool, Error>;

    async fn mount_session(&self, owner: &str, id: &str, session_id: &str) -> Result<bool, Error>;

    async fn unmount_session(&self, owner: &str, id: &str, session_id: &str)
    -> Result<bool, Error>;

    async fn list_session_mounts(
        &self,
        owner: &str,
        session_id: &str,
    ) -> Result<Vec<LibraryObjectSummary>, Error>;

    async fn copy_session_mounts(
        &self,
        owner: &str,
        source_session_id: &str,
        target_session_id: &str,
    ) -> Result<(), Error>;

    async fn mount_project(&self, owner: &str, id: &str, project_id: &str) -> Result<bool, Error>;

    async fn unmount_project(&self, owner: &str, id: &str, project_id: &str)
    -> Result<bool, Error>;

    async fn list_project_mounts(
        &self,
        owner: &str,
        project_id: &str,
    ) -> Result<Vec<LibraryObjectSummary>, Error>;

    async fn mount_project_to_session(
        &self,
        owner: &str,
        project_id: &str,
        session_id: &str,
    ) -> Result<(), Error>;

    async fn update_shortcut_metadata(
        &self,
        owner: &str,
        id: &str,
        byte_length: Option<u64>,
        revision: String,
        subjects: Option<Vec<Value>>,
    ) -> Result<bool, Error>;

    async fn close(&self) -> Result<(), Error>;
}
