use super::*;
use microcrab_host_protocol::{
    FILE_READ_V1, FileReadPart, FileReadReply, FileReadRequest, NativeControlFeatures,
};

#[tokio::test]
async fn grpc_native_file_read_requires_negotiated_control() {
    let read_id = *uuid::Uuid::new_v4().as_bytes();
    for (requires_token, version, expected) in [
        (false, Some(FILE_READ_V1), None),
        (true, Some(FILE_READ_V1 + 1), None),
        (true, Some(FILE_READ_V1), Some(FILE_READ_V1)),
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("source.bin"), b"native").unwrap();
        let (channel, server) = start_channel(dir.path(), requires_token).await;
        let mut client = HostBridgeClient::new(channel);
        let (sender, rx) = mpsc::channel(8);
        let pair = HostFrame::Pair {
            token: "pair-secret".into(),
            scope: BindingScope::project("backend".into(), "binding".into(), "project".into()),
            directory: None,
            expected_host_id: None,
            expected_workspace_id: None,
            expected_descriptor_digest: None,
            expected_workspace_root: None,
        };
        sender
            .send(
                frame_to_proto_with_native_control_features(
                    &pair,
                    NativeControlFeatures {
                        file_read_version: version,
                        ..Default::default()
                    },
                )
                .unwrap(),
            )
            .await
            .unwrap();
        let mut control = Request::new(ReceiverStream::new(rx));
        control
            .metadata_mut()
            .insert("origin", ORIGIN.parse().unwrap());
        let response = client.control(control).await.unwrap();
        let capability = response
            .metadata()
            .get(GRPC_EXECUTE_TOKEN_HEADER)
            .unwrap()
            .clone();
        let mut stream = response.into_inner();
        let (hello, features) =
            frame_from_proto_with_native_control_features(stream.message().await.unwrap().unwrap())
                .unwrap();
        assert_eq!(features.file_read_version, expected);
        let HostFrame::Hello {
            lease_generation, ..
        } = hello
        else {
            panic!("expected Hello")
        };
        let open = HostFrame::FileReadRequest {
            read_id,
            lease_generation: lease_generation.clone(),
            request: FileReadRequest::Open {
                path: "source.bin".into(),
            },
        };
        let mut execute = Request::new(frame_to_proto(&open).unwrap());
        execute
            .metadata_mut()
            .insert("origin", ORIGIN.parse().unwrap());
        execute
            .metadata_mut()
            .insert(GRPC_EXECUTE_TOKEN_HEADER, capability);
        assert_eq!(
            client.execute(execute).await.unwrap_err().code(),
            tonic::Code::InvalidArgument
        );
        sender.send(frame_to_proto(&open).unwrap()).await.unwrap();
        let next = tokio::time::timeout(Duration::from_secs(5), stream.message())
            .await
            .unwrap()
            .unwrap();
        if expected.is_some() {
            assert!(
                matches!(frame_from_proto(next.unwrap()).unwrap(), HostFrame::FileReadReply {
                read_id: actual, reply: FileReadReply::Opened(Ok(())), ..
            } if actual == read_id)
            );
            let pull = HostFrame::FileReadRequest {
                read_id,
                lease_generation,
                request: FileReadRequest::Pull { offset: 0 },
            };
            sender.send(frame_to_proto(&pull).unwrap()).await.unwrap();
            let next = tokio::time::timeout(Duration::from_secs(5), stream.message())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(
                matches!(frame_from_proto(next).unwrap(), HostFrame::FileReadReply {
                read_id: actual, reply: FileReadReply::Pulled { offset: 0, result: Ok(FileReadPart::Data(data)) }, ..
            } if actual == read_id && data.as_slice() == b"native")
            );
        } else {
            assert!(next.is_none());
        }
        drop(sender);
        drop(stream);
        drop(client);
        server.abort();
        let _ = server.await;
    }
}
