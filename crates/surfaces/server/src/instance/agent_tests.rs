//! Focused tests for `261230-11`: shared Agent WASM upload, dynamic WIT import
//! inspection, immutable seed preservation across seed-directory replacement, conflict
//! guards, retire/restore keeping `restore_only` historical pins, and restart persistence.
use super::{
    runtime::{ManagedLaunchConfig, ManagedRuntime},
    store::ManagedPaths,
    test_support::{
        delete_json, get_req, json_body, post_json, put_json, seed_web_entry,
        setup_ready_local_sqlite, snapshot_session_persistence, spawn_mock_openai_provider,
        web_only_profile,
    },
};
use crate::{config::Agent, route::setup::managed_router};
use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use serde_json::json;
use std::{fs, path::PathBuf, sync::Arc};
use tempfile::TempDir;
use tower::ServiceExt;
use uuid::Uuid;

fn universal_wasm_bytes() -> Result<(Vec<u8>, PathBuf), String> {
    let explicit = std::env::var_os("MICROCRAB_TEST_UNIVERSAL_COMPONENT").ok_or_else(|| {
        "set MICROCRAB_TEST_UNIVERSAL_COMPONENT to the staged universal.wasm path".to_owned()
    })?;
    let p = PathBuf::from(explicit);
    let bytes = fs::read(&p).map_err(|e| {
        format!(
            "failed to read MICROCRAB_TEST_UNIVERSAL_COMPONENT {}: {e}",
            p.display()
        )
    })?;
    Ok((bytes, p))
}

async fn post_wasm(
    app: &axum::Router,
    uri: &str,
    origin: &str,
    cookie: &str,
    bytes: Vec<u8>,
) -> axum::http::Response<Body> {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::ORIGIN, origin)
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/wasm")
        .body(Body::from(bytes))
        .unwrap();
    app.clone().oneshot(req).await.unwrap()
}

