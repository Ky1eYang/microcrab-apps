//! gRPC is the only server-dialed native carrier. WebSocket addresses stay a client relay.
use super::*;
use microcrab_host_protocol::{
    FILE_READ_V1, FileReadPart, FileReadReply, FileReadRequest, HostFrame, NativeControlFeatures,
};
use tracing::{Instrument, instrument::WithSubscriber};

const FILE_READ_BYTES: &[u8] = b"\xff\x00native-sequential-read\x80";

#[derive(Default)]
pub(super) struct FileReadPeer {
    open: Option<([u8; 16], u64)>,
    fail_after_prefix: bool,
}

impl FileReadPeer {
    pub(super) fn reply(&mut self, frame: HostFrame) -> HostFrame {
        let HostFrame::FileReadRequest {
            read_id,
            lease_generation,
            request,
        } = frame
        else {
            panic!("expected native file-read request");
        };
        assert_eq!(lease_generation, "1");
        let reply = match request {
            FileReadRequest::Open { path } => {
                assert!(self.open.is_none());
                assert!(matches!(
                    path.as_str(),
                    "stream.bin" | "broken-stream.bin" | "unconfirmed-retirement.bin"
                ));
                self.fail_after_prefix = path == "broken-stream.bin";
                self.open = Some((read_id, 0));
                FileReadReply::Opened(Ok(()))
            }
            FileReadRequest::Pull { offset } => {
                assert_eq!(self.open, Some((read_id, offset)));
                let result = if offset == 0 {
                    self.open = Some((read_id, FILE_READ_BYTES.len() as u64));
                    Ok(FileReadPart::Data(FILE_READ_BYTES.to_vec()))
                } else if self.fail_after_prefix {
                    Err(microcrab_host_protocol::WireError::new(
                        microcrab_host_protocol::ErrorCode::Io,
                        "fixture source read failed",
                    ))
                } else {
                    Ok(FileReadPart::Eof)
                };
                FileReadReply::Pulled { offset, result }
            }
            FileReadRequest::Retire => {
                assert_eq!(
                    self.open.take(),
                    Some((read_id, FILE_READ_BYTES.len() as u64)),
                );
                FileReadReply::Retired
            }
        };
        HostFrame::FileReadReply {
            read_id,
            lease_generation,
            reply,
        }
    }
}

pub(super) async fn assert_native_file_read(manager: &Manager, supported: bool) {
    let host = manager.project_host("owner", "a").await.unwrap();
    assert_eq!(host.supports_file_read(), supported);
    let context = microcrab_host_api::OpContext::default();
    let timeout = std::time::Duration::from_secs(3);
    let mut bytes = Vec::new();
    let result = tokio::time::timeout(
        timeout,
        host.read_file_into(&context, std::path::Path::new("stream.bin"), &mut bytes),
    )
    .await
    .expect("read should complete on the selected carrier");
    if !supported {
        assert!(result.is_err());
        assert!(bytes.is_empty());
        return;
    }
    result.unwrap();
    assert_eq!(bytes, FILE_READ_BYTES);

    bytes.clear();
    let error = tokio::time::timeout(
        timeout,
        host.read_file_into(
            &context,
            std::path::Path::new("broken-stream.bin"),
            &mut bytes,
        ),
    )
    .await
    .expect("the ordered carrier should acknowledge retirement after a read error")
    .unwrap_err();
    assert!(error.to_string().contains("fixture source read failed"));
    assert_eq!(bytes, FILE_READ_BYTES);
    assert!(host.supports_file_read());
}

#[test]
fn only_native_reply_allowlist_accepts_file_reads() {
    let lease_generation = "1".to_owned();
    let read_id = [1; 16];
    let reply = HostFrame::FileReadReply {
        read_id,
        lease_generation: lease_generation.clone(),
        reply: FileReadReply::Retired,
    };
    let request = HostFrame::FileReadRequest {
        read_id,
        lease_generation,
        request: FileReadRequest::Retire,
    };
    assert!(super::super::bindings::is_native_reply(&reply));
    assert!(!super::super::bindings::is_reply(&reply));
    assert!(!super::super::bindings::is_native_reply(&request));
    assert!(serde_json::to_value(reply).is_err());
}

