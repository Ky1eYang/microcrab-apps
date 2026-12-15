use super::*;

async fn wait_for_intent(
    bridge: &Bridge,
    operation: &str,
    mut start: std::pin::Pin<&mut impl Future>,
) {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            assert!(futures_util::poll!(&mut start).is_pending());
            if bridge.executing.lock().unwrap().contains_key(operation) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(matches!(
        bridge
            .receipts
            .lock()
            .await
            .get(operation)
            .unwrap()
            .unwrap()
            .state,
        ReceiptState::Intent
    ));
}

#[tokio::test]
async fn stalled_reap_does_not_block_sibling_or_abandon_the_worker() {
    let root = tempfile::tempdir().unwrap();
    let (bridge, token) = Bridge::open(root.path()).unwrap();
    let (_, lease) = pair(&bridge, token).await;
    let stalled: ProcessStarted =
        serde_json::from_value(rpc(&bridge, &lease, request(interactive())).await.unwrap())
            .unwrap();
    let sibling: ProcessStarted =
        serde_json::from_value(rpc(&bridge, &lease, request(interactive())).await.unwrap())
            .unwrap();
    let owned = bridge
        .owned_process(stalled.handle, &scope(), &lease)
        .await
        .unwrap();
    let other = bridge
        .owned_process(sibling.handle, &scope(), &lease)
        .await
        .unwrap();
    let guard = owned.hold_release().await;
    tokio::time::timeout(
        Duration::from_secs(3),
        bridge.release_controller_processes(&lease),
    )
    .await
    .unwrap();
    assert!(
        bridge
            .host
            .status(&Default::default(), other.handle)
            .await
            .is_err()
    );
    assert!(
        bridge
            .host
            .status(&Default::default(), owned.handle)
            .await
            .is_ok()
    );
    drop(guard);
    tokio::time::timeout(Duration::from_secs(3), async {
        while !bridge.process_inventory(&scope(), &lease).await.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!bridge.host.has_running_processes());
}

#[tokio::test]
async fn failed_launch_receipt_reaps_only_the_unpublished_process() {
    use std::io::Write;
    let root = tempfile::tempdir().unwrap();
    let (bridge, token) = Bridge::open(root.path()).unwrap();
    let (_, lease) = pair(&bridge, token).await;
    let sibling: ProcessStarted =
        serde_json::from_value(rpc(&bridge, &lease, request(interactive())).await.unwrap())
            .unwrap();
    let gate = bridge.hold_process_admission().await;
    let operation = Uuid::new_v4().to_string();
    let start = bridge.execute(
        operation.clone(),
        lease.clone(),
        5000,
        request(interactive()),
        CancellationToken::new(),
    );
    tokio::pin!(start);
    wait_for_intent(&bridge, &operation, start.as_mut()).await;
    // Only the completion write sees the corrupt append position, not the intent.
    let wal = bridge.state_dir.join("receipts/fence.wal");
    let mut extra = std::fs::OpenOptions::new().append(true).open(wal).unwrap();
    extra.write_all(&[0xff]).unwrap();
    extra.sync_all().unwrap();
    drop(extra);
    drop(gate);
    let error = tokio::time::timeout(Duration::from_secs(6), start)
        .await
        .unwrap()
        .0
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert!(error.message.contains("durable completion failed"));
    assert!(bridge.check_lease(&lease).await.is_ok());
    let inventory = bridge.process_inventory(&scope(), &lease).await;
    let native = bridge
        .owned_process(sibling.handle, &scope(), &lease)
        .await
        .unwrap();
    let status = bridge
        .host
        .status(&Default::default(), native.handle)
        .await
        .unwrap();
    assert_eq!(status.pid, sibling.pid);
    assert!(matches!(status.state, ProcessState::Running));
    bridge.release_controller_processes(&lease).await;
    assert_eq!(inventory.len(), 1);
    assert_eq!(inventory[0].handle, sibling.handle);
    assert_eq!(inventory[0].pid, sibling.pid);
    assert!(!bridge.host.has_running_processes());
}

#[tokio::test]
async fn cancelled_before_native_spawn_has_no_pid_and_a_known_rejection() {
    let root = tempfile::tempdir().unwrap();
    let (bridge, token) = Bridge::open(root.path()).unwrap();
    let (_, lease) = pair(&bridge, token).await;
    let sibling: ProcessStarted =
        serde_json::from_value(rpc(&bridge, &lease, request(interactive())).await.unwrap())
            .unwrap();
    let gate = bridge.hold_process_admission().await;
    let cancel = CancellationToken::new();
    let operation = Uuid::new_v4().to_string();
    let start = bridge.execute(
        operation.clone(),
        lease.clone(),
        5000,
        request(interactive()),
        cancel.clone(),
    );
    tokio::pin!(start);
    wait_for_intent(&bridge, &operation, start.as_mut()).await;
    cancel.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), start)
        .await
        .unwrap()
        .0
        .unwrap_err();
    drop(gate);
    let inventory = bridge.process_inventory(&scope(), &lease).await;
    assert_eq!(inventory.len(), 1);
    assert_eq!(inventory[0].handle, sibling.handle);
    assert_eq!(inventory[0].pid, sibling.pid);
    let receipt = bridge
        .receipts
        .lock()
        .await
        .get(&operation)
        .unwrap()
        .unwrap();
    bridge.release_controller_processes(&lease).await;
    assert_eq!(
        error.code,
        ErrorCode::Cancelled,
        "{error:?}; receipt: {:?}",
        receipt.state
    );
    assert!(
        matches!(receipt.state, ReceiptState::Completed(Err(reason)) if reason.code == ErrorCode::Cancelled)
    );
}

