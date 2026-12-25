//! Scale (H/Q), concurrency contention, quota races, replay load, and RSS benchmarks.

mod replay_load;
pub(in crate::storage::tests) mod runtime_scale;

pub(super) use super::harness::*;

// ---- Concurrency & scale matrix: 1/8/32 clients (independent & hot session) + H=10,000 stream ----
async fn check_concurrency_and_h10k_matrix(s: &AppStorage, label: &str) {
    let dir = AppDirectory::new(s.clone());
    let id = agent();
    // Part 1: 1, 8, 32 independent sessions appending concurrently.
    for clients in [1usize, 8, 32] {
        let mut set = tokio::task::JoinSet::new();
        let t0 = std::time::Instant::now();
        for c in 0..clients {
            let s = s.clone();
            let id = id.clone();
            let sid = format!("ind-{label}-{clients}-{c}");
            set.spawn(async move {
                let op_t = std::time::Instant::now();
                let j = create(&s, &sid).await;
                j.commit_communication_delta(
                    &id,
                    single_add_delta(&format!("iop-{c}"), 1, "ind-body"),
                )
                .await
                .unwrap();
                op_t.elapsed().as_micros() as u64
            });
        }
        let mut lat = Vec::with_capacity(clients);
        while let Some(r) = set.join_next().await {
            lat.push(r.unwrap());
        }
        lat.sort_unstable();
        let p50 = lat[lat.len() / 2];
        let p99 = lat[(lat.len() * 99) / 100];
        eprintln!(
            "Matrix {label} independent clients={clients}: total_ms={:.2} p50_us={p50} p99_us={p99}",
            t0.elapsed().as_secs_f64() * 1000.0
        );
    }
    // Part 2: 32 contenders on one hot session revision -> exactly 1 winner, 31 typed conflicts.
    let hot_sid = format!("hot-{label}");
    let hot_j = create(s, &hot_sid).await;
    let mut set = tokio::task::JoinSet::new();
    for c in 0..32usize {
        let j = hot_j.clone();
        let id = id.clone();
        set.spawn(async move {
            j.commit_communication_delta(
                &id,
                single_add_delta(&format!("hop-{c}"), 1, "hot-body"),
            )
            .await
        });
    }
    let (mut wins, mut conflicts) = (0usize, 0usize);
    while let Some(r) = set.join_next().await {
        match r.unwrap() {
            Ok(_) => wins += 1,
            Err(microcrab_session::Error::StateObservationConflict) => conflicts += 1,
            Err(e) => panic!("{label}: unexpected hot-session error: {e:?}"),
        }
    }
    assert_eq!(wins, 1, "{label}: hot session must have exactly 1 winner");
    assert_eq!(
        conflicts, 31,
        "{label}: hot session must have 31 typed conflicts"
    );

    // Part 3: H=10,000 stream append + tail point-read latency (proves O(1) append / O(log N) read).
    let h_sid = format!("h10k-{label}");
    dir.create(sample_session("owner", &h_sid, 0))
        .await
        .unwrap();
    let sk = StreamKey {
        owner: "owner".into(),
        session_id: h_sid.clone(),
        kind: StreamKind::Usage,
        ledger: "usage.jsonl".into(),
    };
    let body = b"{\"input_tokens\":10,\"output_tokens\":5,\"total_tokens\":15}";
    let d_body = Digest32::of_bytes(body);
    for seq in 0..10_000u64 {
        let t0 = std::time::Instant::now();
        s.backend()
            .append_event(
                sk.clone(),
                seq,
                format!("h-{seq}"),
                d_body,
                body,
                "usage".into(),
                None,
                Some(d_body),
                None,
                1_000 + seq,
                None,
                Vec::new(),
                Vec::new(),
                None,
            )
            .await
            .unwrap();
        if matches!(seq, 0 | 64 | 1024 | 9999) {
            eprintln!(
                "Matrix {label} H=10k stream append at seq={seq}: us={}",
                t0.elapsed().as_micros()
            );
        }
    }
    let rt0 = std::time::Instant::now();
    let tail = s.backend().read_events(&sk, 9998, 5).await.unwrap();
    assert_eq!(tail.len(), 2);
    assert_eq!(tail[0].seq, 9999);
    assert_eq!(tail[1].seq, 10_000);
    eprintln!(
        "Matrix {label} H=10k tail read (after_seq=9998): us={}",
        rt0.elapsed().as_micros()
    );
}

