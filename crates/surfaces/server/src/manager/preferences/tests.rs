use super::*;
use serde_json::{Value, json};

fn update(value: Value) -> PreferencesUpdate {
    PreferencesUpdate::parse(&serde_json::to_vec(&value).unwrap()).unwrap()
}

async fn storage_contract(storage: &dyn Configuration) {
    let operation = Uuid::new_v4();
    let mut input = json!({
        "expected_revision": 0,
        "operation_id": operation,
        "dashboard_default_range": "30d",
        "low_cache_hit_warn_pct": 25,
        "relay_default_selection": {"provider_id":"user:personal", "model":"exact"},
        "default_conversation_flavor": "browser_sandbox",
        "theme": "dark",
        "locale": "zh-CN"
    });
    assert_eq!(
        serde_json::to_value(load(storage, "one").await.unwrap()).unwrap(),
        json!({
            "revision":0, "last_operation_id":null, "dashboard_default_range":"7d",
            "low_cache_hit_warn_pct":null, "relay_default_selection":null,
            "default_conversation_flavor":null, "theme":null, "locale":null
        })
    );
    assert!(matches!(
        save(storage, None, "one", update(input.clone()), &[]).await,
        Err(PreferencesError::Invalid(_))
    ));
    let models = [ModelSelection {
        provider_id: "user:personal".into(),
        model: "exact".into(),
        variant: None,
    }];
    let (a, b) = tokio::join!(
        save(storage, None, "one", update(input.clone()), &models),
        save(storage, None, "one", update(input.clone()), &models)
    );
    assert!(matches!(
        (&a, &b),
        (Ok(_), Err(PreferencesError::Conflict)) | (Err(PreferencesError::Conflict), Ok(_))
    ));
    let current = load(storage, "one").await.unwrap();
    assert_eq!(current.revision, 1);
    assert_eq!(current.last_operation_id, Some(operation));
    assert_eq!(current.values.low_cache_hit_warn_pct, Some(25));
    assert_eq!(
        current.values.default_conversation_flavor,
        Some(ConversationFlavor::BrowserSandbox)
    );
    assert_eq!(current.values.theme, Some(ThemePreference::Dark));
    assert_eq!(current.values.locale, Some(LocalePreference::ZhCn));
    assert_eq!(load(storage, "two").await.unwrap().revision, 0);
    input["expected_revision"] = json!(1);
    input["low_cache_hit_warn_pct"] = json!(100);
    assert!(matches!(
        save(storage, None, "one", update(input.clone()), &models).await,
        Err(PreferencesError::Invalid(_))
    ));
    input["low_cache_hit_warn_pct"] = Value::Null;
    let retired = save(storage, None, "one", update(input.clone()), &[])
        .await
        .unwrap();
    assert_eq!(
        retired.values.relay_default_selection,
        Some(models[0].clone())
    );
    input["expected_revision"] = json!(2);
    input["relay_default_selection"] = Value::Null;
    let cleared = save(storage, None, "one", update(input), &[])
        .await
        .unwrap();
    assert_eq!(cleared.revision, 3);
    assert!(cleared.values.relay_default_selection.is_none());
}

