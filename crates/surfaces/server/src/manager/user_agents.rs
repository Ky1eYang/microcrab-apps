//! Owner-isolated workspace Agent WASM management, deduplication, live probing, and shared quota accounting.
mod store;
#[cfg(test)]
mod tests;

use super::{Manager, now, safe};
use crate::{auth::Principal, config::Agent};
use microcrab_agent_types::AgentInfo;
use microcrab_host_api::{FsApi, Host, HostAPI, HostInfo, NetApi, OsFamily, ProcessApi, ShellApi};
use microcrab_protocol::application::WireError;
use microcrab_session::runtime::wasm::{WasmAgent, WasmLimits, WasmProbeReport};
use microcrab_storage::library::{LibrarySource, LocalBlobOrigin};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::sync::Mutex as AsyncMutex;

pub(in crate::manager) use store::{owner_wasm_path, valid_sha256_hex};

#[derive(Default)]
pub(in crate::manager) struct UserAgentsState {
    owner_locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl UserAgentsState {
    fn lock_for(&self, owner: &str) -> Arc<AsyncMutex<()>> {
        self.owner_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(owner.to_owned())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }
}

/// Read-only fallback host for probing components when no live Project Host is selected.
/// WasmAgent::probe checks `supports()` and links WIT imports without invoking any Host effect.
pub(in crate::manager) struct ReadOnlyProbeHost;
impl ProcessApi for ReadOnlyProbeHost {}
impl FsApi for ReadOnlyProbeHost {}
impl NetApi for ReadOnlyProbeHost {}
impl ShellApi for ReadOnlyProbeHost {}
impl HostAPI for ReadOnlyProbeHost {
    fn supports(&self, operation: &str) -> bool {
        operation.starts_with("process.")
            || operation.starts_with("filesystem.")
            || operation.starts_with("net.")
    }
}
impl Host for ReadOnlyProbeHost {
    fn info(&self) -> Result<HostInfo, microcrab_host_api::ToolError> {
        Ok(HostInfo {
            os_family: OsFamily::Unix,
            os: "probe".into(),
            arch: "probe".into(),
            shell: "none".into(),
            path_separator: "/".into(),
            newline: "\n".into(),
            capabilities: Vec::new(),
            resources: None,
            virtual_shell: None,
            description: None,
        })
    }
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct UserAgentProbeView {
    pub(crate) healthy: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) abi_version: Option<String>,
    pub(crate) declared_imports: Vec<String>,
    pub(crate) capabilities: Vec<String>,
    pub(crate) agents: Vec<AgentInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) failure_phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) failure_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) diagnostic: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct UserAgentItemView {
    pub(crate) sha256: String,
    pub(crate) filename: String,
    pub(crate) source: &'static str,
    pub(crate) enabled: bool,
    pub(crate) restore_only: bool,
    pub(crate) bytes: u64,
    pub(crate) charged_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) shared_root_filename: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) configured_name: Option<String>,
    pub(crate) missing: bool,
    pub(crate) probe: UserAgentProbeView,
}

fn check_reserved_tools_on_report(report: &mut WasmProbeReport) {
    if !report.healthy {
        return;
    }
    let conflict = report.agents.iter().flat_map(|a| a.tools.iter()).find(|t| {
        super::external_speakers::admission::reserved(&t.name)
            || super::teamwork::tools::reserved(&t.name)
    });
    if let Some(tool) = conflict {
        report.healthy = false;
        report.failure_phase = Some("validate".into());
        report.failure_code = Some("reserved_tool".into());
        report.diagnostic = Some(format!(
            "Tool name '{}' is reserved by the Server catalog",
            tool.name
        ));
    }
}

fn probe_bytes_sync(bytes: &[u8], host: Arc<dyn Host>) -> WasmProbeReport {
    let mut report = WasmAgent::probe(bytes, WasmLimits::default(), host);
    check_reserved_tools_on_report(&mut report);
    report
}

