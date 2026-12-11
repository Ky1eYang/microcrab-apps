//! Raw upload route admission and the complete upload/reference/turn/history path.
use super::*;
use crate::manager::SessionRuntimeEvent;
use futures_util::StreamExt;
use microcrab_protocol::{ImageSource, InputPart};
use microcrab_generate_transport::ContentItem;
use sha2::{Digest, Sha256};

struct AttachmentClient(Vec<u8>);
#[async_trait::async_trait]
impl microcrab_session::Client for AttachmentClient {
    async fn complete(
        &self,
        content: &microcrab_generate_transport::Content,
        _: &dyn microcrab_auditor::Auditor,
        _: &dyn microcrab_auditor::VariableView,
        _: tokio_util::sync::CancellationToken,
    ) -> Result<microcrab_protocol::Response, microcrab_generate_transport::Error> {
        assert!(
            content.items.iter().any(|item| {
                let ContentItem::User { parts, .. } = item else {
                    return false;
                };
                parts.iter().any(|part| {
                    matches!(part, InputPart::Image {
                        source: ImageSource::Data { media_type, data },
                    } if media_type == "image/png" && data.as_slice() == self.0.as_slice())
                })
            }),
            "the model should receive the exact uploaded PNG bytes"
        );
        Ok(microcrab_protocol::Response {
            provider_metadata: None,
            content: "attachment resolved".into(),
            tool_calls: vec![],
            usage: Default::default(),
        })
    }
}
pub(super) fn png() -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR4nGP4/x8AAwAB//wl3FEAAAAASUVORK5CYII=")
        .unwrap()
}

fn png_with_text(length: u32, text_chunk_crc: u32) -> Vec<u8> {
    let mut image = png();
    let end = image.split_off(image.len() - 12); // IEND
    let keyword = b"Description\0";
    image.extend_from_slice(&(length + keyword.len() as u32).to_be_bytes());
    image.extend_from_slice(b"tEXt");
    image.extend_from_slice(keyword);
    image.resize(image.len() + length as usize, b'a');
    image.extend_from_slice(&text_chunk_crc.to_be_bytes());
    image.extend_from_slice(&end);
    image
}

async fn fixture_with_frame(
    frame_bytes: usize,
    client: Option<Arc<dyn microcrab_session::Client>>,
) -> Fixture {
    #[cfg(feature = "storage-sqlite")]
    let storage = crate::config::Storage::Sqlite;
    #[cfg(not(feature = "storage-sqlite"))]
    let storage = crate::config::Storage::File;
    Fixture::with_storage_and_frame(true, client, storage, Some(frame_bytes)).await
}

async fn assert_image_frames(response: Response, max_frame_bytes: usize, expected: &[u8]) {
    assert_eq!(response.status(), StatusCode::OK);
    let mut frames = response.into_body().into_data_stream();
    let mut received = 0;
    while let Some(frame) = frames.next().await {
        let frame = frame.unwrap();
        assert!(!frame.is_empty() && frame.len() <= max_frame_bytes);
        let end = received + frame.len();
        assert_eq!(frame.as_ref(), &expected[received..end]);
        received = end;
    }
    assert_eq!(received, expected.len());
}

