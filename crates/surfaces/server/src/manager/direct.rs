//! Native Host carriers share protobuf frames. Outbound WSS leaves the browser
//! after authenticated bootstrap; gRPC dials a reachable Bridge. Explicit browser
//! relay retains its socket lifetime. Project gates serialize publication only;
//! IO never holds the route registry gate. Pairing capabilities stay private.
mod credentials;
mod diagnostics;
pub(crate) mod outbound;
mod preflight;
pub(crate) mod ssh;
pub(super) use diagnostics::Correlation;
use diagnostics::StopReason;
use tracing::{Instrument, instrument::WithSubscriber};
#[cfg(feature = "grpc")]
mod grpc;
use super::{
    Manager,
    bindings::{self, ProjectCarrierMode},
};
use crate::auth::Principal;
use microcrab_host_protocol::{
    BindingScope, FILE_READ_V1, HostDescriptor, HostFrame, MAX_FRAME_BYTES, NativeControlFeatures,
    WebTransportFeatures, decode_frame, encode_frame,
};
use microcrab_host_proxy::NativeFileReadRoute;
use microcrab_protocol::application::WireError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(super) struct Hosts {
    entries: Mutex<HashMap<String, Arc<AsyncMutex<Connection>>>>,
    persistence: AsyncMutex<()>,
    outbound: outbound::Attempts,
    #[expect(
        clippy::type_complexity,
        reason = "Owner and workspace identities jointly scope the existing weak admission registry"
    )]
    workspace_admission: Mutex<HashMap<(String, String), std::sync::Weak<AsyncMutex<()>>>>,
}
#[cfg(feature = "ssh")]
struct SshDaemonMeta {
    remote_binary: String,
    state_dir: String,
    is_windows: bool,
}

