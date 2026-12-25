//! Fixed-fan-out runtime probes. The per-append timer includes Context admission,
//! snapshot capture and CreatorJournal publication. Readback, travel, shutdown
//! and cold recovery are separate work. SQL write counters live in the row probes.

mod aliases;
mod checkpoints;
mod consumption;
#[cfg(feature = "storage-file")]
pub(in crate::storage::tests) mod file_probe;

use super::{
    AppStorage, CAP, RuntimeJournalBackend,
    round4_review::create,
    sample_envelope,
    write_probe::{Fixture, WriteProbe},
};
use microcrab_session::{
    Client, Journal, NavigationBoundary, Recover, Session,
    context::{Content, Context},
    runtime::{Runtime, tool::DenyAll},
    state::communication::{AgentId, ExternalSpeaker, inbox::DeliveryStatus},
};
use microcrab_storage::{
    history::{CreatorJournal, JournalCursor, Travel},
    ir::{
        ContentDomain, Digest32, HistoryNodeEntry, HistoryNodeKind, InboxPort, InboxStatus,
        JournalPort, OwnerScope, StoreResult,
    },
};
use serde_json::json;
use std::{sync::Arc, time::Instant};

const HISTORY: &str = "runtime-history";
const QUEUE: &str = "runtime-queue";
const MAX_PRIOR: usize = 10_000;
const H: [usize; 5] = [0, 1, 64, 1_024, MAX_PRIOR];
const Q: [usize; 3] = [1, 100, MAX_PRIOR];
const BODY: &str = "fixed-width-queue-body";

// Both readings cover the whole test process, including any earlier tests.
// A missing measurement must remain distinguishable from a zero-sized sample.
pub(super) fn rss_kib() -> Option<(u64, u64)> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let cmd = format!(
            "$p = Get-Process -Id {}; $p.WorkingSet64; $p.PeakWorkingSet64",
            std::process::id()
        );
        ["pwsh", "powershell"].into_iter().find_map(|shell| {
            let out = std::process::Command::new(shell)
                .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
                .args(["-NoProfile", "-NonInteractive", "-Command", &cmd])
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let mut fields = std::str::from_utf8(&out.stdout).ok()?.split_whitespace();
            Some((
                fields.next()?.parse::<u64>().ok()? / 1024,
                fields.next()?.parse::<u64>().ok()? / 1024,
            ))
        })
    }
    #[cfg(not(windows))]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let read = |key: &str| {
            status.lines().find_map(|line| {
                line.strip_prefix(key)?
                    .split_whitespace()
                    .next()?
                    .parse()
                    .ok()
            })
        };
        Some((read("VmRSS:")?, read("VmHWM:")?))
    }
}

fn report(label: &str, operation: &str, mut us: Vec<u128>, max_bytes: u64) {
    us.sort_unstable();
    let n = us.len();
    let p = |rank: usize| us[(n * rank).div_ceil(100) - 1];
    eprintln!(
        "runtime-scale {label} {operation} samples={n} p50_us={} p95_us={} p99_us={} max_us={} max_bytes={max_bytes} rss_current_peak_kib={:?}",
        p(50),
        p(95),
        p(99),
        p(100),
        rss_kib()
    );
}

fn signature<T: serde::Serialize>(value: &T) -> Digest32 {
    Digest32::of_bytes(&serde_json::to_vec(value).unwrap())
}

fn digest(cursor: &JournalCursor) -> Digest32 {
    Digest32::from_hex(&cursor.checkpoint_id).unwrap()
}

async fn history_node(s: &AppStorage, cursor: &JournalCursor) -> HistoryNodeEntry {
    s.backend()
        .get_node(&OwnerScope::new("owner").unwrap(), HISTORY, digest(cursor))
        .await
        .unwrap()
        .unwrap()
}

