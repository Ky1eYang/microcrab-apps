//! HTTP route and Mode-A cross-Project Teamwork E2E acceptance tests.
use super::*;
use crate::project::ProjectRecord;
use crate::storage::domain::library::{CreateLibraryObject, LocalBlobOrigin};
use std::{
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

fn header_auth(token: &str) -> axum::http::HeaderMap {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "cookie",
        format!("microcrab_session={token}").parse().unwrap(),
    );
    headers
}

async fn submit_and_wait_turn(
    fixture: &Fixture,
    owner_principal: &crate::auth::Principal,
    session_id: &str,
    text: &str,
) {
    let op_id = uuid::Uuid::new_v4().to_string();
    let submitted = fixture
        .state
        .manager
        .command(
            owner_principal,
            &serde_json::from_value(json!({
                "v": 1,
                "type": "command",
                "request_id": uuid::Uuid::new_v4().to_string(),
                "method": "turn.submit",
                "session_id": session_id,
                "params": {
                    "operation_id": op_id,
                    "input": {"parts": [{"type": "text", "text": text}]}
                }
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let status = submitted["status"].as_str().unwrap_or_default();
    assert!(
        status == "accepted" || status == "completed",
        "unexpected initial turn.submit status: {submitted}"
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let receipt = fixture
            .state
            .manager
            .command(
                owner_principal,
                &serde_json::from_value(json!({
                    "v": 1,
                    "type": "command",
                    "request_id": uuid::Uuid::new_v4().to_string(),
                    "method": "turn.get",
                    "session_id": session_id,
                    "params": { "operation_id": op_id }
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        match receipt["status"].as_str() {
            Some("completed") => break,
            Some("failed") | Some("cancelled") => {
                panic!("turn operation failed: {receipt}");
            }
            _ => {
                if tokio::time::Instant::now() >= deadline {
                    panic!("turn operation timed out: {receipt}");
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }
}

#[tokio::test]
async fn teamwork_http_routes_enforce_owner_isolation_and_mode_a_cross_project_dispatch() {
    #[derive(Clone, Copy)]
    enum StepKind {
        CoordDispatch,
        MemberReply {
            message: &'static str,
            is_final: bool,
        },
        Text(&'static str),
    }

    struct ModeAClient {
        member_session_id: Mutex<Option<String>>,
        teamwork_session_id: Mutex<Option<String>>,
        shared_ref_id: Mutex<Option<String>>,
        coord_stage: AtomicUsize,
        member_stage: AtomicUsize,
        last_dialogue_id: Mutex<Option<String>>,
        observed_member_tools: Mutex<Vec<Vec<String>>>,
        observed_coord_updates: Mutex<Vec<String>>,
        observed_stale_error: Mutex<Option<String>>,
    }

    #[async_trait::async_trait]
    impl microcrab_session::Client for ModeAClient {
        async fn complete(
            &self,
            content: &microcrab_generate_transport::Content,
            _: &dyn microcrab_auditor::Auditor,
            _: &dyn microcrab_auditor::VariableView,
            _: tokio_util::sync::CancellationToken,
        ) -> Result<microcrab_protocol::Response, microcrab_generate_transport::Error> {
            let has_tw_dispatch = content
                .tools
                .iter()
                .any(|tool| tool.name == "teamwork_dispatch");
            let is_coord = has_tw_dispatch;

            if !is_coord {
                // Member project session
                let tool_names: Vec<String> =
                    content.tools.iter().map(|t| t.name.clone()).collect();
                self.observed_member_tools.lock().unwrap().push(tool_names);
                for item in &content.items {
                    if let microcrab_generate_transport::ContentItem::Tool { content, .. } = item
                        && (content.contains("dialogue_finalized")
                            || content.contains("dialogue_stale"))
                    {
                        *self.observed_stale_error.lock().unwrap() = Some(content.clone());
                    }
                }
                let stage = self.member_stage.fetch_add(1, Ordering::SeqCst);
                let dialogue_id = self
                    .last_dialogue_id
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_default();
                let step = match stage {
                    0 => {
                        // Extract dialogue_id from external input carrier XML/metadata or latest item
                        let id = extract_dialogue_id(content).unwrap_or(dialogue_id);
                        *self.last_dialogue_id.lock().unwrap() = Some(id);
                        StepKind::MemberReply {
                            message: "Initial chunk from Member B",
                            is_final: false,
                        }
                    }
                    1 => StepKind::Text("Member B finished initial turn"),
                    2 => StepKind::MemberReply {
                        message: "Cross-turn +1 update from Member B",
                        is_final: false,
                    },
                    3 => StepKind::Text("Member B finished cross-turn follow-up"),
                    4 => StepKind::MemberReply {
                        message: "Late reply after close",
                        is_final: false,
                    },
                    _ => StepKind::Text("Member B acknowledged stale close"),
                };
                let calls = match step {
                    StepKind::MemberReply { message, is_final } => {
                        let id = self
                            .last_dialogue_id
                            .lock()
                            .unwrap()
                            .clone()
                            .expect("dialogue_id captured");
                        vec![microcrab_protocol::ToolCall {
                            provider_metadata: None,
                            id: format!("mem-call-{stage}"),
                            name: "reply_external_dialogue".into(),
                            arguments: json!({
                                "dialogue_id": id,
                                "message": message,
                                "is_final": is_final,
                            }),
                        }]
                    }
                    _ => vec![],
                };
                let text = match step {
                    StepKind::Text(t) => t,
                    StepKind::MemberReply { .. } => "calling reply_external_dialogue",
                    _ => "",
                };
                return Ok(microcrab_protocol::Response {
                    provider_metadata: None,
                    content: text.into(),
                    tool_calls: calls,
                    usage: Default::default(),
                });
            }

            // Coordinator session
            let _ = self.teamwork_session_id.lock().unwrap().as_ref();
            let _ = self.member_session_id.lock().unwrap().as_ref();
            for item in &content.items {
                if let microcrab_generate_transport::ContentItem::User { parts, .. } = item {
                    for part in parts {
                        if let microcrab_protocol::InputPart::Text { text } = part
                            && text.contains("[Teamwork Reply Update")
                        {
                            self.observed_coord_updates
                                .lock()
                                .unwrap()
                                .push(text.clone());
                        }
                    }
                }
            }
            let stage = self.coord_stage.fetch_add(1, Ordering::SeqCst);
            let step = if stage == 0 {
                StepKind::CoordDispatch
            } else {
                StepKind::Text("Coordinator completed turn")
            };
            let calls = match step {
                StepKind::CoordDispatch => {
                    let ref_id = self.shared_ref_id.lock().unwrap().clone().unwrap();
                    vec![microcrab_protocol::ToolCall {
                        provider_metadata: None,
                        id: "coord-dispatch-1".into(),
                        name: "teamwork_dispatch".into(),
                        arguments: json!({
                            "alias": "member_b",
                            "body": "Review shared contract and report updates",
                            "references": [{"ref_id": ref_id}],
                            "yield_ms": 4000
                        }),
                    }]
                }
                _ => vec![],
            };
            Ok(microcrab_protocol::Response {
                provider_metadata: None,
                content: "Coordinator response".into(),
                tool_calls: calls,
                usage: Default::default(),
            })
        }
    }

    fn extract_dialogue_id(content: &microcrab_generate_transport::Content) -> Option<String> {
        let serialized = serde_json::to_string(&content.items).ok()?;
        let marker = "dialogue_id=\\\"";
        if let Some(pos) = serialized.find(marker) {
            let start = pos + marker.len();
            let candidate = serialized.get(start..start + 8)?;
            if candidate.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Some(candidate.to_owned());
            }
        }
        // Scan for 8-hex-digit token right after `dialogue_id` in XML/attribute envelope
        for idx in 0..serialized.len().saturating_sub(20) {
            if serialized[idx..].starts_with("dialogue_id") {
                let tail = &serialized[idx..];
                for win in tail.as_bytes().windows(8) {
                    if win.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                        return std::str::from_utf8(win).ok().map(str::to_owned);
                    }
                }
            }
        }
        None
    }

    let client = Arc::new(ModeAClient {
        member_session_id: Mutex::new(None),
        teamwork_session_id: Mutex::new(None),
        shared_ref_id: Mutex::new(None),
        coord_stage: AtomicUsize::new(0),
        member_stage: AtomicUsize::new(0),
        last_dialogue_id: Mutex::new(None),
        observed_member_tools: Mutex::new(Vec::new()),
        observed_coord_updates: Mutex::new(Vec::new()),
        observed_stale_error: Mutex::new(None),
    });
    let fixture = Fixture::with_client(true, Some(client.clone())).await;
    let owner = fixture.owner_of(&fixture.token);
    let proj_b_dir = fixture._root.path().join("proj_b");
    std::fs::create_dir_all(&proj_b_dir).unwrap();
    fixture
        .state
        .manager
        .projects
        .create(
            &owner,
            ProjectRecord {
                id: "proj_b".into(),
                name: "Project B".into(),
                root: proj_b_dir.to_string_lossy().into_owned(),
                host_id: None,
                workspace_id: None,
                owners: vec![owner.clone()],
                created_at: 1,
                archived: false,
                provisional: false,
            },
        )
        .await
        .unwrap();

    // Create Member B session in proj_b, then close it so it starts dormant.
    let mem_sess = body(
        fixture
            .request(
                "POST",
                "/api/v1/sessions",
                Some(json!({
                    "project_id": "proj_b",
                    "title": "Member B",
                    "operation_id": uuid::Uuid::new_v4().to_string()
                })),
            )
            .await,
    )
    .await;
    let member_sid = mem_sess["id"].as_str().unwrap().to_owned();
    *client.member_session_id.lock().unwrap() = Some(member_sid.clone());
    assert_eq!(
        fixture
            .request(
                "DELETE",
                &format!("/api/v1/sessions/{member_sid}/runtime"),
                Some(json!({})),
            )
            .await
            .status(),
        StatusCode::OK
    );

    // Upload a PersonalLibrary reference object owned by `owner`.
    let created_ref = fixture
        .state
        .manager
        .personal_library
        .create(
            &owner,
            fixture.state.manager.config.personal_library.limits(),
            CreateLibraryObject::LocalBlob {
                id: None,
                title: "Shared Spec v0.5.8".into(),
                media_type: "text/markdown".into(),
                data: b"# Contract\nCross-Project truth".to_vec(),
                origin: LocalBlobOrigin::AgentLiteral,
                origin_execution_id: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(!created_ref.summary.id.is_empty());
    *client.shared_ref_id.lock().unwrap() = Some(created_ref.summary.id.clone());

    // Create Teamwork via HTTP POST /api/v1/teamworks
    let create_res = fixture
        .request(
            "POST",
            "/api/v1/teamworks",
            Some(json!({
                "name": "Release Squad",
                "description": "Coordinates workspace and proj_b",
                "host_project_id": "workspace"
            })),
        )
        .await;
    assert_eq!(create_res.status(), StatusCode::CREATED);
    let tw = body(create_res).await;
    let tw_id = tw["id"].as_str().unwrap().to_owned();
    let coord_sid = tw["teamwork_session_id"].as_str().unwrap().to_owned();
    *client.teamwork_session_id.lock().unwrap() = Some(coord_sid.clone());

    // Verify Owner B isolation
    let other_token = fixture.state.auth.login_for_test("other_user");
    let other_get = fixture
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/teamworks/{tw_id}"))
                .header("cookie", format!("microcrab_session={other_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(other_get.status(), StatusCode::NOT_FOUND);

    // Bind member_b with explicit Project external messaging confirmation
    let put_members = fixture
        .request(
            "PUT",
            &format!("/api/v1/teamworks/{tw_id}/members"),
            Some(json!({
                "expected_revision": 1,
                "members": [{
                    "alias": "member_b",
                    "project_id": "proj_b",
                    "session_id": member_sid,
                    "role_summary": "Member B Orchestrator",
                    "enabled": true
                }],
                "enable_project_external_messaging": ["proj_b"]
            })),
        )
        .await;
    assert_eq!(put_members.status(), StatusCode::OK);

    // Allow teamwork_dispatch on coordinator session
    let perm_get = fixture
        .request(
            "GET",
            &format!("/api/v1/sessions/{coord_sid}/permission"),
            None,
        )
        .await;
    assert_eq!(perm_get.status(), StatusCode::OK);
    let perm_rev = body(perm_get).await["revision"]
        .as_u64()
        .expect("permission revision");
    let perm_res = fixture
        .request(
            "PUT",
            &format!("/api/v1/sessions/{coord_sid}/permission"),
            Some(json!({
                "expected_revision": perm_rev,
                "overrides": [{
                    "tool": {"kind": "exact", "value": "teamwork_dispatch"},
                    "action": "allow"
                }],
                "review": false
            })),
        )
        .await;
    assert_eq!(perm_res.status(), StatusCode::OK);

    // Submit turn to coordinator; triggers ModeAClient -> teamwork_dispatch -> wakes dormant Member B
    let owner_principal = fixture
        .state
        .auth
        .authenticate(&header_auth(&fixture.token))
        .unwrap();
    submit_and_wait_turn(
        &fixture,
        &owner_principal,
        &coord_sid,
        "Coordinate with member_b",
    )
    .await;

    // Verify PersonalLibrary ref_id was mounted onto Member B session
    let refreshed_ref = fixture
        .state
        .manager
        .personal_library
        .get(&owner, &created_ref.summary.id)
        .await
        .unwrap()
        .unwrap();
    assert!(refreshed_ref.mounted_sessions.contains(&member_sid));

    // Verify member session never received teamwork_* coordinator tools
    {
        let member_tools = client.observed_member_tools.lock().unwrap();
        assert!(!member_tools.is_empty());
        assert!(
            !member_tools[0]
                .iter()
                .any(|name| name.starts_with("teamwork_"))
        );
        assert!(
            member_tools[0]
                .iter()
                .any(|name| name == "reply_external_dialogue")
        );
    }

    // Trigger cross-turn +1 reply on Member B while Teamwork internal subscriber holds liveness open
    let dialogue_id = client
        .last_dialogue_id
        .lock()
        .unwrap()
        .clone()
        .expect("dialogue_id");
    submit_and_wait_turn(
        &fixture,
        &owner_principal,
        &member_sid,
        "Emit follow-up +1 reply",
    )
    .await;

    // Wait briefly for Teamwork background watcher to forward the cross-turn update into coordinator session
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if !client.observed_coord_updates.lock().unwrap().is_empty()
            || tokio::time::Instant::now() >= deadline
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        client
            .observed_coord_updates
            .lock()
            .unwrap()
            .iter()
            .any(|msg| msg.contains("Cross-turn +1 update from Member B")),
        "expected cross-turn +1 reply forwarded to coordinator session"
    );

    // Close the dialogue via HTTP API, then verify subsequent Member B reply fails with dialogue_stale
    let close_res = fixture
        .request(
            "POST",
            &format!("/api/v1/teamworks/{tw_id}/dialogues/{dialogue_id}/close"),
            Some(json!({ "alias": "member_b" })),
        )
        .await;
    assert_eq!(close_res.status(), StatusCode::OK);

    submit_and_wait_turn(
        &fixture,
        &owner_principal,
        &member_sid,
        "Try late reply after close",
    )
    .await;
    assert!(
        client
            .observed_stale_error
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(|err| err.contains("dialogue_finalized") || err.contains("dialogue_stale")),
        "expected dialogue_finalized error after Teamwork close"
    );
    fixture.state.manager.close().await.unwrap();
}
