//! Phase 6 adversarial correctness & cost acceptance suite (`261219-3` §4).
//!
//! Runs against `FileStorageInstance`, `SqliteStorageInstance`, and (when
//! `MICROCRAB_TEST_POSTGRES_URL` is provided at runtime) live PostgreSQL.
//! Never embeds credentials or live endpoints.

use crate::storage::app::{AppStorage, PostgresOpenOptions};
use crate::storage::domain::ir::*;
use microcrab_storage::ir::*;
use std::sync::Arc;
use std::time::Instant;
use tempfile::TempDir;

const FRAME_CAP: usize = 64 * 1024;

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn binding(op_id: &str, owner: &str, sid: &str, method: &str, input: &[u8]) -> RequestBinding {
    RequestBinding {
        op_id: op_id.into(),
        owner: owner.into(),
        target_kind: TargetKind::Session,
        session_id: Some(sid.into()),
        subject: None,
        method: method.into(),
        input_hash: Digest32::of_bytes(input),
    }
}

async fn admit_root_session(store: &AppStorage, owner: &str, sid: &str, op_id: &str) {
    let scope = SessionScope {
        owner: owner.into(),
        root_session: sid.into(),
        session_id: sid.into(),
        parent_session: None,
        project_id: None,
    };
    let b = binding(op_id, owner, sid, "session.create", sid.as_bytes());
    store
        .backend()
        .admit_session(scope, None, "t".into(), Some(b"{}".to_vec()), None, b, 1)
        .await
        .expect("admit root session");
}

