//! Manager-level tests for personal workspace Agent WASM management,
//! SHA-256 shared root deduplication, and bidirectional Personal Library quota accounting.
use super::*;
use crate::auth::Principal;
use crate::config::Config;
use crate::storage::domain::library::{CreateLibraryObject, LocalBlobOrigin};
use microcrab_auditor::{Auditor, VariableView};
use microcrab_generate_transport::Content;
use microcrab_protocol::{Response, Usage};
use serde_json::json;
use sha2::{Digest, Sha256};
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

fn fake_wasm(tag: &[u8], pad_len: usize) -> Vec<u8> {
    let mut out = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    out.extend_from_slice(tag);
    while out.len() < pad_len {
        out.push(0x00);
    }
    out
}

async fn setup_manager(max_user_bytes: u64) -> (Arc<Manager>, std::path::PathBuf) {
    setup_with_agents(max_user_bytes, Vec::new()).await
}

async fn setup_with_agents(
    max_user_bytes: u64,
    agents: Vec<Agent>,
) -> (Arc<Manager>, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!("microcrab-ua-mgr-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let value = json!({
        "data_dir": root.join(".data"),
        "storage": "file",
        "auto_rename": false,
        "personal_library": {
            "max_user_bytes": max_user_bytes,
            "max_object_bytes": max_user_bytes.min(1024 * 1024),
            "max_user_entries": 64
        },
        "provider": {
            "endpoint": "http://127.0.0.1:1/v1/chat/completions",
            "model": "test",
            "timeout_ms": 100
        },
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
    });
    let mut config: Config = serde_json::from_value(value).unwrap();
    config.agents = agents;
    config.resolve(&root).unwrap();
    let mgr = Manager::with_client(config, Arc::new(IdleClient))
        .await
        .unwrap();
    (mgr, root)
}

