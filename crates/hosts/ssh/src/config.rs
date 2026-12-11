//! `~/.ssh/config` host listing and multi-hop `ProxyJump` resolution.
use crate::{SshError, SshTargetConfig};
use serde::{Deserialize, Serialize};
use ssh2_config::{ParseRule, SshConfig};
use std::{
    collections::HashSet,
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
};

const MAX_PROXY_JUMPS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaskedServerPreset {
    pub alias: String,
    pub has_identity_file: bool,
    pub has_proxy_jump: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedHop {
    pub alias: String,
    pub host_name: String,
    pub port: u16,
    pub username: String,
    pub identity_files: Vec<PathBuf>,
    pub inline_private_key: Option<String>,
    pub passphrase: Option<String>,
    pub allow_server_ambient_auth: bool,
    pub is_target: bool,
}

impl std::fmt::Debug for ResolvedHop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedHop")
            .field("alias", &self.alias)
            .field("host_name", &self.host_name)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("identity_files", &self.identity_files)
            .field(
                "inline_private_key",
                &self.inline_private_key.as_ref().map(|_| "<redacted>"),
            )
            .field("passphrase", &self.passphrase.as_ref().map(|_| "<redacted>"))
            .field("allow_server_ambient_auth", &self.allow_server_ambient_auth)
            .field("is_target", &self.is_target)
            .finish()
    }
}

fn load_ssh_config(path: Option<&Path>) -> Result<SshConfig, SshError> {
    let Some(path) = path else {
        return Ok(SshConfig::default());
    };
    if !path.is_file() {
        return Ok(SshConfig::default());
    }
    let file = File::open(path).map_err(|err| {
        SshError::InvalidConfig(format!("failed to open {}: {err}", path.display()))
    })?;
    let mut reader = BufReader::new(file);
    SshConfig::default()
        .parse(&mut reader, ParseRule::ALLOW_UNKNOWN_FIELDS)
        .map_err(|err| SshError::InvalidConfig(format!("failed to parse {}: {err}", path.display())))
}

pub fn expand_tilde(raw: &Path) -> PathBuf {
    let text = raw.to_string_lossy();
    if text == "~" {
        return dirs::home_dir().unwrap_or_else(|| raw.to_path_buf());
    }
    if let Some(rest) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\"))
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    raw.to_path_buf()
}

fn parse_spec_str(spec: &str) -> Result<(Option<String>, String, Option<u16>), SshError> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err(SshError::InvalidConfig("empty SSH host specification".into()));
    }
    let (user, host_port) = match spec.split_once('@') {
        Some((u, hp)) => {
            if u.trim().is_empty() {
                return Err(SshError::InvalidConfig(format!(
                    "empty SSH user in '{spec}'"
                )));
            }
            (Some(u.trim().to_owned()), hp.trim())
        }
        None => (None, spec),
    };
    if let Some(bracketed) = host_port.strip_prefix('[') {
        let (host, rest) = bracketed
            .split_once(']')
            .ok_or_else(|| SshError::InvalidConfig(format!("invalid IPv6 host '{spec}'")))?;
        let port = if rest.is_empty() {
            None
        } else if let Some(p) = rest.strip_prefix(':') {
            Some(
                p.parse::<u16>()
                    .map_err(|_| SshError::InvalidConfig(format!("invalid SSH port in '{spec}'")))?,
            )
        } else {
            return Err(SshError::InvalidConfig(format!(
                "invalid host/port syntax '{spec}'"
            )));
        };
        return Ok((user, host.to_owned(), port));
    }
    match host_port.rsplit_once(':') {
        Some((host, port_str)) if !host.contains(':') => {
            let port = port_str
                .parse::<u16>()
                .map_err(|_| SshError::InvalidConfig(format!("invalid SSH port in '{spec}'")))?;
            Ok((user, host.to_owned(), Some(port)))
        }
        _ => Ok((user, host_port.to_owned(), None)),
    }
}

fn default_username() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "root".to_owned())
}

pub fn list_masked_server_presets(path: Option<&Path>) -> Result<Vec<MaskedServerPreset>, SshError> {
    let cfg = load_ssh_config(path)?;
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    for host_block in cfg.get_hosts() {
        for clause in &host_block.pattern {
            if clause.negated || clause.pattern.contains(['*', '?']) {
                continue;
            }
            let alias = clause.pattern.trim();
            if alias.is_empty() || !seen.insert(alias.to_owned()) {
                continue;
            }
            let params = cfg.query(alias);
            let has_identity_file = params
                .identity_file
                .as_ref()
                .is_some_and(|files| !files.is_empty());
            let has_proxy_jump = params.proxy_jump.as_ref().is_some_and(|jumps| {
                jumps
                    .iter()
                    .any(|jump| !jump.trim().is_empty() && !jump.eq_ignore_ascii_case("none"))
            });
            entries.push(MaskedServerPreset {
                alias: alias.to_owned(),
                has_identity_file,
                has_proxy_jump,
            });
        }
    }
    Ok(entries)
}

