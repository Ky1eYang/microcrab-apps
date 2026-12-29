//! Verify precompressed Brotli/Gzip negotiation, Vary, MIME types, and fallbacks
//! via the production `route::static_router`.
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use tower::ServiceExt;

fn has_vary_accept_encoding(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get_all(header::VARY)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case("accept-encoding"))
}

#[tokio::test]
async fn serve_dir_and_spa_fallback_negotiate_br_gzip_and_plain() {
    let dir = tempfile::tempdir().unwrap();
    let assets = dir.path().join("assets");
    std::fs::create_dir_all(&assets).unwrap();

    let html_raw = b"<!doctype html><html><head><meta name=\"microcrab-frontend-sha256\" content=\"abc\"></head><body>ok</body></html>";
    let html_br = b"synthetic-br-html-bytes";
    let html_gz = b"synthetic-gz-html-bytes";
    std::fs::write(dir.path().join("index.html"), html_raw).unwrap();
    std::fs::write(dir.path().join("index.html.br"), html_br).unwrap();
    std::fs::write(dir.path().join("index.html.gz"), html_gz).unwrap();

    let js_raw = b"export const ok = true;\n";
    let js_br = b"synthetic-br-js-bytes";
    let js_gz = b"synthetic-gz-js-bytes";
    std::fs::write(assets.join("app.js"), js_raw).unwrap();
    std::fs::write(assets.join("app.js.br"), js_br).unwrap();
    std::fs::write(assets.join("app.js.gz"), js_gz).unwrap();

    let gz_only_raw = b"export const gzOnly = true;\n";
    let gz_only_gz = b"synthetic-gz-only-bytes";
    std::fs::write(assets.join("gz-only.js"), gz_only_raw).unwrap();
    std::fs::write(assets.join("gz-only.js.gz"), gz_only_gz).unwrap();

    let raw_only = b"export const rawOnly = true;\n";
    std::fs::write(assets.join("raw-only.js"), raw_only).unwrap();

    let app = super::super::static_router(dir.path());

    for (uri, expected_status, expected_ct_substr, raw, br, gz) in [
        (
            "/",
            StatusCode::OK,
            "text/html",
            &html_raw[..],
            &html_br[..],
            &html_gz[..],
        ),
        (
            "/assets/app.js",
            StatusCode::OK,
            "javascript",
            &js_raw[..],
            &js_br[..],
            &js_gz[..],
        ),
        // `ServeDir::not_found_service` preserves the pre-existing 404 status while serving precompressed `index.html`.
        (
            "/sessions/some-route",
            StatusCode::NOT_FOUND,
            "text/html",
            &html_raw[..],
            &html_br[..],
            &html_gz[..],
        ),
    ] {
        // Brotli
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header(header::ACCEPT_ENCODING, "br, gzip")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), expected_status, "br {uri}");
        assert!(has_vary_accept_encoding(res.headers()), "br vary {uri}");
        assert_eq!(
            res.headers()
                .get(header::CONTENT_ENCODING)
                .and_then(|v| v.to_str().ok()),
            Some("br"),
            "br content-encoding {uri}"
        );
        assert!(
            res.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|ct| ct.contains(expected_ct_substr)),
            "br content-type {uri}"
        );
        assert_eq!(&to_bytes(res.into_body(), 4096).await.unwrap()[..], br);

        // Gzip
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header(header::ACCEPT_ENCODING, "gzip")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), expected_status, "gzip {uri}");
        assert!(has_vary_accept_encoding(res.headers()), "gzip vary {uri}");
        assert_eq!(
            res.headers()
                .get(header::CONTENT_ENCODING)
                .and_then(|v| v.to_str().ok()),
            Some("gzip"),
            "gzip content-encoding {uri}"
        );
        assert!(
            res.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|ct| ct.contains(expected_ct_substr)),
            "gzip content-type {uri}"
        );
        assert_eq!(&to_bytes(res.into_body(), 4096).await.unwrap()[..], gz);

        // Plain (no Accept-Encoding) and explicit identity
        for ae in [None, Some("identity")] {
            let mut builder = Request::builder().uri(uri);
            if let Some(val) = ae {
                builder = builder.header(header::ACCEPT_ENCODING, val);
            }
            let res = app
                .clone()
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(res.status(), expected_status, "plain {ae:?} {uri}");
            assert!(
                has_vary_accept_encoding(res.headers()),
                "plain vary {ae:?} {uri}"
            );
            assert!(
                res.headers().get(header::CONTENT_ENCODING).is_none(),
                "plain must omit content-encoding {ae:?} {uri}"
            );
            assert!(
                res.headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|ct| ct.contains(expected_ct_substr)),
                "plain content-type {ae:?} {uri}"
            );
            assert_eq!(&to_bytes(res.into_body(), 4096).await.unwrap()[..], raw);
        }
    }

    // Missing .br sidecar falls back to .gz when client accepts both
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/assets/gz-only.js")
                .header(header::ACCEPT_ENCODING, "br, gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(has_vary_accept_encoding(res.headers()));
    assert_eq!(
        res.headers()
            .get(header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok()),
        Some("gzip")
    );
    assert_eq!(
        &to_bytes(res.into_body(), 4096).await.unwrap()[..],
        gz_only_gz
    );

    // Missing both sidecars falls back to raw bytes
    let res = app
        .oneshot(
            Request::builder()
                .uri("/assets/raw-only.js")
                .header(header::ACCEPT_ENCODING, "br, gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(has_vary_accept_encoding(res.headers()));
    assert!(res.headers().get(header::CONTENT_ENCODING).is_none());
    assert_eq!(
        &to_bytes(res.into_body(), 4096).await.unwrap()[..],
        raw_only
    );
}
