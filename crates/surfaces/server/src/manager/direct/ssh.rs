//! SSH remote host parameters, sanitized saved profiles, typed errors, and setup helpers.
use crate::manager::Manager;
use microcrab_protocol::application::WireError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(feature = "ssh")]
use serde_json::json;

fn default_ssh_port() -> u16 {
    22
}

#[cfg_attr(not(feature = "ssh"), allow(dead_code))]
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SshHopParams {
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub identity_file: Option<String>,
    #[serde(default)]
    pub vault_key_id: Option<String>,
    #[serde(default)]
    pub inline_private_key: Option<String>,
    #[serde(default)]
    pub passphrase: Option<String>,
}

#[cfg_attr(not(feature = "ssh"), allow(dead_code))]
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SshApprovedHostKey {
    pub host: String,
    pub port: u16,
    pub fingerprint_sha256: String,
}

#[cfg_attr(not(feature = "ssh"), allow(dead_code))]
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SshConnectParams {
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub preset_alias: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub identity_file: Option<String>,
    #[serde(default)]
    pub vault_key_id: Option<String>,
    #[serde(default)]
    pub inline_private_key: Option<String>,
    #[serde(default)]
    pub passphrase: Option<String>,
    #[serde(default)]
    pub proxy_jump: Vec<SshHopParams>,
    #[serde(default)]
    pub approved_host_keys: Vec<SshApprovedHostKey>,
    #[serde(default)]
    pub workspace_root: Option<String>,
    #[serde(default)]
    pub remote_state_dir: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct SshSavedHop {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_key_id: Option<String>,
}

/// Persisted SSH profile deliberately omits passphrases, inline private keys, and temporary approvals.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct SshSavedProfile {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proxy_jump: Vec<SshSavedHop>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_state_dir: Option<String>,
}

impl SshConnectParams {
    pub(super) fn to_saved_profile(&self) -> SshSavedProfile {
        let preset_alias = self
            .preset_alias
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let vault_key_id = self
            .vault_key_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        SshSavedProfile {
            host: self.host.trim().to_owned(),
            preset_alias,
            port: self.port,
            username: self
                .username
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            vault_key_id,
            proxy_jump: self
                .proxy_jump
                .iter()
                .map(|hop| SshSavedHop {
                    host: hop.host.trim().to_owned(),
                    port: hop.port,
                    username: hop.username.clone(),
                    vault_key_id: hop
                        .vault_key_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                })
                .collect(),
            workspace_root: self.workspace_root.clone(),
            remote_state_dir: self.remote_state_dir.clone(),
        }
    }
}

impl SshSavedProfile {
    pub(super) fn to_connect_params(&self) -> SshConnectParams {
        SshConnectParams {
            host: self.host.clone(),
            preset_alias: self.preset_alias.clone(),
            port: self.port,
            username: self.username.clone(),
            identity_file: None,
            vault_key_id: self.vault_key_id.clone(),
            inline_private_key: None,
            passphrase: None,
            proxy_jump: self
                .proxy_jump
                .iter()
                .map(|hop| SshHopParams {
                    host: hop.host.clone(),
                    port: hop.port,
                    username: hop.username.clone(),
                    identity_file: None,
                    vault_key_id: hop.vault_key_id.clone(),
                    inline_private_key: None,
                    passphrase: None,
                })
                .collect(),
            approved_host_keys: Vec::new(),
            workspace_root: self.workspace_root.clone(),
            remote_state_dir: self.remote_state_dir.clone(),
        }
    }
}

#[cfg_attr(not(feature = "ssh"), allow(dead_code))]
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveVaultHopParams {
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub vault_key_id: Option<String>,
}

#[cfg_attr(not(feature = "ssh"), allow(dead_code))]
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveVaultProfileParams {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub vault_key_id: Option<String>,
    #[serde(default)]
    pub private_key_pem: Option<String>,
    #[serde(default)]
    pub key_label: Option<String>,
    #[serde(default)]
    pub proxy_jump: Vec<SaveVaultHopParams>,
    #[serde(default)]
    pub workspace_root: Option<String>,
    #[serde(default)]
    pub remote_state_dir: Option<String>,
}

#[cfg_attr(not(feature = "ssh"), allow(dead_code))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeleteVaultIdParams {
    pub id: String,
}

#[cfg_attr(not(feature = "ssh"), allow(dead_code))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RemoveKnownHostParams {
    pub host: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
}

fn bad_ssh_target(message: impl Into<String>) -> WireError {
    WireError::new("invalid_request", message)
}

