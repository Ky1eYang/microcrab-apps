//! Manager-level Teamwork CRUD, CAS, host-project delete guard, and opt-in gate tests.
use super::*;
use crate::auth::Principal;
use crate::config::Config;
use crate::project::ProjectRecord;
use microcrab_auditor::{Auditor, VariableView};
use microcrab_generate_transport::Content;
use microcrab_protocol::{Response, Usage, application::Command};
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

struct IdleClient;

#[async_trait::async_trait]
impl microcrab_session::Client for IdleClient {
    async fn complete(
        &self,
        _: &Content,
        _: &dyn Auditor,
        _: &dyn VariableView,
        _: CancellationToken,
    ) -> Result<Response, microcrab_generate_transport::Error> {
        Ok(Response {
            provider_metadata: None,
            content: "ok".into(),
            tool_calls: vec![],
            usage: Usage::default(),
        })
    }
}

async fn setup_manager(storage: &str) -> (Arc<Manager>, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!("microcrab-tw-mgr-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let proj_b_dir = root.join("proj_b");
    std::fs::create_dir_all(&proj_b_dir).unwrap();
    let mut config: Config = serde_json::from_value(json!({
        "data_dir": root.join(".data"),
        "storage": storage,
        "provider": {
            "endpoint": "http://127.0.0.1:1/v1/chat/completions",
            "model": "test",
            "timeout_ms": 100
        },
        "auto_rename": false,
        "auth": {
            "issuer": "http://127.0.0.1:9900",
            "authorization_endpoint": "http://127.0.0.1:9900/authorize",
            "token_endpoint": "http://127.0.0.1:9900/token",
            "jwks_uri": "http://127.0.0.1:9900/jwks",
            "client_id": "test",
            "redirect_uri": "http://127.0.0.1:4096/api/auth/callback",
            "allowed_origins": ["http://127.0.0.1:4096"],
            "jwt_secret": "test-key-at-least-thirty-two-characters"
        }
    }))
    .unwrap();
    config.resolve(&root).unwrap();
    crate::project::seed_test_projects(
        &config.data_dir,
        json!([
            {"id": "proj_host", "name": "Host Proj", "root": root, "owners": ["owner"]},
            {"id": "proj_b", "name": "Member Proj B", "root": proj_b_dir, "owners": ["owner"]}
        ]),
    );
    let mgr = Manager::with_client(config, Arc::new(IdleClient))
        .await
        .unwrap();
    let _ = mgr
        .projects
        .create(
            "owner",
            ProjectRecord {
                id: "proj_host".into(),
                name: "Host Proj".into(),
                root: root.to_string_lossy().into_owned(),
                host_id: None,
                workspace_id: None,
                owners: vec!["owner".into()],
                created_at: 1,
                archived: false,
                provisional: false,
            },
        )
        .await;
    (mgr, root)
}

#[tokio::test]
async fn teamwork_crud_cas_opt_in_gate_and_host_delete_guard() {
    let (mgr, root) = setup_manager("sqlite").await;
    let owner = Principal::for_test("owner");

    // Create a member root session in proj_b
    let member_session: serde_json::Value = mgr
        .command(
            &owner,
            &serde_json::from_value::<Command>(json!({
                "v": 1,
                "type": "command",
                "request_id": uuid::Uuid::new_v4().to_string(),
                "method": "session.create",
                "params": {
                    "project_id": "proj_b",
                    "title": "Member B Session",
                    "operation_id": uuid::Uuid::new_v4().to_string()
                }
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let member_sid = member_session["id"].as_str().unwrap().to_owned();

    // Create Teamwork bound to proj_host
    let created = crud::create_teamwork(
        &mgr,
        "owner",
        crud::CreateTeamworkRequest {
            name: "Alpha Team".into(),
            description: "Cross-repo coordination".into(),
            host_project_id: "proj_host".into(),
            component: None,
            agent: None,
            mode: None,
            model_selection: None,
            operation_id: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(created.revision, 1);
    assert_eq!(created.host_project_id, "proj_host");

    // Attempting to delete host project while bound fails with teamwork_host_in_use
    let err = mgr
        .command(
            &owner,
            &serde_json::from_value::<Command>(json!({
                "v": 1,
                "type": "command",
                "request_id": uuid::Uuid::new_v4().to_string(),
                "method": "project.delete",
                "params": { "project_id": "proj_host" }
            }))
            .unwrap(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "teamwork_host_in_use");

    // Binding member_b without explicit external messaging opt-in fails with project_ids
    let err = crud::replace_teamwork_members(
        &mgr,
        "owner",
        &created.id,
        crud::ReplaceMembersRequest {
            expected_revision: 1,
            members: vec![crud::MemberInput {
                alias: "member_b".into(),
                project_id: "proj_b".into(),
                session_id: member_sid.clone(),
                role_summary: "Backend Orchestrator".into(),
                enabled: true,
            }],
            enable_project_external_messaging: vec![],
            operation_id: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "external_messaging_opt_in_required");
    assert_eq!(err.details.unwrap()["project_ids"], json!(["proj_b"]));

    // Explicit opt-in succeeds and provisions tw_* internal speaker
    let updated = crud::replace_teamwork_members(
        &mgr,
        "owner",
        &created.id,
        crud::ReplaceMembersRequest {
            expected_revision: 1,
            members: vec![crud::MemberInput {
                alias: "member_b".into(),
                project_id: "proj_b".into(),
                session_id: member_sid.clone(),
                role_summary: "Backend Orchestrator".into(),
                enabled: true,
            }],
            enable_project_external_messaging: vec!["proj_b".into()],
            operation_id: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(updated.revision, 2);
    assert_eq!(updated.members.len(), 1);
    assert!(updated.members[0].external_messaging_enabled);

    // Silent SessionState projection contains <teamwork> topology without waking the coordinator
    let slot = mgr
        .registry
        .lock()
        .unwrap()
        .get(&created.teamwork_session_id)
        .cloned()
        .unwrap();
    let coordinator_managed = slot.active.lock().await.clone().unwrap();
    assert!(!coordinator_managed.session.inbox_snapshot().active);
    let state_view = coordinator_managed.session.state_view().unwrap();
    assert_eq!(state_view["teamwork"]["id"], json!(created.id));
    assert_eq!(state_view["teamwork"]["revision"], json!(2));
    assert_eq!(
        state_view["teamwork"]["members"][0]["alias"],
        json!("member_b")
    );
    assert!(
        state_view["teamwork"]["members"][0]
            .get("agent_description")
            .is_some()
    );
    assert!(
        state_view["teamwork"]["members"][0]
            .get("mode_description")
            .is_some()
    );
    assert!(
        state_view["teamwork"]["members"][0]
            .get("session_status")
            .is_none()
    );

    // Delete teamwork revokes managed tw_* speaker but preserves member session/project
    let del = crud::delete_teamwork(&mgr, "owner", &created.id, true)
        .await
        .unwrap();
    assert_eq!(del["deleted"], true);
    assert!(del.get("replayed").is_none());
    assert!(
        mgr.effective_external_speakers("owner", &member_sid)
            .await
            .unwrap()
            .is_empty()
    );
    let missing = crud::delete_teamwork(&mgr, "owner", &created.id, true)
        .await
        .unwrap_err();
    assert_eq!(missing.code, "not_found");
    assert!(
        mgr.directory
            .get("owner", &member_sid)
            .await
            .unwrap()
            .is_some()
    );
    assert!(mgr.projects.find("proj_b").await.is_some());

    mgr.close().await.unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn teamwork_reply_wakeup_preserves_sourced_external_identity_and_status_tool_name() {
    let (mgr, root) = setup_manager("sqlite").await;
    let created = crud::create_teamwork(
        &mgr,
        "owner",
        crud::CreateTeamworkRequest {
            name: "Notify Team".into(),
            description: "Topology status & reply source".into(),
            host_project_id: "proj_host".into(),
            component: None,
            agent: None,
            mode: None,
            model_selection: None,
            operation_id: None,
        },
    )
    .await
    .unwrap();

    // Verify coordinator tool was renamed to teamwork_status
    assert!(tools::reserved("teamwork_status"));
    assert!(!tools::reserved("teamwork_list_members"));

    // Enqueue sourced teamwork update cleanly wakes/queues without creating active_external_dialogues
    let operation = uuid::Uuid::new_v4().to_string();
    let receipt = super::super::commands::enqueue_teamwork_update(
        &mgr,
        "owner",
        &created.teamwork_session_id,
        &operation,
        teamwork_reply_source_identity("core-comux"),
        "Final reply payload".into(),
    )
    .await
    .unwrap();
    assert_eq!(receipt["status"], "completed");
    assert_eq!(receipt["result"]["admitted"], true);
    let observed = super::super::commands::enqueue_teamwork_update(
        &mgr,
        "owner",
        &created.teamwork_session_id,
        &operation,
        teamwork_reply_source_identity("core-comux"),
        "Final reply payload".into(),
    )
    .await
    .unwrap();
    assert_eq!(observed, receipt);

    let slot = mgr
        .registry
        .lock()
        .unwrap()
        .get(&created.teamwork_session_id)
        .cloned()
        .unwrap();
    let managed = slot.active.lock().await.clone().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let msgs =
                match super::super::view::coherent_messages(&managed, &created.teamwork_session_id)
                    .await
                {
                    Ok(view) => view.display.messages,
                    Err(microcrab_session::Error::Busy) => {
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                        continue;
                    }
                    Err(other) => panic!("unexpected coherent_messages error: {other:?}"),
                };
            if msgs.iter().any(|m| {
                m["role"] == "user"
                    && m["source"]["external"]["identity"] == json!("teamwork_core-comux")
            }) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("sourced teamwork update carries external identity in canonical display");

    let state_view = managed.session.state_view().unwrap();
    assert!(state_view.get("active_external_dialogues").is_none());

    mgr.close().await.unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn teamwork_create_forwards_explicit_component_digest() {
    let (mgr, root) = setup_manager("sqlite").await;
    let err = crud::create_teamwork(
        &mgr,
        "owner",
        crud::CreateTeamworkRequest {
            name: "Pinned Team".into(),
            description: String::new(),
            host_project_id: "proj_host".into(),
            component: Some(
                "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
            ),
            agent: Some("orchestrator".into()),
            mode: None,
            model_selection: None,
            operation_id: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "component_unavailable");

    mgr.close().await.unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn teamwork_create_and_delete_with_op_id_uuid_replay_and_conflict() {
    let (mgr, root) = setup_manager("sqlite").await;
    let create_op = uuid::Uuid::new_v4().to_string();
    let mk_req = || crud::CreateTeamworkRequest {
        name: "Web OpId Team".into(),
        description: "P0-1 and P0-3 regression".into(),
        host_project_id: "proj_host".into(),
        component: None,
        agent: None,
        mode: None,
        model_selection: None,
        operation_id: Some(create_op.clone()),
    };
    // P0-1: Web caller supplies operation_id -> deterministic UUIDv5 passes commands::create UUID validation.
    let created = crud::create_teamwork(&mgr, "owner", mk_req())
        .await
        .expect("create_teamwork with operation_id must succeed");
    // Exact replay returns the same Teamwork & coordinator Session without creating a duplicate.
    let replayed = crud::create_teamwork(&mgr, "owner", mk_req())
        .await
        .expect("identical create_teamwork replay must succeed");
    assert_eq!(replayed.id, created.id);
    assert_eq!(replayed.teamwork_session_id, created.teamwork_session_id);

    // Changed binding on same create_op MUST conflict.
    let changed_err = crud::create_teamwork(
        &mgr,
        "owner",
        crud::CreateTeamworkRequest {
            name: "Different Name".into(),
            description: "P0-1 and P0-3 regression".into(),
            host_project_id: "proj_host".into(),
            component: None,
            agent: None,
            mode: None,
            model_selection: None,
            operation_id: Some(create_op),
        },
    )
    .await
    .expect_err("changed binding on create_teamwork operation_id must conflict");
    assert_eq!(changed_err.code, "conflict");

    // P0-3: delete_teamwork_with_op binds `delete_session` strictly.
    let del_op = uuid::Uuid::new_v4().to_string();
    let d1 = crud::delete_teamwork_with_op(&mgr, "owner", &created.id, false, Some(&del_op))
        .await
        .expect("delete_teamwork_with_op(delete_session=false) must succeed");
    assert_eq!(d1["deleted"], true);
    assert_eq!(d1["session_deleted"], false);
    assert!(
        mgr.directory
            .get("owner", &created.teamwork_session_id)
            .await
            .unwrap()
            .is_some()
    );

    // Replaying same del_op with delete_session=true MUST conflict (not lie session_deleted: true!).
    let del_conflict =
        crud::delete_teamwork_with_op(&mgr, "owner", &created.id, true, Some(&del_op))
            .await
            .expect_err("changing delete_session on same op_id must conflict");
    assert_eq!(del_conflict.code, "conflict");

    // Identical replay with delete_session=false succeeds idempotently.
    let d2 = crud::delete_teamwork_with_op(&mgr, "owner", &created.id, false, Some(&del_op))
        .await
        .expect("identical delete_teamwork_with_op replay must succeed");
    assert_eq!(d2["replayed"], true);
    assert_eq!(d2["session_deleted"], false);

    let unknown_op = uuid::Uuid::new_v4().to_string();
    let missing =
        crud::delete_teamwork_with_op(&mgr, "owner", &created.id, false, Some(&unknown_op))
            .await
            .unwrap_err();
    assert_eq!(missing.code, "not_found");

    // Simulate a crash after the membership and speaker commit, before coordinator cleanup.
    let member_sid = super::super::commands::create(
        &mgr,
        "owner",
        &Command {
            v: microcrab_protocol::application::VERSION,
            kind: microcrab_protocol::application::CommandKind::Command,
            request_id: uuid::Uuid::new_v4().to_string(),
            method: super::super::commands::SESSION_CREATE.into(),
            session_id: None,
            params: json!({
                "project_id": "proj_b",
                "operation_id": uuid::Uuid::new_v4().to_string(),
                "title": "Crash Resume Member"
            }),
        },
    )
    .await
    .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let created2 = crud::create_teamwork(
        &mgr,
        "owner",
        crud::CreateTeamworkRequest {
            name: "Crash Resume Team".into(),
            description: "P0-3 crash resume with member".into(),
            host_project_id: "proj_host".into(),
            component: None,
            agent: None,
            mode: None,
            model_selection: None,
            operation_id: Some(uuid::Uuid::new_v4().to_string()),
        },
    )
    .await
    .unwrap();
    let replace_op = uuid::Uuid::new_v4().to_string();
    let replacement = || crud::ReplaceMembersRequest {
        expected_revision: 1,
        members: vec![crud::MemberInput {
            alias: "member_b".into(),
            project_id: "proj_b".into(),
            session_id: member_sid.clone(),
            role_summary: "Member".into(),
            enabled: true,
        }],
        enable_project_external_messaging: vec!["proj_b".into()],
        operation_id: Some(replace_op.clone()),
    };
    let (first, duplicate) = tokio::join!(
        crud::replace_teamwork_members(&mgr, "owner", &created2.id, replacement()),
        crud::replace_teamwork_members(&mgr, "owner", &created2.id, replacement()),
    );
    assert_eq!(first.unwrap().revision, 2);
    assert_eq!(duplicate.unwrap().revision, 2);
    let speaker_revision = || async {
        mgr.configuration
            .get("owner", "external_speakers", "resources")
            .await
            .unwrap()
            .unwrap()
            .revision
    };
    let after_add = speaker_revision().await;
    crud::replace_teamwork_members(&mgr, "owner", &created2.id, replacement())
        .await
        .unwrap();
    assert_eq!(speaker_revision().await, after_add);
    let original = mgr
        .configuration
        .get("owner", "external_speakers", "resources")
        .await
        .unwrap()
        .unwrap();
    // Advance the configuration after the membership receipt. A later replay must observe
    // that receipt and leave the new configuration revision untouched.
    let advanced = mgr
        .configuration
        .compare_exchange(
            "owner",
            "external_speakers",
            "resources",
            after_add,
            original.value.clone(),
        )
        .await
        .unwrap();
    let after_advance = advanced.revision;
    assert_eq!(
        crud::replace_teamwork_members(&mgr, "owner", &created2.id, replacement())
            .await
            .unwrap()
            .revision,
        2
    );
    assert_eq!(speaker_revision().await, after_advance);
    let speaker_id = mgr
        .teamworks
        .get("owner", &created2.id)
        .await
        .unwrap()
        .unwrap()
        .members[0]
        .speaker_identity
        .clone();
    assert!(
        mgr.effective_external_speakers("owner", &member_sid)
            .await
            .unwrap()
            .iter()
            .any(|s| s.identity == speaker_id),
        "managed member speaker must exist before delete"
    );
    let gate = mgr.speaker_gate("owner").lock_owned().await;
    let removed = [(member_sid.clone(), speaker_id.clone())];
    let speakers = mgr
        .prepare_teamwork_speakers("owner", &[], &removed, &[])
        .await
        .unwrap()
        .unwrap();
    let delete = |expected_rev, speakers| {
        crate::storage::orchestrator::receipts::OwnerMutation::TeamworkDelete {
            team_id: created2.id.clone(),
            delete_session: true,
            expected_rev,
            speakers: Some(speakers),
        }
    };
    let scope = microcrab_storage::ir::OwnerScope::new("owner").unwrap();
    let mut stale = speakers.clone();
    stale.expected_rev = after_advance + 1;
    // Reject both CAS races. Neither the other record nor an operations receipt may leak.
    for mutation in [delete(1, speakers.clone()), delete(2, stale)] {
        let op = uuid::Uuid::new_v4().to_string();
        let binding = mutation.canonical_binding(&op, "owner").unwrap();
        let error = mgr
            .storage
            .backend()
            .execute_owner_mutation_with_op(binding, mutation, 950)
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            microcrab_storage::ir::StoreError::Conflict(_)
        ));
        assert_eq!(speaker_revision().await, after_advance);
        assert_eq!(
            mgr.teamworks
                .get("owner", &created2.id)
                .await
                .unwrap()
                .unwrap()
                .revision,
            2
        );
        assert!(
            mgr.storage
                .backend()
                .get_operation(&scope, &op)
                .await
                .unwrap()
                .is_none()
        );
    }
    let crash_op = uuid::Uuid::new_v4().to_string();
    let mut_del = delete(2, speakers);
    let bind = mut_del.canonical_binding(&crash_op, "owner").unwrap();
    let committed = mgr
        .storage
        .backend()
        .execute_owner_mutation_with_op(bind, mut_del, 1000)
        .await
        .unwrap();
    drop(gate);
    assert_eq!(
        committed.value.teamwork_cleanup_session(),
        Some(created2.teamwork_session_id.as_str())
    );
    assert!(
        mgr.teamworks
            .get("owner", &created2.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(speaker_revision().await, after_advance + 1);
    assert!(
        mgr.directory
            .get("owner", &created2.teamwork_session_id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        !mgr.effective_external_speakers("owner", &member_sid)
            .await
            .unwrap()
            .iter()
            .any(|s| s.identity == speaker_id)
    );
    let resumed = crud::delete_teamwork_with_op(&mgr, "owner", &created2.id, true, Some(&crash_op))
        .await
        .unwrap();
    let after_remove = speaker_revision().await;
    assert_eq!(after_remove, after_advance + 1);
    crud::delete_teamwork_with_op(&mgr, "owner", &created2.id, true, Some(&crash_op))
        .await
        .unwrap();
    assert_eq!(speaker_revision().await, after_remove);
    assert_eq!(resumed["replayed"], true);
    assert_eq!(resumed["session_deleted"], true);
    assert!(
        mgr.directory
            .get("owner", &created2.teamwork_session_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        !mgr.effective_external_speakers("owner", &member_sid)
            .await
            .unwrap()
            .iter()
            .any(|s| s.identity == speaker_id),
        "crash-recovery replay must preserve the committed speaker revocation"
    );

    // A later configuration can explicitly restore this identity. Replaying a superseded
    // membership or delete receipt must never publish a stale speaker edit over it.
    let restored = mgr
        .configuration
        .compare_exchange(
            "owner",
            "external_speakers",
            "resources",
            after_remove,
            original.value,
        )
        .await
        .unwrap();
    let stale_member = crud::replace_teamwork_members(&mgr, "owner", &created2.id, replacement())
        .await
        .unwrap_err();
    assert_eq!(stale_member.code, "not_found");
    crud::delete_teamwork_with_op(&mgr, "owner", &created2.id, true, Some(&crash_op))
        .await
        .unwrap();
    assert_eq!(speaker_revision().await, restored.revision);
    assert!(
        mgr.effective_external_speakers("owner", &member_sid)
            .await
            .unwrap()
            .iter()
            .any(|s| s.identity == speaker_id)
    );

    mgr.close().await.unwrap();
    let _ = std::fs::remove_dir_all(root);
}
