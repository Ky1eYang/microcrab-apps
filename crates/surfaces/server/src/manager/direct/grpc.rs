//! Server-dialed gRPC carrier. One authenticated Control supplies a private
//! Execute capability. Bounded child streams retain exact invocation identity;
//! a failed stream completes that caller without inventing an effect receipt.
use super::{Correlation, StopReason, failure};
use crate::manager::bindings;
use microcrab_host_protocol::{
    GRPC_EXECUTE_TOKEN_HEADER, GRPC_GLOB_IGNORE_HEADER, GRPC_GLOB_IGNORE_V1,
    GRPC_GLOB_PATHS_HEADER, GRPC_GLOB_PATHS_V1, HostBridgeClient, HostFrame, MAX_FRAME_BYTES,
    NativeControlFeatures, TransferRef, frame_from_proto,
    frame_from_proto_with_native_control_features, frame_to_proto,
    frame_to_proto_with_native_control_features,
};
use microcrab_protocol::application::WireError;
use std::{collections::HashMap, time::Duration};
use tokio::{
    sync::mpsc,
    task::{AbortHandle, Id, JoinSet},
};
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;
use tonic::{
    metadata::{Ascii, MetadataValue},
    transport::Channel,
};
mod private_file;
use tracing::{Instrument, instrument::WithSubscriber};

const HTTP2_WINDOW: u32 = 1024 * 1024;

pub(super) struct Link {
    client: HostBridgeClient<tonic::transport::Channel>,
    inbound: tonic::Streaming<microcrab_host_protocol::pb::HostFrame>,
    control: mpsc::Sender<microcrab_host_protocol::pb::HostFrame>,
    origin: String,
    execute_token: MetadataValue<Ascii>,
    private_files: Option<std::sync::Arc<dyn microcrab_host_proxy::PrivateFileReader>>,
    pub(super) glob_ignore: bool,
    pub(super) glob_paths: bool,
}

impl Link {
    pub(super) fn private_files(
        &self,
    ) -> Option<std::sync::Arc<dyn microcrab_host_proxy::PrivateFileReader>> {
        self.private_files.clone()
    }
}

fn status_error(action: &str, status: tonic::Status) -> WireError {
    failure(format!(
        "{action}: {} ({})",
        status.message(),
        status.code()
    ))
}

fn endpoint_for(url: &str) -> Result<tonic::transport::Endpoint, WireError> {
    tonic::transport::Endpoint::from_shared(url.to_owned())
        .map_err(|error| failure(format!("gRPC host address is invalid: {error}")))
        .map(|endpoint| {
            endpoint
                .connect_timeout(Duration::from_secs(10))
                .initial_stream_window_size(HTTP2_WINDOW)
                .initial_connection_window_size(HTTP2_WINDOW)
        })
}