pub fn is_server_preset(path: Option<&Path>, alias: &str) -> bool {
    let target = alias.trim();
    if target.is_empty() {
        return false;
    }
    list_masked_server_presets(path)
        .map(|presets| presets.iter().any(|entry| entry.alias == target))
        .unwrap_or(false)
}

#[allow(clippy::too_many_arguments)]
fn resolve_hop_recursive(
    cfg: &SshConfig,
    spec: &str,
    port_override: Option<u16>,
    user_override: Option<&str>,
    identity_override: Option<&str>,
    inline_key_override: Option<&str>,
    passphrase_override: Option<&str>,
    allow_server_ambient_auth: bool,
    explicit_proxy_jump: Option<&[crate::SshHopSpec]>,
    visiting: &mut HashSet<String>,
    out: &mut Vec<ResolvedHop>,
) -> Result<(), SshError> {
    let (spec_user, spec_host, spec_port) = parse_spec_str(spec)?;
    let params = cfg.query(&spec_host);
    let host_name = params
        .host_name
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| spec_host.clone());
    let port = port_override
        .or(spec_port)
        .or(params.port)
        .unwrap_or(22);
    let key = format!("{host_name}:{port}");
    if !visiting.insert(key.clone()) {
        return Err(SshError::InvalidConfig(format!(
            "cycle detected in SSH ProxyJump chain at {key}"
        )));
    }

    if let Some(hops) = explicit_proxy_jump {
        for hop in hops {
            resolve_hop_recursive(
                cfg,
                &hop.host,
                hop.port,
                hop.username.as_deref(),
                hop.identity_file.as_deref(),
                hop.inline_private_key.as_deref(),
                hop.passphrase.as_deref(),
                allow_server_ambient_auth,
                None,
                visiting,
                out,
            )?;
        }
    } else if allow_server_ambient_auth
        && let Some(config_jumps) = params.proxy_jump.as_ref()
    {
        for jump in config_jumps {
            if jump.eq_ignore_ascii_case("none") {
                continue;
            }
            resolve_hop_recursive(
                cfg,
                jump,
                None,
                None,
                None,
                None,
                None,
                allow_server_ambient_auth,
                None,
                visiting,
                out,
            )?;
        }
    }

    visiting.remove(&key);
    if out.len() > MAX_PROXY_JUMPS {
        return Err(SshError::InvalidConfig(format!(
            "SSH ProxyJump chain exceeds {MAX_PROXY_JUMPS} hops"
        )));
    }

    let username = user_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or(spec_user)
        .or(params.user.clone())
        .unwrap_or_else(default_username);

    let mut identity_files = Vec::new();
    if let Some(explicit_id) = identity_override.map(str::trim).filter(|s| !s.is_empty()) {
        identity_files.push(expand_tilde(Path::new(explicit_id)));
    }
    if let Some(cfg_ids) = params.identity_file.as_ref() {
        for path in cfg_ids {
            let expanded = expand_tilde(path);
            if !identity_files.contains(&expanded) {
                identity_files.push(expanded);
            }
        }
    }

    out.push(ResolvedHop {
        alias: spec_host,
        host_name,
        port,
        username,
        identity_files,
        inline_private_key: inline_key_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        passphrase: passphrase_override.map(str::to_owned),
        allow_server_ambient_auth,
        is_target: false,
    });
    Ok(())
}

pub fn resolve_target(
    config: &SshTargetConfig,
    ssh_config_path: Option<&Path>,
) -> Result<Vec<ResolvedHop>, SshError> {
    if config.host.trim().is_empty() {
        return Err(SshError::InvalidConfig("SSH host is required".into()));
    }
    // Custom targets must never inspect or pivot through server-host `~/.ssh/config`.
    let cfg = if config.allow_server_ambient_auth {
        load_ssh_config(ssh_config_path)?
    } else {
        SshConfig::default()
    };
    let mut visiting = HashSet::new();
    let mut chain = Vec::new();
    let explicit_jumps = if config.proxy_jump.is_empty() {
        None
    } else {
        Some(config.proxy_jump.as_slice())
    };
    resolve_hop_recursive(
        &cfg,
        &config.host,
        config.port,
        config.username.as_deref(),
        config.identity_file.as_deref(),
        config.inline_private_key.as_deref(),
        config.passphrase.as_deref(),
        config.allow_server_ambient_auth,
        explicit_jumps,
        &mut visiting,
        &mut chain,
    )?;
    if let Some(last) = chain.last_mut() {
        last.is_target = true;
    }
    Ok(chain)
}
