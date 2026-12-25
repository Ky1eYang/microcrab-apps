//! Fixed pre-binding wire format. Exercise historical records through the router
//! without a new production constructor or rewriting an accepted admission.
use super::*;
use microcrab_storage::ir::{Digest32, InboxBatchCommit, InboxBatchRow};
use sha2::{Digest, Sha256};
use uuid::Uuid;

fn retained(ordinal: u64, credential: &[u8; 32], alias: Option<&str>) -> InboxBatchRow {
    let message_op = Uuid::new_v4().to_string();
    let carrier = br#"[{"external":{"identity":"monitor"}},"old",null,{"identity":"monitor"}]"#;
    let hash = Digest32::of_bytes(carrier);
    let mut value = json!({
        "receipt":{"operation_id":message_op,"ordinal":ordinal,"status":"queued"},
        "digest":hash.to_hex(),
    });
    if let Some(alias) = alias {
        let id = Uuid::parse_str(&format!("{alias}-bfac-4847-9253-e422af51d396")).unwrap();
        let mut witness = Sha256::new();
        witness.update(b"microcrab/external-dialogue-incarnation/v1\0");
        witness.update(id.as_bytes());
        witness.update(credential);
        value["dialogue"] = json!({
            "identity":"monitor", "canonical_id":id,
            "incarnation_witness":format!("{:x}",witness.finalize()),
        });
        if ordinal == 3 {
            value["dialogue"]["alias"] = json!(alias);
        }
    }
    InboxBatchRow {
        ordinal,
        message_op,
        input_hash: hash,
        carrier_bytes: Some(carrier.to_vec()),
        status: InboxStatus::Queued,
        dialogue_bytes: Some(serde_json::to_vec(&value).unwrap()),
    }
}

#[tokio::test]
async fn a2a_historical_receipts_need_original_proof_and_never_acquire_an_alias() {
    let client = Arc::new(Counter::default());
    let f = Backend::default().open(client.clone(), None).await;
    set(&f, 0, true, true).await;
    let sid = create(&f).await;
    let mut aliases = Vec::new();
    for _ in 0..2 {
        let operation = Uuid::new_v4().to_string();
        let result = call(
            &f,
            &sid,
            KEY,
            Some(&operation),
            "message/send",
            message("same", &["same"], true),
        )
        .await;
        aliases.push(result["result"]["id"].as_str().unwrap().to_owned());
    }
    assert_ne!(aliases[0], aliases[1]);
    let (head, _) = durable(&f, &sid).await;
    let owner = OwnerScope::new(&head.owner).unwrap();
    let manager = &f.state.manager;
    let proof = manager
        .authenticate_a2a_session(&sid, KEY)
        .await
        .unwrap()
        .witness
        .unwrap();
    let store = manager.storage.backend().as_ref();
    let alias = if aliases.iter().any(|a| a == "ae4301ef") {
        "ae4301ed"
    } else {
        "ae4301ef"
    };
    let rows = vec![
        retained(3, &proof, Some(alias)),
        retained(4, &proof, Some("ed86a634")),
        retained(5, &proof, None),
    ];
    let operations = rows
        .iter()
        .map(|row| row.message_op.clone())
        .collect::<Vec<_>>();
    store
        .apply_inbox_batch(InboxBatchCommit {
            owner: owner.clone(),
            session_id: sid.clone(),
            agent: head.agent.clone(),
            expected_rev: Some(head.rev),
            next_rev: head.rev + 1,
            next_ordinal: 6,
            complete: false,
            rows,
        })
        .await
        .unwrap();
    let before = store
        .list_inbox_messages(&owner, &sid, &head.agent, None)
        .await
        .unwrap();
    let task = snapshot(&f, &sid, alias).await;
    assert_eq!(task["status"]["state"], "submitted");
    assert!(task.get("metadata").is_none());
    let known = observe(&f, &sid, json!({"operationId":operations[0]})).await;
    assert_eq!(known["result"]["taskId"], alias);
    let old = observe(&f, &sid, json!({"operationId":operations[1]})).await;
    assert_eq!(
        old["result"],
        json!({"operationId":operations[1],"contextId":sid,
        "taskId":null,"state":null,"reason":null,"admission":"queued"})
    );
    for (i, op) in operations.iter().enumerate() {
        let selector = json!({"operationId":op});
        assert_eq!(
            call(&f, &sid, OTHER, None, OBSERVE, selector.clone()).await["error"]["code"],
            -32041
        );
        if i == 2 {
            assert_eq!(observe(&f, &sid, selector).await["error"]["code"], -32041);
        }
        let replay = call(
            &f,
            &sid,
            KEY,
            Some(op),
            "message/send",
            message("unknown", &["old"], false),
        )
        .await;
        assert_eq!(
            replay["error"]["code"],
            if i == 2 { -32041 } else { -32042 }
        );
    }
    set(&f, 1, true, true).await;
    for op in operations {
        assert_eq!(
            observe(&f, &sid, json!({"operationId":op})).await["error"]["code"],
            -32041
        );
    }
    let after = store
        .list_inbox_messages(&owner, &sid, &head.agent, None)
        .await
        .unwrap();
    assert_eq!(before, after);
    assert_eq!(client.0.load(Ordering::SeqCst), 2);
    f.state.manager.close().await.unwrap();
}