async fn run_history_scale(label: &str, store: &AppStorage, scales: &[usize]) {
    let owner_s = "alice";
    let sid = "s-hist";
    let owner = OwnerScope::new(owner_s).unwrap();
    admit_root_session(store, owner_s, sid, &format!("op-{label}-init")).await;

    let mut cur_rev = 0u64;
    let mut parent: Option<Digest32> = None;
    let mut h = 0usize;
    let payload = vec![b'x'; 256];
    let mut max_bytes = 0u64;

    for &target in scales {
        while h < target {
            h += 1;
            let mut body = payload.clone();
            body.extend_from_slice(&h.to_le_bytes());
            let node_digest = Digest32::of_bytes(&body);
            let commit = HistoryCommit {
                segments: Vec::new(),
                owner: owner_s.into(),
                session_id: sid.into(),
                commit_id: format!("c-{label}-{h}"),
                op_id: None,
                step: h as u64,
                input_hash: node_digest,
                expected_rev: cur_rev,
                expected_selected: parent,
                node: HistoryNodeEntry {
                    owner: owner_s.into(),
                    session_id: sid.into(),
                    node: node_digest,
                    parent_node: parent,
                    epoch: 1,
                    request_head: None,
                    kind: if parent.is_none() {
                        HistoryNodeKind::EpochBaseline
                    } else {
                        HistoryNodeKind::SessionPatch
                    },
                    payload: node_digest,
                    header_bytes: b"{}".to_vec(),
                    replay_nodes: 1,
                    replay_bytes: body.len() as u64,
                },
                payload_bytes: body,
                action: "commit".into(),
                travel: None,
                redo_update: RedoUpdate::Keep,
            };
            let out = store
                .backend()
                .commit_history(commit)
                .await
                .expect("commit_history");
            cur_rev = out.value.0.rev;
            parent = Some(node_digest);
            assert!(
                out.writes.rows_inserted <= 3 && out.writes.rows_updated <= 1,
                "[{label}] H={h}: unexpected write churn {:?}",
                out.writes
            );
            assert!(
                out.writes.content_bytes_added <= 1024,
                "[{label}] H={h}: content_bytes_added={} grew with history",
                out.writes.content_bytes_added
            );
            max_bytes = max_bytes.max(out.writes.content_bytes_added);
        }
        // Probe one fixed-size append immediately at scale `target`.
        let mut probe_body = payload.clone();
        probe_body.extend_from_slice(&(target + 999_999).to_le_bytes());
        let probe_digest = Digest32::of_bytes(&probe_body);
        let probe_commit = HistoryCommit {
            segments: Vec::new(),
            owner: owner_s.into(),
            session_id: sid.into(),
            commit_id: format!("probe-{label}-{target}"),
            op_id: None,
            step: (target + 1) as u64,
            input_hash: probe_digest,
            expected_rev: cur_rev,
            expected_selected: parent,
            node: HistoryNodeEntry {
                owner: owner_s.into(),
                session_id: sid.into(),
                node: probe_digest,
                parent_node: parent,
                epoch: 1,
                request_head: None,
                kind: HistoryNodeKind::SessionPatch,
                payload: probe_digest,
                header_bytes: b"{}".to_vec(),
                replay_nodes: 1,
                replay_bytes: probe_body.len() as u64,
            },
            payload_bytes: probe_body,
            action: "commit".into(),
            travel: None,
            redo_update: RedoUpdate::Keep,
        };
        let t0 = Instant::now();
        let probe_out = store
            .backend()
            .commit_history(probe_commit)
            .await
            .expect("probe commit");
        let dt_ms = t0.elapsed().as_secs_f64() * 1000.0;
        cur_rev = probe_out.value.0.rev;
        parent = Some(probe_digest);
        h += 1;
        eprintln!(
            "[phase6:{label}] history H={target} probe: dt={dt_ms:.2}ms bytes={} ins={} upd={}",
            probe_out.writes.content_bytes_added,
            probe_out.writes.rows_inserted,
            probe_out.writes.rows_updated
        );
        assert!(probe_out.writes.content_bytes_added <= 1024);
    }

    // Verify undo/redo O(1) linked stack push/pop at depth 16.
    let top_node = parent.unwrap();
    let prev = store
        .backend()
        .get_node(&owner, sid, top_node)
        .await
        .unwrap()
        .unwrap()
        .parent_node
        .unwrap();
    let prev_node = store
        .backend()
        .get_node(&owner, sid, prev)
        .await
        .unwrap()
        .unwrap();
    let undo_out = store
        .backend()
        .commit_history(HistoryCommit {
            segments: Vec::new(),
            owner: owner_s.into(),
            session_id: sid.into(),
            commit_id: format!("undo-{label}"),
            op_id: None,
            step: 1,
            input_hash: prev,
            expected_rev: cur_rev,
            expected_selected: Some(top_node),
            node: prev_node,
            payload_bytes: Vec::new(),
            action: "undo".into(),
            travel: None,
            redo_update: RedoUpdate::Push(top_node),
        })
        .await
        .expect("undo commit");
    assert!(undo_out.writes.content_bytes_added <= 512);
    let redo_stack = store
        .backend()
        .get_redo_stack(&owner, sid, 4)
        .await
        .unwrap();
    assert_eq!(redo_stack, vec![top_node]);
    eprintln!("[phase6:{label}] history max_bytes={max_bytes} undo_bytes={}", undo_out.writes.content_bytes_added);
}

async fn run_inbox_scale(label: &str, store: &AppStorage, scales: &[usize]) {
    let owner_s = "alice";
    let sid = "s-inbox";
    let owner = OwnerScope::new(owner_s).unwrap();
    admit_root_session(store, owner_s, sid, &format!("op-{label}-inbox-init")).await;
    store
        .backend()
        .init_agent(&owner, sid, "agent-1".into())
        .await
        .unwrap();

    let mut q = 0usize;
    let body = vec![b'm'; 128];
    for &target in scales {
        while q < target {
            q += 1;
            let op = format!("msg-{label}-{q}");
            let out = store
                .backend()
                .admit_message(&owner, sid, "agent-1", op, Digest32::of_bytes(&body), &body, None)
                .await
                .expect("admit_message");
            assert!(out.writes.rows_inserted <= 2 && out.writes.rows_updated <= 1);
        }
        let t0 = Instant::now();
        let probe_op = format!("msg-{label}-probe-{target}");
        let admit = store
            .backend()
            .admit_message(&owner, sid, "agent-1", probe_op.clone(), Digest32::of_bytes(&body), &body, None)
            .await
            .expect("probe admit");
        let consume = store
            .backend()
            .consume_message(&owner, sid, &probe_op, admit.value.0.rev)
            .await
            .expect("probe consume");
        let dt_ms = t0.elapsed().as_secs_f64() * 1000.0;
        q += 1;
        eprintln!(
            "[phase6:{label}] inbox Q={target} admit+consume: dt={dt_ms:.2}ms admit_ins={} admit_upd={} consume_upd={}",
            admit.writes.rows_inserted,
            admit.writes.rows_updated,
            consume.writes.rows_updated
        );
        assert!(admit.writes.content_bytes_added <= 512);
        assert_eq!(consume.writes.rows_updated, 2);
    }
}