async fn bind_executor(rt: &ManagedRuntime, owner: &str, session_id: &str) {
    let catalog_digest = super::agents::sha256_hex(b"[]");
    let app_ref = rt.application().unwrap();
    let principal = crate::auth::Principal::for_test(owner);
    let bind_cmd: microcrab_protocol::application::Command = serde_json::from_value(json!({
        "v": 1,
        "type": "command",
        "request_id": Uuid::new_v4().to_string(),
        "method": "client_tools.bind",
        "session_id": session_id,
        "params": {
            "client_id": "agent-reopen-test",
            "catalog_digest": catalog_digest
        }
    }))
    .unwrap();
    app_ref
        .manager
        .client_tool_command(&principal, "agent-reopen-socket", &bind_cmd)
        .await
        .unwrap();
    drop(app_ref);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires staged universal.wasm path in MICROCRAB_TEST_UNIVERSAL_COMPONENT"]
async fn shared_agent_seed_preservation_upload_replace_retire_and_restart() {
    let (base_wasm, wasm_path) = universal_wasm_bytes()
        .unwrap_or_else(|e| panic!("shared_agent fixture test requires real WASM bytes: {e}"));
    eprintln!(
        "using universal.wasm fixture: {} (sha256={})",
        wasm_path.display(),
        super::agents::sha256_hex(&base_wasm)
    );
    let mut v2_wasm = base_wasm.clone();
    v2_wasm.extend_from_slice(&[0, 4, 3, b'n', b'e', b'w']); // Inert custom section for distinct SHA-256.
    let mut v3_wasm = base_wasm.clone();
    v3_wasm.extend_from_slice(&[0, 4, 3, b'v', b'0', b'3']);

    let work = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let public = TempDir::new().unwrap();
    let seed_dir_1 = TempDir::new().unwrap();
    let seed_dir_2 = TempDir::new().unwrap();
    let mock = spawn_mock_openai_provider().await;
    let project_root = TempDir::new().unwrap();
    seed_web_entry(public.path());
    let seed_path_1 = seed_dir_1.path().join("universal.wasm");
    fs::write(&seed_path_1, &base_wasm).unwrap();
    let seed_path_2 = seed_dir_2.path().join("universal.wasm");
    fs::write(&seed_path_2, &v3_wasm).unwrap();

    let origin = "http://127.0.0.1:4096";
    let make_launch = |seed_path: PathBuf| ManagedLaunchConfig {
        paths: ManagedPaths {
            work_dir: work.path().to_path_buf(),
            data_dir: Some(data.path().to_path_buf()),
            frontend_dir: Some(public.path().to_path_buf()),
        },
        listen: "127.0.0.1:4096".into(),
        public_origin: None,
        profile: web_only_profile("test-agents"),
        agent_sources: vec![Agent {
            path: seed_path,
            name: Some("universal".into()),
            mode: None,
            restore_only: false,
        }],
        host_override: Some(Arc::new(
            microcrab_host_native::NativeHost::new(
                project_root.path().to_path_buf(),
                Default::default(),
            )
            .unwrap(),
        )),
    };

    let rt = ManagedRuntime::start(make_launch(seed_path_1.clone()))
        .await
        .unwrap();
    let app = managed_router(rt.clone());

    let sc = setup_ready_local_sqlite(&app, origin).await;

    // Unauthenticated denied.
    assert_eq!(
        get_req(&app, "/api/v1/instance/agents", None)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Seed preserved immutably with dynamic declared_imports.
    let list1 = json_body(get_req(&app, "/api/v1/instance/agents", Some(&sc)).await).await;
    let items1 = list1["items"].as_array().unwrap();
    assert_eq!(items1.len(), 1);
    let seed_sha = items1[0]["sha256"].as_str().unwrap().to_owned();
    assert_eq!(items1[0]["source_kind"], "seed");
    assert_eq!(items1[0]["is_default"], true);
    assert!(
        !items1[0]["declared_imports"].as_array().unwrap().is_empty(),
        "declared_imports must be derived dynamically from component imports"
    );
    assert!(
        data.path()
            .join("agents")
            .join("managed")
            .join(format!("{seed_sha}.wasm"))
            .is_file()
    );

    // Configure a loopback default provider and seed a real Session pinned to `seed_sha`
    // BEFORE replacing the shared `universal` Agent with `v2_wasm`.
    let prov = post_json(
        &app,
        "/api/v1/instance/providers",
        origin,
        Some(&sc),
        json!({
            "operation_id": Uuid::new_v4(),
            "provider_id": "mock-openai",
            "expected_revision": 0,
            "is_default": true,
            "api_key_mode": "remove",
            "spec": {
                "protocol": "openai-compatible",
                "auth": "bearer",
                "endpoint": mock.endpoint,
                "model": "mock-model",
                "timeout_ms": 15000
            }
        }),
    )
    .await;
    assert_eq!(
        prov.status(),
        StatusCode::OK,
        "provider setup failed: {}",
        json_body(prov).await
    );
    let session_info = json_body(get_req(&app, "/api/auth/session", Some(&sc)).await).await;
    let owner = session_info["principal"]["owner"]
        .as_str()
        .unwrap()
        .to_owned();
    let proj_resp = post_json(
        &app,
        "/api/v1/projects",
        origin,
        Some(&sc),
        json!({ "name": "Agent Test", "root": project_root.path() }),
    )
    .await;
    assert_eq!(
        proj_resp.status(),
        StatusCode::OK,
        "project create failed: {}",
        json_body(proj_resp).await
    );
    let project_id = json_body(proj_resp).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let s1_resp = post_json(
        &app,
        "/api/v1/sessions",
        origin,
        Some(&sc),
        json!({
            "operation_id": Uuid::new_v4().to_string(),
            "project_id": project_id,
            "title": "Pinned seed session"
        }),
    )
    .await;
    assert_eq!(s1_resp.status(), StatusCode::OK);
    let s1_created = json_body(s1_resp).await;
    let s1_id = s1_created["id"].as_str().unwrap().to_owned();
    assert_eq!(s1_created["component"], seed_sha);

    // Initialize `s1` while `seed_sha` is active so its WASM guest starts, clears
    // `pending_resolution`, and commits its real frozen Journal checkpoint and pins.
    bind_executor(&rt, &owner, &s1_id).await;
    let init_open = put_json(
        &app,
        &format!("/api/v1/sessions/{s1_id}/runtime"),
        origin,
        Some(&sc),
        json!({}),
    )
    .await;
    let init_open_status = init_open.status();
    let init_open_body = json_body(init_open).await;
    assert_eq!(
        init_open_status,
        StatusCode::OK,
        "initial open s1 failed: {init_open_body}"
    );
    assert_eq!(init_open_body["session"]["id"], s1_id);
    let list_resp = get_req(&app, "/api/v1/sessions", Some(&sc)).await;
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_body = json_body(list_resp).await;
    let s1_item = list_body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == s1_id)
        .expect("s1 listed in /api/v1/sessions");
    assert_eq!(s1_item["component"], seed_sha);
    let s1_snap_before = {
        let app_ref = rt.application().unwrap();
        let snap = snapshot_session_persistence(&app_ref.manager, &owner, &s1_id).await;
        drop(app_ref);
        snap
    };
    let s1_pin_digest = s1_snap_before
        .component_pin
        .as_ref()
        .and_then(|p| {
            serde_json::from_slice::<crate::storage::domain::execution::SessionComponent>(
                &p.pin_bytes,
            )
            .ok()
        })
        .and_then(|b| b.component_digest);
    assert!(s1_snap_before.journal_head.is_some());
    assert!(s1_snap_before.component_pin.is_some());
    assert_eq!(s1_pin_digest.as_deref(), Some(seed_sha.as_str()));
    let init_closed = delete_json(
        &app,
        &format!("/api/v1/sessions/{s1_id}/runtime"),
        origin,
        Some(&sc),
        json!({}),
    )
    .await;
    assert_eq!(init_closed.status(), StatusCode::OK);
    eprintln!("s1 created, initialized, and closed: id={s1_id} component={seed_sha}");

    // Invalid agent_id ("..", "."), nil operation_id, blank & overlong display_name, corrupt wasm, and conflicts.
    let long_dn = "x".repeat(129);
    let cases: [(String, StatusCode, Option<&str>, Vec<u8>); 8] = [
        (
            format!(
                "operation_id={}&agent_id=.&expected_revision=0",
                Uuid::new_v4()
            ),
            StatusCode::BAD_REQUEST,
            Some("invalid_agent_id"),
            v2_wasm.clone(),
        ),
        (
            format!(
                "operation_id={}&agent_id=blank&expected_revision=0&display_name=%20%20",
                Uuid::new_v4()
            ),
            StatusCode::BAD_REQUEST,
            Some("invalid_display_name"),
            v2_wasm.clone(),
        ),
        (
            format!(
                "operation_id={}&agent_id=..&expected_revision=0",
                Uuid::new_v4()
            ),
            StatusCode::BAD_REQUEST,
            None,
            v2_wasm.clone(),
        ),
        (
            format!(
                "operation_id={}&agent_id=bad&expected_revision=0",
                Uuid::nil()
            ),
            StatusCode::BAD_REQUEST,
            None,
            v2_wasm.clone(),
        ),
        (
            format!(
                "operation_id={}&agent_id=long&expected_revision=0&display_name={long_dn}",
                Uuid::new_v4()
            ),
            StatusCode::BAD_REQUEST,
            None,
            v2_wasm.clone(),
        ),
        (
            format!(
                "operation_id={}&agent_id=corrupt&expected_revision=0",
                Uuid::new_v4()
            ),
            StatusCode::UNPROCESSABLE_ENTITY,
            None,
            b"not a wasm component".to_vec(),
        ),
        (
            format!(
                "operation_id={}&agent_id=universal&expected_revision=0",
                Uuid::new_v4()
            ),
            StatusCode::CONFLICT,
            Some("agent_already_exists"),
            v2_wasm.clone(),
        ),
        (
            format!(
                "operation_id={}&agent_id=universal&expected_revision=1&replace_existing=true&is_default=false",
                Uuid::new_v4()
            ),
            StatusCode::CONFLICT,
            Some("default_agent_active"),
            v2_wasm.clone(),
        ),
    ];
    for (qs, status, code, bytes) in cases {
        let resp = post_wasm(
            &app,
            &format!("/api/v1/instance/agents/upload?{qs}"),
            origin,
            &sc,
            bytes,
        )
        .await;
        assert_eq!(resp.status(), status, "unexpected upload status for {qs}");
        if let Some(expected_code) = code {
            assert_eq!(
                json_body(resp).await["error"]["code"],
                expected_code,
                "for {qs}"
            );
        }
    }

    // Rejected upload must NOT leak into live_agents or managed blobs on disk.
    {
        let v2_sha = super::agents::sha256_hex(&v2_wasm);
        assert!(
            !data
                .path()
                .join("agents")
                .join("managed")
                .join(format!("{v2_sha}.wasm"))
                .exists(),
            "rejected 409 upload must not leave an orphan blob"
        );
        let live = rt.live_agents.read().unwrap();
        assert_eq!(live.len(), 1);
    }

    // Explicit replace succeeds; old seed digest remains in live_agents as restore_only.
    let rep_op = Uuid::new_v4();
    let rep = post_wasm(
        &app,
        &format!(
            "/api/v1/instance/agents/upload?operation_id={rep_op}&agent_id=universal&expected_revision=1&replace_existing=true&is_default=true"
        ),
        origin,
        &sc,
        v2_wasm.clone(),
    )
    .await;
    assert_eq!(rep.status(), StatusCode::OK);
    let rep_j = json_body(rep).await;
    let v2_sha = rep_j["agent"]["sha256"].as_str().unwrap().to_owned();
    assert_ne!(v2_sha, seed_sha);

    // Exact replay returns 200; conflicting operation_id returns 409.
    assert_eq!(
        post_wasm(
            &app,
            &format!(
                "/api/v1/instance/agents/upload?operation_id={rep_op}&agent_id=universal&expected_revision=1&replace_existing=true&is_default=true"
            ),
            origin,
            &sc,
            v2_wasm.clone(),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        post_wasm(
            &app,
            &format!(
                "/api/v1/instance/agents/upload?operation_id={rep_op}&agent_id=universal&expected_revision=1&replace_existing=true&is_default=true"
            ),
            origin,
            &sc,
            v3_wasm.clone(),
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    {
        let live = rt.live_agents.read().unwrap();
        assert_eq!(live.len(), 2);
        assert!(
            live.iter()
                .any(|a| !a.restore_only && a.path.to_string_lossy().contains(&v2_sha))
        );
        assert!(
            live.iter()
                .any(|a| a.restore_only && a.path.to_string_lossy().contains(&seed_sha))
        );
    }

    // Retire default blocked without allow_clear_default; succeeds with flag; restore succeeds.
    assert_eq!(
        post_json(
            &app,
            "/api/v1/instance/agents/universal/retire",
            origin,
            Some(&sc),
            json!({"operation_id": Uuid::new_v4(), "expected_revision": 2}),
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        post_json(
            &app,
            "/api/v1/instance/agents/universal/retire",
            origin,
            Some(&sc),
            json!({"operation_id": Uuid::new_v4(), "expected_revision": 2, "allow_clear_default": true}),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        post_json(
            &app,
            "/api/v1/instance/agents/universal/restore",
            origin,
            Some(&sc),
            json!({"operation_id": Uuid::new_v4(), "expected_revision": 3}),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        post_json(
            &app,
            "/api/v1/instance/agents/universal/default",
            origin,
            Some(&sc),
            json!({"operation_id": Uuid::new_v4(), "expected_revision": 4}),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        post_json(
            &app,
            "/api/v1/instance/agents/universal/restore",
            origin,
            Some(&sc),
            json!({"operation_id": Uuid::new_v4(), "expected_revision": 5}),
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );

    // Verify receipts recorded.
    let receipts = json_body(get_req(&app, "/api/v1/instance/receipts", Some(&sc)).await).await;
    let actions: Vec<&str> = receipts["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["action"].as_str().unwrap())
        .collect();
    assert!(actions.contains(&"agent.upload"));
    assert!(actions.contains(&"agent.retire"));
    assert!(actions.contains(&"agent.restore"));
    assert!(actions.contains(&"agent.set_default"));

    // Drop original seed directory BEFORE reopening `s1` so only the immutable managed
    // `<data_dir>/agents/managed/<seed_sha>.wasm` copy exists on disk.
    drop(seed_dir_1);

    // Cold-reopen historical Session `s1` on `rt` (where `v2_sha` is active and
    // `seed_sha` is `restore_only`).
    bind_executor(&rt, &owner, &s1_id).await;
    let reopen_s1 = put_json(
        &app,
        &format!("/api/v1/sessions/{s1_id}/runtime"),
        origin,
        Some(&sc),
        json!({}),
    )
    .await;
    let reopen_s1_status = reopen_s1.status();
    let s1_open_snap = json_body(reopen_s1).await;
    assert_eq!(
        reopen_s1_status,
        StatusCode::OK,
        "reopen s1 failed: {s1_open_snap}"
    );
    assert_eq!(s1_open_snap["session"]["id"], s1_id);
    let reopen_list_resp = get_req(&app, "/api/v1/sessions", Some(&sc)).await;
    assert_eq!(reopen_list_resp.status(), StatusCode::OK);
    let reopen_list_body = json_body(reopen_list_resp).await;
    let reopen_s1_item = reopen_list_body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == s1_id)
        .expect("s1 listed in /api/v1/sessions");
    assert_eq!(reopen_s1_item["component"], seed_sha);
    {
        let app_ref = rt.application().unwrap();
        let s1_snap_after = snapshot_session_persistence(&app_ref.manager, &owner, &s1_id).await;
        drop(app_ref);
        assert_eq!(s1_snap_after, s1_snap_before);
    }
    {
        let live = rt.live_agents.read().unwrap();
        assert!(
            live.iter()
                .any(|a| a.restore_only && a.path.to_string_lossy().contains(&seed_sha))
        );
        assert!(
            live.iter()
                .any(|a| !a.restore_only && a.path.to_string_lossy().contains(&v2_sha))
        );
    }
    let active_list = json_body(get_req(&app, "/api/v1/instance/agents", Some(&sc)).await).await;
    let active_items = active_list["items"].as_array().unwrap();
    assert_eq!(active_items.len(), 1);
    assert_eq!(active_items[0]["sha256"], v2_sha);
    let closed_s1 = delete_json(
        &app,
        &format!("/api/v1/sessions/{s1_id}/runtime"),
        origin,
        Some(&sc),
        json!({}),
    )
    .await;
    assert_eq!(closed_s1.status(), StatusCode::OK);

    // A fresh Session created while `v2_sha` is active MUST select `v2_sha`.
    let s2_resp = post_json(
        &app,
        "/api/v1/sessions",
        origin,
        Some(&sc),
        json!({
            "operation_id": Uuid::new_v4().to_string(),
            "project_id": project_id,
            "title": "Current v2 session"
        }),
    )
    .await;
    assert_eq!(s2_resp.status(), StatusCode::OK);
    let s2_created = json_body(s2_resp).await;
    let s2_component = s2_created["component"].as_str().unwrap().to_owned();
    assert_eq!(s2_component, v2_sha);
    eprintln!(
        "reopen verified (same runtime, seed_dir_1 deleted): s1={seed_sha} s2={s2_component}"
    );

    // Full `rt -> rt2` restart with replacement seed directory (`v3_wasm`) and `seed_dir_1`
    // already deleted: managed catalog keeps `v2_sha` active (never overwritten by `v3_sha`),
    // `seed_sha` remains `restore_only`, historical `s1` reopens with `seed_sha` and unchanged
    // persistence snapshot, and fresh `s3` selects `v2_sha` — all directly through `managed_router`.
    let v3_sha = super::agents::sha256_hex(&v3_wasm);
    drop(app);
    rt.close().await.unwrap();
    drop(rt);

    let rt2 = ManagedRuntime::start(make_launch(seed_path_2))
        .await
        .unwrap();
    let app2 = managed_router(rt2.clone());
    let list2 = json_body(get_req(&app2, "/api/v1/instance/agents", Some(&sc)).await).await;
    let items2 = list2["items"].as_array().unwrap();
    assert_eq!(items2.len(), 1);
    assert_eq!(items2[0]["sha256"], v2_sha);
    assert_eq!(items2[0]["source_kind"], "upload");
    assert!(
        !data
            .path()
            .join("agents")
            .join("managed")
            .join(format!("{v3_sha}.wasm"))
            .exists(),
        "replacement seed v3_sha must not be imported into managed blobs on restart"
    );
    {
        let live2 = rt2.live_agents.read().unwrap();
        assert!(
            live2
                .iter()
                .any(|a| a.restore_only && a.path.to_string_lossy().contains(&seed_sha))
        );
        assert!(
            live2
                .iter()
                .any(|a| !a.restore_only && a.path.to_string_lossy().contains(&v2_sha))
        );
        assert!(
            !live2
                .iter()
                .any(|a| a.path.to_string_lossy().contains(&v3_sha)),
            "replacement seed v3_sha must not enter live_agents on restart"
        );
    }

    bind_executor(&rt2, &owner, &s1_id).await;
    let reopen_s1_rt2 = put_json(
        &app2,
        &format!("/api/v1/sessions/{s1_id}/runtime"),
        origin,
        Some(&sc),
        json!({}),
    )
    .await;
    let reopen_s1_rt2_status = reopen_s1_rt2.status();
    let reopen_s1_rt2_body = json_body(reopen_s1_rt2).await;
    assert_eq!(
        reopen_s1_rt2_status,
        StatusCode::OK,
        "rt2 reopen s1 failed: {reopen_s1_rt2_body}"
    );
    assert_eq!(reopen_s1_rt2_body["session"]["id"], s1_id);
    let rt2_list_resp = get_req(&app2, "/api/v1/sessions", Some(&sc)).await;
    assert_eq!(rt2_list_resp.status(), StatusCode::OK);
    let rt2_list_body = json_body(rt2_list_resp).await;
    let rt2_s1_item = rt2_list_body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == s1_id)
        .expect("s1 listed in /api/v1/sessions on rt2");
    assert_eq!(rt2_s1_item["component"], seed_sha);
    {
        let app2_ref = rt2.application().unwrap();
        let s1_snap_rt2 = snapshot_session_persistence(&app2_ref.manager, &owner, &s1_id).await;
        drop(app2_ref);
        assert_eq!(s1_snap_rt2, s1_snap_before);
    }

    let s3_resp = post_json(
        &app2,
        "/api/v1/sessions",
        origin,
        Some(&sc),
        json!({
            "operation_id": Uuid::new_v4().to_string(),
            "project_id": project_id,
            "title": "Post-restart v2 session"
        }),
    )
    .await;
    assert_eq!(s3_resp.status(), StatusCode::OK);
    let s3_created = json_body(s3_resp).await;
    assert_eq!(s3_created["component"], v2_sha);

    // Fork reopened historical `s1` on `rt2` with `seed_dir_1` absent:
    // verify `s1`'s original pins stay untouched and record/assert child pin behavior.
    let fork_s1_resp = post_json(
        &app2,
        &format!("/api/v1/sessions/{s1_id}/fork"),
        origin,
        Some(&sc),
        json!({
            "operation_id": Uuid::new_v4().to_string(),
            "title": "Fork reopened seed session"
        }),
    )
    .await;
    let fork_s1_status = fork_s1_resp.status();
    let fork_s1_body = json_body(fork_s1_resp).await;
    assert_eq!(
        fork_s1_status,
        StatusCode::OK,
        "rt2 fork of reopened s1 failed: {fork_s1_body}"
    );
    let forked_id = fork_s1_body["id"]
        .as_str()
        .expect("forked session id")
        .to_owned();
    let (s1_snap_after_fork, forked_snap) = {
        let app2_ref = rt2.application().unwrap();
        let a = snapshot_session_persistence(&app2_ref.manager, &owner, &s1_id).await;
        let b = snapshot_session_persistence(&app2_ref.manager, &owner, &forked_id).await;
        drop(app2_ref);
        (a, b)
    };
    let forked_pin_digest = forked_snap
        .component_pin
        .as_ref()
        .and_then(|p| {
            serde_json::from_slice::<crate::storage::domain::execution::SessionComponent>(
                &p.pin_bytes,
            )
            .ok()
        })
        .and_then(|b| b.component_digest);
    assert_eq!(s1_snap_after_fork, s1_snap_before);
    assert!(
        forked_snap.component_pin.is_some(),
        "forked session must persist a component pin"
    );
    assert_eq!(forked_pin_digest.as_deref(), Some(seed_sha.as_str()));

    // Open the forked historical child on `rt2` with `seed_dir_1` absent to confirm it runs on `seed_sha`.
    bind_executor(&rt2, &owner, &forked_id).await;
    let open_forked = put_json(
        &app2,
        &format!("/api/v1/sessions/{forked_id}/runtime"),
        origin,
        Some(&sc),
        json!({}),
    )
    .await;
    let open_forked_status = open_forked.status();
    let open_forked_body = json_body(open_forked).await;
    assert_eq!(
        open_forked_status,
        StatusCode::OK,
        "rt2 open forked historical child failed: {open_forked_body}"
    );
    let rt2_after_fork = json_body(get_req(&app2, "/api/v1/sessions", Some(&sc)).await).await;
    let forked_item = rt2_after_fork["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == forked_id)
        .expect("forked session listed in /api/v1/sessions on rt2");
    let forked_comp = forked_item["component"].as_str().unwrap_or("").to_owned();
    assert_eq!(forked_comp, seed_sha);
    eprintln!(
        "rt2 restart reopen+fork verified (seed_dir_1 deleted, v3_sha ignored): s1={seed_sha} fork({forked_id})={forked_comp} s3={v2_sha}"
    );

    drop(app2);
    rt2.close().await.unwrap();
}

#[test]
fn shared_agent_default_switch_advances_former_default_revision_and_preserves_source_kind() {
    let work = TempDir::new().unwrap();
    let store = super::store::InstanceStore::open_or_create(&ManagedPaths {
        work_dir: work.path().to_path_buf(),
        data_dir: None,
        frontend_dir: None,
    })
    .unwrap();
    let pw_hash = crate::auth::local::hash_password(
        "admin-pw-1234",
        crate::auth::local::LocalPasswordParams::FAST_FOR_TEST,
    )
    .unwrap();
    let account = store
        .claim_setup_local(
            Uuid::new_v4(),
            Uuid::new_v4(),
            "admin",
            "Admin",
            &pw_hash,
            None,
            false,
            "jwt_signing_key",
            &[1u8; 12],
            &[2u8; 32],
            r#"{"backend":"sqlite"}"#,
            1_000,
        )
        .unwrap();
    let owner = crate::auth::derive_owner(
        &super::store::local_issuer(store.installation_id()),
        &account.subject,
    )
    .unwrap();
    let grant_id = Uuid::new_v4();
    store
        .issue_local_grant(grant_id, &owner, account.credential_version, 1_100)
        .unwrap();
    let actor = super::store::ActingAdmin {
        grant_id,
        owner: owner.clone(),
        subject: account.subject.clone(),
        actor_ref: "admin:test".into(),
    };

    let sha_a = "a".repeat(64);
    let sha_b = "b".repeat(64);
    let sha_c = "c".repeat(64);
    let upsert = |id: &str,
                  rev: i64,
                  replace: bool,
                  is_def: bool,
                  sha: &str,
                  blob: &str,
                  name: &str,
                  hash: &str,
                  ts: i64| {
        store.upsert_shared_agent(
            Uuid::new_v4(),
            id,
            rev,
            replace,
            is_def,
            false,
            sha,
            blob,
            name,
            Some("0.13.3"),
            "[]",
            "[]",
            &actor,
            hash,
            ts,
        )
    };
    assert!(
        store
            .register_seed_agent_if_absent(
                "alpha",
                &sha_a,
                "agents/managed/alpha.wasm",
                "Alpha",
                Some("0.13.3"),
                "[]",
                "[]",
                true,
                1_200
            )
            .unwrap()
    );
    upsert(
        "beta",
        0,
        false,
        false,
        &sha_b,
        "agents/managed/beta.wasm",
        "Beta",
        "hash-beta-1",
        1_300,
    )
    .unwrap();
    upsert(
        "gamma",
        0,
        false,
        false,
        &sha_c,
        "agents/managed/gamma.wasm",
        "Gamma",
        "hash-gamma-1",
        1_400,
    )
    .unwrap();

    // Switch default alpha (seed) -> beta (upload) via set_default + exact replay.
    let switch_op = Uuid::new_v4();
    let beta_def = store
        .set_default_shared_agent(switch_op, "beta", 1, &actor, "hash-beta-def", 1_500)
        .unwrap();
    assert_eq!((beta_def.revision, beta_def.is_default), (2, true));
    assert_eq!(
        store
            .set_default_shared_agent(switch_op, "beta", 1, &actor, "hash-beta-def", 1_501)
            .unwrap()
            .revision,
        2
    );

    let listed = store.list_shared_agents().unwrap();
    let find = |id: &str| listed.iter().find(|a| a.agent_id == id).unwrap();
    assert_eq!(
        (
            find("alpha").revision,
            find("alpha").is_default,
            find("alpha").source_kind.as_str(),
            find("alpha").sha256.as_str(),
            find("alpha").blob_path.as_str()
        ),
        (
            2,
            false,
            "seed",
            sha_a.as_str(),
            "agents/managed/alpha.wasm"
        )
    );
    assert_eq!((find("beta").revision, find("beta").is_default), (2, true));
    assert_eq!(
        (find("gamma").revision, find("gamma").is_default),
        (1, false)
    );

    // Stale editor holding alpha at rev 1 cannot reclaim default via upsert or set_default.
    assert_eq!(
        upsert(
            "alpha",
            1,
            true,
            true,
            &sha_a,
            "agents/managed/alpha.wasm",
            "Alpha",
            "hash-alpha-stale",
            1_600
        )
        .unwrap_err()
        .code,
        "stale_agent_revision"
    );
    assert_eq!(
        store
            .set_default_shared_agent(
                Uuid::new_v4(),
                "alpha",
                1,
                &actor,
                "hash-alpha-stale-def",
                1_650
            )
            .unwrap_err()
            .code,
        "stale_agent_revision"
    );
    let all_revs = store.list_all_shared_agent_revisions().unwrap();
    assert!(all_revs.iter().any(|a| a.agent_id == "alpha"
        && a.revision == 1
        && a.status == "superseded"
        && a.sha256 == sha_a
        && a.blob_path == "agents/managed/alpha.wasm"));
    assert!(all_revs.iter().any(|a| a.agent_id == "alpha"
        && a.revision == 2
        && a.status == "active"
        && !a.is_default
        && a.source_kind == "seed"));

    // Self-edit of current default beta (2 -> 3), then gamma promoted (1 -> 2) demotes beta (3 -> 4).
    let beta_self = upsert(
        "beta",
        2,
        true,
        true,
        &sha_b,
        "agents/managed/beta.wasm",
        "Beta v2",
        "hash-beta-self",
        1_700,
    )
    .unwrap();
    assert_eq!((beta_self.revision, beta_self.is_default), (3, true));
    let gamma_def = upsert(
        "gamma",
        1,
        true,
        true,
        &sha_c,
        "agents/managed/gamma.wasm",
        "Gamma",
        "hash-gamma-def",
        1_800,
    )
    .unwrap();
    assert_eq!((gamma_def.revision, gamma_def.is_default), (2, true));

    let final_list = store.list_shared_agents().unwrap();
    let defaults: Vec<&str> = final_list
        .iter()
        .filter(|a| a.is_default)
        .map(|a| a.agent_id.as_str())
        .collect();
    assert_eq!(defaults, vec!["gamma"]);
    let beta_after = final_list.iter().find(|a| a.agent_id == "beta").unwrap();
    assert_eq!(
        (
            beta_after.revision,
            beta_after.is_default,
            beta_after.blob_path.as_str(),
            beta_after.source_kind.as_str()
        ),
        (4, false, "agents/managed/beta.wasm", "upload")
    );
    assert_eq!(
        store
            .list_instance_change_receipts(100, None)
            .unwrap()
            .len(),
        5
    );
}
