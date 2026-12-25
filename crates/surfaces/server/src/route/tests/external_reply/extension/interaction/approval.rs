//! Bind an owner participant and resolve a real pending Ask through Manager.
use super::*;

#[tokio::test]
async fn a2a_waiting_for_approval_retains_the_dialogue_without_a_reader() {
    for decision in ["allow", "deny"] {
        let (client, mut rounds) = Rounds::new();
        let f = Backend::default().open(client, None).await;
        set(&f, 0, true, true).await;
        let sid = create(&f).await;
        let manager = &f.state.manager;
        let principal = owner(&f);
        let socket = "approval-socket";
        let attached = manager.subscribe(&principal, &sid).await.unwrap();
        let bound = manager
            .client_tool_command(
                &principal,
                socket,
                &command(
                    &sid,
                    "client_tools.bind",
                    json!({
                        "client_id":"owner-browser",
                        "catalog_digest":attached.snapshot["client_tools"]["catalog_digest"],
                    }),
                ),
            )
            .await
            .unwrap();
        assert_eq!(bound["role"], "executor");
        let current = owner_command(&f, &sid, "permission.get", json!({})).await;
        owner_command(&f, &sid, "permission.set", json!({
            "expected_revision":current["revision"], "review":false,
            "overrides":[{"tool":{"kind":"exact","value":"reply_external_dialogue"},"args":[],"action":"ask"}]
        })).await;
        let start = call(
            &f,
            &sid,
            KEY,
            None,
            "message/send",
            message("approval", &["topic"], false),
        )
        .await;
        let id = start["result"]["id"].as_str().unwrap();
        rounds.round().await;
        rounds.reply(id, "approved answer", true);
        let pending = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let inbox = manager.permission_requests(&principal, &sid).await.unwrap();
                if let Some(request) = inbox["requests"].get(0) {
                    break request.clone();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(pending["tool"], "reply_external_dialogue");
        let waiting = snapshot(&f, &sid, id).await;
        assert_eq!(waiting["status"]["state"], "working");
        assert_eq!(waiting["artifacts"], json!([]));
        assert!(waiting["status"]["metadata"]["microcrab_reason"].is_null());
        manager.permission_reply(&principal, socket, &command(&sid, "permission.reply", json!({
            "request_id":pending["request_id"],"lease_id":bound["lease_id"],"decision":decision
        }))).await.unwrap();
        rounds.round().await;
        let active = snapshot(&f, &sid, id).await;
        assert_eq!(active["status"]["state"], "working");
        rounds.finish(&f, &sid).await;
        let done = snapshot(&f, &sid, id).await;
        assert_eq!(done["status"]["state"], "completed");
        let reason = &done["status"]["metadata"]["microcrab_reason"];
        if decision == "allow" {
            assert_eq!(reason, "turn_settled");
            assert_eq!(done["artifacts"][0]["parts"][0]["text"], "approved answer");
        } else {
            assert_eq!(reason, "no_reply_invoked");
            assert_eq!(done["artifacts"], json!([]));
        }
        manager.detach_client_tools(socket).await;
        manager.close().await.unwrap();
    }
}
