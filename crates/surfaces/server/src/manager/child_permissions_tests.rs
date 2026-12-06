//! Live child permission inspection, revision-checked edits, grant revocation, and Return read-only tests.
use super::*;
use crate::{
    config::Config,
    manager::{
        Manager, SessionRuntimeEvent,
        commands::{self},
    },
};
use microcrab_protocol::application::Command;
use microcrab_session::{
    Journal, Limits, Recover, SessionState,
    context::Context,
    state::communication::CommunicationState,
};
use std::{path::Path, sync::Arc};

fn cmd(method: &str, session_id: Option<&str>, params: Value) -> Command {
    serde_json::from_value(json!({
        "v": 1,
        "type": "command",
        "request_id": uuid::Uuid::new_v4().to_string(),
        "method": method,
        "session_id": session_id,
        "params": params
    }))
    .unwrap()
}

async fn fixture(root: &Path) -> Arc<Manager> {
    let mut config: Config = serde_json::from_value(json!({
        "data_dir": root.join(".data"),
        "storage": "file",
        "auto_rename": false,
        "provider": {"endpoint": "http://127.0.0.1:1/v1/chat/completions", "model": "test"},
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
    config.resolve(root).unwrap();
    crate::project::seed_test_projects(
        &config.data_dir,
        json!([
            {"id": "proj", "name": "Project", "root": root, "owners": ["owner"]}
        ]),
    );
    Manager::with_host(config, Arc::new(crate::noop::NoopHost))
        .await
        .unwrap()
}

fn blank_recover(parent_id: &str, interaction: SessionInteraction) -> Recover {
    let limits = Limits::default();
    let context = Context::new("sys".into(), vec![], limits.max_context_bytes)
        .unwrap()
        .snapshot()
        .unwrap();
    let mut state = SessionState::new(limits);
    state.session_kind = Some(microcrab_session::SessionKind::Delegated);
    state.communication = Some(
        serde_json::from_value::<CommunicationState>(json!({
            "identity": {
                "agent_id": "agt_0123456789abcdef",
                "depth": 1,
                "interaction": interaction,
                "parent_session_id": parent_id,
                "parent_agent_id": "agt_fedcba9876543210",
                "lineage": uuid::Uuid::new_v4().to_string()
            }
        }))
        .unwrap(),
    );
    Recover {
        state,
        context,
        continuation: None,
        workspace: None,
        cache_report: None,
        prompt_config: None,
        agent: None,
    }
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn child_permissions_live_edit_grant_revocation_and_return_readonly() {
    let root = tempfile::tempdir().unwrap();
    let mgr = fixture(root.path()).await;
    let created = commands::create(
        &mgr,
        "owner",
        &cmd(
            "session.create",
            None,
            json!({"project_id": "proj", "operation_id": uuid::Uuid::new_v4().to_string()}),
        ),
    )
    .await
    .unwrap();
    let parent_id = created["id"].as_str().unwrap().to_owned();
    let record = mgr.record("owner", &parent_id).await.unwrap();
    let managed = mgr.active(record, false).await.unwrap();

    // Finished Return child exposes policy & grants, but edits fail with child_not_editable.
    let parent_dir = mgr.config.data_dir.join("sessions").join(&parent_id);
    let (child_id, child_dir) = microcrab_creator::paths::reserve_child(&parent_dir).unwrap();

    let (journal, _) = microcrab_storage::CreatorJournal::open(
        child_dir.to_str().unwrap(),
        child_id.clone(),
        true,
        false,
    )
    .await
    .unwrap();
    journal
        .commit(blank_recover(&parent_id, SessionInteraction::Return))
        .await
        .unwrap();

    let grant: DelegatedGrant = serde_json::from_value(json!({
        "grant_id": "grant-1",
        "delegate_call_id": "call-1",
        "child_session_id": &child_id,
        "target_agent": "coding",
        "target_mode": "build",
        "project_id": "proj",
        "parent_controller_id": managed.session.permission_controller().identity(),
        "parent_revision": 1,
        "rules": [{"tool": {"kind": "exact", "value": "bash"}, "action": "allow"}],
        "revoked": false
    }))
    .unwrap();
    mgr.configuration
        .compare_exchange(
            "owner",
            CHILD_PERMISSIONS_NAMESPACE,
            &child_id,
            0,
            Some(
                serde_json::to_value(StoredChildPermissions {
                    revision: 1,
                    overrides: vec![],
                    delegated_grants: vec![grant],
                })
                .unwrap(),
            ),
        )
        .await
        .unwrap();

    let perm_view = commands::execute(
        &mgr,
        &crate::auth::Principal::for_test("owner"),
        &cmd(
            commands::CHILD_PERMISSION_GET,
            Some(&parent_id),
            json!({"child_id": &child_id}),
        ),
    )
    .await
    .unwrap();
    assert_eq!(perm_view["editable"], false);
    assert_eq!(perm_view["controlling_session_id"], parent_id);
    assert_eq!(perm_view["delegated_grants"][0]["grant_id"], "grant-1");

    let readonly_err = commands::execute(
        &mgr,
        &crate::auth::Principal::for_test("owner"),
        &cmd(
            commands::CHILD_PERMISSION_SET,
            Some(&parent_id),
            json!({"child_id": &child_id, "expected_revision": 1, "overrides": [], "revoke_grant_ids": ["grant-1"]}),
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(readonly_err.code, "child_not_editable");

    // Switch child checkpoint to Persistent (resumable): editable becomes true, live edits + revocation work, events emit.
    journal
        .commit(blank_recover(&parent_id, SessionInteraction::Persistent))
        .await
        .unwrap();

    let mut sub = managed.hub.subscribe();
    let updated = commands::execute(
        &mgr,
        &crate::auth::Principal::for_test("owner"),
        &cmd(
            commands::CHILD_PERMISSION_SET,
            Some(&parent_id),
            json!({
                "child_id": &child_id,
                "expected_revision": 1,
                "overrides": [{"tool": {"kind": "exact", "value": "write"}, "action": "deny"}],
                "revoke_grant_ids": ["grant-1"]
            }),
        ),
    )
    .await
    .unwrap();
    assert_eq!(updated["editable"], true);
    assert_eq!(updated["revision"], 2);
    assert_eq!(updated["delegated_grants"][0]["revoked"], true);
    assert_eq!(updated["user_overrides"][0]["tool"]["value"], "write");

    let conflict = commands::execute(
        &mgr,
        &crate::auth::Principal::for_test("owner"),
        &cmd(
            commands::CHILD_PERMISSION_SET,
            Some(&parent_id),
            json!({"child_id": &child_id, "expected_revision": 1, "overrides": [], "revoke_grant_ids": []}),
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(conflict.code, "revision_conflict");

    let evt = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let n = sub.receiver.recv().await.unwrap();
            if let SessionRuntimeEvent::ChildPermissionUpdated(v) = n.event {
                return v;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(evt["child_id"], child_id);
    assert_eq!(evt["revision"], 2);

    journal.close().await.unwrap();
    mgr.close().await.unwrap();
}
