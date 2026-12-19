//! Lease, timer and durable proposal races; authored, not run in this worktree.
use super::*;
fn attribution() -> AskAttribution {
    AskAttribution {
        controller_id: 7,
        owning_session_id: "child".into(),
    }
}
fn suggestion() -> ReviewResult {
    ReviewResult {
        action: Action::Allow,
        code: Some("allow_once".into()),
        reason: "Safe fixture action".into(),
    }
}
#[tokio::test(start_paused = true)]
async fn definite_review_before_original_expiry_gets_complete_five_second_window_once() {
    let (_root, bridge, lease) = setup().await;
    let mut subscription = bridge.hub.subscribe();
    let interaction = bridge
        .open(&request("child", "call"), &attribution())
        .await
        .unwrap();
    let row = event(&mut subscription, "permission.requested").await;
    let id = row["request"]["request_id"].as_str().unwrap();
    tokio::time::advance(Duration::from_secs(119)).await;
    let received = Instant::now();
    let deadline = interaction.review(&suggestion(), received).await.unwrap();
    assert_eq!(deadline - Instant::now(), Duration::from_secs(5));
    tokio::time::advance(Duration::from_secs(2)).await;
    assert_eq!(
        interaction.review(&suggestion(), received).await.unwrap(),
        deadline
    );
    bridge
        .reply("socket_a", answer(id, &lease, ReplyDecision::Deny))
        .await
        .unwrap();
    tokio::time::advance(Duration::from_secs(3)).await;
    let selected = interaction
        .settle(&Decision::new(Action::Allow, "safe", "review"))
        .await
        .unwrap();
    assert_eq!(selected.action, Action::Deny);
    assert_eq!(selected.reason, "user_once");
}
#[tokio::test(start_paused = true)]
async fn late_or_retired_review_cannot_revive_request_and_executor_loss_preserves_review() {
    let (_root, bridge, _lease) = setup().await;
    let interaction = bridge
        .open(&request("child", "call"), &attribution())
        .await
        .unwrap();
    tokio::time::advance(Duration::from_secs(120)).await;
    assert!(matches!(
        interaction.review(&suggestion(), Instant::now()).await,
        Err(PermissionError::Deadline)
    ));
    interaction
        .settle(&Decision::new(Action::Deny, "expired", "timeout"))
        .await
        .unwrap();
    assert!(
        interaction
            .review(&suggestion(), Instant::now() - Duration::from_secs(2))
            .await
            .is_err()
    );
    let next = bridge
        .open(&request("child", "next"), &attribution())
        .await
        .unwrap();
    let deadline = next.review(&suggestion(), Instant::now()).await.unwrap();
    bridge.tools.detach("socket_a").await.unwrap();
    tokio::time::sleep_until(deadline).await;
    assert_eq!(
        next.settle(&Decision::new(Action::Allow, "safe", "review"))
            .await
            .unwrap()
            .action,
        Action::Allow
    );
    assert!(next.validate_dispatch().is_ok());
    bridge.close();
    assert!(next.validate_dispatch().is_err());
}
#[tokio::test]
async fn wallclock_ui_expiry_does_not_override_monotonic_user_deadline() {
    let (_root, bridge, lease) = setup().await;
    let mut subscription = bridge.hub.subscribe();
    let interaction = bridge
        .open(&request("child", "call"), &attribution())
        .await
        .unwrap();
    let row = event(&mut subscription, "permission.requested").await;
    let id = row["request"]["request_id"].as_str().unwrap();
    bridge
        .state
        .lock()
        .unwrap()
        .pending
        .get_mut(id)
        .unwrap()
        .request
        .expires_at_ms = 0;
    bridge
        .reply("socket_a", answer(id, &lease, ReplyDecision::Allow))
        .await
        .unwrap();
    assert_eq!(
        interaction.user_reply().await.unwrap().action,
        Action::Allow
    );
    bridge.tools.detach("socket_a").await.unwrap();
    assert!(interaction.validate_dispatch().is_ok());
    bridge.close();
    assert!(interaction.validate_dispatch().is_err());
}
