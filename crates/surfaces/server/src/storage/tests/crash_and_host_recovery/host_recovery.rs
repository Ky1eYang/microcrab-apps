//! HostProxy recovery against the production NativeHost Bridge and durable receipt store.
//!
//! The feature-gated Host test harness performs real Pair, Live dispatch, NativeHost
//! mutation, receipt persistence and receipt observation after Bridge reopen. Only the
//! carrier's byte transport and lost-ACK injection are in-process test adapters. Server
//! operation rows are still seeded and settled through AppDirectory in this storage
//! matrix, so this does not exercise a Manager command-specific recovery caller.
//! The cold cut is after a completed Host effect and durable Bridge receipt, before
//! delivery to the old proxy. No Host dispatch takes place in a database transaction.

use super::*;
use crate::storage::domain::execution::{ProjectBinding, ProjectGrant, SessionBinding};
use crate::storage::orchestrator::execution::AppExecutionPins;
use microcrab_host::test_support::{BridgeControl, EffectCounter};
use microcrab_host_api::{FileMutation, Host, WritePrecondition, WriteRequest};
use microcrab_host_protocol::{BindingScope, HostFrame, HostRequest, payload_digest};
use microcrab_host_proxy::HostProxy;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const SID: &str = "s-b2-real-host";
const PROJECT: &str = "project-b2-recovery";
const CHILD_DIR: &str = "MICROCRAB_B2_REAL_HOST_CHILD";
const CHILD_PG_RUN: &str = "MICROCRAB_B2_REAL_HOST_PG_RUN";
const LOST_ACK_EXIT: i32 = 77;

fn write_request() -> FileMutation {
    FileMutation::Write(WriteRequest {
        path: "host_effect.txt".into(),
        content: "exact-once-native-host-bytes".into(),
        precondition: WritePrecondition::Missing,
    })
}

fn project_binding(bridge: &BridgeControl) -> ProjectBinding {
    let descriptor = bridge.descriptor();
    ProjectBinding {
        owner: "owner".into(),
        project_id: PROJECT.into(),
        host_id: descriptor.host_id.clone(),
        workspace_id: descriptor.workspace_id.clone(),
        workspace_root: descriptor.workspace_root.clone(),
        descriptor_digest: descriptor.descriptor_digest.clone(),
    }
}

fn assert_no_mutation(frame: &HostFrame) {
    assert!(
        !matches!(
            frame,
            HostFrame::Request {
                method: HostRequest::Mutate(_),
                ..
            }
        ),
        "recovery must only observe the original effect"
    );
}

async fn next_frame(receiver: &mut mpsc::Receiver<HostFrame>) -> HostFrame {
    loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), receiver.recv())
            .await
            .expect("HostProxy frame timed out")
            .expect("HostProxy transport closed before expected frame");
        if !matches!(frame, HostFrame::Ping { .. }) {
            return frame;
        }
    }
}

async fn ready_with_scope(
    host: &Arc<HostProxy>,
    generation: u64,
    scope: BindingScope,
    bridge: &mut BridgeControl,
) -> mpsc::Receiver<HostFrame> {
    host.set_scope(scope).unwrap();
    let (sender, mut receiver) = mpsc::channel(32);
    host.attach_with_bridge_instance(
        sender,
        generation,
        bridge.lease_generation().to_owned(),
        bridge.descriptor().bridge_instance_id.clone(),
    )
    .unwrap();
    let mut reconcile = {
        let host = Arc::clone(host);
        tokio::spawn(async move { host.reconcile().await })
    };
    loop {
        let frame = tokio::select! {
            result = &mut reconcile => {
                result.unwrap().unwrap();
                break;
            }
            frame = next_frame(&mut receiver) => frame,
        };
        assert_no_mutation(&frame);
        bridge.dispatch(frame).await.unwrap();
        let reply = tokio::time::timeout(std::time::Duration::from_secs(5), bridge.next_frame())
            .await
            .expect("production Bridge response timed out")
            .expect("production Bridge closed without a response");
        host.receive(generation, reply).unwrap();
    }
    assert!(host.is_ready());
    receiver
}

