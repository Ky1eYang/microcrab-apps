//! Canonical owner-mutation binding, replay verification, and typed teamwork cleanup payloads.

use crate::storage::app::AppStorage;
use crate::storage::domain::library::LibraryObjectEntry;
use crate::storage::domain::operations::{
    OwnerOutcomePayload, OwnerReceipt, RequestBinding, TargetKind,
};
use crate::storage::domain::teamwork::TeamworkEntry;
use microcrab_storage::ir::{Digest32, OwnerScope, StoreError, StoreResult};

/// Read-only observation of a committed owner operation receipt after a lost ACK.
/// Rejects observations whose persisted `RequestBinding` differs from `expected`.
pub(crate) async fn observe_owner_operation(
    storage: &AppStorage,
    owner: &str,
    op_id: &str,
    expected_kind: TargetKind,
    label: &str,
    expected: &RequestBinding,
) -> StoreResult<Option<OwnerReceipt>> {
    expected.validate()?;
    if expected.owner != owner || expected.op_id != op_id || expected.target_kind != expected_kind {
        return Err(StoreError::InvalidInput(format!(
            "{label} observe_operation binding mismatch"
        )));
    }
    let scope = OwnerScope::new(owner)?;
    let Some(entry) = storage.backend().get_operation(&scope, op_id).await? else {
        return Ok(None);
    };
    verify_replayed_owner_binding(&entry.binding, expected)?;
    Ok(entry.owner_receipt)
}

/// Prepared under the owner speaker gate. Never serialize credentials in a receipt.
#[derive(Clone)]
pub struct SpeakerUpdate {
    pub expected_rev: u64,
    /// None checks the observed revision without writing an unchanged configuration.
    pub bytes: Option<Vec<u8>>,
}

impl std::fmt::Debug for SpeakerUpdate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpeakerUpdate")
            .field("expected_rev", &self.expected_rev)
            .field("bytes_len", &self.bytes.as_ref().map(Vec::len))
            .finish()
    }
}

/// Build the typed cleanup payload stored inside `OwnerReceipt.payload` on teamwork deletion.
/// Only coordinator cleanup outlives the transaction; speaker removals are never replayed.
pub(crate) fn prepare_teamwork_cleanup(
    team_session_id: String,
    rev: u64,
    expected_rev: u64,
    members: &[u8],
    speakers: Option<&SpeakerUpdate>,
) -> StoreResult<OwnerOutcomePayload> {
    if rev != expected_rev {
        return Err(StoreError::Conflict("stale teamwork rev".into()));
    }
    let members: Vec<crate::storage::domain::teamwork::TeamworkMember> =
        serde_json::from_slice(members)
            .map_err(|_| StoreError::Corrupt("invalid teamwork members".into()))?;
    if !members.is_empty() && speakers.is_none() {
        return Err(StoreError::InvalidInput(
            "missing teamwork speaker revision".into(),
        ));
    }
    Ok(OwnerOutcomePayload::TeamworkCleanup { team_session_id })
}

/// Verify that a persisted owner operation binding exactly matches the incoming request.
pub(crate) fn verify_replayed_owner_binding(
    existing: &RequestBinding,
    incoming: &RequestBinding,
) -> StoreResult<()> {
    if existing != incoming {
        return Err(StoreError::Conflict(
            "owner operation id bound to different request".into(),
        ));
    }
    Ok(())
}

/// Verify an existing owner operation binding and decode its persisted `OwnerReceipt`.
pub(crate) fn decode_replayed_owner_receipt(
    existing: &RequestBinding,
    incoming: &RequestBinding,
    raw_receipt: Option<&[u8]>,
) -> StoreResult<OwnerReceipt> {
    verify_replayed_owner_binding(existing, incoming)?;
    let raw =
        raw_receipt.ok_or_else(|| StoreError::Corrupt("owner operation missing receipt".into()))?;
    serde_json::from_slice(raw).map_err(|e| StoreError::Corrupt(format!("bad owner_receipt: {e}")))
}

