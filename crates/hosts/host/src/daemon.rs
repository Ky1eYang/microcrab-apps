//! Detached gRPC host daemon (UDS/loopback) and thin SSH stdio proxy forwarder.
use crate::{BridgePolicy, BridgeService};
use microcrab_app_bootstrap::logging::{ConsoleSink, FlushGuard, LogConfig, PersistentWriter};
#[cfg(windows)]
use microcrab_host_native::DetachedChild;
use microcrab_host_native::ResourceLimits;
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::process::Child as DetachedChild;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::io::{AsyncRead, AsyncWrite, copy_bidirectional};
use uuid::Uuid;

const DAEMON_LOG_CONFIG: LogConfig = LogConfig {
    file_stem: "host-daemon",
    thread_name: "host-daemon-logging",
    log_prefix: "host_daemon_log",
    create_state_dir: false,
    console: ConsoleSink::Stderr,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DaemonTransport {
    Uds { path: String },
    Tcp { addr: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonRecord {
    pub pid: u32,
    pub transport: DaemonTransport,
    pub bridge_instance_id: String,
    pub pairing_token: String,
    pub origin: String,
    pub workspace_root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
}

fn current_executable_id() -> Option<String> {
    std::env::current_exe().ok().map(|path| {
        fs::canonicalize(&path)
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned()
    })
}

async fn terminate_stale_daemon(pid: u32, transport: &DaemonTransport, wait_budget: Duration) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status();
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            // The caller consumes a single JSON record from daemon stop or detach.
            .stdout(Stdio::null())
            .status();
    }
    let deadline = Instant::now() + wait_budget;
    while Instant::now() < deadline {
        if connect_transport(transport).await.is_err() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn stop_detached_daemon(
    state_dir: &Path,
) -> Result<serde_json::Value, Box<dyn std::error::Error + Send + Sync>> {
    let record = read_daemon_record(state_dir)?;
    let stopped_pid = if let Some(ref rec) = record {
        if rec.pid != 0
            && rec.pid != std::process::id()
            && connect_transport(&rec.transport).await.is_ok()
        {
            terminate_stale_daemon(rec.pid, &rec.transport, Duration::from_secs(3)).await;
        }
        Some(rec.pid)
    } else {
        None
    };

    let _ = fs::remove_file(daemon_record_path(state_dir));
    #[cfg(unix)]
    let _ = fs::remove_file(state_dir.join("host.sock"));

    Ok(match stopped_pid {
        Some(pid) => serde_json::json!({ "stopped": true, "pid": pid }),
        None => serde_json::json!({ "stopped": false }),
    })
}

#[derive(Clone)]
struct CommonDaemonOpts {
    state_dir: PathBuf,
    root: Option<PathBuf>,
    allowed_roots: Vec<PathBuf>,
    origin: Option<String>,
    custom_token: Option<String>,
    policy: BridgePolicy,
    raw_allow_net: Vec<String>,
}

pub async fn run_cli(
    subcommand: &str,
    args: &[String],
    logging_guard: &mut Option<FlushGuard>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    match subcommand {
        "daemon" => run_daemon_cli(args, logging_guard).await,
        "proxy" => run_proxy_cli(args).await,
        other => Err(format!("unknown microcrab-host subcommand: {other}").into()),
    }
}

fn validate_origin(origin: &str) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let parsed: axum::http::Uri = origin.parse()?;
    if !matches!(parsed.scheme_str(), Some("http" | "https"))
        || parsed.authority().is_none()
        || parsed.path_and_query().is_some_and(|p| p.as_str() != "/")
    {
        return Err("allowed origin must be an exact HTTP(S) origin".into());
    }
    Ok(origin.trim_end_matches('/').to_owned())
}

fn generate_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn daemon_record_path(state_dir: &Path) -> PathBuf {
    state_dir.join("daemon.json")
}

fn read_daemon_record(state_dir: &Path) -> Result<Option<DaemonRecord>, std::io::Error> {
    let path = daemon_record_path(state_dir);
    match fs::read_to_string(&path) {
        Ok(raw) => serde_json::from_str::<DaemonRecord>(&raw)
            .map(Some)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn write_daemon_record_atomic(state_dir: &Path, record: &DaemonRecord) -> std::io::Result<()> {
    let dest = daemon_record_path(state_dir);
    let tmp = state_dir.join(format!("daemon.json.tmp.{}", Uuid::new_v4().simple()));
    let bytes = serde_json::to_vec_pretty(record)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    {
        use std::io::Write;
        let mut file = opts.open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, &dest)?;
    Ok(())
}

enum ConnectedTransport {
    #[cfg(unix)]
    Uds(tokio::net::UnixStream),
    Tcp(tokio::net::TcpStream),
}

impl AsyncRead for ConnectedTransport {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            #[cfg(unix)]
            Self::Uds(stream) => std::pin::Pin::new(stream).poll_read(cx, buf),
            Self::Tcp(stream) => std::pin::Pin::new(stream).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for ConnectedTransport {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        match self.get_mut() {
            #[cfg(unix)]
            Self::Uds(stream) => std::pin::Pin::new(stream).poll_write(cx, buf),
            Self::Tcp(stream) => std::pin::Pin::new(stream).poll_write(cx, buf),
        }
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            #[cfg(unix)]
            Self::Uds(stream) => std::pin::Pin::new(stream).poll_flush(cx),
            Self::Tcp(stream) => std::pin::Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            #[cfg(unix)]
            Self::Uds(stream) => std::pin::Pin::new(stream).poll_shutdown(cx),
            Self::Tcp(stream) => std::pin::Pin::new(stream).poll_shutdown(cx),
        }
    }
}

async fn connect_transport(transport: &DaemonTransport) -> std::io::Result<ConnectedTransport> {
    match transport {
        #[cfg(unix)]
        DaemonTransport::Uds { path } => Ok(ConnectedTransport::Uds(
            tokio::net::UnixStream::connect(path).await?,
        )),
        #[cfg(not(unix))]
        DaemonTransport::Uds { .. } => Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Unix domain socket transport is unsupported on this OS",
        )),
        DaemonTransport::Tcp { addr } => Ok(ConnectedTransport::Tcp(
            tokio::net::TcpStream::connect(addr).await?,
        )),
    }
}

pub async fn bridge_io<R, W, S>(stdin: R, stdout: W, mut stream: S) -> std::io::Result<(u64, u64)>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut stdio = tokio::io::join(stdin, stdout);
    copy_bidirectional(&mut stdio, &mut stream).await
}

