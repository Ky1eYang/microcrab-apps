//! Remote OS/arch detection, SFTP binary staging, and detached `microcrab-host daemon` bootstrap.
use crate::{
    SshError, SshRuntimeDirs, SshTargetConfig,
    connector::{SshExecConnector, try_quote_remote_arg, validate_remote_arg},
    session::{SshSession, connect_session, exec_capture},
};
use russh_sftp::{
    client::{SftpSession, error::Error as SftpStatusError},
    protocol::{FileAttributes, StatusCode},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fmt::Write as _,
    fs,
    path::PathBuf,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteOs {
    Linux,
    MacOs,
    Windows,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteArch {
    X86_64,
    Aarch64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemotePlatform {
    pub os: RemoteOs,
    pub arch: RemoteArch,
    pub home_dir: String,
}

impl RemotePlatform {
    pub fn is_windows(&self) -> bool {
        matches!(self.os, RemoteOs::Windows)
    }

    pub fn target_triple(&self) -> &'static str {
        match (self.os, self.arch) {
            (RemoteOs::Linux, RemoteArch::X86_64) => "x86_64-unknown-linux-musl",
            (RemoteOs::Linux, RemoteArch::Aarch64) => "aarch64-unknown-linux-musl",
            (RemoteOs::MacOs, RemoteArch::X86_64) => "x86_64-apple-darwin",
            (RemoteOs::MacOs, RemoteArch::Aarch64) => "aarch64-apple-darwin",
            (RemoteOs::Windows, RemoteArch::X86_64) => "x86_64-pc-windows-msvc",
            (RemoteOs::Windows, RemoteArch::Aarch64) => "aarch64-pc-windows-msvc",
        }
    }

    pub fn fallback_target_triple(&self) -> Option<&'static str> {
        match (self.os, self.arch) {
            (RemoteOs::Linux, RemoteArch::X86_64) => Some("x86_64-unknown-linux-gnu"),
            (RemoteOs::Linux, RemoteArch::Aarch64) => Some("aarch64-unknown-linux-gnu"),
            _ => None,
        }
    }

    pub fn binary_filename(&self) -> &'static str {
        if self.is_windows() {
            "microcrab-host.exe"
        } else {
            "microcrab-host"
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostBinaryArtifact {
    pub target_triple: String,
    pub path: PathBuf,
    pub sha256_hex: String,
}

/// Resolves pre-staged target `microcrab-host` binaries from `<root_dir>/<target_triple>/`.
#[derive(Debug, Clone)]
pub struct HostBinaryCatalog {
    root_dir: PathBuf,
}

impl HostBinaryCatalog {
    pub fn new(root_dir: PathBuf) -> Self {
        Self { root_dir }
    }

    pub fn resolve(&self, platform: &RemotePlatform) -> Result<HostBinaryArtifact, SshError> {
        let filename = platform.binary_filename();
        let primary_triple = platform.target_triple();
        let primary_path = self.root_dir.join(primary_triple).join(filename);
        if primary_path.is_file() {
            return load_artifact(primary_triple, primary_path);
        }
        if let Some(fallback_triple) = platform.fallback_target_triple() {
            let fallback_path = self.root_dir.join(fallback_triple).join(filename);
            if fallback_path.is_file() {
                return load_artifact(fallback_triple, fallback_path);
            }
        }
        Err(SshError::HostBinaryMissing {
            target_triple: primary_triple.to_owned(),
            expected_path: primary_path.display().to_string(),
        })
    }
}

fn load_artifact(target_triple: &str, path: PathBuf) -> Result<HostBinaryArtifact, SshError> {
    let bytes = fs::read(&path).map_err(|err| {
        SshError::Bootstrap(format!(
            "failed to read host binary {}: {err}",
            path.display()
        ))
    })?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let digest = hasher.finalize();
    let mut sha256_hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut sha256_hex, "{byte:02x}");
    }
    Ok(HostBinaryArtifact {
        target_triple: target_triple.to_owned(),
        path,
        sha256_hex,
    })
}

/// Wire parity with `microcrab_host::daemon::DaemonTransport`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DaemonTransport {
    Uds { path: String },
    Tcp { addr: String },
}

/// Wire parity with `microcrab_host::daemon::DaemonRecord`.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonRecord {
    pub pid: u32,
    pub transport: DaemonTransport,
    pub bridge_instance_id: String,
    pub pairing_token: String,
    pub origin: String,
    pub workspace_root: String,
}

