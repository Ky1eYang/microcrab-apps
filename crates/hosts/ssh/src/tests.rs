use crate::{
    ApprovedHostKey, DaemonRecord, DaemonTransport, HostBinaryCatalog, OwnerSshProfile,
    RemoteArch, RemoteOs, RemotePlatform, SshError, SshHopSpec, SshRuntimeDirs, SshTargetConfig,
    auth::ensure_managed_keypair,
    config::{list_masked_server_presets, resolve_target},
    connect_and_bootstrap, connect_session, remove_known_host,
    trust::KnownHostPaths,
    vault,
};
use microcrab_host::BridgeService;
use microcrab_host_protocol::{
    BindingScope, HostBridgeClient, HostFrame, InspectAuthentication, InspectRequest,
    ProjectScope, frame_from_proto, frame_to_proto,
};
use russh::{
    Channel, ChannelId,
    keys::{Algorithm, HashAlg, PrivateKey, PublicKey, ssh_key::LineEnding},
    server::{self, Auth, Msg, Server as _, Session, VerifiedPublicKey},
};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version,
};
use std::{
    collections::HashMap,
    fs,
    io::{Read as _, Seek as _, SeekFrom, Write as _},
    net::SocketAddr,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncRead, AsyncWrite, DuplexStream, copy_bidirectional},
    net::{TcpListener, TcpStream},
    sync::mpsc,
};
use tokio_stream::Stream;

struct DuplexConnected(DuplexStream);

impl DuplexConnected {
    fn new(stream: DuplexStream) -> Self {
        Self(stream)
    }
}

impl tonic::transport::server::Connected for DuplexConnected {
    type ConnectInfo = ();

    fn connect_info(&self) -> Self::ConnectInfo {}
}

impl AsyncRead for DuplexConnected {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for DuplexConnected {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<Result<usize, std::io::Error>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), std::io::Error>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), std::io::Error>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

struct MpscStream<T>(mpsc::UnboundedReceiver<Result<T, std::io::Error>>);

impl<T> Stream for MpscStream<T> {
    type Item = Result<T, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

fn sftp_ok(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".into(),
        language_tag: "en".into(),
    }
}

struct MockSftpHandler {
    home_dir: PathBuf,
    next_handle: u64,
    files: HashMap<Vec<u8>, fs::File>,
}

impl MockSftpHandler {
    fn new(home_dir: PathBuf) -> Self {
        Self {
            home_dir,
            next_handle: 1,
            files: HashMap::new(),
        }
    }

    fn resolve_path(&self, raw: &str) -> PathBuf {
        let p = Path::new(raw);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.home_dir.join(p)
        }
    }
}

impl russh_sftp::server::Handler for MockSftpHandler {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(
        &mut self,
        _version: u32,
        _extensions: HashMap<String, String>,
    ) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        let resolved = if path == "." {
            self.home_dir.clone()
        } else {
            self.resolve_path(&path)
        };
        Ok(Name {
            id,
            files: vec![File::dummy(resolved.display().to_string())],
        })
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let resolved = self.resolve_path(&path);
        match fs::metadata(&resolved) {
            Ok(meta) => Ok(Attrs {
                id,
                attrs: FileAttributes {
                    size: Some(meta.len()),
                    ..FileAttributes::empty()
                },
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(StatusCode::NoSuchFile),
            Err(_) => Err(StatusCode::Failure),
        }
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        self.stat(id, path).await
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: String,
        _attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        let resolved = self.resolve_path(&path);
        fs::create_dir(&resolved).map_err(|_| StatusCode::Failure)?;
        Ok(sftp_ok(id))
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        pflags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let resolved = self.resolve_path(&filename);
        let mut opts = fs::OpenOptions::new();
        if pflags.contains(OpenFlags::WRITE) {
            opts.write(true);
            if pflags.contains(OpenFlags::CREATE) {
                opts.create(true);
            }
            if pflags.contains(OpenFlags::TRUNCATE) {
                opts.truncate(true);
            }
        } else {
            opts.read(true);
        }
        let file = opts.open(&resolved).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                StatusCode::NoSuchFile
            } else {
                StatusCode::Failure
            }
        })?;
        let handle = format!("h{}", self.next_handle).into_bytes();
        self.next_handle += 1;
        self.files.insert(handle.clone(), file);
        Ok(Handle {
            id,
            handle: handle.into(),
        })
    }

    async fn read(
        &mut self,
        id: u32,
        handle: russh_sftp::protocol::SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let Some(file) = self.files.get_mut(handle.as_bytes()) else {
            return Err(StatusCode::Failure);
        };
        file.seek(SeekFrom::Start(offset))
            .map_err(|_| StatusCode::Failure)?;
        let mut buf = vec![0u8; len as usize];
        let n = file.read(&mut buf).map_err(|_| StatusCode::Failure)?;
        if n == 0 {
            return Err(StatusCode::Eof);
        }
        buf.truncate(n);
        Ok(Data { id, data: buf })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: russh_sftp::protocol::SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        let Some(file) = self.files.get_mut(handle.as_bytes()) else {
            return Err(StatusCode::Failure);
        };
        file.seek(SeekFrom::Start(offset))
            .map_err(|_| StatusCode::Failure)?;
        file.write_all(&data).map_err(|_| StatusCode::Failure)?;
        Ok(sftp_ok(id))
    }

    async fn close(
        &mut self,
        id: u32,
        handle: russh_sftp::protocol::SftpHandle,
    ) -> Result<Status, Self::Error> {
        self.files.remove(handle.as_bytes());
        Ok(sftp_ok(id))
    }

    async fn setstat(
        &mut self,
        id: u32,
        _path: String,
        _attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        Ok(sftp_ok(id))
    }

    async fn rename(
        &mut self,
        id: u32,
        oldpath: String,
        newpath: String,
    ) -> Result<Status, Self::Error> {
        let old_p = self.resolve_path(&oldpath);
        let new_p = self.resolve_path(&newpath);
        fs::rename(old_p, new_p).map_err(|_| StatusCode::Failure)?;
        Ok(sftp_ok(id))
    }

    async fn remove(&mut self, id: u32, filename: String) -> Result<Status, Self::Error> {
        let p = self.resolve_path(&filename);
        let _ = fs::remove_file(p);
        Ok(sftp_ok(id))
    }
}