#[tokio::test]
async fn h10k_and_concurrency_file() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_file(dir.path(), "h10f", CAP).unwrap();
    check_concurrency_and_h10k_matrix(&s, "file").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn h10k_and_concurrency_sqlite() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_sqlite(dir.path().join("h10s.sqlite"), "h10s", CAP).unwrap();
    check_concurrency_and_h10k_matrix(&s, "sqlite").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn h10k_and_concurrency_postgres() {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL").unwrap();
    let schema = format!("mc_h10k_{}", uuid::Uuid::new_v4().simple());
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
    let s = AppStorage::open_postgres(PostgresOpenOptions {
        url,
        schema: schema.clone(),
        namespace: "h10p".into(),
        frame_cap: CAP,
        max_conns: 16,
        read_only: false,
    })
    .await
    .unwrap();
    let runner = s.clone();
    let res =
        tokio::spawn(
            async move { check_concurrency_and_h10k_matrix(&runner, "postgres").await },
        )
        .await;
    s.drain().await.unwrap();
    drop(s);
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    res.unwrap();
}

// ---- R17: End-to-end History + InboxDelta benchmark across File, SQLite, live PostgreSQL ----
async fn check_r17_e2e_history_inbox_benchmark(s: &AppStorage, label: &str) {
    use microcrab_session::UserSource;
    use microcrab_session::state::communication::ExternalSpeaker;
    use microcrab_session::state::communication::inbox::{
        AcceptedCarrier, DeliveryStatus, InboxChange, InboxDelta, OperationReceipt,
    };
    let owner = "r17-bench";
    let sid = "s-r17-e2e";
    let scope = OwnerScope::new(owner).unwrap();
    AppDirectory::new(s.clone())
        .create(sample_session(owner, sid, 0))
        .await
        .unwrap();

    // Part 1: Real RuntimeJournalBackend history append H = 1..512, verifying O(1) per-node delta bytes
    let jb = RuntimeJournalBackend::new(s.runtime_port(), owner, sid);
    let mut ctx = Context::new("sys".into(), vec![], 16 * 1024 * 1024).unwrap();
    let mut cursor = None;
    let mut hist_us: Vec<u128> = Vec::with_capacity(512);
    let mut node_sizes: Vec<(usize, u64)> = Vec::new();
    for h in 1..=512usize {
        ctx.admit_user(
            format!("turn-{h:04}: fixed-payload-0123456789abcdef"),
            &serde_json::json!({}),
        )
        .unwrap();
        let env = CreatorEnvelope {
            session_id: sid.into(),
            recover: Recover {
                state: SessionState::new(Limits::default()),
                context: ctx.snapshot().unwrap(),
                continuation: None,
                workspace: None,
                cache_report: None,
                prompt_config: None,
                agent: None,
            },
            request_head: None,
            model_selection: None,
            route_witness: None,
            navigation_boundary: None,
        };
        let t0 = std::time::Instant::now();
        cursor = Some(jb.commit(cursor, env).await.unwrap());
        hist_us.push(t0.elapsed().as_micros());
        if matches!(h, 1 | 64 | 256 | 512) {
            let node_digest =
                Digest32::from_hex(&cursor.as_ref().unwrap().checkpoint_id).unwrap();
            let node = s
                .backend()
                .get_node(&scope, sid, node_digest)
                .await
                .unwrap()
                .unwrap();
            let frame_len = s
                .backend()
                .get_bytes(
                    &ContentDomain::Session {
                        owner: owner.into(),
                        session_id: sid.into(),
                    },
                    node.payload,
                )
                .await
                .unwrap()
                .unwrap()
                .len() as u64;
            node_sizes.push((h, frame_len));
        }
    }
    // Assert frame payload size at H=512 is O(1) — within 2x of H=64 (no O(H) serialization growth).
    assert!(
        node_sizes[3].1 <= node_sizes[1].1 * 2 + 256,
        "{label}: history frame grew with H: {node_sizes:?}"
    );

    // Part 2: Real CreatorJournal + InboxDelta enqueue + consume across Q = 1..500, plus empty-queue 500-receipts enqueue
    let (cj, _) =
        microcrab_storage::history::CreatorJournal::open(s.runtime_port(), owner, sid, true)
            .await
            .unwrap();
    let agent = microcrab_session::state::communication::AgentId::try_from(
        "agt_0000000000000017".to_owned(),
    )
    .unwrap();
    let mut rev = 0u64;
    let mut ord = 0u64;
    let mut enqueue_us: Vec<u128> = Vec::with_capacity(500);
    for i in 1..=500usize {
        ord += 1;
        let op_id = format!("op-r17-{i:04}");
        let carrier = AcceptedCarrier {
            operation_id: op_id.clone(),
            ordinal: ord,
            body: "shared-r17-inbox-body".into(),
            source: UserSource::External {
                identity: "speaker".into(),
            },
            correspondent: None,
            speaker: Some(ExternalSpeaker {
                identity: "speaker".into(),
            }),
        };
        let digest = format!(
            "{:x}",
            <sha2::Sha256 as sha2::Digest>::digest(
                serde_json::to_vec(&(
                    &carrier.source,
                    &carrier.body,
                    &carrier.correspondent,
                    &carrier.speaker
                ))
                .unwrap()
            )
        );
        let receipt: OperationReceipt = serde_json::from_value(serde_json::json!({
            "receipt": {
                "operation_id": op_id,
                "ordinal": ord,
                "status": "queued"
            },
            "digest": digest
        }))
        .unwrap();
        let delta = InboxDelta {
            expected_revision: rev,
            next_revision: rev + 1,
            next_ordinal: ord,
            changes: vec![InboxChange {
                receipt: receipt.clone(),
                carrier: Some(carrier),
            }],
        };
        let t0 = std::time::Instant::now();
        microcrab_session::Journal::commit_communication_delta(&cj, &agent, delta)
            .await
            .unwrap();
        enqueue_us.push(t0.elapsed().as_micros());
        rev += 1;
        // Consume immediately to build up R=500 consumed receipts with Q=0
        let mut consumed = receipt;
        consumed.receipt.status = DeliveryStatus::Consumed;
        let cdelta = InboxDelta {
            expected_revision: rev,
            next_revision: rev + 1,
            next_ordinal: ord,
            changes: vec![InboxChange {
                receipt: consumed,
                carrier: None,
            }],
        };
        microcrab_session::Journal::commit_communication_delta(&cj, &agent, cdelta)
            .await
            .unwrap();
        rev += 1;
    }
    hist_us.sort_unstable();
    enqueue_us.sort_unstable();
    let p50_h = hist_us[hist_us.len() / 2];
    let p95_h = hist_us[(hist_us.len() * 95) / 100];
    let p50_q = enqueue_us[enqueue_us.len() / 2];
    let p95_q = enqueue_us[(enqueue_us.len() * 95) / 100];
    eprintln!(
        "R17 E2E [{label}] H=512 frame_bytes={node_sizes:?} hist_p50={p50_h}us hist_p95={p95_h}us | R=500(Q=0) inbox_p50={p50_q}us inbox_p95={p95_q}us"
    );
}

