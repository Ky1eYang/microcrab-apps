use super::*;

fn session() -> SessionRecord {
    SessionRecord {
        version: RECORD_VERSION,
        id: "session-1".into(),
        owner: "owner-1".into(),
        title: "initial".into(),
        project_id: Some("project-1".into()),
        project_root: "workspace".into(),
        agent: Some("coding".into()),
        mode: Some("plan".into()),
        model_selection: None,
        auto_compaction: None,
        prompt_config: None,
        pending_resolution: None,
        permissions: vec![],
        review: true,
        revision: 0,
        archived: false,
        created_at_ms: 1,
        updated_at_ms: 1,
    }
}

#[test]
fn legacy_permission_diagnostic_preserves_known_field_and_index_without_values() {
    for field in [
        "capability",
        "resource",
        "arguments",
        "operation_arguments",
        "conditions",
    ] {
        let mut value = serde_json::to_value(session()).unwrap();
        value["permissions"] = serde_json::json!([{"action": "allow"}]);
        value["permissions"][0][field] = serde_json::json!("private-policy-value");
        let error = decode_session(&serde_json::to_vec(&value).unwrap()).unwrap_err();
        let reason = error.diagnostic_reason();
        assert!(
            reason.contains("session.permissions rule index 0"),
            "{reason}"
        );
        assert!(reason.contains(field), "{reason}");
        assert!(!reason.contains("private-policy-value"), "{reason}");
    }
}

#[test]
fn records_do_not_publish_an_initialization_policy() {
    let value = serde_json::to_value(session()).unwrap();
    assert!(value.get("initialization").is_none());
}

#[test]
fn legacy_record_accepts_missing_selection_and_rejects_invalid_identifiers() {
    let mut legacy = serde_json::to_value(session()).unwrap();
    legacy.as_object_mut().unwrap().remove("model_selection");
    let decoded: SessionRecord = serde_json::from_value(legacy).unwrap();
    assert_eq!(decoded.model_selection, None);
    decoded.validate().unwrap();
    let mut invalid = decoded;
    invalid.model_selection = Some(ModelSelection {
        provider_id: String::new(),
        model: "m".into(),
        variant: None,
    });
    assert!(invalid.validate().is_err());
    invalid.model_selection.as_mut().unwrap().provider_id = "p".into();
    invalid.model_selection.as_mut().unwrap().variant = Some(String::new());
    assert!(invalid.validate().is_err());
}

#[test]
fn projectless_identity_is_explicit_and_legacy_project_strings_stay_readable() {
    let original = session();
    let frozen = serde_json::to_vec(&original).unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(&frozen).unwrap();
    assert_eq!(value["project_id"], "project-1");
    let legacy: SessionRecord = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(legacy.project_id.as_deref(), Some("project-1"));
    value["project_id"] = serde_json::Value::Null;
    let mut projectless: SessionRecord = serde_json::from_value(value).unwrap();
    projectless.validate().unwrap();
    projectless.revision += 1;
    assert!(
        original
            .replacement("owner-1", original.revision, &projectless)
            .is_err()
    );
    projectless.project_id = Some(String::new());
    assert!(projectless.validate().is_err());
    assert_eq!(serde_json::to_vec(&original).unwrap(), frozen);
}

#[test]
fn unknown_review_model_in_session_record_is_rejected() {
    let original = session();
    for review_model_value in [
        serde_json::json!({"provider_id": "p", "model": "m"}),
        serde_json::Value::Null,
    ] {
        let mut raw = serde_json::to_value(&original).unwrap();
        raw["review_model"] = review_model_value;
        assert!(serde_json::from_value::<SessionRecord>(raw).is_err());
    }
}