async fn lost_ack_is_observed_without_redispatch(
    open_store: impl AsyncFn() -> AppStorage,
    host_root: &Path,
    label: &str,
    exit_after_effect: bool,
) {
    let session_id = SID;
    let scope = {
        let store = open_store().await;
        let pins = AppExecutionPins::new(store.clone());
        let grant = pins
            .pin_grant(ProjectGrant {
                project_id: PROJECT.into(),
                owner: "owner".into(),
                backend_id: pins.backend_id().await.unwrap(),
                binding_id: "bridge-b2-recovery".into(),
            })
            .await
            .unwrap();
        store.drain().await.unwrap();
        BindingScope::project(grant.backend_id, grant.binding_id, grant.project_id)
    };
    let effects = EffectCounter::default();
    let mut bridge = BridgeControl::open(host_root, scope.clone(), effects.clone())
        .await
        .unwrap();
    let host = Arc::new(HostProxy::new(bridge.descriptor().clone()).unwrap());
    let mut receiver = ready_with_scope(&host, 1, scope.clone(), &mut bridge).await;
    let request = write_request();
    let mutation_call = {
        let host = Arc::clone(&host);
        let request = request.clone();
        tokio::spawn(async move {
            <HostProxy as Host>::mutate(host.as_ref(), request, CancellationToken::new()).await
        })
    };
    let mutation_frame = next_frame(&mut receiver).await;
    let HostFrame::Request {
        operation_id,
        method,
        ..
    } = &mutation_frame
    else {
        panic!("expected actual proxied Host mutation")
    };
    let operation_id = operation_id.clone();
    let digest = payload_digest(method).unwrap();
    let HostRequest::Mutate(_) = method else {
        panic!("expected HostRequest::Mutate")
    };

    // Seed the durable Server operation from the operation identity the actual proxy
    // admitted, before the Host side effect. The Server manager/caller that would
    // create this row is intentionally not part of this isolated acceptance test.
    {
        let store = open_store().await;
        let directory = AppDirectory::new(store.clone());
        let pins = AppExecutionPins::new(store.clone());
        let project = pins.pin_project(project_binding(&bridge)).await.unwrap();
        let mut session = sample_session("owner", session_id, 1);
        session.project_id = Some(project.project_id.clone());
        session.project_root = project.workspace_root.clone();
        directory.create(session).await.unwrap();
        pins.pin_session(SessionBinding {
            session_id: session_id.into(),
            project,
            component_digest: None,
            discovery_digest: "e".repeat(64),
        })
        .await
        .unwrap();
        let mut record = sample_op("owner", session_id, &operation_id);
        record.method = "host.mutate".into();
        record.payload_hash = digest.clone();
        record.status = "unknown".into();
        directory.create_operation(record).await.unwrap();
        store.drain().await.unwrap();
    }

    // The production Live path dispatches through Bridge::execute to NativeHost.
    // Drop its completed response before HostProxy receives it to model a lost ACK.
    bridge.dispatch(mutation_frame).await.unwrap();
    let HostFrame::Response {
        operation_id: completed_id,
        result: Ok(_),
        ..
    } = tokio::time::timeout(std::time::Duration::from_secs(5), bridge.next_frame())
        .await
        .expect("production Bridge mutation timed out")
        .expect("production Bridge closed before mutation completion")
    else {
        panic!("expected successful production Bridge mutation response")
    };
    assert_eq!(completed_id, operation_id);
    assert_eq!(effects.count(), 1, "one actual Host mutation dispatch");
    assert_eq!(
        std::fs::read(host_root.join("host_effect.txt")).unwrap(),
        b"exact-once-native-host-bytes"
    );

    if exit_after_effect {
        // Deliberately bypass destructors. No proxy, frames, or in-memory
        // operation identities are handed to the recovery process.
        std::process::exit(LOST_ACK_EXIT);
    }

    // Detaching fails the caller while retaining the HostProxy's unresolved operation.
    host.detach(1);
    assert!(mutation_call.await.unwrap().is_err());
    assert_eq!(host.unresolved_operations(), vec![operation_id.clone()]);

    // Reopen durable Server storage before reconciliation and verify the operation
    // remains uncertain. Duplicate admission is rejected by its persisted op_id.
    {
        let store = open_store().await;
        let directory = AppDirectory::new(store.clone());
        let recovered = directory
            .get_operation("owner", &operation_id)
            .await
            .unwrap()
            .expect("uncertain Server operation must survive reopen");
        assert_eq!(recovered.status, "unknown", "{label}");
        assert_eq!(recovered.payload_hash, digest, "{label}");
        let owner = OwnerScope::new("owner").unwrap();
        let pending = store
            .backend()
            .get_operation(&owner, &operation_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pending.phase, OperationPhase::Uncertain, "{label}");
        assert!(!pending.phase.is_terminal(), "{label}");
        assert!(pending.result.is_none(), "{label}");
        let duplicate = sample_op("owner", session_id, &operation_id);
        assert!(
            directory.create_operation(duplicate).await.is_err(),
            "{label}"
        );
        store.drain().await.unwrap();
    }

    bridge.shutdown().await;
    let mut bridge = BridgeControl::open(host_root, scope.clone(), effects.clone())
        .await
        .unwrap();
    let (sender, mut resumed_receiver) = mpsc::channel(32);
    host.attach_with_bridge_instance(
        sender,
        2,
        bridge.lease_generation().to_owned(),
        bridge.descriptor().bridge_instance_id.clone(),
    )
    .unwrap();
    let mut reconcile = {
        let host = Arc::clone(&host);
        tokio::spawn(async move { host.reconcile().await })
    };
    loop {
        let frame = tokio::select! {
            result = &mut reconcile => {
                result.unwrap().unwrap();
                break;
            }
            frame = next_frame(&mut resumed_receiver) => frame,
        };
        if let HostFrame::Status {
            operation_id: observed_id,
            ..
        } = &frame
        {
            assert_eq!(observed_id, &operation_id);
        }
        assert_no_mutation(&frame);
        bridge.dispatch(frame).await.unwrap();
        let reply = tokio::time::timeout(std::time::Duration::from_secs(5), bridge.next_frame())
            .await
            .expect("restarted production Bridge response timed out")
            .expect("restarted production Bridge closed without a response");
        host.receive(2, reply).unwrap();
    }
    assert!(host.is_ready());
    assert!(host.unresolved_operations().is_empty());
    assert_eq!(
        effects.count(),
        1,
        "reconciliation must not re-dispatch the Host effect"
    );
    assert!(
        host.operations(100).iter().any(|entry| {
            entry["operation_id"] == operation_id && entry["state"] == "completed"
        })
    );
    while let Ok(frame) = resumed_receiver.try_recv() {
        assert!(
            !matches!(
                frame,
                HostFrame::Request {
                    method: HostRequest::Mutate(_),
                    ..
                }
            ),
            "{label}: no Host mutation may be redispatched"
        );
    }

    observe_and_settle(
        open_store,
        host_root,
        label,
        &mut bridge,
        scope,
        operation_id,
        false,
    )
    .await;
}

