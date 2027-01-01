use super::*;
use crate::{
    auth::{Auth, AuthConfig, SESSION_COOKIE, TokenAuthMethod, router},
    instance::ManagedPaths,
};
use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt as _;

const TEST_JWT_SECRET: &str = "local-auth-test-jwt-secret-key-at-least-32-bytes";

fn open_store(dir: &TempDir) -> Arc<InstanceStore> {
    Arc::new(
        InstanceStore::open_or_create(&ManagedPaths {
            work_dir: dir.path().to_path_buf(),
            data_dir: None,
            frontend_dir: None,
        })
        .unwrap(),
    )
}

fn local_config(installation_id: Uuid, origin: &str, cookie_secure: bool) -> LocalAuthConfig {
    LocalAuthConfig {
        installation_id,
        server_origin: origin.into(),
        allowed_origins: vec![origin.into()],
        jwt_secret: TEST_JWT_SECRET.into(),
        jwt_issuer: "microcrab-test".into(),
        jwt_audience: "microcrab-web-test".into(),
        cookie_secure,
        post_login_redirect: "/".into(),
    }
}

fn extract_session_cookie(res: &axum::response::Response) -> String {
    let raw = res
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with(&format!("{SESSION_COOKIE}=")))
        .expect("session cookie present");
    raw.split(';').next().unwrap().to_owned()
}

fn set_cookie_line(res: &axum::response::Response) -> String {
    res.headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with(&format!("{SESSION_COOKIE}=")))
        .expect("session cookie present")
        .to_owned()
}

async fn send_json(
    app: &axum::Router,
    uri: &str,
    origin: &str,
    cookie: Option<&str>,
    content_type: &str,
    body: Value,
) -> axum::response::Response {
    let mut builder = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::ORIGIN, origin)
        .header(header::CONTENT_TYPE, content_type);
    if let Some(c) = cookie {
        builder = builder.header(header::COOKIE, c);
    }
    let req = builder
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    app.clone().oneshot(req).await.unwrap()
}

#[test]
fn owasp_argon2id_hash_uses_unique_salts_and_rejects_non_argon2id() {
    let params = LocalPasswordParams::default();
    assert_eq!(params.m_cost_kib, 19_456);
    assert_eq!(params.t_cost, 2);
    assert_eq!(params.p_cost, 1);

    let h1 = hash_password("correct-horse-battery", params).unwrap();
    let h2 = hash_password("correct-horse-battery", params).unwrap();
    assert!(h1.starts_with("$argon2id$v=19$"));
    assert_ne!(h1, h2);
    assert!(verify_password("correct-horse-battery", &h1, params));
    assert!(!verify_password("wrong-password", &h1, params));
    // Reject non-argon2id algorithm.
    assert!(!verify_password(
        "correct-horse-battery",
        "$argon2i$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2FsdA$hashhashhash",
        params
    ));
    // Reject weak cost parameters below OWASP minimum.
    let weak_hash =
        hash_password("correct-horse-battery", LocalPasswordParams::FAST_FOR_TEST).unwrap();
    assert!(!verify_password(
        "correct-horse-battery",
        &weak_hash,
        params
    ));
    // Reject excessive cost parameters (> 64 MiB).
    // Reject wrong version, excessive t_cost (> 10), p_cost (> 4), or m_cost (> 64 MiB).
    assert!(!verify_password(
        "correct-horse-battery",
        "$argon2id$v=16$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2FsdA$hashhashhash",
        params
    ));
    assert!(!verify_password(
        "correct-horse-battery",
        "$argon2id$v=19$m=19456,t=11,p=1$c2FsdHNhbHRzYWx0c2FsdA$hashhashhash",
        params
    ));
    assert!(!verify_password(
        "correct-horse-battery",
        "$argon2id$v=19$m=19456,t=2,p=5$c2FsdHNhbHRzYWx0c2FsdA$hashhashhash",
        params
    ));
    assert!(!verify_password(
        "correct-horse-battery",
        "$argon2id$v=19$m=131072,t=2,p=1$c2FsdHNhbHRzYWx0c2FsdA$hashhashhash",
        params
    ));
}

