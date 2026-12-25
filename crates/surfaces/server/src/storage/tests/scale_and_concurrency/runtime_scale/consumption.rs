//! Single-message consumption through Session::resume with a real persistent
//! queue. Keep this independent of the paused admission and checkpoint probes.
use super::*;
use microcrab_session::{
    Error, context::ContentItem, state::communication::inbox::extend_admission_digest,
};
use microcrab_storage::history::RestoreTarget;
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicUsize, Ordering},
};

// Session commits the admitted Context and ACK before calling the model. A
// cancelled request pauses autonomous dispatch at this deterministic boundary.
struct StopAfterAck(Arc<AtomicUsize>);

#[async_trait::async_trait]
impl Client for StopAfterAck {
    async fn complete(
        &self,
        content: &Content,
        _: &dyn microcrab_auditor::Auditor,
        _: &dyn microcrab_auditor::VariableView,
        _: tokio_util::sync::CancellationToken,
    ) -> Result<microcrab_protocol::Response, microcrab_generate_transport::Error> {
        let users = content.items.iter().filter(|item| {
            matches!(
                item,
                ContentItem::User {
                    source: Some(microcrab_generate_transport::UserSource::External { .. }),
                    ..
                }
            )
        });
        assert_eq!(users.count(), 1);
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(microcrab_generate_transport::Error::Cancelled)
    }
}

struct Witness {
    sid: String,
    agent: AgentId,
    before: Digest32,
    queued: Digest32,
    consumed: Digest32,
}

async fn selected(s: &AppStorage, sid: &str) -> Digest32 {
    JournalPort::get_head(&**s.backend(), &OwnerScope::new("owner").unwrap(), sid)
        .await
        .unwrap()
        .unwrap()
        .selected
        .unwrap()
}

async fn consume(s: &AppStorage, label: &str, fixture: &Fixture, q: usize) -> Witness {
    let scope = OwnerScope::new("owner").unwrap();
    let sid = format!("runtime-consume-{q:05}");
    let calls = Arc::new(AtomicUsize::new(0));
    let session = Session::builder(
        StopAfterAck(calls.clone()),
        Runtime::new(vec![], Arc::new(DenyAll)).unwrap(),
    )
    .session_id(sid.clone())
    .system("consume fixture")
    .journal(create(s, &sid).await)
    .build()
    .unwrap();
    session.interrupt();
    session
        .replace_external_speakers(vec![ExternalSpeaker {
            identity: "speaker".into(),
        }])
        .await
        .unwrap();
    let agent = session.communication_identity().unwrap().agent_id;
    for i in 0..q {
        session
            .enqueue_external(format!("ack-{i:05}"), "speaker".into(), BODY.into())
            .await
            .unwrap();
        if i == 0 {
            // A pending user entry separates the first external carrier from
            // the suffix. It shares the arrival clock, but has no sidecar row.
            session.queue("next user turn").unwrap();
        }
    }

    // Keep no Session snapshot alive during resume. Compute the two expected
    // inbox identities independently of the storage and live consumption paths.
    let (queued, consumed, admission_digest) = {
        let mut inbox = session
            .checkpoint()
            .await
            .unwrap()
            .state
            .communication
            .unwrap()
            .inbox;
        assert_eq!(inbox.pending.len(), q);
        assert_eq!(inbox.receipts.len(), q);
        let queued = signature(&inbox);
        let root = inbox
            .receipts
            .iter()
            .try_fold([0; 32], extend_admission_digest)
            .unwrap();
        assert_eq!(inbox.pending.remove(0).operation_id, "ack-00000");
        inbox.receipts[0].receipt.status = DeliveryStatus::Consumed;
        inbox.revision += 1;
        (queued, signature(&inbox), Digest32::from_bytes(root))
    };
    let before = selected(s, &sid).await;
    let mut rows = s
        .backend()
        .list_inbox_messages(&scope, &sid, agent.as_str(), None)
        .await
        .unwrap();
    assert_eq!(rows.len(), q);
    assert!(
        rows.iter()
            .all(|r| r.status == InboxStatus::Queued && r.carrier == Some(r.input_hash))
    );
    assert_eq!(rows[0].message_op, "ack-00000");
    rows[0].status = InboxStatus::Consumed;
    rows[0].carrier = None;
    let mut head = InboxPort::get_head(&**s.backend(), &scope, &sid)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head.rev, q as u64);
    head.rev += 1;

    let probe = WriteProbe::install(fixture).await;
    let started = Instant::now();
    let outcome = session.resume().await;
    let elapsed = started.elapsed().as_micros();
    assert!(
        matches!(outcome, Err(Error::Cancelled)),
        "{label} Q={q} expected model cancellation"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(session.inbox_snapshot().paused && !session.is_faulted());
    let writes = probe.take_counts().await;
    eprintln!("runtime-scale {label} Q={q} consume=1 resume_us={elapsed} writes={writes:?}");
    let inbox_writes: BTreeMap<_, _> = writes
        .into_iter()
        .filter(|((table, _), _)| table.starts_with("inbox_"))
        .collect();
    let op = if label == "file" { "UPSERT" } else { "UPDATE" };
    assert_eq!(
        inbox_writes,
        BTreeMap::from([
            (("inbox_messages".into(), op.into()), 1),
            (("inbox_heads".into(), op.into()), 1),
        ]),
        "{label} Q={q} ACK writes"
    );
    assert_eq!(
        signature(&session.state().communication.unwrap().inbox),
        consumed
    );
    assert_eq!(
        InboxPort::get_head(&**s.backend(), &scope, &sid)
            .await
            .unwrap(),
        Some(head)
    );
    let after = s
        .backend()
        .list_inbox_messages(&scope, &sid, agent.as_str(), None)
        .await
        .unwrap();
    assert!(
        after == rows,
        "{label} Q={q} changed an unrelated row, receipt or ordinal"
    );

    let replay = session
        .enqueue_external("ack-00000".into(), "speaker".into(), BODY.into())
        .await
        .unwrap();
    assert_eq!(
        (replay.ordinal, replay.status),
        (1, DeliveryStatus::Consumed)
    );
    assert!(
        probe.take_counts().await.is_empty(),
        "{label} Q={q} replay wrote rows"
    );
    session.close().await.unwrap();
    assert!(
        probe
            .take_counts()
            .await
            .keys()
            .all(|(table, _)| !table.starts_with("inbox_")),
        "{label} Q={q} close rewrote the inbox"
    );
    probe.finish().await;

    let tip = selected(s, &sid).await;
    assert_ne!(tip, before);
    let node = s
        .backend()
        .get_node(&scope, &sid, tip)
        .await
        .unwrap()
        .unwrap();
    let domain = ContentDomain::Session {
        owner: "owner".into(),
        session_id: sid.clone(),
    };
    let raw = s
        .backend()
        .get_bytes(&domain, node.payload)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(Digest32::of_bytes(&raw), node.payload);
    assert!(raw.len() <= CAP);
    let frame: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(
        frame["frozen_inbox"],
        json!({
            "agent": agent.as_str(), "admissions": q, "consumed": 1, "digest": admission_digest,
        }),
        "{label} Q={q}"
    );
    for key in ["receipts", "pending_upserts", "pending_removed"] {
        assert_eq!(frame[key], json!([]), "{label} Q={q} {key}");
    }
    assert_eq!(frame["receipt_len"], 0);
    assert!(frame.get("pending_order").is_none());
    Witness {
        sid,
        agent,
        before,
        queued,
        consumed,
    }
}

