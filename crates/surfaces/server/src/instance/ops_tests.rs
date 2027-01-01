//! Integration tests for `/api/v1/instance/{overview,limits,receipts}` (`261230-13`).
use super::{
    runtime::{BusinessAvailability, ManagedLaunchConfig, ManagedRuntime},
    store::ManagedPaths,
    test_support::{
        delete_json, get_req, json_body, post_json, put_json, seed_web_entry,
        setup_ready_local_sqlite, snapshot_session_persistence, spawn_mock_openai_provider,
        web_only_profile,
    },
};
use crate::route::setup::managed_router;
use axum::http::StatusCode;
use serde_json::json;
use std::sync::Arc;
use tempfile::TempDir;
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn instance_overview_limits_cas_receipts_and_degraded_nulls() {
    let work = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let public = TempDir::new().unwrap();
    seed_web_entry(public.path());
    let origin = "http://127.0.0.1:4096";
    let launch = ManagedLaunchConfig {
        paths: ManagedPaths {
            work_dir: work.path().to_path_buf(),
            data_dir: Some(data.path().to_path_buf()),
            frontend_dir: Some(public.path().to_path_buf()),
        },
        listen: "127.0.0.1:4096".into(),
        public_origin: None,
        profile: web_only_profile("ops-test"),
        agent_sources: Vec::new(),
        host_override: None,
    };

    let rt = ManagedRuntime::start(launch.clone()).await.unwrap();
    let app = managed_router(rt.clone());
    let sc = setup_ready_local_sqlite(&app, origin).await;

    // Unauthenticated requests are denied.
    assert_eq!(
        get_req(&app, "/api/v1/instance/overview", None)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        get_req(&app, "/api/v1/instance/limits", None)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Per-user query parameters are strictly rejected (400).
    for bad in [
        "/api/v1/instance/overview?owner=alice",
        "/api/v1/instance/overview?user=bob",
        "/api/v1/instance/overview?session=s1",
        "/api/v1/instance/receipts?owner=alice",
    ] {
        assert_eq!(
            get_req(&app, bad, Some(&sc)).await.status(),
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }

    // Valid overview reports aggregate counts and no per-user keys.
    let ov = json_body(get_req(&app, "/api/v1/instance/overview?range=7d", Some(&sc)).await).await;
    assert_eq!(ov["business_availability"], "ready");
    assert_eq!(ov["versions"]["instance_schema_version"], 8);
    assert_eq!(ov["sessions"]["available"], true);
    assert_eq!(ov["sessions"]["total"], 0);
    assert_eq!(ov["usage"]["available"], true);
    assert_eq!(ov["resources"]["web_entry_ready"], true);
    assert!(ov["usage"]["coverage"].get("pricing_source").is_none());
    for forbidden in [
        "estimated_cost_usd",
        "estimated_saved_usd",
        "priced_requests",
        "unpriced_requests",
        "pricing_coverage",
        "rough_priced_requests",
        "savings_covered_requests",
    ] {
        assert!(
            ov["usage"]["kpi"].get(forbidden).is_none(),
            "forbidden billing key {forbidden}"
        );
        for bucket in ov["usage"]["series"].as_array().unwrap() {
            assert!(
                bucket.get(forbidden).is_none(),
                "forbidden billing key in series {forbidden}"
            );
        }
    }

    // Initial limits match hard ceilings at revision 0.
    let lim0 = json_body(get_req(&app, "/api/v1/instance/limits", Some(&sc)).await).await;
    assert_eq!(lim0["revision"], 0);
    assert_eq!(lim0["applies_to"], "new_sessions_and_turns");

    // Reject unknown/out-of-range/zero fields cleanly.
    assert_eq!(
        post_json(
            &app,
            "/api/v1/instance/limits",
            origin,
            Some(&sc),
            json!({
                "operation_id": Uuid::new_v4(),
                "expected_revision": 0,
                "limits": { "max_rounds": 999999 },
            }),
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post_json(
            &app,
            "/api/v1/instance/limits",
            origin,
            Some(&sc),
            json!({
                "operation_id": Uuid::new_v4(),
                "expected_revision": 0,
                "limits": { "bogus_field": 1 },
            }),
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );

    // Valid limits update persists, updates live ceilings, and writes receipt.
    let op1 = Uuid::new_v4();
    let upd = post_json(
        &app,
        "/api/v1/instance/limits",
        origin,
        Some(&sc),
        json!({
            "operation_id": op1,
            "expected_revision": 0,
            "limits": { "max_rounds": 128, "max_output_tokens": 4096 },
        }),
    )
    .await;
    assert_eq!(upd.status(), StatusCode::OK);
    let upd_body = json_body(upd).await;
    assert_eq!(upd_body["revision"], 1);
    assert_eq!(upd_body["limits"]["max_rounds"], 128);
    assert_eq!(rt.live_limit_ceilings.read().unwrap().max_rounds, 128);

    // Seed multi-owner dashboard events and verify 24h/7d/30d overview parity + EXPLAIN QUERY PLAN.
    let app_ref = rt.application().unwrap();
    {
        use crate::storage::orchestrator::dashboard::AppDashboardStore;
        use microcrab_storage::ir::OwnerScope;
        let app_mgr = &app_ref.manager;
        // Dashboard projection enforces `occurred >= observed_since_ms` (set when the
        // managed runtime first started). Wait briefly so both cross-owner events fall
        // strictly between `observed_since_ms` and the request's `now_ms()`.
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        let now_ms = crate::instance::runtime::now_ms().max(0) as u64;
        let ev_ts = now_ms.saturating_sub(5);
        let ev_a = json!({
            "event_id": Uuid::new_v4(),
            "ts_ms": ev_ts,
            "request_id": "req-secret-a",
            "source": "session",
            "source_id": "sess-secret-a",
            "source_label": "Private A",
            "provider_id": "openai",
            "model": "gpt-4o-mini",
            "protocol": "openai-compatible",
            "outcome": "accepted",
            "status_code": 200,
            "latency_ms": 120,
            "ttft_ms": 40,
            "usage": {
                "input_tokens": 100,
                "output_tokens": 20,
                "cache_read_tokens": 30,
                "cache_write_tokens": 0,
                "reasoning_tokens": null,
                "uncached_input_tokens": 70,
                "non_reasoning_output_tokens": 20,
                "total_tokens": 120,
                "samples": 1
            }
        });
        let ev_b = json!({
            "event_id": Uuid::new_v4(),
            "ts_ms": ev_ts,
            "request_id": "req-secret-b",
            "source": "relay",
            "source_id": "key-secret-b",
            "source_label": "Private B",
            "provider_id": "google",
            "model": "gemini-2.5-flash",
            "protocol": "google",
            "outcome": "accepted",
            "status_code": 200,
            "latency_ms": 80,
            "ttft_ms": null,
            "usage": {
                "input_tokens": 50,
                "output_tokens": null,
                "cache_read_tokens": null,
                "cache_write_tokens": null,
                "reasoning_tokens": null,
                "uncached_input_tokens": 50,
                "non_reasoning_output_tokens": null,
                "total_tokens": null,
                "samples": 1
            }
        });
        let row_a = AppDashboardStore::build_row(
            "owner-a",
            "session",
            "ev-ov-a",
            ev_ts,
            Some("sess-secret-a".into()),
            "sess-secret-a".into(),
            serde_json::to_vec(&ev_a).unwrap(),
            now_ms + 30 * 86_400_000,
        );
        let row_b = AppDashboardStore::build_row(
            "owner-b",
            "relay",
            "ev-ov-b",
            ev_ts,
            None,
            "key-secret-b".into(),
            serde_json::to_vec(&ev_b).unwrap(),
            now_ms + 30 * 86_400_000,
        );
        let backend = app_mgr.storage.backend();
        backend
            .record_dashboard_events(&OwnerScope::new("owner-a").unwrap(), vec![row_a], 0, 4096)
            .await
            .unwrap();
        backend
            .record_dashboard_events(&OwnerScope::new("owner-b").unwrap(), vec![row_b], 0, 4096)
            .await
            .unwrap();

        let ov24 =
            json_body(get_req(&app, "/api/v1/instance/overview?range=24h", Some(&sc)).await).await;
        assert_eq!(ov24["usage"]["kpi"]["requests"], 2);
        assert_eq!(
            ov24["usage"]["kpi"]["usage"]["total_tokens"]["reported_total"],
            120
        );
        let ov7 =
            json_body(get_req(&app, "/api/v1/instance/overview?range=7d", Some(&sc)).await).await;
        assert_eq!(ov7["usage"]["kpi"]["requests"], 2);
        assert_eq!(ov7["usage"]["kpi"]["today_requests"], 2);
        assert_eq!(ov7["usage"]["kpi"]["retained_requests"], 2);
        assert!(ov7["usage"]["coverage"].get("pricing_source").is_none());
        for forbidden in [
            "estimated_cost_usd",
            "estimated_saved_usd",
            "priced_requests",
            "unpriced_requests",
            "pricing_coverage",
            "rough_priced_requests",
            "savings_covered_requests",
        ] {
            assert!(
                ov7["usage"]["kpi"].get(forbidden).is_none(),
                "forbidden HTTP kpi.{forbidden}"
            );
            for bucket in ov7["usage"]["series"].as_array().unwrap() {
                assert!(
                    bucket.get(forbidden).is_none(),
                    "forbidden HTTP series.{forbidden}"
                );
            }
        }
        let ov7_text = ov7.to_string();
        for secret in [
            "owner-a",
            "owner-b",
            "sess-secret-a",
            "req-secret-a",
            "key-secret-b",
            "req-secret-b",
            "Private A",
            "Private B",
        ] {
            assert!(
                !ov7_text.contains(secret),
                "leaked identifying token {secret} in overview"
            );
        }
        let ov30 =
            json_body(get_req(&app, "/api/v1/instance/overview?range=30d", Some(&sc)).await).await;
        assert_eq!(ov30["usage"]["kpi"]["requests"], 2);

        let sqlite_path = data.path().join("storage.sqlite");
        let conn = rusqlite::Connection::open_with_flags(
            &sqlite_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let mut stmt = conn
            .prepare(
                "EXPLAIN QUERY PLAN SELECT occurred, metrics FROM dashboard_events WHERE occurred >= ?1 ORDER BY occurred DESC, source DESC, origin DESC LIMIT ?2",
            )
            .unwrap();
        let plan_rows: Vec<String> = stmt
            .query_map(rusqlite::params![0i64, 4096i64], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        println!("sqlite_overview_eqp={plan_rows:?}");
        assert!(!plan_rows.is_empty());
    }
    drop(app_ref);

    // Idempotent replay succeeds; conflicting payload fails 409; stale revision fails 409.
    assert_eq!(
        post_json(
            &app,
            "/api/v1/instance/limits",
            origin,
            Some(&sc),
            json!({
                "operation_id": op1,
                "expected_revision": 0,
                "limits": { "max_rounds": 128, "max_output_tokens": 4096 },
            }),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        post_json(
            &app,
            "/api/v1/instance/limits",
            origin,
            Some(&sc),
            json!({
                "operation_id": op1,
                "expected_revision": 0,
                "limits": { "max_rounds": 64, "max_output_tokens": 4096 },
            }),
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        post_json(
            &app,
            "/api/v1/instance/limits",
            origin,
            Some(&sc),
            json!({
                "operation_id": Uuid::new_v4(),
                "expected_revision": 0,
                "limits": { "max_rounds": 64 },
            }),
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );

    // Second update exercises paginated receipts (limit=1 -> has_more=true, next_before_seq).
    assert_eq!(
        post_json(
            &app,
            "/api/v1/instance/limits",
            origin,
            Some(&sc),
            json!({
                "operation_id": Uuid::new_v4(),
                "expected_revision": 1,
                "limits": { "max_rounds": 256 },
            }),
        )
        .await
        .status(),
        StatusCode::OK
    );
    let page1 =
        json_body(get_req(&app, "/api/v1/instance/receipts?limit=1", Some(&sc)).await).await;
    assert_eq!(page1["items"].as_array().unwrap().len(), 1);
    assert_eq!(page1["has_more"], true);
    assert_eq!(page1["items"][0]["action"], "limits.update");
    let before = page1["next_before_seq"].as_i64().unwrap();
    let page2 = json_body(
        get_req(
            &app,
            &format!("/api/v1/instance/receipts?limit=1&before_seq={before}"),
            Some(&sc),
        )
        .await,
    )
    .await;
    assert_eq!(page2["items"].as_array().unwrap().len(), 1);
    assert_eq!(page2["has_more"], false);

    // Degraded state returns available=false and null counters (NEVER inferred 0).
    {
        let mut live = rt.live.write().unwrap();
        live.business_state = BusinessAvailability::Degraded {
            code: "storage_offline".into(),
            message: "offline".into(),
            retryable: true,
            since_ms: 0,
        };
    }
    let deg = json_body(get_req(&app, "/api/v1/instance/overview", Some(&sc)).await).await;
    assert_eq!(deg["business_availability"], "degraded");
    assert_eq!(deg["sessions"]["available"], false);
    assert!(deg["sessions"]["total"].is_null());
    assert!(deg["sessions"]["active"].is_null());
    assert_eq!(deg["usage"]["available"], false);
    assert!(deg["usage"]["kpi"].is_null());

    // Restart preserves limits revision and values.
    rt.close().await.unwrap();
    drop(app);
    drop(rt);
    let rt2 = ManagedRuntime::start(launch).await.unwrap();
    assert_eq!(rt2.live_limit_ceilings.read().unwrap().max_rounds, 256);
    rt2.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_session_limits_across_running_work_fork_and_cold_reopen() {
    let work = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let public = TempDir::new().unwrap();
    let project_root = TempDir::new().unwrap();
    seed_web_entry(public.path());
    let mock = spawn_mock_openai_provider().await;
    let origin = "http://127.0.0.1:4096";
    let launch = ManagedLaunchConfig {
        paths: ManagedPaths {
            work_dir: work.path().to_path_buf(),
            data_dir: Some(data.path().to_path_buf()),
            frontend_dir: Some(public.path().to_path_buf()),
        },
        listen: "127.0.0.1:4096".into(),
        public_origin: None,
        profile: web_only_profile("ops-limits-test"),
        agent_sources: Vec::new(),
        host_override: Some(Arc::new(crate::noop::NoopHost)),
    };

    let rt = ManagedRuntime::start(launch.clone()).await.unwrap();
    let app = managed_router(rt.clone());
    let sc = setup_ready_local_sqlite(&app, origin).await;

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
    assert_eq!(prov.status(), StatusCode::OK);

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
        json!({ "name": "Limits Test", "root": project_root.path() }),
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

    let default_rounds = crate::config::settings::default_limits().max_rounds;
    let lowered_ceiling = 8usize;
    assert!(
        default_rounds > lowered_ceiling,
        "default max_rounds ({default_rounds}) must exceed lowered ceiling ({lowered_ceiling})"
    );
    let explicit_high = default_rounds + 16;
    let control_rounds = 4usize;

    // Verify managed_router preserves clean inner MatchedPath & Path<T> extraction
    // while retaining exact setup route method precedence (`261230-26`).
    assert_eq!(
        get_req(&app, "/api/v1/capabilities", Some(&sc))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        get_req(&app, "/api/v1/sessions", Some(&sc)).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        get_req(&app, &format!("/api/v1/users/{owner}/agents"), Some(&sc))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        get_req(&app, "/api/v1/setup/apply", Some(&sc))
            .await
            .status(),
        StatusCode::METHOD_NOT_ALLOWED
    );

    let set_owner_limits = |rev: u64, limits_json: serde_json::Value| {
        let app = app.clone();
        let sc = sc.clone();
        async move {
            let r = put_json(
                &app,
                "/api/v1/settings",
                origin,
                Some(&sc),
                json!({ "expected_revision": rev, "overrides": { "limits": limits_json } }),
            )
            .await;
            assert_eq!(
                r.status(),
                StatusCode::OK,
                "settings update failed: {}",
                json_body(r).await
            );
            json_body(r).await["revision"].as_u64().unwrap()
        }
    };

    let create_session = |title: &str| {
        let app = app.clone();
        let sc = sc.clone();
        let project_id = project_id.clone();
        let title = title.to_owned();
        async move {
            let r = post_json(
                &app,
                "/api/v1/sessions",
                origin,
                Some(&sc),
                json!({
                    "operation_id": Uuid::new_v4().to_string(),
                    "project_id": project_id,
                    "title": title,
                }),
            )
            .await;
            assert_eq!(
                r.status(),
                StatusCode::OK,
                "create {title} failed: {}",
                json_body(r).await
            );
            json_body(r).await
        }
    };

    // 1. Create inherited, explicit-high, and in-range control Sessions before lowering ceiling.
    let s_inherited = create_session("Inherited default").await;
    let s_inherited_id = s_inherited["id"].as_str().unwrap().to_owned();

    let srev1 = set_owner_limits(0, json!({ "max_rounds": explicit_high })).await;
    let s_high = create_session("Explicit high").await;
    let s_high_id = s_high["id"].as_str().unwrap().to_owned();

    let srev2 = set_owner_limits(srev1, json!({ "max_rounds": control_rounds })).await;
    let s_control = create_session("In-range control").await;
    let s_control_id = s_control["id"].as_str().unwrap().to_owned();

    // Clear owner override back to empty map so owner defaults don't confound cold reopen.
    let _srev3 = set_owner_limits(srev2, json!({})).await;

    let submit_turn = |text: &str| {
        let rt = rt.clone();
        let owner = owner.clone();
        let sid = s_inherited_id.clone();
        let text = text.to_owned();
        async move {
            let op = Uuid::new_v4().to_string();
            let app_ref = rt.application().unwrap();
            let principal = crate::auth::Principal::for_test(&owner);
            let cmd: microcrab_protocol::application::Command = serde_json::from_value(json!({
                "v": 1, "type": "command", "request_id": Uuid::new_v4().to_string(),
                "method": "turn.submit", "session_id": sid,
                "params": { "operation_id": op, "input": microcrab_session::SessionInput::text(&text) }
            })).unwrap();
            assert_eq!(
                app_ref.manager.command(&principal, &cmd).await.unwrap()["status"],
                "accepted"
            );
            op
        }
    };
    let wait_turn_completed = |op: String, label: &'static str| {
        let app = app.clone();
        let sc = sc.clone();
        let sid = s_inherited_id.clone();
        async move {
            for _ in 0..100 {
                let st = json_body(
                    get_req(
                        &app,
                        &format!("/api/v1/sessions/{sid}/operations/{op}"),
                        Some(&sc),
                    )
                    .await,
                )
                .await;
                if st["status"].as_str() == Some("completed") {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            panic!("{label} did not complete");
        }
    };
    let snapshot_three = |runtime: &ManagedRuntime| {
        let app_ref = runtime.application().unwrap();
        let owner = owner.clone();
        let (a_id, b_id, c_id) = (
            s_inherited_id.clone(),
            s_high_id.clone(),
            s_control_id.clone(),
        );
        async move {
            (
                snapshot_session_persistence(&app_ref.manager, &owner, &a_id).await,
                snapshot_session_persistence(&app_ref.manager, &owner, &b_id).await,
                snapshot_session_persistence(&app_ref.manager, &owner, &c_id).await,
            )
        }
    };

    // Submit one turn on `s_inherited` while active so it has committed frozen Journal state.
    wait_turn_completed(submit_turn("baseline turn").await, "baseline turn").await;
    let (inh_before, high_before, ctrl_before) = snapshot_three(&rt).await;
    assert!(inh_before.journal_head.is_some());
    assert!(
        inh_before
            .session_effective
            .as_ref()
            .and_then(|(_, v)| v.as_ref())
            .and_then(|v| v.get("limits"))
            .is_some_and(|l| l.as_object().is_some_and(|m| m.is_empty()))
    );
    assert_eq!(
        high_before
            .session_effective
            .as_ref()
            .and_then(|(_, v)| v.as_ref())
            .unwrap()["limits"]["max_rounds"],
        explicit_high
    );
    assert_eq!(
        ctrl_before
            .session_effective
            .as_ref()
            .and_then(|(_, v)| v.as_ref())
            .unwrap()["limits"]["max_rounds"],
        control_rounds
    );

    // 2. Hold a real upstream provider call while lowering live ceiling, then release and complete.
    let in_flight_reached = mock.arm_gate();
    let inflight_op = submit_turn("in-flight turn across ceiling lowering").await;
    tokio::time::timeout(std::time::Duration::from_secs(5), in_flight_reached)
        .await
        .expect("provider request must be in flight before lowering ceiling")
        .expect("provider gate sender dropped before reaching handler");
    let lower = post_json(&app, "/api/v1/instance/limits", origin, Some(&sc), json!({ "operation_id": Uuid::new_v4(), "expected_revision": 0, "limits": { "max_rounds": lowered_ceiling } })).await;
    assert_eq!(
        lower.status(),
        StatusCode::OK,
        "lower limits failed: {}",
        json_body(lower).await
    );
    assert_eq!(
        rt.live_limit_ceilings.read().unwrap().max_rounds,
        lowered_ceiling
    );
    mock.release_gate();
    wait_turn_completed(inflight_op, "in-flight turn across ceiling lowering").await;

    // 3a. Already-open in-memory Session continues serving after lowering.
    wait_turn_completed(
        submit_turn("post-lowering in-memory turn").await,
        "post-lowering in-memory turn",
    )
    .await;

    // 3b. Exercise session.fork on all three Sessions.
    let fork_session = |sid: &str, title: &str| {
        let app = app.clone();
        let sc = sc.clone();
        let sid = sid.to_owned();
        let title = title.to_owned();
        async move {
            let r = post_json(
                &app,
                &format!("/api/v1/sessions/{sid}/fork"),
                origin,
                Some(&sc),
                json!({ "operation_id": Uuid::new_v4().to_string(), "title": title }),
            )
            .await;
            (r.status(), json_body(r).await)
        }
    };
    let (fc_st, _) = fork_session(&s_control_id, "Fork control").await;
    let (fi_st, _) = fork_session(&s_inherited_id, "Fork inherited").await;
    let (fh_st, fh_body) = fork_session(&s_high_id, "Fork high").await;
    assert_eq!(
        (fc_st, fi_st, fh_st),
        (StatusCode::OK, StatusCode::OK, StatusCode::BAD_REQUEST)
    );
    assert!(
        fh_body["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("limits.max_rounds must be positive and at most 8"),
        "unexpected explicit_high fork error: {fh_body}"
    );

    // 3c. Close sessions, restart rt -> rt2 with model-metadata.json, and verify cold reopen outcomes.
    for sid in [&s_control_id, &s_inherited_id, &s_high_id] {
        let closed = delete_json(
            &app,
            &format!("/api/v1/sessions/{sid}/runtime"),
            origin,
            Some(&sc),
            json!({}),
        )
        .await;
        assert_eq!(closed.status(), StatusCode::OK, "close {sid} failed");
    }
    let (inh_pre_reopen, high_pre_reopen, ctrl_pre_reopen) = snapshot_three(&rt).await;
    assert_eq!(
        (&high_pre_reopen, &ctrl_pre_reopen),
        (&high_before, &ctrl_before)
    );
    assert_eq!(
        (
            &inh_pre_reopen.component_pin,
            &inh_pre_reopen.session_pin,
            &inh_pre_reopen.session_effective
        ),
        (
            &inh_before.component_pin,
            &inh_before.session_pin,
            &inh_before.session_effective
        )
    );

    std::fs::write(data.path().join("model-metadata.json"), b"{}").unwrap();
    drop(app);
    rt.close().await.unwrap();
    drop(rt);

    let rt2 = ManagedRuntime::start(launch).await.unwrap();
    let app2 = managed_router(rt2.clone());
    let reopen = |sid: &str| {
        let app2 = app2.clone();
        let sc = sc.clone();
        let sid = sid.to_owned();
        async move {
            let r = put_json(
                &app2,
                &format!("/api/v1/sessions/{sid}/runtime"),
                origin,
                Some(&sc),
                json!({}),
            )
            .await;
            (r.status(), json_body(r).await)
        }
    };
    let (oc_st, _) = reopen(&s_control_id).await;
    let (oi_st, oi_body) = reopen(&s_inherited_id).await;
    let (oh_st, oh_body) = reopen(&s_high_id).await;
    assert_eq!(
        (oc_st, oi_st, oh_st),
        (
            StatusCode::OK,
            StatusCode::BAD_REQUEST,
            StatusCode::BAD_REQUEST
        )
    );
    assert!(
        oi_body
            .to_string()
            .contains("Frozen Session limits.max_rounds exceeds the administrator hard ceiling"),
        "expected concrete frozen limits cause, got: {oi_body}"
    );
    assert!(
        oh_body
            .to_string()
            .contains("limits.max_rounds must be positive and at most 8"),
        "expected concrete max_rounds ceiling error, got: {oh_body}"
    );

    let (inh_after, high_after, ctrl_after) = snapshot_three(&rt2).await;
    assert_eq!(
        (inh_after, high_after, ctrl_after),
        (inh_pre_reopen, high_pre_reopen, ctrl_pre_reopen)
    );

    drop(app2);
    rt2.close().await.unwrap();
}
