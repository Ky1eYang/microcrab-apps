//! Read-only readiness inspection for managed first-visit setup.
//! Validates Web entry, discovered Agent components, schema-2 split Browser Sandbox
//! tiers (`installation.mjs` parity), and plugin catalog bytes using bounded ordinary
//! file reads and SHA-256 verification.
use crate::config::Agent;
use microcrab_app_bootstrap::fs::ordinary_file;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

const MAX_WEB_ENTRY_BYTES: usize = 16 * 1024 * 1024;
const MAX_MANIFEST_BYTES: usize = 64 * 1024;
const MAX_TIER_FILES: usize = 32;
const MAX_TIER_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
const MAX_PLUGIN_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceStatus {
    Verified,
    Unverified,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceEntry {
    pub kind: String,
    pub id: String,
    pub required: bool,
    pub revision: Option<String>,
    pub present: bool,
    pub status: ResourceStatus,
    pub cause: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadinessReport {
    pub profile: String,
    pub ready: bool,
    pub blocking_reasons: Vec<String>,
    pub warnings: Vec<String>,
    pub resources: Vec<ResourceEntry>,
}

#[derive(Debug, Clone)]
pub enum DeploymentProfile {
    Complete {
        required_plugins: Vec<String>,
    },
    Custom {
        name: String,
        require_web: bool,
        require_agent: bool,
        require_sandbox_light: bool,
        require_sandbox_python: bool,
        required_plugins: Vec<String>,
    },
}

impl Default for DeploymentProfile {
    fn default() -> Self {
        Self::Complete {
            required_plugins: Vec::new(),
        }
    }
}

impl DeploymentProfile {
    fn spec(&self) -> (&str, bool, bool, bool, bool, &[String]) {
        match self {
            Self::Complete { required_plugins } => (
                "complete",
                true,
                true,
                true,
                true,
                required_plugins.as_slice(),
            ),
            Self::Custom {
                name,
                require_web,
                require_agent,
                require_sandbox_light,
                require_sandbox_python,
                required_plugins,
            } => (
                name.as_str(),
                *require_web,
                *require_agent,
                *require_sandbox_light,
                *require_sandbox_python,
                required_plugins.as_slice(),
            ),
        }
    }
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn read_bounded_ordinary(path: &Path, max_bytes: usize) -> Result<Option<Vec<u8>>, String> {
    match ordinary_file(path) {
        Ok(Some(_)) => {}
        Ok(None) => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("unsafe or unreadable path: {}", e.kind())),
    }
    let meta = fs::symlink_metadata(path).map_err(|e| format!("metadata failed: {}", e.kind()))?;
    if !meta.is_file() {
        return Err("expected ordinary regular file".into());
    }
    if meta.len() > max_bytes as u64 {
        return Err(format!("file exceeds {max_bytes} byte limit"));
    }
    let file = fs::File::open(path).map_err(|e| format!("open failed: {}", e.kind()))?;
    let mut out = Vec::with_capacity(meta.len() as usize);
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut out)
        .map_err(|e| format!("read failed: {}", e.kind()))?;
    if out.len() > max_bytes {
        return Err(format!("file exceeds {max_bytes} byte limit"));
    }
    Ok(Some(out))
}

fn is_safe_segment(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() < 2 {
        return false;
    }
    let edge = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    let mid = |b: u8| edge(b) || b == b'.';
    edge(bytes[0]) && edge(bytes[bytes.len() - 1]) && bytes.iter().all(|&b| mid(b))
}

fn safe_relative_plugin_path(raw: &str) -> Option<PathBuf> {
    if raw.is_empty() || raw.starts_with('/') || raw.contains('\\') || raw.contains(':') {
        return None;
    }
    let mut out = PathBuf::new();
    for part in raw.split('/') {
        if part.is_empty() || part == "." || part == ".." || !is_safe_segment(part) {
            return None;
        }
        out.push(part);
    }
    Some(out)
}

#[derive(Deserialize)]
struct SplitPointer {
    schema: u64,
    kind: String,
    hash: String,
    tiers: SplitTiers,
}

#[derive(Deserialize)]
struct SplitTiers {
    light: String,
    python: String,
}

#[derive(Deserialize)]
struct TierManifest {
    schema: u64,
    tier: String,
    files: Vec<TierFile>,
}

#[derive(Deserialize)]
struct TierFile {
    path: String,
    size: u64,
    sha256: String,
}

#[derive(Deserialize)]
struct PluginIndex {
    version: u64,
    plugins: Vec<PluginIndexEntry>,
}

#[derive(Deserialize)]
struct PluginIndexEntry {
    id: String,
    file: String,
    sha256: String,
}

pub(crate) fn inspect_readiness(
    frontend_dir: &Path,
    agent_sources: &[Agent],
    profile: &DeploymentProfile,
) -> ReadinessReport {
    let (profile_name, req_web, req_agent, req_light, req_python, req_plugins) = profile.spec();
    let mut resources = Vec::new();
    let mut blocking_reasons = Vec::new();
    let mut warnings = Vec::new();

    // 1. Web entry
    let web_entry = inspect_web_entry(frontend_dir, req_web);
    if web_entry.required && web_entry.status != ResourceStatus::Verified {
        blocking_reasons.push(format!(
            "web_entry unavailable: {}",
            web_entry
                .cause
                .as_deref()
                .unwrap_or("missing or unverified")
        ));
    }
    resources.push(web_entry);

    // 2. Agent component discovery
    let agent_entry = inspect_agents(agent_sources, req_agent);
    if agent_entry.required && agent_entry.status != ResourceStatus::Verified {
        blocking_reasons.push(format!(
            "agent unavailable: {}",
            agent_entry
                .cause
                .as_deref()
                .unwrap_or("missing or unverified")
        ));
    }
    resources.push(agent_entry);

    // 3. Schema-2 split Browser Sandbox tiers
    let (light_entry, python_entry) = inspect_sandbox_tiers(frontend_dir, req_light, req_python);
    for entry in [&light_entry, &python_entry] {
        if entry.required && entry.status != ResourceStatus::Verified {
            blocking_reasons.push(format!(
                "{} {}: {}",
                entry.kind,
                entry.id,
                entry.cause.as_deref().unwrap_or("unverified")
            ));
        }
    }
    resources.push(light_entry);
    resources.push(python_entry);

    // 4. Plugins index & selected bytes
    let plugin_entries = inspect_plugins(frontend_dir, req_plugins);
    for entry in plugin_entries {
        if entry.status != ResourceStatus::Verified {
            if entry.required {
                blocking_reasons.push(format!(
                    "required plugin {} {}: {}",
                    entry.id,
                    match entry.status {
                        ResourceStatus::Unavailable => "unavailable",
                        ResourceStatus::Unverified => "unverified",
                        ResourceStatus::Verified => "verified",
                    },
                    entry.cause.as_deref().unwrap_or("validation failed")
                ));
            } else {
                warnings.push(format!(
                    "optional plugin {} excluded: {}",
                    entry.id,
                    entry.cause.as_deref().unwrap_or("validation failed")
                ));
            }
        }
        resources.push(entry);
    }

    ReadinessReport {
        profile: profile_name.to_owned(),
        ready: blocking_reasons.is_empty(),
        blocking_reasons,
        warnings,
        resources,
    }
}

fn inspect_web_entry(frontend_dir: &Path, required: bool) -> ResourceEntry {
    let path = frontend_dir.join("index.html");
    match read_bounded_ordinary(&path, MAX_WEB_ENTRY_BYTES) {
        Ok(Some(bytes)) if !bytes.is_empty() => ResourceEntry {
            kind: "web_entry".into(),
            id: "index.html".into(),
            required,
            revision: Some(sha256_hex(&bytes)),
            present: true,
            status: ResourceStatus::Verified,
            cause: None,
        },
        Ok(Some(_)) => ResourceEntry {
            kind: "web_entry".into(),
            id: "index.html".into(),
            required,
            revision: None,
            present: true,
            status: ResourceStatus::Unverified,
            cause: Some("index.html is empty".into()),
        },
        Ok(None) => ResourceEntry {
            kind: "web_entry".into(),
            id: "index.html".into(),
            required,
            revision: None,
            present: false,
            status: ResourceStatus::Unavailable,
            cause: Some("index.html not found in frontend_dir".into()),
        },
        Err(cause) => ResourceEntry {
            kind: "web_entry".into(),
            id: "index.html".into(),
            required,
            revision: None,
            present: false,
            status: ResourceStatus::Unverified,
            cause: Some(cause),
        },
    }
}

fn inspect_agents(agent_sources: &[Agent], required: bool) -> ResourceEntry {
    if agent_sources.is_empty() {
        return ResourceEntry {
            kind: "agent".into(),
            id: "default".into(),
            required,
            revision: None,
            present: false,
            status: ResourceStatus::Unavailable,
            cause: Some("no shared agent component configured".into()),
        };
    }
    let (components, unavailable_count) =
        crate::manager::assembly::main_components(agent_sources.to_vec());
    if let Some(first) = components.first() {
        let rev = first.digest.clone();
        let id = first
            .source
            .name
            .clone()
            .or_else(|| {
                first
                    .source
                    .path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "default".into());
        if unavailable_count > 0 {
            return ResourceEntry {
                kind: "agent".into(),
                id,
                required,
                revision: Some(rev),
                present: true,
                status: ResourceStatus::Unverified,
                cause: Some(format!(
                    "{unavailable_count} agent source(s) failed discovery"
                )),
            };
        }
        ResourceEntry {
            kind: "agent".into(),
            id,
            required,
            revision: Some(rev),
            present: true,
            status: ResourceStatus::Verified,
            cause: None,
        }
    } else {
        ResourceEntry {
            kind: "agent".into(),
            id: "default".into(),
            required,
            revision: None,
            present: false,
            status: if unavailable_count > 0 {
                ResourceStatus::Unverified
            } else {
                ResourceStatus::Unavailable
            },
            cause: Some("no valid agent component discovered".into()),
        }
    }
}

fn inspect_sandbox_tiers(
    frontend_dir: &Path,
    req_light: bool,
    req_python: bool,
) -> (ResourceEntry, ResourceEntry) {
    let split_dir = frontend_dir.join("browser-host").join("split");
    let pointer_path = split_dir.join("current.json");
    let pointer_bytes = match read_bounded_ordinary(&pointer_path, MAX_MANIFEST_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            let mk = |tier: &str, req: bool| ResourceEntry {
                kind: "sandbox_tier".into(),
                id: tier.into(),
                required: req,
                revision: None,
                present: false,
                status: ResourceStatus::Unavailable,
                cause: Some("browser-host/split/current.json missing".into()),
            };
            return (mk("light", req_light), mk("python", req_python));
        }
        Err(cause) => {
            let mk = |tier: &str, req: bool| ResourceEntry {
                kind: "sandbox_tier".into(),
                id: tier.into(),
                required: req,
                revision: None,
                present: false,
                status: ResourceStatus::Unverified,
                cause: Some(cause.clone()),
            };
            return (mk("light", req_light), mk("python", req_python));
        }
    };
    let pointer: SplitPointer = match serde_json::from_slice(&pointer_bytes) {
        Ok(p) => p,
        Err(_) => {
            let mk = |tier: &str, req: bool| ResourceEntry {
                kind: "sandbox_tier".into(),
                id: tier.into(),
                required: req,
                revision: None,
                present: true,
                status: ResourceStatus::Unverified,
                cause: Some("invalid split current.json JSON".into()),
            };
            return (mk("light", req_light), mk("python", req_python));
        }
    };
    let expected_hash_input = format!(
        r#"{{"light":"{}","python":"{}"}}"#,
        pointer.tiers.light, pointer.tiers.python
    );
    if pointer.schema != 2
        || pointer.kind != "browser-host"
        || !is_hex64(&pointer.hash)
        || !is_hex64(&pointer.tiers.light)
        || !is_hex64(&pointer.tiers.python)
        || sha256_hex(expected_hash_input.as_bytes()) != pointer.hash
    {
        let mk = |tier: &str, req: bool| ResourceEntry {
            kind: "sandbox_tier".into(),
            id: tier.into(),
            required: req,
            revision: None,
            present: true,
            status: ResourceStatus::Unverified,
            cause: Some("inconsistent schema-2 split installation identity".into()),
        };
        return (mk("light", req_light), mk("python", req_python));
    }

    let base_dir = split_dir.join(&pointer.hash);
    let light = inspect_single_tier(&base_dir, "light", &pointer.tiers.light, req_light);
    let python = inspect_single_tier(&base_dir, "python", &pointer.tiers.python, req_python);
    (light, python)
}

fn inspect_single_tier(
    base_dir: &Path,
    tier: &str,
    expected_sha: &str,
    required: bool,
) -> ResourceEntry {
    let manifest_path = base_dir.join(format!("{tier}.json"));
    let manifest_bytes = match read_bounded_ordinary(&manifest_path, MAX_MANIFEST_BYTES) {
        Ok(Some(b)) => b,
        Ok(None) => {
            return ResourceEntry {
                kind: "sandbox_tier".into(),
                id: tier.into(),
                required,
                revision: Some(expected_sha.into()),
                present: false,
                status: ResourceStatus::Unavailable,
                cause: Some(format!("{tier}.json missing")),
            };
        }
        Err(cause) => {
            return ResourceEntry {
                kind: "sandbox_tier".into(),
                id: tier.into(),
                required,
                revision: Some(expected_sha.into()),
                present: false,
                status: ResourceStatus::Unverified,
                cause: Some(cause),
            };
        }
    };
    if sha256_hex(&manifest_bytes) != expected_sha {
        return ResourceEntry {
            kind: "sandbox_tier".into(),
            id: tier.into(),
            required,
            revision: Some(expected_sha.into()),
            present: true,
            status: ResourceStatus::Unverified,
            cause: Some(format!("{tier}.json SHA-256 mismatch")),
        };
    }
    let manifest: TierManifest = match serde_json::from_slice(&manifest_bytes) {
        Ok(m) => m,
        Err(_) => {
            return ResourceEntry {
                kind: "sandbox_tier".into(),
                id: tier.into(),
                required,
                revision: Some(expected_sha.into()),
                present: true,
                status: ResourceStatus::Unverified,
                cause: Some(format!("invalid {tier}.json manifest")),
            };
        }
    };
    let (prefix, required_names): (&str, &[&str]) = if tier == "light" {
        (
            "light/",
            &["shell.wasm", "shell.mjs", "shell-worker.mjs", "realm.html"],
        )
    } else {
        (
            "pyodide/",
            &[
                "python.mjs",
                "python-worker.mjs",
                "pyodide.mjs",
                "pyodide.asm.js",
                "pyodide.asm.wasm",
                "python_stdlib.zip",
                "pyodide-lock.json",
            ],
        )
    };
    if manifest.schema != 2 || manifest.tier != tier || manifest.files.len() > MAX_TIER_FILES {
        return ResourceEntry {
            kind: "sandbox_tier".into(),
            id: tier.into(),
            required,
            revision: Some(expected_sha.into()),
            present: true,
            status: ResourceStatus::Unverified,
            cause: Some(format!("unexpected {tier} manifest header")),
        };
    }
    let mut seen = BTreeSet::new();
    let mut total = 0u64;
    for f in &manifest.files {
        let Some(name) = f.path.strip_prefix(prefix) else {
            return ResourceEntry {
                kind: "sandbox_tier".into(),
                id: tier.into(),
                required,
                revision: Some(expected_sha.into()),
                present: true,
                status: ResourceStatus::Unverified,
                cause: Some("unsafe tier file path prefix".into()),
            };
        };
        if !is_safe_segment(name)
            || !seen.insert(f.path.to_ascii_lowercase())
            || f.size == 0
            || !is_hex64(&f.sha256)
        {
            return ResourceEntry {
                kind: "sandbox_tier".into(),
                id: tier.into(),
                required,
                revision: Some(expected_sha.into()),
                present: true,
                status: ResourceStatus::Unverified,
                cause: Some("unsafe tier asset record".into()),
            };
        }
        total = match total.checked_add(f.size) {
            Some(v) if v <= MAX_TIER_TOTAL_BYTES => v,
            _ => {
                return ResourceEntry {
                    kind: "sandbox_tier".into(),
                    id: tier.into(),
                    required,
                    revision: Some(expected_sha.into()),
                    present: true,
                    status: ResourceStatus::Unverified,
                    cause: Some("tier exceeds cumulative byte budget".into()),
                };
            }
        };
    }
    for req_name in required_names {
        let expected_path = format!("{prefix}{req_name}");
        if !manifest.files.iter().any(|f| f.path == expected_path) {
            return ResourceEntry {
                kind: "sandbox_tier".into(),
                id: tier.into(),
                required,
                revision: Some(expected_sha.into()),
                present: true,
                status: ResourceStatus::Unavailable,
                cause: Some(format!("missing required tier file {req_name}")),
            };
        }
    }
    for f in &manifest.files {
        let file_path = base_dir.join(&f.path);
        match read_bounded_ordinary(&file_path, f.size as usize) {
            Ok(Some(bytes)) if bytes.len() as u64 == f.size && sha256_hex(&bytes) == f.sha256 => {}
            Ok(None) => {
                return ResourceEntry {
                    kind: "sandbox_tier".into(),
                    id: tier.into(),
                    required,
                    revision: Some(expected_sha.into()),
                    present: false,
                    status: ResourceStatus::Unavailable,
                    cause: Some(format!("missing tier asset {}", f.path)),
                };
            }
            Ok(Some(_)) => {
                return ResourceEntry {
                    kind: "sandbox_tier".into(),
                    id: tier.into(),
                    required,
                    revision: Some(expected_sha.into()),
                    present: true,
                    status: ResourceStatus::Unverified,
                    cause: Some(format!("size or SHA-256 mismatch for {}", f.path)),
                };
            }
            Err(cause) => {
                return ResourceEntry {
                    kind: "sandbox_tier".into(),
                    id: tier.into(),
                    required,
                    revision: Some(expected_sha.into()),
                    present: false,
                    status: ResourceStatus::Unverified,
                    cause: Some(cause),
                };
            }
        }
    }
    ResourceEntry {
        kind: "sandbox_tier".into(),
        id: tier.into(),
        required,
        revision: Some(expected_sha.into()),
        present: true,
        status: ResourceStatus::Verified,
        cause: None,
    }
}

fn inspect_plugins(frontend_dir: &Path, required_plugins: &[String]) -> Vec<ResourceEntry> {
    let plugins_dir = frontend_dir.join("plugins");
    let index_path = plugins_dir.join("current.json");
    let required_set: BTreeSet<&str> = required_plugins.iter().map(String::as_str).collect();
    let index_bytes = match read_bounded_ordinary(&index_path, MAX_MANIFEST_BYTES) {
        Ok(Some(b)) => b,
        Ok(None) => {
            return required_plugins
                .iter()
                .map(|id| ResourceEntry {
                    kind: "plugin".into(),
                    id: id.clone(),
                    required: true,
                    revision: None,
                    present: false,
                    status: ResourceStatus::Unavailable,
                    cause: Some("plugins/current.json missing".into()),
                })
                .collect();
        }
        Err(cause) => {
            let mut out: Vec<_> = required_plugins
                .iter()
                .map(|id| ResourceEntry {
                    kind: "plugin".into(),
                    id: id.clone(),
                    required: true,
                    revision: None,
                    present: false,
                    status: ResourceStatus::Unverified,
                    cause: Some(cause.clone()),
                })
                .collect();
            if out.is_empty() {
                out.push(ResourceEntry {
                    kind: "plugin".into(),
                    id: "current.json".into(),
                    required: false,
                    revision: None,
                    present: false,
                    status: ResourceStatus::Unverified,
                    cause: Some(cause),
                });
            }
            return out;
        }
    };
    let index: PluginIndex = match serde_json::from_slice::<PluginIndex>(&index_bytes) {
        Ok(idx) if idx.version == 1 => idx,
        _ => {
            let mut out: Vec<_> = required_plugins
                .iter()
                .map(|id| ResourceEntry {
                    kind: "plugin".into(),
                    id: id.clone(),
                    required: true,
                    revision: None,
                    present: true,
                    status: ResourceStatus::Unverified,
                    cause: Some("invalid plugins/current.json manifest".into()),
                })
                .collect();
            if out.is_empty() {
                out.push(ResourceEntry {
                    kind: "plugin".into(),
                    id: "current.json".into(),
                    required: false,
                    revision: None,
                    present: true,
                    status: ResourceStatus::Unverified,
                    cause: Some("invalid plugins/current.json manifest".into()),
                });
            }
            return out;
        }
    };
    let mut seen_ids = BTreeSet::new();
    let mut entries = Vec::new();
    for p in index.plugins {
        if !seen_ids.insert(p.id.clone()) {
            let is_req = required_set.contains(p.id.as_str());
            entries.push(ResourceEntry {
                kind: "plugin".into(),
                id: p.id,
                required: is_req,
                revision: None,
                present: true,
                status: ResourceStatus::Unverified,
                cause: Some("duplicate plugin id in plugins/current.json".into()),
            });
            continue;
        }
        let is_req = required_set.contains(p.id.as_str());
        if !is_hex64(&p.sha256) {
            entries.push(ResourceEntry {
                kind: "plugin".into(),
                id: p.id,
                required: is_req,
                revision: None,
                present: true,
                status: ResourceStatus::Unverified,
                cause: Some("invalid plugin SHA-256 digest".into()),
            });
            continue;
        }
        let Some(rel) = safe_relative_plugin_path(&p.file) else {
            entries.push(ResourceEntry {
                kind: "plugin".into(),
                id: p.id,
                required: is_req,
                revision: Some(p.sha256),
                present: false,
                status: ResourceStatus::Unverified,
                cause: Some("unsafe plugin relative path".into()),
            });
            continue;
        };
        let path = plugins_dir.join(rel);
        match read_bounded_ordinary(&path, MAX_PLUGIN_BYTES) {
            Ok(Some(bytes)) if sha256_hex(&bytes) == p.sha256 => entries.push(ResourceEntry {
                kind: "plugin".into(),
                id: p.id,
                required: is_req,
                revision: Some(p.sha256),
                present: true,
                status: ResourceStatus::Verified,
                cause: None,
            }),
            Ok(Some(_)) => entries.push(ResourceEntry {
                kind: "plugin".into(),
                id: p.id,
                required: is_req,
                revision: Some(p.sha256),
                present: true,
                status: ResourceStatus::Unverified,
                cause: Some("plugin SHA-256 mismatch".into()),
            }),
            Ok(None) => entries.push(ResourceEntry {
                kind: "plugin".into(),
                id: p.id,
                required: is_req,
                revision: Some(p.sha256),
                present: false,
                status: ResourceStatus::Unavailable,
                cause: Some("plugin file missing".into()),
            }),
            Err(cause) => entries.push(ResourceEntry {
                kind: "plugin".into(),
                id: p.id,
                required: is_req,
                revision: Some(p.sha256),
                present: false,
                status: ResourceStatus::Unverified,
                cause: Some(cause),
            }),
        }
    }
    for req_id in required_plugins {
        if !seen_ids.contains(req_id) {
            entries.push(ResourceEntry {
                kind: "plugin".into(),
                id: req_id.clone(),
                required: true,
                revision: None,
                present: false,
                status: ResourceStatus::Unavailable,
                cause: Some("required plugin absent from plugins/current.json".into()),
            });
        }
    }
    entries
}