fn validate_token_chars(label: &str, value: &str) -> Result<(), WireError> {
    if value.is_empty()
        || value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, '/' | '?' | '#'))
    {
        return Err(bad_ssh_target(format!(
            "SSH {label} contains invalid characters"
        )));
    }
    Ok(())
}

fn validate_remote_path_input(label: &str, value: Option<&str>) -> Result<(), WireError> {
    let Some(raw) = value else {
        return Ok(());
    };
    if raw.chars().any(|ch| {
        matches!(
            ch,
            '\0' | '\r' | '\n' | '"' | '&' | '|' | '<' | '>' | '^' | '%' | '!' | ';' | '`'
        )
    }) {
        return Err(bad_ssh_target(format!(
            "SSH {label} contains disallowed control or shell characters"
        )));
    }
    Ok(())
}

pub(super) fn canonical_ssh_url(params: &SshConnectParams) -> Result<String, WireError> {
    validate_remote_path_input("workspace_root", params.workspace_root.as_deref())?;
    validate_remote_path_input("remote_state_dir", params.remote_state_dir.as_deref())?;
    let host = if params.host.trim().is_empty() {
        params.preset_alias.as_deref().map(str::trim).unwrap_or("")
    } else {
        params.host.trim()
    };
    if host.is_empty() {
        return Err(bad_ssh_target("SSH target host must not be empty"));
    }
    let clean_host = host.trim_matches(['[', ']']);
    validate_token_chars("host", clean_host)?;
    let host_part = if clean_host.contains(':') {
        format!("[{clean_host}]")
    } else {
        clean_host.to_owned()
    };
    let user_prefix = if let Some(user) = params
        .username
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    {
        validate_token_chars("username", user)?;
        format!("{user}@")
    } else {
        String::new()
    };
    let port_suffix = match params.port {
        Some(0) => return Err(bad_ssh_target("SSH port must be nonzero")),
        Some(port) => format!(":{port}"),
        None => String::new(),
    };
    Ok(format!("ssh://{user_prefix}{host_part}{port_suffix}"))
}

pub(super) fn parse_ssh_url_into_params(
    raw_url: &str,
    overlay: Option<SshConnectParams>,
) -> Result<(String, SshConnectParams), WireError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        let params = overlay.ok_or_else(|| {
            WireError::new(
                "host_transport_unavailable",
                "SSH host address or connection settings are required",
            )
        })?;
        let canonical = canonical_ssh_url(&params)?;
        return Ok((canonical, params));
    }

    let parsed = url::Url::parse(trimmed).map_err(|err| {
        WireError::new(
            "host_transport_unavailable",
            format!("SSH address is not a valid URL: {err}"),
        )
    })?;
    if parsed.scheme() != "ssh" {
        return Err(WireError::new(
            "host_transport_unavailable",
            "SSH transport requires an ssh:// address",
        ));
    }
    if parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || (!parsed.path().is_empty() && parsed.path() != "/")
    {
        return Err(WireError::new(
            "invalid_request",
            "SSH address cannot embed a password, path, query, or fragment; password authentication is unsupported",
        ));
    }
    let url_host = parsed
        .host_str()
        .map(|h| h.trim_matches(['[', ']']).to_owned())
        .filter(|h| !h.is_empty())
        .ok_or_else(|| bad_ssh_target("SSH URL must specify a target host"))?;
    let url_port = parsed.port();
    let url_user = (!parsed.username().is_empty()).then(|| parsed.username().to_owned());

    let mut params = overlay.unwrap_or(SshConnectParams {
        host: url_host.clone(),
        preset_alias: None,
        port: url_port,
        username: url_user.clone(),
        identity_file: None,
        vault_key_id: None,
        inline_private_key: None,
        passphrase: None,
        proxy_jump: Vec::new(),
        approved_host_keys: Vec::new(),
        workspace_root: None,
        remote_state_dir: None,
    });
    if params.host.trim().is_empty() {
        params.host = params
            .preset_alias
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or(url_host);
    } else if params
        .preset_alias
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none()
        && !params
            .host
            .trim()
            .trim_matches(['[', ']'])
            .eq_ignore_ascii_case(&url_host)
    {
        return Err(bad_ssh_target(
            "SSH URL host conflicts with structured SSH host setting",
        ));
    }
    if params.port.is_none() {
        params.port = url_port;
    }
    if params
        .username
        .as_deref()
        .is_none_or(|u| u.trim().is_empty())
    {
        params.username = url_user;
    }
    let canonical = canonical_ssh_url(&params)?;
    Ok((canonical, params))
}