impl std::fmt::Debug for DaemonRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonRecord")
            .field("pid", &self.pid)
            .field("transport", &self.transport)
            .field("bridge_instance_id", &self.bridge_instance_id)
            .field("pairing_token", &"<redacted>")
            .field("origin", &self.origin)
            .field("workspace_root", &self.workspace_root)
            .finish()
    }
}

pub struct RemoteBootstrapResult {
    pub session: SshSession,
    pub platform: RemotePlatform,
    pub remote_binary: String,
    pub state_dir: String,
    pub workspace_root: String,
    pub daemon: DaemonRecord,
    pub connector: SshExecConnector,
}

pub async fn open_sftp(session: &SshSession) -> Result<SftpSession, SshError> {
    let channel = session
        .target_handle()
        .channel_open_session()
        .await
        .map_err(|err| SshError::Transport(format!("failed to open SFTP session channel: {err}")))?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|err| SshError::Transport(format!("failed to start SFTP subsystem: {err}")))?;
    SftpSession::new(channel.into_stream())
        .await
        .map_err(|err| SshError::Transport(format!("SFTP handshake failed: {err}")))
}

fn normalize_sftp_home(raw: &str) -> String {
    let trimmed = raw.trim();
    // OpenSSH SFTP on Windows reports `/C:/Users/...`; normalize to `C:/Users/...`.
    if trimmed.starts_with('/')
        && trimmed.as_bytes().get(1).is_some_and(u8::is_ascii_alphabetic)
        && trimmed.as_bytes().get(2) == Some(&b':')
    {
        return trimmed[1..].to_owned();
    }
    trimmed.to_owned()
}

fn join_remote_path(base: &str, leaf: &str) -> String {
    let clean_base = base.trim_end_matches(['/', '\\']);
    let clean_leaf = leaf.trim_start_matches(['/', '\\']);
    if clean_base.is_empty() {
        format!("/{clean_leaf}")
    } else {
        format!("{clean_base}/{clean_leaf}")
    }
}

pub fn expand_remote_path(raw: &str, home_dir: &str) -> String {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return home_dir.to_owned();
    }
    if let Some(rest) = trimmed.strip_prefix("~/").or_else(|| trimmed.strip_prefix("~\\")) {
        return join_remote_path(home_dir, &rest.replace('\\', "/"));
    }
    trimmed.to_owned()
}

fn parse_uname_output(stdout: &str) -> Option<(RemoteOs, RemoteArch)> {
    let mut parts = stdout.split_whitespace();
    let sys = parts.next()?;
    let mach = parts.next()?;
    let os = if sys.eq_ignore_ascii_case("Linux") {
        RemoteOs::Linux
    } else if sys.eq_ignore_ascii_case("Darwin") {
        RemoteOs::MacOs
    } else if sys.to_ascii_uppercase().starts_with("MINGW")
        || sys.to_ascii_uppercase().starts_with("MSYS")
        || sys.to_ascii_uppercase().starts_with("CYGWIN")
    {
        RemoteOs::Windows
    } else {
        return None;
    };

    let arch = match mach.to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" => RemoteArch::X86_64,
        "aarch64" | "arm64" => RemoteArch::Aarch64,
        _ => return None,
    };
    Some((os, arch))
}

fn parse_windows_probe_output(stdout: &str) -> Option<(RemoteOs, RemoteArch)> {
    let upper = stdout.to_ascii_uppercase();
    if !upper.contains("WINDOWS") {
        return None;
    }
    if upper.contains("ARM64") || upper.contains("AARCH64") {
        Some((RemoteOs::Windows, RemoteArch::Aarch64))
    } else if upper.contains("AMD64") || upper.contains("X86_64") || upper.contains("X64") {
        Some((RemoteOs::Windows, RemoteArch::X86_64))
    } else {
        None
    }
}

