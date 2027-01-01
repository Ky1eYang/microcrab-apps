use microcrab_server::prepare_instance;
use rusqlite::Connection;
use std::{fs, path::Path, process::Command};

fn run(root: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_microcrab-server"))
        .args(["--prepare-instance", "--work-dir"])
        .arg(root)
        .output()
        .unwrap()
}

fn fresh() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".microcrab/instance.sqlite");
    assert_eq!(prepare_instance(Some(dir.path())).unwrap(), "draft");
    (dir, path)
}

#[test]
fn process_lock_excludes_creation_and_restart_preserves_id() {
    let work = tempfile::tempdir().unwrap();
    let data = work.path().join(".microcrab");
    fs::create_dir(&data).unwrap();
    let path = data.join("instance.sqlite");
    let owner = fs::File::create(data.join(".server.lock")).unwrap();
    owner.try_lock().unwrap();
    let denied = run(work.path());
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("root_in_use"));
    assert!(!path.exists());
    drop(owner);

    let read_id = || {
        Connection::open(&path)
            .unwrap()
            .query_row("SELECT installation_id FROM installation", [], |r| {
                r.get::<_, Vec<u8>>(0)
            })
            .unwrap()
    };
    let result = run(work.path());
    assert!(result.status.success(), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stdout).contains("phase=draft"));
    let first = read_id();
    assert_eq!(first.len(), 16);
    let before = fs::read(&path).unwrap();
    assert!(run(work.path()).status.success());
    assert_eq!(first, read_id());
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(data.read_dir().unwrap().count(), 2);
    assert!(!work.path().join("public").exists());

    // Explicit native configuration errors must not select managed mode.
    let missing = Command::new(env!("CARGO_BIN_EXE_microcrab-server"))
        .current_dir(work.path())
        .args(["--config", "absent.jsonc"])
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert_eq!(fs::read(path).unwrap(), before);
}