#[cfg(feature = "ssh")]
pub(super) fn runtime_dirs_for_owner(
    config: &crate::config::Config,
    owner: &str,
) -> microcrab_host_ssh::SshRuntimeDirs {
    microcrab_host_ssh::SshRuntimeDirs::for_owner(
        &config.data_dir,
        owner,
        config.effective_ssh_host_bins_dir(),
    )
}

#[cfg(feature = "ssh")]
pub(super) fn to_target_config(
    data_dir: &std::path::Path,
    owner: &str,
    dirs: &microcrab_host_ssh::SshRuntimeDirs,
    params: &SshConnectParams,
    directory: Option<&str>,
) -> Result<microcrab_host_ssh::SshTargetConfig, WireError> {
    validate_remote_path_input("directory", directory)?;
    validate_remote_path_input("workspace_root", params.workspace_root.as_deref())?;
    validate_remote_path_input("remote_state_dir", params.remote_state_dir.as_deref())?;
    if params
        .identity_file
        .as_deref()
        .is_some_and(|raw| !raw.trim().is_empty())
        || params.proxy_jump.iter().any(|hop| {
            hop.identity_file
                .as_deref()
                .is_some_and(|raw| !raw.trim().is_empty())
        })
    {
        return Err(bad_ssh_target(
            "Direct server filesystem private key paths are disabled; select a server preset, an uploaded vault key, or provide a key file",
        ));
    }

    let workspace_root = params.workspace_root.clone().or_else(|| {
        directory
            .filter(|d| !d.trim().is_empty())
            .map(str::to_owned)
    });
    let approved_host_keys = params
        .approved_host_keys
        .iter()
        .map(|k| microcrab_host_ssh::ApprovedHostKey {
            host: k.host.clone(),
            port: k.port,
            fingerprint_sha256: k.fingerprint_sha256.clone(),
        })
        .collect();

    if let Some(alias) = params
        .preset_alias
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !microcrab_host_ssh::is_server_preset(dirs.ssh_config_path.as_deref(), alias) {
            return Err(bad_ssh_target(format!(
                "Unknown server SSH preset '{alias}'"
            )));
        }
        return Ok(microcrab_host_ssh::SshTargetConfig {
            host: alias.to_owned(),
            port: None,
            username: None,
            identity_file: None,
            inline_private_key: None,
            passphrase: params.passphrase.clone(),
            allow_server_ambient_auth: true,
            proxy_jump: Vec::new(),
            approved_host_keys,
            workspace_root,
            remote_state_dir: params.remote_state_dir.clone(),
        });
    }

    let identity_file = if let Some(key_id) = params
        .vault_key_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let resolved = microcrab_host_ssh::vault::resolve_key_path(data_dir, owner, key_id)
            .map_err(map_ssh_error)?;
        Some(resolved.display().to_string())
    } else {
        None
    };

    let mut proxy_jump = Vec::with_capacity(params.proxy_jump.len());
    for hop in &params.proxy_jump {
        let hop_identity = if let Some(key_id) = hop
            .vault_key_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let resolved = microcrab_host_ssh::vault::resolve_key_path(data_dir, owner, key_id)
                .map_err(map_ssh_error)?;
            Some(resolved.display().to_string())
        } else {
            None
        };
        proxy_jump.push(microcrab_host_ssh::SshHopSpec {
            host: hop.host.trim().to_owned(),
            port: hop.port,
            username: hop.username.clone(),
            identity_file: hop_identity,
            inline_private_key: hop.inline_private_key.clone(),
            passphrase: hop.passphrase.clone(),
        });
    }

    Ok(microcrab_host_ssh::SshTargetConfig {
        host: params.host.trim().to_owned(),
        port: params.port,
        username: params
            .username
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(str::to_owned),
        identity_file,
        inline_private_key: params.inline_private_key.clone(),
        passphrase: params.passphrase.clone(),
        allow_server_ambient_auth: false,
        proxy_jump,
        approved_host_keys,
        workspace_root,
        remote_state_dir: params.remote_state_dir.clone(),
    })
}