#[derive(Clone)]
struct MockSshState {
    authorized_key: PublicKey,
    home_dir: PathBuf,
    daemon_record: DaemonRecord,
    grpc_tx: mpsc::UnboundedSender<Result<DuplexConnected, std::io::Error>>,
    allow_direct_tcpip: bool,
}

#[derive(Clone)]
struct MockSshServer {
    state: Arc<MockSshState>,
}

struct MockSshConn {
    state: Arc<MockSshState>,
    channels: Arc<Mutex<HashMap<ChannelId, Channel<Msg>>>>,
}

impl server::Server for MockSshServer {
    type Handler = MockSshConn;

    fn new_client(&mut self, _peer_addr: Option<SocketAddr>) -> Self::Handler {
        MockSshConn {
            state: Arc::clone(&self.state),
            channels: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl server::Handler for MockSshConn {
    type Error = russh::Error;

    async fn auth_publickey(
        &mut self,
        _user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        if key.public_key == &self.state.authorized_key {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if !self.state.allow_direct_tcpip {
            reply
                .reject(russh::ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return Ok(());
        }
        reply.accept().await;
        let host = host_to_connect.to_owned();
        let port = port_to_connect as u16;
        tokio::spawn(async move {
            if let Ok(mut tcp) = TcpStream::connect((host.as_str(), port)).await {
                let mut stream = channel.into_stream();
                let _ = copy_bidirectional(&mut stream, &mut tcp).await;
            }
        });
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel_id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name == "sftp"
            && let Some(channel) = self
                .channels
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&channel_id)
        {
            session.channel_success(channel_id)?;
            let handler = MockSftpHandler::new(self.state.home_dir.clone());
            tokio::spawn(async move {
                russh_sftp::server::run(channel.into_stream(), handler).await;
            });
            return Ok(());
        }
        session.channel_failure(channel_id)?;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel_id: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let cmd = String::from_utf8_lossy(data).to_string();
        session.channel_success(channel_id)?;
        if cmd == "uname -sm" {
            let _ = session.data(channel_id, b"Linux x86_64\n".as_slice());
            let _ = session.exit_status_request(channel_id, 0);
            let _ = session.eof(channel_id);
            let _ = session.close(channel_id);
            return Ok(());
        }
        if cmd.contains(" daemon --detach ") {
            let json = format!(
                "{}\n",
                serde_json::to_string(&self.state.daemon_record).unwrap()
            );
            let _ = session.data(channel_id, json.into_bytes());
            let _ = session.exit_status_request(channel_id, 0);
            let _ = session.eof(channel_id);
            let _ = session.close(channel_id);
            return Ok(());
        }
        if cmd.contains(" proxy --state-dir ")
            && let Some(channel) = self
                .channels
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&channel_id)
        {
            let (server_io, client_io) = tokio::io::duplex(64 * 1024);
            let _ = self.state.grpc_tx.send(Ok(DuplexConnected::new(server_io)));
            tokio::spawn(async move {
                let mut ssh_stream = channel.into_stream();
                let mut bridge_io = client_io;
                let _ = copy_bidirectional(&mut ssh_stream, &mut bridge_io).await;
            });
            return Ok(());
        }
        let _ = session.exit_status_request(channel_id, 127);
        let _ = session.eof(channel_id);
        let _ = session.close(channel_id);
        Ok(())
    }
}

struct RunningMockSsh {
    port: u16,
    host_fingerprint: String,
    _task: tokio::task::JoinHandle<()>,
    _grpc_task: tokio::task::JoinHandle<()>,
}

impl RunningMockSsh {
    async fn start(
        host_key: PrivateKey,
        authorized_key: PublicKey,
        home_dir: PathBuf,
        workspace_root: PathBuf,
        allow_direct_tcpip: bool,
    ) -> Self {
        let host_fingerprint = host_key.public_key().fingerprint(HashAlg::Sha256).to_string();
        let (bridge, token) = BridgeService::open(
            &workspace_root,
            &[],
            true,
            Some("test-reusable-pairing-token-12345678".to_owned()),
        )
        .unwrap();
        let daemon_record = DaemonRecord {
            pid: 4242,
            transport: DaemonTransport::Uds {
                path: home_dir.join(".microcrab/host-daemon/host.sock").display().to_string(),
            },
            bridge_instance_id: bridge.default.descriptor.bridge_instance_id.clone(),
            pairing_token: token.unwrap(),
            origin: "https://app.example".to_owned(),
            workspace_root: fs::canonicalize(&workspace_root).unwrap().display().to_string(),
        };

        let (grpc_tx, grpc_rx) = mpsc::unbounded_channel();
        let grpc_task = tokio::spawn(async move {
            let _ = bridge
                .serve_grpc_incoming(MpscStream(grpc_rx), "https://app.example".to_owned())
                .await;
        });

        let state = Arc::new(MockSshState {
            authorized_key,
            home_dir,
            daemon_record,
            grpc_tx,
            allow_direct_tcpip,
        });

        let cfg = Arc::new(server::Config {
            auth_rejection_time: std::time::Duration::from_millis(10),
            auth_rejection_time_initial: Some(std::time::Duration::from_millis(0)),
            keys: vec![host_key],
            ..Default::default()
        });

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut server = MockSshServer { state };
        let task = tokio::spawn(async move {
            let _ = server.run_on_socket(cfg, &listener).await;
        });

        Self {
            port,
            host_fingerprint,
            _task: task,
            _grpc_task: grpc_task,
        }
    }
}

fn gen_keypair() -> PrivateKey {
    PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap()
}

fn write_private_key(path: &Path, key: &PrivateKey) {
    let pem = key.to_openssh(LineEnding::LF).unwrap();
    fs::write(path, pem.as_bytes()).unwrap();
}

fn test_dirs(root: &Path, bins_dir: PathBuf) -> SshRuntimeDirs {
    SshRuntimeDirs {
        ssh_config_path: None,
        known_hosts_paths: KnownHostPaths {
            system_known_hosts: None,
            managed_known_hosts: root.join("ssh/known_hosts"),
        },
        managed_key_dir: root.join("ssh"),
        host_bins_dir: bins_dir,
    }
}

#[test]
fn resolve_target_handles_ssh_config_aliases_and_proxy_jump_cycle_rejection() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config");
    fs::write(
        &cfg_path,
        "\
Host bastion
  HostName 10.0.0.1
  Port 2222
  User jumpuser
  IdentityFile ~/.ssh/id_bastion

Host prod-box
  HostName 192.168.10.20
  User deploy
  ProxyJump bastion
  IdentityFile ~/.ssh/id_prod

Host loop-a
  HostName 127.0.0.2
  ProxyJump loop-b

Host loop-b
  HostName 127.0.0.3
  ProxyJump loop-a
",
    )
    .unwrap();

    let target = SshTargetConfig {
        host: "prod-box".into(),
        port: None,
        username: None,
        identity_file: None,
        inline_private_key: None,
        passphrase: None,
        allow_server_ambient_auth: true,
        proxy_jump: vec![],
        approved_host_keys: vec![],
        workspace_root: None,
        remote_state_dir: None,
    };
    let hops = resolve_target(&target, Some(&cfg_path)).unwrap();
    assert_eq!(hops.len(), 2);
    assert_eq!(hops[0].host_name, "10.0.0.1");
    assert_eq!(hops[0].port, 2222);
    assert_eq!(hops[0].username, "jumpuser");
    assert!(!hops[0].is_target);
    assert_eq!(hops[1].host_name, "192.168.10.20");
    assert_eq!(hops[1].username, "deploy");
    assert!(hops[1].is_target);

    // Custom targets with allow_server_ambient_auth = false never load server ~/.ssh/config.
    let unprivileged_target = SshTargetConfig {
        allow_server_ambient_auth: false,
        ..target.clone()
    };
    let isolated_hops = resolve_target(&unprivileged_target, Some(&cfg_path)).unwrap();
    assert_eq!(isolated_hops.len(), 1);
    assert_eq!(isolated_hops[0].host_name, "prod-box");
    assert!(isolated_hops[0].identity_files.is_empty());

    let presets = list_masked_server_presets(Some(&cfg_path)).unwrap();
    let prod = presets.iter().find(|p| p.alias == "prod-box").unwrap();
    assert!(prod.has_identity_file);
    assert!(prod.has_proxy_jump);
    let serialized = serde_json::to_string(&presets).unwrap();
    assert!(!serialized.contains("192.168.10.20"));
    assert!(!serialized.contains("10.0.0.1"));
    assert!(!serialized.contains("deploy"));
    assert!(!serialized.contains("id_prod"));

    let cycle_target = SshTargetConfig {
        host: "loop-a".into(),
        ..target
    };
    let err = resolve_target(&cycle_target, Some(&cfg_path)).unwrap_err();
    assert!(matches!(err, SshError::InvalidConfig(_)));
}

#[test]
fn host_binary_catalog_resolves_platforms_and_reports_missing_triple() {
    let tmp = TempDir::new().unwrap();
    let gnu_bin = tmp.path().join("x86_64-unknown-linux-gnu/microcrab-host");
    fs::create_dir_all(gnu_bin.parent().unwrap()).unwrap();
    fs::write(&gnu_bin, b"linux-gnu-binary").unwrap();

    let win_bin = tmp.path().join("x86_64-pc-windows-msvc/microcrab-host.exe");
    fs::create_dir_all(win_bin.parent().unwrap()).unwrap();
    fs::write(&win_bin, b"windows-binary").unwrap();

    let catalog = HostBinaryCatalog::new(tmp.path().to_path_buf());
    let linux_art = catalog
        .resolve(&RemotePlatform {
            os: RemoteOs::Linux,
            arch: RemoteArch::X86_64,
            home_dir: "/home/alice".into(),
        })
        .unwrap();
    assert_eq!(linux_art.target_triple, "x86_64-unknown-linux-gnu");
    assert_eq!(linux_art.sha256_hex.len(), 64);

    let win_art = catalog
        .resolve(&RemotePlatform {
            os: RemoteOs::Windows,
            arch: RemoteArch::X86_64,
            home_dir: "C:/Users/alice".into(),
        })
        .unwrap();
    assert_eq!(win_art.target_triple, "x86_64-pc-windows-msvc");

    let missing = catalog
        .resolve(&RemotePlatform {
            os: RemoteOs::MacOs,
            arch: RemoteArch::Aarch64,
            home_dir: "/Users/alice".into(),
        })
        .unwrap_err();
    assert!(matches!(
        missing,
        SshError::HostBinaryMissing {
            ref target_triple,
            ..
        } if target_triple == "aarch64-apple-darwin"
    ));
}

#[test]
fn ensure_managed_keypair_creates_and_reuses_ed25519_keypair() {
    let tmp = TempDir::new().unwrap();
    let ssh_dir = tmp.path().join("ssh");
    let first = ensure_managed_keypair(&ssh_dir).unwrap();
    assert!(first.public_key_openssh.starts_with("ssh-ed25519 "));
    let second = ensure_managed_keypair(&ssh_dir).unwrap();
    assert_eq!(first, second);
}

#[tokio::test]
async fn tofu_unknown_key_approval_persistence_and_mismatch_fail_closed() {
    let tmp = TempDir::new().unwrap();
    let client_key = gen_keypair();
    let client_key_path = tmp.path().join("id_client");
    write_private_key(&client_key_path, &client_key);

    let remote_home = tmp.path().join("remote-home");
    let remote_ws = tmp.path().join("remote-ws");
    fs::create_dir_all(&remote_home).unwrap();
    fs::create_dir_all(&remote_ws).unwrap();

    let host_key_1 = gen_keypair();
    let server_1 = RunningMockSsh::start(
        host_key_1,
        client_key.public_key().clone(),
        remote_home.clone(),
        remote_ws.clone(),
        false,
    )
    .await;

    let dirs = test_dirs(tmp.path(), tmp.path().join("bins"));
    let mut cfg = SshTargetConfig {
        host: "127.0.0.1".into(),
        port: Some(server_1.port),
        username: Some("alice".into()),
        identity_file: Some(client_key_path.display().to_string()),
        inline_private_key: None,
        passphrase: None,
        allow_server_ambient_auth: false,
        proxy_jump: vec![],
        approved_host_keys: vec![],
        workspace_root: None,
        remote_state_dir: None,
    };

    // 1. Unknown key -> TOFU challenge.
    let err = match connect_session(&cfg, &dirs).await {
        Ok(_) => panic!("unknown host key must require confirmation"),
        Err(err) => err,
    };
    let challenge = match err {
        SshError::HostKeyConfirmationRequired(ch) => ch,
        other => panic!("unexpected error: {other:?}"),
    };
    assert_eq!(challenge.fingerprint_sha256, server_1.host_fingerprint);
    assert_eq!(challenge.hop_role, "target");

    // 2. Retry with explicit TOFU approval -> succeeds and persists to managed known_hosts.
    cfg.approved_host_keys = vec![ApprovedHostKey {
        host: "127.0.0.1".into(),
        port: server_1.port,
        fingerprint_sha256: challenge.fingerprint_sha256.clone(),
    }];
    let sess = connect_session(&cfg, &dirs).await.unwrap();
    sess.close().await;

    // 3. Reconnect without approved_host_keys -> succeeds from known_hosts.
    cfg.approved_host_keys.clear();
    let sess2 = connect_session(&cfg, &dirs).await.unwrap();
    sess2.close().await;

    // 4. Changed host key on a known host fails closed even if an approval is passed.
    let mismatch_home = tmp.path().join("r3-home");
    let mismatch_ws = tmp.path().join("r3-ws");
    fs::create_dir_all(&mismatch_home).unwrap();
    fs::create_dir_all(&mismatch_ws).unwrap();
    let mismatch_server = RunningMockSsh::start(
        gen_keypair(),
        client_key.public_key().clone(),
        mismatch_home,
        mismatch_ws,
        false,
    )
    .await;
    fs::create_dir_all(dirs.known_hosts_paths.managed_known_hosts.parent().unwrap()).unwrap();
    let bogus_pub = gen_keypair().public_key().to_openssh().unwrap();
    fs::write(
        &dirs.known_hosts_paths.managed_known_hosts,
        format!("[127.0.0.1]:{} {}\n", mismatch_server.port, bogus_pub),
    )
    .unwrap();
    let mismatch_cfg = SshTargetConfig {
        port: Some(mismatch_server.port),
        approved_host_keys: vec![ApprovedHostKey {
            host: "127.0.0.1".into(),
            port: mismatch_server.port,
            fingerprint_sha256: mismatch_server.host_fingerprint.clone(),
        }],
        ..cfg.clone()
    };
    let mismatch_err = match connect_session(&mismatch_cfg, &dirs).await {
        Ok(_) => panic!("mismatched known_hosts entry must fail closed"),
        Err(err) => err,
    };
    assert!(matches!(mismatch_err, SshError::HostKeyMismatch(_)));

    assert!(remove_known_host(&dirs.known_hosts_paths.managed_known_hosts, "127.0.0.1", mismatch_server.port).unwrap());
    let sess3 = connect_session(&mismatch_cfg, &dirs).await.unwrap();
    sess3.close().await;
}

#[tokio::test]
async fn wrong_key_triggers_auth_failed_with_password_unsupported_guidance() {
    let tmp = TempDir::new().unwrap();
    let allowed_key = gen_keypair();
    let wrong_key = gen_keypair();
    let wrong_key_path = tmp.path().join("id_wrong");
    write_private_key(&wrong_key_path, &wrong_key);

    let remote_home = tmp.path().join("home");
    let remote_ws = tmp.path().join("ws");
    fs::create_dir_all(&remote_home).unwrap();
    fs::create_dir_all(&remote_ws).unwrap();

    let server = RunningMockSsh::start(
        gen_keypair(),
        allowed_key.public_key().clone(),
        remote_home,
        remote_ws,
        false,
    )
    .await;

    let dirs = test_dirs(tmp.path(), tmp.path().join("bins"));
    let cfg = SshTargetConfig {
        host: "127.0.0.1".into(),
        port: Some(server.port),
        username: Some("bob".into()),
        identity_file: Some(wrong_key_path.display().to_string()),
        inline_private_key: None,
        passphrase: None,
        allow_server_ambient_auth: false,
        proxy_jump: vec![],
        approved_host_keys: vec![ApprovedHostKey {
            host: "127.0.0.1".into(),
            port: server.port,
            fingerprint_sha256: server.host_fingerprint.clone(),
        }],
        workspace_root: None,
        remote_state_dir: None,
    };

    let err = match connect_session(&cfg, &dirs).await {
        Ok(_) => panic!("wrong key must fail authentication"),
        Err(err) => err,
    };
    match err {
        SshError::AuthFailed(details) => {
            assert!(details.password_auth_unsupported);
            assert!(details
                .suggested_public_key_openssh
                .as_deref()
                .is_some_and(|k| k.starts_with("ssh-ed25519 ")));
            assert!(details.install_guidance.contains("authorized_keys"));
        }
        other => panic!("expected AuthFailed, got {other:?}"),
    }
}

#[tokio::test]
async fn multihop_proxy_jump_and_full_bootstrap_grpc_inspect_and_reconnect() {
    let tmp = TempDir::new().unwrap();
    let client_key = gen_keypair();
    let client_key_path = tmp.path().join("id_ed25519_test");
    write_private_key(&client_key_path, &client_key);

    let jump_home = tmp.path().join("jump-home");
    let jump_ws = tmp.path().join("jump-ws");
    let target_home = tmp.path().join("target-home");
    let target_ws = tmp.path().join("target-ws");
    for d in [&jump_home, &jump_ws, &target_home, &target_ws] {
        fs::create_dir_all(d).unwrap();
    }

    let bins_dir = tmp.path().join("bins");
    let musl_bin = bins_dir.join("x86_64-unknown-linux-musl/microcrab-host");
    fs::create_dir_all(musl_bin.parent().unwrap()).unwrap();
    fs::write(&musl_bin, b"#!/bin/sh\necho fake-host-binary\n").unwrap();

    let jump_server = RunningMockSsh::start(
        gen_keypair(),
        client_key.public_key().clone(),
        jump_home,
        jump_ws,
        true,
    )
    .await;
    let target_server = RunningMockSsh::start(
        gen_keypair(),
        client_key.public_key().clone(),
        target_home.clone(),
        target_ws.clone(),
        false,
    )
    .await;

    let dirs = test_dirs(tmp.path(), bins_dir);
    let mut cfg = SshTargetConfig {
        host: "127.0.0.1".into(),
        port: Some(target_server.port),
        username: Some("deploy".into()),
        identity_file: Some(client_key_path.display().to_string()),
        inline_private_key: None,
        passphrase: None,
        allow_server_ambient_auth: false,
        proxy_jump: vec![SshHopSpec {
            host: "127.0.0.1".into(),
            port: Some(jump_server.port),
            username: Some("bastion".into()),
            identity_file: Some(client_key_path.display().to_string()),
            inline_private_key: None,
            passphrase: None,
        }],
        approved_host_keys: vec![],
        workspace_root: Some(target_ws.display().to_string()),
        remote_state_dir: Some("~/.microcrab/host-daemon".into()),
    };

    // Hop 0 (jump) TOFU challenge first.
    let err0 = match connect_and_bootstrap(&cfg, &dirs, "https://app.example").await {
        Ok(_) => panic!("jump hop must challenge TOFU"),
        Err(err) => err,
    };
    let ch0 = match err0 {
        SshError::HostKeyConfirmationRequired(ch) => ch,
        other => panic!("expected hop 0 challenge, got {other:?}"),
    };
    assert_eq!(ch0.hop_index, 0);
    assert_eq!(ch0.hop_role, "jump");
    cfg.approved_host_keys.push(ApprovedHostKey {
        host: ch0.host,
        port: ch0.port,
        fingerprint_sha256: ch0.fingerprint_sha256,
    });

    // Hop 1 (target) TOFU challenge second.
    let err1 = match connect_and_bootstrap(&cfg, &dirs, "https://app.example").await {
        Ok(_) => panic!("target hop must challenge TOFU"),
        Err(err) => err,
    };
    let ch1 = match err1 {
        SshError::HostKeyConfirmationRequired(ch) => ch,
        other => panic!("expected hop 1 challenge, got {other:?}"),
    };
    assert_eq!(ch1.hop_index, 1);
    assert_eq!(ch1.hop_role, "target");
    cfg.approved_host_keys.push(ApprovedHostKey {
        host: ch1.host,
        port: ch1.port,
        fingerprint_sha256: ch1.fingerprint_sha256,
    });

    // Full bootstrap over 2-hop ProxyJump -> SFTP upload -> daemon record -> live gRPC over SSH exec!
    let result = connect_and_bootstrap(&cfg, &dirs, "https://app.example")
        .await
        .unwrap();
    assert_eq!(result.session.hop_count(), 2);
    assert_eq!(result.platform.os, RemoteOs::Linux);
    assert_eq!(result.platform.arch, RemoteArch::X86_64);
    assert!(
        target_home
            .join(".microcrab/host-bins/x86_64-unknown-linux-musl")
            .read_dir()
            .unwrap()
            .flatten()
            .any(|entry| {
                entry.path().join("microcrab-host").is_file()
                    && entry.path().join("microcrab-host.sha256").is_file()
            })
    );
    assert!(
        !target_home
            .join(".microcrab/host-daemon/bin")
            .exists(),
        "remote binaries belong in user-shared .microcrab/host-bins, not per-workspace state"
    );

    let endpoint = tonic::transport::Endpoint::try_from("http://microcrab-ssh.invalid").unwrap();
    let inspect_frame = HostFrame::Inspect {
        request: InspectRequest {
            request_id: "ssh-e2e-inspect".into(),
            authentication: InspectAuthentication::Pair {
                token: result.daemon.pairing_token.clone(),
            },
            scope: BindingScope::Project(ProjectScope {
                binding_id: "b1".into(),
                backend_id: "backend1".into(),
                project_id: "proj1".into(),
            }),
            directory: None,
            expected_host_id: None,
            expected_workspace_id: None,
        },
    };

    let ch_a = endpoint
        .connect_with_connector(result.connector.clone())
        .await
        .unwrap();
    let mut client_a = HostBridgeClient::new(ch_a);
    let mut req_a = tonic::Request::new(frame_to_proto(&inspect_frame).unwrap());
    req_a
        .metadata_mut()
        .insert("origin", result.daemon.origin.parse().unwrap());
    let inspected_a = frame_from_proto(client_a.inspect(req_a).await.unwrap().into_inner()).unwrap();
    let HostFrame::Inspected {
        result: Ok(desc_a), ..
    } = inspected_a
    else {
        panic!("expected Inspected Ok from first gRPC channel");
    };
    assert_eq!(desc_a.workspace_root, result.daemon.workspace_root);

    // Simulate reconnect opening a second gRPC channel through SshExecConnector.
    let ch_b = endpoint
        .connect_with_connector(result.connector.clone())
        .await
        .unwrap();
    let mut client_b = HostBridgeClient::new(ch_b);
    let mut req_b = tonic::Request::new(frame_to_proto(&inspect_frame).unwrap());
    req_b
        .metadata_mut()
        .insert("origin", result.daemon.origin.parse().unwrap());
    let inspected_b = frame_from_proto(client_b.inspect(req_b).await.unwrap().into_inner()).unwrap();
    let HostFrame::Inspected {
        result: Ok(desc_b), ..
    } = inspected_b
    else {
        panic!("expected Inspected Ok from second gRPC channel");
    };
    assert_eq!(desc_b.bridge_instance_id, result.daemon.bridge_instance_id);

    // A restarted Server has no SSH channel. Open a new one without bootstrap.
    result.session.close().await;
    let session = connect_session(&cfg, &dirs).await.unwrap();
    let probe = crate::SshExecConnector::new(
        session.target_handle().clone(), result.remote_binary, result.state_dir, false,
    );
    assert!(!probe.try_proxy_command().unwrap().contains("--ensure-daemon"));
    let inspect = || async {
        let channel = endpoint.connect_with_connector(probe.clone()).await.map_err(|_| "connect")?;
        let mut req = tonic::Request::new(frame_to_proto(&inspect_frame).unwrap());
        req.metadata_mut().insert("origin", result.daemon.origin.parse().unwrap());
        let response = HostBridgeClient::new(channel).inspect(req).await.map_err(|_| "inspect")?;
        frame_from_proto(response.into_inner()).map_err(|_| "decode")
    };
    let HostFrame::Inspected { result: Ok(resumed), .. } = inspect().await.unwrap() else {
        panic!("expected the original daemon over a new SSH session");
    };
    assert_eq!(resumed.bridge_instance_id, result.daemon.bridge_instance_id);
    target_server._grpc_task.abort();
    let _ = target_server._grpc_task.await;
    let missing = tokio::time::timeout(std::time::Duration::from_secs(5), inspect()).await.unwrap();
    assert!(matches!(missing, Err("connect" | "inspect")));
    session.close().await;
}

#[test]
fn remote_arg_quoting_blocks_windows_shell_injection_and_escapes_trailing_backslash() {
    use crate::connector::try_quote_remote_arg;

    for payload in [
        "C:\\ws\" & calc.exe",
        "C:\\ws%COMSPEC%",
        "C:\\ws|whoami",
        "C:\\ws>out.txt",
        "C:\\ws\ncalc.exe",
        "C:\\ws\0bad",
    ] {
        assert!(
            try_quote_remote_arg(payload, true).is_err(),
            "payload should be rejected on Windows: {payload}"
        );
    }

    assert_eq!(
        try_quote_remote_arg("C:\\Users\\Alice\\repo\\", true).unwrap(),
        "\"C:\\Users\\Alice\\repo\\\\\""
    );
    assert_eq!(
        try_quote_remote_arg("/home/alice/it's my repo", false).unwrap(),
        "'/home/alice/it'\\''s my repo'"
    );
    assert!(try_quote_remote_arg("/home/alice/bad\npath", false).is_err());
}

#[test]
fn owner_vault_isolates_profiles_keys_and_inspects_encrypted_keys() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path();
    let key = gen_keypair();
    let plain_pem = key
        .to_openssh(russh::keys::ssh_key::LineEnding::LF)
        .unwrap()
        .to_string();
    let encrypted_key = key.encrypt(&mut rand::rng(), "secret-passphrase").unwrap();
    let encrypted_pem = encrypted_key
        .to_openssh(russh::keys::ssh_key::LineEnding::LF)
        .unwrap()
        .to_string();

    let meta_plain = vault::save_key(data_dir, "owner-a", "plain-key", &plain_pem).unwrap();
    assert!(!meta_plain.encrypted);
    assert!(meta_plain.fingerprint_sha256.starts_with("SHA256:"));

    let meta_enc = vault::save_key(data_dir, "owner-a", "enc-key", &encrypted_pem).unwrap();
    assert!(meta_enc.encrypted);
    assert_eq!(meta_enc.fingerprint_sha256, meta_plain.fingerprint_sha256);

    assert!(vault::resolve_key_path(data_dir, "owner-a", &meta_plain.key_id).is_ok());
    assert!(vault::resolve_key_path(data_dir, "owner-b", &meta_plain.key_id).is_err());
    assert!(vault::resolve_key_path(data_dir, "owner-a", "../escape").is_err());

    let profile = vault::save_profile(
        data_dir,
        "owner-a",
        OwnerSshProfile {
            id: String::new(),
            label: "prod-nas".into(),
            host: "10.0.0.8".into(),
            port: Some(22),
            username: Some("kyle".into()),
            vault_key_id: Some(meta_enc.key_id.clone()),
            proxy_jump: vec![],
            workspace_root: Some("~".into()),
            remote_state_dir: None,
            updated_at_ms: 0,
        },
    )
    .unwrap();

    let a_profiles = vault::list_profiles(data_dir, "owner-a").unwrap();
    assert_eq!(a_profiles.len(), 1);
    assert_eq!(a_profiles[0].id, profile.id);
    assert!(vault::list_profiles(data_dir, "owner-b").unwrap().is_empty());

    assert!(vault::delete_profile(data_dir, "owner-a", &profile.id).unwrap());
    assert!(vault::list_profiles(data_dir, "owner-a").unwrap().is_empty());
    assert!(vault::delete_key(data_dir, "owner-a", &meta_enc.key_id).unwrap());
}

#[tokio::test]
async fn inline_private_key_authenticates_in_memory_and_is_scrubbed_from_session() {
    let tmp = TempDir::new().unwrap();
    let client_key = gen_keypair();
    let pem = client_key
        .to_openssh(russh::keys::ssh_key::LineEnding::LF)
        .unwrap()
        .to_string();

    let remote_home = tmp.path().join("home");
    let remote_ws = tmp.path().join("ws");
    fs::create_dir_all(&remote_home).unwrap();
    fs::create_dir_all(&remote_ws).unwrap();

    let server = RunningMockSsh::start(
        gen_keypair(),
        client_key.public_key().clone(),
        remote_home,
        remote_ws,
        false,
    )
    .await;

    let dirs = test_dirs(tmp.path(), tmp.path().join("bins"));
    let cfg = SshTargetConfig {
        host: "127.0.0.1".into(),
        port: Some(server.port),
        username: Some("inline-user".into()),
        identity_file: None,
        inline_private_key: Some(pem),
        passphrase: None,
        allow_server_ambient_auth: false,
        proxy_jump: vec![],
        approved_host_keys: vec![ApprovedHostKey {
            host: "127.0.0.1".into(),
            port: server.port,
            fingerprint_sha256: server.host_fingerprint.clone(),
        }],
        workspace_root: None,
        remote_state_dir: None,
    };

    let sess = connect_session(&cfg, &dirs).await.unwrap();
    assert!(sess.config().inline_private_key.is_none());
    assert!(sess.target_hop().inline_private_key.is_none());
    sess.close().await;
}

#[tokio::test]
async fn server_preset_masks_real_host_port_on_tofu_and_auth_failure() {
    use crate::trust::{TrustOutcome, verify_and_record_host_key_with_report};

    let tmp = TempDir::new().unwrap();
    let allowed_key = gen_keypair();
    let remote_home = tmp.path().join("home");
    let remote_ws = tmp.path().join("ws");
    fs::create_dir_all(&remote_home).unwrap();
    fs::create_dir_all(&remote_ws).unwrap();

    let host_key = gen_keypair();
    let server = RunningMockSsh::start(
        host_key.clone(),
        allowed_key.public_key().clone(),
        remote_home,
        remote_ws,
        false,
    )
    .await;

    let known_hosts = tmp.path().join("managed_known_hosts");
    let paths = KnownHostPaths {
        system_known_hosts: None,
        managed_known_hosts: known_hosts.clone(),
    };
    let pubkey = host_key.public_key();
    let challenge = match verify_and_record_host_key_with_report(
        "127.0.0.1",
        server.port,
        "hidden-prod-alias",
        0,
        0,
        "target",
        pubkey,
        &paths,
        &[],
    )
    .unwrap()
    {
        TrustOutcome::Challenge(ch) => ch,
        other => panic!("expected challenge, got {other:?}"),
    };
    assert_eq!(challenge.host, "hidden-prod-alias");
    assert_eq!(challenge.port, 0);

    let approved = ApprovedHostKey {
        host: challenge.host.clone(),
        port: challenge.port,
        fingerprint_sha256: challenge.fingerprint_sha256.clone(),
    };
    let learned = verify_and_record_host_key_with_report(
        "127.0.0.1",
        server.port,
        "hidden-prod-alias",
        0,
        0,
        "target",
        pubkey,
        &paths,
        &[approved],
    )
    .unwrap();
    assert!(matches!(learned, TrustOutcome::Trusted));
    let kh_text = fs::read_to_string(&known_hosts).unwrap();
    assert!(kh_text.contains(&format!("[127.0.0.1]:{}", server.port)));

    // Preset auth failure must not reveal real HostName, Port, or User.
    let cfg_path = tmp.path().join("ssh_config");
    fs::write(
        &cfg_path,
        format!(
            "Host secret-alias\n  HostName 127.0.0.1\n  Port {}\n  User secretops\n  IdentityFile /nonexistent/secret_id_ed25519\n",
            server.port
        ),
    )
    .unwrap();
    let mut dirs = test_dirs(tmp.path(), tmp.path().join("bins"));
    dirs.ssh_config_path = Some(cfg_path);
    let cfg = SshTargetConfig {
        host: "secret-alias".into(),
        port: None,
        username: None,
        identity_file: None,
        inline_private_key: None,
        passphrase: None,
        allow_server_ambient_auth: true,
        proxy_jump: vec![],
        approved_host_keys: vec![ApprovedHostKey {
            host: "secret-alias".into(),
            port: 0,
            fingerprint_sha256: server.host_fingerprint.clone(),
        }],
        workspace_root: None,
        remote_state_dir: None,
    };
    let err = match connect_session(&cfg, &dirs).await {
        Ok(_) => panic!("expected auth failure"),
        Err(err) => err,
    };
    let rendered = format!("{err:?}");
    assert!(!rendered.contains("127.0.0.1"), "leaked real HostName: {rendered}");
    assert!(!rendered.contains("secretops"), "leaked real User: {rendered}");
    assert!(
        !rendered.contains(&server.port.to_string()),
        "leaked real Port: {rendered}"
    );
    assert!(
        !rendered.contains("secret_id_ed25519"),
        "leaked IdentityFile path: {rendered}"
    );

    // Preset ProxyJump auth failure on jump hop must not reveal jump hop alias/host/port/user.
    fs::write(
        dirs.ssh_config_path.as_ref().unwrap(),
        format!(
            "Host hidden-bastion\n  HostName 127.0.0.1\n  Port {}\n  User jumpuser\nHost secret-via-jump\n  HostName 10.255.0.99\n  Port 2222\n  User targetuser\n  ProxyJump hidden-bastion\n",
            server.port
        ),
    )
    .unwrap();
    let jump_cfg = SshTargetConfig {
        host: "secret-via-jump".into(),
        port: None,
        username: None,
        identity_file: None,
        inline_private_key: None,
        passphrase: None,
        allow_server_ambient_auth: true,
        proxy_jump: vec![],
        approved_host_keys: vec![ApprovedHostKey {
            host: "<server-preset-hop-0>".into(),
            port: 0,
            fingerprint_sha256: server.host_fingerprint.clone(),
        }],
        workspace_root: None,
        remote_state_dir: None,
    };
    let jump_err = match connect_session(&jump_cfg, &dirs).await {
        Ok(_) => panic!("expected jump hop auth failure"),
        Err(err) => err,
    };
    assert!(
        matches!(
            &jump_err,
            SshError::AuthFailed(details)
                if details.host == "<server-preset>"
                    && details.port == 0
                    && details.username == "<server-preset>"
        ),
        "unexpected ProxyJump preset auth error details: {jump_err:?}"
    );
    let jump_rendered = format!("{jump_err:?}");
    assert!(
        !jump_rendered.contains("hidden-bastion"),
        "leaked ProxyJump hop alias: {jump_rendered}"
    );
    assert!(
        !jump_rendered.contains("jumpuser"),
        "leaked ProxyJump hop user: {jump_rendered}"
    );
    assert!(
        !jump_rendered.contains("127.0.0.1"),
        "leaked ProxyJump hop host: {jump_rendered}"
    );
    assert!(
        !jump_rendered.contains(&server.port.to_string()),
        "leaked ProxyJump hop port: {jump_rendered}"
    );
    assert!(
        !jump_rendered.contains("10.255.0.99")
            && !jump_rendered.contains("2222")
            && !jump_rendered.contains("targetuser"),
        "leaked hidden target details: {jump_rendered}"
    );
}