fn parse_policy_flag(
    flag: &str,
    iter: &mut std::slice::Iter<'_, String>,
    policy: &mut BridgePolicy,
    raw_allow_net: &mut Vec<String>,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    match flag {
        "--unrestricted-fs" => policy.unrestricted_fs = true,
        "--max-cpu-percent" => {
            let raw = iter.next().ok_or("--max-cpu-percent needs a value")?;
            policy.resource_limits.max_cpu_percent = Some(
                raw.parse()
                    .map_err(|_| format!("invalid --max-cpu-percent value '{raw}'"))?,
            );
        }
        "--max-cores" => {
            let raw = iter.next().ok_or("--max-cores needs a value")?;
            policy.resource_limits.max_logical_cores = Some(
                raw.parse()
                    .map_err(|_| format!("invalid --max-cores value '{raw}'"))?,
            );
        }
        "--max-memory-mb" => {
            let raw = iter.next().ok_or("--max-memory-mb needs a value")?;
            let mb: u64 = raw
                .parse()
                .map_err(|_| format!("invalid --max-memory-mb value '{raw}'"))?;
            policy.resource_limits.max_memory_bytes = Some(mb.saturating_mul(1024 * 1024));
        }
        "--unlimited-resources" => policy.resource_limits = ResourceLimits::unlimited(),
        "--read-only" => policy.read_only = true,
        "--no-process" => policy.no_process = true,
        "--no-net" => policy.no_net = true,
        "--allow-net" => {
            let raw = iter.next().ok_or("--allow-net needs a value")?;
            let rule = microcrab_host_api::NetRule::parse(raw)
                .map_err(|err| format!("invalid --allow-net rule '{raw}': {err}"))?;
            policy.allowed_net.push(rule);
            raw_allow_net.push(raw.clone());
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn parse_daemon_args(
    args: &[String],
    require_root_and_origin: bool,
) -> Result<(CommonDaemonOpts, bool, bool), Box<dyn std::error::Error + Send + Sync>> {
    let mut state_dir = None;
    let mut root = None;
    let mut allowed_roots = Vec::new();
    let mut origin = None;
    let mut custom_token = None;
    let mut detach = false;
    let mut ensure_daemon = false;
    let mut policy = BridgePolicy::default();
    let mut raw_allow_net = Vec::new();

    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if parse_policy_flag(arg.as_str(), &mut iter, &mut policy, &mut raw_allow_net)? {
            continue;
        }
        match arg.as_str() {
            "--help" | "-h" => {
                eprintln!(
                    "usage: microcrab-host daemon --state-dir PATH --root PATH --origin ORIGIN [--detach] [--allow-root PATH]... [--token TOKEN] [policy flags]\n\
                     usage: microcrab-host proxy --state-dir PATH [--ensure-daemon --root PATH --origin ORIGIN]"
                );
                std::process::exit(0);
            }
            "--state-dir" => {
                state_dir = Some(PathBuf::from(
                    iter.next().ok_or("--state-dir needs a value")?,
                ));
            }
            "--root" => {
                root = Some(PathBuf::from(iter.next().ok_or("--root needs a value")?));
            }
            "--allow-root" => {
                allowed_roots.push(PathBuf::from(
                    iter.next().ok_or("--allow-root needs a value")?,
                ));
            }
            "--allowed-origin" | "--origin" => {
                origin = Some(iter.next().ok_or("--origin needs a value")?.clone());
            }
            "--token" => {
                custom_token = Some(iter.next().ok_or("--token needs a value")?.clone());
            }
            "--detach" => detach = true,
            "--ensure-daemon" => ensure_daemon = true,
            other => return Err(format!("unknown flag '{other}'").into()),
        }
    }

    let state_dir = state_dir.ok_or("explicit --state-dir is required")?;
    if require_root_and_origin {
        if root.is_none() {
            return Err("explicit --root is required".into());
        }
        if origin.is_none() {
            return Err("explicit --origin is required".into());
        }
    }
    if let Some(ref value) = origin {
        origin = Some(validate_origin(value)?);
    }

    Ok((
        CommonDaemonOpts {
            state_dir,
            root,
            allowed_roots,
            origin,
            custom_token,
            policy,
            raw_allow_net,
        },
        detach,
        ensure_daemon,
    ))
}

fn read_stderr_tail(path: &Path, offset: u64, max_bytes: usize) -> String {
    use std::io::{Read, Seek, SeekFrom};

    let Ok(mut file) = fs::File::open(path) else {
        return String::new();
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return String::new();
    };
    if len <= offset {
        return String::new();
    }
    let start = offset.max(len.saturating_sub(max_bytes as u64));
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&buf).trim().to_owned()
}

fn spawn_detached_child(
    opts: &CommonDaemonOpts,
) -> Result<(DetachedChild, PathBuf, u64), Box<dyn std::error::Error + Send + Sync>> {
    ensure_private_dir(&opts.state_dir)?;
    let root = opts.root.as_ref().ok_or("--root is required")?;
    let origin = opts.origin.as_ref().ok_or("--origin is required")?;
    let exe = std::env::current_exe()?;
    let stderr_path = opts.state_dir.join("daemon.stderr.log");
    let stderr_log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&stderr_path)?;
    let stderr_offset = stderr_log.metadata().map(|m| m.len()).unwrap_or(0);

    let mut cmd = Command::new(exe);
    cmd.arg("daemon")
        .arg("--state-dir")
        .arg(&opts.state_dir)
        .arg("--root")
        .arg(root)
        .arg("--origin")
        .arg(origin);
    for allowed in &opts.allowed_roots {
        cmd.arg("--allow-root").arg(allowed);
    }
    if let Some(ref token) = opts.custom_token {
        cmd.arg("--token").arg(token);
    }
    if opts.policy.unrestricted_fs {
        cmd.arg("--unrestricted-fs");
    }
    if opts.policy.read_only {
        cmd.arg("--read-only");
    }
    if opts.policy.no_process {
        cmd.arg("--no-process");
    }
    if opts.policy.no_net {
        cmd.arg("--no-net");
    }
    if let Some(cpu) = opts.policy.resource_limits.max_cpu_percent {
        cmd.arg("--max-cpu-percent").arg(cpu.to_string());
    }
    if let Some(cores) = opts.policy.resource_limits.max_logical_cores {
        cmd.arg("--max-cores").arg(cores.to_string());
    }
    if let Some(bytes) = opts.policy.resource_limits.max_memory_bytes {
        cmd.arg("--max-memory-mb")
            .arg((bytes / (1024 * 1024)).to_string());
    }
    if opts.policy.resource_limits.max_cpu_percent.is_none()
        && opts.policy.resource_limits.max_logical_cores.is_none()
        && opts.policy.resource_limits.max_memory_bytes.is_none()
    {
        cmd.arg("--unlimited-resources");
    }
    for rule in &opts.raw_allow_net {
        cmd.arg("--allow-net").arg(rule);
    }

    #[cfg(windows)]
    let child = DetachedChild::spawn(Path::new(cmd.get_program()), cmd.get_args(), &stderr_log)?;
    #[cfg(unix)]
    let child = {
        use std::os::unix::process::CommandExt;
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr_log))
            .process_group(0)
            .spawn()?
    };
    Ok((child, stderr_path, stderr_offset))
}