#[derive(Clone, Default)]
struct HostLogCapture(Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for HostLogCapture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn capture_host_logs() -> (HostLogCapture, tracing::subscriber::DefaultGuard) {
    let capture = HostLogCapture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_writer(move || writer.clone())
        .without_time()
        .with_ansi(false)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    (capture, guard)
}
fn native_descriptor() -> microcrab_host_protocol::HostDescriptor {
    let mut value = descriptor("native-host");
    value.bridge_instance_id = "fd3b1876-791e-4d1b-9194-54ea0372beab".into();
    value
}

#[tokio::test]
async fn websocket_address_is_a_client_relay_and_is_not_dialed() {
    let root = tempfile::tempdir().unwrap();
    let configuration = config(root.path());
    let manager = Manager::new(configuration.clone()).await.unwrap();
    let owner = Principal::for_test("owner");
    let error = manager
        .connect_direct_host(
            &owner,
            super::super::direct::Connect {
                project_id: "a".into(),
                url: "ws://127.0.0.1:9/host".into(),
                token: Some("native-pair".into()),
                directory: None,
                only_if_unattached: false,
                ssh: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "host_transport_unavailable");
    assert!(
        error.message.contains("host.relay_attach"),
        "{}",
        error.message
    );
    let path = configuration.data_dir.join("host-connections.json");
    std::fs::write(
        &path,
        r#"{"a":{"owner":"owner","url":"ws://127.0.0.1:8788/host","directory":null,"credential":"secret-resume"}}"#,
    )
    .unwrap();
    let refresh = manager
        .refresh_direct_host(&owner, "a".into())
        .await
        .unwrap_err();
    assert_eq!(refresh.code, "socket_required");
    assert!(!refresh.message.contains("secret-resume"));
    manager.close().await.unwrap();
}

#[tokio::test]
async fn canonical_credential_directory_requires_exact_owned_project_pin() {
    let root = tempfile::tempdir().unwrap();
    let configuration = config(root.path());
    let manager = Manager::new(configuration.clone()).await.unwrap();
    let owner = Principal::for_test("owner");
    let url = "http://127.0.0.1:8789";
    let descriptor = native_descriptor();
    let credential_path = configuration.data_dir.join("host-connections.json");
    let saved = serde_json::to_vec(&serde_json::json!({
        "a": {"owner":"owner","url":url,"directory":".","credential":"fixture-resume-a"},
        "b": {"owner":"owner","url":url,"directory":".","credential":"fixture-resume-b"}
    }))
    .unwrap();
    std::fs::write(&credential_path, &saved).unwrap();
    let parameters = |project: &str, directory: Option<String>| super::super::direct::Connect {
        project_id: project.into(),
        url: url.into(),
        token: None,
        directory,
        only_if_unattached: false,
        ssh: None,
    };
    let canonical = parameters("a", Some(descriptor.workspace_root.clone()));
    assert!(
        manager
            .matching_credential(&owner.owner, &canonical, url)
            .await
            .unwrap()
            .is_none(),
        "an unpinned Project cannot certify canonical correspondence"
    );
    assert!(
        manager
            .matching_credential(&owner.owner, &parameters("a", Some(".".into())), url)
            .await
            .unwrap()
            .is_some(),
        "literal directory matching remains valid before a pin exists"
    );
    let pin = microcrab_storage::execution::ProjectBinding {
        project_id: "a".into(),
        owner: owner.owner.clone(),
        host_id: descriptor.host_id,
        workspace_id: descriptor.workspace_id,
        workspace_root: descriptor.workspace_root,
        descriptor_digest: descriptor.descriptor_digest,
    };
    manager.pins.pin_project(pin.clone()).await.unwrap();
    assert!(
        manager
            .matching_credential(&owner.owner, &canonical, url)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        manager
            .matching_credential("intruder", &canonical, url)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        manager
            .matching_credential(&owner.owner, &canonical, "http://127.0.0.1:8790")
            .await
            .unwrap()
            .is_none()
    );
    for directory in [
        Some("another-workspace".into()),
        Some(format!("{}/.", pin.workspace_root)),
        None,
    ] {
        assert!(
            manager
                .matching_credential(&owner.owner, &parameters("a", directory), url)
                .await
                .unwrap()
                .is_none(),
            "only the exact canonical root may replace the saved directory"
        );
    }
    let other_project = parameters("b", canonical.directory.clone());
    assert!(
        manager
            .matching_credential(&owner.owner, &other_project, url)
            .await
            .unwrap()
            .is_none(),
        "another Project cannot borrow the existing pin"
    );
    manager
        .pins
        .pin_project(microcrab_storage::execution::ProjectBinding {
            project_id: "b".into(),
            owner: "intruder".into(),
            ..pin
        })
        .await
        .unwrap();
    assert!(
        manager
            .matching_credential(&owner.owner, &other_project, url)
            .await
            .unwrap()
            .is_none(),
        "a foreign owner's pin cannot certify directory correspondence"
    );
    assert!(
        std::fs::read(&credential_path).unwrap() == saved,
        "matching must not rewrite saved credentials"
    );
    manager.close().await.unwrap();
}

pub(super) async fn attach_relay_fixture(
    manager: &Arc<Manager>,
    socket: &str,
) -> (
    super::super::direct::RelayRelease,
    tokio::task::JoinHandle<()>,
) {
    attach_relay_fixture_with_features(manager, socket, false, None, Default::default(), false)
        .await
}

async fn attach_relay_fixture_with_features(
    manager: &Arc<Manager>,
    socket: &str,
    pair_with_token: bool,
    expected_offer: Option<microcrab_host_protocol::WebTransportFeatures>,
    acknowledgment: NativeControlFeatures,
    changed_instance: bool,
) -> (
    super::super::direct::RelayRelease,
    tokio::task::JoinHandle<()>,
) {
    use super::super::direct::{Connect, RelayBytes};
    use microcrab_host_protocol::{
        decode_frame, decode_frame_with_native_control_features, encode_frame,
        encode_frame_with_native_control_features,
    };
    use tokio::sync::mpsc;
    let id = uuid::Uuid::new_v4();
    let (outbound, mut frames) = mpsc::channel::<Vec<u8>>(64);
    let (reply, inbound) = mpsc::channel::<Vec<u8>>(64);
    let relay = Arc::new(std::sync::Mutex::new(Some(RelayBytes {
        id,
        sender: reply.clone(),
    })));
    let task = tokio::spawn(async move {
        let (inspect, offer) =
            decode_frame_with_native_control_features(&frames.recv().await.unwrap()).unwrap();
        assert_eq!(
            offer,
            Default::default(),
            "inspection never offers native Control features"
        );
        let HostFrame::Inspect { request } = inspect else {
            panic!("Inspect required")
        };
        reply
            .send(
                encode_frame(&HostFrame::Inspected {
                    request_id: request.request_id,
                    result: Ok(native_descriptor()),
                })
                .unwrap(),
            )
            .await
            .unwrap();
        let (first, offer) =
            decode_frame_with_native_control_features(&frames.recv().await.unwrap()).unwrap();
        assert!(matches!(
            first,
            HostFrame::Pair { .. } | HostFrame::Resume { .. }
        ));
        if let Some(expected_offer) = expected_offer {
            assert_eq!(offer.web_transport, expected_offer);
            assert_eq!(
                offer.file_read_version,
                expected_offer.version.map(|_| FILE_READ_V1)
            );
            assert_eq!(
                matches!(first, HostFrame::Resume { .. }),
                !pair_with_token && expected_offer.version.is_some(),
            );
        }
        let mut descriptor = native_descriptor();
        if changed_instance {
            descriptor.bridge_instance_id = uuid::Uuid::new_v4().to_string();
        }
        reply
            .send(
                encode_frame_with_native_control_features(
                    &HostFrame::Hello {
                        descriptor,
                        credential: "relay-resume".into(),
                        lease_generation: "1".into(),
                    },
                    acknowledgment,
                )
                .unwrap(),
            )
            .await
            .unwrap();
        let mut file_reader = FileReadPeer::default();
        while let Some(bytes) = frames.recv().await {
            let response = match decode_frame(&bytes).unwrap() {
                HostFrame::Request {
                    request_id,
                    operation_id,
                    method: microcrab_host_protocol::HostRequest::Recovery,
                    ..
                } => HostFrame::Response {
                    request_id,
                    operation_id,
                    result: Ok(serde_json::json!([])),
                },
                HostFrame::Ping { lease_generation } => HostFrame::Pong { lease_generation },
                frame @ HostFrame::FileReadRequest { .. } => {
                    assert!(microcrab_host_protocol::file_read_v1_negotiated(
                        offer.file_read_version,
                        acknowledgment.file_read_version,
                    ));
                    assert!(!changed_instance);
                    file_reader.reply(frame)
                }
                _ => continue,
            };
            if reply.send(encode_frame(&response).unwrap()).await.is_err() {
                break;
            }
        }
    });
    let result = manager
        .attach_client_relay(
            &Principal::for_test("owner"),
            socket,
            Connect {
                project_id: "a".into(),
                url: "ws://127.0.0.1:8788/host".into(),
                token: pair_with_token.then(|| "synthetic-pair-token".into()),
                directory: None,
                only_if_unattached: false,
                ssh: None,
            },
            outbound,
            inbound,
            relay,
            id,
        )
        .instrument(tracing::info_span!(
            "host_lifecycle_test",
            request_id = "host-test-relay"
        ))
        .await
        .unwrap();
    assert_eq!(result["ready"], true);
    let witness = serde_json::from_value(result["relay_release"].clone()).unwrap();
    (witness, task)
}
pub(super) async fn assert_web_transport_features(
    manager: &Manager,
    expected_v1: bool,
    expected_pull: bool,
) {
    use microcrab_host_api::{
        OpContext,
        web_transport::{ConnectionScope, WebTransportError},
    };
    use microcrab_host_protocol::BindingScope;

    let host = manager.project_host("owner", "a").await.unwrap();
    assert_eq!(host.supports_web_transport(), expected_v1);
    let BindingScope::Project(binding) = manager.binding_scope("owner", "a").await.unwrap() else {
        panic!("fixture requires a Project binding");
    };
    if expected_v1 {
        assert_eq!(host.web_transport_binding().as_ref(), Some(&binding));
    }
    let scope = ConnectionScope {
        binding,
        session_id: "test-session".into(),
        epoch: 1,
        connection_id: "not-opened".into(),
    };
    // A proven pull reaches the exact-open fence; unsupported routes must
    // reject before checking that fence, without dispatching a pull.
    assert_eq!(
        host.ws_pull(&OpContext::default(), &scope, 1, 0).await,
        Err(if expected_pull {
            WebTransportError::Stale
        } else {
            WebTransportError::Unsupported
        })
    );
}

#[tokio::test]
async fn browser_relay_web_transport_requires_matching_authenticated_ack_for_each_route() {
    use microcrab_host_protocol::{WEB_TRANSPORT_V1, WebTransportFeatures};

    let root = tempfile::tempdir().unwrap();
    let manager = Manager::new(config(root.path())).await.unwrap();
    let absent = WebTransportFeatures::default();
    let v1 = WebTransportFeatures::V1;
    let legacy_v1 = WebTransportFeatures {
        version: v1.version,
        ws_pull: false,
    };
    let wrong_version = WebTransportFeatures {
        version: Some(WEB_TRANSPORT_V1 + 1),
        ws_pull: true,
    };
    let pull_only = WebTransportFeatures {
        version: None,
        ws_pull: true,
    };
    let ack = |web_transport, file_read_version| NativeControlFeatures {
        web_transport,
        file_read_version,
    };
    let both = ack(v1, Some(FILE_READ_V1));
    let old_peer = ack(absent, None);
    let web_only = ack(v1, Some(FILE_READ_V1 + 1));
    let file_only = ack(wrong_version, Some(FILE_READ_V1));
    let mut peers = Vec::new();
    for (socket, pair, offer, acknowledgment, changed_instance, expected) in [
        (
            "unsolicited",
            false,
            absent,
            both,
            false,
            (false, false, false),
        ),
        ("v1-pair", true, v1, both, false, (true, true, true)),
        (
            "legacy-v1-resume",
            false,
            v1,
            ack(legacy_v1, Some(FILE_READ_V1)),
            false,
            (true, false, true),
        ),
        (
            "old-peer-resume",
            false,
            v1,
            old_peer,
            false,
            (false, false, false),
        ),
        ("v1-resume", false, v1, both, false, (true, true, true)),
        (
            "wrong-file-version",
            false,
            v1,
            web_only,
            false,
            (true, true, false),
        ),
        (
            "wrong-web-version",
            false,
            v1,
            file_only,
            false,
            (false, false, true),
        ),
        (
            "pull-only-ack",
            false,
            v1,
            ack(pull_only, None),
            false,
            (false, false, false),
        ),
        (
            "changed-instance",
            false,
            v1,
            both,
            true,
            (false, false, false),
        ),
    ] {
        let (_release, task) = attach_relay_fixture_with_features(
            &manager,
            socket,
            pair,
            Some(offer),
            acknowledgment,
            changed_instance,
        )
        .await;
        let (expected_v1, expected_pull, expected_read) = expected;
        assert_web_transport_features(&manager, expected_v1, expected_pull).await;
        assert_native_file_read(&manager, expected_read).await;
        // Leave the live route installed so the next attach must replace its
        // capability, rather than observing a clean, detached HostProxy.
        peers.push(task);
    }
    manager.close().await.unwrap();
    for peer in peers {
        peer.await.unwrap();
    }
}

#[tokio::test]
async fn stale_relay_cleanup_cannot_stop_another_socket_or_attachment() {
    use super::super::direct::Connect;
    let (capture, _subscriber) = capture_host_logs();
    let root = tempfile::tempdir().unwrap();
    let manager = Manager::new(config(root.path())).await.unwrap();
    let (old_release, old_task) = attach_relay_fixture(&manager, "browser-a").await;
    let (new_release, new_task) = attach_relay_fixture(&manager, "browser-b").await;
    let old_id = old_release.relay_id;
    let new_id = new_release.relay_id;
    let principal = Principal::for_test("owner");
    let view = manager.host_state(&principal, "a").await.unwrap();
    assert_eq!(view["carrier_mode"], "browser_relay");
    assert_eq!(view["connection_generation"], new_release.relay_generation);
    assert_eq!(
        view["readiness"]["connection_generation"],
        new_release.relay_generation
    );
    assert_eq!(view["ready"], true);
    assert!(!view.to_string().contains(&new_id.to_string()));
    let (outbound, mut bridge) = tokio::sync::mpsc::channel(1);
    let (_reply, inbound) = tokio::sync::mpsc::channel(1);
    let relay = Arc::new(std::sync::Mutex::new(None));
    let error = manager
        .attach_client_relay(
            &principal,
            "browser-c",
            Connect {
                project_id: "a".into(),
                url: "ws://127.0.0.1:8788/host".into(),
                token: None,
                directory: None,
                only_if_unattached: true,
                ssh: None,
            },
            outbound,
            inbound,
            relay,
            uuid::Uuid::new_v4(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "host_route_observation_changed");
    assert!(
        bridge.recv().await.is_none(),
        "automatic resume must not send Inspect or Pair"
    );
    let host = manager.routes.lock().await.get("a").unwrap().remote.clone();
    let generation = manager.routes.lock().await.get("a").unwrap().generation;
    for witness in [
        old_release,
        super::super::direct::RelayRelease {
            relay_id: new_id,
            relay_generation: (generation + 1).to_string(),
        },
    ] {
        let release = manager
            .disconnect_direct_host(
                &Principal::for_test("owner"),
                super::super::direct::Disconnect {
                    project_id: "a".into(),
                    revoke: true,
                    relay_release: Some(witness),
                },
            )
            .await
            .unwrap();
        assert_eq!(release["disconnected"], false);
        assert!(host.is_connected());
        assert_eq!(
            manager.routes.lock().await.get("a").unwrap().generation,
            generation
        );
    }
    manager.stop_client_relay("a", "browser-a", old_id).await;
    assert!(
        host.is_connected(),
        "an old browser cannot stop the replacement"
    );
    manager.stop_client_relay("a", "browser-b", old_id).await;
    assert!(
        host.is_connected(),
        "an old id cannot stop a newer attachment on the same socket"
    );
    let released = manager
        .disconnect_direct_host(
            &Principal::for_test("owner"),
            super::super::direct::Disconnect {
                project_id: "a".into(),
                revoke: false,
                relay_release: Some(new_release),
            },
        )
        .await
        .unwrap();
    assert_eq!(released["disconnected"], true);
    assert_eq!(released["detach_requested"], false);
    assert!(!host.is_connected());
    assert!(
        config(root.path())
            .data_dir
            .join("host-connections.json")
            .exists()
    );
    manager.close().await.unwrap();
    old_task.abort();
    new_task.abort();
    let _ = old_task.await;
    let _ = new_task.await;
    let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(log.contains("host.relay_attach"), "{log}");
    assert!(log.contains("host.route_changed"), "{log}");
    assert!(
        log.contains("fd3b1876-791e-4d1b-9194-54ea0372beab"),
        "{log}"
    );
    assert!(log.contains("lease_generation=\"1\""), "{log}");
    assert!(
        log.lines().any(|line| line.contains("host.worker_stopped")
            && line.contains("stop_cancelled")
            && line.contains("host-test-relay")),
        "{log}"
    );
    for secret in ["relay-resume", "ws://127.0.0.1:8788/host"] {
        assert!(!log.contains(secret), "{log}");
    }
}

#[tokio::test]
async fn cancelled_relay_publication_keeps_exact_cleanup_witness() {
    let (capture, _subscriber) = capture_host_logs();
    use super::super::direct::{Connect, RelayBytes};
    use microcrab_host_protocol::{decode_frame, encode_frame};
    use tokio::sync::{mpsc, oneshot};
    let root = tempfile::tempdir().unwrap();
    let manager = Manager::new(config(root.path())).await.unwrap();
    let id = uuid::Uuid::new_v4();
    let (outbound, mut frames) = mpsc::channel::<Vec<u8>>(64);
    let (reply, inbound) = mpsc::channel::<Vec<u8>>(64);
    let relay = Arc::new(std::sync::Mutex::new(Some(RelayBytes {
        id,
        sender: reply.clone(),
    })));
    let (reconciling, observed) = oneshot::channel();
    let bridge = tokio::spawn(async move {
        let first = decode_frame(&frames.recv().await.unwrap()).unwrap();
        let HostFrame::Inspect { request } = first else {
            panic!("Inspect required before Pair");
        };
        assert!(!request.request_id.is_empty());
        let mut authenticated = native_descriptor();
        authenticated.bridge_instance_id = "private-instance-body".into();
        reply
            .send(
                encode_frame(&HostFrame::Inspected {
                    request_id: request.request_id,
                    result: Ok(authenticated.clone()),
                })
                .unwrap(),
            )
            .await
            .unwrap();
        let handshake = decode_frame(&frames.recv().await.unwrap()).unwrap();
        assert!(matches!(
            handshake,
            HostFrame::Pair { expected_descriptor_digest: Some(ref digest), expected_workspace_root: Some(ref root), .. }
                if digest == &authenticated.descriptor_digest && root == &authenticated.workspace_root
        ));
        reply
            .send(
                encode_frame(&HostFrame::Hello {
                    descriptor: authenticated,
                    credential: "relay-resume".into(),
                    lease_generation: "private-lease-body".into(),
                })
                .unwrap(),
            )
            .await
            .unwrap();
        while let Some(bytes) = frames.recv().await {
            if matches!(
                decode_frame(&bytes).unwrap(),
                HostFrame::Request {
                    method: microcrab_host_protocol::HostRequest::Recovery,
                    ..
                }
            ) {
                let _ = reconciling.send(());
                // Keep the intake live and leave attach_project awaiting recovery.
                while frames.recv().await.is_some() {}
                break;
            }
        }
    });
    let attaching = {
        let manager = manager.clone();
        let relay = relay.clone();
        tokio::spawn(
            async move {
                manager
                    .attach_client_relay(
                        &Principal::for_test("owner"),
                        "browser-a",
                        Connect {
                            project_id: "a".into(),
                            url: "ws://127.0.0.1:8788/host".into(),
                            token: None,
                            directory: None,
                            only_if_unattached: false,
                            ssh: None,
                        },
                        outbound,
                        inbound,
                        relay,
                        id,
                    )
                    .await
            }
            .with_current_subscriber(),
        )
    };
    tokio::time::timeout(std::time::Duration::from_secs(2), observed)
        .await
        .unwrap()
        .unwrap();
    let remote = manager.routes.lock().await.get("a").unwrap().remote.clone();
    assert!(remote.is_connected());
    attaching.abort();
    assert!(attaching.await.unwrap_err().is_cancelled());
    assert!(
        relay.lock().unwrap().is_none(),
        "canceled attach clears its byte slot"
    );
    manager.stop_client_relay("a", "browser-a", id).await;
    assert!(
        !remote.is_connected(),
        "the retained attempt identity must stop the published worker immediately"
    );
    manager.close().await.unwrap();
    bridge.abort();
    let _ = bridge.await;
    let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(log.contains("host.relay_attach"), "{log}");
    assert!(log.contains("lease_generation=\"invalid\""), "{log}");
    for secret in [
        "private-instance-body",
        "private-lease-body",
        "relay-resume",
    ] {
        assert!(!log.contains(secret), "{log}");
    }
}

#[cfg(not(feature = "grpc"))]
#[tokio::test]
async fn grpc_address_requires_the_grpc_carrier() {
    let root = tempfile::tempdir().unwrap();
    let manager = Manager::new(config(root.path())).await.unwrap();
    let error = manager
        .connect_direct_host(
            &Principal::for_test("owner"),
            super::super::direct::Connect {
                project_id: "a".into(),
                url: "http://127.0.0.1:9".into(),
                token: Some("native-pair".into()),
                directory: None,
                only_if_unattached: false,
                ssh: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "host_transport_unavailable");
    assert!(
        error
            .message
            .contains("does not include the gRPC host carrier"),
        "{}",
        error.message
    );
    manager.close().await.unwrap();
}

#[cfg(feature = "grpc")]
mod grpc_fixture {
    use super::*;
    use microcrab_host_protocol::{
        GRPC_EXECUTE_TOKEN_HEADER, GRPC_PRIVATE_FILE_HEADER, GRPC_PRIVATE_FILE_V1, HostBridge,
        HostBridgeServer, HostRequest, InspectAuthentication, TransferRef, WebTransportFeatures,
        frame_from_proto, frame_from_proto_with_native_control_features, frame_to_proto,
        frame_to_proto_with_native_control_features,
        pb::{
            self,
            private_file_frame::Body,
            private_files_server::{PrivateFiles, PrivateFilesServer},
        },
    };
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::mpsc;
    use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
    use tonic::{Request, Response, Status};

    #[derive(Clone)]
    struct Mock {
        idle_resume: bool,
        inspections: Arc<AtomicUsize>,
        attempts: Arc<AtomicUsize>,
        detaches: Arc<AtomicUsize>,
        inspected_scope: Arc<std::sync::Mutex<Option<microcrab_host_protocol::BindingScope>>>,
    }
    #[tonic::async_trait]
    impl HostBridge for Mock {
        type ControlStream = ReceiverStream<Result<microcrab_host_protocol::pb::HostFrame, Status>>;
        type ExecuteStream = ReceiverStream<Result<microcrab_host_protocol::pb::HostFrame, Status>>;
        async fn inspect(
            &self,
            request: Request<microcrab_host_protocol::pb::HostFrame>,
        ) -> Result<Response<microcrab_host_protocol::pb::HostFrame>, Status> {
            assert_eq!(
                request
                    .metadata()
                    .get("origin")
                    .and_then(|value| value.to_str().ok()),
                Some("http://127.0.0.1:4096")
            );
            let HostFrame::Inspect { request } = frame_from_proto(request.into_inner()).unwrap()
            else {
                panic!("Inspect required")
            };
            self.inspections.fetch_add(1, Ordering::SeqCst);
            let attempt = self.attempts.load(Ordering::SeqCst);
            match request.authentication {
                InspectAuthentication::Pair { token } => {
                    assert!(matches!(
                        (attempt, token.as_str()),
                        (0, "native-pair") | (3, "")
                    ));
                }
                InspectAuthentication::Resume {
                    credential,
                    expected_idle_instance,
                } => {
                    assert_eq!(
                        expected_idle_instance.as_deref(),
                        self.idle_resume
                            .then_some(native_descriptor().bridge_instance_id.as_str())
                    );
                    assert!(matches!(attempt, 1 | 2));
                    assert_eq!(credential, "private-native-resume");
                }
            }
            assert_eq!(request.scope.project_id(), Some("a"));
            assert!(request.scope.valid());
            *self.inspected_scope.lock().unwrap() = Some(request.scope);
            Ok(Response::new(
                frame_to_proto(&HostFrame::Inspected {
                    request_id: request.request_id,
                    result: Ok(native_descriptor()),
                })
                .unwrap(),
            ))
        }
        async fn control(
            &self,
            request: Request<tonic::Streaming<microcrab_host_protocol::pb::HostFrame>>,
        ) -> Result<Response<Self::ControlStream>, Status> {
            assert_eq!(
                request.metadata().get(GRPC_PRIVATE_FILE_HEADER),
                Some(&GRPC_PRIVATE_FILE_V1.parse().unwrap())
            );
            assert_eq!(
                request
                    .metadata()
                    .get("origin")
                    .and_then(|value| value.to_str().ok()),
                Some("http://127.0.0.1:4096")
            );
            let mut inbound = request.into_inner();
            let first = inbound.message().await.unwrap().expect("handshake frame");
            let attempt = self.attempts.fetch_add(1, Ordering::SeqCst);
            let (handshake, offer) = frame_from_proto_with_native_control_features(first).unwrap();
            let (scope, digest, root) = match &handshake {
                HostFrame::Pair {
                    scope,
                    expected_descriptor_digest,
                    expected_workspace_root,
                    ..
                }
                | HostFrame::Resume {
                    scope,
                    expected_descriptor_digest,
                    expected_workspace_root,
                    ..
                } => (scope, expected_descriptor_digest, expected_workspace_root),
                _ => panic!("expected Pair or Resume"),
            };
            assert_eq!(
                self.inspected_scope.lock().unwrap().take().as_ref(),
                Some(scope)
            );
            let descriptor = native_descriptor();
            assert_eq!(
                digest.as_deref(),
                Some(descriptor.descriptor_digest.as_str())
            );
            assert_eq!(root.as_deref(), Some(descriptor.workspace_root.as_str()));
            assert_eq!(
                offer.web_transport,
                if attempt == 3 {
                    WebTransportFeatures::default()
                } else {
                    WebTransportFeatures::V1
                }
            );
            assert_eq!(
                offer.file_read_version,
                (attempt != 3).then_some(FILE_READ_V1)
            );
            if attempt == 0 {
                assert!(matches!(
                    handshake,
                    HostFrame::Pair { token, directory, .. }
                        if token == "native-pair" && directory.as_deref() == Some(".")
                ));
            } else if attempt == 3 {
                assert!(matches!(handshake, HostFrame::Pair { token, .. } if token.is_empty()));
            } else {
                assert!(matches!(
                    handshake,
                    HostFrame::Resume { credential, expected_idle_instance, .. }
                        if credential == "private-native-resume" && expected_idle_instance == self.idle_resume.then(|| native_descriptor().bridge_instance_id)
                ));
            }
            let (outbound, inbound_rx) = mpsc::channel(8);
            let hello = HostFrame::Hello {
                descriptor: native_descriptor(),
                credential: "private-native-resume".into(),
                lease_generation: "1".into(),
            };
            let acknowledgment = match attempt {
                0 => WebTransportFeatures {
                    version: offer.web_transport.version,
                    ws_pull: false,
                },
                1 => offer.web_transport,
                _ => WebTransportFeatures::default(),
            };
            outbound
                .send(Ok(frame_to_proto_with_native_control_features(
                    &hello,
                    NativeControlFeatures {
                        web_transport: acknowledgment,
                        file_read_version: (attempt == 1).then_some(FILE_READ_V1),
                    },
                )
                .unwrap()))
                .await
                .unwrap();
            let detaches = self.detaches.clone();
            tokio::spawn(async move {
                let mut file_reader = FileReadPeer::default();
                while let Ok(Some(proto)) = inbound.message().await {
                    let frame = frame_from_proto(proto).unwrap();
                    match frame {
                        HostFrame::Ping { lease_generation } => {
                            let pong = HostFrame::Pong { lease_generation };
                            if outbound
                                .send(Ok(frame_to_proto(&pong).unwrap()))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                        frame @ HostFrame::FileReadRequest { .. } => {
                            assert_eq!(attempt, 1);
                            let reply = file_reader.reply(frame);
                            if outbound
                                .send(Ok(frame_to_proto(&reply).unwrap()))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                        HostFrame::Cancel { .. } => {}
                        HostFrame::Detach { .. } => {
                            detaches.fetch_add(1, Ordering::SeqCst);
                            let _ = outbound
                                .send(Err(Status::unavailable("private-control-status-body")))
                                .await;
                            break;
                        }
                        other => panic!("unexpected native control frame: {other:?}"),
                    }
                }
            });
            let mut response = Response::new(ReceiverStream::new(inbound_rx));
            response.metadata_mut().insert(
                microcrab_host_protocol::GRPC_EXECUTE_TOKEN_HEADER,
                "mock-private-execute-capability".parse().unwrap(),
            );
            // First connection is a compatible old Bridge. The upgraded
            // resumed connection negotiates without changing its durable pin.
            if attempt != 0 {
                response.metadata_mut().insert(
                    GRPC_PRIVATE_FILE_HEADER,
                    GRPC_PRIVATE_FILE_V1.parse().unwrap(),
                );
            }
            Ok(response)
        }
        async fn execute(
            &self,
            request: Request<microcrab_host_protocol::pb::HostFrame>,
        ) -> Result<Response<Self::ExecuteStream>, Status> {
            assert_eq!(
                request
                    .metadata()
                    .get(microcrab_host_protocol::GRPC_EXECUTE_TOKEN_HEADER)
                    .and_then(|value| value.to_str().ok()),
                Some("mock-private-execute-capability")
            );
            let frame = frame_from_proto(request.into_inner()).unwrap();
            let HostFrame::Request {
                request_id,
                operation_id,
                method,
                ..
            } = frame
            else {
                panic!("Execute accepts one request");
            };
            let frames = match method {
                HostRequest::Recovery => vec![HostFrame::Response {
                    request_id,
                    operation_id,
                    result: Ok(serde_json::json!([])),
                }],
                HostRequest::ReadFile { path, .. } => {
                    if path == "reject" {
                        return Err(Status::permission_denied(
                            "fixture read was rejected before dispatch",
                        ));
                    }
                    if path == "empty" {
                        let (tx, rx) = mpsc::channel(1);
                        drop(tx);
                        return Ok(Response::new(ReceiverStream::new(rx)));
                    }
                    if path == "invalid" {
                        let (tx, rx) = mpsc::channel(1);
                        tx.send(Ok(microcrab_host_protocol::pb::HostFrame { body: None }))
                            .await
                            .unwrap();
                        return Ok(Response::new(ReceiverStream::new(rx)));
                    }
                    let bytes = b"native-output";
                    let reference = TransferRef {
                        transfer_id: "native-binary".into(),
                        byte_length: bytes.len() as u64,
                        sha256: microcrab_host_protocol::sha256(bytes),
                        kind: "bytes".into(),
                    };
                    if path == "partial" {
                        vec![HostFrame::Response {
                            request_id,
                            operation_id,
                            result: Ok(serde_json::to_value(reference).unwrap()),
                        }]
                    } else {
                        vec![
                            HostFrame::Response {
                                request_id,
                                operation_id,
                                result: Ok(serde_json::to_value(reference).unwrap()),
                            },
                            HostFrame::TransferChunk {
                                transfer_id: "native-binary".into(),
                                sequence: 0,
                                data: bytes.to_vec(),
                                eof: true,
                            },
                        ]
                    }
                }
                other => panic!("unexpected native request: {other:?}"),
            };
            let (outbound, inbound_rx) = mpsc::channel(4);
            tokio::spawn(async move {
                for frame in frames {
                    if outbound
                        .send(Ok(frame_to_proto(&frame).unwrap()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
            Ok(Response::new(ReceiverStream::new(inbound_rx)))
        }
    }
    #[tonic::async_trait]
    impl PrivateFiles for Mock {
        type ReadStream = ReceiverStream<Result<pb::PrivateFileFrame, Status>>;
        async fn read(
            &self,
            request: Request<pb::PrivateFileRequest>,
        ) -> Result<Response<Self::ReadStream>, Status> {
            assert_eq!(
                request.metadata().get(GRPC_EXECUTE_TOKEN_HEADER).unwrap(),
                "mock-private-execute-capability"
            );
            assert_eq!(
                request.metadata().get("origin").unwrap(),
                "http://127.0.0.1:4096"
            );
            let request = request.into_inner();
            assert_eq!(request.lease_generation, "1");
            let scope = request.scope.unwrap();
            assert_eq!(scope.project_id, "a");
            assert!(!scope.binding_id.is_empty() && !scope.backend_id.is_empty());
            assert!(request.remaining_budget_ms > 0);
            assert_eq!(request.max_bytes, 1024);
            let bytes = b"\xff\x00native-private-binary\x80";
            let (tx, rx) = mpsc::channel(2);
            let mut digest = Sha256::digest(bytes).to_vec();
            if request.path.ends_with("corrupt") {
                digest[0] ^= 1;
            }
            tx.try_send(Ok(pb::PrivateFileFrame {
                body: Some(Body::Transfer(pb::PrivateFileTransfer {
                    operation_id: request.operation_id.clone(),
                    byte_length: bytes.len() as u32,
                    sha256: digest,
                })),
            }))
            .unwrap();
            tx.try_send(Ok(pb::PrivateFileFrame {
                body: Some(Body::Chunk(pb::TransferChunk {
                    transfer_id: request.operation_id,
                    sequence: 0,
                    data: bytes.to_vec(),
                    eof: true,
                })),
            }))
            .unwrap();
            Ok(Response::new(ReceiverStream::new(rx)))
        }
    }
    pub(super) async fn start(
        attempts: Arc<AtomicUsize>,
        detaches: Arc<AtomicUsize>,
        inspections: Arc<AtomicUsize>,
        idle_resume: bool,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mock = Mock {
            idle_resume,
            inspections,
            attempts,
            detaches,
            inspected_scope: Arc::default(),
        };
        let server = tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(HostBridgeServer::new(mock.clone()))
                .add_service(PrivateFilesServer::new(mock))
                .serve_with_incoming(TcpListenerStream::new(listener))
                .await
                .unwrap();
        });
        (url, server)
    }
}

#[cfg(feature = "grpc")]
#[tokio::test]
async fn grpc_direct_host_survives_ui_disconnect_transfers_and_resumes_after_restart() {
    use microcrab_host_api::{OpContext, PrivateFileBuffer};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (capture, _subscriber) = capture_host_logs();
    let root = tempfile::tempdir().unwrap();
    let configuration = config(root.path());
    let attempts = Arc::new(AtomicUsize::new(0));
    let detaches = Arc::new(AtomicUsize::new(0));
    let (url, server) =
        grpc_fixture::start(attempts.clone(), detaches.clone(), Arc::default(), false).await;
    let owner = Principal::for_test("owner");
    let manager = Manager::new(configuration.clone()).await.unwrap();
    let (old_relay_release, old_relay_task) = attach_relay_fixture(&manager, "old-browser").await;
    let parameters = |token| super::super::direct::Connect {
        project_id: "a".into(),
        url: url.clone(),
        token,
        directory: Some(native_descriptor().workspace_root),
        only_if_unattached: false,
        ssh: None,
    };
    let mut initial = parameters(Some("native-pair".into()));
    initial.directory = Some(".".into());
    let connected = manager
        .connect_direct_host(&owner, initial)
        .instrument(tracing::info_span!(
            "host_lifecycle_test",
            request_id = "host-test-grpc"
        ))
        .await
        .unwrap();
    assert_eq!(connected["ready"], true);
    assert_eq!(connected["transport"], "grpc");
    assert_web_transport_features(&manager, true, false).await;
    assert_native_file_read(&manager, false).await;
    assert!(connected.get("observed_existing").is_none());
    let view = manager.host_state(&owner, "a").await.unwrap();
    assert_eq!(view["carrier_mode"], "server_direct_grpc");
    assert!(view.get("observed_existing").is_none());
    assert_eq!(
        view["connection_generation"],
        connected["connection_generation"]
    );
    assert_eq!(
        view["descriptor"]["workspace_id"],
        connected["descriptor"]["workspace_id"]
    );
    assert!(view["descriptor"].get("bridge_instance_id").is_none());
    assert!(view.get("relay_release").is_none());
    assert!(!connected.to_string().contains("private-native-resume"));
    assert!(!view.to_string().contains("private-native-resume"));
    let mut automatic = parameters(None);
    automatic.only_if_unattached = true;
    let rejected = manager
        .connect_direct_host(&owner, automatic)
        .await
        .unwrap_err();
    assert_eq!(rejected.code, "host_route_observation_changed");
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    let stale = manager
        .disconnect_direct_host(
            &owner,
            super::super::direct::Disconnect {
                project_id: "a".into(),
                revoke: true,
                relay_release: Some(old_relay_release),
            },
        )
        .await
        .unwrap();
    assert_eq!(stale["disconnected"], false);
    assert_eq!(stale["detach_requested"], false);
    let routes = manager.routes.lock().await;
    let current = routes.get("a").unwrap();
    assert!(current.socket.starts_with("direct:"));
    assert!(current.remote.is_connected());
    assert!(
        !current.remote.supports_private_file_read(),
        "legacy Control did not acknowledge the lane"
    );
    assert_eq!(
        current.generation.to_string(),
        connected["connection_generation"].as_str().unwrap()
    );
    drop(routes);
    assert_eq!(detaches.load(Ordering::SeqCst), 0);
    old_relay_task.abort();
    let _ = old_relay_task.await;
    manager.detach_socket("browser-observer", None).await;
    let credential_path = configuration.data_dir.join("host-connections.json");
    let saved_before_observation = std::fs::read(&credential_path).unwrap();
    let same = manager
        .connect_direct_host(&owner, parameters(None))
        .await
        .unwrap();
    assert_eq!(same["observed_existing"], true);
    assert!(same.get("relay_release").is_none());
    assert!(
        std::fs::read(&credential_path).unwrap() == saved_before_observation,
        "canonical observation must not rewrite the saved relative directory"
    );
    assert_eq!(detaches.load(Ordering::SeqCst), 0);
    assert_eq!(
        connected["connection_generation"],
        same["connection_generation"]
    );
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        1,
        "UI reconnect observes without rotating the Host lease"
    );
    let refreshed = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        manager.refresh_direct_host(&owner, "a".into()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(refreshed["ready"], true);
    assert_eq!(refreshed["transport"], "grpc");
    assert_ne!(
        refreshed["connection_generation"],
        connected["connection_generation"]
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_web_transport_features(&manager, true, true).await;
    assert_native_file_read(&manager, true).await;
    let host = manager.project_host("owner", "a").await.unwrap();
    let remote = manager.routes.lock().await.get("a").unwrap().remote.clone();
    assert!(host.supports_private_file_read());
    assert_eq!(
        connected["descriptor"]["descriptor_digest"],
        refreshed["descriptor"]["descriptor_digest"]
    );
    let context = OpContext::default();
    let binary = host
        .read_private_file(
            "/workspace/fixture".into(),
            PrivateFileBuffer::new(1024, ()),
            &context,
        )
        .await
        .unwrap();
    assert_eq!(binary.as_bytes(), b"\xff\x00native-private-binary\x80");
    let corrupt = host
        .read_private_file(
            "/workspace/corrupt".into(),
            PrivateFileBuffer::new(1024, ()),
            &context,
        )
        .await;
    assert!(matches!(corrupt, Err(error) if error.to_string().contains("integrity")));
    assert_eq!(
        host.read_file("out.txt".into(), 1024, CancellationToken::new())
            .await
            .unwrap(),
        b"native-output"
    );
    for (path, expected) in [
        ("reject", "fixture read was rejected before dispatch"),
        ("empty", "ended before its response"),
        ("partial", "ended before the declared transfer EOF"),
        ("invalid", "Host frame has no body"),
    ] {
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            host.read_file(path.into(), 1024, CancellationToken::new()),
        )
        .await
        .expect("stream failure must not wait for the operation deadline")
        .unwrap_err();
        assert!(error.to_string().contains(expected), "{path}: {error}");
        assert!(remote.is_connected());
        assert!(
            remote.is_ready(),
            "a read failure must not fence unrelated workspace work"
        );
    }
    assert!(
        manager
            .connect_direct_host(&Principal::for_test("intruder"), parameters(None))
            .await
            .is_err()
    );
    manager.close().await.unwrap();
    drop(host);
    drop(remote);
    drop(manager);
    let manager = Manager::new(configuration).await.unwrap();
    let resumed = manager
        .connect_direct_host(&owner, parameters(None))
        .await
        .unwrap();
    assert_eq!(resumed["ready"], true);
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert_web_transport_features(&manager, false, false).await;
    assert_native_file_read(&manager, false).await;
    manager
        .disconnect_direct_host(
            &owner,
            super::super::direct::Disconnect {
                project_id: "a".into(),
                revoke: true,
                relay_release: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(detaches.load(Ordering::SeqCst), 1);
    assert_eq!(
        manager
            .refresh_direct_host(&owner, "a".into())
            .await
            .unwrap_err()
            .code,
        "pairing_required"
    );
    let tokenless = manager
        .connect_direct_host(&owner, parameters(None))
        .await
        .unwrap();
    assert_eq!(tokenless["ready"], true);
    assert_eq!(attempts.load(Ordering::SeqCst), 4);
    manager.close().await.unwrap();
    server.abort();
    let _ = server.await;
    let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    for event in [
        "host.connect",
        "observe_existing",
        "dial_new",
        "host.disconnect",
        "host.route_changed",
    ] {
        assert!(log.contains(event), "{event}: {log}");
    }
    assert!(
        log.contains("fd3b1876-791e-4d1b-9194-54ea0372beab"),
        "{log}"
    );
    assert!(log.contains("old_lease_generation=\"1\""), "{log}");
    assert!(
        log.lines().any(|line| line.contains("host.worker_stopped")
            && line.contains("stop_cancelled")
            && line.contains("host-test-grpc")),
        "{log}"
    );
    assert!(log.contains("reader_err"), "{log}");
    assert!(log.contains("gRPC host control stream failed"), "{log}");
    for secret in [
        "native-pair",
        "private-native-resume",
        "mock-private-execute-capability",
        "private-control-status-body",
        &url,
        "native-output",
    ] {
        assert!(!log.contains(secret), "{secret}: {log}");
    }
}

#[cfg(feature = "grpc")]
#[tokio::test]
async fn grpc_project_session_cold_open_restores_exact_pins_without_provider_traffic() {
    use crate::manager::{host_shell_fixture, typed_agent_fixture};
    use microcrab_storage::{execution::ProjectBinding, history::FileJournal};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let root = tempfile::tempdir().unwrap();
    let mut configuration = config(root.path());
    configuration.storage = crate::config::Storage::File;
    let catalog = r#"[{"name":"cold-open","modes":[{"name":"execute","role":"both"}],"variables":{},"tools":[{"name":"echo","description":"fixture","parameters":{"type":"object"}}]}]"#;
    let source = host_shell_fixture::shell_component_source(false, catalog, 0);
    let bytes = typed_agent_fixture::component(&source, catalog);
    let component = microcrab_host_protocol::sha256(&bytes);
    let path = root.path().join("cold-open.wasm");
    std::fs::write(&path, bytes).unwrap();
    configuration.agent = Some(crate::config::Agent {
        path,
        name: Some("cold-open".into()),
        mode: Some("execute".into()),
        restore_only: false,
    });

    let provider_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    configuration.provider.endpoint = format!(
        "http://{}/v1/chat/completions",
        provider_listener.local_addr().unwrap()
    );
    let provider_requests = Arc::new(AtomicUsize::new(0));
    let provider = {
        let requests = provider_requests.clone();
        let router = axum::Router::new().fallback(move || {
            let requests = requests.clone();
            async move {
                requests.fetch_add(1, Ordering::SeqCst);
                axum::http::StatusCode::BAD_REQUEST
            }
        });
        tokio::spawn(async move { axum::serve(provider_listener, router).await.unwrap() })
    };
    let attempts = Arc::new(AtomicUsize::new(0));
    let inspections = Arc::new(AtomicUsize::new(0));
    let (url, bridge) =
        grpc_fixture::start(attempts.clone(), Arc::default(), inspections.clone(), true).await;
    let owner = Principal::for_test("owner");
    let descriptor = native_descriptor();
    let connect = |token, directory: &str| super::super::direct::Connect {
        project_id: "a".into(),
        url: url.clone(),
        token,
        directory: Some(directory.into()),
        only_if_unattached: false,
        ssh: None,
    };
    let command = |method: &str, session_id: Option<&str>, params: Value| {
        serde_json::from_value::<microcrab_protocol::application::Command>(json!({
            "v":1,"type":"command","request_id":uuid::Uuid::new_v4().to_string(),
            "method":method,"session_id":session_id,"params":params,
        }))
        .unwrap()
    };

    let manager = Manager::new(configuration.clone()).await.unwrap();
    let paired = manager
        .connect_direct_host(&owner, connect(Some("native-pair".into()), "."))
        .await
        .unwrap();
    assert_eq!(paired["ready"], true);
    assert_eq!(paired["transport"], "grpc");
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    let scope = manager.binding_scope(&owner.owner, "a").await.unwrap();
    let created = manager
        .command(
            &owner,
            &command(
                commands::SESSION_CREATE,
                None,
                json!({
                    "project_id":"a","component":component,
                    "operation_id":uuid::Uuid::new_v4().to_string(),
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(created["component"], component);
    let id = created["id"].as_str().unwrap();
    let project = ProjectBinding {
        project_id: "a".into(),
        owner: owner.owner.clone(),
        host_id: descriptor.host_id,
        workspace_id: descriptor.workspace_id,
        workspace_root: descriptor.workspace_root,
        descriptor_digest: descriptor.descriptor_digest,
    };
    let pin = manager.pins.session(id).await.unwrap().unwrap();
    assert_eq!(
        manager.pins.project("a").await.unwrap().as_ref(),
        Some(&project)
    );
    assert_eq!(pin.project, project);
    assert_eq!(pin.session_id, id);
    assert_eq!(pin.component_digest.as_deref(), Some(component.as_str()));
    assert_eq!(pin.discovery_digest.len(), 64);

    // Complete the fixture's effect-free initialization through the normal executor gate.
    let tools = manager.client_tools(id).await.unwrap();
    manager
        .client_tool_command(
            &owner,
            "cold-open-socket",
            &command(
                commands::CLIENT_TOOLS_BIND,
                Some(id),
                json!({"client_id":"cold-open-browser","catalog_digest":tools.snapshot().await.catalog_digest}),
            ),
        )
        .await
        .unwrap();
    manager
        .command(
            &owner,
            &command(commands::SESSION_OPEN, Some(id), json!({})),
        )
        .await
        .unwrap();
    let checkpoint = manager
        .command(
            &owner,
            &command(commands::CHECKPOINT_CREATE, Some(id), json!({})),
        )
        .await
        .unwrap();
    assert!(checkpoint["cursor"]["checkpoint_id"].is_string());
    manager.close().await.unwrap();
    drop((tools, manager));

    // Shutdown can write a terminal checkpoint. Compare the durable head selected for open.
    let directory = configuration.data_dir.join("sessions").join(id);
    let saved = FileJournal::inspect_head(directory).await.unwrap().unwrap();
    configuration.agent.as_mut().unwrap().restore_only = true;
    let manager = Manager::new(configuration.clone()).await.unwrap();
    let inspection = manager
        .command(
            &owner,
            &command(commands::STATE_INSPECTION, Some(id), json!({})),
        )
        .await
        .unwrap();
    assert_eq!(
        inspection["witness"]["checkpoint_id"],
        saved.cursor.checkpoint_id
    );
    assert_eq!(inspections.load(Ordering::SeqCst), 1);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert!(super::super::settings::active(&manager, id).await.is_none());
    let record = manager.record("owner", id).await.unwrap();
    let restored = Box::pin(manager.activate_delivery(record)).await.unwrap();
    assert!(restored.session.agent_initialization_complete());
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(
        manager.binding_scope(&owner.owner, "a").await.unwrap(),
        scope
    );
    let catalog = manager
        .command(
            &owner,
            &command(commands::AGENT_CATALOG, None, json!({"project_id":"a"})),
        )
        .await
        .unwrap();
    assert_eq!(catalog["items"], json!([]));
    assert_eq!(provider_requests.load(Ordering::SeqCst), 0);

    let opened = manager
        .command(
            &owner,
            &command(commands::SESSION_OPEN, Some(id), json!({})),
        )
        .await
        .unwrap();
    assert_eq!(opened["session"]["id"], id);
    assert_eq!(opened["session"]["project_id"], "a");
    assert_eq!(opened["session"]["agent"], "cold-open");
    assert_eq!(opened["session"]["mode"], "execute");
    assert_eq!(opened["session"]["component"], component);
    let restored = super::super::settings::active(&manager, id).await.unwrap();
    assert!(restored.session.agent_initialization_complete());
    assert_eq!(
        restored.journal.cursor().await.as_ref(),
        Some(&saved.cursor)
    );
    assert_eq!(
        serde_json::to_value(restored.session.context_snapshot().unwrap()).unwrap(),
        serde_json::to_value(&saved.checkpoint.recover.context).unwrap(),
    );
    assert_eq!(manager.pins.session(id).await.unwrap().as_ref(), Some(&pin));
    assert_eq!(
        manager.pins.project("a").await.unwrap().as_ref(),
        Some(&project)
    );
    assert_eq!(provider_requests.load(Ordering::SeqCst), 0);
    manager
        .disconnect_direct_host(
            &owner,
            super::super::direct::Disconnect {
                project_id: "a".into(),
                revoke: false,
                relay_release: None,
            },
        )
        .await
        .unwrap();
    manager.close().await.unwrap();
    drop((restored, manager));
    let manager = Manager::new(configuration).await.unwrap();
    let record = manager.record("owner", id).await.unwrap();
    let refused = Box::pin(manager.activate_delivery(record))
        .await
        .err()
        .unwrap();
    assert_eq!(refused.code, "host_detached");
    assert_eq!(inspections.load(Ordering::SeqCst), 2);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert!(super::super::settings::active(&manager, id).await.is_none());
    manager.close().await.unwrap();
    provider.abort();
    bridge.abort();
    let _ = provider.await;
    let _ = bridge.await;
}