async fn reopen(s: &AppStorage, sid: &str) -> (CreatorJournal, Recover) {
    let (journal, recover) = CreatorJournal::open(s.runtime_port(), "owner", sid, true)
        .await
        .unwrap();
    (journal, recover.unwrap())
}

// Keep the initial empty epoch separate, so H=0 is already an ordinary patch.
async fn append_history(
    s: &AppStorage,
    label: &str,
    probe: &WriteProbe,
) -> (Vec<JournalCursor>, Digest32) {
    let scope = OwnerScope::new("owner").unwrap();
    let domain = ContentDomain::Session {
        owner: "owner".into(),
        session_id: HISTORY.into(),
    };
    let journal = create(s, HISTORY).await;
    let mut recover = sample_envelope(HISTORY, "", 32 * 1024 * 1024).recover;
    let mut ctx = Context::from_snapshot(recover.context.clone()).unwrap();
    journal
        .commit_boundary(recover.clone(), NavigationBoundary::EpochInitial)
        .await
        .unwrap();
    let mut cursors = vec![journal.cursor().await.unwrap()];
    let mut previous = history_node(s, &cursors[0]).await;
    assert_eq!(previous.kind, HistoryNodeKind::EpochBaseline);
    let mut timings = Vec::with_capacity(MAX_PRIOR + 1);
    let mut max_bytes = 0;
    let mut templates = [None, None];
    // Empty the observer after the initial epoch. Take separate readings for
    // each named append and also account for every intervening operation.
    probe.take_counts().await;
    let mut start = 0;
    for h in 0..=MAX_PRIOR {
        // Two fixed bodies make ordering visible without varying the encoded
        // length of the digest within either class. One user admission emits
        // exactly two Context items, its State frame and its User item.
        let started = Instant::now();
        ctx.admit_user(format!("fixed-width-history-{}", h % 2), &json!({}))
            .unwrap();
        recover.context = ctx.snapshot().unwrap();
        journal
            .commit_boundary(recover.clone(), NavigationBoundary::InterTurn)
            .await
            .unwrap_or_else(|e| panic!("{label} H={h} append failed: {e}"));
        let elapsed = started.elapsed().as_micros();
        timings.push(elapsed);
        let cursor = journal.cursor().await.unwrap();
        let node = history_node(s, &cursor).await;
        assert_eq!(node.kind, HistoryNodeKind::SessionPatch, "{label} H={h}");
        assert_eq!(node.parent_node, Some(previous.node), "{label} H={h}");
        assert_eq!(
            node.replay_nodes,
            previous.replay_nodes + 1,
            "{label} H={h}"
        );
        let raw = s
            .backend()
            .get_bytes(&domain, node.payload)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(Digest32::of_bytes(&raw), node.payload, "{label} H={h}");
        let mut frame: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(frame["reset"], false, "{label} H={h}");
        assert_eq!(frame["items"].as_array().unwrap().len(), 2, "{label} H={h}");
        assert_eq!(frame["keep"], h * 2, "{label} H={h}");
        let submitted = node
            .replay_bytes
            .checked_sub(previous.replay_bytes)
            .unwrap();
        assert!(
            (raw.len() as u64..=CAP as u64).contains(&submitted),
            "{label} H={h} bytes={submitted}"
        );
        max_bytes = max_bytes.max(submitted);
        if h > 0 {
            // Only the decimal prefix length may vary after the initial State
            // snapshot. Check the entire frame and the separate segment budget
            // on every append, including all positions around interval crossings.
            frame["keep"] = json!(0);
            let shape = (
                signature(&frame),
                raw.len() - (h * 2).to_string().len(),
                submitted - raw.len() as u64,
            );
            assert_eq!(
                shape,
                *templates[h % 2].get_or_insert(shape),
                "{label} H={h} frame or segments grew"
            );
        }
        if H.contains(&h) || H.contains(&(h + 1)) {
            let mut actual = probe.take_counts().await;
            let n = h + 1 - start;
            let op = if label == "file" { "UPSERT" } else { "INSERT" };
            let head_op = if label == "file" { "UPSERT" } else { "UPDATE" };
            // An append can introduce one new frame and, on the first use of
            // either body, a small fixed set of item and body segments.
            let manifests = actual
                .remove(&("contents".into(), "INSERT".into()))
                .unwrap_or(0);
            if label != "file" {
                if h <= 1 {
                    assert!(
                        (1..=6).contains(&manifests),
                        "{label} H={h} manifests={manifests}"
                    );
                } else {
                    assert_eq!(manifests, n, "{label} H={start}..={h} unexpected new body");
                }
            }
            assert_eq!(
                actual,
                std::collections::BTreeMap::from([
                    (("history_nodes".into(), op.into()), n),
                    (("journal_commits".into(), op.into()), n),
                    (("journal_heads".into(), head_op.into()), n),
                ]),
                "{label} H={start}..={h} durable writes"
            );
            eprintln!("write-probe {label} H={start}..={h} {actual:?} sql_manifests={manifests}");
            start = h + 1;
        }
        if H.contains(&h) {
            let head = JournalPort::get_head(&**s.backend(), &scope, HISTORY)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(head.selected, Some(node.node), "{label} H={h}");
            assert_eq!(head.rev, h as u64 + 2, "{label} H={h}");
            let id = format!("commit:{}:{}", head.rev - 1, cursor.checkpoint_id);
            let witness = s
                .backend()
                .get_commit_witness(&scope, HISTORY, &id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(witness.prior, node.parent_node, "{label} H={h}");
            assert_eq!(witness.target, node.node, "{label} H={h}");
            assert_eq!(witness.after_rev, head.rev, "{label} H={h}");
            eprintln!(
                "runtime-scale {label} H={h} append_us={elapsed} frame_bytes={} frame_plus_segments={submitted}",
                raw.len()
            );
        }
        previous = node;
        cursors.push(cursor);
    }
    report(label, "history_frame_plus_segments", timings, max_bytes);
    (cursors, signature(&recover))
}

struct NoModel;
#[async_trait::async_trait]
impl Client for NoModel {
    async fn complete(
        &self,
        _: &Content,
        _: &dyn microcrab_auditor::Auditor,
        _: &dyn microcrab_auditor::VariableView,
        _: tokio_util::sync::CancellationToken,
    ) -> Result<microcrab_protocol::Response, microcrab_generate_transport::Error> {
        panic!("an interrupted queue must not run the model")
    }
}

async fn enqueue(
    s: &AppStorage,
    label: &str,
    probe: &WriteProbe,
    max_prior: usize,
) -> (AgentId, checkpoints::Checkpoints) {
    assert!(Q.contains(&max_prior));
    let scope = OwnerScope::new("owner").unwrap();
    let journal = create(s, QUEUE).await;
    assert!(journal.supports_communication_delta());
    let session = Session::builder(NoModel, Runtime::new(vec![], Arc::new(DenyAll)).unwrap())
        .session_id(QUEUE)
        .system("queue fixture")
        .journal(journal)
        .build()
        .unwrap();
    session.interrupt(); // Pause autonomous delivery while accepting real external input.
    session
        .replace_external_speakers(vec![ExternalSpeaker {
            identity: "speaker".into(),
        }])
        .await
        .unwrap();
    let agent = session.communication_identity().unwrap().agent_id;
    let mut checkpoints = checkpoints::Checkpoints::begin(s, &session).await;
    let mut timings = Vec::with_capacity(max_prior + 1);
    let mut payload = None;
    let mut receipt_size = None;
    let mut max_bytes = 0;
    probe.take_counts().await;
    let mut start = 0;
    for q in 0..=max_prior {
        let before = if Q.contains(&q) {
            let rows = s
                .backend()
                .list_inbox_messages(&scope, QUEUE, agent.as_str(), None)
                .await
                .unwrap();
            assert_eq!(rows.len(), q, "{label} Q={q}");
            Some(rows)
        } else {
            None
        };
        let op = format!("queued-{q:05}");
        let started = Instant::now();
        let receipt = session
            .enqueue_external(op.clone(), "speaker".into(), BODY.into())
            .await
            .unwrap_or_else(|e| panic!("{label} Q={q} enqueue failed: {e}"));
        let elapsed = started.elapsed().as_micros();
        timings.push(elapsed);
        let ordinal = q as u64 + 1;
        assert_eq!(receipt.operation_id, op, "{label} Q={q}");
        assert_eq!(receipt.status, DeliveryStatus::Queued, "{label} Q={q}");
        assert_eq!(receipt.ordinal, ordinal, "{label} Q={q}");
        let row = s
            .backend()
            .get_message(&scope, QUEUE, &op)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.status, InboxStatus::Queued, "{label} Q={q}");
        assert_eq!(
            (row.ordinal, row.receipt_seq),
            (ordinal, ordinal),
            "{label} Q={q}"
        );
        let carrier = row.carrier.unwrap();
        assert_eq!(
            carrier,
            *payload.get_or_insert(carrier),
            "{label} Q={q} carrier changed"
        );
        let len = row.dialogue_bytes.as_ref().unwrap().len();
        let fixed = len - ordinal.to_string().len();
        assert_eq!(
            fixed,
            *receipt_size.get_or_insert(fixed),
            "{label} Q={q} receipt grew"
        );
        max_bytes = max_bytes.max(len as u64);
        if Q.contains(&q) || Q.contains(&(q + 1)) {
            let actual = probe.take_counts().await;
            if q > 0 {
                let n = q + 1 - start;
                let op = if label == "file" { "UPSERT" } else { "INSERT" };
                let head_op = if label == "file" { "UPSERT" } else { "UPDATE" };
                assert_eq!(
                    actual,
                    std::collections::BTreeMap::from([
                        (("inbox_messages".into(), op.into()), n),
                        (("inbox_heads".into(), head_op.into()), n),
                    ]),
                    "{label} Q={start}..={q} durable writes"
                );
            }
            eprintln!("write-probe {label} Q={start}..={q} {actual:?}");
            start = q + 1;
        }
        if let Some(before) = before {
            let head = InboxPort::get_head(&**s.backend(), &scope, QUEUE)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                (head.rev, head.next_ordinal),
                (ordinal, ordinal + 1),
                "{label} Q={q}"
            );
            let after = s
                .backend()
                .list_inbox_messages(&scope, QUEUE, agent.as_str(), None)
                .await
                .unwrap();
            assert_eq!(after.len(), q + 1, "{label} Q={q}");
            assert!(
                after[..q] == before[..],
                "{label} Q={q} changed prior rows or order"
            );
            assert_eq!(after[q], row, "{label} Q={q}");
            eprintln!(
                "runtime-scale {label} Q={q} enqueue_us={elapsed} receipt_bytes={len} revision={}",
                head.rev
            );
        }
        // Probe the selected history in the same Session, between admissions.
        // The observer was drained just above, so this counts only the checkpoint.
        if Q.contains(&(q + 1)) {
            checkpoints
                .publish(s, label, probe, &session, q + 1, false)
                .await;
        }
    }
    report(label, "queue_receipt", timings, max_bytes);
    // Leave one more acknowledged message so close cannot reuse the last head.
    checkpoints
        .publish(s, label, probe, &session, max_prior + 1, true)
        .await;
    (agent, checkpoints)
}

