use super::*;
use crate::{Bridge, session::negotiate_control};
use microcrab_host_protocol::{
    BindingScope, FILE_READ_V1, MAX_TRANSFER_BYTES, NativeControlFeatures,
};
use std::time::{Duration, Instant};

fn pair(token: String) -> HostFrame {
    HostFrame::Pair {
        token,
        scope: BindingScope::project("backend".into(), "binding".into(), "project".into()),
        directory: None,
        expected_host_id: None,
        expected_workspace_id: None,
        expected_descriptor_digest: None,
        expected_workspace_root: None,
    }
}

async fn live(bridge: &Arc<Bridge>, hello: HostFrame) -> (Arc<Live>, mpsc::Receiver<HostFrame>) {
    let HostFrame::Hello {
        lease_generation,
        descriptor,
        ..
    } = hello
    else {
        panic!("expected Hello")
    };
    assert_eq!(
        descriptor.descriptor_digest,
        bridge.descriptor.descriptor_digest
    );
    let offer = NativeControlFeatures {
        file_read_version: Some(FILE_READ_V1),
        ..Default::default()
    };
    let (ack, features) = negotiate_control(bridge, &lease_generation, offer)
        .await
        .unwrap();
    assert_eq!(ack, offer);
    let (control, replies) = mpsc::channel(MAX_PENDING_REQUESTS);
    let (chunks, _) = mpsc::channel(1);
    let (diagnostics, _) = mpsc::channel(1);
    let live = Live::new(
        bridge.clone(),
        lease_generation,
        control,
        chunks,
        diagnostics,
        false,
        (false, false, features),
    );
    (live, replies)
}

async fn request(live: &Arc<Live>, read_id: [u8; 16], request: FileReadRequest) {
    assert!(matches!(
        live.on_control(HostFrame::FileReadRequest {
            read_id,
            lease_generation: live.generation.clone(),
            request,
        })
        .await,
        ControlDecision::Continue
    ));
}

async fn reply(
    live: &Live,
    replies: &mut mpsc::Receiver<HostFrame>,
    id: [u8; 16],
) -> FileReadReply {
    let frame = tokio::time::timeout(Duration::from_secs(5), replies.recv())
        .await
        .unwrap()
        .unwrap();
    let HostFrame::FileReadReply {
        read_id,
        lease_generation,
        reply,
    } = frame
    else {
        panic!("expected file read reply")
    };
    assert_eq!(read_id, id);
    assert_eq!(lease_generation, live.generation);
    reply
}

async fn open(live: &Arc<Live>, replies: &mut mpsc::Receiver<HostFrame>, id: [u8; 16], path: &str) {
    request(live, id, FileReadRequest::Open { path: path.into() }).await;
    assert!(matches!(
        reply(live, replies, id).await,
        FileReadReply::Opened(Ok(()))
    ));
}

