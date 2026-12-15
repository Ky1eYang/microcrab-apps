use super::*;
use microcrab_host_api::web_transport::ConnectionScope;
use tokio_tungstenite::{
    accept_async, client_async, tungstenite::Message as ClientMessage,
    tungstenite::client::IntoClientRequest,
};

#[tokio::test]
async fn relayed_inspect_stays_legacy_and_authenticated_resume_drops_old_socket() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("source.bin"), b"native").unwrap();
    let (bridge, token) = BridgeService::open(root.path(), &[], true, None).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let server = tokio::spawn(serve(bridge.clone(), listener, origin.clone()));
    let connect = || async {
        let mut request = format!("ws://{addr}/host").into_client_request().unwrap();
        request
            .headers_mut()
            .insert("origin", origin.parse().unwrap());
        client_async(request, tokio::net::TcpStream::connect(addr).await.unwrap())
            .await
            .unwrap()
            .0
    };
    let mut relay = connect().await;
    let binding = BindingScope::project("backend".into(), "binding".into(), "project".into());
    let pair = HostFrame::Pair {
        token: token.unwrap(),
        scope: binding.clone(),
        directory: None,
        expected_host_id: None,
        expected_workspace_id: None,
        expected_descriptor_digest: None,
        expected_workspace_root: None,
    };
    let inspect = HostFrame::Inspect {
        request: InspectRequest::new("inspect".into(), &pair).unwrap(),
    };
    relay
        .send(ClientMessage::Binary(
            encode_frame(&inspect).unwrap().into(),
        ))
        .await
        .unwrap();
    let ClientMessage::Binary(bytes) = relay.next().await.unwrap().unwrap() else {
        panic!("inspection required")
    };
    let (reply, ack) = decode_frame_with_native_control_features(&bytes).unwrap();
    assert_eq!(ack, NativeControlFeatures::default());
    let HostFrame::Inspected {
        result: Ok(inspected),
        ..
    } = reply
    else {
        panic!("inspection required")
    };
    relay
        .send(ClientMessage::Binary(
            encode_frame_with_web_transport_version(&pair, Some(WEB_TRANSPORT_V1))
                .unwrap()
                .into(),
        ))
        .await
        .unwrap();
    let ClientMessage::Binary(bytes) = relay.next().await.unwrap().unwrap() else {
        panic!("Hello required")
    };
    let (reply, ack) = decode_frame_with_web_transport_features(&bytes).unwrap();
    assert_eq!(
        ack,
        WebTransportFeatures {
            version: Some(WEB_TRANSPORT_V1),
            ws_pull: false
        }
    );
    let HostFrame::Hello {
        credential,
        lease_generation,
        descriptor,
    } = reply
    else {
        panic!("Hello required")
    };
    assert_eq!(descriptor.descriptor_digest, inspected.descriptor_digest);
    let BindingScope::Project(project) = binding.clone() else {
        unreachable!()
    };
    let scope = ConnectionScope {
        binding: project,
        session_id: "fixture".into(),
        epoch: 1,
        connection_id: "live".into(),
    };
    let peer = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/echo", peer.local_addr().unwrap());
    let upstream =
        tokio::spawn(async move { accept_async(peer.accept().await.unwrap().0).await.unwrap() });
    let call = HostFrame::Request {
        request_id: "web".into(),
        operation_id: "web-op".into(),
        lease_generation,
        remaining_budget_ms: 2000,
        method: HostRequest::WebTransport(WebTransportRequest::WsOpen { scope, url }),
    };
    relay
        .send(ClientMessage::Binary(encode_frame(&call).unwrap().into()))
        .await
        .unwrap();
    let ClientMessage::Binary(bytes) = tokio::time::timeout(Duration::from_secs(2), relay.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
    else {
        panic!("result required")
    };
    assert!(
        matches!(decode_frame(&bytes).unwrap(), HostFrame::Response { result: Ok(value), .. } if value.is_null())
    );
    let mut upstream = upstream.await.unwrap();
    let mut replacement = connect().await;
    let resume = HostFrame::Resume {
        expected_idle_instance: None,
        credential,
        scope: binding,
        directory: None,
        expected_host_id: None,
        expected_workspace_id: None,
        expected_descriptor_digest: Some(descriptor.descriptor_digest),
        expected_workspace_root: None,
    };
    let offer = NativeControlFeatures {
        web_transport: WebTransportFeatures::V1,
        file_read_version: Some(FILE_READ_V1),
    };
    replacement
        .send(ClientMessage::Binary(
            encode_frame_with_native_control_features(&resume, offer)
                .unwrap()
                .into(),
        ))
        .await
        .unwrap();
    let ClientMessage::Binary(bytes) = replacement.next().await.unwrap().unwrap() else {
        panic!("resume Hello required")
    };
    let (reply, ack) = decode_frame_with_native_control_features(&bytes).unwrap();
    let HostFrame::Hello {
        lease_generation, ..
    } = reply
    else {
        panic!("resume Hello required")
    };
    assert_eq!(ack, offer);
    let read_id = *uuid::Uuid::new_v4().as_bytes();
    for request in [
        FileReadRequest::Open {
            path: "source.bin".into(),
        },
        FileReadRequest::Pull { offset: 0 },
        FileReadRequest::Retire,
    ] {
        let frame = HostFrame::FileReadRequest {
            read_id,
            lease_generation: lease_generation.clone(),
            request: request.clone(),
        };
        replacement
            .send(ClientMessage::Binary(encode_frame(&frame).unwrap().into()))
            .await
            .unwrap();
        let ClientMessage::Binary(bytes) =
            tokio::time::timeout(Duration::from_secs(5), replacement.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
        else {
            panic!("file read reply required")
        };
        let HostFrame::FileReadReply {
            read_id: actual,
            lease_generation: generation,
            reply,
        } = decode_frame(&bytes).unwrap()
        else {
            panic!("file read reply required")
        };
        assert_eq!(actual, read_id);
        assert_eq!(generation, lease_generation);
        match (request, reply) {
            (FileReadRequest::Open { .. }, FileReadReply::Opened(Ok(())))
            | (FileReadRequest::Retire, FileReadReply::Retired) => (),
            (
                FileReadRequest::Pull { offset: 0 },
                FileReadReply::Pulled {
                    offset: 0,
                    result: Ok(FileReadPart::Data(data)),
                },
            ) => assert_eq!(data.as_slice(), b"native"),
            (_, reply) => panic!("unexpected file read reply: {reply:?}"),
        }
    }
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(2), upstream.next())
            .await
            .unwrap(),
        None | Some(Err(_))
    ));
    server.abort();
}