async fn verify_queue(
    s: &AppStorage,
    label: &str,
    agent: &AgentId,
    checkpoints: checkpoints::Checkpoints,
) {
    let started = Instant::now();
    let (journal, selected) = reopen(s, QUEUE).await;
    let inbox = journal.load_communication(agent).await.unwrap().unwrap();
    eprintln!(
        "runtime-scale {label} Q={} cold_recovery_ms={} rss_current_peak_kib={:?}",
        inbox.pending.len(),
        started.elapsed().as_millis(),
        rss_kib()
    );
    assert_eq!(
        signature(&inbox),
        checkpoints.verify(s, label, agent, &selected).await,
        "{label} recovered queue differs from Session"
    );
    for (q, (carrier, op)) in inbox.pending.iter().zip(&inbox.receipts).enumerate() {
        assert_eq!(carrier.ordinal, q as u64 + 1, "{label} Q={q}");
        assert_eq!(
            carrier.operation_id,
            format!("queued-{q:05}"),
            "{label} Q={q}"
        );
        assert_eq!(carrier.body, BODY, "{label} Q={q}");
        assert_eq!(
            op.receipt.operation_id, carrier.operation_id,
            "{label} Q={q}"
        );
        assert_eq!(op.receipt.ordinal, carrier.ordinal, "{label} Q={q}");
        assert_eq!(op.receipt.status, DeliveryStatus::Queued, "{label} Q={q}");
    }
}

