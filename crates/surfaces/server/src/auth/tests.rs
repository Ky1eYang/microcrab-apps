//! Auth unit tests; `sso` covers the AuthPortal-shaped provider contract.
mod sso;

use super::*;
use axum::http::{HeaderValue, header};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jwt_simple::prelude::{HS384Key, MACLike};
use serde_json::{Value, json};

fn config() -> AuthConfig {
    serde_json::from_value(json!({
        "issuer":"http://127.0.0.1:19091",
        "authorization_endpoint":"http://127.0.0.1:19091/authorize",
        "token_endpoint":"http://127.0.0.1:19091/token",
        "jwks_uri":"http://127.0.0.1:19091/jwks",
        "client_id":"test-client", "redirect_uri":"http://127.0.0.1:19090/api/auth/callback",
        "allowed_origins":["http://127.0.0.1:19090"],
        "jwt_secret":"test-only-application-secret-32-characters-minimum",
        "cookie_secure":false, "allow_http_loopback":true,
    }))
    .unwrap()
}
#[cfg(not(feature = "dev"))]
#[tokio::test]
async fn development_selection_is_rejected_and_auth_router_has_no_mock_endpoints() {
    let mut selected = config();
    selected.dev_oidc = true;
    assert_eq!(
        Auth::for_listener(selected, Some("127.0.0.1:19090".parse().unwrap()))
            .await
            .err(),
        Some(AuthError::ConfigurationReason(
            "dev_oidc_requires_dev_feature"
        ))
    );
    use tower::ServiceExt;
    let response = router(Auth::new(config()).unwrap())
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/dev/oidc/jwks")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
}

#[test]
fn application_login_has_no_fixed_expiry() {
    let mut selected = config();
    selected._legacy_session_ttl_seconds = Some(900);
    let auth = Auth::new(selected.clone()).unwrap();
    let issued = auth.issue("alice".into(), "Alice".into()).unwrap();
    let mut claims: Value = jwt::payload(&issued).unwrap();
    assert!(claims.get("exp").is_none());
    let before_old_expiry = now().unwrap() - 3600;
    claims["iat"] = json!(before_old_expiry);
    claims["nbf"] = json!(before_old_expiry);
    let token = jwt::sign_hs256(&claims, selected.jwt_secret.as_bytes()).unwrap();
    assert!(auth.authenticate(&headers(&token)).is_ok());
}

