//! Shared Agent WASM immutable blob storage, dynamic WIT inspection, and seed preservation.
//! Compatibility is derived strictly from each component's actual versioned WIT imports
//! via `WasmAgent::probe` (never hard-coded interface versions).
use super::store::{InstanceStore, SharedAgentRecord};
use crate::{
    config::{Agent, ConfigError},
    manager::user_agents::{ReadOnlyProbeHost, check_reserved_tools_on_report},
};
use microcrab_app_bootstrap::fs::{ensure_ordinary_dir, sync_dir};
use microcrab_session::runtime::wasm::{WasmAgent, WasmLimits};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

pub(crate) const MAX_SHARED_AGENT_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct SharedAgentMode {
    pub agent: String,
    pub mode: String,
    pub role: String,
}

#[derive(Debug, Clone)]
pub(crate) struct ProbedSharedAgent {
    pub abi_version: Option<String>,
    pub declared_imports: Vec<String>,
    pub modes: Vec<SharedAgentMode>,
    pub default_display_name: String,
}

/// Store managed immutable blobs under `<data_dir>/agents/managed/` so they stay
/// strictly outside the legacy unmanaged `<data_dir>/agents/*.wasm` drop-in scan.
pub(crate) fn shared_agents_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("agents").join("managed")
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[derive(Debug, Clone)]
pub(crate) struct PersistedBlob {
    pub digest: String,
    pub path: PathBuf,
    pub created_new: bool,
}

/// Persist verified WASM bytes immutably at `<data_dir>/agents/managed/<sha256>.wasm`.
/// Refuses to overwrite an existing file whose digest does not match.
pub(crate) fn persist_immutable_bytes(
    data_dir: &Path,
    bytes: &[u8],
) -> Result<PersistedBlob, ConfigError> {
    if bytes.is_empty() || bytes.len() > MAX_SHARED_AGENT_BYTES {
        return Err(ConfigError::new("agent", "invalid_agent_size"));
    }
    let digest = sha256_hex(bytes);
    let dir = shared_agents_dir(data_dir);
    if let Some(parent) = dir.parent() {
        ensure_ordinary_dir(parent, true)
            .map_err(|e| ConfigError::io_source("agent_storage", &e))?;
    }
    ensure_ordinary_dir(&dir, true).map_err(|e| ConfigError::io_source("agent_storage", &e))?;
    let target = dir.join(format!("{digest}.wasm"));
    if let Ok(meta) = fs::symlink_metadata(&target) {
        if !meta.file_type().is_file() {
            return Err(ConfigError::new("agent_storage", "invalid_blob_entry"));
        }
        let existing =
            fs::read(&target).map_err(|e| ConfigError::io_source("agent_storage", &e))?;
        if sha256_hex(&existing) != digest {
            return Err(ConfigError::new("agent_storage", "blob_digest_mismatch"));
        }
        return Ok(PersistedBlob {
            digest,
            path: target,
            created_new: false,
        });
    }
    let mut temp = tempfile::NamedTempFile::new_in(&dir)
        .map_err(|e| ConfigError::io_source("agent_storage", &e))?;
    std::io::Write::write_all(temp.as_file_mut(), bytes)
        .map_err(|e| ConfigError::io_source("agent_storage", &e))?;
    temp.as_file()
        .sync_all()
        .map_err(|e| ConfigError::io_source("agent_storage", &e))?;
    if let Err(e) = temp.persist_noclobber(&target) {
        if let Ok(meta) = fs::symlink_metadata(&target)
            && meta.file_type().is_file()
        {
            let existing =
                fs::read(&target).map_err(|err| ConfigError::io_source("agent_storage", &err))?;
            if sha256_hex(&existing) == digest {
                return Ok(PersistedBlob {
                    digest,
                    path: target,
                    created_new: false,
                });
            }
            return Err(ConfigError::new("agent_storage", "blob_digest_mismatch"));
        }
        return Err(ConfigError::io_source("agent_storage", &e.error));
    }
    sync_dir(&dir).map_err(|e| ConfigError::io_source("agent_storage", &e))?;
    Ok(PersistedBlob {
        digest,
        path: target,
        created_new: true,
    })
}

