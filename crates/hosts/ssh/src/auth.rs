//! Key-only SSH authentication (explicit keys, SSH Agent, managed keypair).
//! Password and keyboard-interactive authentication are strictly unsupported.
use crate::{config::ResolvedHop, trust::SshClientHandler, SshError};
use russh::client::{AuthResult, Handle};
use russh::keys::{
    Algorithm, PrivateKey, PrivateKeyWithHashAlg, PublicKey, agent::AgentIdentity,
    agent::client::AgentClient, decode_secret_key, load_secret_key, ssh_key::LineEnding,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedKeypair {
    pub private_key_path: String,
    pub public_key_openssh: String,
    pub fingerprint_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthFailureDetails {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password_auth_unsupported: bool,
    pub tried_sources: Vec<String>,
    pub suggested_public_key_openssh: Option<String>,
    pub install_guidance: String,
}

pub fn ensure_managed_keypair(ssh_dir: &Path) -> Result<ManagedKeypair, SshError> {
    fs::create_dir_all(ssh_dir).map_err(|err| {
        SshError::Transport(format!("failed to create {}: {err}", ssh_dir.display()))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(ssh_dir, fs::Permissions::from_mode(0o700));
    }

    let priv_path = ssh_dir.join("id_ed25519");
    let pub_path = ssh_dir.join("id_ed25519.pub");
    let key = if priv_path.is_file() {
        load_secret_key(&priv_path, None).map_err(|err| {
            SshError::InvalidConfig(format!(
                "failed to load managed SSH key {}: {err}",
                priv_path.display()
            ))
        })?
    } else {
        let generated = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).map_err(|err| {
            SshError::Transport(format!("failed to generate Ed25519 SSH keypair: {err}"))
        })?;
        let pem = generated.to_openssh(LineEnding::LF).map_err(|err| {
            SshError::Transport(format!("failed to encode OpenSSH private key: {err}"))
        })?;
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        {
            use std::io::Write;
            let mut file = opts.open(&priv_path).map_err(|err| {
                SshError::Transport(format!("failed to create {}: {err}", priv_path.display()))
            })?;
            file.write_all(pem.as_bytes()).map_err(|err| {
                SshError::Transport(format!("failed to write {}: {err}", priv_path.display()))
            })?;
            file.sync_all().map_err(|err| {
                SshError::Transport(format!("failed to sync {}: {err}", priv_path.display()))
            })?;
        }
        let pub_text = format!(
            "{}\n",
            generated
                .public_key()
                .to_openssh()
                .map_err(|err| SshError::Transport(format!("failed to format public key: {err}")))?
        );
        fs::write(&pub_path, pub_text.as_bytes()).map_err(|err| {
            SshError::Transport(format!("failed to write {}: {err}", pub_path.display()))
        })?;
        generated
    };

    let public_key_openssh = key
        .public_key()
        .to_openssh()
        .map_err(|err| SshError::Transport(format!("failed to format public key: {err}")))?;
    let fingerprint_sha256 = key
        .public_key()
        .fingerprint(russh::keys::HashAlg::Sha256)
        .to_string();
    Ok(ManagedKeypair {
        private_key_path: priv_path.display().to_string(),
        public_key_openssh,
        fingerprint_sha256,
    })
}

async fn resolve_rsa_hash(
    handle: &Handle<SshClientHandler>,
    algo: &Algorithm,
) -> Option<russh::keys::HashAlg> {
    if matches!(algo, Algorithm::Rsa { .. }) {
        handle
            .best_supported_rsa_hash()
            .await
            .ok()
            .flatten()
            .flatten()
    } else {
        None
    }
}

async fn try_key_file(
    handle: &mut Handle<SshClientHandler>,
    username: &str,
    path: &Path,
    label: &str,
    passphrase: Option<&str>,
    tried: &mut Vec<String>,
) -> bool {
    if !path.is_file() {
        return false;
    }
    let key = match load_secret_key(path, passphrase) {
        Ok(key) => key,
        Err(err) => {
            tried.push(format!("{label} (unreadable: {err})"));
            return false;
        }
    };
    let hash_alg = resolve_rsa_hash(handle, &key.algorithm()).await;
    match handle
        .authenticate_publickey(username, PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg))
        .await
    {
        Ok(AuthResult::Success) => {
            tried.push(format!("{label} (accepted)"));
            true
        }
        Ok(AuthResult::Failure { .. }) => {
            tried.push(format!("{label} (rejected)"));
            false
        }
        Err(err) => {
            tried.push(format!("{label} (error: {err})"));
            false
        }
    }
}

async fn connect_dynamic_agent(
) -> Result<AgentClient<Box<dyn russh::keys::agent::client::AgentStream + Send + Unpin>>, String> {
    #[cfg(unix)]
    {
        AgentClient::connect_env()
            .await
            .map(AgentClient::dynamic)
            .map_err(|err| format!("SSH_AUTH_SOCK unavailable: {err}"))
    }
    #[cfg(windows)]
    {
        if let Some(sock) = std::env::var_os("SSH_AUTH_SOCK")
            && !sock.is_empty()
            && let Ok(client) = AgentClient::connect_named_pipe(sock).await
        {
            return Ok(client.dynamic());
        }
        AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent")
            .await
            .map(AgentClient::dynamic)
            .map_err(|err| format!("Windows OpenSSH agent unavailable: {err}"))
    }
}

async fn try_ssh_agent(
    handle: &mut Handle<SshClientHandler>,
    username: &str,
    tried: &mut Vec<String>,
) -> bool {
    let mut agent = match connect_dynamic_agent().await {
        Ok(agent) => agent,
        Err(reason) => {
            tried.push(format!("agent ({reason})"));
            return false;
        }
    };
    let identities = match agent.request_identities().await {
        Ok(ids) => ids,
        Err(err) => {
            tried.push(format!("agent (request_identities failed: {err})"));
            return false;
        }
    };
    for identity in identities {
        let pubkey = match &identity {
            AgentIdentity::PublicKey { key, .. } => key.clone(),
            AgentIdentity::Certificate { certificate, .. } => {
                PublicKey::from(certificate.public_key().clone())
            }
        };
        let hash_alg = resolve_rsa_hash(handle, &pubkey.algorithm()).await;
        match handle
            .authenticate_publickey_with(username, pubkey, hash_alg, &mut agent)
            .await
        {
            Ok(AuthResult::Success) => {
                tried.push("agent-key (accepted)".to_owned());
                return true;
            }
            Ok(AuthResult::Failure { .. }) => {
                tried.push("agent-key (rejected)".to_owned());
            }
            Err(err) => {
                tried.push(format!("agent-key (error: {err})"));
            }
        }
    }
    false
}

async fn try_inline_key(
    handle: &mut Handle<SshClientHandler>,
    username: &str,
    pem: &str,
    passphrase: Option<&str>,
    tried: &mut Vec<String>,
) -> bool {
    let label = "inline-key";
    let key = match decode_secret_key(pem.trim(), passphrase) {
        Ok(key) => key,
        Err(err) => {
            tried.push(format!("{label} (unusable: {err})"));
            return false;
        }
    };
    let hash_alg = resolve_rsa_hash(handle, &key.algorithm()).await;
    match handle
        .authenticate_publickey(username, PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg))
        .await
    {
        Ok(AuthResult::Success) => {
            tried.push(format!("{label} (accepted)"));
            true
        }
        Ok(AuthResult::Failure { .. }) => {
            tried.push(format!("{label} (rejected)"));
            false
        }
        Err(err) => {
            tried.push(format!("{label} (error: {err})"));
            false
        }
    }
}

