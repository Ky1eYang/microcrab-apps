use super::*;
use crate::storage::app::AppStorage;
use crate::storage::schema::SCHEMA_FORMAT_VERSION;
use microcrab_storage::ir::InstanceAuthority as _;
use tempfile::TempDir;

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn sqlite_probe_is_zero_write_and_atomic_bind_picks_one_winner() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("business.sqlite");
    let target = BusinessTarget::Sqlite {
        db_path: db_path.clone(),
    };
    let inst_a = Uuid::new_v4();
    let inst_b = Uuid::new_v4();
    let receipt_a = TargetReceipt {
        installation_id: inst_a,
        binding_id: Uuid::new_v4(),
        operation_id: Uuid::new_v4(),
    };
    let receipt_b = TargetReceipt {
        installation_id: inst_b,
        binding_id: Uuid::new_v4(),
        operation_id: Uuid::new_v4(),
    };

    // Probing a missing DB returns Empty and creates zero files.
    let probe_empty = probe_target(&target, inst_a, None, "ns-a").await;
    assert_eq!(probe_empty.classification, ProbeClassification::Empty);
    assert!(probe_empty.reachable);
    assert!(!db_path.exists());

    // Race two installations concurrently against one empty SQLite target.
    let t_a = db_path.clone();
    let t_b = db_path.clone();
    let (res_a, res_b) = tokio::join!(
        tokio::task::spawn_blocking(move || bind_sqlite(&t_a, &receipt_a, "ns-a")),
        tokio::task::spawn_blocking(move || bind_sqlite(&t_b, &receipt_b, "ns-b"))
    );
    let outcomes = [res_a.unwrap(), res_b.unwrap()];
    let winners = outcomes.iter().filter(|r| r.is_ok()).count();
    let losers = outcomes.iter().filter(|r| r.is_err()).count();
    assert_eq!(winners, 1, "exactly one racer may bind an empty sqlite DB");
    assert_eq!(losers, 1, "losing racer must fail closed");

    let (win_receipt, win_ns, lose_inst, lose_ns) = if outcomes[0].is_ok() {
        (receipt_a, "ns-a", inst_b, "ns-b")
    } else {
        (receipt_b, "ns-b", inst_a, "ns-a")
    };

    // Zero-write probe preserves bytes and writer_epoch, and sees Matching vs Foreign.
    let before = std::fs::read(&db_path).unwrap();
    let matched = observe_target_binding(&target, &win_receipt, win_ns).await;
    assert_eq!(matched.classification, ProbeClassification::Matching);
    assert_eq!(matched.writer_epoch, Some(1));
    assert_eq!(matched.format, Some(SCHEMA_FORMAT_VERSION));
    assert_eq!(std::fs::read(&db_path).unwrap(), before);

    let foreign = probe_target(&target, lose_inst, None, lose_ns).await;
    assert_eq!(foreign.classification, ProbeClassification::Foreign);
    assert_eq!(std::fs::read(&db_path).unwrap(), before);

    // Idempotent re-bind with exact same receipt succeeds without advancing writer_epoch.
    let idem = bind_target(&target, &win_receipt, win_ns, 1024)
        .await
        .unwrap();
    assert_eq!(idem.writer_epoch, Some(1));

    // Declarative unmanaged open must refuse a managed-bound SQLite DB.
    assert!(matches!(
        AppStorage::open_sqlite(&db_path, win_ns, 1024),
        Err(StoreError::DeniedScope(_))
    ));

    // Managed open succeeds with matching receipt and refuses foreign receipt.
    let wrong_receipt = TargetReceipt {
        installation_id: win_receipt.installation_id,
        binding_id: Uuid::new_v4(),
        operation_id: win_receipt.operation_id,
    };
    assert!(matches!(
        crate::storage::sqlite::SqliteStorageInstance::open_managed(
            &db_path,
            win_ns,
            1024,
            &wrong_receipt
        ),
        Err(StoreError::DeniedScope(_))
    ));
    let managed = crate::storage::sqlite::SqliteStorageInstance::open_managed(
        &db_path,
        win_ns,
        1024,
        &win_receipt,
    )
    .unwrap();
    managed.drain().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn sqlite_probe_preserves_wal_foreign_and_nonempty_journal_targets() {
    // 1. Uncheckpointed WAL store (unmanaged) -> Foreign without mutating dir.
    let wal_dir = TempDir::new().unwrap();
    let wal_path = wal_dir.path().join("wal-store.sqlite");
    let store = AppStorage::open_sqlite(&wal_path, "ns-wal", 1024).unwrap();
    let before_entries = std::fs::read_dir(wal_dir.path()).unwrap().count();
    let report = probe_target(
        &BusinessTarget::Sqlite {
            db_path: wal_path.clone(),
        },
        Uuid::new_v4(),
        None,
        "ns-wal",
    )
    .await;
    assert_eq!(report.classification, ProbeClassification::Foreign);
    assert_eq!(report.format, Some(SCHEMA_FORMAT_VERSION));
    assert_eq!(report.writer_epoch, Some(1));
    assert_eq!(
        std::fs::read_dir(wal_dir.path()).unwrap().count(),
        before_entries
    );
    store.drain().await.unwrap();

    // 2. Foreign DB without store_meta -> Foreign, byte-identical, open_sqlite returns Unsupported.
    let foreign_dir = TempDir::new().unwrap();
    let foreign_path = foreign_dir.path().join("foreign.sqlite");
    rusqlite::Connection::open(&foreign_path)
        .unwrap()
        .execute_batch("CREATE TABLE unrelated(id INTEGER PRIMARY KEY);")
        .unwrap();
    let before = std::fs::read(&foreign_path).unwrap();
    let report = probe_target(
        &BusinessTarget::Sqlite {
            db_path: foreign_path.clone(),
        },
        Uuid::new_v4(),
        None,
        "ns-x",
    )
    .await;
    assert_eq!(report.classification, ProbeClassification::Foreign);
    assert_eq!(std::fs::read(&foreign_path).unwrap(), before);
    assert!(matches!(
        AppStorage::open_sqlite(&foreign_path, "ns-x", 1024),
        Err(StoreError::Unsupported(_))
    ));

    // 3. Nonempty rollback journal on bound SQLite store -> Matching, both files byte-identical.
    let journal_dir = TempDir::new().unwrap();
    let journal_db = journal_dir.path().join("journaled.sqlite");
    let receipt = TargetReceipt {
        installation_id: Uuid::new_v4(),
        binding_id: Uuid::new_v4(),
        operation_id: Uuid::new_v4(),
    };
    let target = BusinessTarget::Sqlite {
        db_path: journal_db.clone(),
    };
    bind_target(&target, &receipt, "ns-j", 1024).await.unwrap();
    let conn = rusqlite::Connection::open(&journal_db).unwrap();
    conn.pragma_update(None, "journal_mode", "DELETE").unwrap();
    drop(conn);
    let journal_path = journal_dir.path().join("journaled.sqlite-journal");
    std::fs::write(&journal_path, vec![0x55u8; 512]).unwrap();
    let before_db = std::fs::read(&journal_db).unwrap();
    let before_j = std::fs::read(&journal_path).unwrap();
    let report = probe_target(&target, receipt.installation_id, Some(&receipt), "ns-j").await;
    assert_eq!(report.classification, ProbeClassification::Matching);
    assert_eq!(std::fs::read(&journal_db).unwrap(), before_db);
    assert_eq!(std::fs::read(&journal_path).unwrap(), before_j);
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn file_probe_bind_and_cross_attachment_refusal() {
    let dir_a = TempDir::new().unwrap();
    let dir_b = TempDir::new().unwrap();
    let target_a = BusinessTarget::File {
        root: dir_a.path().join("store"),
    };
    let target_b = BusinessTarget::File {
        root: dir_b.path().join("store"),
    };
    let inst_a = Uuid::new_v4();
    let receipt_a = TargetReceipt {
        installation_id: inst_a,
        binding_id: Uuid::new_v4(),
        operation_id: Uuid::new_v4(),
    };
    let receipt_b = TargetReceipt {
        installation_id: Uuid::new_v4(),
        binding_id: Uuid::new_v4(),
        operation_id: Uuid::new_v4(),
    };

    let empty = probe_target(&target_a, inst_a, None, "ns-a").await;
    assert_eq!(empty.classification, ProbeClassification::Empty);

    let bound = bind_target(&target_a, &receipt_a, "ns-a", 1024)
        .await
        .unwrap();
    assert_eq!(bound.classification, ProbeClassification::Matching);
    assert_eq!(bound.writer_epoch, Some(1));

    // Same-receipt bind remains idempotent (writer_epoch == 2) while a live managed writer holds the lock.
    let BusinessTarget::File { root: root_a } = &target_a else {
        unreachable!()
    };
    let live =
        crate::storage::file::FileStorageInstance::open_managed(root_a, "ns-a", 1024, &receipt_a)
            .unwrap();
    let confirm = bind_target(&target_a, &receipt_a, "ns-a", 1024)
        .await
        .unwrap();
    assert_eq!(confirm.classification, ProbeClassification::Matching);
    assert_eq!(confirm.writer_epoch, Some(2));
    drop(live);

    // Same relative layout on a different volume is independent and never adopts A's receipt.
    assert_eq!(
        probe_target(&target_b, inst_a, Some(&receipt_a), "ns-a")
            .await
            .classification,
        ProbeClassification::Empty
    );

    // Foreign installation cannot re-bind A.
    assert!(
        bind_target(&target_a, &receipt_b, "ns-a", 1024)
            .await
            .is_err()
    );

    // Declarative open rejects managed-bound File store.
    assert!(matches!(
        AppStorage::open_file(root_a, "ns-a", 1024),
        Err(StoreError::DeniedScope(_))
    ));
}

#[cfg(feature = "storage-sqlite")]
fn claim_test_local(store: &crate::instance::store::InstanceStore) {
    store
        .claim_setup_local(
            Uuid::new_v4(),
            Uuid::new_v4(),
            "admin",
            "Admin",
            "test-password-hash",
            None,
            false,
            "jwt_signing_key",
            &[1u8; 12],
            &[2u8; 32],
            r#"{"backend":"sqlite"}"#,
            90,
        )
        .unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[test]
fn instance_store_preserves_active_binding_on_failed_candidate() {
    let work = TempDir::new().unwrap();
    let store =
        crate::instance::store::InstanceStore::open_or_create(&crate::instance::ManagedPaths {
            work_dir: work.path().to_path_buf(),
            data_dir: None,
            frontend_dir: None,
        })
        .unwrap();
    let op1 = Uuid::new_v4();
    let bind1 = Uuid::new_v4();
    // Cannot begin apply before identity is claimed (draft -> configuring).
    assert_eq!(
        store
            .begin_setup_apply(
                op1,
                bind1,
                "sqlite",
                r#"{"path":"a.sqlite"}"#,
                None,
                "ns-1",
                None,
                100,
            )
            .unwrap_err()
            .code,
        "setup_phase_conflict"
    );
    claim_test_local(&store);

    let (started_op, started_bind) = store
        .begin_setup_apply(
            op1,
            bind1,
            "sqlite",
            r#"{"path":"a.sqlite"}"#,
            None,
            "ns-1",
            None,
            100,
        )
        .unwrap();
    assert_eq!((started_op, started_bind), (op1, bind1));
    assert!(!store.installation_id().is_nil());
    assert!(store.active_storage_binding().unwrap().is_none());
    let pending = store.load_setup_operation(op1).unwrap().unwrap();
    assert_eq!(pending.status, "binding");
    assert_eq!(pending.binding_id, Some(bind1));

    // Same-ID retry returns the original binding_id even if caller supplies another UUID/target.
    let retry = store
        .begin_setup_apply(
            op1,
            Uuid::new_v4(),
            "sqlite",
            r#"{"path":"b.sqlite"}"#,
            None,
            "ns-1",
            None,
            101,
        )
        .unwrap();
    assert_eq!(retry, (op1, bind1));

    // Wrong binding_id or wrong operation_id cannot promote an unverified target.
    assert_eq!(
        store
            .complete_setup_apply(op1, Uuid::new_v4(), r#"{"phase":"ready"}"#, 110)
            .unwrap_err()
            .code,
        "binding_not_found"
    );
    assert_eq!(
        store
            .complete_setup_apply(Uuid::new_v4(), bind1, r#"{"phase":"ready"}"#, 111)
            .unwrap_err()
            .code,
        "setup_phase_conflict"
    );
    assert!(store.active_storage_binding().unwrap().is_none());

    // Competing candidate op2 fails while op1 is in progress.
    let op2 = Uuid::new_v4();
    assert_eq!(
        store
            .begin_setup_apply(
                op2,
                Uuid::new_v4(),
                "postgres",
                r#"{"schema":"s"}"#,
                Some("secret:pg-1"),
                "ns-1",
                None,
                115,
            )
            .unwrap_err()
            .code,
        "apply_in_progress"
    );

    // Completing op1 activates it atomically and records the completed receipt.
    store
        .complete_setup_apply(op1, bind1, r#"{"phase":"ready"}"#, 120)
        .unwrap();
    let active = store.active_storage_binding().unwrap().unwrap();
    assert_eq!(active.operation_id, op1);
    assert_eq!(active.binding_id, bind1);
    assert_eq!(active.revision, 1);
    assert_eq!(active.status, crate::instance::store::BindingStatus::Active);
    assert_eq!(active.target_json, r#"{"path":"a.sqlite"}"#);
    let completed = store.load_setup_operation(op1).unwrap().unwrap();
    assert_eq!(completed.status, "completed");

    // Exact replay is idempotent; conflicting op2 cannot replace the active binding.
    store
        .complete_setup_apply(op1, bind1, r#"{"phase":"ready"}"#, 121)
        .unwrap();
    assert_eq!(
        store
            .complete_setup_apply(op2, Uuid::new_v4(), r#"{"phase":"ready"}"#, 122)
            .unwrap_err()
            .code,
        "already_initialized"
    );
    assert_eq!(
        store
            .active_storage_binding()
            .unwrap()
            .unwrap()
            .operation_id,
        op1
    );
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn postgres_probe_race_and_tls_rejection() {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL")
        .expect("MICROCRAB_TEST_POSTGRES_URL must be set");
    let schema = format!("mc_bind_{}", Uuid::new_v4().simple());
    let (admin, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .expect("connect test postgres");
    tokio::spawn(async move {
        let _ = conn.await;
    });
    admin
        .batch_execute(&format!("CREATE SCHEMA \"{schema}\""))
        .await
        .expect("create isolated test schema");

    let run_result = async {
        // 1. require_tls is rejected immediately without writing.
        let tls_target = BusinessTarget::Postgres {
            url: url.clone(),
            schema: schema.clone(),
            max_conns: 4,
            require_tls: true,
        };
        let tls_report = probe_target(&tls_target, Uuid::new_v4(), None, "ns-pg").await;
        assert_eq!(tls_report.classification, ProbeClassification::Incompatible);

        // 2. Missing schema reports Inaccessible with reachable=true (never Empty).
        let missing_target = BusinessTarget::Postgres {
            url: url.clone(),
            schema: format!("mc_absent_{}", Uuid::new_v4().simple()),
            max_conns: 4,
            require_tls: false,
        };
        let missing_report = probe_target(&missing_target, Uuid::new_v4(), None, "ns-pg").await;
        assert_eq!(
            missing_report.classification,
            ProbeClassification::Inaccessible
        );
        assert!(missing_report.reachable);

        // 2b. sslmode=require with require_tls=false is rejected as Incompatible.
        let sep = if url.contains('?') { '&' } else { '?' };
        let sslmode_target = BusinessTarget::Postgres {
            url: format!("{url}{sep}sslmode=require"),
            schema: schema.clone(),
            max_conns: 2,
            require_tls: false,
        };
        let sslmode_report = probe_target(&sslmode_target, Uuid::new_v4(), None, "ns-pg").await;
        assert_eq!(
            sslmode_report.classification,
            ProbeClassification::Incompatible
        );
        assert!(!sslmode_report.reachable);

        // 2c. Schema containing only non-table objects (sequence) is Foreign, never Empty.
        let seq_schema = format!("mc_seq_{}", Uuid::new_v4().simple());
        admin
            .batch_execute(&format!(
                "CREATE SCHEMA \"{seq_schema}\"; CREATE SEQUENCE \"{seq_schema}\".only_seq;"
            ))
            .await
            .expect("create sequence-only schema");
        let seq_target = BusinessTarget::Postgres {
            url: url.clone(),
            schema: seq_schema.clone(),
            max_conns: 2,
            require_tls: false,
        };
        let seq_probe = probe_target(&seq_target, Uuid::new_v4(), None, "ns-seq").await;
        assert_eq!(seq_probe.classification, ProbeClassification::Foreign);
        let seq_receipt = TargetReceipt {
            installation_id: Uuid::new_v4(),
            binding_id: Uuid::new_v4(),
            operation_id: Uuid::new_v4(),
        };
        assert!(
            bind_target(&seq_target, &seq_receipt, "ns-seq", 1024)
                .await
                .is_err()
        );
        let _ = admin
            .batch_execute(&format!("DROP SCHEMA IF EXISTS \"{seq_schema}\" CASCADE"))
            .await;

        // 3. Empty schema reports Empty with zero writes.
        let target = BusinessTarget::Postgres {
            url: url.clone(),
            schema: schema.clone(),
            max_conns: 4,
            require_tls: false,
        };
        let inst_a = Uuid::new_v4();
        let inst_b = Uuid::new_v4();
        let receipt_a = TargetReceipt {
            installation_id: inst_a,
            binding_id: Uuid::new_v4(),
            operation_id: Uuid::new_v4(),
        };
        let receipt_b = TargetReceipt {
            installation_id: inst_b,
            binding_id: Uuid::new_v4(),
            operation_id: Uuid::new_v4(),
        };
        let empty = probe_target(&target, inst_a, None, "ns-a").await;
        assert_eq!(empty.classification, ProbeClassification::Empty);

        // 4. Race two installations against one empty PostgreSQL schema.
        let (res_a, res_b) = tokio::join!(
            bind_target(&target, &receipt_a, "ns-a", 1024),
            bind_target(&target, &receipt_b, "ns-b", 1024)
        );
        let winners = usize::from(res_a.is_ok()) + usize::from(res_b.is_ok());
        assert_eq!(
            winners, 1,
            "exactly one racer may bind empty postgres schema"
        );
        let (win_receipt, win_ns, lose_inst, lose_ns) = if res_a.is_ok() {
            (receipt_a, "ns-a", inst_b, "ns-b")
        } else {
            (receipt_b, "ns-b", inst_a, "ns-a")
        };

        // 5. Observe matching and foreign without advancing writer_epoch.
        let matched = observe_target_binding(&target, &win_receipt, win_ns).await;
        assert_eq!(matched.classification, ProbeClassification::Matching);
        assert_eq!(matched.writer_epoch, Some(1));
        assert_eq!(matched.format, Some(SCHEMA_FORMAT_VERSION));

        let foreign = probe_target(&target, lose_inst, None, lose_ns).await;
        assert_eq!(foreign.classification, ProbeClassification::Foreign);
        assert_eq!(foreign.writer_epoch, Some(1));

        // 6. Wrong credentials report Inaccessible cleanly.
        let bad_url = if let Some(at) = url.rfind('@') {
            format!("postgres://bad_user:bad_pass@{}", &url[at + 1..])
        } else {
            url.clone()
        };
        let bad_target = BusinessTarget::Postgres {
            url: bad_url,
            schema: schema.clone(),
            max_conns: 2,
            require_tls: false,
        };
        let bad_probe = probe_target(&bad_target, inst_a, None, win_ns).await;
        assert_eq!(bad_probe.classification, ProbeClassification::Inaccessible);

        // 7. Declarative open refuses managed-bound PG schema; managed open succeeds.
        assert!(matches!(
            crate::storage::postgres::PostgresStorageInstance::open(&url, &schema, win_ns, 1024, 4)
                .await,
            Err(StoreError::DeniedScope(_))
        ));
        let managed = crate::storage::postgres::PostgresStorageInstance::open_managed(
            &url,
            &schema,
            win_ns,
            1024,
            4,
            &win_receipt,
        )
        .await
        .expect("managed open");
        managed.drain().await.expect("drain");
    }
    .await;

    let _ = admin
        .batch_execute(&format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
        .await;
    run_result
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn bind_rejects_nil_uuid_and_file_probe_rejects_nil_meta_binding() {
    let dir = TempDir::new().unwrap();
    let nil_receipt = TargetReceipt {
        installation_id: Uuid::nil(),
        binding_id: Uuid::new_v4(),
        operation_id: Uuid::new_v4(),
    };
    let file_target = BusinessTarget::File {
        root: dir.path().join("store"),
    };
    assert!(matches!(
        bind_target(&file_target, &nil_receipt, "ns", 1024).await,
        Err(StoreError::InvalidInput(_))
    ));
    #[cfg(feature = "storage-sqlite")]
    {
        let sq_target = BusinessTarget::Sqlite {
            db_path: dir.path().join("biz.sqlite"),
        };
        assert!(matches!(
            bind_target(&sq_target, &nil_receipt, "ns", 1024).await,
            Err(StoreError::InvalidInput(_))
        ));
    }
    let meta_root = dir.path().join("nil_meta");
    std::fs::create_dir_all(&meta_root).unwrap();
    std::fs::write(
        meta_root.join("meta.json"),
        serde_json::to_vec(&crate::storage::file::FileMeta {
            format: crate::storage::file::FILE_STORE_FORMAT_VERSION,
            namespace: "ns".into(),
            writer_epoch: 1,
            generation: 0,
            dashboard_since_ms: None,
            binding: Some(nil_receipt),
        })
        .unwrap(),
    )
    .unwrap();
    let report = probe_target(
        &BusinessTarget::File { root: meta_root },
        Uuid::new_v4(),
        None,
        "ns",
    )
    .await;
    assert_eq!(report.classification, ProbeClassification::Incompatible);
}