#[tokio::test]
async fn settlement_cannot_overtake_publication_of_an_active_release() {
    let root = tempfile::tempdir().unwrap();
    let (bridge, token) = Bridge::open(root.path()).unwrap();
    let (_, lease) = pair(&bridge, token).await;
    let started: ProcessStarted =
        serde_json::from_value(rpc(&bridge, &lease, request(interactive())).await.unwrap())
            .unwrap();
    let owned = bridge
        .owned_process(started.handle, &scope(), &lease)
        .await
        .unwrap();
    let release_gate = owned.hold_release().await;
    let receipts = bridge.receipts.lock().await;
    let operation = Uuid::new_v4().to_string();
    let method = HostRequest::ProcessRelease {
        handle: started.handle,
    };
    let settle = HostRequest::SettleUnknown {
        operation_id: operation.clone(),
        payload_digest: payload_digest(&method).unwrap(),
        scope: scope(),
    };
    let release = bridge.execute(
        operation.clone(),
        lease.clone(),
        5000,
        method,
        CancellationToken::new(),
    );
    tokio::pin!(release);
    let settlement = rpc(&bridge, &lease, settle);
    tokio::pin!(settlement);
    // Both callers queue on the receipt store, release first. Only the first
    // caller may transition this operation while its native work is active.
    assert!(futures_util::poll!(&mut release).is_pending());
    assert!(futures_util::poll!(&mut settlement).is_pending());
    drop(receipts);
    let result = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::select! {
            _ = &mut release => panic!("release should be held"),
            result = &mut settlement => result,
        }
    })
    .await
    .unwrap();
    drop(release_gate);
    let completed = release.await.0;
    assert_eq!(result.unwrap_err().code, ErrorCode::OutcomeUnknown);
    completed.unwrap();
    assert!(matches!(
        bridge
            .receipts
            .lock()
            .await
            .get(&operation)
            .unwrap()
            .unwrap()
            .state,
        ReceiptState::Completed(Ok(serde_json::Value::Null))
    ));
}