#[derive(Default)]
struct Connection {
    pending_outbound: Option<uuid::Uuid>,
    stop: Option<CancellationToken>,
    worker: Option<tokio::task::JoinHandle<()>>,
    detach: Option<(mpsc::Sender<HostFrame>, String)>,
    relay: Option<RelayIdentity>,
    #[cfg(feature = "ssh")]
    ssh_session: Option<microcrab_host_ssh::SshSession>,
    #[cfg(feature = "ssh")]
    ssh_daemon: Option<SshDaemonMeta>,
    // Last authenticated witness survives worker retirement for diagnostics only.
    diagnostics: Option<Correlation>,
}
struct RelayIdentity {
    app_socket: String,
    id: uuid::Uuid,
    generation: u64,
}
impl Drop for Connection {
    fn drop(&mut self) {
        if let Some(stop) = &self.stop {
            stop.cancel();
        }
    }
}
/// One browser relay intake. Binary frames are copied into `sender` only while
/// this id is still installed, so a replacement relay cannot clear the new pipe.
pub(crate) struct RelayBytes {
    pub id: uuid::Uuid,
    pub sender: mpsc::Sender<Vec<u8>>,
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Credential {
    owner: String,
    url: String,
    directory: Option<String>,
    credential: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ssh: Option<ssh::SshSavedProfile>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Connect {
    pub project_id: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub directory: Option<String>,
    /// An automatic resume observes a vacant route, never replaces a live one.
    #[serde(default)]
    pub only_if_unattached: bool,
    #[serde(default)]
    pub ssh: Option<ssh::SshConnectParams>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Disconnect {
    pub project_id: String,
    #[serde(default)]
    pub revoke: bool,
    #[serde(default)]
    pub relay_release: Option<RelayRelease>,
}
/// Conditional cleanup targets one authenticated relay publication. This is
/// separate from diagnostic metadata and cannot authorize Project access.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RelayRelease {
    pub relay_id: uuid::Uuid,
    pub relay_generation: String,
}
pub(crate) fn route_observation_changed() -> WireError {
    WireError::new(
        "host_route_observation_changed",
        "A Host route is already connected; refresh Project Host state before taking another action",
    )
}
fn failure(message: impl Into<String>) -> WireError {
    WireError::new("host_transport_unavailable", message)
}
/// Carrier loops only fail. Naming the success type keeps those `Err` branches inferable.
fn carrier_stop(message: &'static str) -> Result<(), &'static str> {
    Err(message)
}
enum Carrier {
    /// Browser opens this loopback bridge. The server does not dial it.
    Relay(String),
    /// Server dials this reachable bridge.
    Grpc(String),
    /// Server dials a detached remote daemon over ProxySSH exec stdio.
    Ssh(String, Box<ssh::SshConnectParams>),
}
fn classify_connect(params: &Connect) -> Result<Carrier, WireError> {
    if params.ssh.is_some() || params.url.trim().starts_with("ssh://") {
        let (canonical, ssh_params) =
            ssh::parse_ssh_url_into_params(&params.url, params.ssh.clone())?;
        return Ok(Carrier::Ssh(canonical, Box::new(ssh_params)));
    }
    classify(&params.url)
}
fn classify(value: &str) -> Result<Carrier, WireError> {
    let mut url = url::Url::parse(value)
        .map_err(|error| failure(format!("Host address is not a URL: {error}")))?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(failure(
            "Host address cannot include credentials, a query, or a fragment",
        ));
    }
    let host = url.host_str().unwrap_or("").trim_matches(['[', ']']);
    let loopback = host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    match url.scheme() {
        "ws" | "wss" => {
            if !loopback {
                return Err(failure(
                    "Host WebSocket relay requires a loopback address because the bridge socket stays local to the client",
                ));
            }
            if url.path() == "/" {
                url.set_path("/host");
            }
            if url.path() != "/host" {
                return Err(failure("Host WebSocket relay path must be /host"));
            }
            Ok(Carrier::Relay(url.into()))
        }
        "http" | "https" => {
            if url.path() != "/" && !url.path().is_empty() {
                return Err(failure("gRPC host address cannot include a path"));
            }
            url.set_path("");
            let dial = url.as_str().trim_end_matches('/').to_owned();
            Ok(Carrier::Grpc(dial))
        }
        "ssh" => {
            let (canonical, ssh_params) = ssh::parse_ssh_url_into_params(value, None)?;
            Ok(Carrier::Ssh(canonical, Box::new(ssh_params)))
        }
        _ => Err(failure(
            "Host address must be a ws:// relay URL, http:// gRPC URL, or ssh:// target",
        )),
    }
}
impl Hosts {
    // Two canonical identity keys preserve the existing workspace-ID OR root rule.
    // Weak entries are reclaimed on the next admission; no carrier is shared.
    async fn admit_workspace(
        &self,
        owner: &str,
        descriptor: &HostDescriptor,
    ) -> Vec<tokio::sync::OwnedMutexGuard<()>> {
        let mut keys = vec![
            (
                owner.to_owned(),
                format!("{}:id:{}", descriptor.host_id, descriptor.workspace_id),
            ),
            (
                owner.to_owned(),
                format!("{}:root:{}", descriptor.host_id, descriptor.workspace_root),
            ),
        ];
        keys.sort();
        let gates = {
            let mut entries = self
                .workspace_admission
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            entries.retain(|_, gate| gate.strong_count() > 0);
            keys.into_iter()
                .map(|key| {
                    if let Some(gate) = entries.get(&key).and_then(std::sync::Weak::upgrade) {
                        gate
                    } else {
                        let gate = Arc::new(AsyncMutex::new(()));
                        entries.insert(key, Arc::downgrade(&gate));
                        gate
                    }
                })
                .collect::<Vec<_>>()
        };
        let mut guards = Vec::with_capacity(gates.len());
        for gate in gates {
            guards.push(gate.lock_owned().await);
        }
        guards
    }
    fn entry(&self, project: &str) -> Arc<AsyncMutex<Connection>> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(project.into())
            .or_default()
            .clone()
    }
}
fn server_origin(redirect_uri: &str) -> Result<String, WireError> {
    Ok(url::Url::parse(redirect_uri)
        .map_err(|_| failure("Server authentication redirect URI has no valid origin"))?
        .origin()
        .ascii_serialization())
}
struct AcceptedHello {
    descriptor: HostDescriptor,
    credential: String,
    lease_generation: String,
    private_files: Option<Arc<dyn microcrab_host_proxy::PrivateFileReader>>,
    glob_ignore: bool,
    glob_paths: bool,
    web_transport: Option<bindings::WebTransportProof>,
    file_read_scope: Option<BindingScope>,
}
fn accept_hello(
    (hello, acknowledgment): (HostFrame, NativeControlFeatures),
    pin: Option<&microcrab_storage::execution::ProjectBinding>,
    inspected: &HostDescriptor,
    handshake: &HostFrame,
    offer: NativeControlFeatures,
) -> Result<AcceptedHello, WireError> {
    if let HostFrame::HandshakeRejected { error } = hello {
        return Err(preflight::rejection(
            error,
            matches!(handshake, HostFrame::Resume { .. }),
        ));
    }
    let HostFrame::Hello {
        descriptor,
        credential,
        lease_generation,
    } = hello
    else {
        return Err(failure("Native Host must return authenticated Hello"));
    };
    preflight::validate_hello(&descriptor, pin, inspected)?;
    let web_transport = preflight::web_transport_proof(
        handshake,
        offer.web_transport,
        acknowledgment.web_transport,
        inspected,
        &descriptor,
        &credential,
    );
    let file_read_scope = preflight::file_read_scope(
        handshake,
        offer.file_read_version,
        acknowledgment.file_read_version,
        inspected,
        &descriptor,
        &credential,
    );
    Ok(AcceptedHello {
        descriptor,
        credential,
        lease_generation,
        private_files: None,
        glob_ignore: false,
        glob_paths: false,
        web_transport,
        file_read_scope,
    })
}
async fn retire_connection(connection: &mut Connection) {
    connection.relay = None;
    connection.detach = None;
    if let Some(stop) = connection.stop.take() {
        stop.cancel();
    }
    if let Some(worker) = connection.worker.take()
        && let Err(error) = worker.await
    {
        let error_code = if error.is_cancelled() {
            "worker_cancelled"
        } else {
            "worker_panicked"
        };
        tracing::warn!(
            error_code,
            "Native Host worker could not complete retirement"
        );
        if let Some(diagnostics) = &connection.diagnostics {
            diagnostics.stopped(StopReason::StopCancelled, error_code);
        }
    }
    #[cfg(feature = "ssh")]
    {
        connection.ssh_daemon = None;
        if let Some(ssh_session) = connection.ssh_session.take() {
            ssh_session.close().await;
        }
    }
}
struct RelayGuard<'a> {
    relay: &'a Mutex<Option<RelayBytes>>,
    id: uuid::Uuid,
    armed: bool,
}
impl RelayGuard<'_> {
    fn disarm(&mut self) {
        self.armed = false;
    }
}
impl Drop for RelayGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            clear_relay(self.relay, self.id);
        }
    }
}
fn clear_relay(relay: &Mutex<Option<RelayBytes>>, id: uuid::Uuid) {
    if let Ok(mut guard) = relay.lock()
        && guard.as_ref().is_some_and(|item| item.id == id)
    {
        *guard = None;
    }
}
#[expect(
    clippy::too_many_arguments,
    reason = "The relay worker retains explicit authenticated route identities and independent carrier ownership ports"
)]
fn spawn_relay_worker(
    outbound_bytes: mpsc::Sender<Vec<u8>>,
    mut inbound_bytes: mpsc::Receiver<Vec<u8>>,
    mut outgoing: mpsc::Receiver<HostFrame>,
    stop: CancellationToken,
    weak: std::sync::Weak<super::Manager>,
    owner: String,
    project: String,
    socket_id: String,
    generation: u64,
    relay: Arc<Mutex<Option<RelayBytes>>>,
    relay_id: uuid::Uuid,
    diagnostics: Correlation,
) -> tokio::task::JoinHandle<()> {
    let parent = tracing::Span::current();
    let stop_guard = stop.clone().drop_guard();
    tokio::spawn(async move {
        let _stop_guard = stop_guard;
        let writer = async {
            while let Some(frame) = outgoing.recv().await {
                let bytes = match encode_frame(&frame) {
                    Ok(bytes) if bytes.len() <= MAX_FRAME_BYTES => bytes,
                    Ok(_) => {
                        return carrier_stop(
                            "Outgoing Host relay frame exceeds the protocol byte limit",
                        );
                    }
                    Err(_) => {
                        tracing::warn!(error_code = "frame_encode_failed", "Cannot encode Host relay frame");
                        return carrier_stop("Cannot encode outgoing Host relay frame");
                    }
                };
                tokio::time::timeout(Duration::from_secs(10), outbound_bytes.send(bytes))
                    .await
                    .map_err(|_| "Host relay socket send exceeded 10 seconds")?
                    .map_err(|_| "Host relay socket send failed")?;
            }
            carrier_stop("Host relay outgoing route closed")
        };
        let reader = async {
            while let Some(bytes) = inbound_bytes.recv().await {
                let frame = decode_frame(&bytes)
                    .map_err(|_| "Host relay frame does not match the protocol schema")?;
                if !bindings::is_native_reply(&frame) {
                    return carrier_stop(
                        "Host relay sent a controller request instead of a response",
                    );
                }
                let Some(manager) = weak.upgrade() else {
                    return carrier_stop("Server native Host owner closed");
                };
                let routes = manager.routes.lock().await;
                if let Some(route) = routes.get(&project).filter(|route| {
                    route.socket == socket_id
                        && route.generation == generation
                        && route.owner == owner
                }) {
                    route.remote.receive(generation, frame).map_err(
                        |_| "Host relay reply correlation, receipt or transfer validation failed",
                    )?;
                }
            }
            carrier_stop("Host relay transport reached end of stream")
        };
        let health = async {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            loop {
                tick.tick().await;
                let Some(manager) = weak.upgrade() else {
                    return;
                };
                let routes = manager.routes.lock().await;
                match routes.get(&project) {
                    Some(route) if route.socket == socket_id && route.generation == generation => {
                        if !route.remote.is_connected() {
                            return;
                        }
                    }
                    Some(route) if route.generation > generation => return,
                    _ => continue,
                }
            }
        };
        let (stop_reason, reason) = tokio::select! {
            biased;
            _ = stop.cancelled() => (StopReason::StopCancelled, Some("Native Host carrier was stopped")),
            result = writer => (StopReason::WriterErr, result.err()),
            result = reader => {
                let reason = result.err();
                let stopped = if reason == Some("Host relay transport reached end of stream") {
                    StopReason::ReaderEof
                } else {
                    StopReason::ReaderErr
                };
                (stopped, reason)
            },
            _ = health => (StopReason::HealthUnhealthy, None),
        };
        stop.cancel();
        diagnostics.stopped(stop_reason, reason.unwrap_or("Host route is no longer healthy"));
        clear_relay(&relay, relay_id);
        if let Some(manager) = weak.upgrade() {
            if let Some(reason) = reason {
                manager
                    .detach_socket_with_cause(
                        &socket_id,
                        Some(&project),
                        microcrab_host_protocol::ErrorCode::Disconnected,
                        reason,
                    )
                    .await;
            } else {
                let current = manager
                    .routes
                    .lock()
                    .await
                    .get(&project)
                    .is_some_and(|route| {
                        route.socket == socket_id && route.generation == generation
                    });
                if current {
                    manager.suspend_project(&project).await;
                }
            }
        }
    }.instrument(parent).with_current_subscriber())
}