#[test]
fn claim_and_apply_require_durable_evidence_and_monotonic_revision() {
    for kind in ["local", "oidc"] {
        let (dir, path) = fresh();
        let mut db = Connection::open(&path).unwrap();
        let claim = "UPDATE installation SET phase='configuring',revision=revision+1,
            authority_kind=?1, authority_id=randomblob(16) WHERE phase='draft' AND revision=0";
        assert!(
            db.execute("UPDATE installation SET phase='configuring',revision=1", [])
                .is_err()
        );
        let tx = db.transaction().unwrap();
        assert_eq!(tx.execute(claim, [kind]).unwrap(), 1);
        tx.rollback().unwrap();
        assert_eq!(prepare_instance(Some(dir.path())).unwrap(), "draft");
        assert_eq!(db.execute(claim, [kind]).unwrap(), 1);
        if kind == "local" {
            let (inst_id, auth_id): (Vec<u8>, Vec<u8>) = db
                .query_row(
                    "SELECT installation_id, authority_id FROM installation WHERE singleton=1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            let subj = uuid::Uuid::from_slice(&auth_id).unwrap().to_string();
            let op_id = uuid::Uuid::new_v4();
            db.execute(
                "INSERT INTO local_account(singleton, installation_id, operation_id, subject, username, display_name, password_hash, credential_version, created_at_ms, updated_at_ms)
                 VALUES (1, ?1, ?2, ?3, 'admin', 'Admin', '$argon2id$v=19$m=19456,t=2,p=1$stub$stub', 1, 1, 1)",
                rusqlite::params![inst_id, op_id.as_bytes(), subj],
            )
            .unwrap();
        } else {
            let inst_id: Vec<u8> = db
                .query_row(
                    "SELECT installation_id FROM installation WHERE singleton=1",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let op_id = uuid::Uuid::new_v4();
            db.execute(
                "INSERT INTO oidc_group_policy(revision, installation_id, operation_id, issuer, claim_name, admin_groups_json, status, activated_at_ms)
                 VALUES (1, ?1, ?2, 'https://idp.example.test', 'groups', '[\"admins\"]', 'active', 1)",
                rusqlite::params![inst_id, op_id.as_bytes()],
            )
            .unwrap();
        }
        drop(db);

        assert_eq!(prepare_instance(Some(dir.path())).unwrap(), "configuring");
        let db = Connection::open(&path).unwrap();
        assert_eq!(db.execute(claim, [kind]).unwrap(), 0);
        for sql in [
            "DELETE FROM installation",
            "INSERT OR REPLACE INTO installation(singleton, installation_id, startup, revision, phase)
             SELECT 1, installation_id, startup, 0, 'draft' FROM installation",
            "UPDATE installation SET authority_id=randomblob(16),revision=2",
            "UPDATE installation SET revision=3",
            "UPDATE installation SET phase='applying',revision=2",
            "UPDATE installation SET installation_id=randomblob(16),revision=2",
        ] {
            assert!(db.execute(sql, []).is_err(), "{sql}");
        }
        db.execute(
            "UPDATE installation SET phase='applying',revision=2,operation_id=randomblob(16)",
            [],
        )
        .unwrap();
        assert_eq!(prepare_instance(Some(dir.path())).unwrap(), "applying");
        assert!(
            db.execute("UPDATE installation SET phase='ready',revision=3", [])
                .is_err()
        );
        db.execute(
            "UPDATE installation SET phase='ready',revision=3,binding_id=randomblob(16)",
            [],
        )
        .unwrap();
        drop(db);
        // No business service or file is available. Local classification is independent.
        let data = path.parent().unwrap();
        assert_eq!(prepare_instance(Some(dir.path())).unwrap(), "ready");
        assert_eq!(data.read_dir().unwrap().count(), 2);
        let wal = data.join("storage.sqlite-wal");
        fs::write(&wal, b"orphan").unwrap();
        assert_eq!(
            prepare_instance(Some(dir.path())).unwrap_err().code,
            "orphaned_business_sidecar"
        );
        assert_eq!(fs::read(&wal).unwrap(), b"orphan");
        fs::remove_file(wal).unwrap();
        let business = if kind == "local" {
            fs::create_dir(data.join("storage")).unwrap();
            data.join("storage/meta.json")
        } else {
            data.join("storage.sqlite")
        };
        fs::write(&business, b"opaque business bytes").unwrap();
        assert_eq!(prepare_instance(Some(dir.path())).unwrap(), "ready");
        let marker = data.join(".host-namespace.json");
        let namespace =
            serde_json::json!({"version":1,"startup":dir.path().canonicalize().unwrap()});
        fs::write(&marker, namespace.to_string()).unwrap();
        assert_eq!(prepare_instance(Some(dir.path())).unwrap(), "ready");
        for damaged in ["broken", r#"{"version":1,"startup":"other"}"#] {
            fs::write(&marker, damaged).unwrap();
            assert_eq!(
                prepare_instance(Some(dir.path())).unwrap_err().code,
                "host_namespace_conflict"
            );
            assert_eq!(fs::read(&marker).unwrap(), damaged.as_bytes());
        }
        assert_eq!(fs::read(business).unwrap(), b"opaque business bytes");
        fs::write(marker, namespace.to_string()).unwrap();
        if kind == "local" {
            fs::write(data.join("storage.sqlite"), b"second store").unwrap();
            assert_eq!(
                prepare_instance(Some(dir.path())).unwrap_err().code,
                "mixed_business_stores"
            );
        }
    }
}

#[test]
fn preparation_guards_existing_evidence_incomplete_roots_and_runtime_allowlist() {
    for name in [
        "config.jsonc",
        "config.json",
        "storage.sqlite",
        "storage.sqlite-wal",
        ".host-namespace.json",
        "browser-sessions.json",
        "browser-sessions.wal",
        "instance.sqlite-journal",
        "other",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".microcrab");
        fs::create_dir(&root).unwrap();
        let file = root.join(name);
        fs::write(&file, b"private-diagnostic-sentinel").unwrap();
        let err = prepare_instance(Some(dir.path())).unwrap_err();
        assert_eq!(err.stage, "instance_recovery");
        assert!(!err.to_string().contains("sentinel"));
        assert_eq!(fs::read(file).unwrap(), b"private-diagnostic-sentinel");
        assert!(!root.join("instance.sqlite").exists());
    }
    for name in [
        ".micro-crab",
        ".microcrab/directory",
        ".microcrab/storage",
        ".microcrab/sessions",
        ".microcrab/instance.sqlite",
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join(name)).unwrap();
        assert!(prepare_instance(Some(dir.path())).is_err());
        assert!(!dir.path().join(".microcrab/instance.sqlite").is_file());
    }
    let (dir, path) = fresh();
    fs::write(path.with_file_name("storage.sqlite"), b"existing").unwrap();
    assert_eq!(
        prepare_instance(Some(dir.path())).unwrap_err().code,
        "unexpected_business_state"
    );

    // Loss of either half of a managed root requires recovery across repeated attempts.
    for name in ["instance.sqlite", ".server.lock"] {
        let (dir, path) = fresh();
        fs::remove_file(path.with_file_name(name)).unwrap();
        for _ in 0..2 {
            assert_eq!(
                prepare_instance(Some(dir.path())).unwrap_err().code,
                "incomplete_managed_root"
            );
        }
    }

    // Moved 16-entry RUNTIME_ENTRIES allowlist via public `prepare_instance_paths` (split paths).
    for entry in ["projects.json", "conversation-flavors", "ssh", "rogue.txt"] {
        let work = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        fs::write(data.path().join(entry), b"{}").unwrap();
        let err = microcrab_server::prepare_instance_paths(&microcrab_server::ManagedPaths {
            work_dir: work.path().to_path_buf(),
            data_dir: Some(data.path().to_path_buf()),
            frontend_dir: None,
        })
        .unwrap_err();
        assert_eq!(err.stage, "instance_recovery");
        assert_eq!(err.code, "unexpected_private_state", "entry={entry}");
    }
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let paths = microcrab_server::ManagedPaths {
        work_dir: work.path().to_path_buf(),
        data_dir: Some(data.path().to_path_buf()),
        frontend_dir: None,
    };
    assert_eq!(
        microcrab_server::prepare_instance_paths(&paths).unwrap(),
        "draft"
    );
    for dir in [
        "logs",
        "aot-cache",
        "keys",
        "blobs",
        "agents",
        "plugins",
        "sessions",
        "deleted-sessions",
        "attachment-staging",
        "host-bins",
        "conversation-flavors",
        "ssh",
    ] {
        fs::create_dir_all(data.path().join(dir)).unwrap();
    }
    for file in [
        "browser-sessions.wal",
        "projects.json",
        "host-connections.json",
        "model-metadata.json",
    ] {
        fs::write(data.path().join(file), b"{}").unwrap();
    }
    assert_eq!(
        microcrab_server::prepare_instance_paths(&paths).unwrap(),
        "draft",
        "all 16 RUNTIME_ENTRIES must be accepted"
    );
    let rogue = data.path().join("rogue.txt");
    fs::write(&rogue, b"unexpected").unwrap();
    let rogue_err = microcrab_server::prepare_instance_paths(&paths).unwrap_err();
    assert_eq!(rogue_err.stage, "instance_recovery");
    assert_eq!(rogue_err.code, "unexpected_private_state");
    fs::remove_file(&rogue).unwrap();
    let cfg = data.path().join("config.json");
    fs::write(&cfg, b"{}").unwrap();
    let cfg_err = microcrab_server::prepare_instance_paths(&paths).unwrap_err();
    assert_eq!(cfg_err.stage, "instance_recovery");
    assert_eq!(cfg_err.code, "declarative_configuration_present");
}

