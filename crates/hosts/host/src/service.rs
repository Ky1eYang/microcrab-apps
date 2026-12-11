//! Device service selects canonical workspaces before opening private state.
use crate::{Bridge, BridgePolicy, PairingMode};
use microcrab_host_protocol::*;
#[cfg(target_os = "macos")]
use std::time::{Duration, Instant};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::Mutex;

pub struct BridgeService {
    pub default: Arc<Bridge>,
    roots: Vec<PathBuf>,
    workspaces: Mutex<HashMap<PathBuf, Arc<Bridge>>>,
    directory_selection: bool,
    pairing: Option<Mutex<ServicePairing>>,
}
struct ServicePairing {
    mode: PairingMode,
    token: Option<String>,
}
impl BridgeService {
    pub fn open(
        root: &Path,
        allowed_roots: &[PathBuf],
        require_token: bool,
        custom_token: Option<String>,
    ) -> Result<(Arc<Self>, Option<String>), Box<dyn std::error::Error + Send + Sync>> {
        Self::open_with_policy(
            root,
            allowed_roots,
            require_token,
            custom_token,
            BridgePolicy::default(),
        )
    }
    pub fn open_with_policy(
        root: &Path,
        allowed_roots: &[PathBuf],
        require_token: bool,
        custom_token: Option<String>,
        policy: BridgePolicy,
    ) -> Result<(Arc<Self>, Option<String>), Box<dyn std::error::Error + Send + Sync>> {
        let root = std::fs::canonicalize(root)?;
        let mut roots = vec![root.clone()];
        for allowed in allowed_roots {
            let allowed = std::fs::canonicalize(allowed)?;
            if !allowed.is_dir() {
                return Err("allowed root must be a directory".into());
            }
            roots.push(allowed);
        }
        let (mode, token) = PairingMode::configure(require_token, custom_token);
        let default = Bridge::open_with_pairing(&root, mode, token.clone(), policy)?;
        let root = PathBuf::from(&default.descriptor.workspace_root);
        Ok((
            Arc::new(Self {
                default: default.clone(),
                roots,
                workspaces: Mutex::new(HashMap::from([(root, default)])),
                directory_selection: true,
                pairing: mode.requires_token().then(|| {
                    Mutex::new(ServicePairing {
                        mode,
                        token: token.clone(),
                    })
                }),
            }),
            token,
        ))
    }
    pub(crate) fn single(default: Arc<Bridge>) -> Arc<Self> {
        let root = PathBuf::from(&default.descriptor.workspace_root);
        Arc::new(Self {
            default: default.clone(),
            roots: vec![root.clone()],
            workspaces: Mutex::new(HashMap::from([(root, default)])),
            directory_selection: false,
            pairing: None,
        })
    }
    pub(crate) async fn authenticate(
        &self,
        frame: HostFrame,
    ) -> Result<(Arc<Bridge>, HostFrame), WireError> {
        self.authenticate_mode(frame, None).await
    }
    /// May initialize identity/receipt bookkeeping for an authorized new workspace;
    /// never consumes pairing authority or creates a controller/lease.
    pub(crate) async fn inspect(&self, request: InspectRequest) -> HostFrame {
        let request_id = request.request_id.clone();
        let result = async {
            request.validate()?;
            self.authenticate_mode(request.handshake(), Some(request_id.clone()))
                .await
        }
        .await;
        match result {
            Ok((_, inspected)) => inspected,
            Err(error) => HostFrame::Inspected {
                request_id,
                result: Err(error),
            },
        }
    }
    async fn authenticate_mode(
        &self,
        frame: HostFrame,
        inspection: Option<String>,
    ) -> Result<(Arc<Bridge>, HostFrame), WireError> {
        let (directory, expected_workspace, expected_host) = match &frame {
            HostFrame::Pair {
                directory,
                expected_workspace_id,
                expected_host_id,
                ..
            }
            | HostFrame::Resume {
                directory,
                expected_workspace_id,
                expected_host_id,
                ..
            } => (
                directory.as_deref(),
                expected_workspace_id.as_deref(),
                expected_host_id.as_deref(),
            ),
            _ => return Err(WireError::new(ErrorCode::PairingDenied, "pairing required")),
        };
        let requested_scope = match &frame {
            HostFrame::Pair { scope, .. } | HostFrame::Resume { scope, .. } => scope,
            _ => unreachable!(),
        };
        if !requested_scope.valid() || !requested_scope.is_project() {
            return Err(WireError::new(
                ErrorCode::InvalidRequest,
                "invalid binding scope",
            ));
        }
        // Hold the service capability through authentication so one generated
        // token can authorize only one successful Pair across all workspaces.
        let mut capability = match &self.pairing {
            Some(pairing) => Some(pairing.lock().await),
            None => None,
        };
        if let (Some(capability), HostFrame::Pair { token, .. }) = (capability.as_ref(), &frame)
            && capability.token.as_ref() != Some(token)
        {
            return Err(WireError::new(ErrorCode::PairingDenied, "pairing denied"));
        }
        if inspection.is_some()
            && self.pairing.is_none()
            && matches!(&frame, HostFrame::Pair { .. })
        {
            self.default.check_authorization(&frame).await?;
        }
        let root = match directory {
            None => PathBuf::from(&self.default.descriptor.workspace_root),
            Some(value) if value.is_empty() || value.len() > 32768 => {
                return Err(WireError::new(
                    ErrorCode::WorkspaceDenied,
                    "workspace denied",
                ));
            }
            Some(value) => {
                let path = if let Some(expanded) = expand_tilde_path(value) {
                    expanded
                } else {
                    let path = Path::new(value);
                    // Relative paths are resolved only by the bridge, under its configured default root.
                    if path.is_absolute() {
                        path.to_path_buf()
                    } else {
                        PathBuf::from(&self.default.descriptor.workspace_root).join(path)
                    }
                };
                std::fs::canonicalize(path).map_err(|error| {
                    if inspection.is_some() && matches!(&frame, HostFrame::Resume { .. }) {
                        return WireError::new(ErrorCode::PairingDenied, "resume rejected");
                    }
                    WireError::new(
                        ErrorCode::WorkspaceDenied,
                        format!(
                            "cannot canonicalize requested workspace: {error}; kind={:?}",
                            error.kind()
                        ),
                    )
                })?
            }
        };
        if root.components().any(|part| {
            [".microcrab", ".micro-crab"].iter().any(|name| {
                part.as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(name)
            })
        }) || !root.is_dir()
            || !self.roots.iter().any(|allowed| root.starts_with(allowed))
        {
            return Err(WireError::new(
                ErrorCode::WorkspaceDenied,
                "workspace denied",
            ));
        }
        // Resume may inspect only an already-open workspace and must prove its
        // exact credential/scope before identity mismatch can disclose metadata.
        if matches!(&frame, HostFrame::Resume { .. }) {
            let workspace = self
                .workspaces
                .lock()
                .await
                .get(&root)
                .cloned()
                .ok_or_else(|| WireError::new(ErrorCode::PairingDenied, "resume rejected"))?;
            workspace.check_authorization(&frame).await?;
        }
        if let Some(expected) = expected_host {
            let device = device_id().map_err(|error| {
                WireError::new(
                    ErrorCode::BindingMismatch,
                    format!("device identity unavailable: {error}"),
                )
            })?;
            if expected != device {
                let identity =
                    crate::read_identity(&root.join(".microcrab/host-bridge/identity.json"), &root)
                        .map_err(|_| {
                            WireError::new(ErrorCode::BindingMismatch, "Host identity mismatch")
                        })?;
                if identity.host_id != expected {
                    return Err(WireError::new(
                        ErrorCode::BindingMismatch,
                        "Host identity mismatch",
                    ));
                }
            }
        }
        let mut workspaces = self.workspaces.lock().await;
        let workspace = if let Some(workspace) = workspaces.get(&root) {
            workspace.clone()
        } else {
            if !self.directory_selection {
                return Err(WireError::new(
                    ErrorCode::WorkspaceDenied,
                    "directory selection requires configured service",
                ));
            }
            // Reject unknown workspace pins before creating any state in a requested directory.
            if expected_workspace.is_some() {
                let path = root.join(".microcrab/host-bridge/identity.json");
                let identity = crate::read_identity(&path, &root).map_err(|_| {
                    WireError::new(ErrorCode::BindingMismatch, "workspace identity mismatch")
                })?;
                if expected_workspace != Some(identity.workspace_id.as_str()) {
                    return Err(WireError::new(
                        ErrorCode::BindingMismatch,
                        "workspace identity mismatch",
                    ));
                }
            }
            if workspaces.len() >= 128 {
                return Err(WireError::new(
                    ErrorCode::Limit,
                    "workspace capacity reached",
                ));
            }
            let (mode, token) = capability
                .as_ref()
                .map_or((PairingMode::Tokenless, None), |cap| {
                    (cap.mode, cap.token.clone())
                });
            let workspace = Bridge::open_with_pairing(&root, mode, token, self.default.policy.clone())
                .map_err(|error| {
                    WireError::new(
                        ErrorCode::WorkspaceDenied,
                        format!("workspace initialization failed: {error}"),
                    )
                })?;
            workspaces.insert(root, workspace.clone());
            workspace
        };
        drop(workspaces);
        let pairing_request = matches!(&frame, HostFrame::Pair { .. });
        let hello = workspace.authenticate_mode(frame, inspection).await?;
        if pairing_request
            && matches!(&hello, HostFrame::Hello { .. })
            && let Some(capability) = capability.as_mut()
        {
            capability.mode.consume(&mut capability.token);
        }
        Ok((workspace, hello))
    }
    #[cfg(feature = "ws")]
    pub async fn serve(
        self: Arc<Self>,
        listener: tokio::net::TcpListener,
        origin: String,
    ) -> Result<(), std::io::Error> {
        crate::socket::serve(self, listener, origin).await
    }
    #[cfg(feature = "grpc")]
    pub async fn serve_grpc(
        self: Arc<Self>,
        listener: tokio::net::TcpListener,
        origin: String,
    ) -> Result<(), std::io::Error> {
        crate::grpc::serve(self, listener, origin).await
    }
    #[cfg(feature = "grpc")]
    pub async fn serve_grpc_incoming<I, IO, IE>(
        self: Arc<Self>,
        incoming: I,
        origin: String,
    ) -> Result<(), std::io::Error>
    where
        I: tokio_stream::Stream<Item = Result<IO, IE>> + Send + 'static,
        IO: tonic::transport::server::Connected
            + tokio::io::AsyncRead
            + tokio::io::AsyncWrite
            + Unpin
            + Send
            + 'static,
        IE: Into<Box<dyn std::error::Error + Send + Sync>> + Send + 'static,
    {
        crate::grpc::serve_with_incoming(self, incoming, origin).await
    }
}

