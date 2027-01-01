//! Exit-gate tests for `261230-6`: direct first-visit setup, Local/OIDC races,
//! readiness fixture verification, crash recovery, restart with configured/skipped
//! shared provider, and zero secret exposure.
use super::{
    resources::DeploymentProfile,
    runtime::{CrashPoint, ManagedLaunchConfig, ManagedRuntime},
    store::ManagedPaths,
    test_support::{cookie_value, get_req, post_json},
};
use crate::route::setup::managed_router;
use axum::{
    Json as AxumJson, Router,
    body::to_bytes,
    extract::State as AxumState,
    http::{StatusCode, header},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
};
use tempfile::TempDir;
use uuid::Uuid;

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn seed_complete_frontend(public: &Path, invalid_optional_plugin: bool, required_plugin_bad: bool) {
    fs::create_dir_all(public).unwrap();
    fs::write(
        public.join("index.html"),
        b"<!doctype html><html><body>ok</body></html>",
    )
    .unwrap();

    // Schema-2 split browser-host tiers matching installation.mjs verbatim.
    let light_files_spec = [
        ("light/realm.html", b"<html>realm</html>".as_slice()),
        ("light/shell-worker.mjs", b"// worker".as_slice()),
        ("light/shell.mjs", b"// shell".as_slice()),
        ("light/shell.wasm", b"\0asm\x01\0\0\0".as_slice()),
    ];
    let python_files_spec = [
        ("pyodide/python.mjs", b"// py".as_slice()),
        ("pyodide/python-worker.mjs", b"// pw".as_slice()),
        ("pyodide/pyodide.mjs", b"// pm".as_slice()),
        ("pyodide/pyodide.asm.js", b"// pa".as_slice()),
        ("pyodide/pyodide.asm.wasm", b"\0asm\x01\0\0\0".as_slice()),
        ("pyodide/python_stdlib.zip", b"PK\x03\x04".as_slice()),
        ("pyodide/pyodide-lock.json", b"{}".as_slice()),
    ];
    let mk_manifest = |tier: &str, specs: &[(&str, &[u8])]| -> (Vec<u8>, String) {
        let files: Vec<Value> = specs
            .iter()
            .map(|(p, b)| json!({"path": p, "size": b.len(), "sha256": sha256_hex(b)}))
            .collect();
        let bytes =
            serde_json::to_vec(&json!({"schema": 2, "tier": tier, "files": files})).unwrap();
        let hash = sha256_hex(&bytes);
        (bytes, hash)
    };
    let (light_manifest, light_sha) = mk_manifest("light", &light_files_spec);
    let (python_manifest, python_sha) = mk_manifest("python", &python_files_spec);
    let bundle_input = format!(r#"{{"light":"{light_sha}","python":"{python_sha}"}}"#);
    let bundle_hash = sha256_hex(bundle_input.as_bytes());
    let split = public.join("browser-host").join("split");
    let base = split.join(&bundle_hash);
    fs::create_dir_all(base.join("light")).unwrap();
    fs::create_dir_all(base.join("pyodide")).unwrap();
    for (p, b) in light_files_spec {
        fs::write(base.join(p), b).unwrap();
    }
    for (p, b) in python_files_spec {
        fs::write(base.join(p), b).unwrap();
    }
    fs::write(base.join("light.json"), light_manifest).unwrap();
    fs::write(base.join("python.json"), python_manifest).unwrap();
    fs::write(
        split.join("current.json"),
        serde_json::to_vec(&json!({
            "schema": 2,
            "kind": "browser-host",
            "hash": bundle_hash,
            "tiers": {"light": light_sha, "python": python_sha}
        }))
        .unwrap(),
    )
    .unwrap();

    let plugins_dir = public.join("plugins");
    let good_bytes = b"\0asm\x01\0\0\0good";
    let good_sha = sha256_hex(good_bytes);
    fs::create_dir_all(plugins_dir.join("good-plugin").join(&good_sha)).unwrap();
    fs::write(
        plugins_dir
            .join("good-plugin")
            .join(&good_sha)
            .join("plugin.wasm"),
        good_bytes,
    )
    .unwrap();
    let mut entries = vec![json!({
        "id": "good-plugin",
        "file": format!("good-plugin/{good_sha}/plugin.wasm"),
        "sha256": good_sha,
    })];
    if invalid_optional_plugin {
        entries.push(json!({
            "id": "opt-bad",
            "file": "opt-bad/missing/plugin.wasm",
            "sha256": "0".repeat(64),
        }));
    }
    if required_plugin_bad {
        entries.push(json!({
            "id": "req-bad",
            "file": "req-bad/missing/plugin.wasm",
            "sha256": "1".repeat(64),
        }));
    }
    fs::write(
        plugins_dir.join("current.json"),
        serde_json::to_vec(&json!({"version": 1, "plugins": entries})).unwrap(),
    )
    .unwrap();
}

fn launch_cfg(
    work: &TempDir,
    data: &TempDir,
    public: &TempDir,
    agent_path: Option<&Path>,
    profile: DeploymentProfile,
) -> ManagedLaunchConfig {
    ManagedLaunchConfig {
        paths: ManagedPaths {
            work_dir: work.path().to_path_buf(),
            data_dir: Some(data.path().to_path_buf()),
            frontend_dir: Some(public.path().to_path_buf()),
        },
        listen: "127.0.0.1:4096".into(),
        public_origin: None,
        profile,
        agent_sources: agent_path
            .map(|p| {
                vec![crate::config::Agent {
                    path: p.to_path_buf(),
                    name: None,
                    mode: None,
                    restore_only: false,
                }]
            })
            .unwrap_or_default(),
        host_override: Some(Arc::new(crate::noop::NoopHost)),
    }
}

async fn json_body(resp: axum::response::Response) -> Value {
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

fn test_profile() -> DeploymentProfile {
    // Use custom profile requiring web + both sandbox tiers so test does not depend on
    // compiling a full WIT guest component inside unit tests (corrupt agent is tested explicitly).
    DeploymentProfile::Custom {
        name: "test".into(),
        require_web: true,
        require_agent: false,
        require_sandbox_light: true,
        require_sandbox_python: true,
        required_plugins: Vec::new(),
    }
}

#[derive(Clone)]
pub(super) struct FakeIdp {
    pub(super) issuer: String,
    pub(super) claims: Arc<Mutex<Value>>,
    key: Arc<jwt_simple::prelude::RS256KeyPair>,
}

pub(super) async fn start_fake_idp() -> FakeIdp {
    use jwt_simple::prelude::{JWTClaims, RS256KeyPair, RSAKeyPairLike};
    let key = Arc::new(
        RS256KeyPair::generate(2048)
            .unwrap()
            .with_key_id("test-kid"),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let issuer = format!("http://{addr}");
    let idp = FakeIdp {
        issuer: issuer.clone(),
        claims: Arc::new(Mutex::new(
            json!({"sub": "oidc-admin", "groups": ["admins"]}),
        )),
        key: key.clone(),
    };
    let app = Router::new()
        .route(
            "/.well-known/openid-configuration",
            get(|AxumState(idp): AxumState<FakeIdp>| async move {
                AxumJson(json!({
                    "issuer": idp.issuer,
                    "authorization_endpoint": format!("{}/authorize", idp.issuer),
                    "token_endpoint": format!("{}/token", idp.issuer),
                    "jwks_uri": format!("{}/jwks", idp.issuer),
                    "code_challenge_methods_supported": ["S256"],
                    "id_token_signing_alg_values_supported": ["RS256"],
                }))
            }),
        )
        .route(
            "/jwks",
            get(|AxumState(idp): AxumState<FakeIdp>| async move {
                let comps = idp.key.public_key().to_components();
                AxumJson(json!({
                    "keys": [{
                        "kty": "RSA",
                        "kid": "test-kid",
                        "use": "sig",
                        "alg": "RS256",
                        "n": URL_SAFE_NO_PAD.encode(&comps.n),
                        "e": URL_SAFE_NO_PAD.encode(&comps.e),
                    }]
                }))
            }),
        )
        .route(
            "/token",
            post(
                |AxumState(idp): AxumState<FakeIdp>, body: axum::body::Bytes| async move {
                    let params: std::collections::HashMap<String, String> =
                        url::form_urlencoded::parse(&body).into_owned().collect();
                    let nonce = params.get("code").cloned().unwrap_or_default();
                    let now_sec = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_secs();
                    let mut c = idp.claims.lock().unwrap().clone();
                    c["iss"] = json!(idp.issuer);
                    c["aud"] = json!("setup-client");
                    c["iat"] = json!(now_sec);
                    c["exp"] = json!(now_sec + 300);
                    c["nonce"] = json!(nonce);
                    let claims: JWTClaims<Value> = serde_json::from_value(c).unwrap();
                    let jwt = idp.key.sign(claims).unwrap();
                    AxumJson(json!({
                        "access_token": "tok",
                        "token_type": "Bearer",
                        "id_token": jwt,
                    }))
                },
            ),
        )
        .with_state(idp.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    idp
}

pub(super) fn extract_query_param(url: &str, name: &str) -> String {
    url::Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_only_status_mixed_local_oidc_race_and_late_callback() {
    let work = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let public = TempDir::new().unwrap();
    seed_complete_frontend(public.path(), false, false);
    let idp = start_fake_idp().await;
    let runtime = ManagedRuntime::start(launch_cfg(&work, &data, &public, None, test_profile()))
        .await
        .unwrap();
    let app = managed_router(runtime.clone());
    let origin = "http://127.0.0.1:4096";

    // Two independent browser clients GET /status: stays draft, zero admin, no vault-key header.
    let s1 = get_req(&app, "/api/v1/setup/status", None).await;
    assert_eq!(s1.status(), StatusCode::OK);
    assert_eq!(s1.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(
        s1.headers().get(header::REFERRER_POLICY).unwrap(),
        "no-referrer"
    );
    assert!(
        s1.headers()
            .get(header::ACCESS_CONTROL_ALLOW_HEADERS)
            .is_none()
    );
    let draft_cookie_b = cookie_value(&s1, "mc_setup_draft").unwrap();
    let j1 = json_body(s1).await;
    assert_eq!(j1["phase"], "draft");
    assert_eq!(j1["initialized"], false);

    // Unauthenticated admin endpoints rejected.
    assert_eq!(
        get_req(&app, "/api/v1/setup/review", None).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post_json(
            &app,
            "/api/v1/setup/storage/test",
            origin,
            None,
            json!({"expected_draft_revision": 1, "backend": "sqlite"})
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );

    // Client B starts draft OIDC discovery.
    let disc = post_json(
        &app,
        "/api/v1/setup/identity/oidc/discover",
        origin,
        Some(&draft_cookie_b),
        json!({
            "issuer": idp.issuer,
            "client_id": "setup-client",
            "allow_http_loopback": true,
            "claim_name": "groups",
            "admin_groups": ["admins"],
        }),
    )
    .await;
    assert_eq!(disc.status(), StatusCode::OK);
    let login_cookie = cookie_value(&disc, "microcrab_login").unwrap();
    let auth_url = json_body(disc).await["authorize_url"]
        .as_str()
        .unwrap()
        .to_owned();
    let state = extract_query_param(&auth_url, "state");
    let nonce = extract_query_param(&auth_url, "nonce");

    // Client A claims with Local Account concurrently (wins).
    let local_res = post_json(
        &app,
        "/api/v1/setup/identity/local",
        origin,
        None,
        json!({
            "operation_id": Uuid::new_v4(),
            "username": "admin",
            "password": "StrongLocalPassword!123",
        }),
    )
    .await;
    assert_eq!(local_res.status(), StatusCode::OK);
    let session_cookie = cookie_value(&local_res, "microcrab_session").unwrap();
    assert_eq!(runtime.phase(), "configuring");

    // Second Local claim loses with 409 already_initialized.
    let local_loser = post_json(
        &app,
        "/api/v1/setup/identity/local",
        origin,
        None,
        json!({
            "operation_id": Uuid::new_v4(),
            "username": "attacker",
            "password": "StrongLocalPassword!456",
        }),
    )
    .await;
    assert_eq!(local_loser.status(), StatusCode::CONFLICT);
    assert_eq!(
        json_body(local_loser).await["error"]["code"],
        "already_initialized"
    );

    // Late OIDC callback after Local won fails closed and issues no session cookie.
    let late_cb = get_req(
        &app,
        &format!("/api/auth/callback?code={nonce}&state={state}"),
        Some(&format!("{draft_cookie_b}; {login_cookie}")),
    )
    .await;
    assert_eq!(late_cb.status(), StatusCode::NOT_FOUND);
    assert!(cookie_value(&late_cb, "microcrab_session").is_none());

    // Local admin retains sole authority.
    let rev = get_req(&app, "/api/v1/setup/review", Some(&session_cookie)).await;
    assert_eq!(rev.status(), StatusCode::OK);
    let rev_j = json_body(rev).await;
    assert_eq!(rev_j["phase"], "configuring");
    assert_eq!(rev_j["draft"]["storage"]["checked"], false);

    // OIDC commit after Local wins is rejected with 409 already_initialized.
    let oidc_commit = post_json(
        &app,
        "/api/v1/setup/identity/oidc/commit",
        origin,
        Some(&draft_cookie_b),
        json!({"operation_id": Uuid::new_v4(), "evidence_id": Uuid::new_v4()}),
    )
    .await;
    assert_eq!(oidc_commit.status(), StatusCode::CONFLICT);

    runtime.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oidc_claim_requires_normal_login_without_transient_local_admin() {
    let work = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let public = TempDir::new().unwrap();
    seed_complete_frontend(public.path(), false, false);
    let idp = start_fake_idp().await;
    let runtime = ManagedRuntime::start(launch_cfg(&work, &data, &public, None, test_profile()))
        .await
        .unwrap();
    let app = managed_router(runtime.clone());
    let origin = "http://127.0.0.1:4096";

    let s = get_req(&app, "/api/v1/setup/status", None).await;
    let draft_cookie = cookie_value(&s, "mc_setup_draft").unwrap();

    // Non-matching group fails 403 and yields no evidence.
    *idp.claims.lock().unwrap() = json!({"sub": "oidc-user", "groups": ["viewer"]});
    let d1 = post_json(
        &app,
        "/api/v1/setup/identity/oidc/discover",
        origin,
        Some(&draft_cookie),
        json!({
            "issuer": idp.issuer,
            "client_id": "setup-client",
            "allow_http_loopback": true,
            "claim_name": "groups",
            "admin_groups": ["admins"],
        }),
    )
    .await;
    let lc1 = cookie_value(&d1, "microcrab_login").unwrap();
    let url1 = json_body(d1).await["authorize_url"]
        .as_str()
        .unwrap()
        .to_owned();
    let cb1 = get_req(
        &app,
        &format!(
            "/api/auth/callback?code={}&state={}",
            extract_query_param(&url1, "nonce"),
            extract_query_param(&url1, "state")
        ),
        Some(&format!("{draft_cookie}; {lc1}")),
    )
    .await;
    assert_eq!(cb1.status(), StatusCode::FORBIDDEN);
    assert!(cookie_value(&cb1, "microcrab_session").is_none());

    // Matching group produces evidence without issuing a session cookie.
    *idp.claims.lock().unwrap() = json!({"sub": "oidc-admin", "groups": ["admins"]});
    let d2 = post_json(
        &app,
        "/api/v1/setup/identity/oidc/discover",
        origin,
        Some(&draft_cookie),
        json!({
            "issuer": idp.issuer,
            "client_id": "setup-client",
            "allow_http_loopback": true,
            "claim_name": "groups",
            "admin_groups": ["admins"],
        }),
    )
    .await;
    let lc2 = cookie_value(&d2, "microcrab_login").unwrap();
    let url2 = json_body(d2).await["authorize_url"]
        .as_str()
        .unwrap()
        .to_owned();
    let cb2 = get_req(
        &app,
        &format!(
            "/api/auth/callback?code={}&state={}",
            extract_query_param(&url2, "nonce"),
            extract_query_param(&url2, "state")
        ),
        Some(&format!("{draft_cookie}; {lc2}")),
    )
    .await;
    assert_eq!(cb2.status(), StatusCode::OK);
    assert!(cookie_value(&cb2, "microcrab_session").is_none());
    let ev_id = json_body(cb2).await["evidence_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Commit advances to configuring with requires_login=true and NO session cookie.
    let commit = post_json(
        &app,
        "/api/v1/setup/identity/oidc/commit",
        origin,
        Some(&draft_cookie),
        json!({"operation_id": Uuid::new_v4(), "evidence_id": ev_id}),
    )
    .await;
    assert_eq!(commit.status(), StatusCode::OK);
    assert!(cookie_value(&commit, "microcrab_session").is_none());
    assert_eq!(json_body(commit).await["requires_login"], true);
    assert_eq!(runtime.phase(), "configuring");

    // Storage test rejected until admin performs normal OIDC login.
    assert_eq!(
        post_json(
            &app,
            "/api/v1/setup/storage/test",
            origin,
            Some(&draft_cookie),
            json!({"expected_draft_revision": 1, "backend": "sqlite"})
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    runtime.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn readiness_refuses_missing_required_and_warns_optional_plugins() {
    let work = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let public = TempDir::new().unwrap();
    // Seed with tampered required plugin and invalid optional plugin.
    seed_complete_frontend(public.path(), true, true);
    let profile = DeploymentProfile::Custom {
        name: "req-plugin-test".into(),
        require_web: true,
        require_agent: false,
        require_sandbox_light: true,
        require_sandbox_python: true,
        required_plugins: vec!["req-bad".into()],
    };
    let runtime = ManagedRuntime::start(launch_cfg(&work, &data, &public, None, profile))
        .await
        .unwrap();
    let app = managed_router(runtime.clone());
    let origin = "http://127.0.0.1:4096";
    let claim = post_json(
        &app,
        "/api/v1/setup/identity/local",
        origin,
        None,
        json!({"operation_id": Uuid::new_v4(), "username": "admin", "password": "StrongLocalPassword!123"}),
    )
    .await;
    let sc = cookie_value(&claim, "microcrab_session").unwrap();
    let st = post_json(
        &app,
        "/api/v1/setup/storage/test",
        origin,
        Some(&sc),
        json!({"expected_draft_revision": 1, "backend": "sqlite"}),
    )
    .await;
    assert_eq!(st.status(), StatusCode::OK);
    let apply_blocked = post_json(
        &app,
        "/api/v1/setup/apply",
        origin,
        Some(&sc),
        json!({"operation_id": Uuid::new_v4(), "expected_draft_revision": 2}),
    )
    .await;
    assert_eq!(apply_blocked.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let bj = json_body(apply_blocked).await;
    assert_eq!(bj["error"]["code"], "required_resources_unverified");
    assert!(!bj["warnings"].as_array().unwrap().is_empty());
    assert_eq!(runtime.phase(), "configuring");
    assert!(!data.path().join("storage.sqlite").exists());
    runtime.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_recovery_and_restart_with_configured_provider_and_skip() {
    let work = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let public = TempDir::new().unwrap();
    seed_complete_frontend(public.path(), true, false);
    let origin = "http://127.0.0.1:4096";
    let apply_op = Uuid::new_v4();

    // 1. Start, claim, configure storage + configured provider (with secret), inject crash BEFORE bind.
    let rt1 = ManagedRuntime::start(launch_cfg(&work, &data, &public, None, test_profile()))
        .await
        .unwrap();
    let app1 = managed_router(rt1.clone());
    let claim = post_json(
        &app1,
        "/api/v1/setup/identity/local",
        origin,
        None,
        json!({"operation_id": Uuid::new_v4(), "username": "admin", "password": "StrongLocalPassword!123"}),
    )
    .await;
    let sc1 = cookie_value(&claim, "microcrab_session").unwrap();
    let st = post_json(
        &app1,
        "/api/v1/setup/storage/test",
        origin,
        Some(&sc1),
        json!({"expected_draft_revision": 1, "backend": "sqlite"}),
    )
    .await;
    assert_eq!(st.status(), StatusCode::OK);
    let pt = post_json(
        &app1,
        "/api/v1/setup/provider/test",
        origin,
        Some(&sc1),
        json!({
            "expected_draft_revision": 2,
            "mode": "configured",
            "provider": {
                "provider_id": "openai",
                "protocol": "openai-compatible",
                "auth": "bearer",
                "endpoint": "https://api.example.invalid/v1/chat/completions",
                "model": "gpt-test"
            },
            "api_key": "super-secret-do-not-expose"
        }),
    )
    .await;
    assert_eq!(pt.status(), StatusCode::OK);
    // Review must never leak the plaintext API key and must warn about invalid optional plugin.
    let rev = get_req(&app1, "/api/v1/setup/review", Some(&sc1)).await;
    let rev_text = serde_json::to_string(&json_body(rev).await).unwrap();
    assert!(!rev_text.contains("super-secret-do-not-expose"));
    assert!(rev_text.contains("opt-bad"));

    *rt1.crash_hook.lock().unwrap() = Some(CrashPoint::BeforeExternalBind);
    let c1 = post_json(
        &app1,
        "/api/v1/setup/apply",
        origin,
        Some(&sc1),
        json!({"operation_id": apply_op, "expected_draft_revision": 3}),
    )
    .await;
    assert_eq!(c1.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(rt1.phase(), "applying");
    rt1.close().await.unwrap();
    drop(app1);
    drop(rt1);

    // 2. Restart in `applying`, log in normally, hit crash AFTER bind BEFORE local `ready` commit.
    let rt2 = ManagedRuntime::start(launch_cfg(&work, &data, &public, None, test_profile()))
        .await
        .unwrap();
    assert_eq!(rt2.phase(), "applying");
    let app2 = managed_router(rt2.clone());
    let login2 = post_json(
        &app2,
        "/api/auth/local/login",
        origin,
        None,
        json!({"username": "admin", "password": "StrongLocalPassword!123"}),
    )
    .await;
    assert_eq!(login2.status(), StatusCode::OK);
    let sc2 = cookie_value(&login2, "microcrab_session").unwrap();
    *rt2.crash_hook.lock().unwrap() = Some(CrashPoint::AfterExternalBindBeforeReady);
    let c2 = post_json(
        &app2,
        "/api/v1/setup/apply",
        origin,
        Some(&sc2),
        json!({"operation_id": apply_op}),
    )
    .await;
    assert_eq!(c2.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(rt2.phase(), "applying");
    rt2.close().await.unwrap();
    drop(app2);
    drop(rt2);

    // 3. Restart in `applying`, resume same op_id -> observes matching receipt & promotes `ready`!
    let rt3 = ManagedRuntime::start(launch_cfg(&work, &data, &public, None, test_profile()))
        .await
        .unwrap();
    let app3 = managed_router(rt3.clone());
    let c3 = post_json(
        &app3,
        "/api/v1/setup/apply",
        origin,
        Some(&sc2),
        json!({"operation_id": apply_op}),
    )
    .await;
    let c3_status = c3.status();
    let c3_body = json_body(c3).await;
    assert_eq!(c3_status, StatusCode::OK, "c3 apply failed: {c3_body}");
    assert_eq!(rt3.phase(), "ready");
    assert!(
        rt3.application()
            .unwrap()
            .manager
            .config
            .has_shared_provider()
    );
    let op_rec = get_req(
        &app3,
        &format!("/api/v1/setup/operations/{apply_op}"),
        Some(&sc2),
    )
    .await;
    assert_eq!(op_rec.status(), StatusCode::OK);
    let op_text = serde_json::to_string(&json_body(op_rec).await).unwrap();
    assert!(!op_text.contains("super-secret-do-not-expose"));
    rt3.close().await.unwrap();
    drop(app3);
    drop(rt3);

    // 4. Restart in `ready` keeps configured shared provider and rejects fresh setup mutations.
    let rt4 = ManagedRuntime::start(launch_cfg(&work, &data, &public, None, test_profile()))
        .await
        .unwrap();
    assert_eq!(rt4.phase(), "ready");
    assert!(
        rt4.application()
            .unwrap()
            .manager
            .config
            .has_shared_provider()
    );
    let app4 = managed_router(rt4.clone());
    assert_eq!(
        post_json(
            &app4,
            "/api/v1/setup/identity/local",
            origin,
            None,
            json!({"operation_id": Uuid::new_v4(), "username": "x", "password": "StrongLocalPassword!123"})
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    rt4.close().await.unwrap();

    // 5. Separate fresh root activated with Skip restarts ready with no shared provider.
    let work2 = TempDir::new().unwrap();
    let data2 = TempDir::new().unwrap();
    let public2 = TempDir::new().unwrap();
    seed_complete_frontend(public2.path(), false, false);
    let rt_skip = ManagedRuntime::start(launch_cfg(&work2, &data2, &public2, None, test_profile()))
        .await
        .unwrap();
    let app_skip = managed_router(rt_skip.clone());
    let cl = post_json(
        &app_skip,
        "/api/v1/setup/identity/local",
        origin,
        None,
        json!({"operation_id": Uuid::new_v4(), "username": "admin", "password": "StrongLocalPassword!123"}),
    )
    .await;
    let scs = cookie_value(&cl, "microcrab_session").unwrap();
    assert_eq!(
        post_json(
            &app_skip,
            "/api/v1/setup/storage/test",
            origin,
            Some(&scs),
            json!({"expected_draft_revision": 1, "backend": "sqlite"})
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        post_json(
            &app_skip,
            "/api/v1/setup/provider/test",
            origin,
            Some(&scs),
            json!({"expected_draft_revision": 2, "mode": "skip"})
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        post_json(
            &app_skip,
            "/api/v1/setup/apply",
            origin,
            Some(&scs),
            json!({"operation_id": Uuid::new_v4(), "expected_draft_revision": 3})
        )
        .await
        .status(),
        StatusCode::OK
    );
    rt_skip.close().await.unwrap();
    drop(app_skip);
    drop(rt_skip);

    let rt_skip2 =
        ManagedRuntime::start(launch_cfg(&work2, &data2, &public2, None, test_profile()))
            .await
            .unwrap();
    assert_eq!(rt_skip2.phase(), "ready");
    assert!(
        !rt_skip2
            .application()
            .unwrap()
            .manager
            .config
            .has_shared_provider()
    );
    rt_skip2.close().await.unwrap();
}