async fn check_stack(s: &AppStorage, label: &str, cursors: &[JournalCursor], depth: usize) {
    let scope = OwnerScope::new("owner").unwrap();
    let at = cursors.len() - 1 - depth;
    let head = JournalPort::get_head(&**s.backend(), &scope, HISTORY)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        head.selected,
        Some(digest(&cursors[at])),
        "{label} depth={depth}"
    );
    // Ask for one extra link to detect a stale tail as well as truncation.
    let redo = s
        .backend()
        .get_redo_stack(&scope, HISTORY, depth + 1)
        .await
        .unwrap();
    assert_eq!(redo.len(), depth, "{label} redo depth");
    assert_eq!(
        head.redo_top,
        redo.first().copied(),
        "{label} depth={depth}"
    );
    assert!(
        redo.iter()
            .copied()
            .eq(cursors[at + 1..].iter().map(digest)),
        "{label} redo order at depth={depth}"
    );
}

// Observe every move, isolating the named depths and grouping only the runs
// between them. A pop must never rewrite a link. Re-pushing a popped link
// reuses its SQL content object, while File records one new WAL link delta.
#[derive(Debug)]
enum Move {
    Push,
    Repush,
    Pop,
}

async fn check_move_writes(probe: &WriteProbe, label: &str, step: Move, depth: usize, n: usize) {
    let file = label == "file";
    let op = if file { "UPSERT" } else { "INSERT" };
    let head_op = if file { "UPSERT" } else { "UPDATE" };
    let mut expected = std::collections::BTreeMap::from([
        (("journal_commits".into(), op.into()), n),
        (("journal_heads".into(), head_op.into()), n),
    ]);
    if file && !matches!(step, Move::Pop) {
        expected.insert(("redo_links".into(), "UPSERT".into()), n);
    } else if !file && matches!(step, Move::Push) {
        expected.insert(("contents".into(), "INSERT".into()), n);
    }
    let actual = probe.take_counts().await;
    assert_eq!(actual, expected, "{label} {step:?} depth={depth} n={n}");
    eprintln!("write-probe {label} {step:?} depth={depth} n={n} {actual:?}");
}