#[tokio::test]
async fn cancelled_queued_launch_remains_observable_without_a_pid() {
    use crate::session::{ControlDecision, Live, negotiate_control};
    let root = tempfile::tempdir().unwrap();
    let (bridge, token) = Bridge::open(root.path()).unwrap();
    let (_, lease) = pair(&bridge, token).await;
    let (_, features) = negotiate_control(&bridge, &lease, Default::default())
        .await
        .unwrap();
    let (tx, mut replies) = tokio::sync::mpsc::channel(8);
    let (diagnostics, _events) = tokio::sync::mpsc::channel(8);
    let live = Live::new(
        bridge.clone(),
        lease.clone(),
        tx.clone(),
        tx,
        diagnostics,
        true,
        (false, false, features),
    );
    let gate = bridge.admission.lock().await;
    let request_id = Uuid::new_v4().to_string();
    let operation = Uuid::new_v4().to_string();
    let method = request(interactive());
    let digest = payload_digest(&method).unwrap();
    assert!(matches!(
        live.on_control(HostFrame::Request {
            request_id: request_id.clone(),
            operation_id: operation.clone(),
            lease_generation: lease.clone(),
            remaining_budget_ms: 5000,
            method,
        })
        .await,
        ControlDecision::Continue
    ));
    assert!(matches!(
        live.on_control(HostFrame::Cancel {
            request_id,
            lease_generation: lease.clone(),
        })
        .await,
        ControlDecision::Continue
    ));
    let Some(HostFrame::Response {
        operation_id,
        result: Err(reason),
        ..
    }) = tokio::time::timeout(Duration::from_secs(2), replies.recv())
        .await
        .unwrap()
    else {
        panic!("expected queued rejection")
    };
    drop(gate);
    assert_eq!(operation_id, operation);
    assert_eq!(reason.code, ErrorCode::Cancelled);
    assert!(matches!(
        live.on_control(HostFrame::Status {
            request_id: Uuid::new_v4().to_string(),
            operation_id: operation.clone(),
            lease_generation: lease.clone(),
        })
        .await,
        ControlDecision::Continue
    ));
    let Some(HostFrame::Receipt { receipt, .. }) =
        tokio::time::timeout(Duration::from_secs(2), replies.recv())
            .await
            .unwrap()
    else {
        panic!("expected status")
    };
    let receipt = receipt.expect("queued cancellation must have a terminal rejection");
    assert_eq!(receipt.operation_id, operation);
    assert_eq!(receipt.payload_digest, digest);
    assert_eq!(receipt.scope, scope());
    assert!(matches!(receipt.state, ReceiptState::Completed(Err(error)) if error == reason));
    assert!(bridge.process_inventory(&scope(), &lease).await.is_empty());
    live.shutdown("test_controller_lost").await;
}

