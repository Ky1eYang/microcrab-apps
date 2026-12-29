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
    let store = DecisionStore::open(root.path()).unwrap();
    store.record("permission", "fixture", &receipt).unwrap();
    store.record("permission", "fixture", &receipt).unwrap();
    let reopened = DecisionStore::open(root.path()).unwrap();
    assert_eq!(reopened.for_session("permission", "s"), [receipt]);
    assert!(
        reopened
            .record(
                "permission",
                "fixture",
                &json!({"session_id":"s", "decision":"allow"})
            )
            .is_err()
    );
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
    store.set_fail_writes(true);
    assert!(
        store
            .record("permission", "fixture", &json!({"decision":"allow"}))
            .is_err()
    );
    assert!(store.get("permission", "fixture").is_none());
    store.set_fail_writes(false);
    assert!(
        DecisionStore::open(root.path())
            .unwrap()
            .get("permission", "fixture")
            .is_none()
    );
}

#[test]
fn client_tools_and_decisions_cross_8192_and_32mib() {
    use super::super::model::{CallRecord, CallStatus, Catalog};
    use super::super::store::{ClientToolWalEntry, Store};

    let root = tempfile::tempdir().unwrap();
    let decisions = DecisionStore::open(root.path()).unwrap();
    let pad = "p".repeat(4096);
    for i in 0..8220 {
        let receipt = json!({"decision": if i < 8200 { "allow" } else { "deny" }, "request_id": format!("req-{i}"), "note": pad});
        decisions
            .record("permission", &format!("req-{i}"), &receipt)
            .unwrap();
    }
    let reopened = DecisionStore::open(root.path()).unwrap();
    assert!(reopened.get("permission", "req-0").is_some());
    assert_eq!(
        reopened.get("permission", "req-8219").unwrap()["decision"],
        "deny"
    );

    let (store, durable) = Store::open(root.path(), "sess-large").unwrap();
    assert!(durable.calls.is_empty());
    let cat_digest = "a".repeat(64);
    store
        .commit_entry(&ClientToolWalEntry::Catalogs {
            configured: Some(Catalog {
                epoch: 0,
                digest: cat_digest.clone(),
                definitions: vec![],
            }),
            staged: None,
            catalogs: vec![],
        })
        .unwrap();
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
                catalog_digest: cat_digest.clone(),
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
    #[cfg(feature = "storage-sqlite")]
    {
        let db_path = root.path().join("client_tools_test.sqlite");
        let db_len = std::fs::metadata(&db_path).unwrap().len();
        let conn = rusqlite::Connection::open_with_flags(
            &db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let logical_bytes: i64 = conn
            .query_row("SELECT COALESCE(SUM(length), 0) FROM contents", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(
            logical_bytes as u64 > 32 * 1024 * 1024,
            "logical stored bytes must exceed 32 MiB, got {logical_bytes}"
        );
        assert!(
            db_len < 32 * 1024 * 1024,
            "Storage v3 compression should keep 32+ MiB of compressible calls under 32 MiB on disk, got {db_len}"
        );
    }
    let (_, reloaded) = Store::open_readonly(root.path(), "sess-large").unwrap();
    assert_eq!(reloaded.calls.len(), 8200);
    assert_eq!(reloaded.calls[8199].invocation_id, "inv-8199");
}