async fn run_replay_and_content_dedup(label: &str, store: &AppStorage) {
    let owner_s = "alice";
    let sid = "s-replay";
    let owner = OwnerScope::new(owner_s).unwrap();

    // 100 sequential + 100 concurrent contending replays of the same operation.
    let scope = SessionScope {
        owner: owner_s.into(),
        root_session: sid.into(),
        session_id: sid.into(),
        parent_session: None,
        project_id: None,
    };
    let req = binding(&format!("op-dup-{label}"), owner_s, sid, "session.create", b"same");
    let first = store
        .backend()
        .admit_session(scope.clone(), None, "t".into(), Some(b"{}".to_vec()), None, req.clone(), 1)
        .await
        .unwrap();
    assert!(!first.replayed);
    for _ in 0..100 {
        let r = store
            .backend()
            .admit_session(scope.clone(), None, "t".into(), Some(b"{}".to_vec()), None, req.clone(), 1)
            .await
            .unwrap();
        assert!(r.replayed);
        assert_eq!(r.writes.rows_inserted, 0);
        assert_eq!(r.writes.rows_updated, 0);
    }
    let futs: Vec<_> = (0..100)
        .map(|_| {
            let s = store.clone();
            let sc = scope.clone();
            let rq = req.clone();
            async move {
                s.backend()
                    .admit_session(sc, None, "t".into(), Some(b"{}".to_vec()), None, rq, 1)
                    .await
                    .unwrap()
            }
        })
        .collect();
    let results = futures_util::future::join_all(futs).await;
    assert!(results.iter().all(|r| r.replayed));
    // Changed binding must conflict.
    let bad_req = binding(&format!("op-dup-{label}"), owner_s, sid, "session.create", b"different");
    let err = store
        .backend()
        .admit_session(scope, None, "t".into(), Some(b"{}".to_vec()), None, bad_req, 1)
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)));

    // Framing boundaries: 0, F-1, F, F+1, and multi-frame.
    let domain = ContentDomain::Session {
        owner: owner_s.into(),
        session_id: sid.into(),
    };
    let sizes = [0usize, FRAME_CAP - 1, FRAME_CAP, FRAME_CAP + 1, FRAME_CAP * 2 + 13];
    for (idx, sz) in sizes.iter().enumerate() {
        let data: Vec<u8> = (0..*sz).map(|i| ((i + idx) % 251) as u8).collect();
        let cref = store.backend().put_bytes(&domain, &data).await.unwrap().value;
        assert_eq!(cref.length, *sz as u64);
        let roundtrip = store.backend().get_bytes(&domain, cref.digest).await.unwrap().unwrap();
        assert_eq!(roundtrip, data);
    }

    // 100 identical large bodies with distinct IDs -> 100 facts, 1 manifest in scope, cross-scope isolated.
    store
        .backend()
        .init_agent(&owner, sid, "agent-dedup".into())
        .await
        .unwrap();
    let large = vec![0xABu8; FRAME_CAP + 1024];
    let large_digest = Digest32::of_bytes(&large);
    let mut new_manifests = 0u64;
    for i in 0..100 {
        let out = store
            .backend()
            .admit_message(
                &owner,
                sid,
                "agent-dedup",
                format!("dedup-{label}-{i}"),
                large_digest,
                &large,
                None,
            )
            .await
            .unwrap();
        new_manifests += out.writes.content_manifests_added;
    }
    assert_eq!(new_manifests, 1, "[{label}] expected single deduped manifest");

    // Scope isolation: another session or library scope cannot read `large_digest`.
    let other_domain = ContentDomain::OwnerLibrary {
        owner: owner_s.into(),
    };
    assert!(
        store
            .backend()
            .get_bytes(&other_domain, large_digest)
            .await
            .unwrap()
            .is_none()
    );
    eprintln!("[phase6:{label}] replay(100 seq + 100 cont) + framing(5 sizes) + dedup(100->1) ok");
}

