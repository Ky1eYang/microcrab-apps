//! Permission review toggle and retired review_model rejection contracts.
use super::*;
use serde_json::json;

async fn contract(storage: &str) {
    let model = Arc::new(Model {
        calls: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Semaphore::new(0),
    });
    let (manager, _root) = manager(model.clone(), storage).await;
    let created = commands::create(
        &manager,
        "owner",
        &command(
            "session.create",
            None,
            json!({"project_id":"project","operation_id":uuid::Uuid::new_v4().to_string()}),
        ),
    )
    .await
    .unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    let principal = crate::auth::Principal::for_test("owner");
    let get = || command("permission.get", Some(&id), json!({}));
    let initial = commands::execute(&manager, &principal, &get())
        .await
        .unwrap();
    assert_eq!(initial["config"]["review"], true);
    assert!(initial["config"].get("initialization").is_none());
    assert!(initial["config"].get("review_model").is_none());
    assert!(manager.record("owner", &id).await.unwrap().review);
    assert!(initial["tool_inventory"]["agent"].is_string());
    assert!(initial["tool_inventory"]["modes"].is_array());
    let managed = manager
        .active(manager.record("owner", &id).await.unwrap(), false)
        .await
        .unwrap();
    let context = serde_json::to_value(managed.session.context_snapshot().unwrap()).unwrap();
    let history = managed.journal.cursor().await;
    let overrides = json!([{"agent":"future-agent","mode":"plan","tool":{"kind":"glob","value":"read*"},"args":[{"pointer":"/path","matcher":{"kind":"glob","value":"docs/**"}}],"action":"ask"}]);

    // Retired review_model on permission.set is explicitly rejected with guidance to functional_decision.
    for retired_value in [
        json!({"provider_id":"default","model":"stub","variant":null}),
        Value::Null,
    ] {
        let err = commands::execute(
            &manager,
            &principal,
            &command(
                "permission.set",
                Some(&id),
                json!({"expected_revision":initial["revision"],"overrides":overrides,"review":true,"review_model":retired_value}),
            ),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, "invalid_request");
        assert!(
            err.message.contains("functional_decision"),
            "got: {}",
            err.message
        );
    }

    let saved = commands::execute(
        &manager,
        &principal,
        &command(
            "permission.set",
            Some(&id),
            json!({"expected_revision":initial["revision"],"overrides":overrides,"review":true}),
        ),
    )
    .await
    .unwrap();
    assert!(saved["config"].get("review_model").is_none());
    let stale = commands::execute(
        &manager,
        &principal,
        &command(
            "permission.set",
            Some(&id),
            json!({"expected_revision":initial["revision"],"overrides":overrides,"review":true}),
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(stale.code, "revision_conflict");
    assert_eq!(
        serde_json::to_value(managed.session.context_snapshot().unwrap()).unwrap(),
        context
    );
    assert_eq!(managed.journal.cursor().await, history);
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);

    let disabled = commands::execute(
        &manager,
        &principal,
        &command(
            "permission.set",
            Some(&id),
            json!({"expected_revision":saved["revision"],"overrides":overrides,"review":false}),
        ),
    )
    .await
    .unwrap();
    assert_eq!(disabled["config"]["review"], false);
    let config = manager.config.clone();
    manager.close().await.unwrap();
    drop(managed);
    drop(manager);
    let reopened = Manager::with_client(config, model.clone()).await.unwrap();
    let retained = commands::execute(&reopened, &principal, &get())
        .await
        .unwrap();
    assert_eq!(retained["config"]["review"], false);
    assert!(retained["config"].get("review_model").is_none());
    assert!(!reopened.record("owner", &id).await.unwrap().review);
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
    reopened.close().await.unwrap();
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn file_review_selection_is_validated_revision_guarded_and_restored() {
    contract("file").await;
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn sqlite_review_selection_is_validated_revision_guarded_and_restored() {
    contract("sqlite").await;
}
