//! Multi-hop `ProxyJump` SSH session establishment and exec output capture.
use crate::{
    ApprovedHostKey, SshError, SshRuntimeDirs, SshTargetConfig, auth::authenticate_session,
    config::{ResolvedHop, resolve_target},
    trust::SshClientHandler,
};
use russh::ChannelMsg;
use russh::client::{self, Config, Handle};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::net::TcpStream;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutput {
    pub exit_code: Option<u32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Active multi-hop SSH session keeping every jump-host handle alive until closed.
pub struct SshSession {
    handles: Vec<Arc<Handle<SshClientHandler>>>,
    target_hop: ResolvedHop,
    config: SshTargetConfig,
}

impl SshSession {
    pub fn target_handle(&self) -> &Arc<Handle<SshClientHandler>> {
        self.handles
            .last()
            .expect("SshSession always retains the target hop handle")
    }

    pub fn target_hop(&self) -> &ResolvedHop {
        &self.target_hop
    }

    pub fn config(&self) -> &SshTargetConfig {
        &self.config
    }

    pub fn hop_count(&self) -> usize {
        self.handles.len()
    }

    pub async fn close(self) {
        for handle in self.handles.into_iter().rev() {
            let _ = handle
                .disconnect(russh::Disconnect::ByApplication, "closed", "en")
                .await;
        }
    }
}

async fn close_handles(handles: Vec<Arc<Handle<SshClientHandler>>>) {
    for handle in handles.into_iter().rev() {
        let _ = handle
            .disconnect(russh::Disconnect::ByApplication, "closed", "en")
            .await;
    }
}

fn client_config() -> Arc<Config> {
    Arc::new(Config {
        keepalive_interval: Some(Duration::from_secs(15)),
        keepalive_max: 3,
        ..Default::default()
    })
}

fn reported_hop_endpoint(hop: &ResolvedHop, hop_index: usize) -> (String, u16) {
    if hop.allow_server_ambient_auth {
        let label = if hop.is_target && !hop.alias.is_empty() {
            hop.alias.clone()
        } else {
            format!("<server-preset-hop-{hop_index}>")
        };
        (label, 0)
    } else {
        (hop.host_name.clone(), hop.port)
    }
}

fn reported_hop_display(hop: &ResolvedHop, hop_index: usize) -> String {
    let (host, port) = reported_hop_endpoint(hop, hop_index);
    if port == 0 {
        host
    } else {
        format!("{host}:{port}")
    }
}

fn build_handler(
    hop: &ResolvedHop,
    hop_index: usize,
    dirs: &SshRuntimeDirs,
    approved: &[ApprovedHostKey],
) -> (SshClientHandler, Arc<Mutex<Option<SshError>>>) {
    let trust_error = Arc::new(Mutex::new(None));
    let hop_role = if hop.is_target { "target" } else { "jump" };
    let (reported_host, reported_port) = reported_hop_endpoint(hop, hop_index);
    let handler = SshClientHandler {
        host: hop.host_name.clone(),
        port: hop.port,
        reported_host,
        reported_port,
        hop_index,
        hop_role: hop_role.to_owned(),
        known_hosts: dirs.known_hosts_paths.clone(),
        approved: approved.to_vec(),
        trust_error: Arc::clone(&trust_error),
    };
    (handler, trust_error)
}

fn map_connect_error(
    hop: &ResolvedHop,
    hop_index: usize,
    trust_error: &Arc<Mutex<Option<SshError>>>,
    err: russh::Error,
) -> SshError {
    if let Some(trust_err) = trust_error
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        return trust_err;
    }
    let endpoint = reported_hop_display(hop, hop_index);
    SshError::Transport(format!("SSH handshake failed for {endpoint}: {err}"))
}

/// Scrub sensitive secret fields from an in-memory `String` before dropping it.
fn scrub_secret(slot: &mut Option<String>) {
    if let Some(mut raw) = slot.take() {
        // Safe in-place zeroization compatible with `#![forbid(unsafe_code)]`.
        let bytes = unsafe_free_zero_string(&mut raw);
        let _ = std::hint::black_box(bytes);
    }
}

fn unsafe_free_zero_string(raw: &mut String) -> usize {
    let len = raw.len();
    raw.clear();
    if len > 0 {
        raw.push_str(&"\0".repeat(len));
        raw.clear();
    }
    len
}