async fn rewind(
    s: &AppStorage,
    label: &str,
    cursors: &[JournalCursor],
    expected: Digest32,
    probe: &WriteProbe,
) {
    let started = Instant::now();
    let (journal, restored) = reopen(s, HISTORY).await;
    eprintln!(
        "runtime-scale {label} H={} cold_recovery_ms={} rss_current_peak_kib={:?}",
        MAX_PRIOR + 1,
        started.elapsed().as_millis(),
        rss_kib()
    );
    assert_eq!(journal.cursor().await.as_ref(), cursors.last(), "{label}");
    assert_eq!(signature(&restored), expected, "{label} recovered history");
    drop((journal, restored));

    // Exercise the adapter's actual per-step head transaction without paying
    // for a full Context restore on every step. CreatorJournal itself performs
    // the cold redo and the branch commit once the stack is deep.
    let bridge = RuntimeJournalBackend::new(s.runtime_port(), "owner", HISTORY);
    check_stack(s, label, cursors, 0).await;
    assert!(
        probe.take_counts().await.is_empty(),
        "{label} cold restore wrote rows"
    );
    let started = Instant::now();
    let mut counted = 0;
    for depth in 1..=MAX_PRIOR {
        let at = cursors.len() - 1 - depth;
        let old = &cursors[at + 1];
        let new = &cursors[at];
        bridge
            .move_head(old.clone(), new.clone(), Travel::Undo)
            .await
            .unwrap_or_else(|e| panic!("{label} undo to depth={depth} failed: {e}"));
        if H.contains(&depth) || H.contains(&(depth + 1)) {
            check_move_writes(probe, label, Move::Push, depth, depth - counted).await;
            counted = depth;
        }
        if H.contains(&depth) {
            check_stack(s, label, cursors, depth).await;
            eprintln!(
                "runtime-scale {label} redo_depth={depth} elapsed_ms={}",
                started.elapsed().as_millis()
            );
            if depth < MAX_PRIOR {
                bridge
                    .move_head(new.clone(), old.clone(), Travel::Redo)
                    .await
                    .unwrap();
                check_move_writes(probe, label, Move::Pop, depth, 1).await;
                check_stack(s, label, cursors, depth - 1).await;
                bridge
                    .move_head(old.clone(), new.clone(), Travel::Undo)
                    .await
                    .unwrap();
                check_move_writes(probe, label, Move::Repush, depth, 1).await;
            }
        }
    }
    assert_eq!(counted, MAX_PRIOR);
}