async fn raw(
    fixture: &Fixture,
    id: &str,
    token: Option<&str>,
    origin: bool,
    mime: &str,
    data: impl Into<Body>,
    declared: Option<usize>,
) -> Response {
    let mut request = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{id}/attachments"))
        .header("content-type", mime);
    if let Some(token) = token {
        request = request.header("cookie", format!("microcrab_session={token}"));
    }
    if origin {
        request = request.header("origin", "http://127.0.0.1:4096");
    }
    if let Some(length) = declared {
        request = request.header("content-length", length);
    }
    fixture
        .router
        .clone()
        .oneshot(request.body(data.into()).unwrap())
        .await
        .unwrap()
}
#[tokio::test]
async fn raw_upload_auth_scope_framing_and_turn_resolution() {
    const FRAME_BYTES: usize = 1024;
    let image = png_with_text(4096, 0xe2be7c40);
    let fixture =
        fixture_with_frame(FRAME_BYTES, Some(Arc::new(AttachmentClient(image.clone())))).await;
    let create =
        || json!({"project_id":"workspace","operation_id":uuid::Uuid::new_v4().to_string()});
    let session = body(
        fixture
            .request("POST", "/api/v1/sessions", Some(create()))
            .await,
    )
    .await;
    let id = session["id"].as_str().unwrap();
    assert_eq!(
        raw(&fixture, id, None, true, "image/png", png(), None)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        raw(
            &fixture,
            id,
            Some(&fixture.token),
            false,
            "image/png",
            png(),
            None
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        raw(
            &fixture,
            id,
            Some(&fixture.token),
            true,
            "application/json",
            png(),
            None
        )
        .await
        .status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    let intruder = fixture.state.auth.login_for_test("intruder");
    assert_eq!(
        raw(
            &fixture,
            id,
            Some(&intruder),
            true,
            "image/png",
            png(),
            None
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    let response = raw(
        &fixture,
        id,
        Some(&fixture.token),
        true,
        "image/png",
        image.clone(),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let uploaded = body(response).await;
    assert_eq!(uploaded["bytes"].as_u64(), Some(image.len() as u64));
    assert_eq!(uploaded["width"], 1);
    let attachment_id = uploaded["attachment_id"].as_str().unwrap();
    let url = format!("/api/v1/sessions/{id}/attachments/{attachment_id}");
    let preview = fixture.request("GET", &url, None).await;
    assert_eq!(preview.status(), StatusCode::OK);
    assert_eq!(preview.headers()["content-type"], "image/png");
    assert_eq!(preview.headers()["x-content-type-options"], "nosniff");
    assert_image_frames(preview, FRAME_BYTES, &image).await;
    let other = body(
        fixture
            .request("POST", "/api/v1/sessions", Some(create()))
            .await,
    )
    .await;
    let other_url = format!(
        "/api/v1/sessions/{}/attachments/{attachment_id}",
        other["id"].as_str().unwrap()
    );
    assert_eq!(
        fixture.request("GET", &other_url, None).await.status(),
        StatusCode::NOT_FOUND
    );
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "cookie",
        format!("microcrab_session={}", fixture.token)
            .parse()
            .unwrap(),
    );
    let principal = fixture.state.auth.authenticate(&headers).unwrap();
    let mut subscription = fixture
        .state
        .manager
        .subscribe(&principal, id)
        .await
        .unwrap();
    let mut view = subscription.snapshot.clone();
    let operation_id = uuid::Uuid::new_v4().to_string();
    let command = serde_json::from_value(json!({"v":1,"type":"command","request_id":uuid::Uuid::new_v4().to_string(),"method":"turn.submit","session_id":id,"params":{"operation_id":operation_id,"input":{"parts":[{"type":"image","source":{"type":"attachment","attachment_id":attachment_id}}]}}})).unwrap();
    let accepted = fixture
        .state
        .manager
        .command(&principal, &command)
        .await
        .unwrap();
    assert_eq!(accepted["id"].as_str(), Some(operation_id.as_str()));
    assert_eq!(accepted["status"], "accepted", "submit receipt: {accepted}");

    let mut completed = false;
    let mut assistant_visible = false;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let event = subscription.receiver.recv().await.expect("turn subscription");
            match &event.event {
                SessionRuntimeEvent::Turn(receipt)
                    if receipt["id"].as_str() == Some(operation_id.as_str()) =>
                {
                    assert_eq!(receipt["session_id"], id);
                    assert_eq!(receipt["status"], "completed", "turn receipt: {receipt}");
                    completed = true;
                }
                SessionRuntimeEvent::ResyncRequired(reason) => {
                    panic!("turn subscription requires resync: {reason:?}");
                }
                _ => {}
            }
            if crate::manager::publication::apply(
                &mut view,
                event.event.name(),
                event.event.payload(),
            ) {
                assistant_visible = view["messages"].as_array().is_some_and(|messages| {
                    messages
                        .iter()
                        .any(|message| message["role"] == "assistant" && message["text"] == "attachment resolved")
                });
            }
            if completed && assistant_visible && view["session"]["status"] == "idle" {
                break;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!(
        "attachment turn did not settle: completed={completed}, assistant_visible={assistant_visible}, session_status={}",
        view["session"]["status"],
    ));
    let blocks = serde_json::from_value(json!({"v":1,"type":"command","request_id":uuid::Uuid::new_v4().to_string(),"method":"session.blocks","session_id":id,"params":{}})).unwrap();
    let page = fixture
        .state
        .manager
        .command(&principal, &blocks)
        .await
        .unwrap();
    let user = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "user")
        .unwrap();
    let history_url = user["parts"][0]["source"]["url"].as_str().unwrap();
    let historical = fixture.request("GET", history_url, None).await;
    assert_image_frames(historical, FRAME_BYTES, &image).await;
    fixture.state.manager.close().await.unwrap();
}

#[tokio::test]
async fn staged_upload_rejects_bad_transfers_and_reuses_the_committed_reference() {
    use axum::body::Bytes;
    use futures_util::stream;
    use std::io;

    const FRAME_BYTES: usize = 1024;
    for storage in [
        #[cfg(feature = "storage-file")]
        crate::config::Storage::File,
        #[cfg(feature = "storage-sqlite")]
        crate::config::Storage::Sqlite,
    ] {
        let fixture = Fixture::with_storage_and_frame(true, None, storage, Some(FRAME_BYTES)).await;
        let session = body(fixture.request(
            "POST", "/api/v1/sessions",
            Some(json!({"project_id":"workspace","operation_id":uuid::Uuid::new_v4().to_string()})),
        ).await).await;
        let id = session["id"].as_str().unwrap();
        let token = Some(fixture.token.as_str());
        let image = png_with_text(4096, 0xe2be7c40);
        let attachment_id = format!("sha256:{:x}.png", Sha256::digest(&image));
        let url = format!("/api/v1/sessions/{id}/attachments/{attachment_id}");
        let owner = fixture.owner_of(&fixture.token);
        let objects_url = format!("/api/v1/users/{owner}/library/objects");
        let broken = Body::from_stream(stream::iter([
            Ok(Bytes::copy_from_slice(&image)),
            Err(io::Error::from(io::ErrorKind::ConnectionReset)),
        ]));
        for (request, length, mime) in [
            (broken, None, "image/png"),
            (
                Body::from(image.clone()),
                Some(image.len() + 1),
                "image/png",
            ),
            (
                Body::from(image.clone()),
                Some(image.len() - 1),
                "image/png",
            ),
            (Body::from(image.clone()), None, "image/jpeg"),
        ] {
            let response = raw(&fixture, id, token, true, mime, request, length).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        assert_eq!(
            fixture.request("GET", &url, None).await.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            body(fixture.request("GET", &objects_url, None).await).await["items"],
            json!([])
        );

        let upload = || {
            raw(
                &fixture,
                id,
                token,
                true,
                "image/png",
                image.clone(),
                Some(image.len()),
            )
        };
        let (first, retry) = tokio::join!(upload(), upload());
        assert_eq!(first.status(), StatusCode::OK);
        assert_eq!(retry.status(), StatusCode::OK);
        let first = body(first).await;
        assert_eq!(first, body(retry).await);
        assert_eq!(first["attachment_id"], attachment_id);
        let objects = body(fixture.request("GET", &objects_url, None).await).await;
        let items = objects["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], first["reference_id"]);
        let reference_url = format!(
            "{objects_url}/{}/content",
            first["reference_id"].as_str().unwrap()
        );
        let reference = fixture.request("GET", &reference_url, None).await;
        assert_eq!(reference.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(reference.into_body(), image.len())
                .await
                .unwrap()
                .as_ref(),
            image
        );
        assert_image_frames(
            fixture.request("GET", &url, None).await,
            FRAME_BYTES,
            &image,
        )
        .await;
        let staging = fixture
            .state
            .manager
            .config
            .data_dir
            .join("attachment-staging");
        assert!(std::fs::read_dir(staging).unwrap().next().is_none());
        fixture.state.manager.close().await.unwrap();
    }
}

#[tokio::test]
async fn raw_upload_exceeds_the_retired_runtime_cap_and_preserves_library_quota() {
    const FRAME_BYTES: usize = 64 * 1024;
    let fixture = fixture_with_frame(FRAME_BYTES, None).await;
    let session = body(
        fixture
            .request(
                "POST",
                "/api/v1/sessions",
                Some(json!({"project_id":"workspace","operation_id":uuid::Uuid::new_v4().to_string()})),
            )
            .await,
    )
    .await;
    let id = session["id"].as_str().unwrap();
    let image = png_with_text(20 * 1024 * 1024, 0x30d21c2d);
    let uploaded = raw(
        &fixture,
        id,
        Some(&fixture.token),
        true,
        "image/png",
        image.clone(),
        Some(image.len()),
    )
    .await;
    assert_eq!(uploaded.status(), StatusCode::OK);
    let uploaded = body(uploaded).await;
    let hash = format!("{:x}", Sha256::digest(&image));
    let attachment_id = format!("sha256:{hash}.png");
    assert_eq!(uploaded["attachment_id"], attachment_id);
    assert_eq!(uploaded["bytes"], image.len());
    let preview_url = format!("/api/v1/sessions/{id}/attachments/{attachment_id}");
    assert_image_frames(
        fixture.request("GET", &preview_url, None).await,
        FRAME_BYTES,
        &image,
    )
    .await;

    let over_quota = png_with_text(32 * 1024 * 1024, 0xd0632d6d);
    let over_quota = Body::from_stream(
        futures_util::stream::iter([Ok::<_, std::io::Error>(axum::body::Bytes::from(over_quota))])
            .chain(futures_util::stream::poll_fn(|_| {
                panic!("quota must stop the body before EOF")
            })),
    );
    let rejected = raw(
        &fixture,
        id,
        Some(&fixture.token),
        true,
        "image/png",
        over_quota,
        None,
    )
    .await;
    assert_eq!(rejected.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        body(rejected).await["error"]["code"],
        "user_storage_quota_exceeded"
    );
    let owner = fixture.owner_of(&fixture.token);
    let objects = body(
        fixture
            .request(
                "GET",
                &format!("/api/v1/users/{owner}/library/objects"),
                None,
            )
            .await,
    )
    .await;
    let objects = objects["items"].as_array().unwrap();
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0]["id"], uploaded["reference_id"]);
    assert_eq!(objects[0]["sha256"], hash);
    assert_eq!(objects[0]["mounted_sessions"], json!([id]));
    fixture.state.manager.close().await.unwrap();
}