#[tokio::test]
async fn native_file_read_streams_bounded_pulls_to_explicit_eof() {
    let dir = tempfile::tempdir().unwrap();
    let len = (MAX_TRANSFER_BYTES + MAX_CHUNK_BYTES + 7) as u64;
    std::fs::File::create(dir.path().join("source.bin"))
        .unwrap()
        .set_len(len)
        .unwrap();
    let (bridge, token) = Bridge::open(dir.path()).unwrap();
    let (live, mut replies) = live(&bridge, bridge.authenticate(pair(token)).await.unwrap()).await;
    let id = [1; 16];
    open(&live, &mut replies, id, "source.bin").await;
    let wrong_offset = (1u64 << 53) + 1;
    request(
        &live,
        id,
        FileReadRequest::Pull {
            offset: wrong_offset,
        },
    )
    .await;
    assert!(
        matches!(reply(&live, &mut replies, id).await, FileReadReply::Pulled {
        offset, result: Err(WireError { code: ErrorCode::Conflict, .. }),
    } if offset == wrong_offset)
    );
    let zeros = [0; MAX_CHUNK_BYTES];
    let mut offset = 0;
    let mut ping_at = Instant::now() + Duration::from_secs(2);
    loop {
        if Instant::now() >= ping_at {
            assert!(matches!(
                live.on_control(HostFrame::Ping {
                    lease_generation: live.generation.clone()
                })
                .await,
                ControlDecision::Continue
            ));
            assert!(matches!(replies.recv().await, Some(HostFrame::Pong { .. })));
            ping_at = Instant::now() + Duration::from_secs(2);
        }
        request(&live, id, FileReadRequest::Pull { offset }).await;
        match reply(&live, &mut replies, id).await {
            FileReadReply::Pulled {
                offset: actual,
                result: Ok(FileReadPart::Data(data)),
            } => {
                assert_eq!(actual, offset);
                assert!(!data.is_empty() && data.len() <= MAX_CHUNK_BYTES);
                assert_eq!(data.as_slice(), &zeros[..data.len()]);
                offset += data.len() as u64;
                assert!(offset <= len);
            }
            FileReadReply::Pulled {
                offset: actual,
                result: Ok(FileReadPart::Eof),
            } => {
                assert_eq!(actual, offset);
                assert_eq!(offset, len);
                break;
            }
            other => panic!("unexpected file read reply: {other:?}"),
        }
    }
    request(&live, id, FileReadRequest::Retire).await;
    assert!(matches!(
        reply(&live, &mut replies, id).await,
        FileReadReply::Retired
    ));
    live.shutdown("test complete").await;
}

#[tokio::test]
async fn native_file_read_retire_joins_and_releases_capacity() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::File::create(dir.path().join("source.bin"))
        .unwrap()
        .set_len(8 * MAX_CHUNK_BYTES as u64)
        .unwrap();
    let (bridge, token) = Bridge::open(dir.path()).unwrap();
    let (live, mut replies) = live(&bridge, bridge.authenticate(pair(token)).await.unwrap()).await;
    let id = [1; 16];
    let slots = bridge.file_read_slots.clone();
    let held = slots
        .clone()
        .try_acquire_many_owned((MAX_PENDING_REQUESTS - 1) as u32)
        .unwrap();
    // Do not wait for Opened before sending Pull and Retire. The reservation
    // must already exist on this ordered stream, even before NativeHost runs.
    request(
        &live,
        id,
        FileReadRequest::Open {
            path: "source.bin".into(),
        },
    )
    .await;
    request(&live, id, FileReadRequest::Pull { offset: 0 }).await;
    request(&live, id, FileReadRequest::Retire).await;
    request(&live, id, FileReadRequest::Retire).await;
    assert_eq!(slots.available_permits(), 0);
    let next = [2; 16];
    request(
        &live,
        next,
        FileReadRequest::Open {
            path: "absent".into(),
        },
    )
    .await;
    assert!(matches!(
        reply(&live, &mut replies, id).await,
        FileReadReply::Opened(Ok(()))
    ));
    assert!(matches!(
        reply(&live, &mut replies, next).await,
        FileReadReply::Opened(Err(WireError {
            code: ErrorCode::Limit,
            ..
        }))
    ));
    for _ in 0..2 {
        assert!(matches!(
            reply(&live, &mut replies, id).await,
            FileReadReply::Retired
        ));
    }
    assert_eq!(slots.available_permits(), 1);
    request(&live, id, FileReadRequest::Retire).await;
    assert!(matches!(
        reply(&live, &mut replies, id).await,
        FileReadReply::Retired
    ));
    open(&live, &mut replies, next, "absent").await;
    request(&live, next, FileReadRequest::Pull { offset: 0 }).await;
    assert!(matches!(
        reply(&live, &mut replies, next).await,
        FileReadReply::Pulled {
            offset: 0,
            result: Err(WireError {
                code: ErrorCode::NotFound,
                ..
            }),
        }
    ));
    request(&live, next, FileReadRequest::Retire).await;
    assert!(matches!(
        reply(&live, &mut replies, next).await,
        FileReadReply::Retired
    ));
    let parked = [3; 16];
    open(&live, &mut replies, parked, "source.bin").await;
    request(&live, parked, FileReadRequest::Pull { offset: 0 }).await;
    assert!(matches!(
        reply(&live, &mut replies, parked).await,
        FileReadReply::Pulled {
            offset: 0,
            result: Ok(FileReadPart::Data(_)),
        }
    ));
    request(&live, parked, FileReadRequest::Retire).await;
    assert!(matches!(
        reply(&live, &mut replies, parked).await,
        FileReadReply::Retired
    ));
    // The src worker holds NativeHost's workspace read lock during delivery.
    // This exclusive operation also checks that retirement unblocked it.
    tokio::time::timeout(
        Duration::from_secs(5),
        bridge
            .host
            .mkdir(&OpContext::default(), Path::new("after-retire"), false),
    )
    .await
    .unwrap()
    .unwrap();
    live.shutdown("test complete").await;
    drop(held);
    assert_eq!(slots.available_permits(), MAX_PENDING_REQUESTS);
}

