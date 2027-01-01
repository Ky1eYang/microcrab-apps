//! Focused tests for `261230-9`: instance settings CAS, change receipts,
//! and strict admin-only authorization on `/api/v1/instance/*`.
use super::{
    runtime::{ManagedLaunchConfig, ManagedRuntime},
    store::ManagedPaths,
    test_support::{cookie_value, get_req, json_body, post_json, seed_web_entry, web_only_profile},
};
use crate::route::setup::managed_router;
use axum::http::{StatusCode, header};
use serde_json::{Value, json};
use tempfile::TempDir;
use uuid::Uuid;

#[tokio::test]
async fn instance_settings_cas_and_change_receipts() {
    let work = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let public = TempDir::new().unwrap();
    seed_web_entry(public.path());
    let origin = "http://127.0.0.1:4096";

    let rt = ManagedRuntime::start(ManagedLaunchConfig {
        paths: ManagedPaths {
            work_dir: work.path().to_path_buf(),
            data_dir: Some(data.path().to_path_buf()),
            frontend_dir: Some(public.path().to_path_buf()),
        },
        listen: "127.0.0.1:4096".into(),
        public_origin: None,
        profile: web_only_profile("test-console"),
        agent_sources: Vec::new(),
        host_override: None,
    })
    .await
    .unwrap();
    let app = managed_router(rt.clone());

    let claim = post_json(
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
    assert_eq!(claim.status(), StatusCode::OK);
    let sc = cookie_value(&claim, "microcrab_session").unwrap();

    // Unauthenticated denied
    assert_eq!(
        get_req(&app, "/api/v1/instance/settings", None)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        get_req(&app, "/api/v1/instance/receipts", None)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Admin reads redacted settings
    let cfg = json_body(get_req(&app, "/api/v1/instance/settings", Some(&sc)).await).await;
    let rev = cfg["revision"].as_i64().unwrap();
    assert_eq!(cfg["authority_kind"], "local");

    // Stale revision rejected
    let stale = post_json(
        &app,
        "/api/v1/instance/settings",
        origin,
        Some(&sc),
        json!({
            "operation_id": Uuid::new_v4(),
            "expected_revision": rev + 5,
            "cookie_secure": false,
        }),
    )
    .await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(
        json_body(stale).await["error"]["code"],
        "stale_settings_revision"
    );

    // Valid HTTPS cookie_secure=true rejected on plain HTTP origin
    let bad_tls = post_json(
        &app,
        "/api/v1/instance/settings",
        origin,
        Some(&sc),
        json!({
            "operation_id": Uuid::new_v4(),
            "expected_revision": rev,
            "cookie_secure": true,
        }),
    )
    .await;
    assert_eq!(bad_tls.status(), StatusCode::BAD_REQUEST);

    // Valid update writes receipt and flips restart_required=true
    let op_id = Uuid::new_v4();
    let ok_res = post_json(
        &app,
        "/api/v1/instance/settings",
        origin,
        Some(&sc),
        json!({
            "operation_id": op_id,
            "expected_revision": rev,
            "public_origin": "https://app.example.com",
            "cookie_secure": true,
        }),
    )
    .await;
    assert_eq!(ok_res.status(), StatusCode::OK);
    let ok_j = json_body(ok_res).await;
    assert_eq!(ok_j["revision"], rev + 1);
    assert_eq!(ok_j["restart_required"], true);

    // Exact replay with same operation_id returns 200 without duplicating receipt
    // (sent from the updated public_origin, as same-origin enforcement is live).
    let new_origin = "https://app.example.com";
    let replay = post_json(
        &app,
        "/api/v1/instance/settings",
        new_origin,
        Some(&sc),
        json!({
            "operation_id": op_id,
            "expected_revision": rev,
            "public_origin": new_origin,
            "cookie_secure": true,
        }),
    )
    .await;
    assert_eq!(replay.status(), StatusCode::OK);

    // Reusing operation_id with a different payload returns 409 operation_id_conflict.
    let conflict = post_json(
        &app,
        "/api/v1/instance/settings",
        new_origin,
        Some(&sc),
        json!({
            "operation_id": op_id,
            "expected_revision": rev,
            "public_origin": "https://other.example.com",
            "cookie_secure": true,
        }),
    )
    .await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    assert_eq!(
        json_body(conflict).await["error"]["code"],
        "operation_id_conflict"
    );

    // Local-only instance rejects OIDC field edits and secret modes.
    let oidc_local = post_json(
        &app,
        "/api/v1/instance/settings",
        new_origin,
        Some(&sc),
        json!({
            "operation_id": Uuid::new_v4(),
            "expected_revision": rev + 1,
            "public_origin": new_origin,
            "cookie_secure": true,
            "oidc_secret_mode": "remove",
        }),
    )
    .await;
    assert_eq!(oidc_local.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        json_body(oidc_local).await["error"]["code"],
        "oidc_not_active"
    );

    let receipts = json_body(get_req(&app, "/api/v1/instance/receipts", Some(&sc)).await).await;
    let items = receipts["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["action"], "settings.update");
    assert_eq!(items[0]["outcome"], "succeeded");
    assert_eq!(items[0]["revision"], rev + 1);

    // UTF-8-safe actor_ref never panics on multibyte chars across byte index 16.
    let utf8_ref = crate::route::instance::actor_ref("123456789012345中文字段");
    assert_eq!(utf8_ref.chars().count(), 16);

    rt.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oidc_console_denial_secret_modes_policy_test_and_storage_repair() {
    use super::setup_tests::{extract_query_param, start_fake_idp};

    let idp = start_fake_idp().await;
    let work = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let public = TempDir::new().unwrap();
    seed_web_entry(public.path());
    let origin = "http://127.0.0.1:4096";

    let rt = ManagedRuntime::start(ManagedLaunchConfig {
        paths: ManagedPaths {
            work_dir: work.path().to_path_buf(),
            data_dir: Some(data.path().to_path_buf()),
            frontend_dir: Some(public.path().to_path_buf()),
        },
        listen: "127.0.0.1:4096".into(),
        public_origin: None,
        profile: web_only_profile("test-console"),
        agent_sources: Vec::new(),
        host_override: None,
    })
    .await
    .unwrap();
    let app = managed_router(rt.clone());

    let draft_cookie = cookie_value(
        &get_req(&app, "/api/v1/setup/status", None).await,
        "mc_setup_draft",
    )
    .unwrap();
    let disc = post_json(
        &app,
        "/api/v1/setup/identity/oidc/discover",
        origin,
        Some(&draft_cookie),
        json!({
            "issuer": idp.issuer,
            "client_id": "setup-client",
            "client_secret": "initial-secret",
            "allow_http_loopback": true,
            "claim_name": "groups",
            "admin_groups": ["admins"],
        }),
    )
    .await;
    assert_eq!(disc.status(), StatusCode::OK);
    let lc = cookie_value(&disc, "microcrab_login").unwrap();
    let auth_url = json_body(disc).await["authorize_url"]
        .as_str()
        .unwrap()
        .to_owned();
    let cb = get_req(
        &app,
        &format!(
            "/api/auth/callback?code={}&state={}",
            extract_query_param(&auth_url, "nonce"),
            extract_query_param(&auth_url, "state")
        ),
        Some(&format!("{draft_cookie}; {lc}")),
    )
    .await;
    assert_eq!(cb.status(), StatusCode::OK);
    let ev_id = json_body(cb).await["evidence_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        post_json(
            &app,
            "/api/v1/setup/identity/oidc/commit",
            origin,
            Some(&draft_cookie),
            json!({"operation_id": Uuid::new_v4(), "evidence_id": ev_id}),
        )
        .await
        .status(),
        StatusCode::OK
    );

    // Helper: login via /api/auth/login -> /api/auth/callback.
    let login = |claims: Value| {
        let app = app.clone();
        let idp = idp.clone();
        async move {
            *idp.claims.lock().unwrap() = claims;
            let start = get_req(&app, "/api/auth/login", None).await;
            assert_eq!(start.status(), StatusCode::TEMPORARY_REDIRECT);
            let lc = cookie_value(&start, "microcrab_login").unwrap();
            let loc = start
                .headers()
                .get(header::LOCATION)
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned();
            let cb = get_req(
                &app,
                &format!(
                    "/api/auth/callback?code={}&state={}",
                    extract_query_param(&loc, "nonce"),
                    extract_query_param(&loc, "state")
                ),
                Some(&lc),
            )
            .await;
            assert_eq!(cb.status(), StatusCode::SEE_OTHER);
            cookie_value(&cb, "microcrab_session").unwrap()
        }
    };

    let admin_sc = login(json!({"sub": "admin-b", "groups": ["admins", "ops"]})).await;

    // Bind sqlite and activate setup to enter ready phase.
    let st_test = post_json(
        &app,
        "/api/v1/setup/storage/test",
        origin,
        Some(&admin_sc),
        json!({"expected_draft_revision": 1, "backend": "sqlite"}),
    )
    .await;
    assert_eq!(st_test.status(), StatusCode::OK);
    let draft_rev = json_body(st_test).await["draft_revision"].as_i64().unwrap();
    let p_skip = post_json(
        &app,
        "/api/v1/setup/provider/test",
        origin,
        Some(&admin_sc),
        json!({"expected_draft_revision": draft_rev, "mode": "skip"}),
    )
    .await;
    assert_eq!(p_skip.status(), StatusCode::OK);
    let apply_rev = json_body(p_skip).await["draft_revision"].as_i64().unwrap();
    let apply_res = post_json(
        &app,
        "/api/v1/setup/apply",
        origin,
        Some(&admin_sc),
        json!({"operation_id": Uuid::new_v4(), "expected_draft_revision": apply_rev}),
    )
    .await;
    assert_eq!(apply_res.status(), StatusCode::OK);

    // Non-admin SSO user denied 403 on all /api/v1/instance/* routes.
    let user_sc = login(json!({"sub": "ordinary-u", "groups": ["users"]})).await;
    for path in [
        "/api/v1/instance/status",
        "/api/v1/instance/settings",
        "/api/v1/instance/receipts",
    ] {
        assert_eq!(
            get_req(&app, path, Some(&user_sc)).await.status(),
            StatusCode::FORBIDDEN,
            "{path}"
        );
    }
    for (path, payload) in [
        ("/api/v1/instance/storage/retest", json!({})),
        (
            "/api/v1/instance/storage/repair",
            json!({"operation_id": Uuid::new_v4(), "expected_binding_revision": 1}),
        ),
        (
            "/api/v1/instance/oidc-policy/test",
            json!({"expected_revision": 1, "claim_name": "groups", "admin_groups": ["ops"]}),
        ),
        (
            "/api/v1/instance/oidc-policy/replace",
            json!({"operation_id": Uuid::new_v4(), "expected_revision": 1, "evidence_id": Uuid::new_v4(), "claim_name": "groups", "admin_groups": ["ops"]}),
        ),
    ] {
        assert_eq!(
            post_json(&app, path, origin, Some(&user_sc), payload)
                .await
                .status(),
            StatusCode::FORBIDDEN,
            "{path}"
        );
    }

    // OIDC secret modes: replace rotates secret; remove clears secret for public PKCE (client_secret_post).
    let cfg = json_body(get_req(&app, "/api/v1/instance/settings", Some(&admin_sc)).await).await;
    let cfg_rev = cfg["revision"].as_i64().unwrap();
    let rep_ok = post_json(
        &app,
        "/api/v1/instance/settings",
        origin,
        Some(&admin_sc),
        json!({
            "operation_id": Uuid::new_v4(),
            "expected_revision": cfg_rev,
            "cookie_secure": false,
            "oidc_client_id": "setup-client",
            "oidc_secret_mode": "replace",
            "oidc_client_secret": "rotated-secret",
        }),
    )
    .await;
    assert_eq!(rep_ok.status(), StatusCode::OK);
    let rm_ok = post_json(
        &app,
        "/api/v1/instance/settings",
        origin,
        Some(&admin_sc),
        json!({
            "operation_id": Uuid::new_v4(),
            "expected_revision": cfg_rev + 1,
            "cookie_secure": false,
            "oidc_secret_mode": "remove",
        }),
    )
    .await;
    assert_eq!(rm_ok.status(), StatusCode::OK);
    let after_rm =
        json_body(get_req(&app, "/api/v1/instance/settings", Some(&admin_sc)).await).await;
    assert_eq!(after_rm["oidc"]["has_client_secret"], false);

    // Storage retest + repair with stale conflict and atomic receipt.
    let st = json_body(get_req(&app, "/api/v1/instance/status", Some(&admin_sc)).await).await;
    let b_rev = st["binding"]["revision"].as_i64().unwrap();
    assert_eq!(
        post_json(
            &app,
            "/api/v1/instance/storage/retest",
            origin,
            Some(&admin_sc),
            json!({})
        )
        .await
        .status(),
        StatusCode::OK
    );
    let stale_rep = post_json(
        &app,
        "/api/v1/instance/storage/repair",
        origin,
        Some(&admin_sc),
        json!({"operation_id": Uuid::new_v4(), "expected_binding_revision": b_rev + 10}),
    )
    .await;
    assert_eq!(stale_rep.status(), StatusCode::CONFLICT);
    let rep_id = Uuid::new_v4();
    let ok_rep = post_json(
        &app,
        "/api/v1/instance/storage/repair",
        origin,
        Some(&admin_sc),
        json!({"operation_id": rep_id, "expected_binding_revision": b_rev}),
    )
    .await;
    assert_eq!(ok_rep.status(), StatusCode::OK);
    // Exact replay of storage_repair succeeds idempotently (not stale_binding_revision).
    let replay_rep = post_json(
        &app,
        "/api/v1/instance/storage/repair",
        origin,
        Some(&admin_sc),
        json!({"operation_id": rep_id, "expected_binding_revision": b_rev}),
    )
    .await;
    assert_eq!(replay_rep.status(), StatusCode::OK);

    // Reject nil operation_id / evidence_id with 400 invalid_policy_input (not 503).
    assert_eq!(
        post_json(
            &app,
            "/api/v1/instance/oidc-policy/replace",
            origin,
            Some(&admin_sc),
            json!({
                "operation_id": Uuid::nil(),
                "expected_revision": 1,
                "evidence_id": Uuid::new_v4(),
                "claim_name": "groups",
                "admin_groups": ["ops"],
            }),
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    // Reject unexpected oidc_client_secret when oidc_secret_mode=unchanged.
    assert_eq!(
        post_json(
            &app,
            "/api/v1/instance/settings",
            origin,
            Some(&admin_sc),
            json!({
                "operation_id": Uuid::new_v4(),
                "expected_revision": cfg_rev + 2,
                "cookie_secure": false,
                "oidc_secret_mode": "unchanged",
                "oidc_client_secret": "should-fail",
            }),
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );

    // Revision-bound OIDC policy test -> callback -> matched_group -> replace (downgrades old grant).
    *idp.claims.lock().unwrap() = json!({"sub": "admin-b", "groups": ["admins", "ops"]});
    let t_res = post_json(
        &app,
        "/api/v1/instance/oidc-policy/test",
        origin,
        Some(&admin_sc),
        json!({"expected_revision": 1, "claim_name": "groups", "admin_groups": ["ops"]}),
    )
    .await;
    assert_eq!(t_res.status(), StatusCode::OK);
    let t_lc = cookie_value(&t_res, "microcrab_login").unwrap();
    let t_url = json_body(t_res).await["authorize_url"]
        .as_str()
        .unwrap()
        .to_owned();
    let t_cb = get_req(
        &app,
        &format!(
            "/api/auth/callback?code={}&state={}",
            extract_query_param(&t_url, "nonce"),
            extract_query_param(&t_url, "state")
        ),
        Some(&t_lc),
    )
    .await;
    assert_eq!(t_cb.status(), StatusCode::OK);
    let t_body = json_body(t_cb).await;
    assert_eq!(t_body["matched_group"], "ops");
    let ev2 = t_body["evidence_id"].as_str().unwrap().to_owned();

    let repl_op = Uuid::new_v4();
    let repl = post_json(
        &app,
        "/api/v1/instance/oidc-policy/replace",
        origin,
        Some(&admin_sc),
        json!({
            "operation_id": repl_op,
            "expected_revision": 1,
            "evidence_id": ev2,
            "claim_name": "groups",
            "admin_groups": ["ops"],
        }),
    )
    .await;
    assert_eq!(repl.status(), StatusCode::OK);
    assert_eq!(json_body(repl).await["revision"], 2);

    // Old admin session is downgraded after policy replacement and denied 403.
    assert_eq!(
        get_req(&app, "/api/v1/instance/settings", Some(&admin_sc))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );

    // Re-login under rev 2 verifies atomic receipts, exact replay, and conflict detection.
    let admin_sc2 = login(json!({"sub": "admin-b", "groups": ["ops"]})).await;
    let repl_replay = post_json(
        &app,
        "/api/v1/instance/oidc-policy/replace",
        origin,
        Some(&admin_sc2),
        json!({
            "operation_id": repl_op,
            "expected_revision": 1,
            "evidence_id": ev2,
            "claim_name": "groups",
            "admin_groups": ["ops"],
        }),
    )
    .await;
    assert_eq!(repl_replay.status(), StatusCode::OK);
    let repl_conflict = post_json(
        &app,
        "/api/v1/instance/oidc-policy/replace",
        origin,
        Some(&admin_sc2),
        json!({
            "operation_id": repl_op,
            "expected_revision": 1,
            "evidence_id": Uuid::new_v4(),
            "claim_name": "groups",
            "admin_groups": ["ops"],
        }),
    )
    .await;
    assert_eq!(repl_conflict.status(), StatusCode::CONFLICT);
    let receipts =
        json_body(get_req(&app, "/api/v1/instance/receipts", Some(&admin_sc2)).await).await;
    let actions: Vec<&str> = receipts["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["action"].as_str().unwrap())
        .collect();
    assert!(actions.contains(&"settings.update"));
    assert!(actions.contains(&"storage.repair"));
    assert!(actions.contains(&"oidc_policy.replace"));

    rt.close().await.unwrap();
}