/// Probe WASM Component bytes strictly against the component's actual versioned WIT imports.
pub(crate) fn probe_agent_component(bytes: &[u8]) -> Result<ProbedSharedAgent, ConfigError> {
    if bytes.is_empty() || bytes.len() > MAX_SHARED_AGENT_BYTES {
        return Err(ConfigError::new("agent", "invalid_agent_size"));
    }
    let mut report = WasmAgent::probe(bytes, WasmLimits::default(), Arc::new(ReadOnlyProbeHost));
    check_reserved_tools_on_report(&mut report);
    if !report.healthy {
        let code = report
            .failure_code
            .as_deref()
            .unwrap_or("incompatible_agent");
        let detail = report
            .diagnostic
            .as_deref()
            .unwrap_or("WASM component failed compatibility probe");
        return Err(ConfigError::with_cause(
            "agent_probe",
            match code {
                "reserved_tool" => "reserved_tool",
                _ => "incompatible_agent",
            },
            detail,
        ));
    }
    let mut modes = Vec::new();
    let mut default_name = String::new();
    for info in &report.agents {
        if default_name.is_empty() && !info.name.is_empty() {
            default_name = info.name.clone();
        }
        for mode in &info.modes {
            modes.push(SharedAgentMode {
                agent: info.name.clone(),
                mode: mode.name.clone(),
                role: format!("{:?}", mode.role).to_ascii_lowercase(),
            });
        }
    }
    let trimmed_default: String = default_name.trim().chars().take(128).collect();
    if trimmed_default.is_empty() {
        default_name = "shared-agent".into();
    } else {
        default_name = trimmed_default;
    }
    Ok(ProbedSharedAgent {
        abi_version: report.abi_version,
        declared_imports: report.declared_imports,
        modes,
        default_display_name: default_name,
    })
}

/// Preserve image-seed WASM bytes under their SHA-256 in `<data_dir>/agents/managed/` and register
/// them only if no managed revision already exists for that `agent_id`.
pub(crate) fn ingest_seed_agents(
    store: &InstanceStore,
    sources: &[Agent],
    now_ms: i64,
) -> Result<(), ConfigError> {
    for (idx, source) in sources.iter().enumerate() {
        let stem = source
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("seed-agent");
        let raw_id = source.name.as_deref().unwrap_or(stem);
        let agent_id = sanitize_agent_id(raw_id);
        // Never persist or probe bytes for an already-managed agent_id: newer image
        // seeds must not override managed choices or leave unreferenced blobs behind.
        if store.get_latest_shared_agent(&agent_id)?.is_some() {
            continue;
        }
        let bytes = match fs::read(&source.path) {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!(
                    path = %source.path.display(),
                    error = %e,
                    "seed agent file unreadable; skipping seed preservation"
                );
                continue;
            }
        };
        let probed = match probe_agent_component(&bytes) {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(
                    path = %source.path.display(),
                    code = e.code,
                    cause = %e.cause,
                    "seed agent failed compatibility probe; skipping"
                );
                continue;
            }
        };
        let persisted = persist_immutable_bytes(store.data_dir(), &bytes)?;
        let imports_json = serde_json::to_string(&probed.declared_imports)
            .map_err(|_| ConfigError::new("agent", "encode_failed"))?;
        let modes_json = serde_json::to_string(&probed.modes)
            .map_err(|_| ConfigError::new("agent", "encode_failed"))?;
        let registered = store.register_seed_agent_if_absent(
            &agent_id,
            &persisted.digest,
            &persisted.path.to_string_lossy(),
            raw_id,
            probed.abi_version.as_deref(),
            &imports_json,
            &modes_json,
            idx == 0 && !source.restore_only,
            now_ms,
        );
        match registered {
            Ok(true) => {}
            Ok(false) => {
                if persisted.created_new {
                    let _ = fs::remove_file(&persisted.path);
                }
            }
            Err(e) => {
                if persisted.created_new {
                    let _ = fs::remove_file(&persisted.path);
                }
                return Err(e);
            }
        }
    }
    Ok(())
}

fn sanitize_agent_id(raw: &str) -> String {
    let mut out: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    if out.is_empty() {
        out.push_str("seed-agent");
    }
    out
}

/// Build the live `Vec<Agent>` list from `shared_agents`.
/// Active rows are offered for creation (`restore_only: false`); retired and superseded
/// revisions remain available as `restore_only: true` so pinned Sessions survive upgrades.
pub(crate) fn build_live_agents(rows: &[SharedAgentRecord]) -> Vec<Agent> {
    let mut seen_digests = BTreeSet::new();
    let mut out = Vec::new();
    for rec in rows {
        if !seen_digests.insert(rec.sha256.clone()) {
            continue;
        }
        let path = PathBuf::from(&rec.blob_path);
        if !path.is_file() {
            continue;
        }
        out.push(Agent {
            path,
            name: Some(rec.display_name.clone()),
            mode: None,
            restore_only: rec.status != "active",
        });
    }
    out
}