#[tokio::test]
async fn shared_upload_cannot_reintroduce_a_restore_only_component() {
    let source = tempfile::tempdir().unwrap();
    let path = source.path().join("retained.wasm");
    let mut bytes = wat::parse_str("(component)").unwrap();
    let identity = json!([{"name":"retained", "modes":[{
        "name":"chat", "role":"main_agent", "description":"", "prompt":""
    }]}]);
    StaticCatalog::from_json(identity.to_string().as_bytes())
        .unwrap()
        .append_to(&mut bytes)
        .unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let (mgr, root) = setup_with_agents(
        4096,
        vec![Agent {
            path,
            name: Some("retained".into()),
            mode: Some("chat".into()),
            restore_only: true,
        }],
    )
    .await;
    let owner = Principal::for_test("alice");
    assert!(
        mgr.resolve_owner_agent_sources("alice", false)
            .await
            .is_empty()
    );
    let upload = mgr
        .user_agents_upload(&owner, Some("copy.wasm"), bytes, None)
        .await
        .unwrap();
    assert_eq!(upload["deduplicated"], true);
    assert!(
        mgr.resolve_owner_agent_sources("alice", false)
            .await
            .is_empty(),
        "a deduplicated reference must not grant fresh selection"
    );
    assert_eq!(upload["entry"]["restore_only"], true);
    let restored = mgr.resolve_owner_agent_sources("alice", true).await;
    assert_eq!(restored.len(), 1);
    assert!(restored[0].restore_only);
    assert_eq!(restored[0].name.as_deref(), Some("retained"));
    assert_eq!(restored[0].mode.as_deref(), Some("chat"));
    mgr.close().await.unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn shared_root_scan_deduplication_and_disable_restore() {
    let (mgr, root) = setup_manager(4096).await;
    let owner = Principal::for_test("alice");
    let shared_dir = mgr.config.data_dir.join("agents");
    std::fs::create_dir_all(&shared_dir).unwrap();

    // Place one shared root WASM and one decoy inside a subdirectory (must be ignored non-recursively).
    let shared_bytes = fake_wasm(b"root-shared", 48);
    let shared_sha = format!("{:x}", Sha256::digest(&shared_bytes));
    std::fs::write(shared_dir.join("shared-agent.wasm"), &shared_bytes).unwrap();
    let sub_dir = shared_dir.join("someone-else");
    std::fs::create_dir_all(&sub_dir).unwrap();
    std::fs::write(sub_dir.join("ignored.wasm"), fake_wasm(b"other-owner", 32)).unwrap();

    // Initial listing discovers shared root WASM (Mode A inheritance), ignoring other user subdirs.
    let listed = mgr.user_agents_list(&owner, None).await.unwrap();
    let items = listed["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["sha256"], shared_sha);
    assert_eq!(items[0]["source"], "shared_root");
    assert_eq!(items[0]["charged_bytes"], 0);
    // Static discovery rejects a bare core module without attempting compilation.
    assert_eq!(items[0]["probe"]["healthy"], false);
    assert_eq!(items[0]["probe"]["failure_phase"], "catalog");

    // Uploading identical bytes deduplicates to SharedRootRef with 0 charged bytes and no duplicate file.
    let upload = mgr
        .user_agents_upload(&owner, Some("my-copy.wasm"), shared_bytes.clone(), None)
        .await
        .unwrap();
    assert_eq!(upload["deduplicated"], true);
    assert_eq!(upload["charged_bytes"], 0);
    assert_eq!(upload["entry"]["source"], "shared_root_ref");
    assert_eq!(upload["quota"]["breakdown"]["agent_wasm_bytes"], 0);
    assert_eq!(upload["quota"]["agent_wasm_dedup_count"], 1);
    assert!(!owner_wasm_path(&mgr.config, "alice", &shared_sha).exists());

    // Disabling hides it from default resolve_owner_agent_sources(restore=false) while keeping restore=true.
    let toggled = mgr
        .user_agents_set_enabled(&owner, &shared_sha, false)
        .await
        .unwrap();
    assert_eq!(toggled["item"]["enabled"], false);
    assert!(
        mgr.resolve_owner_agent_sources("alice", false)
            .await
            .is_empty()
    );
    assert_eq!(
        mgr.resolve_owner_agent_sources("alice", true).await.len(),
        1
    );

    // Deleting a SharedRootRef removes only the owner's pointer; shared root binary stays intact.
    let deleted = mgr.user_agents_delete(&owner, &shared_sha).await.unwrap();
    assert_eq!(deleted["deleted"], true);
    assert!(shared_dir.join("shared-agent.wasm").is_file());

    mgr.close().await.unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn listing_and_toggles_read_all_roles_without_running_a_guest() {
    let (mgr, root) = setup_manager(4096).await;
    let owner = Principal::for_test("alice");
    let shared = mgr.config.data_dir.join("agents");
    std::fs::create_dir_all(&shared).unwrap();
    let agents = json!([{"name":"helper", "modes":[{
        "name":"assist", "role":"sub_agent", "description":"Child only", "prompt":""
    }]}]);
    let mut bytes = wat::parse_str("(component)").unwrap();
    StaticCatalog::from_json(agents.to_string().as_bytes())
        .unwrap()
        .append_to(&mut bytes)
        .unwrap();
    let digest = microcrab_host_protocol::sha256(&bytes);
    std::fs::write(shared.join("helper.wasm"), &bytes).unwrap();
    let listed = mgr.user_agents_list(&owner, Some("offline")).await.unwrap();
    let view = &listed["items"][0]["probe"];
    assert_eq!(view["agents"], agents);
    assert_eq!(view.get("healthy"), Some(&Value::Null));
    assert!(view.get("failure_phase").is_none());
    let toggled = mgr
        .user_agents_set_enabled(&owner, &digest, false)
        .await
        .unwrap();
    assert_eq!(toggled["item"]["probe"], *view);
    let probed = mgr
        .user_agents_probe(&owner, Some(&digest), None)
        .await
        .unwrap();
    assert_eq!(probed["item"]["probe"]["healthy"], false);
    assert!(probed["item"]["probe"]["failure_phase"].is_string());
    let mismatch = inspection_view(&bytes, &"0".repeat(64), None);
    assert_eq!(mismatch.failure_code.as_deref(), Some("digest_mismatch"));
    mgr.close().await.unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn bidirectional_shared_library_quota_and_delete() {
    let (mgr, root) = setup_manager(120).await;
    let alice = Principal::for_test("alice");
    let bob = Principal::for_test("bob");

    // Personal WASM of 70 bytes consumes shared Personal Library quota for alice only.
    let wasm_70 = fake_wasm(b"personal-a", 70);
    let sha_70 = format!("{:x}", Sha256::digest(&wasm_70));
    let up = mgr
        .user_agents_upload(&alice, Some("custom.wasm"), wasm_70, None)
        .await
        .unwrap();
    assert_eq!(up["deduplicated"], false);
    assert_eq!(up["charged_bytes"], 70);
    assert_eq!(up["quota"]["used_bytes"], 70);
    assert_eq!(up["quota"]["breakdown"]["agent_wasm_bytes"], 70);
    assert!(owner_wasm_path(&mgr.config, "alice", &sha_70).is_file());

    // Another owner `bob` cannot see alice's personal agent and retains full 120-byte quota.
    let bob_list = mgr.user_agents_list(&bob, None).await.unwrap();
    assert!(bob_list["items"].as_array().unwrap().is_empty());
    assert_eq!(bob_list["quota"]["used_bytes"], 0);

    // Personal Library create of 60 bytes for alice fails (70 + 60 = 130 > 120).
    let permit = mgr.library_permit().unwrap();
    let lib_err = mgr
        .library_create(
            &alice,
            CreateLibraryObject::LocalBlob {
                id: None,
                title: "notes".into(),
                media_type: "text/plain".into(),
                data: vec![b'x'; 60],
                origin: LocalBlobOrigin::Upload,
                origin_execution_id: None,
            },
            None,
            None,
            permit,
        )
        .await
        .unwrap_err();
    assert_eq!(lib_err.code, "user_storage_quota_exceeded");

    // Smaller Personal Library create of 30 bytes succeeds (70 + 30 = 100 <= 120).
    let permit = mgr.library_permit().unwrap();
    let created = mgr
        .library_create(
            &alice,
            CreateLibraryObject::LocalBlob {
                id: None,
                title: "small".into(),
                media_type: "text/plain".into(),
                data: vec![b'y'; 30],
                origin: LocalBlobOrigin::Upload,
                origin_execution_id: None,
            },
            None,
            None,
            permit,
        )
        .await
        .unwrap();
    assert_eq!(created["byte_length"], 30);

    // Uploading another 40-byte personal WASM now fails (100 + 40 = 140 > 120).
    let wasm_40 = fake_wasm(b"personal-b", 40);
    let wasm_err = mgr
        .user_agents_upload(&alice, Some("too-big.wasm"), wasm_40, None)
        .await
        .unwrap_err();
    assert_eq!(wasm_err.code, "user_storage_quota_exceeded");

    // Deleting the 70-byte personal WASM frees its disk file and shared quota.
    let del = mgr.user_agents_delete(&alice, &sha_70).await.unwrap();
    assert_eq!(del["quota"]["used_bytes"], 30);
    assert_eq!(del["quota"]["breakdown"]["agent_wasm_bytes"], 0);
    assert!(!owner_wasm_path(&mgr.config, "alice", &sha_70).exists());

    // Now the 60-byte Personal Library create fits (30 + 60 = 90 <= 120).
    let permit = mgr.library_permit().unwrap();
    let ok = mgr
        .library_create(
            &alice,
            CreateLibraryObject::LocalBlob {
                id: None,
                title: "notes".into(),
                media_type: "text/plain".into(),
                data: vec![b'x'; 60],
                origin: LocalBlobOrigin::Upload,
                origin_execution_id: None,
            },
            None,
            None,
            permit,
        )
        .await
        .unwrap();
    assert_eq!(ok["byte_length"], 60);

    mgr.close().await.unwrap();
    let _ = std::fs::remove_dir_all(root);
}