pub(super) async fn connect(url: &str) -> Result<Channel, WireError> {
    let endpoint = endpoint_for(url)?;
    tokio::time::timeout(Duration::from_secs(10), endpoint.connect())
        .await
        .map_err(|_| failure("gRPC host dial exceeded 10 seconds"))?
        .map_err(|error| failure(format!("gRPC host connection failed: {error}")))
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) async fn connect_with_connector<C>(
    url: &str,
    connector: C,
) -> Result<Channel, WireError>
where
    C: tower::Service<tonic::transport::Uri> + Send + 'static,
    C::Response: hyper::rt::Read + hyper::rt::Write + Send + Unpin,
    C::Future: Send,
    Box<dyn std::error::Error + Send + Sync>: From<C::Error> + Send,
{
    let endpoint = endpoint_for(url)?;
    tokio::time::timeout(Duration::from_secs(10), endpoint.connect_with_connector(connector))
        .await
        .map_err(|_| failure("gRPC host dial exceeded 10 seconds"))?
        .map_err(|error| failure(format!("gRPC host connection failed: {error}")))
}
fn host_client(channel: Channel) -> HostBridgeClient<Channel> {
    HostBridgeClient::new(channel)
        .max_decoding_message_size(MAX_FRAME_BYTES)
        .max_encoding_message_size(MAX_FRAME_BYTES)
}
pub(super) async fn inspect(
    channel: &Channel,
    origin: &str,
    frame: &HostFrame,
) -> Result<HostFrame, WireError> {
    let mut request = tonic::Request::new(
        frame_to_proto(frame).map_err(|_| failure("Cannot encode Host inspection"))?,
    );
    request.metadata_mut().insert(
        "origin",
        MetadataValue::try_from(origin)
            .map_err(|_| failure("Server origin is not valid gRPC metadata"))?,
    );
    let mut client = host_client(channel.clone());
    let response = tokio::time::timeout(Duration::from_secs(10), client.inspect(request))
        .await
        .map_err(|_| failure("gRPC Host inspection exceeded 10 seconds; pairing was not sent"))?
        .map_err(|status| {
            if status.code() == tonic::Code::Unimplemented {
                return super::preflight::rejection(microcrab_host_protocol::WireError::new(
                    microcrab_host_protocol::ErrorCode::Unsupported,
                    "Native Host does not support authenticated inspection; pairing was not sent",
                ), false);
            }
            status_error(
                "gRPC Host inspection rejected; pairing was not sent",
                status,
            )
        })?;
    frame_from_proto(response.into_inner())
        .map_err(|_| failure("gRPC Host inspection reply is invalid"))
}
pub(super) async fn dial(
    channel: Channel,
    origin: &str,
    handshake: &HostFrame,
    offer: NativeControlFeatures,
) -> Result<(Link, (HostFrame, NativeControlFeatures)), WireError> {
    let mut client = host_client(channel.clone());
    let (control, control_rx) = mpsc::channel(32);
    let mut request = tonic::Request::new(ReceiverStream::new(control_rx));
    private_file::offer(request.metadata_mut());
    request.metadata_mut().insert(
        GRPC_GLOB_IGNORE_HEADER,
        MetadataValue::from_static(GRPC_GLOB_IGNORE_V1),
    );
    request.metadata_mut().insert(
        GRPC_GLOB_PATHS_HEADER,
        MetadataValue::from_static(GRPC_GLOB_PATHS_V1),
    );
    request.metadata_mut().insert(
        "origin",
        MetadataValue::try_from(origin)
            .map_err(|_| failure("Server origin is not valid gRPC metadata"))?,
    );
    let handshake_frame = frame_to_proto_with_native_control_features(handshake, offer)
        .map_err(|error| failure(format!("Cannot encode Host handshake: {}", error.message)))?;
    control
        .send(handshake_frame)
        .await
        .map_err(|_| failure("gRPC host disconnected while sending handshake"))?;
    let response = tokio::time::timeout(Duration::from_secs(10), client.control(request))
        .await
        .map_err(|_| failure("gRPC host control stream exceeded 10 seconds"))?
        .map_err(|status| status_error("gRPC host control stream rejected", status))?;
    let execute_token = response
        .metadata()
        .get(GRPC_EXECUTE_TOKEN_HEADER)
        .filter(|value| value.to_str().is_ok_and(|text| !text.is_empty()))
        .cloned();
    let private_files_ack = private_file::acknowledged(response.metadata());
    let glob_ignore = response
        .metadata()
        .get(GRPC_GLOB_IGNORE_HEADER)
        .and_then(|value| value.to_str().ok())
        == Some(GRPC_GLOB_IGNORE_V1);
    let glob_paths = response
        .metadata()
        .get(GRPC_GLOB_PATHS_HEADER)
        .and_then(|value| value.to_str().ok())
        == Some(GRPC_GLOB_PATHS_V1);
    let mut inbound = response.into_inner();
    let hello = tokio::time::timeout(Duration::from_secs(10), inbound.message())
        .await
        .map_err(|_| failure("gRPC host handshake exceeded 10 seconds"))?
        .map_err(|status| status_error("gRPC host handshake failed", status))?
        .ok_or_else(|| failure("gRPC host closed before authenticated Hello"))?;
    let (hello, acknowledgment) =
        frame_from_proto_with_native_control_features(hello).map_err(|error| {
            failure(format!(
                "gRPC host returned an invalid handshake frame: {}",
                error.message
            ))
        })?;
    if let HostFrame::HandshakeRejected { error } = hello {
        return Err(super::preflight::rejection(
            error,
            matches!(handshake, HostFrame::Resume { .. }),
        ));
    }
    let mut execute_token = execute_token
        .ok_or_else(|| failure("Authenticated gRPC Control omitted its Execute capability"))?;
    execute_token.set_sensitive(true);
    let private_files = private_files_ack.then(|| {
        std::sync::Arc::new(private_file::Reader::new(
            channel,
            origin,
            execute_token.clone(),
        )) as std::sync::Arc<dyn microcrab_host_proxy::PrivateFileReader>
    });
    Ok((
        Link {
            client,
            inbound,
            control,
            origin: origin.to_owned(),
            execute_token,
            private_files,
            glob_ignore,
            glob_paths,
        },
        (hello, acknowledgment),
    ))
}

