//! The File store fences writes after a lost WAL acknowledgement. Only an
//! independent reopen can prove which transaction survived. Never resend here.
use super::*;
use crate::storage::file::{WalFault, inject_wal_fault};

const CUTS: [WalFault; 3] = [
    WalFault::BeforeOpen,
    WalFault::PartialFrame,
    WalFault::AfterSyncBeforeAck,
];

#[tokio::test]
async fn a2a_file_close_wal_recovery_observes_the_winner_without_replay() {
    for cut in CUTS {
        let backend = Backend::persistent(Storage::File);
        let (client, mut rounds) = Rounds::new();
        let f = backend.open(client.clone(), None).await;
        set(&f, 0, true, true).await;
        let sid = create(&f).await;
        let id = partial(&f, &sid, &mut rounds, "wal-close").await;
        let f = backend.open(client.clone(), Some(f)).await;
        let before = durable(&f, &sid).await;
        let task = snapshot(&f, &sid, &id).await;
        inject_wal_fault(cut);
        let ack = call(&f, &sid, KEY, None, CLOSE, json!({"id":id})).await;
        assert_eq!(ack["error"]["code"], -32044, "{cut:?}: {ack}");
        assert_eq!(ack["error"]["data"], json!({"taskId":id}));
        let f = backend.open(client, Some(f)).await;
        let after = snapshot(&f, &sid, &id).await;
        let op = observe(&f, &sid, json!({"messageId":"wal-close"})).await;
        assert_eq!(after["artifacts"], task["artifacts"]);
        assert_eq!(op["result"]["state"], after["status"]["state"]);
        if cut == WalFault::AfterSyncBeforeAck {
            assert_eq!(after["status"]["state"], "completed");
            assert_eq!(op["result"]["reason"], "turn_settled");
        } else {
            assert_eq!(after, task);
            assert!(op["result"]["reason"].is_null());
        }
        assert_eq!(durable(&f, &sid).await, before);
        assert!(rounds.observed.try_recv().is_err());
        f.state.manager.close().await.unwrap();
    }
}

#[tokio::test]
async fn a2a_file_admission_wal_recovery_requires_only_operation_identity() {
    for cut in CUTS {
        let backend = Backend::persistent(Storage::File);
        let (client, mut rounds) = Rounds::new();
        let f = backend.open(client.clone(), None).await;
        set(&f, 0, true, true).await;
        let sid = create(&f).await;
        // Keep an idle, already activated Session so the injected write belongs
        // to the admission, never to Session or credential initialization.
        partial(&f, &sid, &mut rounds, "warm-up").await;
        let (head, rows) = durable(&f, &sid).await;
        let owner = OwnerScope::new(&head.owner).unwrap();
        let op = uuid::Uuid::new_v4().to_string();
        let selector = json!({"operationId":op});
        inject_wal_fault(cut);
        let ack = call(
            &f,
            &sid,
            KEY,
            Some(&op),
            "message/send",
            message("wal-send", &["may commit"], false),
        )
        .await;
        assert_eq!(ack["error"]["code"], -32044, "{cut:?}: {ack}");
        assert_eq!(ack["error"]["data"], selector);
        // A live Session needs a final write on shutdown. The uncertain WAL
        // fences that write too. Assert the failure before simulating restart.
        let cleanup = f.state.manager.close().await.unwrap_err();
        assert_eq!(
            cleanup.public_reason(),
            Some("Session cleanup failed"),
            "{cut:?}"
        );
        let Fixture {
            _root,
            state,
            router,
            ..
        } = f;
        drop(router);
        drop(state);
        let f = backend.start(client, _root, false).await;
        let outcome = observe(&f, &sid, selector).await;
        let store = f.state.manager.storage.backend().as_ref();
        let after = InboxPort::get_head(store, &owner, &sid)
            .await
            .unwrap()
            .unwrap();
        let messages = store
            .list_inbox_messages(&owner, &sid, &head.agent, None)
            .await
            .unwrap();
        if cut == WalFault::AfterSyncBeforeAck {
            let receipt = &outcome["result"];
            assert_eq!(receipt["operationId"], op);
            assert_eq!(receipt["admission"], "queued");
            let task = snapshot(&f, &sid, receipt["taskId"].as_str().unwrap()).await;
            assert_eq!(task["status"]["state"], "submitted");
            assert_eq!(after.next_ordinal, head.next_ordinal + 1);
            assert_eq!(after.rev, head.rev + 1);
            assert_eq!(messages.len(), rows.len() + 1);
            assert_eq!(messages.iter().filter(|m| m.message_op == op).count(), 1);
        } else {
            assert_eq!(outcome["error"]["code"], -32041);
            assert_eq!(after, head);
            assert_eq!(messages, rows);
        }
        assert!(rounds.observed.try_recv().is_err());
        f.state.manager.close().await.unwrap();
    }
}
