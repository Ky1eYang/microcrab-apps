#![forbid(unsafe_code)]
//! Pure-Rust ProxySSH remote Host carrier built on `russh` + `russh-sftp`.

pub mod auth;
pub mod bootstrap;
pub mod config;
pub mod connector;
pub mod session;
#[cfg(test)]
mod tests;
pub mod trust;
pub mod vault;

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use thiserror::Error;

pub use auth::{AuthFailureDetails, ManagedKeypair, ensure_managed_keypair};
pub use bootstrap::{
    DaemonRecord, DaemonTransport, HostBinaryArtifact, HostBinaryCatalog, RemoteArch,
    RemoteBootstrapResult, RemoteOs, RemotePlatform, connect_and_bootstrap, ensure_remote_binary,
    ensure_remote_daemon, probe_remote_platform, stop_remote_daemon,
};
pub use config::{
    MaskedServerPreset, ResolvedHop, is_server_preset, list_masked_server_presets, resolve_target,
};
pub use connector::SshExecConnector;
pub use session::{ExecOutput, SshSession, connect_session, exec_capture};
pub use trust::{HostKeyChallenge, HostKeyMismatch, KnownHostPaths, remove_known_host};
pub use vault::{OwnerSshHop, OwnerSshKeyMeta, OwnerSshProfile};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedHostKey {
    pub host: String,
    pub port: u16,
    pub fingerprint_sha256: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshHopSpec {
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub identity_file: Option<String>,
    #[serde(default)]
    pub inline_private_key: Option<String>,
    #[serde(default)]
    pub passphrase: Option<String>,
}

impl std::fmt::Debug for SshHopSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshHopSpec")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("identity_file", &self.identity_file)
            .field(
                "inline_private_key",
                &self.inline_private_key.as_ref().map(|_| "<redacted>"),
            )
            .field("passphrase", &self.passphrase.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshTargetConfig {
    /// Hostname or `~/.ssh/config` host alias.
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub identity_file: Option<String>,
    #[serde(default)]
    pub inline_private_key: Option<String>,
    #[serde(default)]
    pub passphrase: Option<String>,
    #[serde(default)]
    pub allow_server_ambient_auth: bool,
    #[serde(default)]
    pub proxy_jump: Vec<SshHopSpec>,
    #[serde(default)]
    pub approved_host_keys: Vec<ApprovedHostKey>,
    #[serde(default)]
    pub workspace_root: Option<String>,
    #[serde(default)]
    pub remote_state_dir: Option<String>,
}

impl std::fmt::Debug for SshTargetConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshTargetConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("identity_file", &self.identity_file)
            .field(
                "inline_private_key",
                &self.inline_private_key.as_ref().map(|_| "<redacted>"),
            )
            .field("passphrase", &self.passphrase.as_ref().map(|_| "<redacted>"))
            .field(
                "allow_server_ambient_auth",
                &self.allow_server_ambient_auth,
            )
            .field("proxy_jump", &self.proxy_jump)
            .field("approved_host_keys", &self.approved_host_keys)
            .field("workspace_root", &self.workspace_root)
            .field("remote_state_dir", &self.remote_state_dir)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct SshRuntimeDirs {
    pub ssh_config_path: Option<PathBuf>,
    pub known_hosts_paths: KnownHostPaths,
    pub managed_key_dir: PathBuf,
    pub host_bins_dir: PathBuf,
}

impl SshRuntimeDirs {
    pub fn for_owner(data_dir: &std::path::Path, owner: &str, host_bins_dir: PathBuf) -> Self {
        let user_ssh = dirs::home_dir().map(|h| h.join(".ssh"));
        Self {
            ssh_config_path: user_ssh.as_ref().map(|d| d.join("config")),
            known_hosts_paths: KnownHostPaths {
                system_known_hosts: user_ssh.as_ref().map(|d| d.join("known_hosts")),
                managed_known_hosts: vault::owner_known_hosts_path(data_dir, owner),
            },
            managed_key_dir: vault::owner_managed_key_dir(data_dir, owner),
            host_bins_dir,
        }
    }
}

#[derive(Debug, Error)]
pub enum SshError {
    #[error("SSH configuration is invalid: {0}")]
    InvalidConfig(String),
    #[error("unknown SSH host key requires user confirmation for {0:?}")]
    HostKeyConfirmationRequired(HostKeyChallenge),
    #[error("SSH host key changed for {0:?}; connection aborted")]
    HostKeyMismatch(Box<HostKeyMismatch>),
    #[error("SSH key authentication failed for {}", .0.username)]
    AuthFailed(Box<AuthFailureDetails>),
    #[error("local pre-staged host binary missing for {target_triple} at {expected_path}")]
    HostBinaryMissing {
        target_triple: String,
        expected_path: String,
    },
    #[error("remote platform probe failed: {0}")]
    PlatformUnsupported(String),
    #[error("SSH transport error: {0}")]
    Transport(String),
    #[error("remote host bootstrap error: {0}")]
    Bootstrap(String),
}
