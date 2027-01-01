//! Exit-gate tests for `261230-8`: degraded managed startup during business storage
//! outages, admin-only `/api/v1/instance/*` diagnostics, same-target retest/repair,
//! target-swap rejection, Vault header isolation, and clean shutdown.
use super::{
    runtime::{ManagedLaunchConfig, ManagedRuntime},
    store::ManagedPaths,
    test_support::{cookie_value, get_req, json_body, post_json, seed_web_entry, web_only_profile},
};
use crate::route::setup::managed_router;
use axum::http::{StatusCode, header};
use serde_json::json;
use std::{fs, path::Path};
use tempfile::TempDir;
use uuid::Uuid;

fn launch_cfg(work: &Path, data: &Path, public: &Path) -> ManagedLaunchConfig {
    ManagedLaunchConfig {
        paths: ManagedPaths {
            work_dir: work.to_path_buf(),
            data_dir: Some(data.to_path_buf()),
            frontend_dir: Some(public.to_path_buf()),
        },
        listen: "127.0.0.1:4096".into(),
        public_origin: None,
        profile: web_only_profile("test-outage"),
        agent_sources: Vec::new(),
        host_override: None,
    }
}

#[tokio::test]
async fn degraded_startup_retains_admin_diagnostics_and_same_target_repair() {
    let work = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let public = TempDir::new().unwrap();
    seed_web_entry(public.path());
    let origin = "http://127.0.0.1:4096";

    // 1. Complete normal setup with SQLite business store and Skip provider.
    let rt1 = ManagedRuntime::start(launch_cfg(work.path(), data.path(), public.path()))
        .await
        .unwrap();
    let app1 = managed_router(rt1.clone());
    let h_draft = get_req(&app1, "/api/v1/health", None).await;
    assert_eq!(h_draft.status(), StatusCode::OK);
    let h_draft_j = json_body(h_draft).await;
    assert_eq!(h_draft_j["status"], "ok");
    assert_eq!(h_draft_j["phase"], "draft");
    let claim = post_json(
        &app1,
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
    let sc1 = cookie_value(&claim, "microcrab_session").unwrap();
    assert_eq!(
        post_json(
            &app1,
            "/api/v1/setup/storage/test",
            origin,
            Some(&sc1),
            json!({"expected_draft_revision": 1, "backend": "sqlite"}),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        post_json(
            &app1,
            "/api/v1/setup/provider/test",
            origin,
            Some(&sc1),
            json!({"expected_draft_revision": 2, "mode": "skip"}),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        post_json(
            &app1,
            "/api/v1/setup/apply",
            origin,
            Some(&sc1),
            json!({"operation_id": Uuid::new_v4()}),
        )
        .await
        .status(),
        StatusCode::OK
    );
    // Verify `data_dir` is emitted to authenticated admin and NOT leaked publicly after ready.
    let st_pub = json_body(get_req(&app1, "/api/v1/setup/status", None).await).await;
    assert_eq!(st_pub["phase"], "ready");
    assert!(st_pub.get("data_dir").is_none());
    let h_ready = get_req(&app1, "/api/v1/health", None).await;
    assert_eq!(h_ready.status(), StatusCode::OK);
    let h_ready_j = json_body(h_ready).await;
    assert_eq!(h_ready_j["status"], "ok");
    assert_eq!(h_ready_j["phase"], "ready");
    let st_admin = json_body(get_req(&app1, "/api/v1/setup/status", Some(&sc1)).await).await;
    assert!(st_admin["data_dir"].as_str().is_some());
    rt1.close().await.unwrap();
    drop(app1);
    drop(rt1);

    // 2. Simulate business storage outage by moving storage.sqlite outside data_dir.
    let offline_dir = TempDir::new().unwrap();
    let db_path = data.path().join("storage.sqlite");
    let backup_path = offline_dir.path().join("storage.sqlite");
    fs::rename(&db_path, &backup_path).unwrap();
    for sidecar in ["storage.sqlite-wal", "storage.sqlite-shm"] {
        let p = data.path().join(sidecar);
        if p.exists() {
            fs::rename(&p, offline_dir.path().join(sidecar)).unwrap();
        }
    }

    // 3. Cold start stays alive in `degraded` state (no fresh wizard, no empty DB replacement).
    let rt2 = ManagedRuntime::start(launch_cfg(work.path(), data.path(), public.path()))
        .await
        .unwrap();
    assert!(rt2.application().is_none());
    assert!(
        !db_path.exists(),
        "degraded startup must not create an empty replacement store"
    );
    let app2 = managed_router(rt2.clone());

    // Public status stays `phase: "ready"` (never fresh setup wizard), with `ready: false` while degraded.
    let st2 = json_body(get_req(&app2, "/api/v1/setup/status", None).await).await;
    assert_eq!(st2["phase"], "ready");
    assert_eq!(st2["ready"], false);
    let h_deg = get_req(&app2, "/api/v1/health", None).await;
    assert_eq!(h_deg.status(), StatusCode::OK);
    let h_deg_j = json_body(h_deg).await;
    assert_eq!(h_deg_j["status"], "ok");
    assert_eq!(h_deg_j["phase"], "ready");
    assert_eq!(
        get_req(&app2, "/api/v1/instance/status", None)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Admin authenticates normally against instance.sqlite.
    let login = post_json(
        &app2,
        "/api/auth/local/login",
        origin,
        None,
        json!({"username": "admin", "password": "StrongLocalPassword!123"}),
    )
    .await;
    assert_eq!(login.status(), StatusCode::OK);
    let sc2 = cookie_value(&login, "microcrab_session").unwrap();

    let diag = get_req(&app2, "/api/v1/instance/status", Some(&sc2)).await;
    assert_eq!(diag.status(), StatusCode::OK);
    let diag_j = json_body(diag).await;
    assert_eq!(diag_j["liveness"], "ok");
    assert_eq!(diag_j["degraded"], true);
    assert_eq!(diag_j["restart_required"], true);
    assert_eq!(diag_j["business_state"]["state"], "degraded");
    let rev = diag_j["binding"]["revision"].as_i64().unwrap();

    // Business endpoints return concrete 503 degraded cause with no-store/no-referrer headers and no Vault key requirement.
    let biz = get_req(&app2, "/api/v1/sessions", Some(&sc2)).await;
    assert_eq!(biz.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(biz.headers().get("x-microcrab-vault-key").is_none());
    assert_eq!(
        biz.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );
    assert_eq!(
        biz.headers().get(header::REFERRER_POLICY).unwrap(),
        "no-referrer"
    );
    let biz_j = json_body(biz).await;
    assert_eq!(biz_j["error"]["code"], "business_storage_unavailable");

    // Retest fails read-only while offline; repair rejects target mismatch and stale revision.
    let rt_fail = post_json(
        &app2,
        "/api/v1/instance/storage/retest",
        origin,
        Some(&sc2),
        json!({}),
    )
    .await;
    assert_eq!(rt_fail.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let swap_err = post_json(
        &app2,
        "/api/v1/instance/storage/repair",
        origin,
        Some(&sc2),
        json!({
            "operation_id": Uuid::new_v4(),
            "expected_binding_revision": rev,
            "postgres_url": "postgres://u:p@127.0.0.1:5432/other",
        }),
    )
    .await;
    assert_eq!(swap_err.status(), StatusCode::CONFLICT);
    assert_eq!(
        json_body(swap_err).await["error"]["code"],
        "target_mismatch"
    );

    let stale_err = post_json(
        &app2,
        "/api/v1/instance/storage/repair",
        origin,
        Some(&sc2),
        json!({
            "operation_id": Uuid::new_v4(),
            "expected_binding_revision": rev + 99,
        }),
    )
    .await;
    assert_eq!(stale_err.status(), StatusCode::CONFLICT);
    assert_eq!(
        json_body(stale_err).await["error"]["code"],
        "stale_binding_revision"
    );

    // 4. Restore original target and verify retest + same-target repair succeed.
    fs::rename(&backup_path, &db_path).unwrap();
    for sidecar in ["storage.sqlite-wal", "storage.sqlite-shm"] {
        let p = offline_dir.path().join(sidecar);
        if p.exists() {
            fs::rename(&p, data.path().join(sidecar)).unwrap();
        }
    }
    let rt_ok = post_json(
        &app2,
        "/api/v1/instance/storage/retest",
        origin,
        Some(&sc2),
        json!({}),
    )
    .await;
    assert_eq!(rt_ok.status(), StatusCode::OK);
    assert_eq!(json_body(rt_ok).await["ok"], true);

    let repaired = post_json(
        &app2,
        "/api/v1/instance/storage/repair",
        origin,
        Some(&sc2),
        json!({
            "operation_id": Uuid::new_v4(),
            "expected_binding_revision": rev,
        }),
    )
    .await;
    assert_eq!(repaired.status(), StatusCode::OK);
    let rep_j = json_body(repaired).await;
    assert_eq!(rep_j["binding_revision"], rev + 1);
    assert_eq!(rep_j["restart_required"], true);
    rt2.close().await.unwrap();
    drop(app2);
    drop(rt2);

    // 5. Controlled restart reopens full ready state with intact binding.
    let rt3 = ManagedRuntime::start(launch_cfg(work.path(), data.path(), public.path()))
        .await
        .unwrap();
    assert!(rt3.application().is_some());
    let app3 = managed_router(rt3.clone());
    let diag3 = json_body(get_req(&app3, "/api/v1/instance/status", Some(&sc2)).await).await;
    assert_eq!(diag3["ready"], true);
    assert_eq!(diag3["degraded"], false);
    assert_eq!(diag3["restart_required"], false);
    assert_eq!(diag3["binding"]["revision"], rev + 1);
    rt3.close().await.unwrap();
}

#[tokio::test]
async fn live_post_startup_storage_outage_retains_liveness_and_detects_broken_target() {
    let work = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let public = TempDir::new().unwrap();
    seed_web_entry(public.path());
    let origin = "http://127.0.0.1:4096";

    let rt = ManagedRuntime::start(launch_cfg(work.path(), data.path(), public.path()))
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
    assert_eq!(
        post_json(
            &app,
            "/api/v1/setup/storage/test",
            origin,
            Some(&sc),
            json!({"expected_draft_revision": 1, "backend": "file"}),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        post_json(
            &app,
            "/api/v1/setup/provider/test",
            origin,
            Some(&sc),
            json!({"expected_draft_revision": 2, "mode": "skip"}),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        post_json(
            &app,
            "/api/v1/setup/apply",
            origin,
            Some(&sc),
            json!({"operation_id": Uuid::new_v4()}),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert!(rt.application().is_some());

    // Finding 10 regression: simulate live target loss AFTER reaching ready using the
    // File backend (`storage/meta.json` is not held open on Windows), unconditionally
    // verifying live failure stays distinct from cold-startup degraded mode.
    let meta_path = data.path().join("storage").join("meta.json");
    let offline_dir = TempDir::new().unwrap();
    let backup_path = offline_dir.path().join("meta.json");
    fs::rename(&meta_path, &backup_path).unwrap();

    let h_live = get_req(&app, "/api/v1/health", None).await;
    assert_eq!(h_live.status(), StatusCode::OK);
    let h_live_j = json_body(h_live).await;
    assert_eq!(h_live_j["status"], "ok");
    let st_live = json_body(get_req(&app, "/api/v1/setup/status", None).await).await;
    assert_eq!(st_live["phase"], "ready");
    let inst_live = json_body(get_req(&app, "/api/v1/instance/status", Some(&sc)).await).await;
    assert_eq!(inst_live["business_state"]["state"], "ready");
    assert_eq!(inst_live["degraded"], false);

    let retest = post_json(
        &app,
        "/api/v1/instance/storage/retest",
        origin,
        Some(&sc),
        json!({}),
    )
    .await;
    assert_eq!(retest.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let retest_j = json_body(retest).await;
    assert_eq!(retest_j["ok"], false);
    // File target directory remains reachable even when meta.json is missing.
    assert_eq!(retest_j["reachable"], true);
    assert_ne!(retest_j["classification"], "matching");
    assert!(
        !meta_path.exists(),
        "live retest must not recreate an empty replacement meta.json"
    );

    fs::rename(&backup_path, &meta_path).unwrap();
    let retest_ok = post_json(
        &app,
        "/api/v1/instance/storage/retest",
        origin,
        Some(&sc),
        json!({}),
    )
    .await;
    assert_eq!(retest_ok.status(), StatusCode::OK);
    assert_eq!(json_body(retest_ok).await["ok"], true);
    rt.close().await.unwrap();
}