#[tokio::test]
async fn native_file_read_replaced_or_expired_route_keeps_new_identity_live() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("source.bin"), vec![42; 8 * MAX_CHUNK_BYTES]).unwrap();
    let (bridge, _) = Bridge::open_with_options(dir.path(), true, Some("token".into())).unwrap();
    let (old, mut old_replies) = live(
        &bridge,
        bridge.authenticate(pair("token".into())).await.unwrap(),
    )
    .await;
    let id = [1; 16];
    open(&old, &mut old_replies, id, "source.bin").await;
    let replacement = bridge.authenticate(pair("token".into())).await.unwrap();
    bridge.authority.lock().await.lease_deadline = Instant::now() + Duration::from_secs(2);
    let (new, mut new_replies) = live(&bridge, replacement).await;
    tokio::time::timeout(Duration::from_secs(5), old.route_stopped())
        .await
        .unwrap();
    open(&new, &mut new_replies, id, "source.bin").await;
    old.shutdown("replaced").await;
    assert!(new.lease_ok().await);
    request(&new, id, FileReadRequest::Pull { offset: 0 }).await;
    assert!(matches!(
        reply(&new, &mut new_replies, id).await,
        FileReadReply::Pulled {
            offset: 0,
            result: Ok(FileReadPart::Data(_))
        }
    ));
    tokio::time::timeout(Duration::from_secs(5), new.route_stopped())
        .await
        .unwrap();
    assert!(!new.lease_ok().await);
    new.shutdown("expired").await;
    assert_eq!(
        bridge.file_read_slots.available_permits(),
        MAX_PENDING_REQUESTS
    );
}

#[tokio::test]
async fn native_file_read_rejects_a_second_pending_pull() {
    let dir = tempfile::tempdir().unwrap();
    let (bridge, token) = Bridge::open(dir.path()).unwrap();
    let (live, mut replies) = live(&bridge, bridge.authenticate(pair(token)).await.unwrap()).await;
    let id = [1; 16];
    open(&live, &mut replies, id, "absent").await;
    // These Control dispatches run in order before the worker can publish.
    request(&live, id, FileReadRequest::Pull { offset: 0 }).await;
    assert!(matches!(
        live.on_control(HostFrame::FileReadRequest {
            read_id: id,
            lease_generation: live.generation.clone(),
            request: FileReadRequest::Pull { offset: 0 },
        })
        .await,
        ControlDecision::Stop("file_read_pull_already_pending")
    ));
    live.shutdown("invalid pipelined pull").await;
    assert_eq!(
        bridge.file_read_slots.available_permits(),
        MAX_PENDING_REQUESTS
    );
}