fn to_probe_view(report: WasmProbeReport) -> UserAgentProbeView {
    UserAgentProbeView {
        healthy: report.healthy,
        abi_version: report.abi_version,
        declared_imports: report.declared_imports,
        capabilities: report.capabilities,
        agents: report.agents,
        failure_phase: report.failure_phase,
        failure_code: report.failure_code,
        diagnostic: report.diagnostic,
    }
}

async fn resolve_probe_host(
    manager: &Manager,
    owner: &str,
    project_id: Option<&str>,
) -> Arc<dyn Host> {
    if let Some(pid) = project_id
        && let Ok(host) = manager.project_host(owner, pid).await
    {
        return host;
    }
    Arc::new(ReadOnlyProbeHost)
}

fn invalid_wasm(message: impl Into<String>) -> WireError {
    WireError::new("invalid_wasm", message)
}

fn not_found(message: impl Into<String>) -> WireError {
    WireError::new("not_found", message)
}

impl Manager {
    /// Total bytes charged against the shared Personal Library quota by independent
    /// `.microcrab/agents/{user_id}/*.wasm` uploads (deduplicated root refs charge `0`).
    pub(in crate::manager) async fn user_agent_storage_bytes(&self, owner: &str) -> u64 {
        let config = self.config.clone();
        let owner_owned = owner.to_owned();
        tokio::task::spawn_blocking(move || {
            let Ok(manifest) = store::read_manifest_blocking(&config, &owner_owned) else {
                return 0;
            };
            manifest
                .entries
                .iter()
                .filter(|entry| entry.storage_kind == store::PersonalStorageKind::Personal)
                .map(|entry| entry.bytes)
                .sum()
        })
        .await
        .unwrap_or(0)
    }

    /// Remaining per-user Personal Library limits after subtracting personal Agent WASM bytes.
    pub(crate) async fn effective_library_limits(
        &self,
        owner: &str,
    ) -> microcrab_storage::library::LibraryLimits {
        let mut limits = self.config.personal_library.limits();
        let used_by_agents = self.user_agent_storage_bytes(owner).await;
        limits.max_user_bytes = limits.max_user_bytes.saturating_sub(used_by_agents);
        limits
    }

    /// Unified owner storage quota combining Personal Library objects + independent personal Agent WASMs.
    pub(crate) async fn unified_storage_quota(&self, owner: &str) -> Result<Value, WireError> {
        let base_limits = self.config.personal_library.limits();
        let records = self
            .personal_library
            .list(owner)
            .await
            .map_err(super::library::library_wire_error)?;
        let lib_quota = self
            .personal_library
            .quota(owner, base_limits)
            .await
            .map_err(super::library::library_wire_error)?;

        let mut images_bytes: u64 = 0;
        let mut captures_bytes: u64 = 0;
        let mut documents_bytes: u64 = 0;
        for record in &records {
            let len = record.summary.byte_length.unwrap_or(0);
            if let LibrarySource::LocalBlob { origin, .. } = &record.summary.source {
                if microcrab_session::admission::image::image_type(&record.summary.media_type)
                    .is_some()
                    || record.summary.media_type.starts_with("image/")
                {
                    images_bytes = images_bytes.saturating_add(len);
                } else if matches!(
                    origin,
                    LocalBlobOrigin::JobRedirect | LocalBlobOrigin::ToolCapture
                ) {
                    captures_bytes = captures_bytes.saturating_add(len);
                } else {
                    documents_bytes = documents_bytes.saturating_add(len);
                }
            }
        }

        let config = self.config.clone();
        let owner_owned = owner.to_owned();
        let (agent_wasm_bytes, agent_wasm_count, agent_wasm_dedup_count) =
            tokio::task::spawn_blocking(move || {
                let Ok(manifest) = store::read_manifest_blocking(&config, &owner_owned) else {
                    return (0u64, 0u64, 0u64);
                };
                let mut bytes = 0u64;
                let mut personal_count = 0u64;
                let mut dedup_count = 0u64;
                for entry in &manifest.entries {
                    match entry.storage_kind {
                        store::PersonalStorageKind::Personal => {
                            bytes = bytes.saturating_add(entry.bytes);
                            personal_count += 1;
                        }
                        store::PersonalStorageKind::SharedRootRef => {
                            dedup_count += 1;
                        }
                    }
                }
                (bytes, personal_count, dedup_count)
            })
            .await
            .unwrap_or((0, 0, 0));

        let used_bytes = lib_quota.used_bytes.saturating_add(agent_wasm_bytes);
        Ok(json!({
            "used_bytes": used_bytes,
            "max_bytes": base_limits.max_user_bytes,
            "object_count": lib_quota.object_count,
            "max_entries": base_limits.max_user_entries,
            "agent_wasm_count": agent_wasm_count,
            "agent_wasm_dedup_count": agent_wasm_dedup_count,
            "breakdown": {
                "images_bytes": images_bytes,
                "documents_bytes": documents_bytes,
                "captures_bytes": captures_bytes,
                "agent_wasm_bytes": agent_wasm_bytes,
            }
        }))
    }

