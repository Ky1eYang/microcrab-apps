use super::*;

#[tokio::test]
async fn virtual_process_has_no_os_pid_and_rejects_fabricated_pid_changes() {
    let mut descriptor = process_descriptor();
    descriptor.platform = "browser".into();
    descriptor.info.os_family = microcrab_host_api::OsFamily::Other;
    descriptor.info.os = "browser".into();
    descriptor.info.arch = "wasm32".into();
    descriptor.info.shell = "wasmsh".into();
    descriptor
        .supported_primitives
        .retain(|name| name != "process.spawn" && name != "process.pid");
    descriptor.descriptor_digest = descriptor_fingerprint(&descriptor).unwrap();
    let host = HostProxy::new(descriptor).unwrap();
    let mut receiver = ready(&host, 1).await;
    let handle = admit_with_pid(&host, &mut receiver, 2001, None).await;
    assert_eq!(stored_pid(&host, handle), None);
    for fabricated in [false, true] {
        let status = {
            let host = host.clone();
            tokio::spawn(async move {
                ProcessApi::status(host.as_ref(), &OpContext::default(), handle).await
            })
        };
        let HostFrame::Request {
            request_id,
            operation_id,
            method: HostRequest::ProcessStatus { handle: actual },
            ..
        } = next_rpc(&mut receiver).await
        else {
            panic!("virtual status request")
        };
        assert_eq!(actual, relay_handle(2001));
        let mut reply = json!({"state":"running", "elapsed_s":1});
        if fabricated {
            reply["pid"] = json!(1234);
        }
        host.receive(
            1,
            HostFrame::Response {
                request_id,
                operation_id,
                result: Ok(reply),
            },
        )
        .unwrap();
        let result = status.await.unwrap();
        if fabricated {
            assert!(
                matches!(result, Err(error) if error.category == microcrab_host_api::ErrorCategory::Io)
            );
        } else {
            assert_eq!(result.unwrap().pid, None);
        }
    }
    let error = ProcessApi::pid(host.as_ref(), &OpContext::default(), handle)
        .await
        .unwrap_err();
    assert_eq!(
        error.category,
        microcrab_host_api::ErrorCategory::Unsupported
    );
    assert_eq!(stored_pid(&host, handle), None);
    let unknown = ProcessApi::pid(host.as_ref(), &OpContext::default(), relay_handle(999999))
        .await
        .unwrap_err();
    assert_eq!(
        unknown.category,
        microcrab_host_api::ErrorCategory::NotFound
    );
    while let Ok(frame) = receiver.try_recv() {
        assert!(
            matches!(frame, HostFrame::Ping { .. }),
            "unsupported PID must not send an RPC"
        );
    }
    host.detach(1);
}

#[tokio::test]
async fn native_pid_rpc_retains_the_receipted_identity() {
    let host = HostProxy::new(process_descriptor()).unwrap();
    let mut receiver = ready(&host, 1).await;
    let handle = admit(&host, &mut receiver, 2002, 4321).await;
    for returned in [4321, 4322] {
        let query = {
            let host = host.clone();
            tokio::spawn(async move {
                ProcessApi::pid(host.as_ref(), &OpContext::default(), handle).await
            })
        };
        let HostFrame::Request {
            request_id,
            operation_id,
            method: HostRequest::ProcessPid { handle: actual },
            ..
        } = next_rpc(&mut receiver).await
        else {
            panic!("native PID request")
        };
        assert_eq!(actual, relay_handle(2002));
        host.receive(
            1,
            HostFrame::Response {
                request_id,
                operation_id,
                result: Ok(json!(returned)),
            },
        )
        .unwrap();
        let result = query.await.unwrap();
        if returned == 4321 {
            assert_eq!(result.unwrap(), returned);
        } else {
            assert!(
                matches!(result, Err(error) if error.category == microcrab_host_api::ErrorCategory::Io)
            );
        }
    }
    assert_eq!(stored_pid(&host, handle), Some(4321));
    host.detach(1);
}