#[derive(Clone)]
struct RouteWitness {
    manager: std::sync::Weak<super::super::Manager>,
    owner: String,
    project: String,
    socket: String,
    generation: u64,
}
impl RouteWitness {
    async fn remote(&self) -> Option<std::sync::Arc<microcrab_host_proxy::HostProxy>> {
        let manager = self.manager.upgrade()?;
        let routes = manager.routes.lock().await;
        routes
            .get(&self.project)
            .filter(|route| {
                route.socket == self.socket
                    && route.generation == self.generation
                    && route.owner == self.owner
            })
            .map(|route| route.remote.clone())
    }
    async fn fail(&self, request: &str, operation: &str, message: String) {
        if let Some(remote) = self.remote().await {
            remote.fail_request(self.generation, request, operation, message);
        }
    }
}

/// Only this operation's Response and declared transfer may enter its stream.
/// HostProxy owns sequence, digest, receipt and generation validation.
async fn execute(
    mut client: HostBridgeClient<tonic::transport::Channel>,
    call: tonic::Request<microcrab_host_protocol::pb::HostFrame>,
    route: RouteWitness,
    request_id: String,
    operation_id: String,
) -> Result<(), String> {
    let response = tokio::time::timeout(Duration::from_secs(10), client.execute(call))
        .await
        .map_err(|_| "gRPC Host Execute admission exceeded 10 seconds".to_owned())?
        .map_err(|status| {
            format!(
                "gRPC Host Execute rejected: {} ({})",
                status.message(),
                status.code()
            )
        })?;
    let mut stream = response.into_inner();
    let mut transfer: Option<String> = None;
    let mut responded = false;
    loop {
        let proto = stream
            .message()
            .await
            .map_err(|status| {
                format!(
                    "gRPC Host Execute stream failed: {} ({})",
                    status.message(),
                    status.code()
                )
            })?
            .ok_or_else(|| {
                if responded {
                    "gRPC Host Execute ended before the declared transfer EOF".to_owned()
                } else {
                    "gRPC Host Execute ended before its response".to_owned()
                }
            })?;
        let frame = frame_from_proto(proto)
            .map_err(|error| format!("gRPC Host Execute frame rejected: {}", error.message))?;
        let terminal =
            match &frame {
                HostFrame::Response {
                    request_id: request,
                    operation_id: operation,
                    result,
                } if !responded && request == &request_id && operation == &operation_id => {
                    responded = true;
                    transfer = result
                        .as_ref()
                        .ok()
                        .and_then(|value| serde_json::from_value::<TransferRef>(value.clone()).ok())
                        .map(|reference| reference.transfer_id);
                    transfer.is_none()
                }
                HostFrame::TransferChunk {
                    transfer_id, eof, ..
                } if transfer.as_ref() == Some(transfer_id) => *eof,
                _ => return Err(
                    "gRPC Host Execute returned a frame outside its exact invocation or transfer"
                        .into(),
                ),
            };
        let Some(remote) = route.remote().await else {
            return Ok(());
        };
        remote
            .receive(route.generation, frame)
            .map_err(|error| format!("gRPC Host Execute reply validation failed: {error}"))?;
        if terminal {
            return Ok(());
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "The gRPC worker preserves explicit owner, Project, socket and generation fences with independent transport cleanup"
)]
pub(super) fn spawn_worker(
    link: Link,
    mut outgoing: mpsc::Receiver<HostFrame>,
    stop: CancellationToken,
    weak: std::sync::Weak<super::super::Manager>,
    owner: String,
    project: String,
    socket_id: String,
    generation: u64,
    diagnostics: Correlation,
) -> tokio::task::JoinHandle<()> {
    let parent = tracing::Span::current();
    let stop_guard = stop.clone().drop_guard();
    tokio::spawn(async move {
        let _stop_guard = stop_guard;
        let route = RouteWitness {
            manager: weak.clone(),
            owner,
            project: project.clone(),
            socket: socket_id.clone(),
            generation,
        };
        let Link {
            client,
            origin,
            control,
            mut inbound,
            execute_token,
            private_files: _,
            glob_ignore: _,
            glob_paths: _,
        } = link;
        let writer_route = route.clone();
        let writer = async move {
            // Dropping this future on disconnect aborts every RPC child. Completion
            // is reaped before new admission; Cancel aborts only its exact request.
            let mut tasks = JoinSet::<Result<(), String>>::new();
            let mut calls = HashMap::<Id, (String, String, AbortHandle)>::new();
            loop {
                tokio::select! {
                    biased;
                    completed = tasks.join_next_with_id(), if !tasks.is_empty() => {
                        if let Some(completed) = completed {
                            let (id, result) = match completed {
                                Ok((id, result)) => (id, result),
                                Err(error) => (error.id(), Err(format!("gRPC Host Execute task stopped: {error}"))),
                            };
                            if let Some((request, operation, _)) = calls.remove(&id)
                                && let Err(message) = result
                            {
                                writer_route.fail(&request, &operation, message).await;
                            }
                        }
                    }
                    frame = outgoing.recv() => {
                        let Some(frame) = frame else { return super::carrier_stop("gRPC host outgoing route closed") };
                        if let HostFrame::Request { request_id, operation_id, .. } = &frame {
                            let proto = match frame_to_proto(&frame) {
                                Ok(proto) => proto,
                                Err(error) => {
                                    writer_route.fail(request_id, operation_id, format!("Cannot encode gRPC Host request: {}", error.message)).await;
                                    continue;
                                }
                            };
                            let mut call = tonic::Request::new(proto);
                            let origin_value = match MetadataValue::try_from(origin.as_str()) {
                                Ok(value) => value,
                                Err(_) => return super::carrier_stop("Server origin is not valid gRPC metadata"),
                            };
                            call.metadata_mut().insert("origin", origin_value);
                            call.metadata_mut().insert(GRPC_EXECUTE_TOKEN_HEADER, execute_token.clone());
                            let child = tasks.spawn(execute(client.clone(), call, writer_route.clone(), request_id.clone(), operation_id.clone()));
                            calls.insert(child.id(), (request_id.clone(), operation_id.clone(), child));
                        } else {
                            if let HostFrame::Cancel { request_id, .. } = &frame {
                                for (request, _, child) in calls.values() {
                                    if request == request_id { child.abort(); }
                                }
                            }
                            // FileReadRequest shares this ordered Control stream for Open, Pull and Retire.
                            let proto = frame_to_proto(&frame).map_err(|_| "Cannot encode outgoing gRPC Host control frame")?;
                            control.send(proto).await.map_err(|_| "gRPC host control send failed")?;
                        }
                    }
                }
            }
        };
        let reader = async {
            loop {
                let proto = match inbound.message().await {
                    Ok(Some(proto)) => proto,
                    Ok(None) => return super::carrier_stop("gRPC host control stream ended"),
                    Err(status) => {
                        tracing::warn!(error_code = %status.code(), "gRPC host control stream failed");
                        return super::carrier_stop("gRPC host control stream failed");
                    }
                };
                let frame = frame_from_proto(proto)
                    .map_err(|_| "gRPC host control frame does not match the protocol schema")?;
                if !bindings::is_native_reply(&frame) {
                    return super::carrier_stop(
                        "gRPC host sent a controller request on the control stream",
                    );
                }
                if let Some(remote) = route.remote().await {
                    remote
                        .receive(generation, frame)
                        .map_err(|_| "gRPC host control reply validation failed")?;
                }
            }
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
                let stopped = if reason == Some("gRPC host control stream ended") {
                    StopReason::ReaderEof
                } else {
                    StopReason::ReaderErr
                };
                (stopped, reason)
            },
            _ = health => (StopReason::HealthUnhealthy, None),
        };
        stop.cancel();
        drop(inbound);
        diagnostics.stopped(stop_reason, reason.unwrap_or("Host route is no longer healthy"));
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

#[cfg(test)]
mod tests {
    use super::*;
    use microcrab_host_protocol::{
        BindingScope, ErrorCode, HostBridge, HostBridgeServer, InspectAuthentication,
        InspectRequest, ProjectScope, WireError, pb,
    };
    use tokio_stream::wrappers::TcpListenerStream;
    use tonic::{Request, Response, Status, Streaming};

    struct TestInspectBridge;

    #[tonic::async_trait]
    impl HostBridge for TestInspectBridge {
        type ControlStream = tokio_stream::wrappers::ReceiverStream<Result<pb::HostFrame, Status>>;
        type ExecuteStream = tokio_stream::wrappers::ReceiverStream<Result<pb::HostFrame, Status>>;

        async fn inspect(
            &self,
            _request: Request<pb::HostFrame>,
        ) -> Result<Response<pb::HostFrame>, Status> {
            let reply = HostFrame::Inspected {
                request_id: "req-connect-test".into(),
                result: Err(WireError::new(ErrorCode::PairingDenied, "test-inspect-ok")),
            };
            Ok(Response::new(
                frame_to_proto(&reply).map_err(|e| Status::internal(e.message))?,
            ))
        }

        async fn control(
            &self,
            _request: Request<Streaming<pb::HostFrame>>,
        ) -> Result<Response<Self::ControlStream>, Status> {
            Err(Status::unimplemented("not used"))
        }

        async fn execute(
            &self,
            _request: Request<pb::HostFrame>,
        ) -> Result<Response<Self::ExecuteStream>, Status> {
            Err(Status::unimplemented("not used"))
        }
    }

    #[tokio::test]
    async fn connect_with_connector_supports_custom_transport_and_inspects() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(HostBridgeServer::new(TestInspectBridge))
                .serve_with_incoming(TcpListenerStream::new(listener))
                .await
                .unwrap();
        });

        let connector = tower::service_fn(move |_uri: tonic::transport::Uri| async move {
            let stream = tokio::net::TcpStream::connect(addr).await?;
            Ok::<_, std::io::Error>(hyper_util::rt::TokioIo::new(stream))
        });

        let channel = connect_with_connector("http://ssh-tunnel.invalid", connector)
            .await
            .unwrap();
        let reply = inspect(
            &channel,
            "http://localhost:8080",
            &HostFrame::Inspect {
                request: InspectRequest {
                    request_id: "req-connect-test".into(),
                    authentication: InspectAuthentication::Pair {
                        token: "test-token".into(),
                    },
                    scope: BindingScope::Project(ProjectScope {
                        binding_id: "binding-1".into(),
                        backend_id: "backend-1".into(),
                        project_id: "proj".into(),
                    }),
                    directory: None,
                    expected_host_id: None,
                    expected_workspace_id: None,
                },
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            reply,
            HostFrame::Inspected {
                request_id,
                result: Err(err),
            } if request_id == "req-connect-test" && err.message == "test-inspect-ok"
        ));
        server.abort();
    }
}