#[test]
fn wire_validates_synced_fields_and_rejects_unknown_keys() {
    let valid = json!({
        "expected_revision":0,
        "dashboard_default_range":"7d",
        "low_cache_hit_warn_pct":null,
        "relay_default_selection":null,
        "default_conversation_flavor":"browser_sandbox",
        "theme":"system",
        "locale":"en"
    });
    assert!(PreferencesUpdate::parse(&serde_json::to_vec(&valid).unwrap()).is_ok());

    let mut bad_flavor = valid.clone();
    bad_flavor["default_conversation_flavor"] = json!("chat_only");
    assert!(PreferencesUpdate::parse(&serde_json::to_vec(&bad_flavor).unwrap()).is_err());

    let mut bad_theme = valid.clone();
    bad_theme["theme"] = json!("neon");
    assert!(PreferencesUpdate::parse(&serde_json::to_vec(&bad_theme).unwrap()).is_err());

    let mut bad_extra = valid.clone();
    bad_extra["extra_field"] = json!(1);
    assert!(PreferencesUpdate::parse(&serde_json::to_vec(&bad_extra).unwrap()).is_err());
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn file_preferences_owner_cas_survives_restart() {
    let root = tempfile::tempdir().unwrap();
    let app =
        crate::storage::app::AppStorage::open_file(root.path(), "prefs-file", 1024 * 1024).unwrap();
    let storage = crate::storage::orchestrator::configuration::AppConfiguration::new(app);
    storage_contract(&storage).await;
    storage.close().await.unwrap();
    let app2 =
        crate::storage::app::AppStorage::open_file(root.path(), "prefs-file", 1024 * 1024).unwrap();
    let reopened = crate::storage::orchestrator::configuration::AppConfiguration::new(app2);
    assert_eq!(load(&reopened, "one").await.unwrap().revision, 3);
    // Stored retired "chat_only" preference remains inert on read without schema failure.
    reopened
        .compare_exchange(
            "legacy",
            KIND,
            TARGET,
            0,
            Some(json!({
                "values": {
                    "dashboard_default_range": "7d",
                    "low_cache_hit_warn_pct": null,
                    "relay_default_selection": null,
                    "default_conversation_flavor": "chat_only",
                    "theme": "light",
                    "locale": "en"
                },
                "operation_id": null
            })),
        )
        .await
        .unwrap();
    let legacy = load(&reopened, "legacy").await.unwrap();
    assert_eq!(legacy.values.default_conversation_flavor, None);
    assert_eq!(legacy.values.theme, Some(ThemePreference::Light));
    reopened.close().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn sqlite_preferences_owner_cas_survives_restart() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("preferences.sqlite");
    let app =
        crate::storage::app::AppStorage::open_sqlite(&path, "prefs-sqlite", 1024 * 1024).unwrap();
    let storage = crate::storage::orchestrator::configuration::AppConfiguration::new(app);
    storage_contract(&storage).await;
    storage.close().await.unwrap();
    let app2 =
        crate::storage::app::AppStorage::open_sqlite(&path, "prefs-sqlite", 1024 * 1024).unwrap();
    let reopened = crate::storage::orchestrator::configuration::AppConfiguration::new(app2);
    assert_eq!(load(&reopened, "one").await.unwrap().revision, 3);
    reopened.close().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn sqlite_preferences_stale_rev_with_op_maps_to_conflict() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("prefs_op_conflict.sqlite");
    let app = crate::storage::app::AppStorage::open_sqlite(&path, "prefs-op", 1024 * 1024).unwrap();
    let cfg = crate::storage::orchestrator::configuration::AppConfiguration::new(app.clone());
    let op1 = Uuid::new_v4();
    let first = json!({
        "expected_revision": 0,
        "operation_id": op1,
        "dashboard_default_range": "30d",
        "low_cache_hit_warn_pct": 25,
        "relay_default_selection": null,
        "default_conversation_flavor": null,
        "theme": "dark",
        "locale": "zh-CN"
    });
    let saved = save(&cfg, Some(&app), "one", update(first.clone()), &[])
        .await
        .unwrap();
    assert_eq!(saved.revision, 1);
    // Exact replay converges to original revision 1.
    let replayed = save(&cfg, Some(&app), "one", update(first), &[])
        .await
        .unwrap();
    assert_eq!(replayed.revision, 1);
    // Fresh op_id with stale expected_revision MUST map to Conflict (HTTP 409), not Mutation (HTTP 500).
    let stale = json!({
        "expected_revision": 0,
        "operation_id": Uuid::new_v4(),
        "dashboard_default_range": "7d",
        "low_cache_hit_warn_pct": null,
        "relay_default_selection": null,
        "default_conversation_flavor": null,
        "theme": "light",
        "locale": "en"
    });
    assert!(matches!(
        save(&cfg, Some(&app), "one", update(stale), &[]).await,
        Err(PreferencesError::Conflict)
    ));
    app.drain().await.unwrap();
}