#[tokio::test]
async fn inventory_waits_for_delivered_start_handle_installation() {
    use std::{
        future::{Future, poll_fn},
        task::Poll,
    };
    let host = HostProxy::new(process_descriptor()).unwrap();
    let mut receiver = ready(&host, 1).await;
    let ctx = OpContext::default();
    let start = host.launch(&ctx, request());
    tokio::pin!(start);
    assert!(
        poll_fn(|cx| Poll::Ready(start.as_mut().poll(cx)))
            .await
            .is_pending()
    );
    let HostFrame::Request {
        request_id,
        operation_id,
        method: HostRequest::ShellLaunch(_),
        ..
    } = next_rpc(&mut receiver).await
    else {
        panic!("start")
    };
    host.receive(
        1,
        HostFrame::Response {
            request_id,
            operation_id,
            result: Ok(serde_json::to_value(ProcessStarted {
                handle: relay_handle(1401),
                pid: Some(4567),
                revision: 0,
            })
            .unwrap()),
        },
    )
    .unwrap();
    // Deliberately do not poll the caller: the receipt has arrived but its
    // Session-facing handle has not yet been installed in processes.entries.
    assert!(host.processes.entries.lock().unwrap().is_empty());
    let reconcile = host.reconcile();
    tokio::pin!(reconcile);
    assert!(
        poll_fn(|cx| Poll::Ready(reconcile.as_mut().poll(cx)))
            .await
            .is_pending()
    );
    let HostFrame::Request {
        request_id,
        operation_id,
        method: HostRequest::Recovery,
        ..
    } = next_rpc(&mut receiver).await
    else {
        panic!("recovery")
    };
    host.receive(
        1,
        HostFrame::Response {
            request_id,
            operation_id,
            result: Ok(json!([])),
        },
    )
    .unwrap();
    assert!(
        poll_fn(|cx| Poll::Ready(reconcile.as_mut().poll(cx)))
            .await
            .is_pending()
    );
    assert!(
        receiver.try_recv().is_err(),
        "inventory must wait for the start owner"
    );
    let handle = start.await.unwrap();
    assert_eq!(stored_pid(&host, handle), Some(4567));
    assert!(
        poll_fn(|cx| Poll::Ready(reconcile.as_mut().poll(cx)))
            .await
            .is_pending()
    );
    answer_inventory(
        &host,
        1,
        &mut receiver,
        vec![ProcessStarted {
            handle: relay_handle(1401),
            pid: stored_pid(&host, handle),
            revision: 0,
        }],
    )
    .await;
    reconcile.await.unwrap();
    assert!(host.is_ready());
    assert!(host.check_process(handle).is_ok());
    assert!(!host.has_unresolved_cleanup());
    assert!(
        receiver.try_recv().is_err(),
        "legitimate startup must never emit orphan release"
    );
    host.detach(1);
}

#[tokio::test]
async fn confirmed_release_waits_for_real_ack_and_clears_cleanup_state() {
    let host = HostProxy::new(process_descriptor()).unwrap();
    let mut receiver = ready(&host, 1).await;
    let handle = admit(&host, &mut receiver, 1201, 3210).await;
    // Session close has already joined kill; release acknowledgement is a
    // separate lifecycle fact and cannot be reported complete at RPC admission.
    let release = {
        let host = host.clone();
        tokio::spawn(async move {
            ProcessApi::release(host.as_ref(), &OpContext::default(), handle).await
        })
    };
    let HostFrame::Request {
        request_id,
        operation_id,
        method: HostRequest::ProcessRelease { handle: handle_id },
        ..
    } = next_rpc(&mut receiver).await
    else {
        panic!("release")
    };
    assert_eq!(handle_id, relay_handle(1201));
    assert!(!release.is_finished());
    assert!(host.has_unresolved_cleanup());
    host.receive(
        1,
        HostFrame::Response {
            request_id,
            operation_id,
            result: Ok(serde_json::Value::Null),
        },
    )
    .unwrap();
    release.await.unwrap().unwrap();
    assert!(!host.has_unresolved_cleanup());
    assert!(!host.has_running_processes());
    assert!(host.processes.entries.lock().unwrap().is_empty());
    host.detach(1);
}

