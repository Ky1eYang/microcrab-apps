//! One isolated workspace; BridgeService owns device-level directory selection.
#[cfg(feature = "grpc")]
pub mod daemon;
mod diagnostics;
mod execution;
#[cfg(feature = "grpc")]
mod grpc;
mod handles;
#[cfg(feature = "ws")]
mod outbound;
mod policy;
mod processes;
pub use policy::BridgePolicy;
mod receipts;
mod service;
mod session;
#[cfg(feature = "ws")]
mod socket;
#[cfg(feature = "test-support")]
pub mod test_support;
pub use service::BridgeService;
#[cfg(test)]
mod tests;
mod transfers;
mod web_io;
use microcrab_host_api::{Host, HostAPI};
use microcrab_host_native::NativeHost;
use microcrab_host_protocol::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use uuid::Uuid;

pub struct Bridge {
    pub descriptor: HostDescriptor,
    pub(crate) host: NativeHost,
    pub(crate) policy: BridgePolicy,
    #[cfg(test)]
    pub(crate) state_dir: PathBuf,
    #[cfg(feature = "test-support")]
    pub(crate) test_effect_counter:
        tokio::sync::Mutex<Option<std::sync::Arc<std::sync::atomic::AtomicUsize>>>,
    pub(crate) authority: Mutex<Authority>,
    /// Active receipt ownership. The value marks raw reads, which consume pipe
    /// bytes without excluding unrelated workspace effects while still active.
    pub(crate) executing: std::sync::Mutex<HashMap<String, bool>>,
    /// Serial effect admission keeps durable mutation receipts ordered.
    pub(crate) admission: Mutex<()>,
    /// Orders result declarations/chunks only, never execution.
    pub(crate) egress: Mutex<()>,
    /// One owner orders O(1) log/WAL publication; effect dispatch releases this lock.
    pub(crate) receipts: Arc<Mutex<receipts::ReceiptStore>>,
    pub(crate) processes: Arc<processes::Processes>,
    pub(crate) handles: handles::LeaseHandles,
    file_read_slots: Arc<tokio::sync::Semaphore>,
    _workspace_lock: std::fs::File,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum PairingMode {
    Tokenless,
    Generated,
    Custom,
}
impl PairingMode {
    fn configure(require_token: bool, custom_token: Option<String>) -> (Self, Option<String>) {
        match (require_token, custom_token) {
            (false, _) => (Self::Tokenless, None),
            (true, None) => (Self::Generated, Some(Uuid::new_v4().to_string())),
            (true, Some(token)) => (Self::Custom, Some(token)),
        }
    }

    fn requires_token(self) -> bool {
        self != Self::Tokenless
    }