/// Typed owner-scoped mutation committed atomically alongside its operations receipt.
#[derive(Debug, Clone)]
pub enum OwnerMutation {
    ConfigurationCas {
        kind: String,
        target: String,
        expected_rev: u64,
        deleted: bool,
        value_bytes: Option<Vec<u8>>,
    },
    TeamworkPut {
        speakers: Option<SpeakerUpdate>,
        entry: TeamworkEntry,
        expected_rev: u64,
        request_hash: Option<Digest32>,
    },
    LibraryCreate {
        entry: LibraryObjectEntry,
        bytes: Option<Vec<u8>>,
        max_user_entries: u64,
        max_user_bytes: u64,
        session_mount: Option<String>,
        project_mount: Option<String>,
    },
    LibraryCas {
        entry: LibraryObjectEntry,
        bytes: Option<Vec<u8>>,
        quota_limit_bytes: u64,
        expected_revision: String,
        request_hash: Option<Digest32>,
    },
    LibraryDelete {
        object_id: String,
    },
    LibraryMount {
        object_id: String,
        target_kind: String,
        target_id: String,
        mount: bool,
    },
    TeamworkDelete {
        team_id: String,
        delete_session: bool,
        // Derived by reading current state. Excluded from the caller's replay identity.
        expected_rev: u64,
        speakers: Option<SpeakerUpdate>,
    },
    ProjectReferencesSet {
        project_id: String,
        ref_ids: Vec<String>,
    },
}