#[test]
fn throttle_guard_releases_in_flight_on_drop() {
    let mut throttle = LoginThrottle::default();
    let t0 = Instant::now();
    {
        let m = Mutex::new(throttle);
        for _ in 0..5 {
            let guard = {
                let mut t = m.lock().unwrap();
                t.check_and_reserve("user:admin", true, t0).unwrap();
                ThrottleGuard {
                    throttle: &m,
                    key: "user:admin".into(),
                    fixed: true,
                    finished: false,
                }
            };
            drop(guard); // simulates cancelled future / JoinError
        }
        throttle = m.into_inner().unwrap();
    }
    assert!(throttle.check_and_reserve("user:admin", true, t0).is_ok());
}

#[test]
fn throttle_fixed_slot_survives_unknown_username_flood() {
    let mut throttle = LoginThrottle::default();
    let t0 = Instant::now();
    for _ in 0..5 {
        throttle.check_and_reserve("user:admin", true, t0).unwrap();
        throttle.finish("user:admin", true, false, t0);
    }
    for i in 0..300 {
        let bogus = format!("user:bogus-{i}");
        let _ = throttle.check_and_reserve(&bogus, false, t0);
        throttle.finish(&bogus, false, false, t0);
    }
    assert!(throttle.check_and_reserve("user:admin", true, t0).is_err());
}

fn claim_local(
    store: &InstanceStore,
    op_id: Uuid,
    username: &str,
    display_name: &str,
    pw_hash: &str,
    now_ms: i64,
) -> Result<crate::instance::store::LocalAccountRecord, crate::config::ConfigError> {
    store.claim_setup_local(
        op_id,
        Uuid::new_v4(),
        username,
        display_name,
        pw_hash,
        None,
        false,
        "jwt_signing_key",
        &[1u8; 12],
        &[2u8; 32],
        r#"{"backend":"sqlite"}"#,
        now_ms,
    )
}

#[tokio::test]
async fn concurrent_first_creation_picks_one_winner_and_rejects_second_account() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir);
    let pw_hash = hash_password("initial-admin-pw", LocalPasswordParams::FAST_FOR_TEST).unwrap();

    // Use distinct 28-character multibyte usernames (84 UTF-8 bytes) to cover the char limit too.
    let user_a = "管理员账号甲测".repeat(4);
    let user_b = "管理员账号乙测".repeat(4);
    let ua = user_a.clone();
    let ub = user_b.clone();
    let s1 = store.clone();
    let s2 = store.clone();
    let h1 = pw_hash.clone();
    let h2 = pw_hash.clone();
    let op1 = Uuid::new_v4();
    let op2 = Uuid::new_v4();
    let (r1, r2) = tokio::join!(
        tokio::task::spawn_blocking(move || claim_local(&s1, op1, &ua, "Admin", &h1, 1_000)),
        tokio::task::spawn_blocking(move || claim_local(&s2, op2, &ub, "Other", &h2, 1_001))
    );
    let results = [
        (op1, user_a.as_str(), "Admin", r1.unwrap()),
        (op2, user_b.as_str(), "Other", r2.unwrap()),
    ];
    let winners: Vec<_> = results.iter().filter(|(_, _, _, r)| r.is_ok()).collect();
    let losers: Vec<_> = results.iter().filter(|(_, _, _, r)| r.is_err()).collect();
    assert_eq!(winners.len(), 1);
    assert_eq!(losers.len(), 1);
    assert_eq!(
        losers[0].3.as_ref().unwrap_err().code,
        "already_initialized"
    );

    let (win_op, win_user, win_display, win_res) = winners[0];
    let win_record = win_res.as_ref().unwrap();
    assert_eq!(win_record.username, *win_user);
    assert!(format!("{win_record:?}").contains("[REDACTED]"));

    // Idempotent retry with identical operation_id and fields succeeds.
    let retry = claim_local(&store, *win_op, win_user, win_display, &pw_hash, 2_000).unwrap();
    assert_eq!(retry.subject, win_record.subject);

    // Mismatched username with same operation_id fails closed.
    assert!(claim_local(&store, *win_op, "tampered", win_display, &pw_hash, 2_001).is_err());

    // Restart preserves installation, settings, draft, and rejects a competing OIDC claim.
    drop(store);
    let reopened = open_store(&dir);
    let inst = reopened.current_installation().unwrap();
    assert_eq!(inst.phase, "configuring");
    assert_eq!(inst.authority_kind.as_deref(), Some("local"));
    assert!(reopened.load_instance_settings().unwrap().is_some());
    assert!(reopened.load_setup_draft().unwrap().is_some());
    assert_eq!(
        reopened
            .claim_setup_oidc(
                Uuid::new_v4(),
                Uuid::new_v4(),
                "https://idp.example.test",
                "groups",
                r#"["admins"]"#,
                None,
                false,
                "jwt_signing_key",
                &[1u8; 12],
                &[2u8; 32],
                r#"{"issuer":"https://idp.example.test"}"#,
                None,
                r#"{"backend":"sqlite"}"#,
                2_002,
            )
            .unwrap_err()
            .code,
        "already_initialized"
    );
}