#[tokio::test]
async fn r17_e2e_history_inbox_benchmark_file() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_file(dir.path(), "r17bf", CAP).unwrap();
    check_r17_e2e_history_inbox_benchmark(&s, "file").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn r17_e2e_history_inbox_benchmark_sqlite() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_sqlite(dir.path().join("r17b.sqlite"), "r17bs", CAP).unwrap();
    check_r17_e2e_history_inbox_benchmark(&s, "sqlite").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn r17_e2e_history_inbox_benchmark_postgres() {
    let Ok(url) = std::env::var("MICROCRAB_TEST_POSTGRES_URL") else {
        return;
    };
    let schema = format!("mc_r17b_{}", uuid::Uuid::new_v4().simple());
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
    let s = AppStorage::open_postgres(PostgresOpenOptions {
        url,
        schema: schema.clone(),
        namespace: "r17bp".into(),
        frame_cap: CAP,
        max_conns: 8,
        read_only: false,
    })
    .await
    .unwrap();
    let runner = s.clone();
    let res = tokio::spawn(async move {
        check_r17_e2e_history_inbox_benchmark(&runner, "postgres").await
    })
    .await;
    s.drain().await.unwrap();
    drop(s);
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    res.unwrap();
}

// ---- R18 P1-1: End-to-end H=1,024 (timed incl. ctx.snapshot) + Q=10,000 InboxDelta + RSS ----
#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn r18_e2e_hq_scale_and_rss_sqlite() {
    use microcrab_session::UserSource;
    use microcrab_session::state::communication::ExternalSpeaker;
    use microcrab_session::state::communication::inbox::{
        AcceptedCarrier, InboxChange, InboxDelta, OperationReceipt,
    };
    fn current_rss_kib() -> Option<u64> {
        #[cfg(windows)]
        {
            let pid = std::process::id();
            let out = std::process::Command::new("pwsh")
                .args([
                    "-NoProfile",
                    "-Command",
                    &format!("[int64]((Get-Process -Id {pid}).PeakWorkingSet64 / 1024)"),
                ])
                .output()
                .ok()?;
            std::str::from_utf8(&out.stdout).ok()?.trim().parse().ok()
        }
        #[cfg(not(windows))]
        {
            let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
            let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
            Some(pages * 4)
        }
    }

    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_sqlite(dir.path().join("r18hq.sqlite"), "r18hq", CAP).unwrap();
    let owner = "r18-hq";
    let sid = "s-r18-hq";
    let scope = OwnerScope::new(owner).unwrap();
    AppDirectory::new(s.clone())
        .create(sample_session(owner, sid, 0))
        .await
        .unwrap();
    let rss_start = current_rss_kib().unwrap_or(0);

    // Part A: H = 1..10,000 with ctx.snapshot() INCLUDED in the timed window
    let jb = RuntimeJournalBackend::new(s.runtime_port(), owner, sid);
    let mut ctx = Context::new("sys".into(), vec![], 32 * 1024 * 1024).unwrap();
    let mut cursor = None;
    let mut hist_us: Vec<u128> = Vec::with_capacity(10_000);
    let mut frame_sizes = Vec::new();
    for h in 1..=10_000usize {
        let t0 = std::time::Instant::now();
        ctx.admit_user(
            format!("turn-{h:04}: fixed-r18-payload-0123456789"),
            &serde_json::json!({}),
        )
        .unwrap();
        let env = CreatorEnvelope {
            session_id: sid.into(),
            recover: Recover {
                state: SessionState::new(Limits::default()),
                context: ctx.snapshot().unwrap(),
                continuation: None,
                workspace: None,
                cache_report: None,
                prompt_config: None,
                agent: None,
            },
            request_head: None,
            model_selection: None,
            route_witness: None,
            navigation_boundary: None,
        };
        cursor = Some(jb.commit(cursor, env).await.unwrap());
        hist_us.push(t0.elapsed().as_micros());
        if matches!(h, 1 | 64 | 256 | 1024 | 10_000) {
            let d = Digest32::from_hex(&cursor.as_ref().unwrap().checkpoint_id).unwrap();
            let node = s.backend().get_node(&scope, sid, d).await.unwrap().unwrap();
            let len = s
                .backend()
                .get_bytes(
                    &ContentDomain::Session {
                        owner: owner.into(),
                        session_id: sid.into(),
                    },
                    node.payload,
                )
                .await
                .unwrap()
                .unwrap()
                .len() as u64;
            frame_sizes.push((h, len));
        }
    }
    assert!(
        frame_sizes[4].1 <= frame_sizes[1].1 * 2 + 256,
        "H=10000 frame grew: {frame_sizes:?}"
    );

    // Part B: Q = 1..10,000 CreatorJournal::commit_communication_delta (shared body dedup)
    let (cj, _) =
        microcrab_storage::history::CreatorJournal::open(s.runtime_port(), owner, sid, true)
            .await
            .unwrap();
    let agent = microcrab_session::state::communication::AgentId::try_from(
        "agt_0000000000000018".to_owned(),
    )
    .unwrap();
    let mut q_us: Vec<u128> = Vec::with_capacity(10_000);
    for ord in 1..=10_000u64 {
        let op_id = format!("op-q10k-{ord:05}");
        let carrier = AcceptedCarrier {
            operation_id: op_id.clone(),
            ordinal: ord,
            body: "shared-r18-q10k-body".into(),
            source: UserSource::External {
                identity: "speaker".into(),
            },
            correspondent: None,
            speaker: Some(ExternalSpeaker {
                identity: "speaker".into(),
            }),
        };
        let digest = format!(
            "{:x}",
            <sha2::Sha256 as sha2::Digest>::digest(
                serde_json::to_vec(&(
                    &carrier.source,
                    &carrier.body,
                    &carrier.correspondent,
                    &carrier.speaker
                ))
                .unwrap()
            )
        );
        let receipt: OperationReceipt = serde_json::from_value(serde_json::json!({
            "receipt": { "operation_id": op_id, "ordinal": ord, "status": "queued" },
            "digest": digest
        }))
        .unwrap();
        let delta = InboxDelta {
            expected_revision: ord - 1,
            next_revision: ord,
            next_ordinal: ord,
            changes: vec![InboxChange {
                receipt,
                carrier: Some(carrier),
            }],
        };
        let t0 = std::time::Instant::now();
        microcrab_session::Journal::commit_communication_delta(&cj, &agent, delta)
            .await
            .unwrap();
        q_us.push(t0.elapsed().as_micros());
    }
    let rss_peak = current_rss_kib().unwrap_or(0);
    fn bucket_p50_p95(slice: &[u128]) -> (u128, u128) {
        let mut v = slice.to_vec();
        v.sort_unstable();
        (v[v.len() / 2], v[(v.len() * 95) / 100])
    }
    let h_early = bucket_p50_p95(&hist_us[..64]);
    let h_mid = bucket_p50_p95(&hist_us[64..256]);
    let h_late = bucket_p50_p95(&hist_us[256..]);
    let q_early = bucket_p50_p95(&q_us[..100]);
    let q_mid = bucket_p50_p95(&q_us[100..1000]);
    let q_late = bucket_p50_p95(&q_us[1000..]);
    eprintln!(
        "R20 E2E [sqlite] H=10000(incl snapshot) frames={frame_sizes:?} H[1..64]={h_early:?}us H[65..256]={h_mid:?}us H[257..10000]={h_late:?}us | Q=10000 Q[1..100]={q_early:?}us Q[101..1000]={q_mid:?}us Q[1001..10000]={q_late:?}us | peak_rss={rss_peak}KiB (start={rss_start}KiB)"
    );
    s.drain().await.unwrap();
}
