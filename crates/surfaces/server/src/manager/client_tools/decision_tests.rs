use super::*;
use serde_json::json;
#[test]
fn outcomes_survive_reopen_and_are_immutable() {
    let root = tempfile::tempdir().unwrap();
    let store = DecisionStore::open(root.path()).unwrap();
    let receipt = json!({"decision":"deny","request_id":"fixture"});
    store.record("permission", "fixture", &receipt).unwrap();
    assert!(
        store
            .record("permission", "fixture", &json!({"decision":"allow"}))
            .is_err()
    );
    let reopened = DecisionStore::open(root.path()).unwrap();
    assert_eq!(reopened.get("permission", "fixture"), Some(receipt));
    assert!(reopened.get("round_limit", "fixture").is_none());
}
#[test]
fn replay_accepts_identical_outcomes_and_rejects_conflicting_ones() {
    let root = tempfile::tempdir().unwrap();
    let receipt = json!({"session_id": "s", "decision": "deny"});
    let key = "permission:fixture";
    std::fs::write(
        root.path().join("interaction_outcomes.json"),
        serde_json::to_vec(&json!({(key): &receipt})).unwrap(),
    )
    .unwrap();
    let path = root.path().join("interaction_outcomes.wal");
    crate::wal::append_frame(&path, &(key, &receipt)).unwrap();
    let reopened = DecisionStore::open(root.path()).unwrap();
    assert_eq!(reopened.for_session("permission", "s"), [receipt]);
    crate::wal::append_frame(&path, &(key, json!({"session_id":"s", "decision":"allow"}))).unwrap();
    assert!(DecisionStore::open(root.path()).is_err());
}

#[tokio::test]
async fn cancelled_waiter_still_publishes_the_durable_receipt() {
    let root = tempfile::tempdir().unwrap();
    let store = DecisionStore::open(root.path()).unwrap();
    let receipt = json!({"session_id":"session", "decision":"deny"});
    let mut write = Box::pin(store.record_async("permission", "fixture", &receipt));
    // Poll once to dispatch to the blocking worker, then drop the waiter.
    let _ = futures_util::poll!(&mut write);
    drop(write);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while store.for_session("permission", "session").is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(
        store
            .record("permission", "fixture", &json!({"decision":"allow"}))
            .is_err()
    );
    let reopened = DecisionStore::open(root.path()).unwrap();
    assert_eq!(reopened.get("permission", "fixture"), Some(receipt));
}

#[test]
fn failed_receipt_write_never_advances_memory() {
    let root = tempfile::tempdir().unwrap();
    let store = DecisionStore::open(root.path()).unwrap();
    let target = root.path().join("interaction_outcomes.json");
    std::fs::create_dir(&target).unwrap();
    assert!(
        store
            .record("permission", "fixture", &json!({"decision":"allow"}))
            .is_err()
    );
    assert!(store.get("permission", "fixture").is_none());
    assert!(std::fs::remove_dir(&target).is_ok());
    assert!(
        DecisionStore::open(root.path())
            .unwrap()
            .get("permission", "fixture")
            .is_none()
    );
}

#[test]
fn client_tools_and_decisions_cross_8192_and_32mib() {
    use super::super::model::{CallRecord, CallStatus};
    use super::super::store::{ClientToolWalEntry, Store};

    let root = tempfile::tempdir().unwrap();
    let session_dir = root.path().join("sessions").join("sess-large");
    std::fs::create_dir_all(&session_dir).unwrap();

    // Seed legacy JSON with 8,200 outcomes (>32 MiB total with 4 KiB payloads), then
    // append incremental WAL entries past both retired ceilings and reopen.
    let pad = "p".repeat(4096);
    let mut legacy = std::collections::BTreeMap::new();
    for i in 0..8200 {
        legacy.insert(
            format!("permission:req-{i}"),
            json!({"decision":"allow","request_id":format!("req-{i}"),"note":pad}),
        );
    }
    let legacy_bytes = serde_json::to_vec(&legacy).unwrap();
    assert!(legacy_bytes.len() > 32 * 1024 * 1024);
    std::fs::write(session_dir.join("interaction_outcomes.json"), &legacy_bytes).unwrap();

    let decisions = DecisionStore::open(&session_dir).unwrap();
    for i in 8200..8220 {
        let receipt = json!({"decision":"deny","request_id":format!("req-{i}"),"note":pad});
        decisions
            .record("permission", &format!("req-{i}"), &receipt)
            .unwrap();
    }
    let reopened = DecisionStore::open(&session_dir).unwrap();
    assert!(reopened.get("permission", "req-0").is_some());
    assert_eq!(
        reopened.get("permission", "req-8219").unwrap()["decision"],
        "deny"
    );

    // Cross 8,192 calls and >32 MiB on ClientTools Store WAL and verify cold reopen.
    let (store, durable) = Store::open(root.path(), "sess-large").unwrap();
    assert!(durable.calls.is_empty());
    let arg_pad = "a".repeat(4096);
    for chunk_start in (0..8200).step_by(200) {
        let batch: Vec<CallRecord> = (chunk_start..chunk_start + 200)
            .map(|i| CallRecord {
                invocation_id: format!("inv-{i}"),
                parent_session_id: "sess-large".into(),
                session_id: "sess-large".into(),
                epoch: 0,
                turn_id: Some(1),
                round_id: Some(1),
                history_anchor: None,
                execution_id: None,
                tool: "lookup".into(),
                call_id: format!("call-{i}"),
                catalog_digest: "a".repeat(64),
                arguments: json!({"payload": arg_pad}),
                status: CallStatus::Completed,
                result: Some(json!({"ok": true})),
                error: None,
                failure: None,
                reclaimable: false,
                interaction: false,
                blocking_mode: None,
                prepared: false,
                timeout_result: None,
                timeout_applied: false,
                responder_socket: None,
                created_at_ms: i as u64,
                deadline_ms: i as u64 + 60_000,
                settled_at_ms: Some(i as u64 + 1),
            })
            .collect();
        store
            .commit_entry(&ClientToolWalEntry::Calls(batch))
            .unwrap();
    }
    let wal_len = std::fs::metadata(session_dir.join("client_tools.wal"))
        .unwrap()
        .len();
    assert!(wal_len > 32 * 1024 * 1024);
    let (_, reloaded) = Store::open(root.path(), "sess-large").unwrap();
    assert_eq!(reloaded.calls.len(), 8200);
    assert_eq!(reloaded.calls[8199].invocation_id, "inv-8199");
}