#[tokio::test]
async fn local_login_cookie_throttle_restart_password_change_logout_and_isolation() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir);
    let origin = "http://192.0.2.10:4096";
    let pw_hash = hash_password("initial-admin-pw", LocalPasswordParams::FAST_FOR_TEST).unwrap();
    let account = claim_local(&store, Uuid::new_v4(), "admin", "Admin", &pw_hash, 1_000).unwrap();
    let auth = Auth::local_with_params(
        local_config(store.installation_id(), origin, false),
        store.clone(),
        LocalPasswordParams::FAST_FOR_TEST,
    )
    .unwrap();
    let app = router(auth.clone());

    // Missing Origin -> 403; oversized body -> 413; wrong Origin -> 403; wrong Content-Type -> 415.
    let no_origin = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/local/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"username":"admin","password":"initial-admin-pw"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(no_origin.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        no_origin
            .headers()
            .get(header::REFERRER_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some("no-referrer")
    );
    let oversized = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/local/login")
                .header(header::ORIGIN, origin)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(vec![b'a'; 5000]))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let bad_origin = send_json(
        &app,
        "/api/auth/local/login",
        "http://evil.example.test",
        None,
        "application/json",
        json!({"username": "admin", "password": "initial-admin-pw"}),
    )
    .await;
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);
    let bad_ct = send_json(
        &app,
        "/api/auth/local/login",
        origin,
        None,
        "text/plain",
        json!({"username": "admin", "password": "initial-admin-pw"}),
    )
    .await;
    assert_eq!(bad_ct.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // OIDC routes return 404 in Local mode.
    let oidc_login = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/auth/login")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(oidc_login.status(), StatusCode::NOT_FOUND);

    // Wrong username and wrong password return identical generic 401.
    let wrong_user = send_json(
        &app,
        "/api/auth/local/login",
        origin,
        None,
        "application/json",
        json!({"username": "nobody", "password": "wrong-password"}),
    )
    .await;
    assert_eq!(wrong_user.status(), StatusCode::UNAUTHORIZED);
    let wrong_user_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(wrong_user.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();

    for _ in 0..4 {
        let r = send_json(
            &app,
            "/api/auth/local/login",
            origin,
            None,
            "application/json",
            json!({"username": "admin", "password": "wrong-password"}),
        )
        .await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }
    let fifth_bad = send_json(
        &app,
        "/api/auth/local/login",
        origin,
        None,
        "application/json",
        json!({"username": "admin", "password": "wrong-password"}),
    )
    .await;
    assert_eq!(fifth_bad.status(), StatusCode::UNAUTHORIZED);
    let fifth_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(fifth_bad.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        wrong_user_body["error"]["message"],
        fifth_body["error"]["message"]
    );

    // 6th attempt inside window is throttled (429 + Retry-After).
    let throttled = send_json(
        &app,
        "/api/auth/local/login",
        origin,
        None,
        "application/json",
        json!({"username": "admin", "password": "initial-admin-pw"}),
    )
    .await;
    assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(throttled.headers().contains_key(header::RETRY_AFTER));

    // Clear throttle and sign in twice (two browser sessions); cookie lacks `; Secure` on LAN HTTP.
    auth.inner
        .local
        .as_ref()
        .unwrap()
        .throttle_clear("user:admin");
    let login1 = send_json(
        &app,
        "/api/auth/local/login",
        origin,
        None,
        "application/json",
        json!({"username": "admin", "password": "initial-admin-pw"}),
    )
    .await;
    assert_eq!(login1.status(), StatusCode::OK);
    let line1 = set_cookie_line(&login1);
    assert!(!line1.contains("; Secure"));
    assert!(line1.contains("HttpOnly"));
    assert!(line1.contains("SameSite=Lax"));
    let cookie1 = extract_session_cookie(&login1);

    let login2 = send_json(
        &app,
        "/api/auth/local/login",
        origin,
        None,
        "application/json",
        json!({"username": "admin", "password": "initial-admin-pw"}),
    )
    .await;
    let cookie2 = extract_session_cookie(&login2);

    // Restart: fresh InstanceStore + Auth::local still accepts cookie1.
    drop(app);
    drop(auth);
    drop(store);
    let store = open_store(&dir);
    let auth = Auth::local_with_params(
        local_config(store.installation_id(), origin, false),
        store.clone(),
        LocalPasswordParams::FAST_FOR_TEST,
    )
    .unwrap();
    let app = router(auth.clone());

    let session_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/auth/session")
                .header(header::COOKIE, &cookie1)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(session_ok.status(), StatusCode::OK);

    // Forged/unissued second-identity cookie is rejected (401) before password change.
    // (Note: issue_local itself enforces derived owner equality; mint a foreign HS256 cookie directly.)
    let other_cookie = {
        let mut fake_claims = serde_json::json!({
            "iss": "microcrab-test",
            "aud": "microcrab-web-test",
            "sub": "other-subject",
            "provider_issuer": crate::instance::store::local_issuer(store.installation_id()),
            "owner": crate::auth::derive_owner(
                &crate::instance::store::local_issuer(store.installation_id()),
                "other-subject"
            ).unwrap(),
            "name": "Other",
            "iat": crate::auth::now().unwrap(),
            "nbf": crate::auth::now().unwrap(),
            "jti": Uuid::new_v4().to_string(),
            "generation": "persistent-browser-v1"
        });
        let _ = &mut fake_claims;
        format!(
            "{SESSION_COOKIE}={}",
            crate::auth::jwt::sign_hs256(&fake_claims, TEST_JWT_SECRET.as_bytes()).unwrap()
        )
    };
    let denied = send_json(
        &app,
        "/api/auth/local/password",
        origin,
        Some(&other_cookie),
        "application/json",
        json!({"current_password": "initial-admin-pw", "new_password": "new-strong-password"}),
    )
    .await;
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);

    // Wrong current password -> 401; weak new password -> 400.
    let bad_cur = send_json(
        &app,
        "/api/auth/local/password",
        origin,
        Some(&cookie1),
        "application/json",
        json!({"current_password": "wrong-password", "new_password": "new-strong-password"}),
    )
    .await;
    assert_eq!(bad_cur.status(), StatusCode::UNAUTHORIZED);
    let weak = send_json(
        &app,
        "/api/auth/local/password",
        origin,
        Some(&cookie1),
        "application/json",
        json!({"current_password": "initial-admin-pw", "new_password": "short"}),
    )
    .await;
    assert_eq!(weak.status(), StatusCode::BAD_REQUEST);

    // Valid password change revokes BOTH cookie1 and cookie2 and issues fresh cookie3.
    let changed = send_json(
        &app,
        "/api/auth/local/password",
        origin,
        Some(&cookie1),
        "application/json",
        json!({"current_password": "initial-admin-pw", "new_password": "new-strong-password"}),
    )
    .await;
    assert_eq!(changed.status(), StatusCode::OK);
    let cookie3 = extract_session_cookie(&changed);

    for old in [&cookie1, &cookie2] {
        let r = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/auth/session")
                    .header(header::COOKIE, old)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }
    let fresh_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/auth/session")
                .header(header::COOKIE, &cookie3)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(fresh_ok.status(), StatusCode::OK);

    // Old password rejected, new password accepted.
    let old_login = send_json(
        &app,
        "/api/auth/local/login",
        origin,
        None,
        "application/json",
        json!({"username": "admin", "password": "initial-admin-pw"}),
    )
    .await;
    assert_eq!(old_login.status(), StatusCode::UNAUTHORIZED);
    let new_login = send_json(
        &app,
        "/api/auth/local/login",
        origin,
        None,
        "application/json",
        json!({"username": "admin", "password": "new-strong-password"}),
    )
    .await;
    assert_eq!(new_login.status(), StatusCode::OK);
    let cookie4 = extract_session_cookie(&new_login);

    // Logout revokes grant persistently across restart.
    let out = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/logout")
                .header(header::ORIGIN, origin)
                .header(header::COOKIE, &cookie4)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(out.status(), StatusCode::NO_CONTENT);
    drop(app);
    drop(auth);
    drop(store);
    let store = open_store(&dir);
    let auth = Auth::local_with_params(
        local_config(store.installation_id(), origin, false),
        store.clone(),
        LocalPasswordParams::FAST_FOR_TEST,
    )
    .unwrap();
    let app = router(auth);
    let after_logout = app
        .oneshot(
            Request::builder()
                .uri("/api/auth/session")
                .header(header::COOKIE, &cookie4)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(after_logout.status(), StatusCode::UNAUTHORIZED);

    // Subject stays immutable across password change.
    let reloaded = store.load_local_account().unwrap().unwrap();
    assert_eq!(reloaded.subject, account.subject);
    assert_eq!(reloaded.credential_version, 2);
}

#[tokio::test]
async fn https_local_auth_sets_secure_cookie_and_oidc_mode_hides_local_routes() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir);
    let id = store.installation_id();
    let lan_http = "http://192.0.2.10:4096";
    assert!(local_config(id, lan_http, false).validate().is_ok());
    assert!(local_config(id, lan_http, true).validate().is_err());
    assert!(
        local_config(id, "https://nas.example.test", true)
            .validate()
            .is_ok()
    );
    assert!(format!("{:?}", local_config(id, lan_http, false)).contains("[REDACTED]"));

    let origin = "https://nas.example.test";
    let pw_hash = hash_password("strong-https-pw", LocalPasswordParams::FAST_FOR_TEST).unwrap();
    claim_local(&store, Uuid::new_v4(), "admin", "Admin", &pw_hash, 1_000).unwrap();
    let auth = Auth::local_with_params(
        local_config(store.installation_id(), origin, true),
        store,
        LocalPasswordParams::FAST_FOR_TEST,
    )
    .unwrap();
    let app = router(auth);
    let res = send_json(
        &app,
        "/api/auth/local/login",
        origin,
        None,
        "application/json",
        json!({"username": "admin", "password": "strong-https-pw"}),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert!(set_cookie_line(&res).contains("; Secure"));

    // OIDC mode rejects local routes with 404.
    let oidc = Auth::new(AuthConfig {
        dev_oidc: false,
        issuer: "https://idp.example.test".into(),
        discovery: false,
        authorization_endpoint: Some("https://idp.example.test/auth".into()),
        token_endpoint: Some("https://idp.example.test/token".into()),
        jwks_uri: Some("https://idp.example.test/jwks".into()),
        end_session_endpoint: None,
        post_logout_redirect_uri: None,
        rp_logout: false,
        require_callback_iss: Some(false),
        client_id: "mc".into(),
        client_secret: None,
        token_endpoint_auth_method: TokenAuthMethod::ClientSecretPost,
        scopes: vec!["openid".into()],
        clock_skew_seconds: 60,
        max_id_token_lifetime_seconds: 3600,
        jwks_max_keys: 4,
        redirect_uri: "https://nas.example.test/api/auth/callback".into(),
        post_login_redirect: "/".into(),
        allowed_origins: vec![origin.into()],
        jwt_secret: TEST_JWT_SECRET.into(),
        jwt_issuer: "microcrab-oidc".into(),
        jwt_audience: "microcrab-web".into(),
        cookie_secure: true,
        _legacy_session_ttl_seconds: None,
        allow_http_loopback: false,
    })
    .unwrap();
    let oidc_app = router(oidc);
    let r1 = send_json(
        &oidc_app,
        "/api/auth/local/login",
        origin,
        None,
        "application/json",
        json!({"username": "admin", "password": "strong-https-pw"}),
    )
    .await;
    assert_eq!(r1.status(), StatusCode::NOT_FOUND);
    let r2 = send_json(
        &oidc_app,
        "/api/auth/local/password",
        origin,
        None,
        "application/json",
        json!({"current_password": "a", "new_password": "long-enough-password"}),
    )
    .await;
    assert_eq!(r2.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn desktop_loopback_login_and_pkce_exchange_in_local_mode() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};

    let dir = TempDir::new().unwrap();
    let store = open_store(&dir);
    let origin = "http://127.0.0.1:18581";
    let hash = hash_password("desktop-local-pw", LocalPasswordParams::FAST_FOR_TEST).unwrap();
    let _account = claim_local(&store, Uuid::new_v4(), "admin", "Local Admin", &hash, 1_000).unwrap();
    let auth = Auth::local_with_params(
        local_config(store.installation_id(), origin, false),
        store,
        LocalPasswordParams::FAST_FOR_TEST,
    )
    .unwrap();
    let app = router(auth);

    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));

    // Step 1: GET /api/auth/desktop/login redirects to /login?desktop_state=... and sets LOGIN_COOKIE.
    let start = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/auth/desktop/login?redirect_uri=http://127.0.0.1:49999/callback&code_challenge={challenge}&code_challenge_method=S256&state=desk-local-1"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(start.status(), StatusCode::TEMPORARY_REDIRECT);
    let loc = start.headers().get(header::LOCATION).unwrap().to_str().unwrap().to_owned();
    let desktop_state = loc
        .strip_prefix("/login?desktop_state=")
        .expect("expected /login?desktop_state= redirect")
        .to_owned();
    let login_cookie_header = start
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    // Step 2: Browser /login posts credentials + desktop_state with LOGIN_COOKIE.
    let login_resp = send_json(
        &app,
        "/api/auth/local/login",
        origin,
        Some(&login_cookie_header),
        "application/json",
        json!({
            "username": "admin",
            "password": "desktop-local-pw",
            "desktop_state": desktop_state,
        }),
    )
    .await;
    assert_eq!(login_resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(login_resp.into_body(), 16 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let redirect = body["desktop_redirect"].as_str().unwrap();
    let parsed = url::Url::parse(redirect).unwrap();
    let mut code = None;
    let mut state = None;
    for (k, v) in parsed.query_pairs() {
        if k == "code" { code = Some(v.into_owned()); } else if k == "state" { state = Some(v.into_owned()); }
    }
    assert_eq!(state.as_deref(), Some("desk-local-1"));
    let code = code.expect("desktop_code in redirect");

    // Step 3: Desktop exchanges desktop_code + PKCE verifier for Bearer token.
    let ex_resp = send_json(
        &app,
        "/api/auth/desktop/exchange",
        origin,
        None,
        "application/json",
        json!({
            "code": code,
            "code_verifier": verifier,
            "redirect_uri": "http://127.0.0.1:49999/callback",
        }),
    )
    .await;
    assert_eq!(ex_resp.status(), StatusCode::OK);
    let ex_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(ex_resp.into_body(), 16 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let token = ex_json["access_token"].as_str().unwrap();
    assert_eq!(ex_json["token_type"], "Bearer");
    assert_eq!(ex_json["effective_role"]["role"], "admin");

    // Step 4: Bearer token authenticates /api/auth/session and /api/auth/logout.
    let sess = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/auth/session")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sess.status(), StatusCode::OK);

    let out = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/logout")
                .header(header::ORIGIN, origin)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(out.status(), StatusCode::NO_CONTENT);
}