#[tokio::test]
async fn recovery_snapshot_joins_a_release_admitted_during_the_pass() {
    let host = HostProxy::new(process_descriptor()).unwrap();
    let mut receiver = ready(&host, 1).await;
    let local = admit(&host, &mut receiver, 1399, 6999).await;
    let reconcile = {
        let host = host.clone();
        tokio::spawn(async move { host.reconcile().await })
    };
    let HostFrame::Request {
        request_id,
        operation_id,
        method: HostRequest::Recovery,
        ..
    } = next_rpc(&mut receiver).await
    else {
        panic!("recovery")
    };
    let release = {
        let host = host.clone();
        tokio::spawn(async move { host.release(&OpContext::default(), local).await })
    };
    let HostFrame::Request {
        request_id: release_id,
        operation_id: original,
        method: method @ HostRequest::ProcessRelease { .. },
        ..
    } = next_rpc(&mut receiver).await
    else {
        panic!("release")
    };
    let active = OperationReceipt {
        operation_id: original.clone(),
        scope: scope(),
        payload_digest: payload_digest(&method).unwrap(),
        state: ReceiptState::Intent,
    };
    host.receive(
        1,
        HostFrame::Response {
            request_id,
            operation_id,
            result: Ok(json!([active])),
        },
    )
    .unwrap();
    answer_inventory(&host, 1, &mut receiver, vec![]).await;
    assert!(!reconcile.is_finished());
    host.receive(
        1,
        HostFrame::Response {
            request_id: release_id,
            operation_id: original,
            result: Ok(json!(null)),
        },
    )
    .unwrap();
    release.await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(2), reconcile)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(host.is_ready());
    assert!(!host.has_unresolved_cleanup());
    host.detach(1);
}

#[tokio::test]
async fn explicit_reconciliation_cannot_settle_a_live_release() {
    let host = HostProxy::new(process_descriptor()).unwrap();
    let mut receiver = ready(&host, 1).await;
    let local = admit(&host, &mut receiver, 1300, 6660).await;
    let release = {
        let host = host.clone();
        tokio::spawn(async move { host.release(&OpContext::default(), local).await })
    };
    let HostFrame::Request {
        request_id,
        operation_id,
        method: HostRequest::ProcessRelease { .. },
        ..
    } = next_rpc(&mut receiver).await
    else {
        panic!("release")
    };
    tokio::select! {
        result = host.reconcile() => assert!(result.is_err()),
        frame = next_rpc(&mut receiver) => panic!("queried active operation: {frame:?}"),
        _ = tokio::time::sleep(Duration::from_secs(2)) => panic!("reconciliation stalled"),
    }
    host.receive(
        1,
        HostFrame::Response {
            request_id,
            operation_id,
            result: Ok(json!(null)),
        },
    )
    .unwrap();
    release.await.unwrap().unwrap();
    assert!(host.is_ready());
    assert!(!host.has_unresolved_cleanup());
    host.detach(1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_sibling_releases_are_not_unknown_mutations() {
    let host = HostProxy::new(process_descriptor()).unwrap();
    let mut receiver = ready(&host, 1).await;
    let barrier = Arc::new(tokio::sync::Barrier::new(12));
    let mut tasks = tokio::task::JoinSet::new();
    for i in 0..12 {
        let local = admit(&host, &mut receiver, 1400 + i, 7000 + i as u32).await;
        let host = host.clone();
        let barrier = barrier.clone();
        tasks.spawn(async move {
            barrier.wait().await;
            host.release(&OpContext::default(), local).await
        });
    }
    let mut seen = std::collections::HashSet::new();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !tasks.is_empty() {
            tokio::select! {
                result = tasks.join_next() => result.unwrap().unwrap().unwrap(),
                frame = next_rpc(&mut receiver) => {
                    let HostFrame::Request { request_id, operation_id, method: HostRequest::ProcessRelease { handle }, .. } = frame else { panic!("release") };
                    assert!(seen.insert(handle));
                    host.receive(1, HostFrame::Response { request_id, operation_id, result: Ok(json!(null)) }).unwrap();
                }
            }
        }
    }).await.unwrap();
    assert_eq!(seen.len(), 12);
    assert!(!host.has_unresolved_cleanup());
    host.detach(1);
}

