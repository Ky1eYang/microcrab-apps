//! Focused tests for `261230-10`: shared provider administration, live catalog
//! refresh, secret-replacement guards, CAS/idempotency, retire/restore,
//! post-demotion rollback, personal selection preservation, and restart persistence.
use super::{
    runtime::{ManagedLaunchConfig, ManagedRuntime, ProviderDraftSpec},
    store::ManagedPaths,
    test_support::{
        cookie_value, get_req, json_body, post_json, put_json, seed_web_entry,
        setup_ready_local_sqlite, web_only_profile,
    },
};
use crate::route::setup::managed_router;
use axum::{body::to_bytes, http::StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use uuid::Uuid;

const ORIGIN: &str = "http://127.0.0.1:4096";
const CHAT_EP: &str = "https://api.example.com/v1/chat/completions";

fn make_launch(work: &TempDir, data: &TempDir, public: &TempDir) -> ManagedLaunchConfig {
    ManagedLaunchConfig {
        paths: ManagedPaths {
            work_dir: work.path().to_path_buf(),
            data_dir: Some(data.path().to_path_buf()),
            frontend_dir: Some(public.path().to_path_buf()),
        },
        listen: "127.0.0.1:4096".into(),
        public_origin: None,
        profile: web_only_profile("test-providers"),
        agent_sources: Vec::new(),
        host_override: None,
    }
}

fn provider_spec(model: &str) -> Value {
    json!({ "protocol": "openai-compatible", "auth": "bearer", "endpoint": CHAT_EP, "model": model })
}

fn upsert_req(id: &str, rev: i64, model: &str, is_default: bool) -> Value {
    json!({
        "operation_id": Uuid::new_v4(),
        "provider_id": id,
        "expected_revision": rev,
        "spec": provider_spec(model),
        "api_key_mode": "remove",
        "is_default": is_default,
    })
}

fn with_key(mut body: Value, mode: &str, key: Option<&str>) -> Value {
    body["api_key_mode"] = json!(mode);
    if let Some(k) = key {
        body["api_key"] = json!(k);
    }
    body
}

fn with_spec(mut body: Value, spec: Value) -> Value {
    body["spec"] = spec;
    body
}

async fn provider_op(
    app: &axum::Router,
    sc: &str,
    path: &str,
    body: Value,
    expected: StatusCode,
) -> axum::response::Response {
    let resp = post_json(app, path, ORIGIN, (!sc.is_empty()).then_some(sc), body).await;
    assert_eq!(resp.status(), expected, "unexpected status for {path}");
    resp
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shared_provider_lifecycle_live_resolver_guards_and_restart() {
    let (work, data, public) = (
        TempDir::new().unwrap(),
        TempDir::new().unwrap(),
        TempDir::new().unwrap(),
    );
    seed_web_entry(public.path());
    let rt = ManagedRuntime::start(make_launch(&work, &data, &public))
        .await
        .unwrap();
    let app = managed_router(rt.clone());
    let sc = setup_ready_local_sqlite(&app, ORIGIN).await;

    assert!(rt.live_providers.read().unwrap().is_none());
    assert_eq!(
        get_req(&app, "/api/v1/instance/providers", None)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Reject reserved personal namespace user:*.
    provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers",
        with_key(
            upsert_req("user:personal", 0, "gpt-test", true),
            "replace",
            Some("sk-test-secret"),
        ),
        StatusCode::BAD_REQUEST,
    )
    .await;

    // Failed test leaves effective catalog empty.
    let mut bad_spec = provider_spec("gpt-test");
    bad_spec["endpoint"] = json!("not-a-valid-url");
    provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers/test",
        json!({ "provider_id": "primary", "spec": bad_spec }),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert!(rt.live_providers.read().unwrap().is_none());

    // Create default shared provider -> immediately live without restart, key redacted.
    let created = provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers",
        with_key(
            upsert_req("primary", 0, "gpt-test", true),
            "replace",
            Some("sk-super-secret-1"),
        ),
        StatusCode::OK,
    )
    .await;
    let bytes = to_bytes(created.into_body(), 1024 * 1024).await.unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("sk-super-secret-1"));
    let created_json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        (
            &created_json["restart_required"],
            &created_json["provider"]["has_api_key"],
            &created_json["provider"]["is_default"]
        ),
        (&json!(false), &json!(true), &json!(true))
    );
    assert!(rt.live_providers.read().unwrap().is_some());

    // Changing endpoint with api_key_mode=unchanged is blocked on both /test and upsert.
    let mut evil_spec = provider_spec("gpt-test");
    evil_spec["endpoint"] = json!("https://evil.example.com/v1/chat/completions");
    let ep_test = provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers/test",
        json!({ "provider_id": "primary", "spec": evil_spec, "api_key_mode": "unchanged" }),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(
        json_body(ep_test).await["error"]["code"],
        "secret_replacement_required"
    );
    let ep_upsert = provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers",
        with_spec(
            with_key(
                upsert_req("primary", 1, "gpt-test", true),
                "unchanged",
                None,
            ),
            evil_spec,
        ),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(
        json_body(ep_upsert).await["error"]["code"],
        "secret_replacement_required"
    );

    // Stale revision rejected with 409.
    provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers",
        with_key(
            upsert_req("primary", 99, "gpt-test-2", true),
            "unchanged",
            None,
        ),
        StatusCode::CONFLICT,
    )
    .await;

    // Retire active default blocked without allow_clear_default; succeeds with it; restore + default.
    provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers/primary/retire",
        json!({"operation_id": Uuid::new_v4(), "expected_revision": 1}),
        StatusCode::CONFLICT,
    )
    .await;
    provider_op(&app, &sc, "/api/v1/instance/providers/primary/retire", json!({"operation_id": Uuid::new_v4(), "expected_revision": 1, "allow_clear_default": true}), StatusCode::OK).await;
    assert!(rt.live_providers.read().unwrap().is_none());
    provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers/primary/restore",
        json!({"operation_id": Uuid::new_v4(), "expected_revision": 2}),
        StatusCode::OK,
    )
    .await;
    assert!(rt.live_providers.read().unwrap().is_some());
    provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers/primary/default",
        json!({"operation_id": Uuid::new_v4(), "expected_revision": 3}),
        StatusCode::OK,
    )
    .await;
    let bad_restore = provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers/primary/restore",
        json!({"operation_id": Uuid::new_v4(), "expected_revision": 4}),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(
        json_body(bad_restore).await["error"]["code"],
        "provider_status_unchanged"
    );

    // api_key_mode=replace without api_key fails 400 on /test.
    provider_op(&app, &sc, "/api/v1/instance/providers/test", json!({ "provider_id": "keyless", "spec": provider_spec("gpt-test"), "api_key_mode": "replace" }), StatusCode::BAD_REQUEST).await;

    // Native Decision provider cannot be default via upsert or set_default.
    let dec_spec = json!({ "protocol": "systemone", "auth": "bearer", "endpoint": "https://api.example.com/v1/systemone", "model": "dec-1" });
    provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers",
        with_spec(upsert_req("decider", 0, "dec-1", true), dec_spec.clone()),
        StatusCode::BAD_REQUEST,
    )
    .await;
    provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers",
        with_spec(upsert_req("decider", 0, "dec-1", false), dec_spec),
        StatusCode::OK,
    )
    .await;
    provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers/decider/default",
        json!({"operation_id": Uuid::new_v4(), "expected_revision": 1}),
        StatusCode::BAD_REQUEST,
    )
    .await;

    // Check storage without printing the confidential value on mismatch.
    const HEADER_VALUE: &str = "secret-hdr";
    let mut create = upsert_req("hdrprov", 0, "m1", false);
    create["spec"]["headers"] = json!({"X-Custom": HEADER_VALUE});
    provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers",
        create,
        StatusCode::OK,
    )
    .await;
    for (revision, model, disabled) in [(1, "m2", false), (3, "m3", true)] {
        if disabled {
            provider_op(
                &app,
                &sc,
                "/api/v1/instance/providers/hdrprov/retire",
                json!({"operation_id": Uuid::new_v4(), "expected_revision": 2}),
                StatusCode::OK,
            )
            .await;
        }
        let mut edit = upsert_req("hdrprov", revision, model, disabled);
        edit["preserve_headers"] = json!(true);
        let resp = provider_op(
            &app,
            &sc,
            "/api/v1/instance/providers",
            edit,
            StatusCode::OK,
        )
        .await;
        let body = json_body(resp).await;
        assert_eq!(body["provider"]["header_names"], json!(["X-Custom"]));
        assert!(!body.to_string().contains(HEADER_VALUE));
        if disabled {
            assert_eq!(body["provider"]["status"], "disabled");
            assert_eq!(body["provider"]["is_default"], false);
        }
        let stored = rt
            .store
            .get_latest_shared_provider("hdrprov")
            .unwrap()
            .unwrap();
        assert_eq!(stored.revision, revision + 1);
        let spec: ProviderDraftSpec = serde_json::from_str(&stored.config_json).unwrap();
        assert!(
            spec.headers
                .get("X-Custom")
                .is_some_and(|v| v == HEADER_VALUE)
        );
    }

    let receipts = json_body(get_req(&app, "/api/v1/instance/receipts", Some(&sc)).await).await;
    let actions: Vec<&str> = receipts["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["action"].as_str().unwrap())
        .collect();
    for expected in [
        "provider.upsert",
        "provider.retire",
        "provider.restore",
        "provider.set_default",
    ] {
        assert!(
            actions.contains(&expected),
            "missing receipt action {expected}"
        );
    }

    rt.close().await.unwrap();
    drop(app);
    drop(rt);
    let rt2 = ManagedRuntime::start(make_launch(&work, &data, &public))
        .await
        .unwrap();
    assert!(rt2.live_providers.read().unwrap().is_some());
    rt2.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn default_switch_advances_both_revisions_protects_stale_editor_and_characterizes_dotted_id()
{
    let (work, data, public) = (
        TempDir::new().unwrap(),
        TempDir::new().unwrap(),
        TempDir::new().unwrap(),
    );
    seed_web_entry(public.path());
    let rt = ManagedRuntime::start(make_launch(&work, &data, &public))
        .await
        .unwrap();
    let app = managed_router(rt.clone());

    // Claim local admin, probe SQLite, configure dotted provider ID `team.prod` in setup.
    let claim = provider_op(&app, "", "/api/v1/setup/identity/local", json!({"operation_id": Uuid::new_v4(), "username": "admin", "password": "admin-password-123"}), StatusCode::OK).await;
    let sc = cookie_value(&claim, "microcrab_session").unwrap();
    let rev1 = json_body(
        provider_op(
            &app,
            &sc,
            "/api/v1/setup/storage/test",
            json!({"expected_draft_revision": 1, "backend": "sqlite"}),
            StatusCode::OK,
        )
        .await,
    )
    .await["draft_revision"]
        .as_i64()
        .unwrap();
    let rev2 = json_body(provider_op(&app, &sc, "/api/v1/setup/provider/test", json!({
        "expected_draft_revision": rev1, "mode": "configured",
        "provider": { "provider_id": "team.prod", "protocol": "openai-compatible", "auth": "bearer", "endpoint": CHAT_EP, "model": "m-dotted", "max_request_bytes": 123456 },
        "api_key": "sk-dotted-secret",
    }), StatusCode::OK).await).await["draft_revision"].as_i64().unwrap();
    provider_op(
        &app,
        &sc,
        "/api/v1/setup/apply",
        json!({"operation_id": Uuid::new_v4(), "expected_draft_revision": rev2}),
        StatusCode::OK,
    )
    .await;

    let list =
        async || json_body(get_req(&app, "/api/v1/instance/providers", Some(&sc)).await).await;
    fn find<'a>(catalog: &'a Value, id: &str) -> &'a Value {
        catalog["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["provider_id"] == id)
            .unwrap()
    }
    fn check_row(catalog: &Value, id: &str, revision: i64, default: bool) {
        let row = find(catalog, id);
        assert_eq!(row["revision"], revision, "{id}");
        assert_eq!(row["is_default"], default, "{id}");
    }
    fn check_dotted(catalog: &Value, revision: i64, default: bool) {
        check_row(catalog, "team.prod", revision, default);
        let row = find(catalog, "team.prod");
        assert_eq!(row["max_request_bytes"], 123456);
        assert_eq!(row["has_api_key"], true);
    }

    // Finding 4 characterization: dotted ID visible in list, rejected on console default/edit.
    check_dotted(&list().await, 1, true);
    let d_def = provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers/team.prod/default",
        json!({"operation_id": Uuid::new_v4(), "expected_revision": 1}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(
        json_body(d_def).await["error"]["code"],
        "invalid_provider_id"
    );
    let d_edit = provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers",
        with_key(
            upsert_req("team.prod", 1, "m-dotted-2", true),
            "unchanged",
            None,
        ),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(
        json_body(d_edit).await["error"]["code"],
        "invalid_provider_id"
    );

    // Non-Google google_function_response_media=true fails 422 on both /test and upsert.
    let mut bad_media = provider_spec("m-bad-media");
    bad_media["google_function_response_media"] = json!(true);
    provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers/test",
        json!({ "provider_id": "bad-media", "spec": bad_media, "api_key_mode": "remove" }),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers",
        with_spec(upsert_req("bad-media", 0, "m-bad-media", false), bad_media),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;

    for (id, model) in [("team-prod", "m-b"), ("other-c", "m-c")] {
        provider_op(
            &app,
            &sc,
            "/api/v1/instance/providers",
            upsert_req(id, 0, model, false),
            StatusCode::OK,
        )
        .await;
    }

    // Switch default team.prod -> team-prod + exact replay yields +1 receipt and preserves other-c.
    let receipt_count = async || {
        let r = get_req(&app, "/api/v1/instance/receipts?limit=100", Some(&sc)).await;
        json_body(r).await["items"].as_array().unwrap().len()
    };
    let count_before = receipt_count().await;
    let switch_op = Uuid::new_v4();
    for _ in 0..2 {
        provider_op(
            &app,
            &sc,
            "/api/v1/instance/providers/team-prod/default",
            json!({"operation_id": switch_op, "expected_revision": 1}),
            StatusCode::OK,
        )
        .await;
    }
    assert_eq!(receipt_count().await, count_before + 1);
    let items1 = list().await;
    check_dotted(&items1, 2, false);
    check_row(&items1, "team-prod", 2, true);
    check_row(&items1, "other-c", 1, false);

    // Set explicit personal model_selection on unrelated valid provider `other-c`.
    let sel_json = json!({ "provider_id": "other-c", "model": "m-c", "variant": null });
    let set_sel = put_json(
        &app,
        "/api/v1/settings",
        ORIGIN,
        Some(&sc),
        json!({ "expected_revision": 0, "overrides": { "model_selection": sel_json } }),
    )
    .await;
    assert_eq!(set_sel.status(), StatusCode::OK);
    let check_personal_sel = async || {
        let s = json_body(get_req(&app, "/api/v1/settings", Some(&sc)).await).await;
        assert_eq!(s["overrides"]["model_selection"], sel_json);
        assert_eq!(s["effective"]["model_selection"], sel_json);
    };
    check_personal_sel().await;

    // Create prov-a non-default and capture two separate editor snapshots before promotion.
    provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers",
        upsert_req("prov-a", 0, "m-a", false),
        StatusCode::OK,
    )
    .await;
    let editor_1 = list().await;
    let editor_2 = list().await;
    let e1_team_rev = find(&editor_1, "team-prod")["revision"].as_i64().unwrap();
    let e2_pa_rev = find(&editor_2, "prov-a")["revision"].as_i64().unwrap();
    assert_eq!((e1_team_rev, e2_pa_rev), (2, 1));

    // Fixture-local SQLite trigger fires AFTER demote_other_default_provider_in_tx inserts team-prod rev 3.
    let db_path = data.path().join("instance.sqlite");
    let roll_op = Uuid::new_v4();
    let roll_hex: String = roll_op
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect();
    let receipts_pre_roll = receipt_count().await;
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(&format!(
            "CREATE TRIGGER test_abort_promotion_after_demotion
             BEFORE INSERT ON shared_providers
             WHEN NEW.provider_id = 'prov-a'
              AND NEW.status = 'active'
              AND NEW.is_default = 1
              AND NEW.operation_id = X'{roll_hex}'
              AND EXISTS (
                  SELECT 1 FROM shared_providers
                  WHERE provider_id = 'team-prod'
                    AND status = 'active'
                    AND is_default = 0
                    AND revision = 3
                    AND operation_id = X'{roll_hex}'
              )
             BEGIN
                 SELECT RAISE(ABORT, 'test_abort_after_demotion');
             END;"
        ))
        .unwrap();
    }
    let mut roll_req = upsert_req("prov-a", e2_pa_rev, "m-a-roll", true);
    roll_req["operation_id"] = json!(roll_op);
    let failed_prom = provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers",
        roll_req,
        StatusCode::INTERNAL_SERVER_ERROR,
    )
    .await;
    let failed_body = json_body(failed_prom).await;
    assert_eq!(failed_body["error"]["code"], "sqlite_failure");
    assert!(
        failed_body["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("ConstraintViolation (1811)"),
        "expected trigger abort after demotion, got: {failed_body}"
    );

    // Verify complete transaction rollback across rows, live default, receipts, and personal selection.
    let after_roll = list().await;
    check_row(&after_roll, "team-prod", 2, true);
    check_row(&after_roll, "prov-a", 1, false);
    check_row(&after_roll, "other-c", 1, false);
    assert_eq!(
        rt.application()
            .unwrap()
            .manager
            .config
            .default_provider_and_model(),
        Some(("team-prod".into(), "m-b".into()))
    );
    assert_eq!(receipt_count().await, receipts_pre_roll);
    check_personal_sel().await;

    // Remove fixture trigger, then execute intentional promotion, stale editor save, self-edit, and create-as-default.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("DROP TRIGGER test_abort_promotion_after_demotion;")
            .unwrap();
    }
    provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers",
        upsert_req("prov-a", e2_pa_rev, "m-a-ok", true),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        rt.application()
            .unwrap()
            .manager
            .config
            .default_provider_and_model(),
        Some(("prov-a".into(), "m-a-ok".into()))
    );
    check_personal_sel().await;
    let stale = provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers",
        upsert_req("team-prod", e1_team_rev, "m-b-stale", true),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(
        json_body(stale).await["error"]["code"],
        "stale_provider_revision"
    );
    check_personal_sel().await;
    let self_edit = json_body(
        provider_op(
            &app,
            &sc,
            "/api/v1/instance/providers",
            upsert_req("prov-a", 2, "m-a-2", true),
            StatusCode::OK,
        )
        .await,
    )
    .await;
    assert_eq!(
        (
            &self_edit["provider"]["revision"],
            &self_edit["provider"]["is_default"]
        ),
        (&json!(3), &json!(true))
    );

    provider_op(
        &app,
        &sc,
        "/api/v1/instance/providers",
        upsert_req("prov-b", 0, "m-b2", true),
        StatusCode::OK,
    )
    .await;
    let final_items = list().await;
    let defaults: Vec<&str> = final_items["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["is_default"] == true)
        .map(|p| p["provider_id"].as_str().unwrap())
        .collect();
    assert_eq!(defaults, vec!["prov-b"]);
    check_row(&final_items, "prov-b", 1, true);
    check_row(&final_items, "prov-a", 4, false);
    check_row(&final_items, "team-prod", 3, false);
    check_personal_sel().await;

    rt.close().await.unwrap();
}