    /// Resolve effective Agent candidate paths for `owner` (`Mode A`: inherits shared root + personal uploads).
    pub(in crate::manager) async fn resolve_owner_agent_sources(
        &self,
        owner: &str,
        restore: bool,
    ) -> Vec<Agent> {
        let config = self.config.clone();
        let owner_owned = owner.to_owned();
        tokio::task::spawn_blocking(move || {
            let shared = store::scan_shared_root_blocking(&config);
            let manifest = store::read_manifest_blocking(&config, &owner_owned).unwrap_or_default();
            let mut by_digest: BTreeMap<String, Agent> = BTreeMap::new();
            let mut result: Vec<Agent> = Vec::new();

            for item in &shared {
                if item.missing {
                    continue;
                }
                if !restore && item.restore_only {
                    continue;
                }
                if let Some(digest) = &item.sha256 {
                    if !restore && manifest.disabled_shared.contains(digest) {
                        continue;
                    }
                    by_digest.entry(digest.clone()).or_insert_with(|| {
                        let agent = store::shared_item_to_config_agent(item);
                        result.push(agent.clone());
                        agent
                    });
                } else {
                    result.push(store::shared_item_to_config_agent(item));
                }
            }

            let shared_map: HashMap<String, &store::SharedRootAgent> = shared
                .iter()
                .filter_map(|item| item.sha256.as_ref().map(|d| (d.clone(), item)))
                .collect();

            for entry in &manifest.entries {
                if !restore && !entry.enabled {
                    continue;
                }
                if by_digest.contains_key(&entry.sha256) {
                    continue;
                }
                let path = match entry.storage_kind {
                    store::PersonalStorageKind::Personal => {
                        owner_wasm_path(&config, &owner_owned, &entry.sha256)
                    }
                    store::PersonalStorageKind::SharedRootRef => shared_map
                        .get(&entry.sha256)
                        .map(|root_item| root_item.path.clone())
                        .unwrap_or_else(|| PathBuf::from(&entry.filename)),
                };
                if path.is_file() {
                    by_digest.insert(
                        entry.sha256.clone(),
                        Agent {
                            path: path.clone(),
                            name: None,
                            mode: None,
                            restore_only: false,
                        },
                    );
                    result.push(Agent {
                        path,
                        name: None,
                        mode: None,
                        restore_only: false,
                    });
                }
            }

            result
        })
        .await
        .unwrap_or_else(|_| self.config.configured_agents().cloned().collect())
    }

    pub(crate) async fn user_agents_list(
        &self,
        principal: &Principal,
        project_id: Option<&str>,
    ) -> Result<Value, WireError> {
        let host = resolve_probe_host(self, &principal.owner, project_id).await;
        let items = build_user_agent_views(self, &principal.owner, host, None).await?;
        let quota = self.unified_storage_quota(&principal.owner).await?;
        Ok(json!({ "items": items, "quota": quota }))
    }