#[tokio::test]
async fn pending_release_does_not_block_an_independent_ack() {
    let host = HostProxy::new(process_descriptor()).unwrap();
    let mut receiver = ready(&host, 1).await;
    let a = admit(&host, &mut receiver, 1301, 6661).await;
    let b = admit(&host, &mut receiver, 1302, 6662).await;
    let release = |handle| {
        let host = host.clone();
        tokio::spawn(async move { host.release(&OpContext::default(), handle).await })
    };
    let first = release(a);
    let HostFrame::Request {
        request_id: first_id,
        operation_id: first_operation,
        method: HostRequest::ProcessRelease { handle },
        ..
    } = next_rpc(&mut receiver).await
    else {
        panic!("first release")
    };
    assert_eq!(handle, relay_handle(1301));
    let second = release(b);
    let HostFrame::Request {
        request_id,
        operation_id,
        method: HostRequest::ProcessRelease { handle },
        ..
    } = tokio::time::timeout(Duration::from_secs(1), next_rpc(&mut receiver))
        .await
        .expect("sibling queued behind unrelated release")
    else {
        panic!("second release")
    };
    assert_eq!(handle, relay_handle(1302));
    host.receive(
        1,
        HostFrame::Response {
            request_id,
            operation_id,
            result: Ok(json!(null)),
        },
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(1), second)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!first.is_finished());
    assert!(host.has_unresolved_cleanup());
    host.receive(
        1,
        HostFrame::Response {
            request_id: first_id,
            operation_id: first_operation,
            result: Ok(json!(null)),
        },
    )
    .unwrap();
    first.await.unwrap().unwrap();
    assert!(!host.has_unresolved_cleanup());
    host.detach(1);
}

#[tokio::test]
async fn recovered_release_ack_retires_only_the_original_cleanup_without_replay() {
    recover_release(true).await;
}

#[tokio::test]
async fn unresolved_release_is_neither_acknowledged_nor_replayed() {
    recover_release(false).await;
}

async fn recover_release(confirmed: bool) {
    use microcrab_host_protocol::{ErrorCode, WireError};
    let host = HostProxy::new(process_descriptor()).unwrap();
    let mut receiver = ready(&host, 1).await;
    let local = admit(&host, &mut receiver, 1203, 3212).await;
    let release = {
        let host = host.clone();
        tokio::spawn(async move { host.release(&OpContext::default(), local).await })
    };
    let HostFrame::Request {
        request_id,
        operation_id: original,
        method: method @ HostRequest::ProcessRelease { .. },
        ..
    } = next_rpc(&mut receiver).await
    else {
        panic!("release")
    };
    host.receive(
        1,
        HostFrame::Response {
            request_id,
            operation_id: original.clone(),
            result: Err(WireError::new(
                ErrorCode::OutcomeUnknown,
                "release response lost",
            )),
        },
    )
    .unwrap();
    assert!(release.await.unwrap().is_err());
    assert!(host.has_unresolved_cleanup());
    let reconcile = {
        let host = host.clone();
        tokio::spawn(async move { host.reconcile().await })
    };
    let HostFrame::Status {
        request_id,
        operation_id,
        ..
    } = next_rpc(&mut receiver).await
    else {
        panic!("original release status")
    };
    assert_eq!(operation_id, original);
    host.receive(
        1,
        HostFrame::Receipt {
            request_id,
            receipt: Some(OperationReceipt {
                operation_id,
                scope: scope(),
                payload_digest: payload_digest(&method).unwrap(),
                state: if confirmed {
                    ReceiptState::Completed(Ok(json!(null)))
                } else {
                    ReceiptState::FailedUnknown {
                        reason: WireError::new(
                            ErrorCode::OutcomeUnknown,
                            "no release acknowledgement",
                        ),
                        effects_may_have_occurred: true,
                    }
                },
            }),
        },
    )
    .unwrap();
    let HostFrame::Request {
        request_id,
        operation_id,
        method: HostRequest::Recovery,
        ..
    } = next_rpc(&mut receiver).await
    else {
        panic!("recovery")
    };
    host.receive(
        1,
        HostFrame::Response {
            request_id,
            operation_id,
            result: Ok(json!([])),
        },
    )
    .unwrap();
    answer_inventory(&host, 1, &mut receiver, vec![]).await;
    tokio::select! {
        result = reconcile => assert_eq!(result.unwrap().is_ok(), confirmed),
        frame = next_rpc(&mut receiver) => panic!("unexpected request after release observation: {frame:?}"),
        _ = tokio::time::sleep(Duration::from_secs(2)) => panic!("recovery did not complete"),
    }
    assert_eq!(host.is_ready(), confirmed);
    assert_eq!(host.has_unresolved_cleanup(), !confirmed);
    assert_eq!(host.processes.entries.lock().unwrap().is_empty(), confirmed);
    host.detach(1);
}