    fn consume(self, token: &mut Option<String>) {
        if self == Self::Generated {
            *token = None;
        }
    }
}

pub(crate) struct Authority {
    token: Option<String>,
    pairing_mode: PairingMode,
    credential: Option<String>,
    /// Current capability/lease ownership only; backend owns durable registration.
    scope: Option<BindingScope>,
    /// Host selected by this credential, including explicitly pinned legacy IDs.
    bound_host_id: Option<String>,
    generation: u64,
    lease_deadline: Instant,
    /// Replacing a native lease immediately fences its Control stream.
    lease_stop: tokio_util::sync::CancellationToken,
    /// Replacing or retiring a native lease interrupts its private streams.
    #[cfg(feature = "grpc")]
    private_file_stop: tokio_util::sync::CancellationToken,
    credential_deadline: Instant,
}
#[derive(Serialize, Deserialize)]
struct Identity {
    host_id: String,
    workspace_id: String,
    canonical_root: PathBuf,
}
impl Bridge {
    pub fn open(
        root: &Path,
    ) -> Result<(Arc<Self>, String), Box<dyn std::error::Error + Send + Sync>> {
        let (bridge, token) = Self::open_with_options(root, true, None)?;
        Ok((bridge, token.unwrap_or_default()))
    }
    pub fn open_with_options(
        root: &Path,
        require_token: bool,
        custom_token: Option<String>,
    ) -> Result<(Arc<Self>, Option<String>), Box<dyn std::error::Error + Send + Sync>> {
        Self::open_with_policy(root, require_token, custom_token, BridgePolicy::default())
    }
    pub fn open_with_policy(
        root: &Path,
        require_token: bool,
        custom_token: Option<String>,
        policy: BridgePolicy,
    ) -> Result<(Arc<Self>, Option<String>), Box<dyn std::error::Error + Send + Sync>> {
        let (pairing_mode, token) = PairingMode::configure(require_token, custom_token);
        let bridge = Self::open_with_pairing(root, pairing_mode, token.clone(), policy)?;
        Ok((bridge, token))
    }
    fn open_with_pairing(
        root: &Path,
        pairing_mode: PairingMode,
        token: Option<String>,
        policy: BridgePolicy,
    ) -> Result<Arc<Self>, Box<dyn std::error::Error + Send + Sync>> {
        let root = std::fs::canonicalize(root)?;
        let state_dir = root.join(".microcrab").join("host-bridge");
        use microcrab_app_bootstrap::fs::is_symlink_or_reparse;
        // Refuse symlink/reparse private storage rather than redirect credentials/receipts.
        for path in [root.join(".microcrab"), state_dir.clone()] {
            if path.exists() && is_symlink_or_reparse(&std::fs::symlink_metadata(&path)?) {
                return Err("bridge private storage must not be a link".into());
            }
            std::fs::create_dir_all(&path)?;
        }
        let lock_path = state_dir.join("instance.lock");
        if lock_path.exists() && is_symlink_or_reparse(&std::fs::symlink_metadata(&lock_path)?) {
            return Err("bridge lock must not be a link".into());
        }
        let workspace_lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        workspace_lock
            .try_lock()
            .map_err(|_| "another bridge already owns this workspace")?;
        let identity_path = state_dir.join("identity.json");
        if identity_path.exists() && is_symlink_or_reparse(&std::fs::symlink_metadata(&identity_path)?) {
            return Err("bridge identity must not be a link".into());
        }
        let identity: Identity = if identity_path.exists() {
            let identity: Identity = serde_json::from_slice(&std::fs::read(&identity_path)?)?;
            if identity.canonical_root != root {
                return Err("durable workspace identity belongs to another root".into());
            }
            identity
        } else {
            let identity = Identity {
                host_id: service::device_id()?,
                workspace_id: Uuid::new_v4().to_string(),
                canonical_root: root.clone(),
            };
            receipts::create_durable(&identity_path, &serde_json::to_vec(&identity)?)?;
            identity
        };
        policy.resource_limits
            .validate()
            .map_err(|reason| format!("invalid resource limits: {reason}"))?;
        let host = NativeHost::new(&root, policy.resource_limits.clone())
            .or_else(|_| NativeHost::new_filesystem(&root, policy.resource_limits.clone()))?;
        host.set_net_policy(policy.net_policy())?;
        let mut tool_capabilities: Vec<String> = host
            .tool_capabilities()
            .into_iter()
            .filter(|name| {
                matches!(
                    name.as_str(),
                    "read"
                        | "write"
                        | "glob"
                        | "grep"
                        | "shell"
                        | "process"
                        | "read_file"
                        | "file_mutation"
                        | "cache_point"
                )
            })
            .collect();
        // The file facade does not advertise independent execution owner ports.
        // Derive these gates from the actual native primitives available here.
        for (operation, capability) in [("process.spawn", "process"), ("shell.launch", "shell")] {
            if host.capabilities().supports(operation)
                && !tool_capabilities.iter().any(|name| name == capability)
            {
                tool_capabilities.push(capability.into());
            }
        }
        tool_capabilities.retain(|name| policy.capability(name));
        let mut info = host.info()?;
        info.capabilities = tool_capabilities.clone();
        let mut descriptor = HostDescriptor {
            protocol_version: PROTOCOL_VERSION,
            host_id: service::device_id()?,
            workspace_id: identity.workspace_id,
            bridge_instance_id: Uuid::new_v4().to_string(),
            workspace_root: root
                .to_str()
                .ok_or("workspace root must be Unicode")?
                .into(),
            platform: std::env::consts::OS.into(),
            info,
            tool_capabilities,
            supported_primitives: host
                .capabilities()
                .supported_operations
                .iter()
                .filter(|name| {
                    matches!(
                        name.as_str(),
                        "file_mutation"
                            | "filesystem.stat"
                            | "filesystem.list"
                            | "filesystem.open"
                            | "filesystem.read"
                            | "filesystem.write"
                            | "filesystem.fsync"
                            | "filesystem.close"
                            | "filesystem.mkdir"
                            | "filesystem.rename"
                            | "filesystem.remove"
                            | "filesystem.create-temp"
                            | "filesystem.atomic-write"
                            | "net.resolve"
                            | "net.connect-tcp"
                            | "net.listen-tcp"
                            | "net.accept"
                            | "net.read"
                            | "net.write"
                            | "net.close-socket"
                            | "net.close-listener"
                            | "net.bind-udp"
                            | "net.send-to"
                            | "net.recv-from"
                            | "net.close-udp"
                            | "process.spawn"
                            | "process.status"
                            | "process.pid"
                            | "process.wait"
                            | "process.watch"
                            | "process.signal"
                            | "process.kill-tree"
                            | "process.stdout"
                            | "process.stderr"
                            | "process.write-stdin"
                            | "process.close-stdin"
                            | "process.resize-pty"
                            | "process.release"
                            | "shell.launch"
                            | "shell.capture-status"
                            | "shell.read"
                            | "shell.drain"
                            | "shell.write"
                    )
                })
                .filter(|name| policy.capability(name))
                .cloned()
                .collect(),
            descriptor_digest: String::new(),
        };
        descriptor.descriptor_digest = descriptor_fingerprint(&descriptor)?;
        let receipts = receipts::ReceiptStore::open(&state_dir, &descriptor.workspace_id)?;
        // Backend owns Project -> Host/workspace registration. Older releases
        // persisted binding.json and binding-host.json here; leave those files
        // untouched, but never treat their stale Project IDs as authorization.
        Ok(Arc::new(Self {
            descriptor,
            host,
            policy,
            #[cfg(test)]
            state_dir,
            #[cfg(feature = "test-support")]
            test_effect_counter: tokio::sync::Mutex::new(None),
            authority: Mutex::new(Authority {
                token,
                pairing_mode,
                credential: None,
                scope: None,
                bound_host_id: None,
                generation: 0,
                lease_deadline: Instant::now(),
                lease_stop: tokio_util::sync::CancellationToken::new(),
                #[cfg(feature = "grpc")]
                private_file_stop: tokio_util::sync::CancellationToken::new(),
                credential_deadline: Instant::now() + Duration::from_secs(43200),
            }),
            executing: std::sync::Mutex::new(HashMap::new()),
            admission: Mutex::new(()),
            egress: Mutex::new(()),
            receipts: Arc::new(Mutex::new(receipts)),
            processes: Arc::new(processes::Processes::default()),
            handles: handles::LeaseHandles::default(),
            file_read_slots: Arc::new(tokio::sync::Semaphore::new(MAX_PENDING_REQUESTS)),
            _workspace_lock: workspace_lock,
        }))
    }
    pub async fn authenticate(&self, frame: HostFrame) -> Result<HostFrame, WireError> {
        self.authenticate_mode(frame, None).await
    }
    fn authorize(auth: &Authority, frame: &HostFrame) -> Result<(), WireError> {
        let scope = match frame {
            HostFrame::Pair { scope, .. } | HostFrame::Resume { scope, .. } => scope,
            _ => return Err(WireError::new(ErrorCode::PairingDenied, "pairing required")),
        };
        if !scope.valid() || !scope.is_project() {
            return Err(WireError::new(
                ErrorCode::InvalidRequest,
                "invalid binding scope",
            ));
        }
        match frame {
            HostFrame::Pair { token, .. }
                if auth.pairing_mode.requires_token() && auth.token.as_ref() != Some(token) =>
            {
                return Err(WireError::new(ErrorCode::PairingDenied, "pairing denied"));
            }
            HostFrame::Resume {
                credential, scope, expected_idle_instance, ..
            } if (auth.pairing_mode.requires_token() || expected_idle_instance.is_some())
                && (auth.credential.as_ref() != Some(credential)
                    || auth.scope.as_ref() != Some(scope)
                    || Instant::now() >= auth.credential_deadline) =>
            {
                return Err(WireError::new(ErrorCode::PairingDenied, "resume rejected"));
            }
            _ => (),
        }
        Ok(())
    }
    pub(crate) async fn check_authorization(&self, frame: &HostFrame) -> Result<(), WireError> {
        Self::authorize(&*self.authority.lock().await, frame)
    }
    // The authority lock spans capability validation, effective identity selection,
    // conditional admission and mutation. Inspection never mutates authority.
    pub(crate) async fn authenticate_mode(
        &self,
        frame: HostFrame,
        inspection: Option<String>,
    ) -> Result<HostFrame, WireError> {
        let mut auth = self.authority.lock().await;
        Self::authorize(&auth, &frame)?;
        if let HostFrame::Resume { expected_idle_instance: Some(instance), .. } = &frame {
            if *instance != self.descriptor.bridge_instance_id {
                return Err(WireError::new(ErrorCode::BindingMismatch, "Original workspace instance changed"));
            }
            if Instant::now() < auth.lease_deadline && !auth.lease_stop.is_cancelled() {
                return Err(WireError::new(ErrorCode::Conflict, "Workspace controller is still connected"));
            }
        }
        let (expected_host, expected_workspace, expected_digest, expected_root) = match &frame {
            HostFrame::Pair {
                expected_host_id,
                expected_workspace_id,
                expected_descriptor_digest,
                expected_workspace_root,
                ..
            }
            | HostFrame::Resume {
                expected_host_id,
                expected_workspace_id,
                expected_descriptor_digest,
                expected_workspace_root,
                ..
            } => (
                expected_host_id.as_deref(),
                expected_workspace_id.as_deref(),
                expected_descriptor_digest.as_deref(),
                expected_workspace_root.as_deref(),
            ),
            _ => return Err(WireError::new(ErrorCode::PairingDenied, "pairing required")),
        };
        let mut descriptor = self.descriptor.clone();
        if let Some(host) = expected_host
            && host != descriptor.host_id
        {
            return Err(WireError::new(
                ErrorCode::BindingMismatch,
                "Host identity mismatch",
            ));
        }
        if expected_workspace.is_some_and(|id| id != descriptor.workspace_id) {
            return Err(WireError::new(
                ErrorCode::BindingMismatch,
                "workspace identity mismatch",
            ));
        }
        if matches!(&frame, HostFrame::Resume { .. })
            && let Some(bound_host) = &auth.bound_host_id
        {
            if expected_host.is_some_and(|expected| expected != bound_host) {
                return Err(WireError::new(
                    ErrorCode::BindingMismatch,
                    "bound Host identity mismatch",
                ));
            }
            descriptor.host_id = bound_host.clone();
        }
        descriptor.descriptor_digest = descriptor_fingerprint(&descriptor)?;
        if expected_digest.is_some_and(|digest| digest != descriptor.descriptor_digest)
            || expected_root.is_some_and(|root| root != descriptor.workspace_root)
        {
            return Err(WireError::new(
                ErrorCode::BindingMismatch,
                "inspected Host descriptor or workspace changed",
            ));
        }
        if let Some(request_id) = inspection {
            return Ok(HostFrame::Inspected {
                request_id,
                result: Ok(descriptor),
            });
        }
        let generation = auth
            .generation
            .checked_add(1)
            .ok_or_else(|| WireError::new(ErrorCode::Limit, "lease generations exhausted"))?;
        match frame {
            HostFrame::Pair { scope, .. } => {
                auth.pairing_mode.consume(&mut auth.token);
                auth.credential = Some(Uuid::new_v4().to_string());
                auth.credential_deadline = Instant::now() + Duration::from_secs(43200);
                auth.scope = Some(scope);
                auth.bound_host_id = Some(descriptor.host_id.clone());
            }
            HostFrame::Resume {
                credential, scope, expected_idle_instance, ..
            } => {
                if !auth.pairing_mode.requires_token() && expected_idle_instance.is_none() {
                    auth.credential = Some(credential);
                    auth.scope = Some(scope);
                    auth.bound_host_id = Some(descriptor.host_id.clone());
                    auth.credential_deadline = Instant::now() + Duration::from_secs(43200);
                }
            }
            _ => return Err(WireError::new(ErrorCode::PairingDenied, "pairing required")),
        }
        #[cfg(feature = "grpc")]
        {
            auth.private_file_stop.cancel();
            auth.private_file_stop = tokio_util::sync::CancellationToken::new();
        }
        auth.lease_stop.cancel();
        auth.lease_stop = tokio_util::sync::CancellationToken::new();
        auth.generation = generation;
        auth.lease_deadline = Instant::now() + Duration::from_secs(15);
        let credential = auth
            .credential
            .clone()
            .ok_or_else(|| WireError::new(ErrorCode::Denied, "missing credential"))?;
        drop(auth);
        if generation > 1 {
            let previous = (generation - 1).to_string();
            self.release_controller_processes(&previous).await;
            self.handles.release_generation(&self.host, &previous).await;
        }
        Ok(HostFrame::Hello {
            descriptor,
            credential,
            lease_generation: generation.to_string(),
        })
    }
    pub(crate) async fn check_lease(&self, generation: &str) -> Result<BindingScope, WireError> {
        self.authority.lock().await.check_lease(generation).cloned()
    }
    #[cfg(feature = "ws")]
    pub async fn serve(
        self: Arc<Self>,
        listener: tokio::net::TcpListener,
        allowed_origin: String,
    ) -> Result<(), std::io::Error> {
        BridgeService::single(self)
            .serve(listener, allowed_origin)
            .await
    }
}

impl Authority {
    fn check_lease(&self, generation: &str) -> Result<&BindingScope, WireError> {
        if generation != self.generation.to_string()
            || Instant::now() >= self.lease_deadline
            || Instant::now() >= self.credential_deadline
        {
            return Err(WireError::new(
                ErrorCode::LeaseExpired,
                "controller lease expired or superseded",
            ));
        }
        self.scope
            .as_ref()
            .ok_or_else(|| WireError::new(ErrorCode::Denied, "no binding"))
    }
}
fn read_identity(
    path: &Path,
    root: &Path,
) -> Result<Identity, Box<dyn std::error::Error + Send + Sync>> {
    use microcrab_app_bootstrap::fs::is_symlink_or_reparse;
    for private in [root.join(".microcrab"), root.join(".microcrab/host-bridge")] {
        if is_symlink_or_reparse(&std::fs::symlink_metadata(private)?) {
            return Err("bridge private storage must not be a link".into());
        }
    }
    if is_symlink_or_reparse(&std::fs::symlink_metadata(path)?) {
        return Err("bridge identity must not be a link".into());
    }
    let identity: Identity = serde_json::from_slice(&std::fs::read(path)?)?;
    if identity.canonical_root != root {
        return Err("durable workspace identity belongs to another root".into());
    }
    Ok(identity)
}
