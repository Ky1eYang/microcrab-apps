//! Audit inspection must not activate a Session or mutate legacy metadata.
#![cfg(feature = "storage-file")]
use super::*;
use crate::{config::Config, manager::Manager};
use microcrab_creator::audit::{AuditStatus, EffectiveRequest, Recorder, RecorderOptions};
use crate::storage::domain::SessionRecord;
use serde_json::json;

async fn fixture(root: &std::path::Path) -> Arc<Manager> {
    let mut config: Config = serde_json::from_value(json!({
        "data_dir":root.join(".data"), "storage":"file", "auto_rename":false,
        "provider":{"endpoint":"http://127.0.0.1:1/v1/chat/completions","model":"test"},
        "auth":{"issuer":"http://127.0.0.1:9900","authorization_endpoint":"http://127.0.0.1:9900/authorize","token_endpoint":"http://127.0.0.1:9900/token","jwks_uri":"http://127.0.0.1:9900/jwks","client_id":"test","redirect_uri":"http://127.0.0.1:4096/api/auth/callback","allowed_origins":["http://127.0.0.1:4096"],"jwt_secret":"test-key-at-least-thirty-two-characters"}
    })).unwrap();
    config.resolve(root).unwrap();
    crate::project::seed_test_projects(
        &config.data_dir,
        json!([
            {"id":"project","name":"Project","root":root,"owners":["owner"]}
        ]),
    );
    Manager::new(config).await.unwrap()
}
fn selector() -> Request {
    Request {
        child_session_id: None,
        internal_assistants: false,
        selector: AuditQuery {
            epoch: 0,
            turn: Some(1),
            round: Some(1),
            request_hash: None,
            history_head: None,
            subagent: None,
            call_id: None,
            tool_call_id: None,
        },
    }
}
#[tokio::test]
async fn closed_audit_is_owner_isolated_without_host_activation_or_metadata_migration() {
    let root = tempfile::tempdir().unwrap();
    let manager = fixture(root.path()).await;
    let id = "closed-audit";
    let record = SessionRecord {
        version: crate::storage::domain::RECORD_VERSION,
        id: id.into(),
        owner: "owner".into(),
        project_id: Some("project".into()),
        project_root: root.path().to_string_lossy().into_owned(),
        title: "Closed".into(),
        agent: None,
        mode: None,
        model_selection: None,
        auto_compaction: None,
        prompt_config: None,
        pending_resolution: None,
        permissions: vec![],
        review: false,
        revision: 0,
        archived: false,
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    manager.directory.create(record).await.unwrap();
    let source = source_with_storage(&manager.storage, "owner", id, id);
    let mut recorder = Recorder::open(source.clone(), RecorderOptions::default()).await.unwrap();
    let identity = recorder
        .effective(EffectiveRequest {
            call_id: "request-1".into(),
            epoch: 0,
            turn: Some(1),
            round: Some(1),
            parent_request: None,
            history_head: None,
            subagent: None,
            request_body: "effective-only".into(),
        })
        .await
        .unwrap();
    let raw =
        ": exact retained comment \r\n\r\ndata: {\"content\":\"界\"}\r\n\r\ndata: [DONE]\r\n\r\n";
    recorder.publish(json!({"call_id":"request-1","event":"request_prepared","sent_request":"{\"messages\":[]}"})).await.unwrap();
    recorder.publish(json!({"call_id":"request-1","event":"round_completed","outcome":"accepted",
        "response":raw,"response_complete":true,"response_status":200,"response_content_type":"text/event-stream"})).await.unwrap();
    drop(recorder);
    let result = query(&manager, "owner", id, selector()).await.unwrap();
    assert_eq!(result.status, AuditStatus::Available);
    assert_eq!(result.attempts[0].request_hash, identity);
    let result = serde_json::to_value(result).unwrap();
    let attempt = &result["attempts"][0];
    assert_eq!(
        attempt["response_raw"].as_str().unwrap().as_bytes(),
        raw.as_bytes()
    );
    assert_eq!(attempt["response_complete"], true);
    assert_eq!(attempt["response_status"], 200);
    assert_eq!(attempt["response_content_type"], "text/event-stream");
    let mut internal = selector();
    internal.internal_assistants = true;
    let internal = query(&manager, "owner", id, internal).await.unwrap();
    assert!(internal.timeline.is_empty());
    assert!(manager.registry.lock().unwrap().is_empty());
    assert_eq!(
        query(&manager, "intruder", id, selector())
            .await
            .unwrap_err()
            .code,
        "not_found"
    );
    let child_id = "0123456789abcdef".to_owned();
    manager.storage.backend().ensure_child_session(microcrab_storage::ir::SessionScope {
        owner: "owner".into(),
        root_session: id.into(),
        session_id: child_id.clone(),
        parent_session: Some(id.into()),
        project_id: Some("project".into()),
    }, 1).await.unwrap();
    let child_source = source_with_storage(&manager.storage, "owner", id, &child_id);
    let mut child_recorder = Recorder::open(child_source, RecorderOptions::default()).await.unwrap();
    let child_identity = child_recorder
        .effective(EffectiveRequest {
            call_id: "child-request".into(),
            epoch: 0,
            turn: Some(1),
            round: Some(1),
            parent_request: None,
            history_head: None,
            subagent: None,
            request_body: "effective".into(),
        })
        .await
        .unwrap();
    let child_prefix = ": child only\r\n\r\ndata: {\"unclosed\":";
    child_recorder.publish(json!({"call_id":"child-request","event":"request_prepared","sent_request":"{\"messages\":[]}"})).await.unwrap();
    child_recorder.publish(json!({"call_id":"child-request","event":"round_completed","outcome":"cancelled",
        "response":child_prefix,"response_complete":false,"response_status":200,"response_content_type":"text/event-stream"})).await.unwrap();
    drop(child_recorder);
    let mut child = selector();
    child.child_session_id = Some(child_id.clone());
    let child_result = query(&manager, "owner", id, child).await.unwrap();
    assert_eq!(child_result.attempts[0].request_hash, child_identity);
    let child_result = serde_json::to_value(child_result).unwrap();
    let attempt = &child_result["attempts"][0];
    assert_eq!(
        attempt["response_raw"].as_str().unwrap().as_bytes(),
        child_prefix.as_bytes()
    );
    assert_eq!(attempt["response_complete"], false);
    assert!(attempt["response"].is_null());
    let mut forbidden = selector();
    forbidden.child_session_id = Some(child_id);
    assert_eq!(
        query(&manager, "intruder", id, forbidden)
            .await
            .unwrap_err()
            .code,
        "not_found"
    );
    let mut traversal = selector();
    traversal.child_session_id = Some("../other".into());
    assert_eq!(
        query(&manager, "owner", id, traversal)
            .await
            .unwrap_err()
            .code,
        "invalid_params"
    );
    assert!(manager.registry.lock().unwrap().is_empty());
    let retained = manager.directory.get("owner", id).await.unwrap().unwrap();
    assert!(retained.model_selection.is_none());
    assert_eq!(retained.revision, 0);
    manager.close().await.unwrap();
}

#[tokio::test]
async fn internal_helpers_follow_verified_intermediate_checkpoints_and_selected_rollback() {
    use microcrab_session::{Limits, Recover, SessionState, context::Context};
    use microcrab_storage::history::{
        CreatorEnvelope, RestoreTarget, Travel,
    };
    fn checkpoint(label: &str, request_head: Option<String>) -> CreatorEnvelope {
        let limits = Limits::default();
        let context = Context::new(label.into(), vec![], limits.max_context_bytes).unwrap();
        CreatorEnvelope {
            session_id: "intermediate-audit".into(),
            request_head,
            model_selection: None,
            route_witness: None,
            navigation_boundary: None,
            recover: Recover {
                state: SessionState::new(limits),
                context: context.snapshot().unwrap(),
                continuation: None,
                workspace: None,
                cache_report: None,
                prompt_config: None,
                agent: None,
            },
        }
    }
    async fn effective(
        recorder: &mut Recorder,
        call: &str,
        head: &str,
        parent: Option<String>,
        helper: bool,
    ) -> String {
        recorder
            .effective(EffectiveRequest {
                call_id: call.into(),
                epoch: 0,
                turn: Some(1),
                round: Some(1),
                parent_request: parent,
                history_head: Some(head.into()),
                subagent: helper.then(|| "action_review".into()),
                request_body: "{}".into(),
            })
            .await
            .unwrap()
    }
    async fn stage(recorder: &mut Recorder, call: &str, head: &str) {
        recorder
            .publish(json!({"event":"tool_call","epoch":0,"turn_id":1,"round":1,
            "tool_call_id":call,"history_head":head,"started_at_unix_ms":10,
            "payload":{"name":"lookup"}}))
            .await
            .unwrap();
    }
    let root = tempfile::tempdir().unwrap();
    let manager = fixture(root.path()).await;
    let id = "intermediate-audit";
    manager
        .directory
        .create(SessionRecord {
            version: crate::storage::domain::RECORD_VERSION,
            id: id.into(),
            owner: "owner".into(),
            project_id: Some("project".into()),
            project_root: root.path().to_string_lossy().into_owned(),
            title: "Audit".into(),
            agent: None,
            mode: None,
            model_selection: None,
            auto_compaction: None,
            prompt_config: None,
            pending_resolution: None,
            permissions: vec![],
            review: false,
            revision: 0,
            archived: false,
            created_at_ms: 1,
            updated_at_ms: 1,
        })
        .await
        .unwrap();
    let source = source_with_storage(&manager.storage, "owner", id, id);
    let journal = microcrab_storage::history::RuntimeJournalBackend::new(
        manager.storage.runtime_port(),
        "owner",
        id,
    );
    let a = journal
        .commit(None, checkpoint("root", None))
        .await
        .unwrap();
    let mut recorder = Recorder::open(source.clone(), RecorderOptions::default()).await.unwrap();
    let first = effective(&mut recorder, "main-first", &a.checkpoint_id, None, false).await;
    let b = journal
        .commit(
            Some(a.clone()),
            checkpoint("intermediate", Some(first.clone())),
        )
        .await
        .unwrap();
    let retained = effective(
        &mut recorder,
        "review-intermediate",
        &b.checkpoint_id,
        None,
        true,
    )
    .await;
    recorder
        .publish(
            json!({"call_id":"review-intermediate","event":"round_completed",
        "outcome":"accepted","response":{"content":"Allow","tool_calls":[]}}),
        )
        .await
        .unwrap();
    stage(&mut recorder, "intermediate-tool", &b.checkpoint_id).await;
    let c = journal
        .commit(Some(b.clone()), checkpoint("next", Some(first.clone())))
        .await
        .unwrap();
    let second = effective(
        &mut recorder,
        "main-second",
        &c.checkpoint_id,
        Some(first.clone()),
        false,
    )
    .await;
    let later = effective(&mut recorder, "review-later", &c.checkpoint_id, None, true).await;
    let d = journal
        .commit(Some(c), checkpoint("selected", Some(second.clone())))
        .await
        .unwrap();
    let returned_to_a = journal
        .move_head(
            d.clone(),
            a.clone(),
            Travel::To {
                checkpoint_id: a.checkpoint_id.clone(),
            },
        )
        .await
        .unwrap();
    let sibling = journal
        .commit(Some(returned_to_a), checkpoint("sibling", Some(first.clone())))
        .await
        .unwrap();
    effective(
        &mut recorder,
        "main-sibling",
        &sibling.checkpoint_id,
        Some(first.clone()),
        false,
    )
    .await;
    let excluded = effective(
        &mut recorder,
        "review-sibling",
        &sibling.checkpoint_id,
        None,
        true,
    )
    .await;
    stage(&mut recorder, "sibling-tool", &sibling.checkpoint_id).await;
    let restored_d = journal
        .move_head(
            sibling,
            d.clone(),
            Travel::To {
                checkpoint_id: d.checkpoint_id.clone(),
            },
        )
        .await
        .unwrap();
    // The writer remains open: inspection must neither contend for it nor publish HEAD.
    let audit_before = source.read_events_page(0, 1024).await.unwrap().unwrap_or_default();
    assert_eq!(restored_d.checkpoint_id, d.checkpoint_id);
    let manifest_before = journal.restore(RestoreTarget::Head).await.unwrap().cursor;
    assert_eq!(manifest_before, restored_d);
    let mut internal = selector();
    internal.internal_assistants = true;
    let selected = query(&manager, "owner", id, internal).await.unwrap();
    assert_eq!(
        selected
            .attempts
            .iter()
            .map(|a| a.request_hash.as_str())
            .collect::<Vec<_>>(),
        vec![retained.as_str(), later.as_str()]
    );
    assert!(!selected.attempts.iter().any(|a| a.request_hash == excluded));
    assert_eq!(
        selected.attempts[0].response.as_ref().unwrap()["content"],
        "Allow"
    );
    assert_eq!(selected.stages.len(), 1);
    assert_eq!(
        selected.stages[0].tool_call_id.as_deref(),
        Some("intermediate-tool")
    );
    assert_eq!(
        journal.restore(RestoreTarget::Head).await.unwrap().cursor,
        manifest_before
    );
    journal
        .move_head(
            restored_d,
            b.clone(),
            Travel::To {
                checkpoint_id: b.checkpoint_id.clone(),
            },
        )
        .await
        .unwrap();
    let mut internal = selector();
    internal.internal_assistants = true;
    let rolled_back = query(&manager, "owner", id, internal).await.unwrap();
    assert_eq!(
        rolled_back
            .attempts
            .iter()
            .map(|a| a.request_hash.as_str())
            .collect::<Vec<_>>(),
        vec![retained.as_str()]
    );
    assert_eq!(rolled_back.stages.len(), 1);
    assert_eq!(source.read_events_page(0, 1024).await.unwrap().unwrap_or_default(), audit_before);
    assert!(manager.registry.lock().unwrap().is_empty());
    assert!(
        microcrab_storage::inspect_request_heads(
            manager.storage.runtime_port(),
            "foreign-owner",
            "foreign-session",
            &b.checkpoint_id
        )
        .await
        .is_err(),
        "a missing scoped head cannot prove an empty ancestry"
    );
    // Corrupting a retained parent must reject the query, never yield a partial branch.
    use microcrab_storage::ir::{Digest32, OwnerScope};
    let parent = manager.storage.backend().get_node(
        &OwnerScope::new("owner").unwrap(), id, Digest32::from_hex(&a.checkpoint_id).unwrap(),
    ).await.unwrap().unwrap();
    let parent_path = manager.config.data_dir.join("storage").join("contents")
        .join(Digest32::of_bytes(b"owner").to_hex())
        .join(Digest32::of_bytes(id.as_bytes()).to_hex())
        .join(parent.payload.to_hex());
    let parent_bytes = std::fs::read(&parent_path).unwrap();
    std::fs::write(&parent_path, b"{}").unwrap();
    let mut internal = selector();
    internal.internal_assistants = true;
    assert_eq!(
        query(&manager, "owner", id, internal)
            .await
            .unwrap_err()
            .code,
        "audit_unavailable"
    );
    std::fs::write(&parent_path, parent_bytes).unwrap();
    journal.close().await.unwrap();
    manager.close().await.unwrap();
}
