//! HTTP route tests for `/api/v1/users/{user_id}/agents*` personal workspace management.
use super::*;
use sha2::{Digest, Sha256};

fn owner_id(fixture: &Fixture) -> String {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "cookie",
        format!("microcrab_session={}", fixture.token)
            .parse()
            .unwrap(),
    );
    fixture.state.auth.authenticate(&headers).unwrap().owner
}

fn wasm_payload(tag: &[u8]) -> Vec<u8> {
    let mut out = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    out.extend_from_slice(tag);
    out
}

#[tokio::test]
async fn user_agents_http_routes_cover_isolation_upload_dedup_probe_toggle_and_delete() {
    let fixture = Fixture::new(true).await;
    let user_id = owner_id(&fixture);

    // Owner isolation: a different user is forbidden.
    let other_token = fixture.state.auth.login_for_test("someone-else");
    let forbidden = fixture
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/users/{user_id}/agents"))
                .header("cookie", format!("microcrab_session={other_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    // Non-WASM bytes fail validation with 400 Bad Request (`invalid_wasm`).
    let bad_magic = fixture
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/users/{user_id}/agents?filename=bad.wasm"))
                .header("cookie", format!("microcrab_session={}", fixture.token))
                .header("origin", "http://127.0.0.1:4096")
                .header("content-type", "application/wasm")
                .body(Body::from(b"not-a-wasm-module".as_slice()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_magic.status(), StatusCode::BAD_REQUEST);
    let err_json = body(bad_magic).await;
    assert_eq!(err_json["error"]["code"], "invalid_wasm");

    // Upload valid personal WASM bytes -> stored in personal workspace, probed, and counted in breakdown.
    let bytes = wasm_payload(b"route-personal");
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let up = fixture
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/users/{user_id}/agents?filename=custom.wasm"
                ))
                .header("cookie", format!("microcrab_session={}", fixture.token))
                .header("origin", "http://127.0.0.1:4096")
                .header("content-type", "application/wasm")
                .body(Body::from(bytes.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(up.status(), StatusCode::OK);
    let up_json = body(up).await;
    assert_eq!(up_json["deduplicated"], false);
    assert_eq!(up_json["charged_bytes"], bytes.len() as u64);
    assert_eq!(up_json["entry"]["sha256"], digest);
    assert_eq!(
        up_json["quota"]["breakdown"]["agent_wasm_bytes"],
        bytes.len() as u64
    );

    // Probe single endpoint returns structured probe diagnostics.
    let probed = fixture
        .request(
            "POST",
            &format!("/api/v1/users/{user_id}/agents/{digest}/probe"),
            Some(json!({})),
        )
        .await;
    assert_eq!(probed.status(), StatusCode::OK);
    let probed_json = body(probed).await;
    assert_eq!(probed_json["item"]["sha256"], digest);
    assert_eq!(probed_json["item"]["probe"]["healthy"], false);

    // Patch enabled toggle.
    let patched = fixture
        .request(
            "PATCH",
            &format!("/api/v1/users/{user_id}/agents/{digest}"),
            Some(json!({ "enabled": false })),
        )
        .await;
    assert_eq!(patched.status(), StatusCode::OK);
    let patched_json = body(patched).await;
    assert_eq!(patched_json["item"]["enabled"], false);

    // Delete personal entry clears quota breakdown.
    let deleted = fixture
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/v1/users/{user_id}/agents/{digest}"))
                .header("cookie", format!("microcrab_session={}", fixture.token))
                .header("origin", "http://127.0.0.1:4096")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::OK);
    let del_json = body(deleted).await;
    assert_eq!(del_json["deleted"], true);
    assert_eq!(del_json["quota"]["breakdown"]["agent_wasm_bytes"], 0);

    fixture.state.manager.close().await.unwrap();
}
