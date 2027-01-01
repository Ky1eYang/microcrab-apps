use super::*;
use crate::{
    auth::{Auth, AuthConfig, LOGIN_COOKIE, PendingLogin, SESSION_COOKIE, jwt, now, router},
    instance::{ManagedPaths, store::InstanceStore},
};
use axum::{
    Form, Json as AxumJson, Router as AxumRouter,
    body::Body,
    extract::State as AxumState,
    http::{Request, StatusCode, header},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jwt_simple::prelude::{RS256KeyPair, RSAKeyPairLike};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tempfile::TempDir;
use tower::ServiceExt as _;
use uuid::Uuid;

include!("../tests/idp_test_key.rs");
const TEST_N: &str = "5h7_LD4zst1fY7QnLWiFjGZMXWV3n7LBz2N1BMvef-StOUrltaVOr0sEWfar6HRhCYusawPi3HPphLrVkosUen30aXEsk-eia74cyz1beJ666HK-oPAJu2icH87GuqSbjIoLdEBBha7RrOb_a5YFvtvRFZxVfYx1CuN6-cg3l3T8oNb9ZNtBoIgjQRVCSVz5Kcp-0PT6sk-wCA5IEnj9XTcYyMsxSXH6noGeXQFUuwKnkiMTrXtp_KwjQBb2pdy75_qwc_9vLFkhHgYBpckTeXPot9pSgt7KnzbW4-d0zq_yUsQMQgB_GPDQ6Qz6ksssBIMYLko8XKkgMq9SeJYXVQ";
const KID: &str = "cert-built-in";

#[derive(Clone)]
struct FakeIdp {
    issuer: String,
    grants: Arc<Mutex<HashMap<String, (String, String, Value)>>>,
}

async fn discovery(AxumState(idp): AxumState<FakeIdp>) -> AxumJson<Value> {
    AxumJson(json!({
        "issuer": idp.issuer,
        "authorization_endpoint": format!("{}/authorize", idp.issuer),
        "token_endpoint": format!("{}/token", idp.issuer),
        "jwks_uri": format!("{}/jwks", idp.issuer),
        "code_challenge_methods_supported": ["S256"],
        "id_token_signing_alg_values_supported": ["RS256"],
    }))
}

async fn jwks() -> AxumJson<Value> {
    AxumJson(
        json!({"keys":[{"kty":"RSA","kid":KID,"use":"sig","alg":"RS256","n":TEST_N,"e":"AQAB"}]}),
    )
}

async fn token(
    AxumState(idp): AxumState<FakeIdp>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<AxumJson<Value>, StatusCode> {
    let code = form.get("code").ok_or(StatusCode::BAD_REQUEST)?;
    let (challenge, nonce, extra_claims) = idp
        .grants
        .lock()
        .unwrap()
        .remove(code)
        .ok_or(StatusCode::BAD_REQUEST)?;
    let verifier = form.get("code_verifier").ok_or(StatusCode::BAD_REQUEST)?;
    if URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) != challenge {
        return Err(StatusCode::BAD_REQUEST);
    }
    let current = now().unwrap();
    let mut claims = json!({
        "iss": idp.issuer,
        "aud": ["test-client"],
        "azp": "test-client",
        "iat": current,
        "nbf": current,
        "exp": current + 3600,
        "nonce": nonce,
    });
    for (k, v) in extra_claims.as_object().unwrap() {
        claims[k] = v.clone();
    }
    let id_token = RS256KeyPair::from_pem(TEST_KEY)
        .unwrap()
        .with_key_id(KID)
        .sign(jwt::claims(&claims).unwrap())
        .unwrap();
    Ok(AxumJson(json!({
        "access_token": "opaque",
        "token_type": "Bearer",
        "id_token": id_token,
        "expires_in": 3600
    })))
}

async fn start_idp() -> FakeIdp {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let idp = FakeIdp {
        issuer,
        grants: Arc::new(Mutex::new(HashMap::new())),
    };
    let app = AxumRouter::new()
        .route("/.well-known/openid-configuration", get(discovery))
        .route("/jwks", get(jwks))
        .route("/token", post(token))
        .with_state(idp.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    idp
}

fn oidc_config(issuer: &str) -> AuthConfig {
    serde_json::from_value(json!({
        "issuer": issuer,
        "discovery": true,
        "client_id": "test-client",
        "client_secret": "test-secret",
        "scopes": ["openid", "profile", "groups"],
        "redirect_uri": "http://127.0.0.1:19090/api/auth/callback",
        "allowed_origins": ["http://127.0.0.1:19090"],
        "jwt_secret": "oidc-group-test-secret-32-bytes-minimum",
        "cookie_secure": false,
        "allow_http_loopback": true,
    }))
    .unwrap()
}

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

async fn perform_callback(
    auth: &Auth,
    idp: &FakeIdp,
    extra_claims: Value,
    test_candidate: Option<OidcPolicyCandidate>,
    started_policy_revision: Option<i64>,
) -> axum::response::Response {
    let state = Uuid::new_v4().to_string();
    let binding = Uuid::new_v4().to_string();
    let verifier = "v".repeat(48);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let nonce = Uuid::new_v4().to_string();
    let code = Uuid::new_v4().to_string();
    idp.grants
        .lock()
        .unwrap()
        .insert(code.clone(), (challenge, nonce.clone(), extra_claims));
    auth.inner.pending.lock().unwrap().insert(
        state.clone(),
        PendingLogin {
            verifier,
            nonce,
            binding: binding.clone(),
            return_origin: None,
            desktop_flow: None,
            expires: now().unwrap() + 300,
            test_candidate,
            started_policy_revision,
        },
    );
    router(auth.clone())
        .oneshot(
            Request::builder()
                .uri(format!("/api/auth/callback?code={code}&state={state}"))
                .header(header::COOKIE, format!("{LOGIN_COOKIE}={binding}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

fn session_cookie_from(res: &axum::response::Response) -> Option<String> {
    res.headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with(&format!("{SESSION_COOKIE}=")))
        .map(|v| v.split(';').next().unwrap().to_owned())
}

async fn session_json(auth: &Auth, cookie_val: &str) -> (StatusCode, Value) {
    let res = router(auth.clone())
        .oneshot(
            Request::builder()
                .uri("/api/auth/session")
                .header(header::COOKIE, cookie_val)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 8192).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn principal_from_cookie(auth: &Auth, cookie_val: &str) -> crate::auth::Principal {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(header::COOKIE, cookie_val.parse().unwrap());
    auth.authenticate(&headers).unwrap()
}

#[test]
fn claim_evaluation_matrix_is_strict_and_case_sensitive() {
    let admins = validate_admin_groups(&["MicroCrab-Admins".into()]).unwrap();
    assert_eq!(DEFAULT_GROUP_CLAIM, "groups");
    assert!(validate_claim_name("nested.groups").is_err());
    assert!(validate_claim_name("").is_err());
    assert!(validate_admin_groups(&[]).is_err());

    assert_eq!(
        evaluate_groups(
            &json!({"groups": ["users", "MicroCrab-Admins"]}),
            "groups",
            &admins
        ),
        GroupEvaluation::Admin {
            matched_group: "MicroCrab-Admins".into()
        }
    );
    // Case-sensitive mismatch.
    assert!(matches!(
        evaluate_groups(&json!({"groups": ["microcrab-admins"]}), "groups", &admins),
        GroupEvaluation::PersonalOnly {
            reason: "no_matching_group"
        }
    ));
    // Missing, malformed, non-string, control char, truncated (>256), overage.
    assert!(matches!(
        evaluate_groups(
            &json!({"email": "admin@example.com", "sub": "MicroCrab-Admins"}),
            "groups",
            &admins
        ),
        GroupEvaluation::PersonalOnly {
            reason: "missing_claim"
        }
    ));
    assert!(matches!(
        evaluate_groups(&json!({"groups": "MicroCrab-Admins"}), "groups", &admins),
        GroupEvaluation::PersonalOnly {
            reason: "malformed_claim"
        }
    ));
    assert!(matches!(
        evaluate_groups(
            &json!({"groups": ["MicroCrab-Admins", 123]}),
            "groups",
            &admins
        ),
        GroupEvaluation::PersonalOnly {
            reason: "non_string_element"
        }
    ));
    assert!(matches!(
        evaluate_groups(
            &json!({"groups": ["MicroCrab-Admins", "bad\nline"]}),
            "groups",
            &admins
        ),
        GroupEvaluation::PersonalOnly {
            reason: "malformed_element"
        }
    ));
    let too_many: Vec<Value> = (0..257).map(|i| json!(format!("g-{i}"))).collect();
    assert!(matches!(
        evaluate_groups(&json!({"groups": too_many}), "groups", &admins),
        GroupEvaluation::PersonalOnly {
            reason: "truncated_claim"
        }
    ));
    assert!(matches!(
        evaluate_groups(
            &json!({"_claim_names": {"groups": "src1"}, "groups": ["MicroCrab-Admins"]}),
            "groups",
            &admins
        ),
        GroupEvaluation::PersonalOnly { reason: "overage" }
    ));
    assert!(matches!(
        evaluate_groups(&json!({"hasgroups": true}), "groups", &admins),
        GroupEvaluation::PersonalOnly { reason: "overage" }
    ));
    assert!(matches!(
        evaluate_groups(
            &json!({"hasgroups": true, "groups": ["MicroCrab-Admins"]}),
            "groups",
            &admins
        ),
        GroupEvaluation::PersonalOnly { reason: "overage" }
    ));
    assert!(matches!(
        evaluate_groups(
            &json!({"hasgroups": "true", "groups": ["MicroCrab-Admins"]}),
            "groups",
            &admins
        ),
        GroupEvaluation::PersonalOnly { reason: "overage" }
    ));
}

#[tokio::test]
async fn sso_timeline_grants_downgrade_restart_and_policy_replacement() {
    let idp = start_idp().await;
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir);
    let auth = Auth::connect_managed_oidc(oidc_config(&idp.issuer), store.clone())
        .await
        .unwrap();

    // Unmapped managed OIDC (before any policy) grants personal-only access.
    let unmapped = session_cookie_from(
        &perform_callback(
            &auth,
            &idp,
            json!({"sub": "user-pre", "name": "Pre", "groups": ["mc-admins"]}),
            None,
            None,
        )
        .await,
    )
    .unwrap();
    let (pre_st, pre_j) = session_json(&auth, &unmapped).await;
    assert_eq!(pre_st, StatusCode::OK);
    assert_eq!(pre_j["effective_role"]["role"], "personal");
    assert_eq!(pre_j["effective_role"]["source"], "unmapped");

    // Draft test login with mismatched candidate.issuer fails closed and clears LOGIN_COOKIE.
    let wrong_cand_iss = OidcPolicyCandidate::new(
        "https://other.example.test",
        "groups",
        vec!["mc-admins".into()],
    )
    .unwrap();
    let mismatch_res = perform_callback(
        &auth,
        &idp,
        json!({"sub": "user-a", "name": "Alice", "groups": ["mc-admins"]}),
        Some(wrong_cand_iss),
        None,
    )
    .await;
    assert_eq!(mismatch_res.status(), StatusCode::FORBIDDEN);
    assert!(
        mismatch_res
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .any(|v| v
                .to_str()
                .unwrap_or("")
                .starts_with(&format!("{LOGIN_COOKIE}=;")))
    );

    // Draft test login produces evidence only (no session cookie), then claims rev 1.
    let cand1 = OidcPolicyCandidate::new(&idp.issuer, "groups", vec!["mc-admins".into()]).unwrap();
    let test_fail = perform_callback(
        &auth,
        &idp,
        json!({"sub": "user-a", "name": "Alice", "groups": ["other"]}),
        Some(cand1.clone()),
        None,
    )
    .await;
    assert_eq!(test_fail.status(), StatusCode::FORBIDDEN);
    assert!(session_cookie_from(&test_fail).is_none());

    let test_ok = perform_callback(
        &auth,
        &idp,
        json!({"sub": "user-a", "name": "Alice", "groups": ["mc-admins"]}),
        Some(cand1.clone()),
        None,
    )
    .await;
    assert_eq!(test_ok.status(), StatusCode::OK);
    assert!(session_cookie_from(&test_ok).is_none());
    let ev1_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(test_ok.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    let ev1 = Uuid::parse_str(ev1_json["evidence_id"].as_str().unwrap()).unwrap();
    let now_ms = i64::try_from(now().unwrap() * 1000).unwrap();
    store
        .claim_setup_oidc(
            Uuid::new_v4(),
            ev1,
            &idp.issuer,
            &cand1.claim_name,
            &cand1.admin_groups_json,
            None,
            false,
            "jwt_signing_key",
            &[1u8; 12],
            &[2u8; 32],
            &serde_json::json!({"issuer": idp.issuer}).to_string(),
            None,
            r#"{"backend":"sqlite"}"#,
            now_ms,
        )
        .unwrap();

    // 1. A1 and A2 sign in as A (admin); B1 signs in as B (admin).
    let a1 = session_cookie_from(
        &perform_callback(
            &auth,
            &idp,
            json!({"sub": "user-a", "name": "Alice", "groups": ["mc-admins"]}),
            None,
            Some(1),
        )
        .await,
    )
    .unwrap();
    let a2 = session_cookie_from(
        &perform_callback(
            &auth,
            &idp,
            json!({"sub": "user-a", "name": "Alice", "groups": ["mc-admins"]}),
            None,
            Some(1),
        )
        .await,
    )
    .unwrap();
    let b1 = session_cookie_from(
        &perform_callback(
            &auth,
            &idp,
            json!({"sub": "user-b", "name": "Bob", "groups": ["mc-admins"]}),
            None,
            Some(1),
        )
        .await,
    )
    .unwrap();

    // Restart Server: grants & admin roles survive restart; pre-admin grant stays personal.
    drop(auth);
    drop(store);
    let store = open_store(&dir);
    let inst = store.current_installation().unwrap();
    assert_eq!(inst.phase, "configuring");
    assert_eq!(inst.authority_kind.as_deref(), Some("oidc"));
    assert!(store.load_instance_settings().unwrap().is_some());
    assert!(store.load_setup_draft().unwrap().is_some());
    assert_eq!(
        store
            .claim_setup_local(
                Uuid::new_v4(),
                Uuid::new_v4(),
                "admin",
                "Admin",
                "dummy-pw-hash",
                None,
                false,
                "jwt_signing_key",
                &[1u8; 12],
                &[2u8; 32],
                r#"{"backend":"sqlite"}"#,
                now_ms + 1,
            )
            .unwrap_err()
            .code,
        "already_initialized"
    );
    assert_eq!(
        store
            .claim_setup_oidc(
                Uuid::new_v4(),
                ev1,
                &idp.issuer,
                &cand1.claim_name,
                &cand1.admin_groups_json,
                None,
                false,
                "jwt_signing_key",
                &[1u8; 12],
                &[2u8; 32],
                &serde_json::json!({"issuer": idp.issuer}).to_string(),
                None,
                r#"{"backend":"sqlite"}"#,
                now_ms + 2,
            )
            .unwrap_err()
            .code,
        "already_initialized"
    );
    let auth = Auth::connect_managed_oidc(oidc_config(&idp.issuer), store.clone())
        .await
        .unwrap();
    assert_eq!(
        session_json(&auth, &unmapped).await.1["effective_role"]["role"],
        "personal"
    );
    for c in [&a1, &a2, &b1] {
        let (st, j) = session_json(&auth, c).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(j["effective_role"]["role"], "admin");
        assert!(auth.check_admin(&principal_from_cookie(&auth, c)).is_ok());
    }

    // 2. Fresh verified SSO exchange as A without group match downgrades A1 & A2 ONLY.
    let a_loss = session_cookie_from(
        &perform_callback(
            &auth,
            &idp,
            json!({"sub": "user-a", "name": "Alice", "groups": ["staff"]}),
            None,
            Some(1),
        )
        .await,
    )
    .unwrap();
    for c in [&a1, &a2, &a_loss] {
        let (st, j) = session_json(&auth, c).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(j["effective_role"]["role"], "personal");
        assert!(matches!(
            auth.check_admin(&principal_from_cookie(&auth, c)),
            Err(AuthError::AccessDenied)
        ));
    }
    // B1 retains administrative authority untouched.
    assert!(auth.check_admin(&principal_from_cookie(&auth, &b1)).is_ok());

    // 3. New matching login A3 gains admin ONLY for A3 (A1/A2 remain personal).
    let a3 = session_cookie_from(
        &perform_callback(
            &auth,
            &idp,
            json!({"sub": "user-a", "name": "Alice", "groups": ["mc-admins"]}),
            None,
            Some(1),
        )
        .await,
    )
    .unwrap();
    assert!(auth.check_admin(&principal_from_cookie(&auth, &a3)).is_ok());
    assert!(
        auth.check_admin(&principal_from_cookie(&auth, &a1))
            .is_err()
    );
    assert!(
        auth.check_admin(&principal_from_cookie(&auth, &a2))
            .is_err()
    );

    // 4. Policy replacement by B: verify failed candidate / stale revision / swapped subject /
    // changed issuer / stale evidence all fail.
    let cand2 =
        OidcPolicyCandidate::new(&idp.issuer, "roles", vec!["platform-owners".into()]).unwrap();
    let bad_ev_res = perform_callback(
        &auth,
        &idp,
        json!({"sub": "user-b", "name": "Bob", "roles": ["viewer"]}),
        Some(cand2.clone()),
        Some(1),
    )
    .await;
    assert_eq!(bad_ev_res.status(), StatusCode::FORBIDDEN);
    assert!(auth.check_admin(&principal_from_cookie(&auth, &b1)).is_ok());

    // Evidence gathered by A cannot be used by B to replace policy.
    let ev_a_res = perform_callback(
        &auth,
        &idp,
        json!({"sub": "user-a", "name": "Alice", "roles": ["platform-owners"]}),
        Some(cand2.clone()),
        Some(1),
    )
    .await;
    let ev_a_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(ev_a_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    let ev_a = Uuid::parse_str(ev_a_json["evidence_id"].as_str().unwrap()).unwrap();
    let p_b1 = principal_from_cookie(&auth, &b1);
    assert!(matches!(
        auth.replace_oidc_policy(&p_b1, Uuid::new_v4(), 1, ev_a, &cand2, "test-b1"),
        Err(AuthError::AccessDenied)
    ));

    // Seed an in-flight pending login that must be invalidated by policy replacement.
    let late_state = "late-callback-state".to_owned();
    let late_binding = "late-binding-cookie".to_owned();
    auth.inner.pending.lock().unwrap().insert(
        late_state.clone(),
        PendingLogin {
            verifier: "v".repeat(48),
            nonce: "n".into(),
            binding: late_binding.clone(),
            return_origin: None,
            desktop_flow: None,
            expires: now().unwrap() + 300,
            test_candidate: None,
            started_policy_revision: Some(1),
        },
    );

    let ev_b_res = perform_callback(
        &auth,
        &idp,
        json!({"sub": "user-b", "name": "Bob", "roles": ["platform-owners"]}),
        Some(cand2.clone()),
        Some(1),
    )
    .await;
    assert!(session_cookie_from(&ev_b_res).is_none());
    let ev_b_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(ev_b_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    let ev_b = Uuid::parse_str(ev_b_json["evidence_id"].as_str().unwrap()).unwrap();

    // Record separate evidence for B under rev 1 before rev 2 activates so we can test
    // same-owner cross-revision replay once B holds a rev-2 admin grant.
    let cand3 = OidcPolicyCandidate::new(&idp.issuer, "roles", vec!["sec-admins".into()]).unwrap();
    let now_ev_ms = i64::try_from(now().unwrap() * 1000).unwrap();
    let ev_b_rev1 = Uuid::new_v4();
    store
        .record_oidc_test_evidence(
            ev_b_rev1,
            &idp.issuer,
            "user-b",
            &p_b1.owner,
            "roles",
            &cand3.admin_groups_json,
            "sec-admins",
            Some(1),
            now_ev_ms,
            now_ev_ms + 300_000,
        )
        .unwrap();

    // Changed issuer refused.
    let wrong_iss = OidcPolicyCandidate::new(
        "https://other.example.test",
        "roles",
        vec!["platform-owners".into()],
    )
    .unwrap();
    assert!(matches!(
        auth.replace_oidc_policy(&p_b1, Uuid::new_v4(), 1, ev_b, &wrong_iss, "test-b1"),
        Err(AuthError::AccessDenied)
    ));
    // Stale expected_revision refused (409 Conflict).
    assert!(matches!(
        auth.replace_oidc_policy(&p_b1, Uuid::new_v4(), 99, ev_b, &cand2, "test-b1"),
        Err(AuthError::Conflict)
    ));

    // Valid replacement activates rev 2, invalidates A3 & B1 admin rights, expires old evidence,
    // and clears pending.
    let rev2 = auth
        .replace_oidc_policy(&p_b1, Uuid::new_v4(), 1, ev_b, &cand2, "test-b1")
        .unwrap();
    assert_eq!(rev2.revision, 2);
    assert!(auth.inner.pending.lock().unwrap().is_empty());
    assert!(
        auth.check_admin(&principal_from_cookie(&auth, &b1))
            .is_err()
    );
    assert!(
        auth.check_admin(&principal_from_cookie(&auth, &a3))
            .is_err()
    );
    assert_eq!(session_json(&auth, &b1).await.0, StatusCode::OK);
    assert_eq!(
        session_json(&auth, &b1).await.1["effective_role"]["source"],
        "downgraded"
    );

    // In-flight normal callback started under rev 1 fails closed after rev 2 activates.
    let inflight_res = perform_callback(
        &auth,
        &idp,
        json!({"sub": "user-b", "name": "Bob", "roles": ["platform-owners"]}),
        None,
        Some(1),
    )
    .await;
    assert_eq!(inflight_res.status(), StatusCode::UNAUTHORIZED);
    assert!(session_cookie_from(&inflight_res).is_none());

    // In-flight test callback started under rev 1 also fails closed after rev 2 activates.
    let inflight_test = perform_callback(
        &auth,
        &idp,
        json!({"sub": "user-b", "name": "Bob", "roles": ["platform-owners"]}),
        Some(cand2.clone()),
        Some(1),
    )
    .await;
    assert_eq!(inflight_test.status(), StatusCode::UNAUTHORIZED);

    // Late pending callback rejected.
    let late_res = router(auth.clone())
        .oneshot(
            Request::builder()
                .uri(format!("/api/auth/callback?code=x&state={late_state}"))
                .header(header::COOKIE, format!("{LOGIN_COOKIE}={late_binding}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(late_res.status(), StatusCode::UNAUTHORIZED);

    // B regains admin through a fresh matching SSO exchange under rev 2.
    let b2 = session_cookie_from(
        &perform_callback(
            &auth,
            &idp,
            json!({"sub": "user-b", "name": "Bob", "roles": ["platform-owners"]}),
            None,
            Some(2),
        )
        .await,
    )
    .unwrap();
    let p_b2 = principal_from_cookie(&auth, &b2);
    assert!(auth.check_admin(&p_b2).is_ok());

    // Cross-revision evidence replay (ev_a captured at base_rev=1) fails closed against rev 2.
    assert!(matches!(
        auth.replace_oidc_policy(&p_b2, Uuid::new_v4(), 2, ev_a, &cand2, "test-b2"),
        Err(AuthError::AccessDenied)
    ));

    // Same-owner cross-revision evidence replay: B recorded evidence at base_rev=1,
    // policy advanced to rev=2, and B cannot reuse B's own rev-1 evidence against rev=2.
    assert_eq!(
        store
            .replace_oidc_group_policy(
                Uuid::new_v4(),
                2,
                Uuid::parse_str(&p_b2.jti).unwrap(),
                &idp.issuer,
                "user-b",
                &p_b2.owner,
                "test-b2",
                ev_b_rev1,
                &idp.issuer,
                "roles",
                &cand3.admin_groups_json,
                now_ev_ms + 1,
            )
            .unwrap_err()
            .code,
        "invalid_or_expired_evidence"
    );

    // Reusing the active policy's operation_id with different mapping payload returns operation_id_conflict.
    assert_eq!(
        store
            .replace_oidc_group_policy(
                rev2.operation_id,
                2,
                Uuid::parse_str(&p_b2.jti).unwrap(),
                &idp.issuer,
                "user-b",
                &p_b2.owner,
                "test-b2",
                ev_b_rev1,
                &idp.issuer,
                "roles",
                &cand3.admin_groups_json,
                now_ev_ms + 2,
            )
            .unwrap_err()
            .code,
        "operation_id_conflict"
    );

    // Stale non-matching grant with earlier evaluated_at_ms must NOT downgrade newer b2 admin grant.
    let future_ms = i64::try_from(now().unwrap() * 1000).unwrap() + 10_000;
    let b3_id = Uuid::new_v4();
    store
        .record_oidc_login_grant_evaluated(
            b3_id,
            &p_b2.owner,
            &idp.issuer,
            "user-b",
            Some(2),
            Some(&json!({"roles": ["platform-owners"]})),
            future_ms,
        )
        .unwrap();
    let stale_loss_id = Uuid::new_v4();
    store
        .record_oidc_login_grant_evaluated(
            stale_loss_id,
            &p_b2.owner,
            &idp.issuer,
            "user-b",
            Some(2),
            Some(&json!({"roles": ["viewer"]})),
            future_ms - 5_000,
        )
        .unwrap();
    let (b3_row, _) = store
        .lookup_oidc_grant_with_active_policy(b3_id, &p_b2.owner)
        .unwrap();
    assert!(b3_row.unwrap().is_admin);

    // Revoked acting grant fails inside replace_oidc_group_policy IMMEDIATE tx (TOCTOU guard).
    let ev3_id = Uuid::new_v4();
    store
        .record_oidc_test_evidence(
            ev3_id,
            &idp.issuer,
            "user-b",
            &p_b2.owner,
            "roles",
            &cand2.admin_groups_json,
            "platform-owners",
            Some(2),
            future_ms,
            future_ms + 300_000,
        )
        .unwrap();
    store.revoke_oidc_login_grant(b3_id, future_ms).unwrap();
    assert_eq!(
        store
            .replace_oidc_group_policy(
                Uuid::new_v4(),
                2,
                b3_id,
                &idp.issuer,
                "user-b",
                &p_b2.owner,
                "test-b3",
                ev3_id,
                &idp.issuer,
                "roles",
                &cand2.admin_groups_json,
                future_ms + 1,
            )
            .unwrap_err()
            .code,
        "acting_grant_not_admin"
    );

    // Logout revocation persists across restart.
    let logout_res = router(auth.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/logout")
                .header(header::ORIGIN, "http://127.0.0.1:19090")
                .header(header::COOKIE, &b2)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(logout_res.status(), StatusCode::NO_CONTENT);
    drop(auth);
    drop(store);
    let store = open_store(&dir);
    let auth = Auth::connect_managed_oidc(oidc_config(&idp.issuer), store)
        .await
        .unwrap();
    assert_eq!(session_json(&auth, &b2).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn unmanaged_declarative_oidc_keeps_existing_session_shape() {
    let idp = start_idp().await;
    let auth = Auth::connect(oidc_config(&idp.issuer)).await.unwrap();
    let c = session_cookie_from(
        &perform_callback(
            &auth,
            &idp,
            json!({"sub": "user-u", "name": "Una", "groups": ["mc-admins"]}),
            None,
            None,
        )
        .await,
    )
    .unwrap();
    let (st, j) = session_json(&auth, &c).await;
    assert_eq!(st, StatusCode::OK);
    assert!(j.get("effective_role").is_none());
    assert!(matches!(
        auth.check_admin(&principal_from_cookie(&auth, &c)),
        Err(AuthError::AccessDenied)
    ));
}
