//! Exercise the production queue, transaction boundaries and reader permits on disk.

use super::*;
use futures_util::FutureExt;
use std::future::Future;

// Poll through admission synchronously. Tokio's cooperative yield must not masquerade
// as a queued request when we fill the entire channel from one task.
fn pending<F: Future + Unpin>(future: &mut F) {
    assert!(tokio::task::unconstrained(future).now_or_never().is_none());
}

fn gate() -> (
    oneshot::Receiver<()>,
    mpsc::Sender<()>,
    impl FnOnce() -> StoreResult<()> + Send + 'static,
) {
    let (entered, ready) = oneshot::channel();
    let (release, wait) = mpsc::channel();
    let hold = move || {
        entered
            .send(())
            .map_err(|_| StoreError::Unavailable("test gate dropped".into()))?;
        // Watchdog only. The test controls ordering through the two channels.
        wait.recv_timeout(Duration::from_secs(30))
            .map_err(|e| StoreError::Unavailable(format!("test gate failed: {e}")))
    };
    (ready, release, hold)
}

#[tokio::test]
async fn saturated_writer_skips_cancelled_admissions_and_drains_accepted_work() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("queue.sqlite");
    let store = SqliteStorageInstance::open_default(&db, "queue").expect("open");
    let owner = OwnerScope::new("alice").expect("owner");
    admit_ready(&store, "alice", "s1", "create").await;
    store
        .init_agent(&owner, "s1", "coding".into())
        .await
        .expect("inbox");
    let domain = ContentDomain::Session {
        owner: "alice".into(),
        session_id: "s1".into(),
    };

    let (ready, release, hold) = gate();
    let scope = domain.clone();
    let cap = store.frame_cap();
    let mut running = Box::pin(store.run_write(move |tx| {
        put_content_tx(tx, &scope, b"in-flight", cap, &mut WriteCounts::zero())?;
        hold()
    }));
    pending(&mut running);
    ready.await.expect("writer entered transaction");
    drop(running); // Already running. Losing the response cannot release its drain guard.

    let submit = |id: String, body: &'static [u8]| {
        store.admit_message(
            &owner,
            "s1",
            "coding",
            id,
            Digest32::of_bytes(body),
            body,
            None,
        )
    };
    let mut first = submit("first".into(), b"first");
    pending(&mut first);
    for i in 1..DEFAULT_WRITER_QUEUE_CAP - 1 {
        let mut cancelled = submit(format!("cancel-{i}"), b"cancelled");
        pending(&mut cancelled);
        drop(cancelled);
    }
    let mut last = submit("last".into(), b"last");
    pending(&mut last);
    let overflow = tokio::task::unconstrained(submit("overflow".into(), b"overflow"))
        .now_or_never()
        .expect("saturation must reject immediately");
    assert!(
        matches!(overflow, Err(StoreError::Unavailable(reason)) if reason.contains("queue saturated"))
    );

    let clone = store.clone();
    let mut drain = clone.drain();
    pending(&mut drain);
    let mut late = submit("late".into(), b"late");
    pending(&mut late);
    release.send(()).expect("resume writer");
    drain.await.expect("drain without waiting on clients");
    assert_eq!(first.await.expect("first").value.1.ordinal, 1);
    assert_eq!(last.await.expect("last").value.1.ordinal, 2);
    assert!(
        matches!(late.await, Err(StoreError::Unavailable(reason)) if reason.contains("drained"))
    );
    assert!(matches!(
        store.meta().await,
        Err(StoreError::Unavailable(_))
    ));
    store.drain().await.expect("idempotent across clones");

    let ro = SqliteStorageInstance::open_readonly(&db, "queue", cap).expect("reopen");
    let entries = ro.list_queued(&owner, "s1").await.expect("queued messages");
    assert_eq!(
        entries
            .iter()
            .map(|m| m.message_op.as_str())
            .collect::<Vec<_>>(),
        ["first", "last"]
    );
    let head = InboxPort::get_head(&ro, &owner, "s1")
        .await
        .expect("head")
        .expect("initialized");
    assert_eq!((head.rev, head.next_ordinal), (2, 3));
    for body in [b"cancelled".as_slice(), b"overflow", b"late"] {
        assert!(
            ro.get_bytes(&domain, Digest32::of_bytes(body))
                .await
                .expect("inspect")
                .is_none()
        );
    }
    assert_eq!(
        ro.get_bytes(&domain, Digest32::of_bytes(b"in-flight"))
            .await
            .expect("inspect"),
        Some(b"in-flight".to_vec())
    );
    ro.drain().await.expect("close inspector");
    assert!(matches!(ro.meta().await, Err(StoreError::Unavailable(_))));
}