#[test]
fn corrupt_or_incomplete_instance_schema_fails_closed_without_rewrite() {
    for sql in [
        "PRAGMA user_version=9",
        "PRAGMA user_version=0",
        "PRAGMA application_id=0",
        "DROP TRIGGER installation_retain; DELETE FROM installation",
        "DROP TRIGGER installation_transition",
        "PRAGMA journal_mode=WAL; PRAGMA user_version=9",
        "PRAGMA ignore_check_constraints=ON; UPDATE installation SET phase='configuring',revision=1",
    ] {
        let (dir, path) = fresh();
        Connection::open(&path).unwrap().execute_batch(sql).unwrap();
        let before = fs::read(&path).unwrap();
        let count = path.parent().unwrap().read_dir().unwrap().count();
        let error = prepare_instance(Some(dir.path())).unwrap_err();
        assert_eq!(error.stage, "instance_recovery", "{sql}");
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(path.parent().unwrap().read_dir().unwrap().count(), count);
    }
    for bytes in [&b""[..], b"not a database"] {
        let (dir, path) = fresh();
        fs::write(&path, bytes).unwrap();
        assert!(prepare_instance(Some(dir.path())).is_err());
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    for (sql, expected_code) in [
        (
            "DROP INDEX ix_storage_binding_single_active;",
            "unexpected_instance_schema",
        ),
        ("DROP TABLE local_account", "unexpected_instance_schema"),
        (
            "DROP TABLE local_browser_grants",
            "unexpected_instance_schema",
        ),
        (
            "DROP INDEX ix_local_browser_grants_owner",
            "unexpected_instance_schema",
        ),
        ("DROP TABLE oidc_group_policy", "unexpected_instance_schema"),
        ("DROP TABLE oidc_login_grants", "unexpected_instance_schema"),
        (
            "DROP TABLE oidc_policy_test_evidence",
            "unexpected_instance_schema",
        ),
        (
            "DROP INDEX ix_oidc_group_policy_single_active",
            "unexpected_instance_schema",
        ),
        (
            "DROP INDEX ix_oidc_login_grants_owner",
            "unexpected_instance_schema",
        ),
        ("DROP TABLE instance_settings", "unexpected_instance_schema"),
        ("DROP TABLE instance_secrets", "unexpected_instance_schema"),
        ("DROP TABLE shared_providers", "unexpected_instance_schema"),
        (
            "DROP INDEX ix_shared_providers_single_default",
            "unexpected_instance_schema",
        ),
        ("DROP TABLE setup_draft", "unexpected_instance_schema"),
        ("DROP TABLE setup_operations", "unexpected_instance_schema"),
        (
            "DROP TABLE instance_change_receipts",
            "unexpected_instance_schema",
        ),
        (
            "DROP INDEX ix_instance_change_receipts_op",
            "unexpected_instance_schema",
        ),
        ("DROP TABLE shared_agents", "unexpected_instance_schema"),
        (
            "DROP INDEX ix_shared_agents_single_default",
            "unexpected_instance_schema",
        ),
        (
            "DROP TABLE instance_limits",
            "corrupt_instance_limits_schema",
        ),
    ] {
        let (dir, db_path) = fresh();
        Connection::open(&db_path)
            .unwrap()
            .execute_batch(sql)
            .unwrap();
        let before = fs::read(&db_path).unwrap();
        assert_eq!(
            prepare_instance(Some(dir.path())).unwrap_err().code,
            expected_code,
            "{sql}"
        );
        assert_eq!(fs::read(&db_path).unwrap(), before, "{sql}");
    }
}

#[test]
fn schema_v1_through_v7_migrate_to_v8_with_split_paths() {
    // v1 with split work/data/frontend paths and live runtime entries.
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let public = tempfile::tempdir().unwrap();
    let paths = microcrab_server::ManagedPaths {
        work_dir: work.path().to_path_buf(),
        data_dir: Some(data.path().to_path_buf()),
        frontend_dir: Some(public.path().to_path_buf()),
    };
    assert_eq!(
        microcrab_server::prepare_instance_paths(&paths).unwrap(),
        "draft"
    );
    let db_path = data.path().join("instance.sqlite");
    assert!(db_path.is_file());
    assert!(!work.path().join(".microcrab").exists());

    Connection::open(&db_path)
        .unwrap()
        .execute_batch(
            "DROP TABLE storage_binding; DROP TABLE local_account; DROP TABLE local_browser_grants;
             DROP TABLE oidc_group_policy; DROP TABLE oidc_login_grants; DROP TABLE oidc_policy_test_evidence;
             DROP TABLE instance_settings; DROP TABLE instance_secrets; DROP TABLE shared_providers;
             DROP TABLE setup_draft; DROP TABLE setup_operations; DROP TABLE instance_change_receipts;
             DROP TABLE shared_agents; DROP TABLE instance_limits;
             PRAGMA user_version = 1;",
        )
        .unwrap();
    fs::create_dir(data.path().join("logs")).unwrap();
    fs::create_dir(data.path().join("aot-cache")).unwrap();
    fs::write(data.path().join("browser-sessions.wal"), b"wal").unwrap();
    fs::create_dir(data.path().join("keys")).unwrap();

    assert_eq!(
        microcrab_server::prepare_instance_paths(&paths).unwrap(),
        "draft"
    );
    let db = Connection::open(&db_path).unwrap();
    let version: i64 = db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 8);
    let tables: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('storage_binding', 'local_account', 'local_browser_grants', 'oidc_group_policy', 'oidc_login_grants', 'oidc_policy_test_evidence', 'instance_settings', 'instance_secrets', 'shared_providers', 'setup_draft', 'setup_operations', 'instance_change_receipts', 'shared_agents', 'instance_limits')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tables, 14);
    let indexes: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='index' AND name IN ('ix_storage_binding_single_active', 'ix_local_browser_grants_owner', 'ix_oidc_group_policy_single_active', 'ix_oidc_login_grants_owner', 'ix_shared_agents_single_default')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(indexes, 5);
    drop(db);

    // Distinct v2..=v7 histories each migrate cleanly to v8.
    for (from_ver, drop_sql) in [
        (
            2,
            "DROP TABLE local_account; DROP TABLE local_browser_grants; DROP TABLE oidc_group_policy; DROP TABLE oidc_login_grants; DROP TABLE oidc_policy_test_evidence; DROP TABLE instance_settings; DROP TABLE instance_secrets; DROP TABLE shared_providers; DROP TABLE setup_draft; DROP TABLE setup_operations; DROP TABLE instance_change_receipts; DROP TABLE shared_agents; DROP TABLE instance_limits; PRAGMA user_version = 2;",
        ),
        (
            3,
            "DROP TABLE oidc_group_policy; DROP TABLE oidc_login_grants; DROP TABLE oidc_policy_test_evidence; DROP TABLE instance_settings; DROP TABLE instance_secrets; DROP TABLE shared_providers; DROP TABLE setup_draft; DROP TABLE setup_operations; DROP TABLE instance_change_receipts; DROP TABLE shared_agents; DROP TABLE instance_limits; PRAGMA user_version = 3;",
        ),
        (
            4,
            "DROP TABLE instance_settings; DROP TABLE instance_secrets; DROP TABLE shared_providers; DROP TABLE setup_draft; DROP TABLE setup_operations; DROP TABLE instance_change_receipts; DROP TABLE shared_agents; DROP TABLE instance_limits; PRAGMA user_version = 4;",
        ),
        (
            5,
            "DROP TABLE instance_change_receipts; DROP TABLE shared_agents; DROP TABLE instance_limits; PRAGMA user_version = 5;",
        ),
        (
            6,
            "DROP TABLE shared_agents; DROP TABLE instance_limits; PRAGMA user_version = 6;",
        ),
        (7, "DROP TABLE instance_limits; PRAGMA user_version = 7;"),
    ] {
        let (dir, db_path) = fresh();
        Connection::open(&db_path)
            .unwrap()
            .execute_batch(drop_sql)
            .unwrap();
        assert_eq!(
            prepare_instance(Some(dir.path())).unwrap(),
            "draft",
            "from v{from_ver}"
        );
        let db = Connection::open(&db_path).unwrap();
        let version: i64 = db
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 8, "from v{from_ver}");
    }
}