pub(crate) fn device_id() -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    // OS device name is identification, never an authentication capability. No subprocess or cwd input.
    #[cfg(windows)]
    let name = std::env::var("COMPUTERNAME")?;
    #[cfg(target_os = "macos")]
    let name = {
        use std::io::Read;
        use std::process::{Command, Stdio};
        let mut child = Command::new("/usr/sbin/scutil")
            .args(["--get", "LocalHostName"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            if let Some(status) = child.try_wait()? {
                if !status.success() {
                    return Err("platform device name unavailable".into());
                }
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err("platform device name timed out".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut name = String::new();
        child
            .stdout
            .take()
            .ok_or("platform device name unavailable")?
            .take(1025)
            .read_to_string(&mut name)?;
        name
    };
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let name = {
        use std::io::Read;
        let mut name = String::new();
        let file = std::fs::File::open("/etc/hostname");
        match file {
            Ok(file) => {
                file.take(1025).read_to_string(&mut name)?;
            }
            Err(_) => {
                name = std::env::var("HOSTNAME").map_err(|_| "platform device name unavailable")?;
            }
        }
        name
    };
    let name = name.trim();
    if name.is_empty() || name.len() > 1024 {
        return Err("device name unavailable or unbounded".into());
    }
    Ok(format!(
        "device-{}",
        sha256(format!("microcrab-device-v1\0{}\0{}", std::env::consts::OS, name).as_bytes())
    ))
}

#[cfg(test)]
#[path = "service/inspection_tests.rs"]
mod inspection_tests;

fn current_home_dir() -> Option<std::ffi::OsString> {
    #[cfg(unix)]
    {
        std::env::var_os("HOME").filter(|value| !value.is_empty())
    }
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .filter(|value| !value.is_empty())
            .or_else(|| std::env::var_os("HOME").filter(|value| !value.is_empty()))
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

fn expand_tilde_with_home(raw: &str, home: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let rest = if raw == "~" {
        ""
    } else if let Some(suffix) = raw.strip_prefix("~/") {
        suffix
    } else if cfg!(windows)
        && let Some(suffix) = raw.strip_prefix("~\\")
    {
        suffix
    } else {
        return None;
    };
    let home = PathBuf::from(home.filter(|value| !value.is_empty())?);
    Some(if rest.is_empty() {
        home
    } else {
        home.join(rest)
    })
}

fn expand_tilde_path(raw: &str) -> Option<PathBuf> {
    expand_tilde_with_home(raw, current_home_dir().as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pair(token: &str, directory: Option<String>) -> HostFrame {
        HostFrame::Pair {
            token: token.into(),
            scope: BindingScope::project("backend".into(), "binding".into(), "project".into()),
            directory,
            expected_host_id: None,
            expected_workspace_id: None,
            expected_descriptor_digest: None,
            expected_workspace_root: None,
        }
    }
    #[tokio::test]
    async fn generated_token_is_consumed_by_the_selected_workspace_and_service() {
        let dir = tempfile::tempdir().unwrap();
        let child = dir.path().join("child");
        let sibling = dir.path().join("sibling");
        std::fs::create_dir(&child).unwrap();
        std::fs::create_dir(&sibling).unwrap();
        let (service, token) = BridgeService::open(dir.path(), &[], true, None).unwrap();
        let token = token.unwrap();
        let (workspace, hello) = service
            .authenticate(pair(&token, Some("child".into())))
            .await
            .unwrap();
        assert!(matches!(hello, HostFrame::Hello { .. }));
        assert_ne!(
            workspace.descriptor.workspace_id,
            service.default.descriptor.workspace_id
        );
        assert_eq!(
            workspace
                .authenticate(pair(&token, None))
                .await
                .unwrap_err()
                .code,
            ErrorCode::PairingDenied
        );
        for directory in [None, Some("child".into()), Some("sibling".into())] {
            assert!(matches!(
                service.authenticate(pair(&token, directory)).await,
                Err(WireError {
                    code: ErrorCode::PairingDenied,
                    ..
                })
            ));
        }
        assert!(!sibling.join(".microcrab").exists());
    }
    #[tokio::test]
    async fn static_token_selects_child_but_wrong_token_or_private_root_cannot_create_state() {
        let dir = tempfile::tempdir().unwrap();
        let child = dir.path().join("child");
        std::fs::create_dir(&child).unwrap();
        let (service, _) =
            BridgeService::open(dir.path(), &[], true, Some("static".into())).unwrap();
        assert!(
            service
                .authenticate(pair("wrong", Some(child.to_string_lossy().into())))
                .await
                .is_err()
        );
        assert!(!child.join(".microcrab").exists());
        service.authenticate(pair("static", None)).await.unwrap();
        service
            .authenticate(pair("static", Some(child.to_string_lossy().into())))
            .await
            .unwrap();
        assert!(matches!(
            service
                .authenticate(pair("static", Some(".microcrab".into())))
                .await,
            Err(WireError {
                code: ErrorCode::WorkspaceDenied,
                ..
            })
        ));
        let viewer = &service.default.host;
        use microcrab_host_api::Host;
        assert!(
            !viewer
                .read_file(
                    "child/.microcrab/host-bridge/identity.json".into(),
                    4096,
                    tokio_util::sync::CancellationToken::new()
                )
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn expand_tilde_handles_home_subpaths_and_leaves_other_inputs_alone() {
        use std::ffi::OsStr;

        let home = OsStr::new("/vol1/kyle");
        assert_eq!(
            expand_tilde_with_home("~", Some(home)),
            Some(PathBuf::from("/vol1/kyle"))
        );
        assert_eq!(
            expand_tilde_with_home("~/sub/dir", Some(home)),
            Some(PathBuf::from("/vol1/kyle").join("sub/dir"))
        );
        assert_eq!(expand_tilde_with_home("~other", Some(home)), None);
        assert_eq!(expand_tilde_with_home("/abs/path", Some(home)), None);
        assert_eq!(expand_tilde_with_home("rel/path", Some(home)), None);
        assert_eq!(expand_tilde_with_home("~", None), None);
        assert_eq!(expand_tilde_with_home("~", Some(OsStr::new(""))), None);

        if let Some(env_home) = current_home_dir() {
            assert_eq!(expand_tilde_path("~"), Some(PathBuf::from(&env_home)));
            assert_eq!(
                expand_tilde_path("~/project"),
                Some(PathBuf::from(env_home).join("project"))
            );
        }
    }
}