async fn observe_and_settle(
    open_store: impl AsyncFn() -> AppStorage,
    host_root: &Path,
    label: &str,
    bridge: &mut BridgeControl,
    scope: BindingScope,
    operation_id: String,
    retired: bool,
) {
    let digest = payload_digest(&HostRequest::Mutate(write_request())).unwrap();
    // AppDirectory is the Server storage observation surface used here. The generic
    // Host mutation has no production Manager settlement entry point, so this test
    // persists its observed receipt through the same revision-guarded directory API.
    let completed_value = {
        // Read the authoritative Host receipt from the restarted Bridge via Status.
        let status_request_id = "host-recovery-durable-receipt".to_owned();
        bridge
            .dispatch(HostFrame::Status {
                request_id: status_request_id.clone(),
                operation_id: operation_id.clone(),
                lease_generation: bridge.lease_generation().to_owned(),
            })
            .await
            .unwrap();
        let HostFrame::Receipt {
            request_id,
            receipt: Some(receipt),
        } = tokio::time::timeout(std::time::Duration::from_secs(5), bridge.next_frame())
            .await
            .expect("Host receipt observation timed out")
            .unwrap()
        else {
            panic!("expected durable Host receipt after Bridge restart")
        };
        assert_eq!(request_id, status_request_id);
        assert_eq!(receipt.operation_id, operation_id);
        assert_eq!(receipt.payload_digest, digest);
        assert_eq!(receipt.scope, scope);
        match receipt.state {
            microcrab_host_protocol::ReceiptState::Completed(Ok(value)) => value,
            _ => panic!("expected successful durable Host receipt"),
        }
    };
    {
        let store = open_store().await;
        let directory = AppDirectory::new(store.clone());
        let mut recovered = directory
            .get_operation("owner", &operation_id)
            .await
            .unwrap()
            .expect("operation must remain available for durable settlement");
        assert_eq!(recovered.status, "unknown", "{label}");
        assert_eq!(recovered.session_id, SID);
        assert_eq!(recovered.owner, "owner");
        assert_eq!(recovered.method, "host.mutate");
        assert_eq!(recovered.payload_hash, digest);
        recovered.status = "completed".into();
        recovered.result = Some(completed_value.clone());
        recovered.revision += 1;
        recovered.updated_at_ms += 1;
        let expected_revision = recovered.revision - 1;
        directory
            .replace_operation("owner", expected_revision, recovered)
            .await
            .unwrap();
        store.drain().await.unwrap();
    }
    {
        let store = open_store().await;
        let directory = AppDirectory::new(store.clone());
        let observed = directory
            .get_operation("owner", &operation_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(observed.status, "completed", "{label}");
        assert_eq!(observed.result, Some(completed_value), "{label}");
        let owner = OwnerScope::new("owner").unwrap();
        let settled = store
            .backend()
            .get_operation(&owner, &operation_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(settled.phase, OperationPhase::Succeeded, "{label}");
        assert_eq!(settled.binding.input_hash.to_hex(), digest);
        if retired {
            store
                .backend()
                .verify_purge_eligible(&owner, SID)
                .await
                .unwrap();
            store
                .backend()
                .purge_retired_root(&owner, SID)
                .await
                .unwrap();
        }
        assert_eq!(
            std::fs::read(host_root.join("host_effect.txt")).unwrap(),
            b"exact-once-native-host-bytes",
            "{label}: the original NativeHost effect remains intact"
        );
        store.drain().await.unwrap();
    }
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn b2_real_native_host_lost_ack_observed_without_redispatch_file() {
    let temp = TempDir::new().unwrap();
    let host_root = temp.path().join("native-host");
    std::fs::create_dir_all(&host_root).unwrap();
    let store_root = temp.path().join("app-store");
    lost_ack_is_observed_without_redispatch(
        async || AppStorage::open_file(&store_root, "b2-real-host", CAP).unwrap(),
        &host_root,
        "file",
        false,
    )
    .await;
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn b2_real_native_host_lost_ack_observed_without_redispatch_sqlite() {
    let temp = TempDir::new().unwrap();
    let host_root = temp.path().join("native-host");
    std::fs::create_dir_all(&host_root).unwrap();
    let db = temp.path().join("app-store.sqlite");
    lost_ack_is_observed_without_redispatch(
        async || AppStorage::open_sqlite(&db, "b2-real-host", CAP).unwrap(),
        &host_root,
        "sqlite",
        false,
    )
    .await;
}

// The new proxy knows nothing about the old process. HostProxy::reconcile only
// polls operations retained in that proxy, so after a cold restart the caller
// must recover the identity from durable Server storage and issue Status.
async fn cold_restart(
    test_name: &str,
    label: &str,
    pg_run: Option<uuid::Uuid>,
    open: impl AsyncFn(&Path) -> AppStorage,
) {
    if let Some(root) = std::env::var_os(CHILD_DIR) {
        let root = std::path::PathBuf::from(root);
        let host_root = root.join("native-host");
        std::fs::create_dir(&host_root).unwrap();
        lost_ack_is_observed_without_redispatch(
            async || open(&root).await,
            &host_root,
            label,
            true,
        )
        .await;
        panic!("child must terminate at the lost-ACK boundary");
    }

    let root = TempDir::new().unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args(["--test-threads=1", "--exact", test_name])
        .env(CHILD_DIR, root.path());
    if let Some(run) = pg_run {
        // Only this ignored PostgreSQL test inherits the existing test URL.
        // The run UUID identifies the schema reserved by its parent process.
        child
            .arg("--include-ignored")
            .env(CHILD_PG_RUN, run.simple().to_string());
    } else {
        child
            .env_remove("MICROCRAB_TEST_POSTGRES_URL")
            .env_remove(CHILD_PG_RUN);
    }
    let status = child.status().unwrap();
    assert_eq!(
        status.code(),
        Some(LOST_ACK_EXIT),
        "child must verify precisely one effect before exit"
    );

    let host_root = root.path().join("native-host");
    let open_store = async || open(root.path()).await;
    let (operation_id, scope, project) = {
        let store = open_store().await;
        let directory = AppDirectory::new(store.clone());
        let [pending]: [OperationRecord; 1] = directory
            .list_operations("owner", SID)
            .await
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(pending.status, "unknown");
        assert_eq!(pending.owner, "owner");
        assert_eq!(pending.session_id, SID);
        assert!(pending.result.is_none());
        assert_eq!(pending.method, "host.mutate");
        assert_eq!(
            pending.payload_hash,
            payload_digest(&HostRequest::Mutate(write_request())).unwrap()
        );
        let owner = OwnerScope::new("owner").unwrap();
        let row = store
            .backend()
            .get_operation(&owner, &pending.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.phase, OperationPhase::Uncertain);
        assert_eq!(row.binding.input_hash.to_hex(), pending.payload_hash);
        assert!(row.result.is_none());
        assert!(directory.create_operation(pending.clone()).await.is_err());
        let pins = AppExecutionPins::new(store.clone());
        let bound = pins.session(SID).await.unwrap().unwrap();
        assert_eq!(bound.session_id, SID);
        assert_eq!(bound.project.project_id, PROJECT);
        assert_eq!(bound.project.owner, pending.owner);
        let grant = pins
            .grant(&bound.project.project_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(grant.owner, pending.owner);
        assert_eq!(grant.project_id, bound.project.project_id);
        assert_eq!(grant.backend_id, pins.backend_id().await.unwrap());
        let scope = BindingScope::project(grant.backend_id, grant.binding_id, grant.project_id);
        // Retirement may hide a Session, but cannot remove an unresolved effect.
        assert_eq!(directory.remove("owner", SID, 1).await.unwrap(), 0);
        assert!(matches!(
            store.backend().verify_purge_eligible(&owner, SID).await,
            Err(StoreError::Pending(_))
        ));
        assert!(matches!(
            store.backend().purge_retired_root(&owner, SID).await,
            Err(StoreError::Pending(_))
        ));
        store.drain().await.unwrap();
        (pending.id, scope, bound.project)
    };

    let effects = EffectCounter::default();
    let mut bridge = BridgeControl::open(&host_root, scope.clone(), effects.clone())
        .await
        .unwrap();
    assert_eq!(project_binding(&bridge), project);
    let host = Arc::new(HostProxy::new(bridge.descriptor().clone()).unwrap());
    assert!(host.operations(100).is_empty());
    assert!(host.unresolved_operations().is_empty());
    let mut receiver = ready_with_scope(&host, 1, scope.clone(), &mut bridge).await;
    observe_and_settle(
        open_store,
        &host_root,
        label,
        &mut bridge,
        scope,
        operation_id,
        true,
    )
    .await;
    while let Ok(frame) = receiver.try_recv() {
        assert_no_mutation(&frame);
    }
    assert_eq!(
        effects.count(),
        0,
        "the new process must never dispatch a mutation"
    );
    bridge.shutdown().await;
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn b2_cold_restart_observes_native_host_file() {
    cold_restart("storage::tests::crash_and_host_recovery::host_recovery::b2_cold_restart_observes_native_host_file",
        "file", None, async |path: &Path| AppStorage::open_file(path.join("app-store"), "b2-real-host", CAP).unwrap()).await;
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn b2_cold_restart_observes_native_host_sqlite() {
    cold_restart("storage::tests::crash_and_host_recovery::host_recovery::b2_cold_restart_observes_native_host_sqlite",
        "sqlite", None, async |path: &Path| AppStorage::open_sqlite(path.join("app-store.sqlite"), "b2-real-host", CAP).unwrap()).await;
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn b2_cold_restart_observes_native_host_postgres() {
    use futures_util::FutureExt;

    let is_child = std::env::var_os(CHILD_DIR).is_some();
    let run = if is_child {
        uuid::Uuid::parse_str(&std::env::var(CHILD_PG_RUN).expect("missing parent run ID"))
            .expect("invalid parent run ID")
    } else {
        uuid::Uuid::new_v4()
    };
    let schema = format!("mc_b2_{}", run.simple());
    let test_url = || {
        std::env::var("MICROCRAB_TEST_POSTGRES_URL")
            .unwrap_or_else(|_| panic!("requires MICROCRAB_TEST_POSTGRES_URL"))
    };
    let scenario = cold_restart(
        "storage::tests::crash_and_host_recovery::host_recovery::b2_cold_restart_observes_native_host_postgres",
        "postgres",
        Some(run),
        async |_: &Path| {
            AppStorage::open_postgres(PostgresOpenOptions {
                url: test_url(),
                schema: schema.clone(),
                namespace: "b2-real-host".into(),
                frame_cap: CAP,
                max_conns: 4,
                read_only: false,
            })
            .await
            .unwrap_or_else(|_| panic!("failed to open isolated PostgreSQL Host recovery store"))
        },
    );
    if is_child {
        scenario.await;
        panic!("child did not exit at the lost-ACK cut");
    }

    // Only the parent reserves and drops its freshly generated schema. The
    // subprocess deliberately skips destructors. Always clean up on assertion failure.
    let (admin, connection) = tokio_postgres::connect(&test_url(), tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|_| panic!("failed to connect to PostgreSQL test database"));
    tokio::spawn(async move {
        let _ = connection.await;
    });
    admin
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .expect("reserve isolated Host recovery schema");
    let result = std::panic::AssertUnwindSafe(scenario).catch_unwind().await;
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .expect("drop isolated Host recovery schema");
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}