impl Manager {
    /// The Project's direct_hosts entry is held from this check through Pair
    /// and publication by every automatic carrier. Outbound repeats the check
    /// when its later authenticated socket reacquires that entry.
    async fn require_unattached_route(
        &self,
        principal: &Principal,
        params: &Connect,
    ) -> Result<(), WireError> {
        if !params.only_if_unattached {
            return Ok(());
        }
        if params.token.as_ref().is_some_and(|token| !token.is_empty()) {
            return Err(WireError::new(
                "invalid_request",
                "Automatic Host resume cannot pair",
            ));
        }
        if self.embedded
            || self
                .routes
                .lock()
                .await
                .get(&params.project_id)
                .is_some_and(|route| route.owner == principal.owner && route.remote.is_connected())
        {
            return Err(route_observation_changed());
        }
        Ok(())
    }

    pub(crate) async fn connect_direct_host(
        &self,
        principal: &Principal,
        params: Connect,
    ) -> Result<Value, WireError> {
        self.editable_project(&principal.owner, &params.project_id)
            .await?;
        let entry = self.direct_hosts.entry(&params.project_id);
        let mut connection = entry.lock().await;
        self.connect_direct_host_locked(principal, params, &mut connection, false)
            .await
    }
    async fn connect_direct_host_locked(
        &self,
        principal: &Principal,
        params: Connect,
        connection: &mut Connection,
        force: bool,
    ) -> Result<Value, WireError> {
        let carrier = classify_connect(&params)?;
        self.require_unattached_route(principal, &params).await?;
        connection.pending_outbound = None;
        match carrier {
            Carrier::Relay(_) => Err(failure(
                "Host WebSocket is a client relay. Open the bridge from this browser and attach it with host.relay_attach; the server does not dial that address.",
            )),
            Carrier::Grpc(url) => {
                #[cfg(feature = "grpc")]
                {
                    self.connect_grpc_locked(principal, params, url, connection, force)
                        .await
                }
                #[cfg(not(feature = "grpc"))]
                {
                    let _ = (principal, params, url, connection, force);
                    Err(failure(
                        "This server build does not include the gRPC host carrier",
                    ))
                }
            }
            Carrier::Ssh(canonical_url, ssh_params) => {
                #[cfg(feature = "ssh")]
                {
                    self.connect_ssh_locked(
                        principal,
                        params,
                        canonical_url,
                        *ssh_params,
                        connection,
                        force,
                    )
                    .await
                }
                #[cfg(not(feature = "ssh"))]
                {
                    let _ = (principal, params, canonical_url, ssh_params, connection, force);
                    Err(failure(
                        "This server build does not include the SSH host carrier",
                    ))
                }
            }
        }
    }
    #[cfg(feature = "grpc")]
    async fn negotiate_grpc_channel(
        &self,
        principal: &Principal,
        params: &Connect,
        channel: tonic::transport::Channel,
        origin: &str,
        mut handshake: HostFrame,
        pin: Option<&microcrab_storage::execution::ProjectBinding>,
    ) -> Result<
        Result<
            (
                Vec<tokio::sync::OwnedMutexGuard<()>>,
                grpc::Link,
                AcceptedHello,
            ),
            Value,
        >,
        WireError,
    > {
        let (request_id, inspect) = preflight::inspect(&handshake)?;
        let reply = grpc::inspect(&channel, origin, &inspect).await?;
        let descriptor = preflight::accept(reply, &request_id, pin, &handshake)?;
        let workspace_guard = self
            .direct_hosts
            .admit_workspace(&principal.owner, &descriptor)
            .await;
        if let Some(existing) = self
            .preflight_candidate(principal, params, &descriptor)
            .await?
        {
            return Ok(Err(existing));
        }
        preflight::guard(&mut handshake, &descriptor)?;
        let offer = preflight::native_control_offer(&handshake);
        let (link, hello) = grpc::dial(channel, origin, &handshake, offer).await?;
        let mut accepted = accept_hello(hello, pin, &descriptor, &handshake, offer)?;
        accepted.private_files = link.private_files();
        accepted.glob_ignore = link.glob_ignore;
        accepted.glob_paths = link.glob_paths;
        Ok(Ok((workspace_guard, link, accepted)))
    }
    #[cfg(feature = "grpc")]
    #[expect(
        clippy::too_many_arguments,
        reason = "Direct gRPC and ProxySSH carriers finalize publication with an explicit SSH session owner and carrier mode"
    )]
    async fn finalize_grpc_connection(
        &self,
        principal: &Principal,
        params: Connect,
        url: String,
        ssh_profile: Option<ssh::SshSavedProfile>,
        #[cfg(feature = "ssh")] ssh_session: Option<microcrab_host_ssh::SshSession>,
        #[cfg(feature = "ssh")] ssh_daemon: Option<SshDaemonMeta>,
        connection: &mut Connection,
        force: bool,
        workspace_guard: Vec<tokio::sync::OwnedMutexGuard<()>>,
        link: grpc::Link,
        accepted: AcceptedHello,
        mode: ProjectCarrierMode,
    ) -> Result<Value, WireError> {
        let _workspace = workspace_guard;
        #[cfg(feature = "ssh")]
        let mut ssh_session = ssh_session;
        if let Err(err) = self
            .save_direct_credential(
                &params.project_id,
                Some(Credential {
                    owner: principal.owner.clone(),
                    url,
                    directory: params.directory.clone(),
                    credential: accepted.credential.clone(),
                    ssh: ssh_profile,
                }),
            )
            .await
        {
            #[cfg(feature = "ssh")]
            if let Some(sess) = ssh_session.take() {
                sess.close().await;
            }
            return Err(err);
        }
        retire_connection(connection).await;
        let generation = self.next_connection_generation();
        let prefix = if mode == ProjectCarrierMode::ServerDirectSsh {
            "ssh"
        } else {
            "direct"
        };
        let socket_id = format!("{prefix}:{}", uuid::Uuid::new_v4());
        let diagnostics = Correlation::new(
            &params.project_id,
            &socket_id,
            generation,
            &accepted.lease_generation,
            &accepted.descriptor.bridge_instance_id,
        );
        diagnostics.connect(
            "dial_new",
            params.token.as_ref().is_some_and(|token| !token.is_empty()),
            force,
        );
        connection.diagnostics = Some(diagnostics.clone());
        #[cfg(feature = "ssh")]
        {
            connection.ssh_session = ssh_session;
            connection.ssh_daemon = ssh_daemon;
        }
        let stop = CancellationToken::new();
        let (outbound, outgoing) = mpsc::channel::<HostFrame>(64);
        let worker = grpc::spawn_worker(
            link,
            outgoing,
            stop.clone(),
            self.self_ref.clone(),
            principal.owner.clone(),
            params.project_id.clone(),
            socket_id.clone(),
            generation,
            diagnostics,
        );
        self.publish_carrier(
            principal,
            connection,
            params,
            accepted,
            outbound,
            stop,
            worker,
            generation,
            socket_id,
            mode,
        )
        .await
    }
    #[cfg(feature = "grpc")]
    async fn connect_grpc_locked(
        &self,
        principal: &Principal,
        params: Connect,
        url: String,
        connection: &mut Connection,
        force: bool,
    ) -> Result<Value, WireError> {
        let saved = self.matching_credential(principal, &params, &url).await?;
        if !force
            && params.token.as_ref().is_none_or(|token| token.is_empty())
            && saved.is_some()
            && let Some(state) = self
                .observe_direct_route(principal, &params.project_id)
                .await?
        {
            if let Some(diagnostics) = &connection.diagnostics {
                diagnostics.connect("observe_existing", false, force);
            }
            return Ok(state);
        }
        let (handshake, pin) = self.handshake(principal, &params, saved.as_ref()).await?;
        let origin = server_origin(&self.config.auth.redirect_uri)?;
        let channel = grpc::connect(&url).await?;
        let (workspace_guard, link, accepted) = match self
            .negotiate_grpc_channel(principal, &params, channel, &origin, handshake, pin.as_ref())
            .await?
        {
            Ok(ready) => ready,
            Err(existing) => return Ok(existing),
        };
        self.finalize_grpc_connection(
            principal,
            params,
            url,
            None,
            #[cfg(feature = "ssh")]
            None,
            #[cfg(feature = "ssh")]
            None,
            connection,
            force,
            workspace_guard,
            link,
            accepted,
            ProjectCarrierMode::ServerDirectGrpc,
        )
        .await
    }
    #[cfg(feature = "ssh")]
    async fn connect_ssh_locked(
        &self,
        principal: &Principal,
        mut params: Connect,
        canonical_url: String,
        mut ssh_params: ssh::SshConnectParams,
        connection: &mut Connection,
        force: bool,
    ) -> Result<Value, WireError> {
        let saved = self
            .matching_credential(principal, &params, &canonical_url)
            .await?;
        if !force
            && params.token.as_ref().is_none_or(|token| token.is_empty())
            && saved.is_some()
            && let Some(state) = self
                .observe_direct_route(principal, &params.project_id)
                .await?
        {
            if let Some(diagnostics) = &connection.diagnostics {
                diagnostics.connect("observe_existing", false, force);
            }
            return Ok(state);
        }
        if params.ssh.is_none()
            && let Some(saved_ssh) = saved.as_ref().and_then(|c| c.ssh.as_ref())
        {
            ssh_params = saved_ssh.to_connect_params();
        } else if let Some(saved_ssh) = saved.as_ref().and_then(|c| c.ssh.as_ref()) {
            ssh::merge_saved_ssh_params(&mut ssh_params, saved_ssh);
        }
        let origin = server_origin(&self.config.auth.redirect_uri)?;
        let dirs = ssh::runtime_dirs_for_owner(&self.config, &principal.owner);
        let target_cfg = ssh::to_target_config(
            &self.config.data_dir,
            &principal.owner,
            &dirs,
            &ssh_params,
            params.directory.as_deref(),
        )?;
        let bootstrap = microcrab_host_ssh::connect_and_bootstrap(&target_cfg, &dirs, &origin)
            .await
            .map_err(ssh::map_ssh_error)?;
        let ssh_daemon_meta = SshDaemonMeta {
            remote_binary: bootstrap.remote_binary.clone(),
            state_dir: bootstrap.state_dir.clone(),
            is_windows: bootstrap.platform.is_windows(),
        };
        let mut ssh_session = Some(bootstrap.session);
        if let Some(dir) = params.directory.as_deref() {
            let expanded = microcrab_host_ssh::bootstrap::expand_remote_path(
                dir,
                &bootstrap.platform.home_dir,
            );
            if expanded != dir {
                params.directory = Some(expanded);
            }
        }

        let had_user_token = params
            .token
            .as_deref()
            .is_some_and(|token| !token.is_empty());
        let saved_for_handshake = (!had_user_token).then_some(saved.as_ref()).flatten();
        if !had_user_token && saved_for_handshake.is_none() {
            params.token = Some(bootstrap.daemon.pairing_token.clone());
        }

        let (initial_handshake, pin) = match self
            .handshake(principal, &params, saved_for_handshake)
            .await
        {
            Ok(pair) => pair,
            Err(err) => {
                if let Some(sess) = ssh_session.take() {
                    sess.close().await;
                }
                return Err(err);
            }
        };
        let tried_resume = matches!(initial_handshake, HostFrame::Resume { .. });

        let channel = match grpc::connect_with_connector(
            "http://microcrab-ssh.invalid",
            bootstrap.connector.clone(),
        )
        .await
        {
            Ok(ch) => ch,
            Err(err) => {
                if let Some(sess) = ssh_session.take() {
                    sess.close().await;
                }
                return Err(err);
            }
        };

        let negotiated = match self
            .negotiate_grpc_channel(
                principal,
                &params,
                channel,
                &origin,
                initial_handshake,
                pin.as_ref(),
            )
            .await
        {
            Ok(outcome) => Ok(outcome),
            Err(err) if tried_resume && err.code == "resume_rejected" => {
                // Re-pair seamlessly with the daemon's live pairing token if the saved credential expired.
                params.token = Some(bootstrap.daemon.pairing_token.clone());
                let (pair_handshake, pair_pin) =
                    match self.handshake(principal, &params, None).await {
                        Ok(pair) => pair,
                        Err(e) => {
                            if let Some(sess) = ssh_session.take() {
                                sess.close().await;
                            }
                            return Err(e);
                        }
                    };
                let retry_channel = match grpc::connect_with_connector(
                    "http://microcrab-ssh.invalid",
                    bootstrap.connector.clone(),
                )
                .await
                {
                    Ok(ch) => ch,
                    Err(e) => {
                        if let Some(sess) = ssh_session.take() {
                            sess.close().await;
                        }
                        return Err(e);
                    }
                };
                self.negotiate_grpc_channel(
                    principal,
                    &params,
                    retry_channel,
                    &origin,
                    pair_handshake,
                    pair_pin.as_ref(),
                )
                .await
            }
            Err(err) => Err(err),
        };

        let (workspace_guard, link, accepted) = match negotiated {
            Ok(Ok(ready)) => ready,
            Ok(Err(existing)) => {
                if let Some(sess) = ssh_session.take() {
                    sess.close().await;
                }
                return Ok(existing);
            }
            Err(err) => {
                if let Some(sess) = ssh_session.take() {
                    sess.close().await;
                }
                return Err(err);
            }
        };

        self.finalize_grpc_connection(
            principal,
            params,
            canonical_url,
            Some(ssh_params.to_saved_profile()),
            ssh_session,
            Some(ssh_daemon_meta),
            connection,
            force,
            workspace_guard,
            link,
            accepted,
            ProjectCarrierMode::ServerDirectSsh,
        )
        .await
    }
    /// Browser relay. The server emits Pair or Resume on the caller's socket and
    /// never dials the loopback bridge. Closing that socket drops the relay.
    #[expect(
        clippy::too_many_arguments,
        reason = "Relay attachment keeps the authenticated socket, byte ports and exact relay identity explicit"
    )]
    pub(crate) async fn attach_client_relay(
        &self,
        principal: &Principal,
        app_socket: &str,
        params: Connect,
        outbound_bytes: mpsc::Sender<Vec<u8>>,
        mut inbound_bytes: mpsc::Receiver<Vec<u8>>,
        relay: Arc<Mutex<Option<RelayBytes>>>,
        relay_id: uuid::Uuid,
    ) -> Result<Value, WireError> {
        let mut intake = RelayGuard {
            relay: &relay,
            id: relay_id,
            armed: true,
        };
        let Carrier::Relay(url) = classify(&params.url)? else {
            return Err(failure(
                "host.relay_attach accepts only a WebSocket bridge address",
            ));
        };
        self.editable_project(&principal.owner, &params.project_id)
            .await?;
        let entry = self.direct_hosts.entry(&params.project_id);
        let mut connection = entry.lock().await;
        self.require_unattached_route(principal, &params).await?;
        connection.pending_outbound = None;
        let saved = self.matching_credential(principal, &params, &url).await?;
        let (mut handshake, pin) = self.handshake(principal, &params, saved.as_ref()).await?;
        let (request_id, inspect) = preflight::inspect(&handshake)?;
        let (reply, _) = preflight::relay_exchange(
            &outbound_bytes,
            &mut inbound_bytes,
            &inspect,
            NativeControlFeatures::default(),
        )
        .await?;
        let descriptor = preflight::accept(reply, &request_id, pin.as_ref(), &handshake)?;
        let _workspace = self
            .direct_hosts
            .admit_workspace(&principal.owner, &descriptor)
            .await;
        if let Some(existing) = self
            .preflight_candidate(principal, &params, &descriptor)
            .await?
        {
            return Ok(existing);
        }
        preflight::guard(&mut handshake, &descriptor)?;
        let offer = preflight::native_control_offer(&handshake);
        let hello =
            preflight::relay_exchange(&outbound_bytes, &mut inbound_bytes, &handshake, offer)
                .await?;
        let accepted = accept_hello(hello, pin.as_ref(), &descriptor, &handshake, offer)?;
        self.save_direct_credential(
            &params.project_id,
            Some(Credential {
                owner: principal.owner.clone(),
                url,
                directory: params.directory.clone(),
                credential: accepted.credential.clone(),
                ssh: None,
            }),
        )
        .await?;
        retire_connection(&mut connection).await;
        let generation = self.next_connection_generation();
        let socket_id = format!("relay:{app_socket}");
        let diagnostics = Correlation::new(
            &params.project_id,
            &socket_id,
            generation,
            &accepted.lease_generation,
            &accepted.descriptor.bridge_instance_id,
        );
        diagnostics.relay_attach();
        connection.diagnostics = Some(diagnostics.clone());
        let stop = CancellationToken::new();
        let (outbound, outgoing) = mpsc::channel::<HostFrame>(64);
        let worker = spawn_relay_worker(
            outbound_bytes,
            inbound_bytes,
            outgoing,
            stop.clone(),
            self.self_ref.clone(),
            principal.owner.clone(),
            params.project_id.clone(),
            socket_id.clone(),
            generation,
            Arc::clone(&relay),
            relay_id,
            diagnostics,
        );
        // Install the exact worker witness before attach_project can yield. A
        // canceled attach clears its byte slot, but socket cleanup still owns
        // this identity and must be able to retire an unfinished publication.
        connection.relay = Some(RelayIdentity {
            app_socket: app_socket.to_owned(),
            id: relay_id,
            generation,
        });
        let mut published = self
            .publish_carrier(
                principal,
                &mut connection,
                params,
                accepted,
                outbound,
                stop,
                worker,
                generation,
                socket_id,
                ProjectCarrierMode::BrowserRelay,
            )
            .await?;
        if published["status"] != "existing_project" {
            published["relay_release"] = json!(RelayRelease {
                relay_id,
                relay_generation: generation.to_string(),
            });
        }
        intake.disarm();
        Ok(published)
    }
    /// A stale browser may close after another browser has replaced this Project's
    /// carrier. Only the exact published relay may retire its worker.
    pub(crate) async fn stop_client_relay(
        &self,
        project: &str,
        app_socket: &str,
        relay_id: uuid::Uuid,
    ) {
        let entry = self.direct_hosts.entry(project);
        let mut connection = entry.lock().await;
        let Some(identity) = connection
            .relay
            .as_ref()
            .filter(|identity| identity.app_socket == app_socket && identity.id == relay_id)
        else {
            return;
        };
        let relay = self.routes.lock().await.get(project).is_none_or(|route| {
            // Publication can be canceled before installing its route. The
            // connection still owns that new worker; an absent/older route must
            // not prevent cleanup. A current/newer route needs the exact witness.
            route.generation < identity.generation
                || (route.socket == format!("relay:{app_socket}")
                    && route.generation == identity.generation)
        });
        if relay {
            retire_connection(&mut connection).await;
        }
    }
    pub(super) async fn matching_credential(
        &self,
        principal: &Principal,
        params: &Connect,
        url: &str,
    ) -> Result<Option<Credential>, WireError> {
        let Some(saved) = self.load_direct_credential(&params.project_id).await? else {
            return Ok(None);
        };
        if saved.owner != principal.owner || saved.url != url {
            return Ok(None);
        }
        if saved.directory == params.directory {
            return Ok(Some(saved));
        }
        // Hello fixes the Project's canonical workspace root. Bootstrap uses
        // that root after the original request may have selected it with ".".
        // Only this owned immutable pin certifies correspondence; arbitrary
        // directory aliases never borrow a saved capability. Preserve its bytes.
        let pin = self
            .pins
            .project(&params.project_id)
            .await
            .map_err(super::safe)?;
        if pin.as_ref().is_some_and(|pin| {
            pin.owner == principal.owner
                && params.directory.as_deref() == Some(pin.workspace_root.as_str())
        }) {
            Ok(Some(saved))
        } else {
            Ok(None)
        }
    }
    async fn handshake(
        &self,
        principal: &Principal,
        params: &Connect,
        saved: Option<&Credential>,
    ) -> Result<
        (
            HostFrame,
            Option<microcrab_storage::execution::ProjectBinding>,
        ),
        WireError,
    > {
        let scope = self
            .binding_scope(&principal.owner, &params.project_id)
            .await?;
        let pin = self
            .pins
            .project(&params.project_id)
            .await
            .map_err(super::safe)?;
        let expected_host_id = pin.as_ref().map(|pin| pin.host_id.clone());
        let expected_workspace_id = pin.as_ref().map(|pin| pin.workspace_id.clone());
        let token = params.token.clone().filter(|token| !token.is_empty());
        let frame = if let Some(token) = token {
            HostFrame::Pair {
                token,
                scope,
                directory: params.directory.clone(),
                expected_host_id,
                expected_workspace_id,
                expected_descriptor_digest: None,
                expected_workspace_root: None,
            }
        } else if let Some(saved) = saved {
            HostFrame::Resume {
                credential: saved.credential.clone(),
                scope,
                directory: params.directory.clone(),
                expected_host_id,
                expected_workspace_id,
                expected_descriptor_digest: None,
                expected_workspace_root: None,
            }
        } else {
            HostFrame::Pair {
                token: String::new(),
                scope,
                directory: params.directory.clone(),
                expected_host_id,
                expected_workspace_id,
                expected_descriptor_digest: None,
                expected_workspace_root: None,
            }
        };
        Ok((frame, pin))
    }
    #[expect(
        clippy::too_many_arguments,
        reason = "Carrier publication transfers the existing route, cleanup and immutable identity witnesses together"
    )]
    async fn publish_carrier(
        &self,
        principal: &Principal,
        connection: &mut Connection,
        params: Connect,
        accepted: AcceptedHello,
        outbound: mpsc::Sender<HostFrame>,
        stop: CancellationToken,
        worker: tokio::task::JoinHandle<()>,
        generation: u64,
        socket_id: String,
        mode: ProjectCarrierMode,
    ) -> Result<Value, WireError> {
        let file_read = accepted.file_read_scope.map(|scope| {
            (
                scope,
                NativeFileReadRoute {
                    version: FILE_READ_V1,
                    carrier_stop: stop.clone(),
                },
            )
        });
        connection.stop = Some(stop);
        connection.worker = Some(worker);
        connection.detach = Some((outbound.clone(), accepted.lease_generation.clone()));
        let result = self
            .attach_native_project(
                principal,
                &socket_id,
                bindings::Attach {
                    project_id: params.project_id,
                    descriptor: accepted.descriptor.clone(),
                    lease_generation: accepted.lease_generation,
                },
                outbound,
                generation,
                bindings::NativeRouteOptions {
                    mode,
                    private_files: accepted.private_files,
                    glob_ignore: accepted.glob_ignore,
                    glob_paths: accepted.glob_paths,
                    web_transport: accepted.web_transport,
                    file_read,
                },
            )
            .await;
        match result {
            Ok(mut result) if result["status"] != "existing_project" => {
                result["descriptor"] = json!(accepted.descriptor);
                result["transport"] = json!(mode.transport());
                Ok(result)
            }
            result => {
                retire_connection(connection).await;
                result
            }
        }
    }
    pub(crate) async fn disconnect_direct_host(
        &self,
        principal: &Principal,
        params: Disconnect,
    ) -> Result<Value, WireError> {
        self.editable_project(&principal.owner, &params.project_id)
            .await?;
        let entry = self.direct_hosts.entry(&params.project_id);
        let mut connection = entry.lock().await;
        if let Some(expected) = &params.relay_release {
            // Compare under the same Project gate as connect/refresh. A delayed
            // tab cleanup must never retire another tab's replacement carrier.
            if expected.relay_generation.is_empty()
                || expected.relay_generation.len() > 20
                || !expected
                    .relay_generation
                    .bytes()
                    .all(|byte| byte.is_ascii_digit())
            {
                return Err(WireError::new(
                    "invalid_request",
                    "Relay release generation must be a bounded unsigned decimal integer",
                ));
            }
            let generation = expected.relay_generation.parse::<u64>().map_err(|_| {
                WireError::new(
                    "invalid_request",
                    "Relay release generation must be an unsigned integer",
                )
            })?;
            if generation == 0 {
                return Err(WireError::new(
                    "invalid_request",
                    "Relay release generation must be nonzero",
                ));
            }
            let matches = connection.relay.as_ref().is_some_and(|relay| {
                relay.id == expected.relay_id && relay.generation == generation
            });
            if !matches {
                tracing::info!(event = "host.disconnect", project_id = %params.project_id,
                    mode = "conditional_relay_release", disconnected = false,
                    "Stale native Host relay release ignored");
                return Ok(
                    json!({"project_id":params.project_id,"disconnected":false,"detach_requested":false}),
                );
            }
            if params.revoke {
                return Err(WireError::new(
                    "invalid_request",
                    "Conditional relay release cannot revoke credentials",
                ));
            }
        }
        connection.pending_outbound = None;
        let had_connection = connection.stop.is_some() || connection.worker.is_some();
        let mut detach_sent = false;
        if params.revoke {
            if let Some((outgoing, lease_generation)) = connection.detach.take() {
                detach_sent = tokio::time::timeout(
                    Duration::from_secs(2),
                    outgoing.send(HostFrame::Detach { lease_generation }),
                )
                .await
                .is_ok_and(|result| result.is_ok());
            }
            if detach_sent
                && let Some(worker) = connection.worker.as_mut()
                && tokio::time::timeout(Duration::from_secs(3), worker)
                    .await
                    .is_ok()
            {
                connection.worker.take();
            }
        }
        connection.detach = None;
        if let Some(stop) = connection.stop.take() {
            stop.cancel();
        }
        if let Some(worker) = connection.worker.take() {
            let _ = worker.await;
        }
        #[cfg(feature = "ssh")]
        if let Some(ssh_session) = connection.ssh_session.take() {
            ssh_session.close().await;
        }
        tracing::info!(event = "host.disconnect", project_id = %params.project_id,
            revoke = params.revoke, had_connection, detach_sent,
            old_lease_generation = connection.diagnostics.as_ref().map(Correlation::lease),
            "Native Host disconnect completed");
        if params.revoke {
            self.save_direct_credential(&params.project_id, None)
                .await?;
        }
        Ok(
            json!({"project_id":params.project_id,"connected":false,"ready":false,"disconnected":true,"detach_requested":detach_sent}),
        )
    }
    pub(crate) async fn refresh_direct_host(
        &self,
        principal: &Principal,
        project: String,
    ) -> Result<Value, WireError> {
        self.editable_project(&principal.owner, &project).await?;
        let entry = self.direct_hosts.entry(&project);
        let mut connection = entry.lock().await;
        let saved = self
            .load_direct_credential(&project)
            .await?
            .filter(|r| r.owner == principal.owner)
            .ok_or_else(|| {
                WireError::new("pairing_required", "No saved native Host connection exists")
            })?;
        let url = saved.url.clone();
        let directory = saved.directory.clone();
        match classify(&url)? {
            Carrier::Relay(_) => Err(WireError::new(
                "socket_required",
                "WebSocket relay refresh requires this browser to reattach the bridge",
            )),
            Carrier::Grpc(_) => {
                self.connect_direct_host_locked(
                    principal,
                    Connect {
                        project_id: project,
                        url,
                        token: None,
                        directory,
                        only_if_unattached: false,
                        ssh: None,
                    },
                    &mut connection,
                    true,
                )
                .await
            }
            Carrier::Ssh(_, fallback_ssh) => {
                let ssh_profile = saved
                    .ssh
                    .as_ref()
                    .map(ssh::SshSavedProfile::to_connect_params)
                    .unwrap_or_else(|| *fallback_ssh);
                self.connect_direct_host_locked(
                    principal,
                    Connect {
                        project_id: project,
                        url,
                        token: None,
                        directory,
                        only_if_unattached: false,
                        ssh: Some(ssh_profile),
                    },
                    &mut connection,
                    true,
                )
                .await
            }
        }
    }
    pub(super) async fn cleanup_deleted_project_host(&self, project_id: &str) {
        let entry = self.direct_hosts.entry(project_id);
        let mut connection = entry.lock().await;
        #[cfg(feature = "ssh")]
        if let (Some(sess), Some(meta)) = (
            connection.ssh_session.as_ref(),
            connection.ssh_daemon.as_ref(),
        ) && let Err(err) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            microcrab_host_ssh::stop_remote_daemon(
                sess,
                &meta.remote_binary,
                &meta.state_dir,
                meta.is_windows,
            ),
        )
        .await
        .unwrap_or_else(|_| Err(microcrab_host_ssh::SshError::Transport("timeout".into())))
        {
            tracing::warn!(
                project_id,
                error = %err,
                "Failed stopping remote SSH host daemon during project deletion; state dir preserved"
            );
        }
        retire_connection(&mut connection).await;
        if let Err(err) = self.save_direct_credential(project_id, None).await {
            tracing::warn!(project_id, code = %err.code, "Failed clearing deleted project credential");
        }
    }

    pub(super) async fn stop_direct_hosts(&self) {
        self.direct_hosts.outbound.stop();
        let entries: Vec<_> = self
            .direct_hosts
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for entry in entries {
            let mut connection = entry.lock().await;
            if let Some(stop) = connection.stop.take() {
                stop.cancel();
            }
            if let Some(worker) = connection.worker.take() {
                let _ = worker.await;
            }
            #[cfg(feature = "ssh")]
            {
                connection.ssh_daemon = None;
                if let Some(ssh_session) = connection.ssh_session.take() {
                    ssh_session.close().await;
                }
            }
        }
    }
}