#[tokio::test]
async fn dropped_confirmed_release_waiter_keeps_its_cleanup_owner() {
    let host = HostProxy::new(process_descriptor()).unwrap();
    let mut receiver = ready(&host, 1).await;
    let handle = admit(&host, &mut receiver, 1202, 3211).await;
    let waiter = {
        let host = host.clone();
        tokio::spawn(async move {
            ProcessApi::release(host.as_ref(), &OpContext::default(), handle).await
        })
    };
    let HostFrame::Request {
        request_id,
        operation_id,
        method: HostRequest::ProcessRelease { .. },
        ..
    } = next_rpc(&mut receiver).await
    else {
        panic!("release")
    };
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    host.receive(
        1,
        HostFrame::Response {
            request_id,
            operation_id,
            result: Ok(serde_json::Value::Null),
        },
    )
    .unwrap();
    // Join the independently retained owner without a timer or polling loop.
    host.cleanup_releases().await.unwrap();
    assert!(!host.has_unresolved_cleanup());
    host.detach(1);
}

#[tokio::test]
async fn recreated_backend_cannot_claim_handles_from_inventory() {
    let descriptor = process_descriptor();
    let previous = HostProxy::new(descriptor.clone()).unwrap();
    let mut old_route = ready(&previous, 1).await;
    let handle = admit(&previous, &mut old_route, 9_007_199_254_740_991, 6543).await;
    let id = previous.check_process(handle).unwrap();
    let pid = stored_pid(&previous, handle);
    previous.detach(1);
    drop(previous);
    // A stale inventory cannot grant cleanup authority to a replacement.
    let replacement = HostProxy::new(descriptor).unwrap();
    replacement.set_scope(scope()).unwrap();
    let (outbound, mut receiver) = mpsc::channel(32);
    replacement
        .attach_with_lease(outbound, 2, "lease-2".into())
        .unwrap();
    let reconcile = {
        let host = replacement.clone();
        tokio::spawn(async move { host.reconcile().await })
    };
    let HostFrame::Request {
        request_id,
        operation_id,
        method: HostRequest::Recovery,
        ..
    } = next_rpc(&mut receiver).await
    else {
        panic!("recovery")
    };
    replacement
        .receive(
            2,
            HostFrame::Response {
                request_id,
                operation_id,
                result: Ok(json!([])),
            },
        )
        .unwrap();
    assert!(!replacement.is_ready());
    answer_inventory(
        &replacement,
        2,
        &mut receiver,
        vec![ProcessStarted {
            handle: id,
            pid,
            revision: 0,
        }],
    )
    .await;
    tokio::time::timeout(Duration::from_secs(2), reconcile)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!matches!(
        receiver.try_recv(),
        Ok(HostFrame::Request { .. })
    ));
    assert!(replacement.check_process(id).is_err());
    assert!(replacement.is_ready());
    assert!(!replacement.has_unresolved_cleanup());
    assert!(!replacement.has_running_processes());
    replacement.detach(2);
}

#[tokio::test]
async fn unowned_inventory_entry_is_not_a_release_grant() {
    let host = HostProxy::new(process_descriptor()).unwrap();
    host.set_scope(scope()).unwrap();
    let (outbound, mut receiver) = mpsc::channel(32);
    host.attach_with_lease(outbound, 1, "lease-1".into())
        .unwrap();
    let reconcile = {
        let host = host.clone();
        tokio::spawn(async move { host.reconcile().await })
    };
    let HostFrame::Request {
        request_id,
        operation_id,
        method: HostRequest::Recovery,
        ..
    } = next_rpc(&mut receiver).await
    else {
        panic!("recovery")
    };
    host.receive(
        1,
        HostFrame::Response {
            request_id,
            operation_id,
            result: Ok(json!([])),
        },
    )
    .unwrap();
    answer_inventory(
        &host,
        1,
        &mut receiver,
        vec![ProcessStarted {
            handle: relay_handle(1203),
            pid: Some(3212),
            revision: 0,
        }],
    )
    .await;
    tokio::time::timeout(Duration::from_secs(2), reconcile)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!matches!(
        receiver.try_recv(),
        Ok(HostFrame::Request { .. })
    ));
    assert!(host.is_ready());
    assert!(!host.has_unresolved_cleanup());
    assert!(host.check_process(relay_handle(1203)).is_err());
    host.detach(1);
}