#[test]
fn rollback_journal_on_existing_instance_recovers_cleanly() {
    let (dir, path) = fresh();
    let journal = path.with_file_name("instance.sqlite-journal");
    fs::write(&journal, b"").unwrap();
    assert_eq!(prepare_instance(Some(dir.path())).unwrap(), "draft");
    assert!(!journal.exists());
}

#[test]
fn declarative_startup_rechecks_ownership_after_configuration() {
    use microcrab_server::{ServerStartup, config::Config};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("external.jsonc");
    let mut example: serde_json::Value =
        serde_json::from_str(include_str!("../../config.example.json")).unwrap();
    example.as_object_mut().unwrap().remove("agent");
    fs::write(&file, serde_json::to_vec(&example).unwrap()).unwrap();
    let native = Config::read_in(&file, dir.path()).unwrap();
    let data = native.data_dir.clone();
    let journal = data.join("instance.sqlite-journal");
    fs::write(&journal, b"interrupted").unwrap();
    assert!(ServerStartup::acquire(native.clone()).is_err());
    assert_eq!(fs::read(&journal).unwrap(), b"interrupted");
    fs::remove_file(journal).unwrap();
    let owner = ServerStartup::acquire(native.clone()).unwrap();
    assert_eq!(
        prepare_instance(Some(dir.path())).unwrap_err().code,
        "root_in_use"
    );
    drop(owner);
    assert_eq!(prepare_instance(Some(dir.path())).unwrap(), "draft");
    assert!(ServerStartup::acquire(native).is_err());
    assert!(Config::read_in(file, dir.path()).is_err());
    assert!(!data.join("logs").exists());
    assert!(!data.join(".host-namespace.json").exists());
    assert_eq!(prepare_instance(Some(dir.path())).unwrap(), "draft");
}

