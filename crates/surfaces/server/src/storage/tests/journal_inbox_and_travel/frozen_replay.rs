//! Re-publishing a selected checkpoint is a no-op even when the live
//! communication store acquired or consumed its carriers since publication.
use super::*;
use microcrab_session::{
    runtime::journal::Journal,
    state::communication::{
        AgentId,
        inbox::{DeliveryStatus, DurableInbox},
    },
};

fn envelope(sid: &str, id: &AgentId, inbox: &DurableInbox) -> CreatorEnvelope {
    let mut point = sample_envelope(sid, "", 4 * 1024 * 1024);
    point.recover.state.session_kind = Some(microcrab_session::SessionKind::Interactive);
    point.recover.state.communication = Some(
        serde_json::from_value(json!({
            "identity": {"agent_id":id, "depth":0,"interaction":"persistent","lineage":"replay"},
            "inbox":inbox
        }))
        .unwrap(),
    );
    point
}

async fn confirm_replay(s: &AppStorage, sid: &str, id: &AgentId, queued: &DurableInbox) {
    let scope = OwnerScope::new("owner").unwrap();
    let before = JournalPort::get_head(&**s.backend(), &scope, sid)
        .await
        .unwrap()
        .unwrap();
    let other = AgentId::try_from("agt_fedcba9876543210".to_owned()).unwrap();
    for prime_index in [false, true] {
        let backend = RuntimeJournalBackend::new(s.runtime_port(), "owner", sid);
        let point = backend.restore(RestoreTarget::Head).await.unwrap();
        let restored = &point
            .checkpoint
            .recover
            .state
            .communication
            .as_ref()
            .unwrap()
            .inbox;
        assert_eq!(restored, queued);
        if prime_index {
            assert!(
                backend
                    .read_inbox_bytes(id.as_str())
                    .await
                    .unwrap()
                    .is_some()
            );
        }
        let conflict = backend
            .commit(Some(point.cursor.clone()), envelope(sid, &other, queued))
            .await;
        assert!(
            matches!(conflict, Err(microcrab_session::Error::Config(_))),
            "a foreign sidecar must fail on warm and cold handles"
        );
        let selected = backend
            .commit(Some(point.cursor.clone()), point.checkpoint)
            .await
            .unwrap();
        assert_eq!(selected, point.cursor);
        let after = JournalPort::get_head(&**s.backend(), &scope, sid)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            after, before,
            "unchanged checkpoint changed journal head for {sid}"
        );
    }
}

pub(in crate::storage::tests) async fn verify(s: &AppStorage, id: &AgentId, queued: DurableInbox) {
    for (sid, initially_frozen) in [("cold-frozen-replay", true), ("import-replay", false)] {
        let journal = super::round4_review::create(s, sid).await;
        if initially_frozen {
            journal
                .commit_communication(id, queued.clone())
                .await
                .unwrap();
        }
        journal
            .commit(envelope(sid, id, &queued).recover)
            .await
            .unwrap();
        if initially_frozen {
            let mut consumed = queued.clone();
            consumed.revision += 1;
            consumed.pending.clear();
            for r in &mut consumed.receipts {
                r.receipt.status = DeliveryStatus::Consumed;
            }
            journal.commit_communication(id, consumed).await.unwrap();
        } else {
            journal
                .commit_communication(id, queued.clone())
                .await
                .unwrap();
        }
        confirm_replay(s, sid, id, &queued).await;
    }
}