pub async fn authenticate_session(
    handle: &mut Handle<SshClientHandler>,
    hop: &ResolvedHop,
    managed_key_dir: &Path,
) -> Result<(), SshError> {
    let mut tried = Vec::new();
    let passphrase = hop.passphrase.as_deref();

    // 1. One-shot browser-supplied inline private key (memory-only, never persisted).
    if let Some(pem) = hop.inline_private_key.as_deref()
        && try_inline_key(handle, &hop.username, pem, passphrase, &mut tried).await
    {
        return Ok(());
    }

    // 2. Explicit vault or preset-configured identity files.
    let explicit_label = if hop.allow_server_ambient_auth {
        "server-preset-key"
    } else {
        "vault-key"
    };
    for path in &hop.identity_files {
        if try_key_file(handle, &hop.username, path, explicit_label, passphrase, &mut tried).await {
            return Ok(());
        }
    }

    // 3. Server-ambient auth (SSH Agent & host OS `~/.ssh/id_*`) is permitted ONLY
    // when authenticating via a verified server built-in preset.
    let mut fallback_keys: Vec<(PathBuf, &'static str)> = Vec::new();
    if hop.allow_server_ambient_auth {
        if try_ssh_agent(handle, &hop.username, &mut tried).await {
            return Ok(());
        }
        if let Some(home) = dirs::home_dir() {
            for name in ["id_ed25519", "id_ecdsa", "id_rsa"] {
                let candidate = home.join(".ssh").join(name);
                if !hop.identity_files.contains(&candidate) {
                    fallback_keys.push((candidate, "server-default-key"));
                }
            }
        }
    }

    // 4. Owner-scoped MicroCrab-managed Ed25519 keypair.
    let managed = ensure_managed_keypair(managed_key_dir).ok();
    if let Some(ref kp) = managed {
        let p = PathBuf::from(&kp.private_key_path);
        if !hop.identity_files.contains(&p)
            && !fallback_keys.iter().any(|(existing, _)| existing == &p)
        {
            fallback_keys.push((p, "managed-key"));
        }
    }

    for (path, label) in fallback_keys {
        if try_key_file(handle, &hop.username, &path, label, passphrase, &mut tried).await {
            return Ok(());
        }
    }

    let suggested_public_key_openssh = managed.map(|kp| kp.public_key_openssh);
    let (reported_host, reported_port, reported_user, target_desc) =
        if hop.allow_server_ambient_auth {
            let alias = if hop.is_target && !hop.alias.is_empty() {
                hop.alias.clone()
            } else {
                "<server-preset>".to_owned()
            };
            (alias.clone(), 0u16, "<server-preset>".to_owned(), alias)
        } else {
            (
                hop.host_name.clone(),
                hop.port,
                hop.username.clone(),
                format!("{}:{}", hop.host_name, hop.port),
            )
        };
    let guidance = format!(
        "Password SSH authentication is not supported. Add an authorized public key to ~{user}/.ssh/authorized_keys on {target_desc} (or provide a readable private key / unlock your SSH Agent) and retry.",
        user = reported_user,
    );
    Err(SshError::AuthFailed(Box::new(AuthFailureDetails {
        host: reported_host,
        port: reported_port,
        username: reported_user,
        password_auth_unsupported: true,
        tried_sources: tried,
        suggested_public_key_openssh,
        install_guidance: guidance,
    })))
}
