//! `crate::storage::domain::library::PersonalLibrary` adapter over `AppStorage`.
//!
//! Blobs live inside `ContentDomain::OwnerLibrary { owner }` in the shared `contents` table,
//! so identical payloads reuse manifests inside the owner's library domain without ever
//! sharing references with session content scopes.

use super::map_store_error;
use crate::storage::app::AppStorage;
use crate::storage::domain::ir::RawLibraryObjectRow;
use async_trait::async_trait;
use microcrab_session::Error;
use microcrab_session::budget::{LimitKind, check};
use microcrab_session::state::reference::{
    canonical_mime, inspect_binary_for_storage, valid_library_id,
};
use crate::storage::domain::ir::{LibraryMountEntry, LibraryObjectEntry, MountTargetKind};
use microcrab_storage::ir::{Digest32, OwnerScope};
use crate::storage::domain::library::{
    CreateLibraryObject, LibraryLimits, LibraryObjectRecord, LibraryObjectSummary, LibraryQuota,
    LibrarySource, LocalBlobOrigin, PersonalLibrary, StagedLibraryImage, UpdateLibraryObject,
    normalize_shortcut,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[cfg(test)]
tokio::task_local! {
    pub(crate) static COPY_MOUNTS_AFTER_READ: std::sync::Arc<tokio::sync::Barrier>;
}

#[derive(Clone)]
pub struct AppPersonalLibrary {
    storage: AppStorage,
}

impl AppPersonalLibrary {
    pub fn new(storage: AppStorage) -> Self {
        Self { storage }
    }

    /// Create a library object and optional mounts atomically with an idempotent `OwnerReceipt`.
    pub async fn create_with_op(
        &self,
        op_id: &str,
        owner: &str,
        limits: LibraryLimits,
        entry: LibraryObjectEntry,
        bytes: Option<Vec<u8>>,
        session_mount: Option<&str>,
        project_mount: Option<&str>,
        now_ms: u64,
    ) -> Result<(crate::storage::domain::ir::OwnerReceipt, bool), Error> {
        check_object_size_limit(limits, bytes.as_deref())?;
        let mutation = crate::storage::orchestrator::receipts::OwnerMutation::LibraryCreate {
            entry,
            bytes,
            max_user_entries: limits.max_user_entries,
            max_user_bytes: limits.max_user_bytes,
            session_mount: session_mount.map(str::to_owned),
            project_mount: project_mount.map(str::to_owned),
        };
        let binding = mutation
            .canonical_binding(op_id, owner)
            .map_err(map_store_error)?;
        let outcome = self
            .storage
            .backend()
            .execute_owner_mutation_with_op(binding, mutation, now_ms)
            .await
            .map_err(map_store_error)?;
        Ok((outcome.value, outcome.replayed))
    }

    /// Update a library object with DB-level CAS and an idempotent `OwnerReceipt`.
    pub async fn update_with_op(
        &self,
        op_id: &str,
        owner: &str,
        limits: LibraryLimits,
        expected_revision: &str,
        entry: LibraryObjectEntry,
        bytes: Option<Vec<u8>>,
        now_ms: u64,
    ) -> Result<(crate::storage::domain::ir::OwnerReceipt, bool), Error> {
        self.update_with_op_hash(op_id, owner, limits, expected_revision, entry, bytes, None, now_ms)
            .await
    }

    pub async fn update_with_op_hash(
        &self,
        op_id: &str,
        owner: &str,
        limits: LibraryLimits,
        expected_revision: &str,
        entry: LibraryObjectEntry,
        bytes: Option<Vec<u8>>,
        request_hash: Option<Digest32>,
        now_ms: u64,
    ) -> Result<(crate::storage::domain::ir::OwnerReceipt, bool), Error> {
        check_object_size_limit(limits, bytes.as_deref())?;
        let mutation = crate::storage::orchestrator::receipts::OwnerMutation::LibraryCas {
            entry,
            bytes,
            quota_limit_bytes: limits.max_user_bytes,
            expected_revision: expected_revision.to_owned(),
            request_hash,
        };
        let binding = mutation
            .canonical_binding(op_id, owner)
            .map_err(map_store_error)?;
        let outcome = self
            .storage
            .backend()
            .execute_owner_mutation_with_op(binding, mutation, now_ms)
            .await
            .map_err(map_store_error)?;
        Ok((outcome.value, outcome.replayed))
    }

    /// Read-only observation of a committed library operation receipt after a lost ACK.
    /// Rejects observations whose persisted `RequestBinding` differs from `expected`.
    pub async fn observe_operation(
        &self,
        owner: &str,
        op_id: &str,
        expected: &crate::storage::domain::ir::RequestBinding,
    ) -> Result<Option<crate::storage::domain::ir::OwnerReceipt>, Error> {
        use crate::storage::domain::ir::TargetKind;
        use microcrab_storage::ir::StoreError;
        expected.validate().map_err(map_store_error)?;
        if expected.owner != owner
            || expected.op_id != op_id
            || expected.target_kind != TargetKind::Library
        {
            return Err(map_store_error(StoreError::InvalidInput(
                "library observe_operation binding mismatch".into(),
            )));
        }
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        let Some(entry) = self
            .storage
            .backend()
            .get_operation(&scope, op_id)
            .await
            .map_err(map_store_error)?
        else {
            return Ok(None);
        };
        if entry.binding != *expected {
            return Err(map_store_error(StoreError::Conflict(
                "owner operation id bound to different request".into(),
            )));
        }
        Ok(entry.owner_receipt)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredLibraryMetadata {
    source_kind: String,
    source: LibrarySource,
    byte_length: Option<u64>,
    sha256: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    read_only: bool,
    subjects: Option<Vec<Value>>,
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

pub(crate) fn normalize_title(raw: &str, fallback: &str) -> Result<String, Error> {
    let trimmed = raw.trim();
    if trimmed.contains('\0') || trimmed.chars().count() > 256 {
        return Err(Error::config(
            "reference title must be <= 256 non-NUL characters",
        ));
    }
    if trimmed.is_empty() {
        Ok(fallback.to_owned())
    } else {
        Ok(trimmed.to_owned())
    }
}

fn decode_summary(row: RawLibraryObjectRow) -> Result<LibraryObjectSummary, Error> {
    let meta: StoredLibraryMetadata = serde_json::from_slice(&row.metadata_bytes)?;
    Ok(LibraryObjectSummary {
        id: row.object_id,
        title: row.title,
        source_kind: meta.source_kind,
        source: meta.source,
        media_type: row.media_type,
        byte_length: meta.byte_length,
        sha256: meta.sha256,
        width: meta.width,
        height: meta.height,
        revision: row.revision,
        read_only: meta.read_only,
        created_at_unix_ms: row.created_ms,
        updated_at_unix_ms: row.updated_ms,
        subjects: meta.subjects,
    })
}

fn encode_metadata(summary: &LibraryObjectSummary) -> Result<Vec<u8>, Error> {
    Ok(serde_json::to_vec(&StoredLibraryMetadata {
        source_kind: summary.source_kind.clone(),
        source: summary.source.clone(),
        byte_length: summary.byte_length,
        sha256: summary.sha256.clone(),
        width: summary.width,
        height: summary.height,
        read_only: summary.read_only,
        subjects: summary.subjects.clone(),
    })?)
}

pub(crate) fn into_entry(owner: &str, summary: &LibraryObjectSummary, digest: Option<Digest32>) -> Result<LibraryObjectEntry, Error> {
    Ok(LibraryObjectEntry {
        owner: owner.to_owned(),
        object_id: summary.id.clone(),
        revision: summary.revision.clone(),
        digest,
        title: summary.title.clone(),
        media_type: summary.media_type.clone(),
        logical_bytes: summary.byte_length.unwrap_or(0),
        metadata_bytes: encode_metadata(summary)?,
        created_ms: summary.created_at_unix_ms,
        updated_ms: summary.updated_at_unix_ms,
    })
}

fn check_object_size_limit(limits: LibraryLimits, bytes: Option<&[u8]>) -> Result<(), Error> {
    if let Some(b) = bytes
        && b.len() > limits.max_object_bytes
    {
        check(
            LimitKind::LibraryStorageBytes,
            b.len(),
            limits.max_object_bytes,
        )?;
    }
    Ok(())
}

fn check_entry_quota(limits: LibraryLimits, object_count: u64) -> Result<(), Error> {
    if object_count >= limits.max_user_entries {
        check(
            LimitKind::LibraryStorageEntries,
            usize::try_from(object_count.saturating_add(1)).unwrap_or(usize::MAX),
            usize::try_from(limits.max_user_entries).unwrap_or(usize::MAX),
        )?;
    }
    Ok(())
}

fn check_blob_quota(limits: LibraryLimits, used_bytes: u64, byte_length: u64) -> Result<(), Error> {
    if byte_length > limits.max_object_bytes as u64 {
        check(
            LimitKind::LibraryStorageBytes,
            usize::try_from(byte_length).unwrap_or(usize::MAX),
            limits.max_object_bytes,
        )?;
    }
    let next_used = used_bytes.saturating_add(byte_length);
    if next_used > limits.max_user_bytes {
        check(
            LimitKind::LibraryStorageBytes,
            usize::try_from(next_used).unwrap_or(usize::MAX),
            usize::try_from(limits.max_user_bytes).unwrap_or(usize::MAX),
        )?;
    }
    Ok(())
}

pub(crate) fn build_summary(
    mut request: CreateLibraryObject,
    operation: Option<(&str, &str)>,
) -> Result<(LibraryObjectSummary, Option<Vec<u8>>), Error> {
    let now = unix_ms();
    let requested_id = match &mut request {
        CreateLibraryObject::LocalBlob { id, .. } => id.take(),
        CreateLibraryObject::Shortcut { .. } => None,
    };
    if requested_id
        .as_deref()
        .is_some_and(|id| !valid_library_id(id))
    {
        return Err(Error::config("invalid reference id"));
    }
    // A blank title falls back to the object id, which is part of the request binding.
    let (id, revision) = match operation {
        Some((owner, op_id)) => {
            let digest = microcrab_host_protocol::sha256(format!("{owner}\0{op_id}").as_bytes());
            (format!("ref_{}", &digest[..24]), "1_op".into())
        }
        None => (
            requested_id.unwrap_or_else(|| format!("ref_{}", uuid::Uuid::new_v4().simple())),
            format!("1_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
        ),
    };
    match request {
        CreateLibraryObject::LocalBlob {
            id: _,
            title,
            media_type,
            data,
            origin,
            origin_execution_id,
        } => {
            let (media_type, width, height) = inspect_binary_for_storage(&media_type, &data)?;
            let title = normalize_title(&title, &id)?;
            let byte_length = data.len() as u64;
            let sha256 = format!("{:x}", Sha256::digest(&data));
            let source = LibrarySource::LocalBlob {
                origin,
                origin_session_id: None,
                origin_execution_id,
            };
            Ok((
                LibraryObjectSummary {
                    id,
                    title,
                    source_kind: source.source_kind().into(),
                    source,
                    media_type,
                    byte_length: Some(byte_length),
                    sha256: Some(sha256),
                    width,
                    height,
                    revision,
                    read_only: false,
                    created_at_unix_ms: now,
                    updated_at_unix_ms: now,
                    subjects: None,
                },
                Some(data),
            ))
        }
        CreateLibraryObject::Shortcut { title, target } => {
            normalize_shortcut(&target)?;
            let title = normalize_title(&title, &id)?;
            let source_kind = target.kind_name().to_owned();
            Ok((
                LibraryObjectSummary {
                    id,
                    title,
                    source_kind,
                    source: LibrarySource::Shortcut { target },
                    media_type: "text/markdown".into(),
                    byte_length: None,
                    sha256: None,
                    width: None,
                    height: None,
                    revision,
                    read_only: false,
                    created_at_unix_ms: now,
                    updated_at_unix_ms: now,
                    subjects: None,
                },
                None,
            ))
        }
    }
}

#[async_trait]
impl PersonalLibrary for AppPersonalLibrary {
    async fn quota(&self, owner: &str, limits: LibraryLimits) -> Result<LibraryQuota, Error> {
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        let used_bytes = self
            .storage
            .backend()
            .owner_library_bytes(&scope)
            .await
            .map_err(map_store_error)?;
        let objects = self
            .storage
            .backend()
            .list_library_objects(&scope)
            .await
            .map_err(map_store_error)?;
        Ok(LibraryQuota {
            used_bytes,
            max_bytes: limits.max_user_bytes,
            object_count: objects.len() as u64,
            max_entries: limits.max_user_entries,
        })
    }

    async fn list(&self, owner: &str) -> Result<Vec<LibraryObjectRecord>, Error> {
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        let objects = self
            .storage
            .backend()
            .list_library_objects(&scope)
            .await
            .map_err(map_store_error)?;
        let mounts = self
            .storage
            .backend()
            .list_library_mounts(&scope)
            .await
            .map_err(map_store_error)?;
        let mut out = Vec::with_capacity(objects.len());
        for obj in objects {
            let oid = obj.object_id.clone();
            let mut mounted_sessions = Vec::new();
            let mut mounted_projects = Vec::new();
            for m in &mounts {
                if m.object_id == oid {
                    match m.target_kind.as_str() {
                        "session" => mounted_sessions.push(m.target_id.clone()),
                        "project" => mounted_projects.push(m.target_id.clone()),
                        _ => {}
                    }
                }
            }
            mounted_sessions.sort_unstable();
            mounted_projects.sort_unstable();
            out.push(LibraryObjectRecord {
                summary: decode_summary(obj)?,
                mounted_sessions,
                mounted_projects,
            });
        }
        Ok(out)
    }

    async fn get(&self, owner: &str, id: &str) -> Result<Option<LibraryObjectRecord>, Error> {
        Ok(self.list(owner).await?.into_iter().find(|r| r.summary.id == id))
    }

    async fn read_blob(&self, owner: &str, id: &str) -> Result<Option<Vec<u8>>, Error> {
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        self.storage
            .backend()
            .read_library_blob(&scope, id)
            .await
            .map_err(map_store_error)
    }

    async fn create(
        &self,
        owner: &str,
        limits: LibraryLimits,
        request: CreateLibraryObject,
        session_mount: Option<&str>,
        project_mount: Option<&str>,
    ) -> Result<LibraryObjectRecord, Error> {
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        let existing = self
            .storage
            .backend()
            .list_library_objects(&scope)
            .await
            .map_err(map_store_error)?;
        check_entry_quota(limits, existing.len() as u64)?;
        let used = self
            .storage
            .backend()
            .owner_library_bytes(&scope)
            .await
            .map_err(map_store_error)?;
        let (summary, blob) = build_summary(request, None)?;
        check_object_size_limit(limits, blob.as_deref())?;
        if existing.iter().any(|r| r.object_id == summary.id) {
            return Err(Error::config("library reference id already exists"));
        }
        if let Some(b) = &blob {
            check_blob_quota(limits, used, b.len() as u64)?;
        }
        let digest = blob.as_deref().map(Digest32::of_bytes);
        let entry = into_entry(owner, &summary, digest)?;
        self.storage
            .backend()
            .create_library_object_with_mounts(
                entry,
                blob.as_deref(),
                limits.max_user_entries,
                limits.max_user_bytes,
                session_mount,
                project_mount,
            )
            .await
            .map_err(map_store_error)?;
        let mounted_sessions = session_mount.into_iter().map(str::to_owned).collect();
        let mounted_projects = project_mount.into_iter().map(str::to_owned).collect();
        Ok(LibraryObjectRecord {
            summary,
            mounted_sessions,
            mounted_projects,
        })
    }

    async fn create_staged_image(
        &self,
        owner: &str,
        limits: LibraryLimits,
        mut image: StagedLibraryImage,
        session_id: &str,
    ) -> Result<LibraryObjectRecord, Error> {
        let sha = image.sha256().to_owned();
        let media_type = image.media_type().to_owned();
        let existing = self.list(owner).await?;
        if let Some(found) = existing.into_iter().find(|r| {
            r.summary.sha256.as_deref() == Some(sha.as_str())
                && r.mounted_sessions.iter().any(|s| s == session_id)
        }) {
            return Ok(found);
        }
        let data = image.read_all_verified()?;
        self.create(
            owner,
            limits,
            CreateLibraryObject::LocalBlob {
                id: None,
                title: format!("attachment:{}", &sha[..12.min(sha.len())]),
                media_type,
                data,
                origin: LocalBlobOrigin::Upload,
                origin_execution_id: None,
            },
            Some(session_id),
            None,
        )
        .await
    }

    async fn update(
        &self,
        owner: &str,
        limits: LibraryLimits,
        id: &str,
        update: UpdateLibraryObject,
    ) -> Result<LibraryObjectRecord, Error> {
        let Some(mut rec) = self.get(owner, id).await? else {
            return Err(Error::Protocol("library reference not found".into()));
        };
        if rec.summary.read_only {
            return Err(Error::denied("reference is read-only"));
        }
        if let Some(expected) = &update.expected_revision
            && &rec.summary.revision != expected
        {
            return Err(Error::Protocol(
                "reference revision conflict; refresh before updating".into(),
            ));
        }
        let mut new_blob = None;
        let mut new_digest = rec
            .summary
            .sha256
            .as_deref()
            .and_then(|hex| Digest32::from_hex(hex).ok());
        if let Some(data) = update.data {
            if !rec.summary.source.is_local_blob() {
                return Err(Error::config(
                    "cannot replace blob bytes on a shortcut reference",
                ));
            }
            let mime_hint = update.media_type.as_deref().unwrap_or(&rec.summary.media_type);
            let (mime, width, height) = inspect_binary_for_storage(mime_hint, &data)?;
            rec.summary.media_type = mime;
            rec.summary.byte_length = Some(data.len() as u64);
            rec.summary.sha256 = Some(format!("{:x}", Sha256::digest(&data)));
            rec.summary.width = width;
            rec.summary.height = height;
            new_digest = Some(Digest32::of_bytes(&data));
            new_blob = Some(data);
        } else if let Some(mime) = update.media_type {
            rec.summary.media_type = canonical_mime(&mime)?;
        }
        if let Some(target) = update.target {
            if rec.summary.source.is_local_blob() {
                return Err(Error::config("cannot replace local blob with a shortcut"));
            }
            normalize_shortcut(&target)?;
            rec.summary.source_kind = target.kind_name().to_owned();
            rec.summary.source = LibrarySource::Shortcut { target };
        }
        if let Some(title) = update.title {
            rec.summary.title = normalize_title(&title, &rec.summary.id)?;
        }
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        if new_digest.is_none()
            && let Some(cur) = self
                .storage
                .backend()
                .get_library_object(&scope, id)
                .await
                .map_err(map_store_error)?
        {
            new_digest = cur.digest;
        }
        rec.summary.updated_at_unix_ms = unix_ms();
        let expected_rev = rec.summary.revision.clone();
        let next_n = crate::storage::orchestrator::quota::library_revision_number(&expected_rev)
            .saturating_add(1);
        rec.summary.revision = format!(
            "{next_n}_{}",
            &uuid::Uuid::new_v4().simple().to_string()[..12]
        );
        let entry = into_entry(owner, &rec.summary, new_digest)?;
        self.storage
            .backend()
            .cas_library_object(entry, new_blob.as_deref(), limits.max_user_bytes, &expected_rev)
            .await
            .map_err(map_store_error)?;
        Ok(rec)
    }

    async fn delete(&self, owner: &str, id: &str) -> Result<bool, Error> {
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        let out = self
            .storage
            .backend()
            .delete_library_object(&scope, id)
            .await
            .map_err(map_store_error)?;
        Ok(out.value)
    }

    async fn mount_session(&self, owner: &str, id: &str, session_id: &str) -> Result<bool, Error> {
        let out = self
            .storage
            .backend()
            .mount_library(LibraryMountEntry {
                owner: owner.to_owned(),
                target_kind: MountTargetKind::Session,
                target_id: session_id.to_owned(),
                object_id: id.to_owned(),
            })
            .await
            .map_err(map_store_error)?;
        Ok(!out.replayed)
    }

    async fn unmount_session(
        &self,
        owner: &str,
        id: &str,
        session_id: &str,
    ) -> Result<bool, Error> {
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        let out = self
            .storage
            .backend()
            .unmount_library(&scope, MountTargetKind::Session, session_id, id)
            .await
            .map_err(map_store_error)?;
        Ok(out.value)
    }

    async fn list_session_mounts(
        &self,
        owner: &str,
        session_id: &str,
    ) -> Result<Vec<LibraryObjectSummary>, Error> {
        let records = self.list(owner).await?;
        Ok(records
            .into_iter()
            .filter(|r| r.mounted_sessions.iter().any(|s| s == session_id))
            .map(|r| r.summary)
            .collect())
    }

    async fn copy_session_mounts(
        &self,
        owner: &str,
        source_session_id: &str,
        target_session_id: &str,
    ) -> Result<(), Error> {
        let mounts = self.list_session_mounts(owner, source_session_id).await?;
        // Scope the interleaving to one copy, including synchronous File calls.
        #[cfg(test)]
        if let Ok(gate) = COPY_MOUNTS_AFTER_READ.try_with(std::sync::Arc::clone) {
            gate.wait().await;
            gate.wait().await;
        }
        for m in mounts {
            let _ = self.mount_session(owner, &m.id, target_session_id).await?;
        }
        Ok(())
    }

    async fn mount_project(&self, owner: &str, id: &str, project_id: &str) -> Result<bool, Error> {
        let out = self
            .storage
            .backend()
            .mount_library(LibraryMountEntry {
                owner: owner.to_owned(),
                target_kind: MountTargetKind::Project,
                target_id: project_id.to_owned(),
                object_id: id.to_owned(),
            })
            .await
            .map_err(map_store_error)?;
        Ok(!out.replayed)
    }

    async fn unmount_project(
        &self,
        owner: &str,
        id: &str,
        project_id: &str,
    ) -> Result<bool, Error> {
        let scope = OwnerScope::new(owner).map_err(map_store_error)?;
        let out = self
            .storage
            .backend()
            .unmount_library(&scope, MountTargetKind::Project, project_id, id)
            .await
            .map_err(map_store_error)?;
        Ok(out.value)
    }

    async fn list_project_mounts(
        &self,
        owner: &str,
        project_id: &str,
    ) -> Result<Vec<LibraryObjectSummary>, Error> {
        let records = self.list(owner).await?;
        Ok(records
            .into_iter()
            .filter(|r| r.mounted_projects.iter().any(|p| p == project_id))
            .map(|r| r.summary)
            .collect())
    }

    async fn mount_project_to_session(
        &self,
        owner: &str,
        project_id: &str,
        session_id: &str,
    ) -> Result<(), Error> {
        let mounts = self.list_project_mounts(owner, project_id).await?;
        for m in mounts {
            let _ = self.mount_session(owner, &m.id, session_id).await?;
        }
        Ok(())
    }

    async fn update_shortcut_metadata(
        &self,
        owner: &str,
        id: &str,
        byte_length: Option<u64>,
        revision: String,
        subjects: Option<Vec<Value>>,
    ) -> Result<bool, Error> {
        let Some(mut rec) = self.get(owner, id).await? else {
            return Ok(false);
        };
        if rec.summary.source.is_local_blob() {
            return Ok(false);
        }
        let expected_rev = rec.summary.revision.clone();
        rec.summary.byte_length = byte_length;
        rec.summary.revision = revision;
        rec.summary.subjects = subjects;
        rec.summary.updated_at_unix_ms = unix_ms();
        let entry = into_entry(owner, &rec.summary, None)?;
        self.storage
            .backend()
            .cas_library_object(entry, None, u64::MAX, &expected_rev)
            .await
            .map_err(map_store_error)?;
        Ok(true)
    }

    async fn close(&self) -> Result<(), Error> {
        self.storage.drain().await.map_err(map_store_error)
    }
}