fn scrub_config(cfg: &mut SshTargetConfig) {
    scrub_secret(&mut cfg.inline_private_key);
    scrub_secret(&mut cfg.passphrase);
    for hop in &mut cfg.proxy_jump {
        scrub_secret(&mut hop.inline_private_key);
        scrub_secret(&mut hop.passphrase);
    }
}

fn scrub_hop(hop: &mut ResolvedHop) {
    scrub_secret(&mut hop.inline_private_key);
    scrub_secret(&mut hop.passphrase);
}

/// Establish a direct or multi-hop `ProxyJump` SSH session using key-only authentication.
pub async fn connect_session(
    config: &SshTargetConfig,
    dirs: &SshRuntimeDirs,
) -> Result<SshSession, SshError> {
    let mut hops = resolve_target(config, dirs.ssh_config_path.as_deref())?;
    let mut target_hop = hops
        .last()
        .cloned()
        .ok_or_else(|| SshError::InvalidConfig("no SSH hops resolved".into()))?;

    let mut handles: Vec<Arc<Handle<SshClientHandler>>> = Vec::with_capacity(hops.len());
    let ssh_cfg = client_config();
    let mut connect_err: Option<SshError> = None;

    for (hop_index, hop) in hops.iter().enumerate() {
        let (handler, trust_error) =
            build_handler(hop, hop_index, dirs, &config.approved_host_keys);
        let reported_endpoint = reported_hop_display(hop, hop_index);

        let channel_res = if let Some(prev) = handles.last() {
            match prev
                .channel_open_direct_tcpip(
                    hop.host_name.clone(),
                    hop.port as u32,
                    "127.0.0.1",
                    0,
                )
                .await
            {
                Ok(channel) => {
                    client::connect_stream(Arc::clone(&ssh_cfg), channel.into_stream(), handler)
                        .await
                        .map_err(|err| map_connect_error(hop, hop_index, &trust_error, err))
                }
                Err(err) => Err(SshError::Transport(format!(
                    "ProxyJump direct-tcpip to {reported_endpoint} failed: {err}"
                ))),
            }
        } else {
            match TcpStream::connect((hop.host_name.as_str(), hop.port)).await {
                Ok(stream) => client::connect_stream(Arc::clone(&ssh_cfg), stream, handler)
                    .await
                    .map_err(|err| map_connect_error(hop, hop_index, &trust_error, err)),
                Err(err) => Err(SshError::Transport(format!(
                    "TCP connection to {reported_endpoint} failed: {err}"
                ))),
            }
        };

        let mut handle = match channel_res {
            Ok(handle) => handle,
            Err(err) => {
                connect_err = Some(err);
                break;
            }
        };

        if let Err(err) = authenticate_session(&mut handle, hop, &dirs.managed_key_dir).await {
            let _ = handle
                .disconnect(russh::Disconnect::ByApplication, "auth_failed", "en")
                .await;
            connect_err = Some(err);
            break;
        }
        handles.push(Arc::new(handle));
    }

    for hop in &mut hops {
        scrub_hop(hop);
    }
    scrub_hop(&mut target_hop);
    if let Some(err) = connect_err {
        close_handles(handles).await;
        return Err(err);
    }
    let mut sanitized_config = config.clone();
    scrub_config(&mut sanitized_config);

    Ok(SshSession {
        handles,
        target_hop,
        config: sanitized_config,
    })
}

/// Execute a command on an authenticated SSH handle and capture stdout, stderr, and exit code.
pub async fn exec_capture(
    handle: &Handle<SshClientHandler>,
    command: &str,
) -> Result<ExecOutput, SshError> {
    let mut channel = handle
        .channel_open_session()
        .await
        .map_err(|err| SshError::Transport(format!("failed to open SSH session channel: {err}")))?;
    channel
        .exec(true, command)
        .await
        .map_err(|err| SshError::Transport(format!("failed to execute '{command}': {err}")))?;

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut exit_code = None;

    while let Some(msg) = channel.wait().await {
        match msg {
            ChannelMsg::Data { data } => stdout.extend_from_slice(&data),
            ChannelMsg::ExtendedData { data, ext: 1 } => stderr.extend_from_slice(&data),
            ChannelMsg::ExitStatus { exit_status } => exit_code = Some(exit_status),
            ChannelMsg::Eof | ChannelMsg::Close => {}
            _ => {}
        }
    }

    Ok(ExecOutput {
        exit_code,
        stdout,
        stderr,
    })
}