async fn recover_and_branch(
    s: &AppStorage,
    label: &str,
    cursors: &[JournalCursor],
    probe: &WriteProbe,
) {
    check_stack(s, label, cursors, MAX_PRIOR).await;
    let (journal, recovered) = reopen(s, HISTORY).await;
    assert_eq!(recovered.context.items.len(), 2, "{label}");
    let mut next = journal.prepare_travel(Travel::Redo).await.unwrap();
    assert_eq!(next.context.items.len(), 4, "{label}");
    assert!(
        probe.take_counts().await.is_empty(),
        "{label} prepare wrote rows"
    );
    journal.recovered(next.clone()).await.unwrap();
    check_move_writes(probe, label, Move::Pop, MAX_PRIOR, 1).await;
    check_stack(s, label, cursors, MAX_PRIOR - 1).await;
    let mut ctx = Context::from_snapshot(next.context).unwrap();
    ctx.admit_user("new-branch".to_owned(), &json!({})).unwrap();
    next.context = ctx.snapshot().unwrap();
    journal
        .commit_boundary(next.clone(), NavigationBoundary::InterTurn)
        .await
        .unwrap();
    let branch = journal.cursor().await.unwrap();
    assert_eq!(
        history_node(s, &branch).await.parent_node,
        Some(digest(&cursors[2])),
        "{label}"
    );
    check_stack(s, label, std::slice::from_ref(&branch), 0).await;
    let tip = cursors.last().unwrap();
    assert_eq!(
        history_node(s, tip).await.node,
        digest(tip),
        "{label} original branch missing"
    );
    let (_, restored) = reopen(s, HISTORY).await;
    assert_eq!(signature(&restored), signature(&next), "{label} new branch");
}

