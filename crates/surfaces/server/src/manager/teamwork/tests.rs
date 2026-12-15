//! Manager-level Teamwork CRUD, CAS, host-project delete guard, and opt-in gate tests.
use super::*;
use crate::auth::Principal;
use crate::config::Config;
use crate::project::ProjectRecord;
use microcrab_auditor::{Auditor, VariableView};
use microcrab_protocol::{Response, Usage, application::Command};
use microcrab_generate_transport::Content;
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
    let mgr = Manager::with_client(config, Arc::new(IdleClient)).await.unwrap();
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
    assert!(state_view["teamwork"]["members"][0].get("agent_description").is_some());
    assert!(state_view["teamwork"]["members"][0].get("mode_description").is_some());
    assert!(state_view["teamwork"]["members"][0].get("session_status").is_none());

    // Delete teamwork revokes managed tw_* speaker but preserves member session/project
    let del = crud::delete_teamwork(&mgr, "owner", &created.id, true)
        .await
        .unwrap();
    assert_eq!(del["deleted"], true);
    assert!(mgr.directory.get("owner", &member_sid).await.unwrap().is_some());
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
        &mgr, "owner", &created.teamwork_session_id, &operation,
        teamwork_reply_source_identity("core-comux"), "Final reply payload".into(),
    ).await.unwrap();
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
            let msgs = match super::super::view::coherent_messages(
                &managed,
                &created.teamwork_session_id,
            )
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
            component: Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into()),
            agent: Some("orchestrator".into()),
            mode: None,
            model_selection: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "component_unavailable");

    mgr.close().await.unwrap();
    let _ = std::fs::remove_dir_all(root);
}