#[tokio::test]
async fn live_controller_recovers_exact_launch_pid_from_original_operation() {
    use crate::session::{ControlDecision, Live, negotiate_control};
    let root = tempfile::tempdir().unwrap();
    let (bridge, token) = Bridge::open(root.path()).unwrap();
    let (_, lease) = pair(&bridge, token).await;
    let (_, features) = negotiate_control(&bridge, &lease, Default::default())
        .await
        .unwrap();
    let (tx, mut replies) = tokio::sync::mpsc::channel(8);
    let (diagnostics, _events) = tokio::sync::mpsc::channel(8);
    let live = Live::new(
        bridge.clone(),
        lease.clone(),
        tx.clone(),
        tx,
        diagnostics,
        true,
        (false, false, features),
    );
    let mut pids = Vec::new();
    for _ in 0..2 {
        let operation = Uuid::new_v4().to_string();
        let method = request(interactive());
        let digest = payload_digest(&method).unwrap();
        let request_id = Uuid::new_v4().to_string();
        assert!(matches!(
            live.on_control(HostFrame::Request {
                request_id: request_id.clone(),
                operation_id: operation.clone(),
                lease_generation: lease.clone(),
                remaining_budget_ms: 5000,
                method,
            })
            .await,
            ControlDecision::Continue
        ));
        let Some(HostFrame::Response {
            request_id: reply,
            operation_id,
            result: Ok(value),
        }) = tokio::time::timeout(Duration::from_secs(6), replies.recv())
            .await
            .unwrap()
        else {
            panic!("expected process launch response")
        };
        assert_eq!(reply, request_id);
        assert_eq!(operation_id, operation);
        let started: ProcessStarted = serde_json::from_value(value).unwrap();
        let query = Uuid::new_v4().to_string();
        assert!(matches!(
            live.on_control(HostFrame::Status {
                request_id: query.clone(),
                operation_id: operation.clone(),
                lease_generation: lease.clone(),
            })
            .await,
            ControlDecision::Continue
        ));
        let Some(HostFrame::Receipt {
            request_id,
            receipt: Some(receipt),
        }) = tokio::time::timeout(Duration::from_secs(2), replies.recv())
            .await
            .unwrap()
        else {
            panic!("expected original launch receipt")
        };
        assert_eq!(request_id, query);
        assert_eq!(receipt.operation_id, operation);
        assert_eq!(receipt.payload_digest, digest);
        assert_eq!(receipt.scope, scope());
        let ReceiptState::Completed(Ok(result)) = receipt.state else {
            panic!("launch not recorded")
        };
        let recovered: ProcessStarted = serde_json::from_value(result).unwrap();
        assert_eq!(recovered.handle, started.handle);
        assert_eq!(recovered.pid, started.pid);
        let owned = bridge
            .owned_process(recovered.handle, &scope(), &lease)
            .await
            .unwrap();
        let native = bridge
            .host
            .pid(&Default::default(), owned.handle)
            .await
            .unwrap();
        assert_eq!(Some(native), recovered.pid);
        pids.push(native);
    }
    assert_ne!(pids[0], pids[1]);
    assert_eq!(bridge.process_inventory(&scope(), &lease).await.len(), 2);
    live.shutdown("test_controller_lost").await;
    assert!(!bridge.host.has_running_processes());
}

#[tokio::test]
async fn queued_fifth_start_does_not_block_controls_or_scope_inventory() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let root = tempfile::tempdir().unwrap();
        let (bridge, token) = Bridge::open(root.path()).unwrap();
        let (_, lease) = pair(&bridge, token).await;
        let mut held = Vec::new();
        for _ in 0..4 {
            let job: ProcessStarted =
                serde_json::from_value(rpc(&bridge, &lease, request(interactive())).await.unwrap())
                    .unwrap();
            held.push(job);
        }
        let fifth = rpc(&bridge, &lease, request(interactive()));
        tokio::pin!(fifth);
        let started_at = std::time::Instant::now();
        loop {
            assert!(futures_util::poll!(&mut fifth).is_pending());
            if !bridge.executing.lock().unwrap().is_empty() {
                break;
            }
            assert!(started_at.elapsed() < Duration::from_secs(5));
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        // Polling the start once reaches the exhausted native permit. No lock
        // needed by these controls may be retained by that pending admission.
        let inventory: Vec<ProcessStarted> = serde_json::from_value(
            rpc(&bridge, &lease, HostRequest::ProcessInventory)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(inventory.len(), 4);
        let status: ProcessStatus = serde_json::from_value(
            rpc(
                &bridge,
                &lease,
                HostRequest::ProcessStatus {
                    handle: held[0].handle,
                },
            )
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(status.pid, held[0].pid);
        assert!(matches!(status.state, ProcessState::Running));
        rpc(
            &bridge,
            &lease,
            HostRequest::ProcessKill {
                handle: held[0].handle,
                force: true,
            },
        )
        .await
        .unwrap();
        let admitted: ProcessStarted = serde_json::from_value(fifth.await.unwrap()).unwrap();
        assert_ne!(admitted.handle, held[0].handle);
        for job in held.into_iter().chain(std::iter::once(admitted)) {
            rpc(
                &bridge,
                &lease,
                HostRequest::ProcessRelease { handle: job.handle },
            )
            .await
            .unwrap();
        }
        assert!(bridge.process_inventory(&scope(), &lease).await.is_empty());
    })
    .await
    .expect("controls and fifth admission must complete without the RPC deadline");
}