pub(super) fn merge_saved_ssh_params(params: &mut SshConnectParams, saved: &SshSavedProfile) {
    let incoming_preset = params
        .preset_alias
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let saved_preset = saved
        .preset_alias
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let incoming_host = params.host.trim();
    let saved_host = saved.host.trim();

    let compatible = match (incoming_preset, saved_preset) {
        (Some(a), Some(b)) => a == b,
        (None, Some(b)) => incoming_host.is_empty() || incoming_host.eq_ignore_ascii_case(b),
        (Some(_), None) => false,
        (None, None) => incoming_host.is_empty() || incoming_host.eq_ignore_ascii_case(saved_host),
    };
    if !compatible {
        return;
    }

    if incoming_preset.is_none() && saved_preset.is_some() {
        params.preset_alias = saved.preset_alias.clone();
    }
    if incoming_host.is_empty() && !saved_host.is_empty() {
        params.host = saved.host.clone();
    }
    if params.port.is_none() {
        params.port = saved.port;
    }
    if params
        .username
        .as_deref()
        .map(str::trim)
        .is_none_or(str::is_empty)
    {
        params.username = saved.username.clone();
    }
    if params
        .vault_key_id
        .as_deref()
        .map(str::trim)
        .is_none_or(str::is_empty)
    {
        params.vault_key_id = saved.vault_key_id.clone();
    }
    if params
        .workspace_root
        .as_deref()
        .map(str::trim)
        .is_none_or(str::is_empty)
    {
        params.workspace_root = saved.workspace_root.clone();
    }
    if params
        .remote_state_dir
        .as_deref()
        .map(str::trim)
        .is_none_or(str::is_empty)
    {
        params.remote_state_dir = saved.remote_state_dir.clone();
    }

    if params.proxy_jump.is_empty() && !saved.proxy_jump.is_empty() {
        params.proxy_jump = saved
            .proxy_jump
            .iter()
            .map(|hop| SshHopParams {
                host: hop.host.clone(),
                port: hop.port,
                username: hop.username.clone(),
                identity_file: None,
                vault_key_id: hop.vault_key_id.clone(),
                inline_private_key: None,
                passphrase: None,
            })
            .collect();
    } else if params.proxy_jump.len() == saved.proxy_jump.len() {
        for (target_hop, saved_hop) in params.proxy_jump.iter_mut().zip(&saved.proxy_jump) {
            if !target_hop
                .host
                .trim()
                .eq_ignore_ascii_case(saved_hop.host.trim())
            {
                continue;
            }
            if target_hop.port.is_none() {
                target_hop.port = saved_hop.port;
            }
            if target_hop
                .username
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
            {
                target_hop.username = saved_hop.username.clone();
            }
            if target_hop
                .vault_key_id
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
            {
                target_hop.vault_key_id = saved_hop.vault_key_id.clone();
            }
        }
    }
}

#[cfg(feature = "ssh")]
fn format_reported_endpoint(host: &str, port: u16) -> String {
    if port == 0 {
        host.to_owned()
    } else {
        format!("{host}:{port}")
    }
}

#[cfg(feature = "ssh")]
pub(super) fn map_ssh_error(error: microcrab_host_ssh::SshError) -> WireError {
    use microcrab_host_ssh::SshError;
    match error {
        SshError::HostKeyConfirmationRequired(ch) => {
            let endpoint = format_reported_endpoint(&ch.host, ch.port);
            let mut wire = WireError::new(
                "ssh_host_key_confirmation_required",
                format!(
                    "Unknown SSH host key for {endpoint} ({}); confirm fingerprint {} to continue",
                    ch.key_type, ch.fingerprint_sha256
                ),
            );
            wire.details = Some(Box::new(json!({
                "host": ch.host,
                "port": ch.port,
                "hop_index": ch.hop_index,
                "hop_role": ch.hop_role,
                "key_type": ch.key_type,
                "fingerprint_sha256": ch.fingerprint_sha256,
            })));
            wire
        }
        SshError::HostKeyMismatch(m) => {
            let endpoint = format_reported_endpoint(&m.host, m.port);
            let mut wire = WireError::new(
                "ssh_host_key_mismatch",
                format!("SSH host key changed for {endpoint}; connection aborted"),
            );
            wire.details = Some(Box::new(json!({
                "host": m.host,
                "port": m.port,
                "hop_index": m.hop_index,
                "hop_role": m.hop_role,
                "key_type": m.key_type,
                "fingerprint_sha256": m.fingerprint_sha256,
            })));
            wire
        }
        SshError::AuthFailed(d) => {
            let endpoint = format_reported_endpoint(&d.host, d.port);
            let mut wire = WireError::new(
                "ssh_auth_failed",
                format!(
                    "SSH key authentication failed for {}@{}; password authentication is not supported",
                    d.username, endpoint
                ),
            );
            wire.details = Some(Box::new(json!({
                "host": d.host,
                "port": d.port,
                "username": d.username,
                "password_auth_unsupported": d.password_auth_unsupported,
                "tried_sources": d.tried_sources,
                "suggested_public_key_openssh": d.suggested_public_key_openssh,
                "install_guidance": d.install_guidance,
            })));
            wire
        }
        SshError::HostBinaryMissing {
            target_triple,
            expected_path,
        } => {
            let mut wire = WireError::new(
                "ssh_host_binary_missing",
                format!(
                    "Pre-staged microcrab-host binary missing for {target_triple} at {expected_path}"
                ),
            );
            wire.details = Some(Box::new(json!({
                "target_triple": target_triple,
                "expected_path": expected_path,
            })));
            wire
        }
        SshError::InvalidConfig(msg) => WireError::new("invalid_request", msg),
        SshError::PlatformUnsupported(msg)
        | SshError::Transport(msg)
        | SshError::Bootstrap(msg) => WireError::new("host_transport_unavailable", msg),
    }
}