async fn ensure_detached_daemon(
    opts: &CommonDaemonOpts,
) -> Result<DaemonRecord, Box<dyn std::error::Error + Send + Sync>> {
    ensure_private_dir(&opts.state_dir)?;
    let requested_root = fs::canonicalize(opts.root.as_ref().ok_or("--root is required")?)?;
    let requested_origin = validate_origin(opts.origin.as_ref().ok_or("--origin is required")?)?;

    let current_exe = current_executable_id();
    if let Some(existing) = read_daemon_record(&opts.state_dir)? {
        let same_binary = existing.executable.is_some() && existing.executable == current_exe;
        let same_scope = existing.origin == requested_origin
            && fs::canonicalize(&existing.workspace_root).ok().as_ref() == Some(&requested_root);
        let reachable = connect_transport(&existing.transport).await.is_ok();
        if same_binary && same_scope && reachable {
            return Ok(existing);
        }
        if reachable && existing.pid != 0 && existing.pid != std::process::id() {
            terminate_stale_daemon(existing.pid, &existing.transport, Duration::from_secs(2)).await;
        }
    }

    let _ = fs::remove_file(daemon_record_path(&opts.state_dir));
    #[cfg(unix)]
    let _ = fs::remove_file(opts.state_dir.join("host.sock"));

    let (mut child, stderr_path, stderr_offset) = spawn_detached_child(opts)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(record) = read_daemon_record(&opts.state_dir)?
            && connect_transport(&record.transport).await.is_ok()
        {
            return Ok(record);
        }
        if let Some(status) = child.try_wait()? {
            let tail = read_stderr_tail(&stderr_path, stderr_offset, 2048);
            if tail.is_empty() {
                return Err(format!(
                    "detached microcrab-host daemon exited prematurely ({status})"
                )
                .into());
            }
            return Err(format!(
                "detached microcrab-host daemon exited prematurely ({status}): {tail}"
            )
            .into());
        }
        if Instant::now() >= deadline {
            let tail = read_stderr_tail(&stderr_path, stderr_offset, 2048);
            if tail.is_empty() {
                return Err(
                    "timed out waiting for detached microcrab-host daemon readiness".into(),
                );
            }
            return Err(format!(
                "timed out waiting for detached microcrab-host daemon readiness: {tail}"
            )
            .into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn run_daemon_cli(
    args: &[String],
    logging_guard: &mut Option<FlushGuard>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if args.first().map(String::as_str) == Some("stop") {
        let (opts, _, _) = parse_daemon_args(&args[1..], false)?;
        let status = stop_detached_daemon(&opts.state_dir).await?;
        println!("{}", serde_json::to_string(&status)?);
        return Ok(());
    }
    let (opts, detach, _) = parse_daemon_args(args, true)?;
    if detach {
        let record = ensure_detached_daemon(&opts).await?;
        println!("{}", serde_json::to_string(&record)?);
        return Ok(());
    }

    ensure_private_dir(&opts.state_dir)?;
    let root = fs::canonicalize(opts.root.as_ref().ok_or("--root is required")?)?;
    let origin = opts.origin.ok_or("--origin is required")?;
    let token = opts.custom_token.unwrap_or_else(generate_token);
    let (bridge, _returned_token) = BridgeService::open_with_policy(
        &root,
        &opts.allowed_roots,
        true,
        Some(token.clone()),
        opts.policy.clone(),
    )?;

    let writer = PersistentWriter::open(&opts.state_dir, DAEMON_LOG_CONFIG)?;
    *logging_guard = Some(writer.guard());
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "microcrab_host=info,microcrab_host_native=debug".into()),
        )
        .with_ansi(false)
        .with_target(true)
        .with_writer(writer)
        .try_init()?;

    #[cfg(unix)]
    let (incoming, transport) = {
        use std::os::unix::fs::PermissionsExt;
        let sock_path = opts.state_dir.join("host.sock");
        if sock_path.exists() {
            if tokio::net::UnixStream::connect(&sock_path).await.is_ok() {
                return Err(format!("daemon already listening at {}", sock_path.display()).into());
            }
            fs::remove_file(&sock_path)?;
        }
        let listener = tokio::net::UnixListener::bind(&sock_path)?;
        fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600))?;
        let transport = DaemonTransport::Uds {
            path: sock_path.to_string_lossy().into_owned(),
        };
        (
            tokio_stream::wrappers::UnixListenerStream::new(listener),
            transport,
        )
    };

    #[cfg(windows)]
    let (incoming, transport) = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?.to_string();
        let transport = DaemonTransport::Tcp { addr };
        (
            tokio_stream::wrappers::TcpListenerStream::new(listener),
            transport,
        )
    };

    let record = DaemonRecord {
        pid: std::process::id(),
        transport,
        bridge_instance_id: bridge.default.descriptor.bridge_instance_id.clone(),
        pairing_token: token,
        origin: origin.clone(),
        workspace_root: bridge.default.descriptor.workspace_root.clone(),
        executable: current_executable_id(),
    };
    write_daemon_record_atomic(&opts.state_dir, &record)?;
    tracing::info!(
        pid = record.pid,
        bridge_instance_id = %record.bridge_instance_id,
        workspace = %record.workspace_root,
        "microcrab-host daemon listening"
    );

    tokio::select! {
        result = Arc::clone(&bridge).serve_grpc_incoming(incoming, origin) => {
            result?;
        }
        signal = tokio::signal::ctrl_c() => {
            signal?;
            tracing::info!("microcrab-host daemon shutting down on signal");
        }
    }
    Ok(())
}

