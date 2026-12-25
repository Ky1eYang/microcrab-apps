//! Same-listener integration and issuer security boundaries. No private paths.
use super::*;
use axum::http::{HeaderMap, StatusCode, header};
use serde_json::{Value, json};

fn config() -> AuthConfig {
    serde_json::from_value(json!({
        "dev_oidc":true,"issuer":"http://127.0.0.1:1/obsolete",
        "client_id":"embedded-client","redirect_uri":"http://127.0.0.1:0/api/auth/callback",
        "allowed_origins":["http://127.0.0.1:1"],
        "jwt_secret":"embedded-only-test-application-secret-32-bytes",
        "cookie_secure":false,"allow_http_loopback":true
    }))
    .unwrap()
}
struct Fixture {
    auth: Auth,
    provider: Provider,
    base: String,
    client: reqwest::Client,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn start() -> Fixture {
    start_with(config()).await
}
async fn start_with(config: AuthConfig) -> Fixture {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    // Listener is bound but deliberately not served: metadata must bootstrap
    // without self-HTTP. A bounded wait makes a discovery regression observable.
    let auth = tokio::time::timeout(
        Duration::from_secs(30),
        Auth::for_listener(config, Some(address)),
    )
    .await
    .unwrap()
    .unwrap();
    let provider = auth.inner.provider.clone().unwrap();
    let app = super::super::router(auth.clone()).merge(super::router(auth.clone()));
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Fixture {
        auth,
        provider,
        base: format!("http://{address}"),
        client: microcrab_generate_transport::http::client_builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap(),
        task,
    }
}
fn set_cookie(response: &reqwest::Response, name: &str) -> String {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .find_map(|value| {
            value
                .strip_prefix(&format!("{name}="))
                .map(|rest| rest.split(';').next().unwrap().to_owned())
        })
        .unwrap()
}
impl Fixture {
    async fn begin(&self, subject: &str) -> (String, String) {
        let response = self
            .client
            .get(format!("{}/api/auth/login", self.base))
            .query(&[("login_hint", subject)])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        let binding = set_cookie(&response, super::super::LOGIN_COOKIE);
        let authorization = response.headers()[header::LOCATION].to_str().unwrap();
        assert!(authorization.starts_with(&format!("{}/api/dev/oidc/authorize?", self.base)));
        let response = self.client.get(authorization).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        (
            response.headers()[header::LOCATION]
                .to_str()
                .unwrap()
                .to_owned(),
            binding,
        )
    }
    async fn callback(&self, target: &str, binding: &str) -> reqwest::Response {
        self.client
            .get(target)
            .header(
                header::COOKIE,
                format!("{}={binding}", super::super::LOGIN_COOKIE),
            )
            .send()
            .await
            .unwrap()
    }
    async fn login(&self, subject: &str) -> String {
        let (target, binding) = self.begin(subject).await;
        let response = self.callback(&target, &binding).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        set_cookie(&response, super::super::SESSION_COOKIE)
    }
    fn principal(&self, token: &str) -> super::super::Principal {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            format!("{}={token}", super::super::SESSION_COOKIE)
                .parse()
                .unwrap(),
        );
        self.auth.authenticate(&headers).unwrap()
    }
}