/// Detect remote OS, CPU architecture, and SFTP canonical home directory without assuming POSIX `sh`.
pub async fn probe_remote_platform(session: &SshSession) -> Result<RemotePlatform, SshError> {
    let sftp = open_sftp(session).await?;
    let home_raw = sftp
        .canonicalize(".")
        .await
        .map_err(|err| SshError::Transport(format!("failed to resolve remote home via SFTP: {err}")))?;
    let home_dir = normalize_sftp_home(&home_raw);

    let uname = exec_capture(session.target_handle(), "uname -sm").await?;
    let uname_out = String::from_utf8_lossy(&uname.stdout).trim().to_owned();
    if uname.exit_code == Some(0)
        && let Some((os, arch)) = parse_uname_output(&uname_out)
    {
        return Ok(RemotePlatform { os, arch, home_dir });
    }

    let win = exec_capture(
        session.target_handle(),
        "cmd /c echo Windows %PROCESSOR_ARCHITECTURE%",
    )
    .await?;
    let win_out = String::from_utf8_lossy(&win.stdout).trim().to_owned();
    if let Some((os, arch)) = parse_windows_probe_output(&win_out) {
        return Ok(RemotePlatform { os, arch, home_dir });
    }

    let uname_err = String::from_utf8_lossy(&uname.stderr).trim().to_owned();
    let win_err = String::from_utf8_lossy(&win.stderr).trim().to_owned();
    Err(SshError::PlatformUnsupported(format!(
        "unsupported or unrecognizable remote platform (uname='{uname_out}' err='{uname_err}'; windows='{win_out}' err='{win_err}')"
    )))
}

async fn ensure_remote_dir_all(sftp: &SftpSession, dir: &str) -> Result<(), SshError> {
    let normalized = dir.replace('\\', "/");
    let mut current = String::new();
    let segments: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
    let starts_with_slash = normalized.starts_with('/');

    for (idx, seg) in segments.iter().enumerate() {
        if idx == 0 && !starts_with_slash && seg.ends_with(':') {
            current.push_str(seg);
            continue;
        }
        if idx == 0 && starts_with_slash {
            current.push('/');
            current.push_str(seg);
        } else if current.is_empty() {
            current.push_str(seg);
        } else {
            current.push('/');
            current.push_str(seg);
        }

        match sftp.try_exists(&current).await {
            Ok(true) => continue,
            Ok(false) => {
                if let Err(err) = sftp.create_dir(&current).await {
                    // Concurrent creation tolerance: ignore failure if path now exists.
                    if !matches!(sftp.try_exists(&current).await, Ok(true)) {
                        return Err(SshError::Bootstrap(format!(
                            "failed to create remote directory '{current}': {err}"
                        )));
                    }
                }
            }
            Err(err) => {
                return Err(SshError::Bootstrap(format!(
                    "failed to stat remote directory '{current}': {err}"
                )));
            }
        }
    }
    Ok(())
}

async fn sftp_read_to_string(sftp: &SftpSession, path: &str) -> Result<Option<String>, SshError> {
    match sftp.open(path).await {
        Ok(mut file) => {
            let mut buf = Vec::new();
            file.read_to_end(&mut buf).await.map_err(|err| {
                SshError::Bootstrap(format!("failed to read remote '{path}': {err}"))
            })?;
            Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
        }
        Err(SftpStatusError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
            Ok(None)
        }
        Err(err) => Err(SshError::Bootstrap(format!(
            "failed to open remote '{path}': {err}"
        ))),
    }
}

async fn sftp_write_atomic(
    sftp: &SftpSession,
    dest_path: &str,
    bytes: &[u8],
    unix_mode: Option<u32>,
    replace_existing: bool,
) -> Result<bool, SshError> {
    let tmp_path = format!("{dest_path}.tmp.{}", Uuid::new_v4().simple());
    let mut remote_file = sftp.create(&tmp_path).await.map_err(|err| {
        SshError::Bootstrap(format!("failed to create remote '{tmp_path}': {err}"))
    })?;
    if let Err(err) = remote_file.write_all(bytes).await {
        let _ = sftp.remove_file(&tmp_path).await;
        return Err(SshError::Bootstrap(format!(
            "failed to write remote '{tmp_path}': {err}"
        )));
    }
    if let Err(err) = remote_file.shutdown().await {
        let _ = sftp.remove_file(&tmp_path).await;
        return Err(SshError::Bootstrap(format!(
            "failed to flush remote '{tmp_path}': {err}"
        )));
    }

    if let Some(mode) = unix_mode
        && let Err(err) = sftp
            .set_metadata(
                &tmp_path,
                FileAttributes {
                    permissions: Some(mode),
                    ..FileAttributes::empty()
                },
            )
            .await
    {
        let _ = sftp.remove_file(&tmp_path).await;
        return Err(SshError::Bootstrap(format!(
            "failed to chmod remote '{tmp_path}': {err}"
        )));
    }

    match sftp.rename(&tmp_path, dest_path).await {
        Ok(()) => Ok(true),
        Err(err) => {
            if !replace_existing && sftp.try_exists(dest_path).await.unwrap_or(false) {
                let _ = sftp.remove_file(&tmp_path).await;
                return Ok(false);
            }
            let _ = sftp.remove_file(dest_path).await;
            if let Err(retry_err) = sftp.rename(&tmp_path, dest_path).await {
                let _ = sftp.remove_file(&tmp_path).await;
                let _ = &err;
                return Err(SshError::Bootstrap(format!(
                    "failed to replace remote '{dest_path}': {retry_err}"
                )));
            }
            Ok(true)
        }
    }
}