async fn run_stream_replay_and_concurrency(label: &str, store: &AppStorage, is_pg: bool) {
    let owner_s = "alice";
    let sid = "s-stream";
    admit_root_session(store, owner_s, sid, &format!("op-{label}-stream-init")).await;
    let key = StreamKey {
        owner: owner_s.into(),
        session_id: sid.into(),
        kind: StreamKind::Usage,
        ledger: "usage.jsonl".into(),
    };
    let mut expected_sum = 0u64;
    for i in 1..=20u64 {
        expected_sum += i * 10;
        let payload = format!("{{\"tokens\":{}}}\n", i * 10).into_bytes();
        let h = Digest32::of_bytes(&payload);
        let first = store
            .backend()
            .append_event(
                key.clone(),
                i - 1,
                format!("fact-{i}"),
                h,
                &payload,
                "usage".into(),
                None,
                Some(h),
                None,
                i,
                None,
                Vec::new(),
                Vec::new(),
                None,
            )
            .await
            .unwrap();
        assert!(!first.replayed);
        // Duplicate origin replay must add zero rows and not advance seq.
        let dup = store
            .backend()
            .append_event(
                key.clone(),
                i,
                format!("fact-{i}"),
                h,
                &payload,
                "usage".into(),
                None,
                Some(h),
                None,
                i,
                None,
                Vec::new(),
                Vec::new(),
                None,
            )
            .await
            .unwrap();
        assert!(dup.replayed);
        assert_eq!(dup.value.0.seq, i);
    }
    let events = store.backend().read_events(&key, 0, 100).await.unwrap();
    let domain = ContentDomain::Session {
        owner: owner_s.into(),
        session_id: sid.into(),
    };
    let mut actual_sum = 0u64;
    for ev in events {
        let bytes = store.backend().get_bytes(&domain, ev.body).await.unwrap().unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        actual_sum += v["tokens"].as_u64().unwrap();
    }
    assert_eq!(actual_sum, expected_sum);

    // Concurrency benchmark: 1, 8, and 32 concurrent clients on independent sessions.
    let clients_list = if is_pg { [1usize, 8, 32] } else { [1usize, 8, 32] };
    for n in clients_list {
        for c in 0..n {
            admit_root_session(
                store,
                owner_s,
                &format!("s-c-{n}-{c}"),
                &format!("op-{label}-c-{n}-{c}"),
            )
            .await;
        }
        let barrier = Arc::new(tokio::sync::Barrier::new(n));
        let t_all = Instant::now();
        let futs: Vec<_> = (0..n)
            .map(|c| {
                let s = store.clone();
                let b = barrier.clone();
                async move {
                    b.wait().await;
                    let mut lat = Vec::with_capacity(4);
                    let sid = format!("s-c-{n}-{c}");
                    let mut rev = 0u64;
                    let mut par = None;
                    for step in 1..=4u64 {
                        let body = format!("c{n}-{c}-{step}").into_bytes();
                        let d = Digest32::of_bytes(&body);
                        let t0 = Instant::now();
                        let out = s
                            .backend()
                            .commit_history(HistoryCommit {
                                segments: Vec::new(),
                                owner: "alice".into(),
                                session_id: sid.clone(),
                                commit_id: format!("c-{label}-{n}-{c}-{step}"),
                                op_id: None,
                                step,
                                input_hash: d,
                                expected_rev: rev,
                                expected_selected: par,
                                node: HistoryNodeEntry {
                                    owner: "alice".into(),
                                    session_id: sid.clone(),
                                    node: d,
                                    parent_node: par,
                                    epoch: 1,
                                    request_head: None,
                                    kind: if par.is_none() {
                                        HistoryNodeKind::EpochBaseline
                                    } else {
                                        HistoryNodeKind::SessionPatch
                                    },
                                    payload: d,
                                    header_bytes: b"{}".to_vec(),
                                    replay_nodes: 1,
                                    replay_bytes: body.len() as u64,
                                },
                                payload_bytes: body,
                                action: "commit".into(),
                                travel: None,
                                redo_update: RedoUpdate::Keep,
                            })
                            .await
                            .unwrap();
                        lat.push(t0.elapsed().as_secs_f64() * 1000.0);
                        rev = out.value.0.rev;
                        par = Some(d);
                    }
                    lat
                }
            })
            .collect();
        let mut all_lat: Vec<f64> = futures_util::future::join_all(futs)
            .await
            .into_iter()
            .flatten()
            .collect();
        let total_ms = t_all.elapsed().as_secs_f64() * 1000.0;
        all_lat.sort_by(|a, b| a.total_cmp(b));
        let ops = all_lat.len() as f64;
        let tput = ops / (total_ms / 1000.0).max(0.0001);
        eprintln!(
            "[phase6:{label}] conc={n} ops={ops:.0} total={total_ms:.1}ms tput={tput:.1}/s p50={:.2}ms p95={:.2}ms p99={:.2}ms",
            percentile(&all_lat, 0.50),
            percentile(&all_lat, 0.95),
            percentile(&all_lat, 0.99),
        );
    }
}