impl OwnerMutation {
    /// Derive the sole authoritative `RequestBinding` for this mutation.
    /// Backends reject any caller-supplied binding that differs from this derivation
    /// or any mutation whose embedded `entry.owner` does not match `owner`.
    pub fn canonical_binding(&self, op_id: &str, owner: &str) -> StoreResult<RequestBinding> {
        let hash_of = |bytes: &[u8]| Digest32::of_bytes(bytes);
        let encode_err =
            |e: serde_json::Error| StoreError::InvalidInput(format!("encode owner binding: {e}"));
        let (target_kind, subject, method, payload) = match self {
            Self::ConfigurationCas {
                kind,
                target,
                expected_rev,
                deleted,
                value_bytes,
            } => (
                TargetKind::Configuration,
                format!("{kind}:{target}"),
                "configuration.cas",
                serde_json::to_vec(&(
                    "configuration.cas",
                    owner,
                    kind,
                    target,
                    expected_rev,
                    deleted,
                    value_bytes.as_deref().map(hash_of),
                ))
                .map_err(encode_err)?,
            ),
            Self::TeamworkPut {
                speakers,
                entry,
                expected_rev,
                request_hash,
            } => {
                if entry.owner != owner {
                    return Err(StoreError::InvalidInput(
                        "teamwork entry owner does not match operation binding owner".into(),
                    ));
                }
                let method = if *expected_rev == 0 {
                    "teamwork.create"
                } else {
                    "teamwork.replace"
                };
                let payload = if let Some(rh) = request_hash {
                    rh.as_bytes().to_vec()
                } else {
                    serde_json::to_vec(&(
                        method,
                        owner,
                        &entry.team_id,
                        &entry.team_session_id,
                        &entry.project_id,
                        expected_rev,
                        &entry.name,
                        &entry.description,
                        hash_of(&entry.members_bytes),
                        speakers
                            .as_ref()
                            .map(|s| (s.expected_rev, s.bytes.as_deref().map(hash_of))),
                    ))
                    .map_err(encode_err)?
                };
                (TargetKind::Teamwork, entry.team_id.clone(), method, payload)
            }
            Self::LibraryCreate {
                entry,
                bytes,
                max_user_entries: _,
                max_user_bytes: _,
                session_mount,
                project_mount,
            } => {
                if entry.owner != owner {
                    return Err(StoreError::InvalidInput(
                        "library entry owner does not match operation binding owner".into(),
                    ));
                }
                if let (Some(raw), Some(d)) = (bytes.as_deref(), entry.digest)
                    && Digest32::of_bytes(raw) != d
                {
                    return Err(StoreError::InvalidInput(
                        "library entry digest does not match supplied bytes".into(),
                    ));
                }
                (
                    TargetKind::Library,
                    entry.object_id.clone(),
                    "library.create",
                    serde_json::to_vec(&(
                        "library.create",
                        owner,
                        &entry.object_id,
                        &entry.title,
                        &entry.media_type,
                        entry.digest,
                        entry.logical_bytes,
                        hash_of(&entry.metadata_bytes),
                        bytes.as_deref().map(hash_of),
                        session_mount,
                        project_mount,
                    ))
                    .map_err(encode_err)?,
                )
            }
            Self::LibraryCas {
                entry,
                bytes,
                quota_limit_bytes: _,
                expected_revision,
                request_hash,
            } => {
                if entry.owner != owner {
                    return Err(StoreError::InvalidInput(
                        "library entry owner does not match operation binding owner".into(),
                    ));
                }
                if let (Some(raw), Some(d)) = (bytes.as_deref(), entry.digest)
                    && Digest32::of_bytes(raw) != d
                {
                    return Err(StoreError::InvalidInput(
                        "library entry digest does not match supplied bytes".into(),
                    ));
                }
                let payload = if let Some(rh) = request_hash {
                    rh.as_bytes().to_vec()
                } else {
                    serde_json::to_vec(&(
                        "library.update",
                        owner,
                        &entry.object_id,
                        expected_revision,
                        &entry.title,
                        &entry.media_type,
                        entry.digest,
                        entry.logical_bytes,
                        hash_of(&entry.metadata_bytes),
                        bytes.as_deref().map(hash_of),
                    ))
                    .map_err(encode_err)?
                };
                (
                    TargetKind::Library,
                    entry.object_id.clone(),
                    "library.update",
                    payload,
                )
            }
            Self::LibraryDelete { object_id } => (
                TargetKind::Library,
                object_id.clone(),
                "library.delete",
                serde_json::to_vec(&("library.delete", owner, object_id)).map_err(encode_err)?,
            ),
            Self::LibraryMount {
                object_id,
                target_kind,
                target_id,
                mount,
            } => {
                if !matches!(target_kind.as_str(), "session" | "project") {
                    return Err(StoreError::InvalidInput(
                        "unsupported library mount target kind".into(),
                    ));
                }
                let method = if *mount {
                    "library.mount"
                } else {
                    "library.unmount"
                };
                (
                    TargetKind::Library,
                    format!("{object_id}:{target_kind}:{target_id}"),
                    method,
                    serde_json::to_vec(&(method, owner, object_id, target_kind, target_id, mount))
                        .map_err(encode_err)?,
                )
            }
            Self::TeamworkDelete {
                team_id,
                delete_session,
                ..
            } => (
                TargetKind::Teamwork,
                team_id.clone(),
                "teamwork.delete",
                serde_json::to_vec(&("teamwork.delete", owner, team_id, delete_session))
                    .map_err(encode_err)?,
            ),
            Self::ProjectReferencesSet {
                project_id,
                ref_ids,
            } => (
                TargetKind::Library,
                project_id.clone(),
                "project.references.set",
                serde_json::to_vec(&("project.references.set", owner, project_id, ref_ids))
                    .map_err(encode_err)?,
            ),
        };
        let input_hash = match self {
            Self::LibraryCas {
                request_hash: Some(rh),
                ..
            }
            | Self::TeamworkPut {
                request_hash: Some(rh),
                ..
            } => *rh,
            _ => Digest32::of_bytes(&payload),
        };
        let binding = RequestBinding {
            op_id: op_id.to_owned(),
            owner: owner.to_owned(),
            target_kind,
            session_id: None,
            subject: Some(subject),
            method: method.to_owned(),
            input_hash,
        };
        binding.validate()?;
        Ok(binding)
    }
}