#[tokio::test]
async fn same_listener_bootstrap_login_state_logout_and_stable_isolated_owners() {
    let fixture = start().await;
    let response = fixture
        .client
        .get(format!(
            "{}/api/dev/oidc/.well-known/openid-configuration",
            fixture.base
        ))
        .header(header::HOST, "attacker.invalid")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let document: Value = response.json().await.unwrap();
    assert_eq!(document, fixture.provider.metadata());
    assert_eq!(document["issuer"], format!("{}/api/dev/oidc", fixture.base));
    let (target, binding) = fixture.begin("alice").await;
    assert_eq!(
        fixture.callback(&target, "wrong-browser").await.status(),
        StatusCode::UNAUTHORIZED
    );
    let mut wrong_issuer = url::Url::parse(&target).unwrap();
    let pairs: Vec<_> = wrong_issuer
        .query_pairs()
        .into_owned()
        .filter(|(key, _)| key != "iss")
        .collect();
    wrong_issuer.set_query(None);
    wrong_issuer
        .query_pairs_mut()
        .extend_pairs(pairs)
        .append_pair("iss", "http://127.0.0.1:1");
    assert_eq!(
        fixture
            .callback(wrong_issuer.as_str(), &binding)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let alice_response = fixture.callback(&target, &binding).await;
    assert_eq!(alice_response.status(), StatusCode::SEE_OTHER);
    let alice_token = set_cookie(&alice_response, super::super::SESSION_COOKIE);
    assert_eq!(
        fixture.callback(&target, &binding).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let alice = fixture.principal(&alice_token);
    assert_eq!(alice.subject, "alice");
    assert_eq!(
        alice.owner,
        fixture.principal(&fixture.login("alice").await).owner
    );
    assert_ne!(
        alice.owner,
        fixture.principal(&fixture.login("bob").await).owner
    );
    let response = fixture
        .client
        .post(format!("{}/api/auth/logout", fixture.base))
        .header(header::ORIGIN, &fixture.base)
        .header(
            header::COOKIE,
            format!("{}={alice_token}", super::super::SESSION_COOKIE),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    let response = fixture
        .client
        .get(body["redirect"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        response.headers()[header::LOCATION],
        format!("{}/login", fixture.base)
    );
    assert!(fixture.auth.check_active(&alice).is_err());
}

fn authorize(provider: &Provider, subject: &str) -> (String, String) {
    let verifier = "a".repeat(64);
    let target = provider
        .authorize(http::Authorize {
            client_id: provider.0.config.client_id.clone(),
            redirect_uri: provider.0.config.redirect_uri.clone(),
            response_type: "code".into(),
            scope: "openid profile".into(),
            state: "test-state".into(),
            nonce: "test-nonce".into(),
            code_challenge: URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
            code_challenge_method: "S256".into(),
            login_hint: Some(subject.into()),
        })
        .unwrap();
    let url = url::Url::parse(&target).unwrap();
    (
        url.query_pairs()
            .find(|(key, _)| key == "code")
            .unwrap()
            .1
            .into_owned(),
        verifier,
    )
}
fn form(provider: &Provider, code: String, verifier: String) -> http::Token {
    http::Token {
        grant_type: "authorization_code".into(),
        code,
        redirect_uri: provider.0.config.redirect_uri.clone(),
        code_verifier: verifier,
        client_id: Some(provider.0.config.client_id.clone()),
        client_secret: provider.0.config.client_secret.clone(),
    }
}

#[tokio::test]
async fn grants_are_bounded_expiring_single_use_and_bind_pkce_client_redirect() {
    let fixture = start().await;
    let provider = &fixture.provider;
    for field in ["pkce", "client", "redirect", "expired"] {
        let (code, verifier) = authorize(provider, "arbitrary:user@example.test");
        let mut bad = form(provider, code.clone(), verifier.clone());
        match field {
            "pkce" => bad.code_verifier = "b".repeat(64),
            "client" => bad.client_id = Some("another-client".into()),
            "redirect" => bad.redirect_uri.push_str("/elsewhere"),
            _ => {
                provider
                    .0
                    .grants
                    .lock()
                    .unwrap()
                    .get_mut(&code)
                    .unwrap()
                    .expires = Instant::now() - Duration::from_secs(1)
            }
        }
        assert!(matches!(provider.token(bad), Err(AuthError::Unauthorized)));
        assert!(matches!(
            provider.token(form(provider, code, verifier)),
            Err(AuthError::Unauthorized)
        ));
    }
    for _ in 0..MAX_GRANTS {
        authorize(provider, "alice");
    }
    let query = http::Authorize {
        client_id: provider.0.config.client_id.clone(),
        redirect_uri: provider.0.config.redirect_uri.clone(),
        response_type: "code".into(),
        scope: "openid".into(),
        state: "s".into(),
        nonce: "n".into(),
        code_challenge: "a".repeat(43),
        code_challenge_method: "S256".into(),
        login_hint: None,
    };
    assert!(matches!(
        provider.authorize(query),
        Err(AuthError::Unavailable)
    ));
    assert_eq!(provider.0.grants.lock().unwrap().len(), MAX_GRANTS);
}

#[tokio::test]
async fn signed_tokens_reuse_full_rp_validation_and_jwks_refresh_after_rotation() {
    let fixture = start().await;
    let (code, verifier) = authorize(&fixture.provider, "alice");
    let result = fixture
        .provider
        .token(form(&fixture.provider, code, verifier))
        .unwrap();
    let id = result["id_token"].as_str().unwrap();
    let access = result["access_token"].as_str().unwrap();
    assert!(
        fixture
            .auth
            .verify_identity(id, "test-nonce", access)
            .await
            .is_ok()
    );
    for (id, nonce, access) in [
        (id, "wrong-nonce", access),
        (id, "test-nonce", "wrong-access"),
        (access, "test-nonce", access),
    ] {
        assert!(matches!(
            fixture.auth.verify_identity(id, nonce, access).await,
            Err(AuthError::Unauthorized)
        ));
    }
    fixture.provider.0.keys.lock().unwrap().rotate().unwrap();
    assert_eq!(
        fixture.provider.0.keys.lock().unwrap().jwks()["keys"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let (code, verifier) = authorize(&fixture.provider, "bob");
    let rotated = fixture
        .provider
        .token(form(&fixture.provider, code, verifier))
        .unwrap();
    let new_id = rotated["id_token"].as_str().unwrap();
    assert_ne!(
        crate::auth::jwt::header(id).unwrap().kid,
        crate::auth::jwt::header(new_id).unwrap().kid
    );
    assert!(
        fixture
            .auth
            .verify_identity(
                new_id,
                "test-nonce",
                rotated["access_token"].as_str().unwrap()
            )
            .await
            .is_ok()
    );
    assert!(
        fixture
            .auth
            .verify_identity(id, "test-nonce", access)
            .await
            .is_ok()
    );
    assert_eq!(
        fixture
            .client
            .post(format!("{}/api/dev/oidc/rotate", fixture.base))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn public_provider_is_absent_for_external_selection_and_listener_is_required() {
    let mut config = config();
    assert_eq!(
        Auth::for_listener(config.clone(), None).await.err(),
        Some(AuthError::ConfigurationReason("listener_missing"))
    );
    assert_eq!(
        Auth::for_listener(config.clone(), Some("0.0.0.0:0".parse().unwrap()))
            .await
            .err(),
        Some(AuthError::ConfigurationReason("listener_port_zero"))
    );
    config.dev_oidc = false;
    config.discovery = false;
    config.authorization_endpoint = Some("http://127.0.0.1:1/authorize".into());
    config.token_endpoint = Some("http://127.0.0.1:1/token".into());
    config.jwks_uri = Some("http://127.0.0.1:1/jwks".into());
    let auth = Auth::for_listener(config, None).await.unwrap();
    assert!(auth.inner.provider.is_none());
    use tower::ServiceExt;
    let response = super::router(auth)
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/dev/oidc/jwks")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn dev_oidc_supports_lan_listener_any_origin_and_named_failure_reasons() {
    let lan_cfg: AuthConfig = serde_json::from_value(json!({
        "dev_oidc": true,
        "client_id": "embedded-client",
        "redirect_uri": "http://192.168.1.20:4096/api/auth/callback",
        "jwt_secret": "embedded-only-test-application-secret-32-bytes",
        "cookie_secure": false
    }))
    .unwrap();
    let auth = Auth::for_listener(lan_cfg.clone(), Some("0.0.0.0:4096".parse().unwrap()))
        .await
        .unwrap();
    assert_eq!(auth.server_origin(), "http://192.168.1.20:4096");
    assert_eq!(
        auth.inner.config.issuer,
        "http://192.168.1.20:4096/api/dev/oidc"
    );
    assert_eq!(
        auth.inner.config.post_logout_redirect_uri.as_deref(),
        Some("http://192.168.1.20:4096/login")
    );
    let metadata = auth.inner.provider.as_ref().unwrap().metadata();
    assert_eq!(metadata["issuer"], "http://192.168.1.20:4096/api/dev/oidc");
    assert_eq!(
        metadata["authorization_endpoint"],
        "http://192.168.1.20:4096/api/dev/oidc/authorize"
    );

    // Any valid HTTP/HTTPS origin passes in dev mode, while invalid origins stay blocked.
    for origin in [
        "http://192.168.1.20:4096",
        "http://10.0.0.5:5173",
        "https://remote-dev.example",
    ] {
        let mut headers = HeaderMap::new();
        headers.insert(header::ORIGIN, origin.parse().unwrap());
        assert!(auth.check_origin(&headers).is_ok(), "expected origin {origin} to pass");
    }
    let mut bad_origin = HeaderMap::new();
    bad_origin.insert(header::ORIGIN, "javascript:alert(1)".parse().unwrap());
    assert_eq!(auth.check_origin(&bad_origin), Err(AuthError::Forbidden));

    // Invalid redirect_uri forms and cookie_secure=true with HTTP origin fail with named reasons.
    for bad_uri in [
        "http://192.168.1.20:4096/wrong/path",
        "http://user:pass@192.168.1.20:4096/api/auth/callback",
        "http://192.168.1.20:4096/api/auth/callback?x=1",
        "http://192.168.1.20:4096/api/auth/callback#frag",
        "ftp://192.168.1.20:4096/api/auth/callback",
    ] {
        let mut bad = lan_cfg.clone();
        bad.redirect_uri = bad_uri.into();
        assert_eq!(
            Auth::for_listener(bad, Some("0.0.0.0:4096".parse().unwrap()))
                .await
                .err(),
            Some(AuthError::ConfigurationReason("redirect_uri_invalid")),
            "expected redirect_uri_invalid for {bad_uri}"
        );
    }
    let mut secure_http = lan_cfg.clone();
    secure_http.cookie_secure = true;
    assert_eq!(
        Auth::for_listener(secure_http, Some("0.0.0.0:4096".parse().unwrap()))
            .await
            .err(),
        Some(AuthError::ConfigurationReason(
            "cookie_secure_requires_https"
        ))
    );
    // HTTPS redirect_uri with cookie_secure=true is valid on a non-loopback listener.
    let mut secure_https = lan_cfg;
    secure_https.redirect_uri = "https://dev.lan.example/api/auth/callback".into();
    secure_https.cookie_secure = true;
    let https_auth = Auth::for_listener(secure_https, Some("[::]:4096".parse().unwrap()))
        .await
        .unwrap();
    assert_eq!(https_auth.server_origin(), "https://dev.lan.example");
}

#[tokio::test]
async fn confidential_basic_client_uses_same_flow_and_bad_secret_consumes_grant() {
    let mut config = config();
    config.client_secret = Some("test-only&secret:+encoded".into());
    config.token_endpoint_auth_method = super::super::TokenAuthMethod::ClientSecretBasic;
    let fixture = start_with(config).await;
    assert_eq!(
        fixture.principal(&fixture.login("alice").await).subject,
        "alice"
    );
    let (code, verifier) = authorize(&fixture.provider, "bob");
    let mut bad = form(&fixture.provider, code.clone(), verifier.clone());
    bad.client_secret = Some("incorrect-secret".into());
    assert!(matches!(
        fixture.provider.token(bad),
        Err(AuthError::Unauthorized)
    ));
    assert!(matches!(
        fixture
            .provider
            .token(form(&fixture.provider, code, verifier)),
        Err(AuthError::Unauthorized)
    ));
}

#[test]
fn logout_hint_preserves_expired_and_future_issue_time_policy() {
    let ring = keys::KeyRing::new().unwrap();
    let config = config();
    for (iat, nbf, exp) in [(1, 1, 2), (now().unwrap() + 3600, now().unwrap() + 3600, 1)] {
        let claims = json!({"iss":config.issuer,"aud":config.client_id,
            "azp":config.client_id,"token_use":"id","iat":iat,"nbf":nbf,"exp":exp});
        let token = ring.sign(&claims).unwrap();
        assert!(ring.verify_logout(&token, &config).is_ok());
        for (field, value) in [
            ("iss", json!("other-issuer")),
            ("aud", json!("other-client")),
            ("azp", json!("other-client")),
            ("token_use", json!("access")),
        ] {
            let mut invalid = claims.clone();
            invalid[field] = value;
            assert!(
                ring.verify_logout(&ring.sign(&invalid).unwrap(), &config)
                    .is_err()
            );
        }
        let mut missing = claims.clone();
        missing.as_object_mut().unwrap().remove("exp");
        assert!(
            ring.verify_logout(&ring.sign(&missing).unwrap(), &config)
                .is_err()
        );
    }
}

#[tokio::test]
async fn dev_oidc_accepts_any_cross_origin_and_advertises_dev_mode_on_session_probe() {
    let mut cfg = config();
    cfg.allowed_origins = vec![];
    let fixture = start_with(cfg).await;

    // Unauthenticated /api/auth/session advertises dev_oidc: true so /login shows the warning.
    let probe = fixture
        .client
        .get(format!("{}/api/auth/session", fixture.base))
        .send()
        .await
        .unwrap();
    assert_eq!(probe.status(), StatusCode::UNAUTHORIZED);
    let probe_body: Value = probe.json().await.unwrap();
    assert_eq!(probe_body["dev_oidc"], json!(true));

    let remote_origin = "http://192.168.1.50:5173";
    let login = fixture
        .client
        .get(format!(
            "{}/api/auth/login?login_hint=alice&return_origin=http%3A%2F%2F192.168.1.50%3A5173",
            fixture.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::TEMPORARY_REDIRECT);
    assert!(
        login.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("SameSite=Lax")
    );
    let binding = set_cookie(&login, super::super::LOGIN_COOKIE);
    let authorize = fixture
        .client
        .get(login.headers()[header::LOCATION].to_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(authorize.status(), StatusCode::TEMPORARY_REDIRECT);
    let callback = authorize.headers()[header::LOCATION].to_str().unwrap();
    let done = fixture.callback(callback, &binding).await;
    assert_eq!(done.status(), StatusCode::SEE_OTHER);
    assert_eq!(done.headers()[header::LOCATION], format!("{remote_origin}/"));
    let session = set_cookie(&done, super::super::SESSION_COOKIE);
    let session_cookie = done
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with(super::super::SESSION_COOKIE))
        .unwrap();
    assert!(session_cookie.contains("SameSite=Lax"));
    assert!(!session_cookie.contains("; Secure"));

    // Rotate accepts any valid HTTP(S) Origin header in dev mode.
    let rotate = fixture
        .client
        .post(format!("{}/api/dev/oidc/rotate", fixture.base))
        .header(header::ORIGIN, remote_origin)
        .send()
        .await
        .unwrap();
    assert_eq!(rotate.status(), StatusCode::NO_CONTENT);

    let logout = fixture
        .client
        .post(format!("{}/api/auth/logout", fixture.base))
        .header(header::ORIGIN, remote_origin)
        .header(
            header::COOKIE,
            format!("{}={session}", super::super::SESSION_COOKIE),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(logout.status(), StatusCode::OK);
    let payload: Value = logout.json().await.unwrap();
    let end = fixture
        .client
        .get(payload["redirect"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(end.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        end.headers()[header::LOCATION],
        format!("{remote_origin}/login")
    );

    let userinfo_logout = fixture
        .client
        .get(format!("{}/api/dev/oidc/logout", fixture.base))
        .query(&[
            ("client_id", fixture.auth.inner.config.client_id.as_str()),
            (
                "post_logout_redirect_uri",
                "http://user:pass@192.168.1.50:5173/login",
            ),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(userinfo_logout.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn dev_oidc_https_proxy_origin_completes_callback_in_process() {
    use axum::body::Body;
    use tower::ServiceExt;

    let mut config = config();
    config.redirect_uri = "https://microcrab.lan.internal/api/auth/callback".into();
    config.allowed_origins = vec!["https://microcrab.lan.internal".into()];
    config.cookie_secure = false;
    let auth = Auth::for_listener(config, Some("127.0.0.1:4096".parse().unwrap()))
        .await
        .unwrap();
    let app = super::super::router(auth.clone()).merge(router(auth));

    let login = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/auth/login")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::TEMPORARY_REDIRECT);
    let login_cookie = login.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let authorize_url =
        url::Url::parse(login.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    let authorize_path = format!(
        "{}?{}",
        authorize_url.path(),
        authorize_url.query().unwrap_or_default()
    );

    let authorize = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri(authorize_path)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(authorize.status(), StatusCode::TEMPORARY_REDIRECT);
    let callback_url =
        url::Url::parse(authorize.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    assert_eq!(callback_url.origin().ascii_serialization(), "https://microcrab.lan.internal");
    let callback_path = format!(
        "{}?{}",
        callback_url.path(),
        callback_url.query().unwrap_or_default()
    );

    let callback = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri(callback_path)
                .header(header::COOKIE, &login_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(callback.status(), StatusCode::SEE_OTHER);
    let session_cookie = callback
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with(super::super::SESSION_COOKIE))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let session = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/auth/session")
                .header(header::COOKIE, &session_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(session.status(), StatusCode::OK);
    let body = axum::body::to_bytes(session.into_body(), 16 * 1024)
        .await
        .unwrap();
    let payload: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(payload["authenticated"], true);
    assert_eq!(payload["principal"]["display_name"], "alice");
}