    pub(crate) async fn user_agents_probe(
        &self,
        principal: &Principal,
        digest: Option<&str>,
        project_id: Option<&str>,
    ) -> Result<Value, WireError> {
        if let Some(d) = digest
            && !valid_sha256_hex(d)
        {
            return Err(WireError::new("invalid_params", "Invalid WASM SHA-256 digest"));
        }
        let host = resolve_probe_host(self, &principal.owner, project_id).await;
        let items = build_user_agent_views(self, &principal.owner, host, digest).await?;
        if let Some(d) = digest {
            let item = items
                .into_iter()
                .find(|row| row.sha256 == d)
                .ok_or_else(|| not_found("Agent WASM was not found"))?;
            return Ok(json!({ "item": item }));
        }
        let quota = self.unified_storage_quota(&principal.owner).await?;
        Ok(json!({ "items": items, "quota": quota }))
    }

    pub(crate) async fn user_agents_upload(
        &self,
        principal: &Principal,
        filename: Option<&str>,
        bytes: Vec<u8>,
        project_id: Option<&str>,
    ) -> Result<Value, WireError> {
        let max_component_bytes = WasmLimits::default().max_component_bytes;
        if bytes.len() > max_component_bytes {
            return Err(WireError::new(
                "request_too_large",
                format!(
                    "Agent WASM exceeds maximum component limit ({} bytes)",
                    max_component_bytes
                ),
            ));
        }
        if bytes.len() < 8 || &bytes[..4] != b"\0asm" {
            return Err(invalid_wasm(
                "Uploaded payload must start with valid WebAssembly binary magic (\\0asm)",
            ));
        }

        let owner = principal.owner.clone();
        let owner_lock = self.user_agents.lock_for(&owner);
        let _guard = owner_lock.lock().await;

        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        let clean_name = store::sanitize_wasm_filename(filename);
        let byte_len = bytes.len() as u64;
        let base_limits = self.config.personal_library.limits();
        let lib_quota = self
            .personal_library
            .quota(&owner, base_limits)
            .await
            .map_err(super::library::library_wire_error)?;

        let config = self.config.clone();
        let host = resolve_probe_host(self, &owner, project_id).await;
        let bytes_for_write = bytes.clone();
        let sha_for_task = sha256.clone();
        let owner_for_task = owner.clone();
        let name_for_task = clean_name.clone();

        let (deduplicated, charged_bytes, entry, probe_report) = tokio::task::spawn_blocking(move || -> Result<(bool, u64, UserAgentItemView, WasmProbeReport), WireError> {
            let shared = store::scan_shared_root_blocking(&config);
            let mut manifest = store::read_manifest_blocking(&config, &owner_for_task).map_err(safe)?;
            manifest.version = store::USER_AGENT_MANIFEST_VERSION;

            let matching_root = shared
                .iter()
                .find(|item| !item.missing && item.sha256.as_deref() == Some(sha_for_task.as_str()));

            let mut remove_personal_duplicate = false;
            let (dedup, charged, returned_filename, shared_root_filename, configured_name) =
                if let Some(root_item) = matching_root {
                    manifest.disabled_shared.remove(&sha_for_task);
                    let display_name = name_for_task.clone();
                    if let Some(existing) = manifest
                        .entries
                        .iter_mut()
                        .find(|e| e.sha256 == sha_for_task)
                    {
                        if existing.storage_kind == store::PersonalStorageKind::Personal {
                            remove_personal_duplicate = true;
                        }
                        existing.filename = name_for_task;
                        existing.enabled = true;
                        existing.storage_kind = store::PersonalStorageKind::SharedRootRef;
                        existing.shared_root_filename = Some(root_item.filename.clone());
                        existing.bytes = byte_len;
                    } else {
                        manifest.entries.push(store::PersonalAgentEntry {
                            sha256: sha_for_task.clone(),
                            filename: name_for_task,
                            bytes: byte_len,
                            enabled: true,
                            storage_kind: store::PersonalStorageKind::SharedRootRef,
                            shared_root_filename: Some(root_item.filename.clone()),
                            added_at_ms: now(),
                        });
                    }
                    (
                        true,
                        0u64,
                        display_name,
                        Some(root_item.filename.clone()),
                        root_item.name.clone(),
                    )
                } else {
                    let display_name = name_for_task.clone();
                    let existing_personal_bytes: u64 = manifest
                        .entries
                        .iter()
                        .filter(|e| e.storage_kind == store::PersonalStorageKind::Personal)
                        .map(|e| e.bytes)
                        .sum();
                    let already_stored = manifest.entries.iter().any(|e| {
                        e.sha256 == sha_for_task
                            && e.storage_kind == store::PersonalStorageKind::Personal
                            && owner_wasm_path(&config, &owner_for_task, &sha_for_task).is_file()
                    });
                    let additional_bytes = if already_stored { 0 } else { byte_len };
                    let total_after = lib_quota
                        .used_bytes
                        .saturating_add(existing_personal_bytes)
                        .saturating_add(additional_bytes);
                    if total_after > base_limits.max_user_bytes {
                        let mut wire = WireError::new(
                            "user_storage_quota_exceeded",
                            "Shared Personal Library storage byte quota exceeded",
                        );
                        wire.details = Some(Box::new(json!({
                            "reason": "library_storage_bytes",
                            "used_bytes": total_after,
                            "quota_bytes": base_limits.max_user_bytes,
                        })));
                        return Err(wire);
                    }
                    let wasm_dest = owner_wasm_path(&config, &owner_for_task, &sha_for_task);
                    if !already_stored {
                        store::write_atomic_bytes(&wasm_dest, &bytes_for_write).map_err(safe)?;
                    }
                    if let Some(existing) = manifest
                        .entries
                        .iter_mut()
                        .find(|e| e.sha256 == sha_for_task)
                    {
                        existing.filename = name_for_task;
                        existing.enabled = true;
                        existing.storage_kind = store::PersonalStorageKind::Personal;
                        existing.shared_root_filename = None;
                        existing.bytes = byte_len;
                    } else {
                        manifest.entries.push(store::PersonalAgentEntry {
                            sha256: sha_for_task.clone(),
                            filename: name_for_task,
                            bytes: byte_len,
                            enabled: true,
                            storage_kind: store::PersonalStorageKind::Personal,
                            shared_root_filename: None,
                            added_at_ms: now(),
                        });
                    }
                    (false, byte_len, display_name, None, None)
                };

            store::write_manifest_blocking(&config, &owner_for_task, &manifest).map_err(safe)?;
            if remove_personal_duplicate {
                let _ = std::fs::remove_file(owner_wasm_path(&config, &owner_for_task, &sha_for_task));
            }
            let probe = probe_bytes_sync(&bytes_for_write, host);
            let entry = UserAgentItemView {
                sha256: sha_for_task,
                filename: returned_filename,
                source: if dedup { "shared_root_ref" } else { "personal" },
                enabled: true,
                restore_only: false,
                bytes: byte_len,
                charged_bytes: charged,
                shared_root_filename,
                configured_name,
                missing: false,
                probe: to_probe_view(probe.clone()),
            };
            Ok((dedup, charged, entry, probe))
        })
        .await
        .map_err(|_| WireError::new("operation_failed", "Agent WASM writer worker failed"))??;

        let quota = self.unified_storage_quota(&owner).await?;
        Ok(json!({
            "entry": entry,
            "probe": probe_report,
            "deduplicated": deduplicated,
            "charged_bytes": charged_bytes,
            "quota": quota,
        }))
    }