pub(super) async fn run<F, Fut>(label: &str, fixture: Fixture, open: F, sizes: &[usize])
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = StoreResult<AppStorage>>,
{
    let s = open().await.unwrap();
    let mut witnesses = Vec::new();
    for &q in sizes {
        witnesses.push(consume(&s, label, &fixture, q).await);
    }
    s.drain().await.unwrap();
    drop(s);

    let s = open().await.unwrap();
    let probe = WriteProbe::install(&fixture).await;
    for Witness {
        sid,
        agent,
        before,
        queued,
        consumed,
    } in witnesses
    {
        let (journal, live) = reopen(&s, &sid).await;
        assert_eq!(
            signature(&live.state.communication.unwrap().inbox),
            consumed,
            "{label} {sid} head"
        );
        let sidecar = journal.load_communication(&agent).await.unwrap().unwrap();
        assert_eq!(signature(&sidecar), consumed, "{label} {sid} sidecar");
        // The live row no longer points to a carrier. Its immutable admission
        // must still reconstruct the queued body at the preceding checkpoint.
        let prior = RuntimeJournalBackend::new(s.runtime_port(), "owner", &sid)
            .restore(RestoreTarget::Checkpoint {
                checkpoint_id: before.to_hex(),
            })
            .await
            .unwrap();
        assert_eq!(
            signature(&prior.checkpoint.recover.state.communication.unwrap().inbox),
            queued,
            "{label} {sid} original checkpoint"
        );
        assert_eq!(
            selected(&s, &sid).await,
            digest(&journal.cursor().await.unwrap())
        );
        assert!(
            probe.take_counts().await.is_empty(),
            "{label} {sid} cold restore wrote rows"
        );
    }
    probe.finish().await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn consume_one_and_reopen_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("consume.sqlite");
    run(
        "sqlite",
        Fixture::Sqlite(db.clone()),
        || std::future::ready(AppStorage::open_sqlite(&db, "runtime", CAP)),
        &[1, 100],
    )
    .await;
}

#[cfg(feature = "storage-file")]
#[tokio::test]
#[ignore = "explicit 10k-queue consumption gate"]
async fn runtime_scale_consume_file() {
    let dir = tempfile::tempdir().unwrap();
    run(
        "file",
        Fixture::File(dir.path().to_owned()),
        || std::future::ready(AppStorage::open_file(dir.path(), "runtime", CAP)),
        &Q,
    )
    .await;
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
#[ignore = "explicit 10k-queue consumption gate"]
async fn runtime_scale_consume_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("consume.sqlite");
    run(
        "sqlite",
        Fixture::Sqlite(db.clone()),
        || std::future::ready(AppStorage::open_sqlite(&db, "runtime", CAP)),
        &Q,
    )
    .await;
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "explicit 10k-queue consumption gate requires MICROCRAB_TEST_POSTGRES_URL"]
async fn runtime_scale_consume_postgres() {
    run_postgres(PgWorkload::Consumption).await;
}
