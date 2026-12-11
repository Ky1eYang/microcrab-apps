//! Owner-isolated SSH profiles and uploaded private keys stored under `<data_dir>/ssh/owners/<owner_sha256>/`.
use crate::SshError;
use russh::keys::{HashAlg, decode_secret_key, ssh_key};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fmt::Write as _,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn valid_id(raw: &str, kind: &str) -> Result<(), SshError> {
    if raw.is_empty()
        || raw.len() > 64
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(SshError::InvalidConfig(format!("invalid {kind} identifier")));
    }
    Ok(())
}

fn ensure_private_dir(path: &Path) -> Result<(), SshError> {
    fs::create_dir_all(path).map_err(|err| {
        SshError::Transport(format!("failed to create {}: {err}", path.display()))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|err| {
            SshError::Transport(format!("failed to chmod {}: {err}", path.display()))
        })?;
    }
    Ok(())
}

fn write_atomic_private(path: &Path, bytes: &[u8]) -> Result<(), SshError> {
    let Some(parent) = path.parent() else {
        return Err(SshError::Transport("missing parent directory for atomic write".into()));
    };
    ensure_private_dir(parent)?;
    let stem = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let tmp = parent.join(format!(".{stem}.{}.tmp", Uuid::new_v4().simple()));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let result = (|| -> Result<(), std::io::Error> {
        let mut file = opts.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if let Err(err) = result {
        let _ = fs::remove_file(&tmp);
        return Err(SshError::Transport(format!(
            "failed to write {}: {err}",
            path.display()
        )));
    }
    Ok(())
}

pub fn owner_dir(data_dir: &Path, owner: &str) -> PathBuf {
    let trimmed = owner.trim();
    let scope = if trimmed.is_empty() {
        "default".to_owned()
    } else {
        sha256_hex(trimmed)
    };
    data_dir.join("ssh").join("owners").join(scope)
}

pub fn owner_known_hosts_path(data_dir: &Path, owner: &str) -> PathBuf {
    owner_dir(data_dir, owner).join("known_hosts")
}

pub fn owner_managed_key_dir(data_dir: &Path, owner: &str) -> PathBuf {
    owner_dir(data_dir, owner).join("managed")
}

fn owner_profiles_path(data_dir: &Path, owner: &str) -> PathBuf {
    owner_dir(data_dir, owner).join("profiles.json")
}

fn owner_keys_dir(data_dir: &Path, owner: &str) -> PathBuf {
    owner_dir(data_dir, owner).join("keys")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerSshKeyMeta {
    pub key_id: String,
    pub label: String,
    pub fingerprint_sha256: String,
    pub encrypted: bool,
    pub created_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerSshHop {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_key_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerSshProfile {
    pub id: String,
    pub label: String,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proxy_jump: Vec<OwnerSshHop>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_state_dir: Option<String>,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectedKey {
    pub encrypted: bool,
    pub fingerprint_sha256: String,
}

pub fn inspect_private_key_pem(pem: &str) -> Result<InspectedKey, SshError> {
    let trimmed = pem.trim();
    if trimmed.is_empty() {
        return Err(SshError::InvalidConfig("SSH private key cannot be empty".into()));
    }
    if let Ok(openssh) = ssh_key::PrivateKey::from_openssh(trimmed) {
        return Ok(InspectedKey {
            encrypted: openssh.is_encrypted(),
            fingerprint_sha256: openssh.public_key().fingerprint(HashAlg::Sha256).to_string(),
        });
    }
    if let Ok(decoded) = decode_secret_key(trimmed, None) {
        return Ok(InspectedKey {
            encrypted: false,
            fingerprint_sha256: decoded.public_key().fingerprint(HashAlg::Sha256).to_string(),
        });
    }
    Err(SshError::InvalidConfig(
        "Unsupported or malformed SSH private key (OpenSSH PEM format required)".into(),
    ))
}

pub fn list_keys(data_dir: &Path, owner: &str) -> Result<Vec<OwnerSshKeyMeta>, SshError> {
    let dir = owner_keys_dir(data_dir, owner);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut keys = Vec::new();
    let entries = fs::read_dir(&dir).map_err(|err| {
        SshError::Transport(format!("failed to read {}: {err}", dir.display()))
    })?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !name.ends_with(".meta.json") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        if let Ok(meta) = serde_json::from_str::<OwnerSshKeyMeta>(&raw) {
            let key_path = dir.join(format!("{}.key", meta.key_id));
            if key_path.is_file() {
                keys.push(meta);
            }
        }
    }
    keys.sort_by_key(|k| std::cmp::Reverse(k.created_at_ms));
    Ok(keys)
}

pub fn save_key(
    data_dir: &Path,
    owner: &str,
    label: &str,
    pem: &str,
) -> Result<OwnerSshKeyMeta, SshError> {
    let inspected = inspect_private_key_pem(pem)?;
    let label = label.trim();
    if label.is_empty() || label.len() > 128 {
        return Err(SshError::InvalidConfig(
            "SSH key label must be 1..=128 characters".into(),
        ));
    }
    let key_id = format!("k_{}", &Uuid::new_v4().simple().to_string()[..16]);
    let dir = owner_keys_dir(data_dir, owner);
    ensure_private_dir(&dir)?;
    let key_path = dir.join(format!("{key_id}.key"));
    let meta_path = dir.join(format!("{key_id}.meta.json"));
    let meta = OwnerSshKeyMeta {
        key_id,
        label: label.to_owned(),
        fingerprint_sha256: inspected.fingerprint_sha256,
        encrypted: inspected.encrypted,
        created_at_ms: now_ms(),
    };
    let normalized_pem = format!("{}\n", pem.trim());
    write_atomic_private(&key_path, normalized_pem.as_bytes())?;
    let meta_bytes = serde_json::to_vec_pretty(&meta)
        .map_err(|err| SshError::Transport(format!("failed to serialize key metadata: {err}")))?;
    write_atomic_private(&meta_path, &meta_bytes)?;
    Ok(meta)
}

pub fn delete_key(data_dir: &Path, owner: &str, key_id: &str) -> Result<bool, SshError> {
    valid_id(key_id, "SSH vault key")?;
    let dir = owner_keys_dir(data_dir, owner);
    let key_path = dir.join(format!("{key_id}.key"));
    let meta_path = dir.join(format!("{key_id}.meta.json"));
    let mut removed = false;
    if key_path.exists() {
        fs::remove_file(&key_path).map_err(|err| {
            SshError::Transport(format!("failed to remove {}: {err}", key_path.display()))
        })?;
        removed = true;
    }
    if meta_path.exists() {
        fs::remove_file(&meta_path).map_err(|err| {
            SshError::Transport(format!("failed to remove {}: {err}", meta_path.display()))
        })?;
        removed = true;
    }
    Ok(removed)
}

pub fn resolve_key_path(data_dir: &Path, owner: &str, key_id: &str) -> Result<PathBuf, SshError> {
    valid_id(key_id, "SSH vault key")?;
    let key_path = owner_keys_dir(data_dir, owner).join(format!("{key_id}.key"));
    let meta = fs::symlink_metadata(&key_path).map_err(|_| {
        SshError::InvalidConfig(format!("SSH vault key '{key_id}' does not exist"))
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(SshError::InvalidConfig(format!(
            "SSH vault key '{key_id}' is not an ordinary file"
        )));
    }
    Ok(key_path)
}

pub fn list_profiles(data_dir: &Path, owner: &str) -> Result<Vec<OwnerSshProfile>, SshError> {
    let path = owner_profiles_path(data_dir, owner);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(&path).map_err(|err| {
        SshError::Transport(format!("failed to read {}: {err}", path.display()))
    })?;
    let mut profiles: Vec<OwnerSshProfile> = serde_json::from_str(&raw).map_err(|err| {
        SshError::Transport(format!("failed to parse {}: {err}", path.display()))
    })?;
    profiles.sort_by_key(|p| std::cmp::Reverse(p.updated_at_ms));
    Ok(profiles)
}

pub fn save_profile(
    data_dir: &Path,
    owner: &str,
    mut profile: OwnerSshProfile,
) -> Result<OwnerSshProfile, SshError> {
    profile.host = profile.host.trim().to_owned();
    if profile.host.is_empty() {
        return Err(SshError::InvalidConfig("SSH profile host is required".into()));
    }
    profile.label = profile.label.trim().to_owned();
    if profile.label.is_empty() {
        profile.label = profile.host.clone();
    }
    if profile.id.trim().is_empty() {
        profile.id = format!("p_{}", &Uuid::new_v4().simple().to_string()[..16]);
    } else {
        valid_id(&profile.id, "SSH profile")?;
    }
    if let Some(ref key_id) = profile.vault_key_id {
        let _ = resolve_key_path(data_dir, owner, key_id)?;
    }
    for hop in &profile.proxy_jump {
        if hop.host.trim().is_empty() {
            return Err(SshError::InvalidConfig(
                "ProxyJump hop host cannot be empty".into(),
            ));
        }
        if let Some(ref key_id) = hop.vault_key_id {
            let _ = resolve_key_path(data_dir, owner, key_id)?;
        }
    }
    profile.updated_at_ms = now_ms();

    let mut existing = list_profiles(data_dir, owner)?;
    existing.retain(|item| item.id != profile.id);
    existing.push(profile.clone());
    existing.sort_by_key(|p| std::cmp::Reverse(p.updated_at_ms));

    let bytes = serde_json::to_vec_pretty(&existing)
        .map_err(|err| SshError::Transport(format!("failed to serialize SSH profiles: {err}")))?;
    write_atomic_private(&owner_profiles_path(data_dir, owner), &bytes)?;
    Ok(profile)
}

pub fn delete_profile(data_dir: &Path, owner: &str, profile_id: &str) -> Result<bool, SshError> {
    valid_id(profile_id, "SSH profile")?;
    let path = owner_profiles_path(data_dir, owner);
    if !path.is_file() {
        return Ok(false);
    }
    let mut existing = list_profiles(data_dir, owner)?;
    let before = existing.len();
    existing.retain(|item| item.id != profile_id);
    if existing.len() == before {
        return Ok(false);
    }
    let bytes = serde_json::to_vec_pretty(&existing)
        .map_err(|err| SshError::Transport(format!("failed to serialize SSH profiles: {err}")))?;
    write_atomic_private(&path, &bytes)?;
    Ok(true)
}