    pub(crate) async fn user_agents_set_enabled(
        &self,
        principal: &Principal,
        digest: &str,
        enabled: bool,
    ) -> Result<Value, WireError> {
        if !valid_sha256_hex(digest) {
            return Err(WireError::new("invalid_params", "Invalid WASM SHA-256 digest"));
        }
        let owner = principal.owner.clone();
        let owner_lock = self.user_agents.lock_for(&owner);
        let _guard = owner_lock.lock().await;
        let config = self.config.clone();
        let digest_owned = digest.to_owned();
        let owner_for_task = owner.clone();
        tokio::task::spawn_blocking(move || -> Result<(), WireError> {
            let shared = store::scan_shared_root_blocking(&config);
            let mut manifest = store::read_manifest_blocking(&config, &owner_for_task).map_err(safe)?;
            manifest.version = store::USER_AGENT_MANIFEST_VERSION;
            let in_shared = shared
                .iter()
                .any(|item| item.sha256.as_deref() == Some(digest_owned.as_str()));
            let mut found = in_shared;
            if in_shared {
                if enabled {
                    manifest.disabled_shared.remove(&digest_owned);
                } else {
                    manifest.disabled_shared.insert(digest_owned.clone());
                }
            }
            if let Some(entry) = manifest
                .entries
                .iter_mut()
                .find(|entry| entry.sha256 == digest_owned)
            {
                entry.enabled = enabled;
                found = true;
            }
            if !found {
                return Err(not_found("Agent WASM digest was not found"));
            }
            store::write_manifest_blocking(&config, &owner_for_task, &manifest).map_err(safe)?;
            Ok(())
        })
        .await
        .map_err(|_| WireError::new("operation_failed", "Agent manifest update failed"))??;

        let items = build_user_agent_views(
            self,
            &owner,
            Arc::new(ReadOnlyProbeHost),
            Some(digest),
        )
        .await?;
        let item = items
            .into_iter()
            .find(|row| row.sha256 == digest)
            .ok_or_else(|| not_found("Agent WASM was not found"))?;
        let quota = self.unified_storage_quota(&owner).await?;
        Ok(json!({ "item": item, "quota": quota }))
    }