fn headers(token: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::COOKIE,
        HeaderValue::from_str(&format!("{SESSION_COOKIE}={token}")).unwrap(),
    );
    headers
}
fn result_is_unauthorized<T>(result: Result<T, AuthError>) {
    assert!(matches!(result, Err(AuthError::Unauthorized)));
}
#[test]
fn identity_is_issuer_subject_not_display_name_and_cookies_reject_tampering() {
    let auth = Auth::new(config()).unwrap();
    let alice = auth.issue("alice".into(), "Common Name".into()).unwrap();
    let bob = auth.issue("bob".into(), "Common Name".into()).unwrap();
    let principal = auth.authenticate(&headers(&alice)).unwrap();
    assert_ne!(
        principal.owner,
        auth.authenticate(&headers(&bob)).unwrap().owner
    );
    let renamed = auth.issue("alice".into(), "Changed Name".into()).unwrap();
    assert_eq!(
        principal.owner,
        auth.authenticate(&headers(&renamed)).unwrap().owner
    );
    let mut mutated = alice.into_bytes();
    let at = mutated.len() - 8;
    mutated[at] = if mutated[at] == b'A' { b'B' } else { b'A' };
    result_is_unauthorized(auth.authenticate(&headers(&String::from_utf8(mutated).unwrap())));
    let output = serde_json::to_value(&principal).unwrap();
    assert!(output.get("jti").is_none());
    assert!(output.get("generation").is_none());
}
#[test]
fn signed_but_invalid_claims_and_algorithms_are_not_accepted() {
    let config = config();
    let auth = Auth::new(config.clone()).unwrap();
    let valid = auth.issue("alice".into(), "Alice".into()).unwrap();
    let body: Value = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(valid.split('.').nth(1).unwrap())
            .unwrap(),
    )
    .unwrap();
    let invalid = [
        ("iss", json!("other-application")),
        ("aud", json!("other-resource")),
        ("provider_issuer", json!("http://untrusted.invalid")),
        ("owner", json!("another-user")),
        ("generation", json!("previous-process")),
        ("exp", json!(now().unwrap().saturating_sub(1))),
        ("nbf", json!(now().unwrap() + 300)),
        ("iat", json!(now().unwrap() + 300)),
    ];
    for (field, value) in invalid {
        let mut claims = body.clone();
        claims[field] = value;
        let token = jwt::sign_hs256(&claims, config.jwt_secret.as_bytes()).unwrap();
        result_is_unauthorized(auth.authenticate(&headers(&token)));
    }
    for field in ["nbf", "iat", "iss", "aud", "sub"] {
        let mut missing = body.clone();
        missing.as_object_mut().unwrap().remove(field);
        let token = jwt::sign_hs256(&missing, config.jwt_secret.as_bytes()).unwrap();
        result_is_unauthorized(auth.authenticate(&headers(&token)));
    }
    let wrong_algorithm = HS384Key::from_bytes(config.jwt_secret.as_bytes())
        .authenticate(jwt::claims(&body).unwrap())
        .unwrap();
    result_is_unauthorized(auth.authenticate(&headers(&wrong_algorithm)));
    let wrong_key = jwt::sign_hs256(&body, b"a-distinct-test-only-signing-secret-32bytes").unwrap();
    result_is_unauthorized(auth.authenticate(&headers(&wrong_key)));
}
#[test]
fn logout_revocation_affects_existing_principals_and_survives_restart() {
    let data = tempfile::tempdir().unwrap();
    let config = config();
    let auth = Auth::new(config.clone()).unwrap();
    auth.load_browser_sessions(data.path()).unwrap();
    let token = auth.issue("alice".into(), "Alice".into()).unwrap();
    let principal = auth.authenticate(&headers(&token)).unwrap();
    let other = auth.issue("bob".into(), "Bob".into()).unwrap();
    auth.revoke(&principal).unwrap();
    result_is_unauthorized(auth.authenticate(&headers(&token)));
    result_is_unauthorized(auth.check_active(&principal));
    assert!(auth.authenticate(&headers(&other)).is_ok());
    let restarted = Auth::new(config).unwrap();
    restarted.load_browser_sessions(data.path()).unwrap();
    result_is_unauthorized(restarted.authenticate(&headers(&token)));
    assert!(restarted.authenticate(&headers(&other)).is_ok());
    let mut expired = principal;
    expired.expires_at = 0;
    result_is_unauthorized(auth.check_active(&expired));
}
#[test]
fn browser_sessions_cross_4096_and_4mib() {
    let data = tempfile::tempdir().unwrap();
    // Seed legacy JSON past 4,096 hints and >4 MiB, then append new WAL revocations.
    let ids: Vec<String> = (0..115_000)
        .map(|_| uuid::Uuid::new_v4().to_string())
        .collect();
    let legacy_bytes = serde_json::to_vec(&ids).unwrap();
    assert!(legacy_bytes.len() > 4 * 1024 * 1024);
    std::fs::write(data.path().join("browser-sessions.json"), &legacy_bytes).unwrap();

    let config = config();
    let auth = Auth::new(config.clone()).unwrap();
    auth.load_browser_sessions(data.path()).unwrap();
    let tokens: Vec<_> = (0..16)
        .map(|i| {
            auth.issue(format!("user-{i}"), format!("User {i}"))
                .unwrap()
        })
        .collect();
    for token in &tokens {
        let p = auth.authenticate(&headers(token)).unwrap();
        auth.revoke(&p).unwrap();
        result_is_unauthorized(auth.authenticate(&headers(token)));
    }
    let kept = auth.issue("kept".into(), "Kept".into()).unwrap();
    let restarted = Auth::new(config).unwrap();
    restarted.load_browser_sessions(data.path()).unwrap();
    for token in &tokens {
        result_is_unauthorized(restarted.authenticate(&headers(token)));
    }
    assert!(restarted.authenticate(&headers(&kept)).is_ok());
}
#[test]
fn exact_origin_and_unambiguous_cookie_are_required() {
    let auth = Auth::new(config()).unwrap();
    let mut request = HeaderMap::new();
    assert_eq!(auth.check_origin(&request), Err(AuthError::Forbidden));
    for origin in [
        "null",
        "http://127.0.0.1:19090.evil.invalid",
        "http://127.0.0.1:19091",
        "https://127.0.0.1:19090",
    ] {
        request.insert(header::ORIGIN, HeaderValue::from_str(origin).unwrap());
        assert_eq!(auth.check_origin(&request), Err(AuthError::Forbidden));
    }
    request.insert(
        header::ORIGIN,
        HeaderValue::from_static("http://127.0.0.1:19090"),
    );
    assert!(auth.check_origin(&request).is_ok());
    request.append(
        header::ORIGIN,
        HeaderValue::from_static("http://127.0.0.1:19090"),
    );
    assert_eq!(auth.check_origin(&request), Err(AuthError::Forbidden));
    let token = auth.issue("alice".into(), "Alice".into()).unwrap();
    let mut duplicate = headers(&token);
    duplicate.append(
        header::COOKIE,
        HeaderValue::from_str(&format!("{SESSION_COOKIE}={token}")).unwrap(),
    );
    result_is_unauthorized(auth.authenticate(&duplicate));
}
#[test]
fn insecure_nonlocal_endpoints_and_redirects_fail_at_startup() {
    let mut invalid = config();
    invalid.issuer = "http://issuer.example".into();
    assert_eq!(
        Auth::new(invalid).err(),
        Some(AuthError::ConfigurationReason("endpoint_url_invalid"))
    );
    for redirect in [
        "//evil.invalid",
        "https://evil.invalid",
        "/\\evil.invalid",
        "/\r\nLocation: x",
    ] {
        let mut invalid = config();
        invalid.post_login_redirect = redirect.into();
        assert_eq!(
            Auth::new(invalid).err(),
            Some(AuthError::ConfigurationReason(
                "post_login_redirect_invalid"
            ))
        );
    }
    let mut invalid = config();
    invalid.allowed_origins = vec!["http://127.0.0.1:19090/".into()];
    assert_eq!(
        Auth::new(invalid).err(),
        Some(AuthError::ConfigurationReason("allowed_origins_invalid"))
    );
    let mut invalid = config();
    invalid.jwt_secret = "short".into();
    assert_eq!(
        Auth::new(invalid).err(),
        Some(AuthError::ConfigurationReason(
            "authentication jwt_secret must contain at least 32 bytes"
        ))
    );
}
#[tokio::test]
async fn login_issues_pkce_nonce_and_browser_binding_but_wrong_binding_never_exchanges() {
    let auth = Auth::new(config()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = router(auth.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let client = microcrab_generate_transport::http::client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let first = client
        .get(format!("http://{address}/api/auth/login?login_hint=bob"))
        .send()
        .await
        .unwrap();
    assert!(first.status().is_redirection());
    assert_eq!(first.headers()[header::CACHE_CONTROL], "no-store");
    let target = url::Url::parse(first.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    let query: std::collections::HashMap<_, _> = target.query_pairs().into_owned().collect();
    assert_eq!(query["code_challenge_method"], "S256");
    assert_eq!(query["login_hint"], "bob");
    assert_eq!(query["scope"], "openid profile");
    assert!(!query["nonce"].is_empty());
    let state = &query["state"];
    let cookie = first.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(cookie.contains("HttpOnly; SameSite=Lax"));
    {
        let pending = auth.inner.pending.lock().unwrap();
        assert_eq!(pending.len(), 1);
        assert!(!pending[state].verifier.is_empty());
    }
    let callback = format!("http://{address}/api/auth/callback?code=test-only&state={state}");
    let rejected = client.get(&callback).send().await.unwrap();
    assert_eq!(rejected.status(), StatusCode::UNAUTHORIZED);
    let wrong = client
        .get(&callback)
        .header(header::COOKIE, format!("{LOGIN_COOKIE}=unrelated-browser"))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(auth.inner.pending.lock().unwrap().len(), 1);
    let second = client
        .get(format!("http://{address}/api/auth/login"))
        .send()
        .await
        .unwrap();
    assert_ne!(
        first.headers()[header::LOCATION],
        second.headers()[header::LOCATION]
    );
    assert_eq!(auth.inner.pending.lock().unwrap().len(), 2);
    server.abort();
    let _ = server.await;
}
#[tokio::test]
async fn logout_requires_origin_and_invalidates_the_session_probe() {
    let auth = Auth::new(config()).unwrap();
    let token = auth.issue("alice".into(), "Alice".into()).unwrap();
    let principal = auth.authenticate(&headers(&token)).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = router(auth.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let client = microcrab_generate_transport::http::client_builder()
        .build()
        .unwrap();
    let cookie = format!("{SESSION_COOKIE}={token}");
    let url = format!("http://{address}/api/auth/logout");
    let rejected = client
        .post(&url)
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::FORBIDDEN);
    assert!(auth.check_active(&principal).is_ok());
    let revoked = client
        .post(&url)
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, "http://127.0.0.1:19090")
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        revoked.headers().get_all(header::SET_COOKIE).iter().count(),
        2
    );
    result_is_unauthorized(auth.check_active(&principal));
    let probe = client
        .get(format!("http://{address}/api/auth/session"))
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(probe.status(), StatusCode::UNAUTHORIZED);
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn login_return_origin_validates_allowed_origins_and_cookie_samesite_policy() {
    use axum::body::Body;
    use tower::ServiceExt;

    let mut bundled = config();
    bundled.cookie_secure = true;
    bundled.allow_http_loopback = false;
    bundled.issuer = "https://auth.example".into();
    bundled.authorization_endpoint = Some("https://auth.example/authorize".into());
    bundled.token_endpoint = Some("https://auth.example/token".into());
    bundled.jwks_uri = Some("https://auth.example/jwks".into());
    bundled.redirect_uri = "https://api.example/api/auth/callback".into();
    bundled.allowed_origins = vec!["https://api.example".into()];
    let bundled_app = router(Auth::new(bundled.clone()).unwrap());
    let bundled_login = bundled_app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/auth/login")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bundled_login.status(), StatusCode::TEMPORARY_REDIRECT);
    let bundled_cookie = bundled_login.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap();
    assert!(bundled_cookie.contains("SameSite=Lax; Secure"));
    assert!(!bundled_cookie.contains("Partitioned"));

    // Cross-origin HTTPS deployment: SESSION_COOKIE gets SameSite=None; Secure; LOGIN_COOKIE stays Lax.
    bundled.allowed_origins.push("https://spa.example".into());
    let cross_auth = Auth::new(bundled).unwrap();
    let cross_app = router(cross_auth.clone());

    let rejected_return = cross_app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/auth/login?return_origin=https%3A%2F%2Fevil.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rejected_return.status(), StatusCode::FORBIDDEN);

    let allowed_login = cross_app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/auth/login?return_origin=https%3A%2F%2Fspa.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(allowed_login.status(), StatusCode::TEMPORARY_REDIRECT);
    let login_cookie = allowed_login.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap();
    assert!(login_cookie.contains("SameSite=Lax; Secure"));
    let loc = url::Url::parse(allowed_login.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    let state = loc
        .query_pairs()
        .find_map(|(k, v)| (k == "state").then(|| v.into_owned()))
        .unwrap();
    let binding = login_cookie
        .strip_prefix(&format!("{LOGIN_COOKIE}="))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let err_callback = cross_app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri(format!(
                    "/api/auth/callback?error=access_denied&state={state}"
                ))
                .header(header::COOKIE, format!("{LOGIN_COOKIE}={binding}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(err_callback.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        err_callback.headers()[header::LOCATION],
        "https://spa.example/login?auth_error=access_denied"
    );

    let token = cross_auth.login_for_test("alice");
    let session_probe = cross_app
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/auth/session")
                .header(header::COOKIE, format!("{SESSION_COOKIE}={token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(session_probe.status(), StatusCode::OK);
    let session_cookie = session_probe.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap();
    assert!(session_cookie.contains("SameSite=None; Secure"));
    assert!(!session_cookie.contains("Partitioned"));
}

#[tokio::test]
async fn external_token_endpoint_connection_failure_returns_unavailable() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let mut cfg = config();
    cfg.issuer = format!("http://{addr}");
    cfg.authorization_endpoint = Some(format!("http://{addr}/authorize"));
    cfg.token_endpoint = Some(format!("http://{addr}/token"));
    cfg.jwks_uri = Some(format!("http://{addr}/jwks"));
    let mut auth = Auth::new(cfg).unwrap();
    Arc::get_mut(&mut auth.inner).unwrap().http =
        microcrab_generate_transport::http::client_builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap();
    let err = auth
        .exchange("code".into(), "a".repeat(43), "nonce")
        .await
        .err()
        .unwrap();
    assert_eq!(
        err,
        AuthError::UnavailableReason("identity provider token endpoint connection failed")
    );
    let response = err.into_response();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[test]
fn bearer_token_authenticates_and_malformed_authorization_is_rejected() {
    let auth = Auth::new(config()).unwrap();
    let token = auth.issue("alice".into(), "Alice".into()).unwrap();

    let mut ok_headers = HeaderMap::new();
    ok_headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
    );
    let principal = auth.authenticate(&ok_headers).unwrap();
    assert_eq!(principal.subject, "alice");

    // Malformed Authorization must NOT silently fall back to a valid cookie.
    let mut mixed = headers(&token);
    mixed.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic abc"));
    result_is_unauthorized(auth.authenticate(&mixed));

    let mut empty = HeaderMap::new();
    empty.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer "));
    result_is_unauthorized(auth.authenticate(&empty));
}

#[tokio::test]
async fn desktop_login_validation_and_exchange_pkce_contract() {
    use tower::ServiceExt;

    let auth = Auth::new(config()).unwrap();
    let app = router(auth.clone());

    // Non-loopback redirect_uri must be rejected.
    let resp = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/auth/desktop/login?redirect_uri=https://evil.example/cb&code_challenge=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa&code_challenge_method=S256&state=st1")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::BAD_REQUEST);

    // Non-S256 code_challenge_method must be rejected.
    let resp = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/auth/desktop/login?redirect_uri=http://127.0.0.1:45678/cb&code_challenge=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa&code_challenge_method=plain&state=st1")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::BAD_REQUEST);

    // Valid loopback desktop_login redirects to IdP and sets LOGIN_COOKIE.
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let challenge = {
        use sha2::{Digest, Sha256};
        URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
    };
    let resp = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri(format!(
                    "/api/auth/desktop/login?redirect_uri=http://127.0.0.1:45678/callback&code_challenge={challenge}&code_challenge_method=S256&state=desk-state-1"
                ))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::TEMPORARY_REDIRECT);
    let loc = resp.headers().get(header::LOCATION).unwrap().to_str().unwrap();
    assert!(loc.starts_with("http://127.0.0.1:19091/authorize"));
    assert!(resp.headers().get(header::SET_COOKIE).is_some());

    // Simulate a desktop_code minted after callback and verify PKCE exchange + single-use + Bearer session & logout.
    let issued_jwt = auth.issue("desktop-user".into(), "Desktop User".into()).unwrap();
    {
        let mut codes = auth.inner.desktop_codes.lock().unwrap();
        codes.insert(
            "code-good".into(),
            DesktopAuthCode {
                redirect_uri: "http://127.0.0.1:45678/callback".into(),
                code_challenge: challenge.clone(),
                token: issued_jwt.clone(),
                expires: now().unwrap() + 60,
            },
        );
        codes.insert(
            "code-bad-verifier".into(),
            DesktopAuthCode {
                redirect_uri: "http://127.0.0.1:45678/callback".into(),
                code_challenge: challenge,
                token: issued_jwt,
                expires: now().unwrap() + 60,
            },
        );
    }

    // Wrong verifier fails and consumes the code.
    let bad_resp = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/auth/desktop/exchange")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "code": "code-bad-verifier",
                        "code_verifier": "wrong_verifier_aaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                        "redirect_uri": "http://127.0.0.1:45678/callback"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_resp.status(), axum::http::StatusCode::UNAUTHORIZED);

    // Valid exchange succeeds and returns Bearer access_token + principal.
    let ok_resp = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/auth/desktop/exchange")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "code": "code-good",
                        "code_verifier": verifier,
                        "redirect_uri": "http://127.0.0.1:45678/callback"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), axum::http::StatusCode::OK);
    let ok_bytes = axum::body::to_bytes(ok_resp.into_body(), 16 * 1024).await.unwrap();
    let ok_json: Value = serde_json::from_slice(&ok_bytes).unwrap();
    let access_token = ok_json["access_token"].as_str().unwrap().to_owned();
    assert_eq!(ok_json["token_type"], "Bearer");
    assert_eq!(ok_json["principal"]["subject"], "desktop-user");

    // Replaying the same code must fail.
    let replay = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/auth/desktop/exchange")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "code": "code-good",
                        "code_verifier": verifier,
                        "redirect_uri": "http://127.0.0.1:45678/callback"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replay.status(), axum::http::StatusCode::UNAUTHORIZED);

    // GET /api/auth/session works with Authorization: Bearer and sets no Set-Cookie.
    let sess_resp = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/auth/session")
                .header(header::AUTHORIZATION, format!("Bearer {access_token}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sess_resp.status(), axum::http::StatusCode::OK);
    assert!(sess_resp.headers().get(header::SET_COOKIE).is_none());

    // POST /api/auth/logout with Origin + Bearer revokes the grant.
    let logout_resp = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/auth/logout")
                .header(header::ORIGIN, "http://127.0.0.1:19090")
                .header(header::AUTHORIZATION, format!("Bearer {access_token}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(logout_resp.status(), axum::http::StatusCode::NO_CONTENT);

    // Revoked Bearer token is now rejected.
    let after_logout = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/auth/session")
                .header(header::AUTHORIZATION, format!("Bearer {access_token}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(after_logout.status(), axum::http::StatusCode::UNAUTHORIZED);
}