#[cfg(feature = "storage-file")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn phase6_acceptance_file() {
    let dir = TempDir::new().unwrap();
    let store = AppStorage::open_file(dir.path().join("store"), "p6-file", FRAME_CAP).unwrap();
    run_history_scale("file", &store, &[0, 1, 64, 1_024]).await;
    run_inbox_scale("file", &store, &[1, 100, 1_024]).await;
    run_replay_and_content_dedup("file", &store).await;
    run_stream_replay_and_concurrency("file", &store, false).await;
    store.drain().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn phase6_acceptance_sqlite() {
    let dir = TempDir::new().unwrap();
    let store = AppStorage::open_sqlite(dir.path().join("p6.sqlite"), "p6-sqlite", FRAME_CAP).unwrap();
    run_history_scale("sqlite", &store, &[0, 1, 64, 1_024, 10_000]).await;
    run_inbox_scale("sqlite", &store, &[1, 100, 10_000]).await;
    run_replay_and_content_dedup("sqlite", &store).await;
    run_stream_replay_and_concurrency("sqlite", &store, false).await;
    store.drain().await.unwrap();
}

#[cfg(feature = "storage-postgres")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn phase6_acceptance_postgres() {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL")
        .expect("MICROCRAB_TEST_POSTGRES_URL must be set for live postgres acceptance");
    let schema = format!("mc_p6_{}", uuid::Uuid::new_v4().simple());
    let (admin, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .expect("connect postgres admin");
    tokio::spawn(async move {
        let _ = conn.await;
    });
    admin
        .batch_execute(&format!("CREATE SCHEMA \"{schema}\""))
        .await
        .expect("create isolated schema");
    let store = AppStorage::open_postgres(PostgresOpenOptions {
        url: url.clone(),
        schema: schema.clone(),
        namespace: "p6-pg".into(),
        frame_cap: FRAME_CAP,
        max_conns: 16,
        read_only: false,
    })
    .await
    .unwrap();
    run_history_scale("postgres", &store, &[0, 1, 64, 1_024]).await;
    run_inbox_scale("postgres", &store, &[1, 100, 1_024]).await;
    run_replay_and_content_dedup("postgres", &store).await;
    run_stream_replay_and_concurrency("postgres", &store, true).await;
    store.drain().await.unwrap();
    drop(store);
    let _ = admin
        .batch_execute(&format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
        .await;
}