impl Manager {
    pub(crate) async fn ssh_config_hosts(&self, owner: &str) -> Result<Value, WireError> {
        #[cfg(feature = "ssh")]
        {
            let dirs = runtime_dirs_for_owner(&self.config, owner);
            let data_dir = self.config.data_dir.clone();
            let owner = owner.to_owned();
            let (server_presets, owner_profiles, owner_keys) =
                tokio::task::spawn_blocking(move || {
                    let server_presets = microcrab_host_ssh::list_masked_server_presets(
                        dirs.ssh_config_path.as_deref(),
                    )?;
                    let owner_profiles =
                        microcrab_host_ssh::vault::list_profiles(&data_dir, &owner)?;
                    let owner_keys = microcrab_host_ssh::vault::list_keys(&data_dir, &owner)?;
                    Ok::<_, microcrab_host_ssh::SshError>((
                        server_presets,
                        owner_profiles,
                        owner_keys,
                    ))
                })
                .await
                .map_err(|_| WireError::new("internal_error", "SSH config task failed"))?
                .map_err(map_ssh_error)?;
            Ok(json!({
                "server_presets": server_presets,
                "owner_profiles": owner_profiles,
                "owner_keys": owner_keys,
            }))
        }
        #[cfg(not(feature = "ssh"))]
        {
            let _ = owner;
            Err(WireError::new(
                "host_transport_unavailable",
                "This server build does not include the SSH host carrier",
            ))
        }
    }

    pub(crate) async fn ssh_ensure_keypair(&self, owner: &str) -> Result<Value, WireError> {
        #[cfg(feature = "ssh")]
        {
            let dirs = runtime_dirs_for_owner(&self.config, owner);
            let keypair = tokio::task::spawn_blocking(move || {
                microcrab_host_ssh::ensure_managed_keypair(&dirs.managed_key_dir)
            })
            .await
            .map_err(|_| WireError::new("internal_error", "SSH keypair task failed"))?
            .map_err(map_ssh_error)?;
            // Return only public key metadata, never server filesystem paths or private key contents.
            Ok(json!({
                "public_key_openssh": keypair.public_key_openssh,
                "fingerprint_sha256": keypair.fingerprint_sha256,
            }))
        }
        #[cfg(not(feature = "ssh"))]
        {
            let _ = owner;
            Err(WireError::new(
                "host_transport_unavailable",
                "This server build does not include the SSH host carrier",
            ))
        }
    }

    pub(crate) async fn ssh_remove_known_host(
        &self,
        owner: &str,
        params: RemoveKnownHostParams,
    ) -> Result<Value, WireError> {
        #[cfg(feature = "ssh")]
        {
            let host = params.host.trim().to_owned();
            validate_token_chars("host", host.trim_matches(['[', ']']))?;
            if params.port == 0 {
                return Err(bad_ssh_target("SSH port must be nonzero"));
            }
            let dirs = runtime_dirs_for_owner(&self.config, owner);
            let removed = tokio::task::spawn_blocking(move || {
                microcrab_host_ssh::remove_known_host(
                    &dirs.known_hosts_paths.managed_known_hosts,
                    &host,
                    params.port,
                )
            })
            .await
            .map_err(|_| WireError::new("internal_error", "SSH known_hosts task failed"))?
            .map_err(map_ssh_error)?;
            Ok(json!({ "removed": removed }))
        }
        #[cfg(not(feature = "ssh"))]
        {
            let _ = (owner, params);
            Err(WireError::new(
                "host_transport_unavailable",
                "This server build does not include the SSH host carrier",
            ))
        }
    }