#[tokio::test]
async fn disconnected_controller_reaps_only_its_own_processes() {
    let root = tempfile::tempdir().unwrap();
    let (bridge, token) = Bridge::open(root.path()).unwrap();
    let (credential, first) = pair(&bridge, token).await;
    let old: ProcessStarted =
        serde_json::from_value(rpc(&bridge, &first, request(interactive())).await.unwrap())
            .unwrap();
    let native = bridge
        .owned_process(old.handle, &scope(), &first)
        .await
        .unwrap();
    let HostFrame::Hello {
        lease_generation: second,
        ..
    } = bridge
        .authenticate(HostFrame::Resume {
            expected_idle_instance: None,
            credential,
            scope: scope(),
            directory: None,
            expected_host_id: None,
            expected_workspace_id: None,
            expected_descriptor_digest: None,
            expected_workspace_root: None,
        })
        .await
        .unwrap()
    else {
        panic!("resume")
    };
    let new: ProcessStarted =
        serde_json::from_value(rpc(&bridge, &second, request(interactive())).await.unwrap())
            .unwrap();
    bridge.release_controller_processes(&first).await;
    bridge.release_controller_processes(&first).await;
    assert!(
        bridge
            .host
            .status(&microcrab_host_api::OpContext::default(), native.handle)
            .await
            .is_err()
    );
    assert!(
        bridge
            .owned_process(old.handle, &scope(), &first)
            .await
            .is_err()
    );
    assert!(
        bridge
            .owned_process(new.handle, &scope(), &second)
            .await
            .is_ok()
    );
    assert!(rpc(&bridge, &first, request(interactive())).await.is_err());
    bridge.release_controller_processes(&second).await;
    assert!(!bridge.host.has_running_processes());
    assert!(bridge.process_inventory(&scope(), &second).await.is_empty());
}

#[tokio::test]
async fn replacement_controller_cannot_inherit_jobs_or_observe_old_handles() {
    let root = tempfile::tempdir().unwrap();
    let (bridge, token) = Bridge::open(root.path()).unwrap();
    let (credential, first_lease) = pair(&bridge, token).await;
    let started: ProcessStarted = serde_json::from_value(
        rpc(&bridge, &first_lease, request(interactive()))
            .await
            .unwrap(),
    )
    .unwrap();
    let native = bridge
        .owned_process(started.handle, &scope(), &first_lease)
        .await
        .unwrap();
    assert!(
        bridge
            .process_inventory(&scope(), "another")
            .await
            .is_empty()
    );
    assert!(
        bridge
            .owned_process(started.handle, &scope(), "another")
            .await
            .is_err()
    );
    assert!(
        bridge
            .release_owned_process(started.handle, &scope(), "another")
            .await
            .is_err()
    );
    assert!(bridge.host.has_running_processes());
    let hello = bridge
        .authenticate(HostFrame::Resume {
            expected_idle_instance: None,
            credential,
            scope: scope(),
            directory: None,
            expected_host_id: None,
            expected_workspace_id: None,
            expected_descriptor_digest: None,
            expected_workspace_root: None,
        })
        .await
        .unwrap();
    let HostFrame::Hello {
        lease_generation, ..
    } = hello
    else {
        panic!("resume")
    };
    let inventory: Vec<ProcessStarted> = serde_json::from_value(
        rpc(&bridge, &lease_generation, HostRequest::ProcessInventory)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(inventory.is_empty());
    let foreign = foreign_scope();
    assert!(
        bridge
            .process_inventory(&foreign, &lease_generation)
            .await
            .is_empty()
    );
    assert!(
        rpc(
            &bridge,
            &lease_generation,
            HostRequest::ProcessStatus {
                handle: started.handle,
            }
        )
        .await
        .is_err()
    );
    assert!(
        bridge
            .host
            .status(&microcrab_host_api::OpContext::default(), native.handle)
            .await
            .is_err()
    );
    assert!(!bridge.host.has_running_processes());
    assert!(
        bridge
            .process_inventory(&scope(), &lease_generation)
            .await
            .is_empty()
    );
}