    pub(crate) async fn user_agents_delete(
        &self,
        principal: &Principal,
        digest: &str,
    ) -> Result<Value, WireError> {
        if !valid_sha256_hex(digest) {
            return Err(WireError::new("invalid_params", "Invalid WASM SHA-256 digest"));
        }
        let owner = principal.owner.clone();
        let owner_lock = self.user_agents.lock_for(&owner);
        let _guard = owner_lock.lock().await;
        let config = self.config.clone();
        let digest_owned = digest.to_owned();
        let owner_for_task = owner.clone();
        tokio::task::spawn_blocking(move || -> Result<(), WireError> {
            let mut manifest = store::read_manifest_blocking(&config, &owner_for_task).map_err(safe)?;
            let Some(pos) = manifest
                .entries
                .iter()
                .position(|entry| entry.sha256 == digest_owned)
            else {
                return Err(not_found(
                    "Personal agent entry not found (shared root binaries can be disabled instead)",
                ));
            };
            let removed = manifest.entries.remove(pos);
            store::write_manifest_blocking(&config, &owner_for_task, &manifest).map_err(safe)?;
            if removed.storage_kind == store::PersonalStorageKind::Personal {
                let path = owner_wasm_path(&config, &owner_for_task, &removed.sha256);
                let _ = std::fs::remove_file(path);
            }
            Ok(())
        })
        .await
        .map_err(|_| WireError::new("operation_failed", "Agent removal worker failed"))??;

        let quota = self.unified_storage_quota(&owner).await?;
        Ok(json!({ "deleted": true, "sha256": digest, "quota": quota }))
    }
}