    pub(crate) async fn ssh_save_vault_profile(
        &self,
        owner: &str,
        params: SaveVaultProfileParams,
    ) -> Result<Value, WireError> {
        #[cfg(feature = "ssh")]
        {
            let data_dir = self.config.data_dir.clone();
            let owner = owner.to_owned();
            let (profile, uploaded_key) = tokio::task::spawn_blocking(move || {
                let mut vault_key_id = params
                    .vault_key_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let mut uploaded_key = None;
                if let Some(pem) = params
                    .private_key_pem
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let label = params
                        .key_label
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| params.label.as_deref().unwrap_or(&params.host));
                    let meta = microcrab_host_ssh::vault::save_key(&data_dir, &owner, label, pem)?;
                    vault_key_id = Some(meta.key_id.clone());
                    uploaded_key = Some(meta);
                }
                let saved = microcrab_host_ssh::vault::save_profile(
                    &data_dir,
                    &owner,
                    microcrab_host_ssh::OwnerSshProfile {
                        id: params.id.unwrap_or_default(),
                        label: params.label.unwrap_or_default(),
                        host: params.host,
                        port: params.port,
                        username: params.username,
                        vault_key_id,
                        proxy_jump: params
                            .proxy_jump
                            .into_iter()
                            .map(|hop| microcrab_host_ssh::OwnerSshHop {
                                host: hop.host,
                                port: hop.port,
                                username: hop.username,
                                vault_key_id: hop.vault_key_id,
                            })
                            .collect(),
                        workspace_root: params.workspace_root,
                        remote_state_dir: params.remote_state_dir,
                        updated_at_ms: 0,
                    },
                )?;
                Ok::<_, microcrab_host_ssh::SshError>((saved, uploaded_key))
            })
            .await
            .map_err(|_| WireError::new("internal_error", "SSH vault task failed"))?
            .map_err(map_ssh_error)?;
            Ok(json!({ "profile": profile, "key": uploaded_key }))
        }
        #[cfg(not(feature = "ssh"))]
        {
            let _ = (owner, params);
            Err(WireError::new(
                "host_transport_unavailable",
                "This server build does not include the SSH host carrier",
            ))
        }
    }

    pub(crate) async fn ssh_delete_vault_profile(
        &self,
        owner: &str,
        params: DeleteVaultIdParams,
    ) -> Result<Value, WireError> {
        #[cfg(feature = "ssh")]
        {
            let data_dir = self.config.data_dir.clone();
            let owner = owner.to_owned();
            let removed = tokio::task::spawn_blocking(move || {
                microcrab_host_ssh::vault::delete_profile(&data_dir, &owner, &params.id)
            })
            .await
            .map_err(|_| WireError::new("internal_error", "SSH vault task failed"))?
            .map_err(map_ssh_error)?;
            Ok(json!({ "removed": removed }))
        }
        #[cfg(not(feature = "ssh"))]
        {
            let _ = (owner, params);
            Err(WireError::new(
                "host_transport_unavailable",
                "This server build does not include the SSH host carrier",
            ))
        }
    }

    pub(crate) async fn ssh_delete_vault_key(
        &self,
        owner: &str,
        params: DeleteVaultIdParams,
    ) -> Result<Value, WireError> {
        #[cfg(feature = "ssh")]
        {
            let data_dir = self.config.data_dir.clone();
            let owner = owner.to_owned();
            let removed = tokio::task::spawn_blocking(move || {
                microcrab_host_ssh::vault::delete_key(&data_dir, &owner, &params.id)
            })
            .await
            .map_err(|_| WireError::new("internal_error", "SSH vault task failed"))?
            .map_err(map_ssh_error)?;
            Ok(json!({ "removed": removed }))
        }
        #[cfg(not(feature = "ssh"))]
        {
            let _ = (owner, params);
            Err(WireError::new(
                "host_transport_unavailable",
                "This server build does not include the SSH host carrier",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_saved_profile_strictly_omits_passphrases() {
        let connect = SshConnectParams {
            host: "prod.example".into(),
            preset_alias: None,
            port: Some(2222),
            username: Some("deploy".into()),
            identity_file: Some("~/.ssh/id_prod".into()),
            vault_key_id: Some("k_vault1".into()),
            inline_private_key: Some("-----BEGIN OPENSSH PRIVATE KEY-----\nsecret".into()),
            passphrase: Some("top-secret-passphrase".into()),
            proxy_jump: vec![SshHopParams {
                host: "bastion.example".into(),
                port: Some(22),
                username: Some("jump".into()),
                identity_file: None,
                vault_key_id: Some("k_jump".into()),
                inline_private_key: Some("-----BEGIN OPENSSH PRIVATE KEY-----\nhopsecret".into()),
                passphrase: Some("jump-secret-passphrase".into()),
            }],
            approved_host_keys: vec![SshApprovedHostKey {
                host: "prod.example".into(),
                port: 2222,
                fingerprint_sha256: "SHA256:abc".into(),
            }],
            workspace_root: Some("/srv/app".into()),
            remote_state_dir: Some("~/.microcrab/host-daemon".into()),
        };
        let encoded = serde_json::to_string(&connect.to_saved_profile()).unwrap();
        assert!(!encoded.contains("top-secret-passphrase"));
        assert!(!encoded.contains("jump-secret-passphrase"));
        assert!(!encoded.contains("BEGIN OPENSSH PRIVATE KEY"));
        assert!(!encoded.contains("id_prod"));
        assert!(!encoded.contains("SHA256:abc"));
        assert!(encoded.contains("prod.example"));
        assert!(encoded.contains("k_vault1"));
    }

    #[cfg(feature = "ssh")]
    #[test]
    fn to_target_config_rejects_raw_host_identity_file_and_enforces_preset_or_vault() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join(".microcrab");
        std::fs::create_dir_all(&data_dir).unwrap();
        let ssh_cfg = tmp.path().join("server_ssh_config");
        std::fs::write(
            &ssh_cfg,
            "Host kynas\n  HostName 10.20.30.40\n  User kyle\n  IdentityFile ~/.ssh/id_kynas\n",
        )
        .unwrap();
        let mut dirs = microcrab_host_ssh::SshRuntimeDirs::for_owner(
            &data_dir,
            "owner-1",
            data_dir.join("host-bins"),
        );
        dirs.ssh_config_path = Some(ssh_cfg);

        // 1. Raw server filesystem identity_file must fail closed.
        let mut raw_id = SshConnectParams {
            host: "10.0.0.2".into(),
            preset_alias: None,
            port: None,
            username: Some("alice".into()),
            identity_file: Some("/etc/passwd".into()),
            vault_key_id: None,
            inline_private_key: None,
            passphrase: None,
            proxy_jump: vec![],
            approved_host_keys: vec![],
            workspace_root: None,
            remote_state_dir: None,
        };
        let err = to_target_config(&data_dir, "owner-1", &dirs, &raw_id, None).unwrap_err();
        assert_eq!(err.code, "invalid_request");

        // 2. Server built-in preset sets allow_server_ambient_auth = true and clears overrides.
        raw_id.identity_file = None;
        raw_id.preset_alias = Some("kynas".into());
        let preset_target = to_target_config(&data_dir, "owner-1", &dirs, &raw_id, None).unwrap();
        assert!(preset_target.allow_server_ambient_auth);
        assert_eq!(preset_target.host, "kynas");
        assert!(preset_target.identity_file.is_none());

        // 3. Unknown preset fails closed.
        raw_id.preset_alias = Some("missing-preset".into());
        let err = to_target_config(&data_dir, "owner-1", &dirs, &raw_id, None).unwrap_err();
        assert_eq!(err.code, "invalid_request");
    }

    #[test]
    fn parse_ssh_url_rejects_embedded_passwords_and_normalizes_valid_urls() {
        let err = parse_ssh_url_into_params("ssh://alice:secret@prod.example:2222", None)
            .err()
            .unwrap();
        assert_eq!(err.code, "invalid_request");

        let (canonical, params) =
            parse_ssh_url_into_params("ssh://deploy@prod.example:2222/", None).unwrap();
        assert_eq!(canonical, "ssh://deploy@prod.example:2222");
        assert_eq!(params.host, "prod.example");
        assert_eq!(params.port, Some(2222));
        assert_eq!(params.username.as_deref(), Some("deploy"));

        let mut mixed_case = params.clone();
        mixed_case.host = "Prod.Example".into();
        let (mixed_url, _) =
            parse_ssh_url_into_params("ssh://deploy@prod.example:2222", Some(mixed_case)).unwrap();
        assert_eq!(mixed_url, "ssh://deploy@Prod.Example:2222");

        let mut injected = params;
        injected.workspace_root = Some("C:\\ws\" & calc.exe".into());
        let inj_err = canonical_ssh_url(&injected).err().unwrap();
        assert_eq!(inj_err.code, "invalid_request");
    }

    #[cfg(feature = "ssh")]
    #[test]
    fn map_ssh_error_preserves_codes_and_structured_details() {
        use microcrab_host_ssh::{AuthFailureDetails, HostKeyChallenge, HostKeyMismatch, SshError};

        let ch = map_ssh_error(SshError::HostKeyConfirmationRequired(HostKeyChallenge {
            host: "10.0.0.5".into(),
            port: 22,
            hop_index: 0,
            hop_role: "jump".into(),
            key_type: "ssh-ed25519".into(),
            fingerprint_sha256: "SHA256:xyz".into(),
        }));
        assert_eq!(ch.code, "ssh_host_key_confirmation_required");
        assert_eq!(ch.details.unwrap()["hop_role"], "jump");

        let mm = map_ssh_error(SshError::HostKeyMismatch(Box::new(HostKeyMismatch {
            host: "10.0.0.5".into(),
            port: 22,
            hop_index: 1,
            hop_role: "target".into(),
            key_type: "ssh-ed25519".into(),
            fingerprint_sha256: "SHA256:new".into(),
            known_hosts_path: "/tmp/known_hosts".into(),
        })));
        assert_eq!(mm.code, "ssh_host_key_mismatch");
        let mm_details = mm.details.unwrap();
        assert_eq!(mm_details["fingerprint_sha256"], "SHA256:new");
        assert!(mm_details.get("known_hosts_path").is_none());

        let af = map_ssh_error(SshError::AuthFailed(Box::new(AuthFailureDetails {
            host: "10.0.0.5".into(),
            port: 22,
            username: "deploy".into(),
            password_auth_unsupported: true,
            tried_sources: vec!["agent".into()],
            suggested_public_key_openssh: Some("ssh-ed25519 AAA...".into()),
            install_guidance: "copy to authorized_keys".into(),
        })));
        assert_eq!(af.code, "ssh_auth_failed");
        assert_eq!(af.details.unwrap()["password_auth_unsupported"], true);

        let hb = map_ssh_error(SshError::HostBinaryMissing {
            target_triple: "aarch64-unknown-linux-musl".into(),
            expected_path: "/data/host-bins/aarch64-unknown-linux-musl/microcrab-host".into(),
        });
        assert_eq!(hb.code, "ssh_host_binary_missing");
        assert_eq!(
            hb.details.unwrap()["target_triple"],
            "aarch64-unknown-linux-musl"
        );

        let masked = map_ssh_error(SshError::HostKeyConfirmationRequired(HostKeyChallenge {
            host: "prod-bastion".into(),
            port: 0,
            hop_index: 0,
            hop_role: "target".into(),
            key_type: "ssh-ed25519".into(),
            fingerprint_sha256: "SHA256:abc".into(),
        }));
        assert!(masked.message.contains("for prod-bastion (ssh-ed25519)"));
        assert!(!masked.message.contains("prod-bastion:0"));
    }

    #[test]
    fn merge_saved_ssh_params_preserves_server_vault_and_preset_fields() {
        let saved = SshSavedProfile {
            host: "10.0.0.9".into(),
            preset_alias: None,
            port: Some(2222),
            username: Some("ops".into()),
            vault_key_id: Some("vk_123".into()),
            proxy_jump: vec![SshSavedHop {
                host: "jump.internal".into(),
                port: Some(2200),
                username: Some("bastion".into()),
                vault_key_id: Some("vk_jump".into()),
            }],
            workspace_root: Some("~/app".into()),
            remote_state_dir: Some("~/.microcrab/state".into()),
        };
        let mut incoming = SshConnectParams {
            host: "10.0.0.9".into(),
            preset_alias: None,
            port: Some(2222),
            username: Some("ops".into()),
            identity_file: None,
            vault_key_id: None,
            inline_private_key: None,
            passphrase: None,
            proxy_jump: vec![SshHopParams {
                host: "jump.internal".into(),
                port: Some(2200),
                username: Some("bastion".into()),
                identity_file: None,
                vault_key_id: None,
                inline_private_key: None,
                passphrase: None,
            }],
            approved_host_keys: vec![],
            workspace_root: Some("~/app".into()),
            remote_state_dir: None,
        };
        merge_saved_ssh_params(&mut incoming, &saved);
        assert_eq!(incoming.vault_key_id.as_deref(), Some("vk_123"));
        assert_eq!(
            incoming.proxy_jump[0].vault_key_id.as_deref(),
            Some("vk_jump")
        );
        assert_eq!(
            incoming.remote_state_dir.as_deref(),
            Some("~/.microcrab/state")
        );

        // Different host must NOT inherit previous vault_key_id or preset_alias
        let mut mismatched = SshConnectParams {
            host: "other.example".into(),
            preset_alias: None,
            port: None,
            username: None,
            identity_file: None,
            vault_key_id: None,
            inline_private_key: None,
            passphrase: None,
            proxy_jump: vec![],
            approved_host_keys: vec![],
            workspace_root: None,
            remote_state_dir: None,
        };
        merge_saved_ssh_params(&mut mismatched, &saved);
        assert!(mismatched.vault_key_id.is_none());
    }
}