#[tokio::test]
async fn busy_writer_returns_unavailable_and_recovers_without_partial_publication() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("locked.sqlite");
    let store = SqliteStorageInstance::open_default(&db, "busy").expect("open");
    let domain = ContentDomain::OwnerLibrary {
        owner: "alice".into(),
    };
    let body = b"blocked";
    let mut peer = Connection::open(&db).expect("peer");
    let lock = peer
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .expect("lock");
    let mut write = store.put_bytes(&domain, body);
    pending(&mut write);
    store.meta().await.expect("WAL reads still available");
    let result = tokio::time::timeout(DEFAULT_BUSY_TIMEOUT * 3, write)
        .await
        .expect("bounded wait");
    assert!(
        matches!(result, Err(StoreError::Unavailable(reason)) if reason.contains("locked") || reason.contains("busy"))
    );
    lock.rollback().expect("release peer lock");
    assert!(
        store
            .get_bytes(&domain, Digest32::of_bytes(body))
            .await
            .expect("inspect")
            .is_none()
    );
    assert!(
        !store
            .put_bytes(&domain, body)
            .await
            .expect("explicit retry")
            .replayed
    );
    store.drain().await.expect("drain");
}

#[tokio::test]
async fn exhausted_reader_pool_keeps_cancelled_reads_admitted_until_worker_exit() {
    let dir = TempDir::new().expect("tempdir");
    let store =
        SqliteStorageInstance::open_default(dir.path().join("pool.sqlite"), "pool").expect("open");
    let capacity = store.readers.available_permits();
    let mut releases = Vec::new();
    for _ in 0..capacity {
        let (ready, release, hold) = gate();
        let mut read = Box::pin(store.run_read(move |conn| {
            conn.query_row("SELECT COUNT(*) FROM store_meta", [], |row| {
                row.get::<_, i64>(0)
            })
            .map_err(map_sql_err)?;
            hold()
        }));
        pending(&mut read);
        ready.await.expect("reader entered");
        drop(read);
        releases.push(release);
    }
    assert_eq!(store.readers.available_permits(), 0);
    tokio::time::pause();
    let mut waiting = store.meta();
    pending(&mut waiting);
    tokio::time::advance(DEFAULT_BUSY_TIMEOUT + Duration::from_secs(1)).await;
    tokio::time::resume();
    let exhausted = waiting.await;
    assert!(
        matches!(exhausted, Err(StoreError::ExhaustedBudget(reason)) if reason.contains("reader pool exhausted"))
    );
    store
        .put_bytes(
            &ContentDomain::OwnerLibrary {
                owner: "alice".into(),
            },
            b"live",
        )
        .await
        .expect("writer remains available");
    let mut drain = store.drain();
    pending(&mut drain);
    for release in releases {
        release.send(()).expect("release reader");
    }
    drain.await.expect("drain cancelled readers");
    assert_eq!(store.readers.available_permits(), capacity);
}

#[tokio::test]
async fn cancelling_drain_preserves_the_writer_ack_for_the_next_caller() {
    let dir = TempDir::new().expect("tempdir");
    let store = SqliteStorageInstance::open_default(dir.path().join("drain.sqlite"), "drain")
        .expect("open");
    let (ready, release, hold) = gate();
    // A private control barrier keeps the real writer busy after the admission
    // lock clears so cancellation happens specifically while awaiting shutdown.
    assert!(
        store
            .writer
            .as_ref()
            .expect("writer")
            .try_send(WriterCmd::Exec(Box::new(move |_| {
                let _ = hold();
            })))
            .is_ok()
    );
    ready.await.expect("writer at shutdown barrier");
    let mut first = store.drain();
    pending(&mut first);
    drop(first);
    assert!(matches!(
        store.meta().await,
        Err(StoreError::Unavailable(_))
    ));
    let clone = store.clone();
    let mut second = clone.drain();
    pending(&mut second);
    release.send(()).expect("release writer");
    second.await.expect("observe original ACK");
    store.drain().await.expect("already finished");
}