async fn run_proxy_cli(args: &[String]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (opts, _, ensure_daemon) = parse_daemon_args(args, false)?;
    let stream = match read_daemon_record(&opts.state_dir)? {
        Some(record) => match connect_transport(&record.transport).await {
            Ok(stream) => stream,
            Err(err) if ensure_daemon && opts.root.is_some() && opts.origin.is_some() => {
                tracing::debug!(error = %err, "stale daemon endpoint; respawning detached daemon");
                let fresh = ensure_detached_daemon(&opts).await?;
                connect_transport(&fresh.transport).await?
            }
            Err(err) => return Err(err.into()),
        },
        None if ensure_daemon && opts.root.is_some() && opts.origin.is_some() => {
            let fresh = ensure_detached_daemon(&opts).await?;
            connect_transport(&fresh.transport).await?
        }
        None => {
            return Err(format!(
                "missing daemon.json in {}; pass --ensure-daemon --root --origin to launch",
                opts.state_dir.display()
            )
            .into());
        }
    };

    let _ = bridge_io(tokio::io::stdin(), tokio::io::stdout(), stream).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use microcrab_host_protocol::{
        BindingScope, HostBridgeClient, HostFrame, InspectAuthentication, InspectRequest,
        MAX_FRAME_BYTES, ProjectScope, frame_from_proto, frame_to_proto,
    };
    use tonic::metadata::MetadataValue;

    async fn connect_via_bridge(
        transport: DaemonTransport,
    ) -> (tonic::transport::Channel, tokio::task::JoinHandle<()>) {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (proxy_read, proxy_write) = tokio::io::split(server_io);
        let stream = connect_transport(&transport).await.unwrap();
        let pump = tokio::spawn(async move {
            let _ = bridge_io(proxy_read, proxy_write, stream).await;
        });
        let mut cell = Some(hyper_util::rt::TokioIo::new(client_io));
        let connector = tower::service_fn(move |_uri: tonic::transport::Uri| {
            let io = cell
                .take()
                .ok_or_else(|| std::io::Error::other("single-shot test stream consumed"));
            async move { io }
        });
        let channel = tonic::transport::Endpoint::from_static("http://daemon-test.invalid")
            .connect_with_connector(connector)
            .await
            .unwrap();
        (channel, pump)
    }

    async fn inspect_over_channel(
        channel: tonic::transport::Channel,
        origin: &str,
        token: &str,
    ) -> microcrab_host_protocol::HostDescriptor {
        let mut client = HostBridgeClient::new(channel)
            .max_decoding_message_size(MAX_FRAME_BYTES)
            .max_encoding_message_size(MAX_FRAME_BYTES);
        let req_frame = HostFrame::Inspect {
            request: InspectRequest {
                request_id: "daemon-inspect".into(),
                authentication: InspectAuthentication::Pair {
                    token: token.into(),
                },
                scope: BindingScope::Project(ProjectScope {
                    binding_id: "b1".into(),
                    backend_id: "ssh".into(),
                    project_id: "p1".into(),
                }),
                directory: None,
                expected_host_id: None,
                expected_workspace_id: None,
            },
        };
        let mut req = tonic::Request::new(frame_to_proto(&req_frame).unwrap());
        req.metadata_mut()
            .insert("origin", MetadataValue::try_from(origin).unwrap());
        let reply = frame_from_proto(client.inspect(req).await.unwrap().into_inner()).unwrap();
        match reply {
            HostFrame::Inspected {
                request_id,
                result: Ok(descriptor),
            } => {
                assert_eq!(request_id, "daemon-inspect");
                descriptor
            }
            other => panic!("unexpected inspect reply: {other:?}"),
        }
    }

    #[tokio::test]
    async fn daemon_listener_survives_proxy_disconnect_and_preserves_instance_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("workspace");
        let state_dir = tmp.path().join("daemon-state");
        fs::create_dir_all(&workspace).unwrap();
        ensure_private_dir(&state_dir).unwrap();

        let origin = "http://127.0.0.1:4096".to_owned();
        let token = generate_token();
        let (bridge, _) = BridgeService::open_with_policy(
            &workspace,
            &[],
            true,
            Some(token.clone()),
            BridgePolicy::default(),
        )
        .unwrap();
        let expected_instance_id = bridge.default.descriptor.bridge_instance_id.clone();

        #[cfg(unix)]
        let (server_task, transport) = {
            let sock = state_dir.join("host.sock");
            let listener = tokio::net::UnixListener::bind(&sock).unwrap();
            let transport = DaemonTransport::Uds {
                path: sock.to_string_lossy().into_owned(),
            };
            let task = tokio::spawn(Arc::clone(&bridge).serve_grpc_incoming(
                tokio_stream::wrappers::UnixListenerStream::new(listener),
                origin.clone(),
            ));
            (task, transport)
        };
        #[cfg(windows)]
        let (server_task, transport) = {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let transport = DaemonTransport::Tcp {
                addr: listener.local_addr().unwrap().to_string(),
            };
            let task = tokio::spawn(Arc::clone(&bridge).serve_grpc_incoming(
                tokio_stream::wrappers::TcpListenerStream::new(listener),
                origin.clone(),
            ));
            (task, transport)
        };

        let record = DaemonRecord {
            pid: std::process::id(),
            transport: transport.clone(),
            bridge_instance_id: expected_instance_id.clone(),
            pairing_token: token.clone(),
            origin: origin.clone(),
            workspace_root: bridge.default.descriptor.workspace_root.clone(),
            executable: None,
        };
        write_daemon_record_atomic(&state_dir, &record).unwrap();
        let loaded = read_daemon_record(&state_dir).unwrap().unwrap();
        assert_eq!(loaded, record);

        // Proxy session #1 connects and inspects, then disconnects abruptly.
        let (channel_1, pump_1) = connect_via_bridge(transport.clone()).await;
        let desc_1 = inspect_over_channel(channel_1, &origin, &token).await;
        assert_eq!(desc_1.bridge_instance_id, expected_instance_id);
        pump_1.abort();

        // Proxy session #2 connects to the surviving daemon and sees the same instance ID.
        let (channel_2, pump_2) = connect_via_bridge(transport).await;
        let desc_2 = inspect_over_channel(channel_2, &origin, &token).await;
        assert_eq!(desc_2.bridge_instance_id, expected_instance_id);
        pump_2.abort();
        server_task.abort();
    }
}