async fn wait_for_matching_marker(
    sftp: &SftpSession,
    remote_bin: &str,
    marker_path: &str,
    expected_sha256: &str,
) -> Result<bool, SshError> {
    for _ in 0..10 {
        if sftp.try_exists(remote_bin).await.unwrap_or(false)
            && let Some(marker) = sftp_read_to_string(sftp, marker_path).await?
            && marker.trim().eq_ignore_ascii_case(expected_sha256)
        {
            return Ok(true);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Ok(false)
}

/// Ensure the exact `microcrab-host` binary is staged on the target via SFTP SHA-256 verification.
pub async fn ensure_remote_binary(
    session: &SshSession,
    remote_bin_dir: &str,
    artifact: &HostBinaryArtifact,
    is_windows: bool,
) -> Result<String, SshError> {
    let sftp = open_sftp(session).await?;
    ensure_remote_dir_all(&sftp, remote_bin_dir).await?;

    let filename = if is_windows {
        "microcrab-host.exe"
    } else {
        "microcrab-host"
    };
    let remote_bin = join_remote_path(remote_bin_dir, filename);
    let marker_path = format!("{remote_bin}.sha256");

    let remote_exists = sftp.try_exists(&remote_bin).await.unwrap_or(false);
    if remote_exists
        && let Some(marker) = sftp_read_to_string(&sftp, &marker_path).await?
        && marker.trim().eq_ignore_ascii_case(&artifact.sha256_hex)
    {
        if !is_windows {
            let _ = sftp
                .set_metadata(
                    &remote_bin,
                    FileAttributes {
                        permissions: Some(0o100755),
                        ..FileAttributes::empty()
                    },
                )
                .await;
        }
        return Ok(remote_bin);
    }

    let bytes = tokio::fs::read(&artifact.path).await.map_err(|err| {
        SshError::Bootstrap(format!(
            "failed to read local binary {}: {err}",
            artifact.path.display()
        ))
    })?;
    let unix_mode = (!is_windows).then_some(0o100755);
    let placed = sftp_write_atomic(&sftp, &remote_bin, &bytes, unix_mode, false).await?;
    if !placed {
        if wait_for_matching_marker(&sftp, &remote_bin, &marker_path, &artifact.sha256_hex).await? {
            return Ok(remote_bin);
        }
        // Existing remote binary had no matching checksum marker (e.g. partial leftover); heal it.
        sftp_write_atomic(&sftp, &remote_bin, &bytes, unix_mode, true).await?;
    }
    sftp_write_atomic(
        &sftp,
        &marker_path,
        format!("{}\n", artifact.sha256_hex).as_bytes(),
        None,
        true,
    )
    .await?;

    Ok(remote_bin)
}

fn short_sha256_hex(input: &str, hex_chars: usize) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(hex_chars);
    for byte in digest {
        if out.len() >= hex_chars {
            break;
        }
        let _ = write!(&mut out, "{byte:02x}");
    }
    out.truncate(hex_chars);
    out
}

/// Start (or reuse) the detached `microcrab-host daemon` on the remote target and read its pairing record.
pub async fn ensure_remote_daemon(
    session: &SshSession,
    remote_binary: &str,
    state_dir: &str,
    workspace_root: &str,
    origin: &str,
    is_windows: bool,
) -> Result<DaemonRecord, SshError> {
    let command = format!(
        "{} daemon --detach --state-dir {} --root {} --origin {}",
        try_quote_remote_arg(remote_binary, is_windows)?,
        try_quote_remote_arg(state_dir, is_windows)?,
        try_quote_remote_arg(workspace_root, is_windows)?,
        try_quote_remote_arg(origin, is_windows)?,
    );
    let output = exec_capture(session.target_handle(), &command).await?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if output.exit_code != Some(0) {
        return Err(SshError::Bootstrap(format!(
            "remote `microcrab-host daemon --detach` failed (exit={:?}): {stderr} {stdout}",
            output.exit_code
        )));
    }
    let json_line = stdout
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .ok_or_else(|| {
            SshError::Bootstrap("remote `microcrab-host daemon --detach` produced empty stdout".into())
        })?;
    serde_json::from_str::<DaemonRecord>(json_line).map_err(|err| {
        SshError::Bootstrap(format!(
            "failed to parse remote DaemonRecord JSON '{json_line}': {err}"
        ))
    })
}

/// Request clean shutdown of a detached `microcrab-host daemon` for one workspace state directory.
pub async fn stop_remote_daemon(
    session: &SshSession,
    remote_binary: &str,
    state_dir: &str,
    is_windows: bool,
) -> Result<(), SshError> {
    let command = format!(
        "{} daemon stop --state-dir {}",
        try_quote_remote_arg(remote_binary, is_windows)?,
        try_quote_remote_arg(state_dir, is_windows)?,
    );
    let output = exec_capture(session.target_handle(), &command).await?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if output.exit_code != Some(0) {
        return Err(SshError::Bootstrap(format!(
            "remote `microcrab-host daemon stop` failed (exit={:?}): {stderr} {stdout}",
            output.exit_code
        )));
    }
    Ok(())
}

/// Full SSH remote host connection + binary deployment + detached daemon bootstrap pipeline.
pub async fn connect_and_bootstrap(
    config: &SshTargetConfig,
    dirs: &SshRuntimeDirs,
    origin: &str,
) -> Result<RemoteBootstrapResult, SshError> {
    let session = connect_session(config, dirs).await?;
    let platform = match probe_remote_platform(&session).await {
        Ok(platform) => platform,
        Err(err) => {
            session.close().await;
            return Err(err);
        }
    };

    let catalog = HostBinaryCatalog::new(dirs.host_bins_dir.clone());
    let artifact = match catalog.resolve(&platform) {
        Ok(artifact) => artifact,
        Err(err) => {
            session.close().await;
            return Err(err);
        }
    };

    let workspace_root = config
        .workspace_root
        .as_deref()
        .map(|raw| expand_remote_path(raw, &platform.home_dir))
        .unwrap_or_else(|| platform.home_dir.clone());
    let state_dir = config
        .remote_state_dir
        .as_deref()
        .map(|raw| expand_remote_path(raw, &platform.home_dir))
        .unwrap_or_else(|| {
            let ws_key = short_sha256_hex(&workspace_root, 12);
            join_remote_path(&platform.home_dir, &format!(".microcrab/host-daemons/{ws_key}"))
        });
    if let Err(err) = validate_remote_arg(&workspace_root, platform.is_windows())
        .and_then(|()| validate_remote_arg(&state_dir, platform.is_windows()))
        .and_then(|()| validate_remote_arg(origin, platform.is_windows()))
    {
        session.close().await;
        return Err(err);
    }
    let version_dir = &artifact.sha256_hex[..artifact.sha256_hex.len().min(16)];
    let bin_dir = join_remote_path(
        &platform.home_dir,
        &format!(".microcrab/host-bins/{}/{}", artifact.target_triple, version_dir),
    );

    let remote_binary =
        match ensure_remote_binary(&session, &bin_dir, &artifact, platform.is_windows()).await {
            Ok(path) => path,
            Err(err) => {
                session.close().await;
                return Err(err);
            }
        };

    let daemon = match ensure_remote_daemon(
        &session,
        &remote_binary,
        &state_dir,
        &workspace_root,
        origin,
        platform.is_windows(),
    )
    .await
    {
        Ok(record) => record,
        Err(err) => {
            session.close().await;
            return Err(err);
        }
    };

    let connector = SshExecConnector::new(
        std::sync::Arc::clone(session.target_handle()),
        remote_binary.clone(),
        state_dir.clone(),
        platform.is_windows(),
    );

    Ok(RemoteBootstrapResult {
        session,
        platform,
        remote_binary,
        state_dir,
        workspace_root,
        daemon,
        connector,
    })
}