async fn run<F, Fut>(label: &str, fixture: Fixture, open: F)
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = StoreResult<AppStorage>>,
{
    let s = open().await.unwrap();
    eprintln!(
        "runtime-scale {label} isolated single writer H={H:?} Q={Q:?} cap={CAP} warmup=0 rss_current_peak_kib={:?}",
        rss_kib()
    );
    let probe = WriteProbe::install(&fixture).await;
    let (cursors, history) = append_history(&s, label, &probe).await;
    let (agent, inbox) = enqueue(&s, label, &probe, MAX_PRIOR).await;
    aliases::update(&s, label, &probe, &fixture).await;
    probe.finish().await;
    s.drain().await.unwrap();
    drop(s);

    let s = open().await.unwrap();
    let probe = WriteProbe::install(&fixture).await;
    aliases::verify(&s, label, &probe, &fixture).await;
    verify_queue(&s, label, &agent, inbox).await;
    rewind(&s, label, &cursors, history, &probe).await;
    probe.finish().await;
    s.drain().await.unwrap();
    drop(s);

    let s = open().await.unwrap();
    let probe = WriteProbe::install(&fixture).await;
    recover_and_branch(&s, label, &cursors, &probe).await;
    probe.finish().await;
    s.drain().await.unwrap();
    eprintln!(
        "runtime-scale {label} complete rss_current_peak_kib={:?}",
        rss_kib()
    );
}

// Keep the same publication and cold-restore assertions in the routine suite.
#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn paused_session_checkpoints_freeze_acknowledged_inbox_prefixes_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("checkpoints.sqlite");
    let open = || AppStorage::open_sqlite(&db, "runtime", CAP).unwrap();
    let s = open();
    let probe = WriteProbe::install(&Fixture::Sqlite(db.clone())).await;
    let (agent, checkpoints) = enqueue(&s, "sqlite", &probe, 100).await;
    probe.finish().await;
    s.drain().await.unwrap();
    drop(s);

    let s = open();
    verify_queue(&s, "sqlite", &agent, checkpoints).await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-file")]
#[tokio::test]
#[ignore = "explicit scale gate with 30k durable transactions and two cold reopens"]
async fn runtime_scale_file() {
    let dir = tempfile::tempdir().unwrap();
    run("file", Fixture::File(dir.path().to_owned()), || {
        std::future::ready(AppStorage::open_file(dir.path(), "runtime", CAP))
    })
    .await;
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
#[ignore = "explicit scale gate with 30k durable transactions and two cold reopens"]
async fn runtime_scale_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runtime.sqlite");
    run("sqlite", Fixture::Sqlite(db.clone()), || {
        std::future::ready(AppStorage::open_sqlite(&db, "runtime", CAP))
    })
    .await;
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "explicit 30k-transaction scale gate requires MICROCRAB_TEST_POSTGRES_URL"]
async fn runtime_scale_postgres() {
    run_postgres(PgWorkload::HistoryAndQueue).await;
}

#[cfg(feature = "storage-postgres")]
enum PgWorkload {
    HistoryAndQueue,
    Consumption,
}

#[cfg(feature = "storage-postgres")]
async fn run_postgres(workload: PgWorkload) {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL")
        .expect("MICROCRAB_TEST_POSTGRES_URL must be set");
    let schema = format!("mc_runtime_{}", uuid::Uuid::new_v4().simple());
    let (admin, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    admin
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    let admin = Arc::new(admin);
    let fixture = Fixture::Postgres(admin.clone(), schema.clone());
    let runner_schema = schema.clone();
    let open = move || {
        AppStorage::open_postgres(super::PostgresOpenOptions {
            url: url.clone(),
            schema: runner_schema.clone(),
            namespace: "runtime".into(),
            frame_cap: CAP,
            max_conns: 8,
            read_only: false,
        })
    };
    let result = tokio::spawn(async move {
        match workload {
            PgWorkload::HistoryAndQueue => run("postgres", fixture, open).await,
            PgWorkload::Consumption => consumption::run("postgres", fixture, open, &Q).await,
        }
    })
    .await;
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    result.unwrap();
}
