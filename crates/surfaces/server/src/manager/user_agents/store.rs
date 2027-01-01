//! Owner-scoped agent WASM manifest, shared root scanning, and SHA-256 deduplication storage.
use crate::config::{Agent, Config};
use microcrab_session::Error;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub(super) const USER_AGENT_MANIFEST_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PersonalStorageKind {
    Personal,
    SharedRootRef,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersonalAgentEntry {
    pub(crate) sha256: String,
    pub(crate) filename: String,
    pub(crate) bytes: u64,
    #[serde(default = "default_true")]
    pub(crate) enabled: bool,
    #[serde(rename = "storage")]
    pub(crate) storage_kind: PersonalStorageKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) shared_root_filename: Option<String>,
    pub(crate) added_at_ms: u64,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OwnerAgentManifest {
    pub(crate) version: u32,
    #[serde(default)]
    pub(crate) disabled_shared: BTreeSet<String>,
    #[serde(default)]
    pub(crate) entries: Vec<PersonalAgentEntry>,
}

impl Default for OwnerAgentManifest {
    fn default() -> Self {
        Self {
            version: USER_AGENT_MANIFEST_VERSION,
            disabled_shared: BTreeSet::new(),
            entries: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SharedRootAgent {
    pub(crate) path: PathBuf,
    pub(crate) filename: String,
    pub(crate) name: Option<String>,
    pub(crate) mode: Option<String>,
    pub(crate) restore_only: bool,
    pub(crate) bytes: u64,
    pub(crate) sha256: Option<String>,
    pub(crate) missing: bool,
}

pub(crate) fn valid_sha256_hex(raw: &str) -> bool {
    raw.len() == 64 && raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn user_agent_dir_segment(owner: &str) -> String {
    let clean = !owner.is_empty()
        && owner.len() <= 128
        && owner != "."
        && owner != ".."
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
    if clean {
        return owner.to_owned();
    }
    let prefix: String = owner
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    let trimmed = prefix.trim_matches('_');
    let label = if trimmed.is_empty() { "user" } else { trimmed };
    let digest = format!("{:x}", Sha256::digest(owner.as_bytes()));
    format!("{label}-{}", &digest[..12])
}

pub(crate) fn sanitize_wasm_filename(raw: Option<&str>) -> String {
    let base = raw
        .unwrap_or("agent.wasm")
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("agent.wasm")
        .trim();
    let filtered: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(120)
        .collect();
    let trimmed = filtered.trim_matches('.');
    if trimmed.is_empty() {
        "agent.wasm".to_owned()
    } else if trimmed.to_ascii_lowercase().ends_with(".wasm") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.wasm")
    }
}

pub(crate) fn shared_agents_root(config: &Config) -> PathBuf {
    config.data_dir.join("agents")
}

pub(crate) fn owner_agents_dir(config: &Config, owner: &str) -> PathBuf {
    shared_agents_root(config).join(user_agent_dir_segment(owner))
}

pub(crate) fn owner_manifest_path(config: &Config, owner: &str) -> PathBuf {
    owner_agents_dir(config, owner).join("manifest.json")
}

pub(crate) fn owner_wasm_path(config: &Config, owner: &str, sha256: &str) -> PathBuf {
    owner_agents_dir(config, owner).join(format!("{sha256}.wasm"))
}

pub(crate) fn write_atomic_bytes(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    let write_res = (|| -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if let Err(error) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(error.into());
    }
    Ok(())
}

pub(crate) fn read_manifest_blocking(
    config: &Config,
    owner: &str,
) -> Result<OwnerAgentManifest, Error> {
    let path = owner_manifest_path(config, owner);
    if !path.is_file() {
        return Ok(OwnerAgentManifest::default());
    }
    let raw = fs::read(&path)?;
    let parsed: OwnerAgentManifest = serde_json::from_slice(&raw)?;
    Ok(parsed)
}

pub(crate) fn write_manifest_blocking(
    config: &Config,
    owner: &str,
    manifest: &OwnerAgentManifest,
) -> Result<(), Error> {
    let path = owner_manifest_path(config, owner);
    let bytes = serde_json::to_vec_pretty(manifest)?;
    write_atomic_bytes(&path, &bytes)
}

fn hash_file_bounded(path: &Path) -> Option<(u64, String)> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    Some((bytes.len() as u64, digest))
}

pub(crate) fn scan_shared_root_blocking(config: &Config) -> Vec<SharedRootAgent> {
    let mut result = Vec::new();
    let mut seen_digests = HashMap::<String, usize>::new();
    let mut seen_paths = BTreeSet::<PathBuf>::new();

    for configured in config.configured_agents() {
        let canonical =
            fs::canonicalize(&configured.path).unwrap_or_else(|_| configured.path.clone());
        seen_paths.insert(canonical.clone());
        let filename = configured
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("agent.wasm")
            .to_owned();
        if let Some((bytes, digest)) = hash_file_bounded(&configured.path) {
            if let Some(&idx) = seen_digests.get(&digest) {
                let existing: &mut SharedRootAgent = &mut result[idx];
                if existing.name.is_none() && configured.name.is_some() {
                    existing.name = configured.name.clone();
                }
                if existing.mode.is_none() && configured.mode.is_some() {
                    existing.mode = configured.mode.clone();
                }
                continue;
            }
            let idx = result.len();
            seen_digests.insert(digest.clone(), idx);
            result.push(SharedRootAgent {
                path: configured.path.clone(),
                filename,
                name: configured.name.clone(),
                mode: configured.mode.clone(),
                restore_only: configured.restore_only,
                bytes,
                sha256: Some(digest),
                missing: false,
            });
        } else {
            result.push(SharedRootAgent {
                path: configured.path.clone(),
                filename,
                name: configured.name.clone(),
                mode: configured.mode.clone(),
                restore_only: configured.restore_only,
                bytes: 0,
                sha256: None,
                missing: true,
            });
        }
    }

    // Managed instances serve shared Agents strictly from `config.live_agents` (`shared_agents`).
    // Skip raw `<data_dir>/agents/*.wasm` drop-in scanning so rejected uploads or unreferenced
    // blobs can never enter live user selection.
    if config.live_agents.is_some() {
        return result;
    }

    // Non-recursive scan of direct `<data_dir>/agents/*.wasm` files (excludes user subdirs & symlinks).
    let root_dir = shared_agents_root(config);
    if let Ok(entries) = fs::read_dir(&root_dir) {
        let mut discovered_files: Vec<PathBuf> = Vec::new();
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            if !ft.is_file() {
                continue;
            }
            let p = entry.path();
            if p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("wasm"))
            {
                discovered_files.push(p);
            }
        }
        discovered_files.sort();
        for path in discovered_files {
            let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if seen_paths.contains(&canonical) {
                continue;
            }
            let Some((bytes, digest)) = hash_file_bounded(&path) else {
                continue;
            };
            if seen_digests.contains_key(&digest) {
                continue;
            }
            seen_paths.insert(canonical);
            seen_digests.insert(digest.clone(), result.len());
            let filename = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("agent.wasm")
                .to_owned();
            result.push(SharedRootAgent {
                path,
                filename,
                name: None,
                mode: None,
                restore_only: false,
                bytes,
                sha256: Some(digest),
                missing: false,
            });
        }
    }

    result
}

pub(crate) fn shared_item_to_config_agent(item: &SharedRootAgent) -> Agent {
    Agent {
        path: item.path.clone(),
        name: item.name.clone(),
        mode: item.mode.clone(),
        restore_only: item.restore_only,
    }
}