async fn build_user_agent_views(
    manager: &Manager,
    owner: &str,
    host: Arc<dyn Host>,
    filter_digest: Option<&str>,
) -> Result<Vec<UserAgentItemView>, WireError> {
    let config = manager.config.clone();
    let owner_owned = owner.to_owned();
    let filter_owned = filter_digest.map(str::to_owned);
    tokio::task::spawn_blocking(move || -> Result<Vec<UserAgentItemView>, WireError> {
        let shared = store::scan_shared_root_blocking(&config);
        let manifest = store::read_manifest_blocking(&config, &owner_owned).map_err(safe)?;
        let entry_map: HashMap<&str, &store::PersonalAgentEntry> = manifest
            .entries
            .iter()
            .map(|e| (e.sha256.as_str(), e))
            .collect();

        let mut items = Vec::new();
        let mut covered = std::collections::HashSet::new();

        for root in &shared {
            let Some(digest) = &root.sha256 else {
                if filter_owned.is_some() {
                    continue;
                }
                items.push(UserAgentItemView {
                    sha256: String::new(),
                    filename: root.filename.clone(),
                    source: "shared_root",
                    enabled: !root.restore_only,
                    restore_only: root.restore_only,
                    bytes: 0,
                    charged_bytes: 0,
                    shared_root_filename: Some(root.filename.clone()),
                    configured_name: root.name.clone(),
                    missing: true,
                    probe: UserAgentProbeView {
                        healthy: false,
                        abi_version: None,
                        declared_imports: Vec::new(),
                        capabilities: Vec::new(),
                        agents: Vec::new(),
                        failure_phase: Some("file".into()),
                        failure_code: Some("missing_file".into()),
                        diagnostic: Some("Configured agent WASM file is missing on disk".into()),
                    },
                });
                continue;
            };
            covered.insert(digest.clone());
            if filter_owned.as_deref().is_some_and(|d| d != digest) {
                continue;
            }
            let personal_ref = entry_map.get(digest.as_str()).copied();
            let source = if personal_ref.is_some() {
                "shared_root_ref"
            } else {
                "shared_root"
            };
            let enabled = if let Some(entry) = personal_ref {
                entry.enabled && !manifest.disabled_shared.contains(digest)
            } else {
                !manifest.disabled_shared.contains(digest)
            };
            let probe = match std::fs::read(&root.path) {
                Ok(bytes) => to_probe_view(probe_bytes_sync(&bytes, host.clone())),
                Err(error) => UserAgentProbeView {
                    healthy: false,
                    abi_version: None,
                    declared_imports: Vec::new(),
                    capabilities: Vec::new(),
                    agents: Vec::new(),
                    failure_phase: Some("file".into()),
                    failure_code: Some("missing_file".into()),
                    diagnostic: Some(error.to_string()),
                },
            };
            items.push(UserAgentItemView {
                sha256: digest.clone(),
                filename: personal_ref
                    .map(|e| e.filename.clone())
                    .unwrap_or_else(|| root.filename.clone()),
                source,
                enabled,
                restore_only: root.restore_only,
                bytes: root.bytes,
                charged_bytes: 0,
                shared_root_filename: Some(root.filename.clone()),
                configured_name: root.name.clone(),
                missing: false,
                probe,
            });
        }

        for entry in &manifest.entries {
            if covered.contains(&entry.sha256) {
                continue;
            }
            if filter_owned
                .as_deref()
                .is_some_and(|d| d != entry.sha256.as_str())
            {
                continue;
            }
            let path = owner_wasm_path(&config, &owner_owned, &entry.sha256);
            let (missing, probe) = match std::fs::read(&path) {
                Ok(bytes) => (false, to_probe_view(probe_bytes_sync(&bytes, host.clone()))),
                Err(_) => (
                    true,
                    UserAgentProbeView {
                        healthy: false,
                        abi_version: None,
                        declared_imports: Vec::new(),
                        capabilities: Vec::new(),
                        agents: Vec::new(),
                        failure_phase: Some("file".into()),
                        failure_code: Some("missing_file".into()),
                        diagnostic: Some(
                            "Personal WASM binary missing; upload again to restore or delete entry"
                                .into(),
                        ),
                    },
                ),
            };
            items.push(UserAgentItemView {
                sha256: entry.sha256.clone(),
                filename: entry.filename.clone(),
                source: if entry.storage_kind == store::PersonalStorageKind::SharedRootRef {
                    "shared_root_ref"
                } else {
                    "personal"
                },
                enabled: entry.enabled,
                restore_only: false,
                bytes: entry.bytes,
                charged_bytes: if entry.storage_kind == store::PersonalStorageKind::Personal {
                    entry.bytes
                } else {
                    0
                },
                shared_root_filename: entry.shared_root_filename.clone(),
                configured_name: None,
                missing,
                probe,
            });
        }

        Ok(items)
    })
    .await
    .map_err(|_| WireError::new("operation_failed", "Agent inspection worker failed"))?
}