#[test]
fn cannot_adopt_another_startup_namespace() {
    let (_dir, path) = fresh();
    let (other, target) = fresh();
    fs::copy(path, target).unwrap();
    assert_eq!(
        prepare_instance(Some(other.path())).unwrap_err().code,
        "startup_namespace_changed"
    );
}

#[cfg(unix)]
#[test]
fn linked_private_static_and_lock_paths_are_refused() {
    use std::os::unix::fs::symlink;
    for name in [
        "public",
        ".microcrab",
        ".microcrab/.server.lock",
        ".microcrab/instance.sqlite",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("absent");
        let link = dir.path().join(name);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(&target, link).unwrap();
        assert!(prepare_instance(Some(dir.path())).is_err());
        assert!(!target.exists());
    }
}

#[test]
fn managed_fresh_root_starts_and_serves_setup_status() {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::time::{Duration, Instant};

    let work = tempfile::tempdir().unwrap();
    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let listen = format!("127.0.0.1:{port}");

    let mut child = Command::new(env!("CARGO_BIN_EXE_microcrab-server"))
        .args(["--managed", "--listen", &listen, "--work-dir"])
        .arg(work.path())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut body = String::new();
    while Instant::now() < deadline {
        if let Ok(mut stream) = TcpStream::connect(&listen) {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let req = format!(
                "GET /api/v1/setup/status HTTP/1.1\r\nHost: {listen}\r\nConnection: close\r\n\r\n"
            );
            if stream.write_all(req.as_bytes()).is_ok() {
                body.clear();
                let _ = stream.read_to_string(&mut body);
                if body.starts_with("HTTP/1.1 200") {
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let _ = child.kill();
    let _ = child.wait();
    assert!(
        body.starts_with("HTTP/1.1 200"),
        "unexpected response: {body}"
    );
    assert!(
        body.contains("\"phase\":\"draft\""),
        "missing draft phase: {body}"
    );
    assert!(work.path().join(".microcrab/instance.sqlite").exists());
    assert!(work.path().join(".microcrab/.server.lock").exists());
    assert!(work.path().join(".microcrab/logs").is_dir());
}
