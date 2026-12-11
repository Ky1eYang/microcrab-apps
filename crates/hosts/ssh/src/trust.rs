//! Host-key verification (`known_hosts`) with frontend TOFU confirmation and
//! fail-closed changed-key rejection.
use crate::{ApprovedHostKey, SshError};
use russh::keys::{
    Error as KnownHostsError, HashAlg, PublicKey, PublicKeyOrCertificate,
    known_hosts::{check_known_hosts_path, learn_known_hosts_path},
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

#[derive(Debug, Clone)]
pub struct KnownHostPaths {
    pub system_known_hosts: Option<PathBuf>,
    pub managed_known_hosts: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostKeyChallenge {
    pub host: String,
    pub port: u16,
    pub hop_index: usize,
    pub hop_role: String,
    pub key_type: String,
    pub fingerprint_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostKeyMismatch {
    pub host: String,
    pub port: u16,
    pub hop_index: usize,
    pub hop_role: String,
    pub key_type: String,
    pub fingerprint_sha256: String,
    pub known_hosts_path: String,
}

#[derive(Debug, Clone)]
pub enum TrustOutcome {
    Trusted,
    Challenge(HostKeyChallenge),
    Mismatch(HostKeyMismatch),
}

pub fn extract_public_key(key_or_cert: &PublicKeyOrCertificate) -> PublicKey {
    match key_or_cert {
        PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
        PublicKeyOrCertificate::Certificate(cert) => PublicKey::from(cert.public_key().clone()),
    }
}

fn known_host_label(host: &str, port: u16) -> String {
    if port == 22 {
        host.to_owned()
    } else {
        format!("[{host}]:{port}")
    }
}

fn ensure_managed_file_permissions(path: &Path) -> Result<(), SshError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            SshError::Transport(format!("failed to create {}: {err}", parent.display()))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    #[cfg(unix)]
    if path.exists() {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn verify_and_record_host_key_with_report(
    host: &str,
    port: u16,
    reported_host: &str,
    reported_port: u16,
    hop_index: usize,
    hop_role: &str,
    presented: &PublicKey,
    paths: &KnownHostPaths,
    approved: &[ApprovedHostKey],
) -> Result<TrustOutcome, SshError> {
    let fingerprint = presented.fingerprint(HashAlg::Sha256).to_string();
    let key_type = presented.algorithm().as_str().to_owned();
    let masked = reported_host != host || reported_port != port;

    // Fail closed first if ANY configured known_hosts file records a different key.
    let mut known_match = false;
    let mut candidate_paths: Vec<(&Path, bool)> = vec![(&paths.managed_known_hosts, true)];
    if let Some(system_path) = paths.system_known_hosts.as_deref() {
        candidate_paths.push((system_path, false));
    }

    for (path, _writable) in candidate_paths {
        if !path.is_file() {
            continue;
        }
        match check_known_hosts_path(host, port, presented, path) {
            Ok(true) => known_match = true,
            Ok(false) => {}
            Err(KnownHostsError::KeyChanged { .. }) => {
                return Ok(TrustOutcome::Mismatch(HostKeyMismatch {
                    host: reported_host.to_owned(),
                    port: reported_port,
                    hop_index,
                    hop_role: hop_role.to_owned(),
                    key_type,
                    fingerprint_sha256: fingerprint,
                    known_hosts_path: if masked {
                        "<server-known-hosts>".to_owned()
                    } else {
                        path.display().to_string()
                    },
                }));
            }
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "Ignoring unreadable known_hosts entry");
            }
        }
    }

    if known_match {
        return Ok(TrustOutcome::Trusted);
    }

    let user_approved = approved.iter().any(|item| {
        item.fingerprint_sha256 == fingerprint
            && ((item.host.eq_ignore_ascii_case(reported_host) && item.port == reported_port)
                || (!masked && item.host.eq_ignore_ascii_case(host) && item.port == port))
    });
    if user_approved {
        ensure_managed_file_permissions(&paths.managed_known_hosts)?;
        learn_known_hosts_path(host, port, presented, &paths.managed_known_hosts).map_err(
            |err| {
                SshError::Transport(format!(
                    "failed to persist approved host key to {}: {err}",
                    paths.managed_known_hosts.display()
                ))
            },
        )?;
        ensure_managed_file_permissions(&paths.managed_known_hosts)?;
        return Ok(TrustOutcome::Trusted);
    }

    Ok(TrustOutcome::Challenge(HostKeyChallenge {
        host: reported_host.to_owned(),
        port: reported_port,
        hop_index,
        hop_role: hop_role.to_owned(),
        key_type,
        fingerprint_sha256: fingerprint,
    }))
}

pub fn remove_known_host(managed_path: &Path, host: &str, port: u16) -> Result<bool, SshError> {
    if !managed_path.is_file() {
        return Ok(false);
    }
    let content = fs::read_to_string(managed_path).map_err(|err| {
        SshError::Transport(format!(
            "failed to read {}: {err}",
            managed_path.display()
        ))
    })?;
    let expected_label = known_host_label(host, port);
    let bracketed_22 = (port == 22).then(|| format!("[{host}]:22"));
    let plain_host = (port == 22).then_some(host);
    let mut kept = Vec::new();
    let mut removed = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            kept.push(line);
            continue;
        }
        let first_field = trimmed.split_whitespace().next().unwrap_or("");
        let matches = first_field.split(',').any(|entry| {
            entry.eq_ignore_ascii_case(&expected_label)
                || bracketed_22
                    .as_deref()
                    .is_some_and(|b| entry.eq_ignore_ascii_case(b))
                || plain_host.is_some_and(|plain| entry.eq_ignore_ascii_case(plain))
        });
        if matches {
            removed = true;
        } else {
            kept.push(line);
        }
    }
    if removed {
        let mut next = kept.join("\n");
        if !next.is_empty() {
            next.push('\n');
        }
        fs::write(managed_path, next).map_err(|err| {
            SshError::Transport(format!(
                "failed to update {}: {err}",
                managed_path.display()
            ))
        })?;
        ensure_managed_file_permissions(managed_path)?;
    }
    Ok(removed)
}

pub struct SshClientHandler {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) reported_host: String,
    pub(crate) reported_port: u16,
    pub(crate) hop_index: usize,
    pub(crate) hop_role: String,
    pub(crate) known_hosts: KnownHostPaths,
    pub(crate) approved: Vec<ApprovedHostKey>,
    pub(crate) trust_error: std::sync::Arc<Mutex<Option<SshError>>>,
}

impl russh::client::Handler for SshClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let pubkey = extract_public_key(server_public_key);
        match verify_and_record_host_key_with_report(
            &self.host,
            self.port,
            &self.reported_host,
            self.reported_port,
            self.hop_index,
            &self.hop_role,
            &pubkey,
            &self.known_hosts,
            &self.approved,
        ) {
            Ok(TrustOutcome::Trusted) => Ok(true),
            Ok(TrustOutcome::Challenge(challenge)) => {
                *self
                    .trust_error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) =
                    Some(SshError::HostKeyConfirmationRequired(challenge));
                Ok(false)
            }
            Ok(TrustOutcome::Mismatch(mismatch)) => {
                *self
                    .trust_error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) =
                    Some(SshError::HostKeyMismatch(Box::new(mismatch)));
                Ok(false)
            }
            Err(err) => {
                *self
                    .trust_error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(err);
                Ok(false)
            }
        }
    }
}
