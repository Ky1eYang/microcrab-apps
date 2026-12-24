use super::*;
use microcrab_host_native::ResourceLimits;

#[tokio::test]
async fn os_governed_scope_rejects_links_and_preserves_read_only_and_resource_limits() {
    let fixture = tempfile::tempdir().unwrap();
    // System Temp can be reached through a Windows profile junction. Use the
    // same directory's canonical identity for the admitted ordinary-path case.
    let base = fixture.path().canonicalize().unwrap();
    let root = base.join("workspace");
    std::fs::create_dir(&root).unwrap();
    let outside = base.join("outside.txt");
    std::fs::write(&outside, "outside").unwrap();
    let (default_bridge, _) = Bridge::open_with_options(&root, false, None).unwrap();
    assert_eq!(
        default_bridge
            .host
            .read_file(outside.clone(), 1024, CancellationToken::new())
            .await
            .unwrap(),
        b"outside"
    );
    let pin = default_bridge.descriptor.descriptor_digest.clone();
    drop(default_bridge);

    let policy = BridgePolicy {
        resource_limits: ResourceLimits::unlimited(),
        read_only: true,
        ..BridgePolicy::default()
    };
    let (bridge, _) = Bridge::open_with_policy(&root, false, None, policy).unwrap();
    assert_eq!(
        bridge
            .host
            .read_file(outside.clone(), 1024, CancellationToken::new())
            .await
            .unwrap(),
        b"outside"
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let has_reparse_ancestor = fixture
            .path()
            .ancestors()
            .any(|path| std::fs::symlink_metadata(path).unwrap().file_attributes() & 0x400 != 0);
        if has_reparse_ancestor {
            // Canonical access above succeeds, while the actual linked alias
            // remains rejected by universal symlink/reparse safety checks.
            let error = bridge
                .host
                .read_file(
                    fixture.path().join("outside.txt"),
                    1024,
                    CancellationToken::new(),
                )
                .await
                .unwrap_err();
            assert_eq!(
                error.public_reason(),
                Some("target path contains a disallowed symlink or reparse point")
            );
        }
    }
    assert!(
        bridge
            .descriptor
            .info
            .description
            .as_deref()
            .unwrap()
            .contains("unrestricted")
    );
    assert!(
        descriptor_matches_pin(&bridge.descriptor, &bridge.descriptor.descriptor_digest).unwrap()
    );
    assert!(!bridge.policy.capability("write"));
    assert!(!bridge.policy.capability("process.spawn"));
    assert!(!bridge.policy.capability("shell.launch"));
    drop(bridge);
    let (restarted, _) =
        Bridge::open_with_policy(&root, false, None, BridgePolicy::default()).unwrap();
    assert!(descriptor_matches_pin(&restarted.descriptor, &pin).unwrap());
}

#[tokio::test]
async fn service_selected_workspace_preserves_policy_and_os_permissions() {
    let fixture = tempfile::tempdir().unwrap();
    let base = fixture.path().canonicalize().unwrap();
    let root = base.join("first");
    let second = base.join("second");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&second).unwrap();
    std::fs::write(root.join("public.txt"), "public").unwrap();
    let (service, _) = BridgeService::open_with_policy(
        &root,
        std::slice::from_ref(&second),
        false,
        None,
        BridgePolicy {
            resource_limits: ResourceLimits::unlimited(),
            ..BridgePolicy::default()
        },
    )
    .unwrap();
    let (selected, _) = service
        .authenticate(HostFrame::Pair {
            directory: Some(second.to_string_lossy().into()),
            expected_host_id: None,
            expected_workspace_id: None,
            expected_descriptor_digest: None,
            expected_workspace_root: None,
            token: String::new(),
            scope: scope(),
        })
        .await
        .unwrap();
    assert!(selected.policy.resource_limits.is_unlimited());
    assert_eq!(
        selected
            .host
            .read_file(root.join("public.txt"), 1024, CancellationToken::new())
            .await
            .unwrap(),
        b"public"
    );
    assert!(
        !service
            .default
            .host
            .read_file(
                second.join(".microcrab/host-bridge/identity.json"),
                4096,
                CancellationToken::new()
            )
            .await
            .unwrap()
            .is_empty()
    );
    let third = base.join("unselected");
    std::fs::create_dir(&third).unwrap();
    assert!(
        service
            .authenticate(HostFrame::Pair {
                directory: Some(third.to_string_lossy().into()),
                expected_host_id: None,
                expected_workspace_id: None,
                expected_descriptor_digest: None,
                expected_workspace_root: None,
                token: String::new(),
                scope: scope()
            })
            .await
            .is_err()
    );
}

use microcrab_host_api::{ErrorCategory, HostError, ShellRequest, ToolError};

#[tokio::test]
async fn read_only_rejects_effects_before_receipts_but_keeps_lease_and_reads() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("visible.txt"), "still readable").unwrap();
    let (bridge, token) = Bridge::open_with_policy(
        dir.path(),
        true,
        None,
        BridgePolicy {
            read_only: true,
            ..BridgePolicy::default()
        },
    )
    .unwrap();
    let (_, lease) = pair(&bridge, token.unwrap()).await;
    let write_err = bridge
        .execute(
            Uuid::new_v4().to_string(),
            lease.clone(),
            5000,
            HostRequest::Write(WriteRequest {
                path: "blocked.txt".into(),
                content: "no".into(),
                precondition: WritePrecondition::Missing,
            }),
            CancellationToken::new(),
        )
        .await
        .0
        .unwrap_err();
    assert_eq!(write_err.code, ErrorCode::Denied);
    assert!(write_err.message.contains("bridge"));
    assert!(!dir.path().join("blocked.txt").exists());
    assert_eq!(bridge.receipts.lock().await.len(), 0);

    let launch_op = Uuid::new_v4().to_string();
    let launch_err = bridge
        .execute(
            launch_op.clone(),
            lease.clone(),
            5000,
            HostRequest::ShellLaunch(ShellRequest {
                command: "echo blocked".into(),
                cwd: None,
                output_bytes: 4096,
            }),
            CancellationToken::new(),
        )
        .await
        .0
        .unwrap_err();
    assert_eq!(launch_err.code, ErrorCode::Denied);
    assert!(launch_err.message.contains("bridge"));
    {
        let mut receipts = bridge.receipts.lock().await;
        assert_eq!(receipts.len(), 1);
        let receipt = receipts.get(&launch_op).unwrap().unwrap();
        assert!(matches!(
            receipt.state,
            ReceiptState::Completed(Err(ref err)) if err.code == ErrorCode::Denied
        ));
    }
    assert!(bridge.check_lease(&lease).await.is_ok());
    assert!(
        bridge
            .execute(
                "read-only-read".into(),
                lease,
                5000,
                HostRequest::ReadFile {
                    path: "visible.txt".into(),
                    max_bytes: 1024
                },
                CancellationToken::new()
            )
            .await
            .0
            .is_ok()
    );
    for capability in ["write", "cache_point", "shell", "process"] {
        assert!(
            !bridge
                .descriptor
                .tool_capabilities
                .iter()
                .any(|item| item == capability)
        );
    }
    assert!(
        !bridge
            .descriptor
            .supported_primitives
            .iter()
            .any(|item| item == "shell.launch" || item == "process.spawn")
    );
}

#[tokio::test]
async fn service_selected_workspace_inherits_startup_restrictions() {
    let dir = tempfile::tempdir().unwrap();
    let child = dir.path().join("child");
    std::fs::create_dir(&child).unwrap();
    let (service, _) = BridgeService::open_with_policy(
        dir.path(),
        &[],
        true,
        Some("fixture-token".into()),
        BridgePolicy {
            read_only: true,
            ..BridgePolicy::default()
        },
    )
    .unwrap();
    let (selected, _) = service
        .authenticate(HostFrame::Pair {
            directory: Some(child.to_string_lossy().into()),
            expected_host_id: None,
            expected_workspace_id: None,
            expected_descriptor_digest: None,
            expected_workspace_root: None,
            token: "fixture-token".into(),
            scope: scope(),
        })
        .await
        .unwrap();
    assert!(selected.policy.read_only);
    assert!(
        !selected
            .descriptor
            .tool_capabilities
            .iter()
            .any(|name| name == "write")
    );
    assert!(
        selected
            .policy
            .check(&HostRequest::Write(WriteRequest {
                path: "bypass.txt".into(),
                content: "no".into(),
                precondition: WritePrecondition::Missing,
            }))
            .is_err()
    );
}

#[test]
fn io_and_unknown_outcome_preserve_original_failure_feedback() {
    let error = crate::execution::tool_error(ToolError::Io(std::io::Error::other(
        "custom shell pipe reader failed: broken transport at owned stdout",
    )));
    assert_eq!(error.code, ErrorCode::Io);
    assert!(
        error
            .message
            .contains("custom shell pipe reader failed: broken transport at owned stdout")
    );
    assert!(error.message.contains("kind=Other"));
    let response = crate::execution::unknown_outcome(&error);
    assert_eq!(response.code, ErrorCode::OutcomeUnknown);
    assert!(response.message.contains("after Io:"));
    assert!(response.message.contains(&error.message));
    assert!(response.message.contains("effects may have occurred"));
    assert!(response.message.contains("do not replay automatically"));
    let cancelled = crate::execution::unknown_outcome(&WireError::new(
        ErrorCode::Cancelled,
        "shell write cancelled before owner acknowledgement",
    ));
    assert_eq!(cancelled.code, ErrorCode::OutcomeUnknown);
    assert!(
        cancelled
            .message
            .contains("after Cancelled: shell write cancelled before owner acknowledgement")
    );
}

#[test]
fn launch_controls_are_unified_under_no_process_and_failures_keep_actionable_detail() {
    let no_process = BridgePolicy {
        no_process: true,
        ..BridgePolicy::default()
    };
    assert!(!no_process.capability("process"));
    assert!(!no_process.capability("process.spawn"));
    assert!(!no_process.capability("shell"));
    assert!(!no_process.capability("shell.launch"));
    assert!(no_process.capability("write"));
    let error = crate::execution::host_error(HostError::new(
        ErrorCategory::Cancelled,
        "shell drain cancelled by caller",
    ));
    assert_eq!(error.code, ErrorCode::Cancelled);
    assert_eq!(error.message, "shell drain cancelled by caller");
    let error = crate::execution::tool_error(ToolError::PathOutsideRoot);
    assert_eq!(error.code, ErrorCode::Denied);
    assert!(error.message.contains("outside the configured root"));
    let error = crate::execution::tool_error(ToolError::OperationLimit(
        "process admission capacity exhausted".into(),
    ));
    assert_eq!(error.code, ErrorCode::Limit);
    assert!(error.message.contains("admission capacity"));
}

#[tokio::test]
async fn read_only_and_net_policies_enforce_fs_writes_no_net_and_allow_net_rules() {
    use microcrab_host_api::{
        NetRule,
        filesystem::{FileHandle, ListOptions, OpenOptions},
    };
    let ro = BridgePolicy {
        read_only: true,
        ..BridgePolicy::default()
    };
    assert!(!ro.capability("filesystem.write"));
    assert!(!ro.capability("filesystem.atomic-write"));
    assert!(ro.capability("filesystem.stat"));
    assert!(ro.check(&HostRequest::Stat { path: "a".into() }).is_ok());
    assert!(
        ro.check(&HostRequest::FsList {
            path: ".".into(),
            options: ListOptions::default(),
        })
        .is_ok()
    );
    assert!(
        ro.check(&HostRequest::FsOpen {
            path: "a".into(),
            options: OpenOptions {
                read: true,
                ..Default::default()
            },
        })
        .is_ok()
    );
    for denied in [
        HostRequest::FsOpen {
            path: "a".into(),
            options: OpenOptions {
                write: true,
                create: true,
                ..Default::default()
            },
        },
        HostRequest::FsWrite {
            handle: FileHandle(microcrab_host_api::HandleId(1)),
            offset: 0,
            data: b"x".to_vec(),
        },
        HostRequest::FsMkdir {
            path: "dir".into(),
            recursive: false,
        },
        HostRequest::FsRename {
            from: "a".into(),
            to: "b".into(),
        },
        HostRequest::FsRemove {
            path: "a".into(),
            recursive: false,
        },
        HostRequest::FsAtomicWrite {
            path: "a".into(),
            data: b"x".to_vec(),
        },
    ] {
        assert_eq!(ro.check(&denied).unwrap_err().code, ErrorCode::Denied);
    }

    // --no-net omits net.* from descriptor and rejects all network requests
    let no_net_dir = tempfile::tempdir().unwrap();
    let (no_net_bridge, no_net_token) = Bridge::open_with_policy(
        no_net_dir.path(),
        true,
        None,
        BridgePolicy {
            no_net: true,
            ..BridgePolicy::default()
        },
    )
    .unwrap();
    assert!(
        !no_net_bridge
            .descriptor
            .supported_primitives
            .iter()
            .any(|p| p.starts_with("net."))
    );
    let (_, lease) = crate::tests::pair(&no_net_bridge, no_net_token.unwrap()).await;
    let err = no_net_bridge
        .execute(
            "no-net-1".into(),
            lease,
            5000,
            HostRequest::NetConnectTcp {
                address: "127.0.0.1:80".parse().unwrap(),
            },
            CancellationToken::new(),
        )
        .await
        .0
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Denied);

    // --allow-net enforces (host/IP, port) on live Bridge::execute
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let allowed_port = server.local_addr().unwrap().port();
    let denied_port = if allowed_port == u16::MAX {
        allowed_port - 1
    } else {
        allowed_port + 1
    };
    let allow_dir = tempfile::tempdir().unwrap();
    let (allow_bridge, allow_token) = Bridge::open_with_policy(
        allow_dir.path(),
        true,
        None,
        BridgePolicy {
            allowed_net: vec![NetRule::parse(&format!("127.0.0.1:{allowed_port}")).unwrap()],
            ..BridgePolicy::default()
        },
    )
    .unwrap();
    let (_, lease) = crate::tests::pair(&allow_bridge, allow_token.unwrap()).await;
    let denied = allow_bridge
        .execute(
            "allow-net-denied".into(),
            lease.clone(),
            5000,
            HostRequest::NetConnectTcp {
                address: format!("127.0.0.1:{denied_port}").parse().unwrap(),
            },
            CancellationToken::new(),
        )
        .await
        .0
        .unwrap_err();
    assert_eq!(denied.code, ErrorCode::Denied);
    let ok = allow_bridge
        .execute(
            "allow-net-ok".into(),
            lease,
            5000,
            HostRequest::NetConnectTcp {
                address: format!("127.0.0.1:{allowed_port}").parse().unwrap(),
            },
            CancellationToken::new(),
        )
        .await
        .0
        .unwrap();
    assert!(ok.get(0).is_none()); // HandleId serializes as JSON integer
}

#[tokio::test]
async fn bridge_executes_full_fs_and_net_primitives_and_cleans_up_on_lease_replacement() {
    use microcrab_host_api::{
        HandleId, SocketHandle, UdpSocketHandle,
        filesystem::{DirEntry, FileHandle, ListOptions, OpenOptions},
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let dir = tempfile::tempdir().unwrap();
    let (bridge, token) = Bridge::open(dir.path()).unwrap();
    assert!(
        bridge
            .descriptor
            .supported_primitives
            .contains(&"filesystem.atomic-write".to_owned())
    );
    assert!(
        bridge
            .descriptor
            .supported_primitives
            .contains(&"net.connect-tcp".to_owned())
    );
    let (cred, lease1) = crate::tests::pair(&bridge, token).await;

    // 1. Filesystem lifecycle over Bridge::execute
    bridge
        .execute(
            "fs-mkdir".into(),
            lease1.clone(),
            5000,
            HostRequest::FsMkdir {
                path: "nested/dir".into(),
                recursive: true,
            },
            CancellationToken::new(),
        )
        .await
        .0
        .unwrap();

    let open_val = bridge
        .execute(
            "fs-open".into(),
            lease1.clone(),
            5000,
            HostRequest::FsOpen {
                path: "nested/dir/data.bin".into(),
                options: OpenOptions {
                    read: true,
                    write: true,
                    create: true,
                    truncate: true,
                    ..Default::default()
                },
            },
            CancellationToken::new(),
        )
        .await
        .0
        .unwrap();
    let fh: FileHandle = serde_json::from_value(open_val).unwrap();
    bridge
        .execute(
            "fs-write".into(),
            lease1.clone(),
            5000,
            HostRequest::FsWrite {
                handle: fh,
                offset: 0,
                data: b"bridge-bytes".to_vec(),
            },
            CancellationToken::new(),
        )
        .await
        .0
        .unwrap();
    bridge
        .execute(
            "fs-fsync".into(),
            lease1.clone(),
            5000,
            HostRequest::FsFsync { handle: fh },
            CancellationToken::new(),
        )
        .await
        .0
        .unwrap();
    bridge
        .execute(
            "fs-close".into(),
            lease1.clone(),
            5000,
            HostRequest::FsClose { handle: fh },
            CancellationToken::new(),
        )
        .await
        .0
        .unwrap();

    let entries: Vec<DirEntry> = serde_json::from_value(
        bridge
            .execute(
                "fs-list".into(),
                lease1.clone(),
                5000,
                HostRequest::FsList {
                    path: "nested".into(),
                    options: ListOptions {
                        recursive: true,
                        include_hidden: false,
                        ..Default::default()
                    },
                },
                CancellationToken::new(),
            )
            .await
            .0
            .unwrap(),
    )
    .unwrap();
    assert_eq!(entries.len(), 2);

    bridge
        .execute(
            "fs-rename".into(),
            lease1.clone(),
            5000,
            HostRequest::FsRename {
                from: "nested/dir/data.bin".into(),
                to: "nested/dir/moved.bin".into(),
            },
            CancellationToken::new(),
        )
        .await
        .0
        .unwrap();
    assert_eq!(
        std::fs::read(dir.path().join("nested/dir/moved.bin")).unwrap(),
        b"bridge-bytes"
    );

    // 2. TCP + pending read cancellation + UDP over Bridge::execute
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        let (mut stream, _) = server.accept().await.unwrap();
        let mut buf = [0u8; 4];
        stream.read_exact(&mut buf).await.unwrap();
        stream.write_all(b"pong").await.unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    });
    let sock: SocketHandle = serde_json::from_value(
        bridge
            .execute(
                "net-conn".into(),
                lease1.clone(),
                5000,
                HostRequest::NetConnectTcp { address: addr },
                CancellationToken::new(),
            )
            .await
            .0
            .unwrap(),
    )
    .unwrap();
    bridge
        .execute(
            "net-write".into(),
            lease1.clone(),
            5000,
            HostRequest::NetWrite {
                socket: sock,
                data: b"ping".to_vec(),
            },
            CancellationToken::new(),
        )
        .await
        .0
        .unwrap();
    let read_val = bridge
        .execute(
            "net-read".into(),
            lease1.clone(),
            5000,
            HostRequest::NetRead {
                socket: sock,
                max_bytes: 4,
            },
            CancellationToken::new(),
        )
        .await
        .0
        .unwrap();
    let reply: NetBytesReply = serde_json::from_value(read_val).unwrap();
    assert_eq!(reply.data, b"pong");

    let udp: UdpSocketHandle = serde_json::from_value(
        bridge
            .execute(
                "udp-bind".into(),
                lease1.clone(),
                5000,
                HostRequest::NetBindUdp {
                    address: "127.0.0.1:0".parse().unwrap(),
                },
                CancellationToken::new(),
            )
            .await
            .0
            .unwrap(),
    )
    .unwrap();

    // 3. Lease replacement cleans up open socket/UDP handles from lease1
    let HostFrame::Hello {
        lease_generation: lease2,
        ..
    } = bridge
        .authenticate(HostFrame::Resume {
            expected_idle_instance: None,
            directory: None,
            expected_host_id: None,
            expected_workspace_id: None,
            expected_descriptor_digest: None,
            expected_workspace_root: None,
            credential: cred,
            scope: crate::tests::scope(),
        })
        .await
        .unwrap()
    else {
        panic!("expected Resume Hello");
    };
    let successor: FileHandle = serde_json::from_value(
        bridge
            .execute(
                "successor-open".into(),
                lease2.clone(),
                5000,
                HostRequest::FsOpen {
                    path: "successor.bin".into(),
                    options: OpenOptions {
                        write: true,
                        create: true,
                        ..Default::default()
                    },
                },
                CancellationToken::new(),
            )
            .await
            .0
            .unwrap(),
    )
    .unwrap();
    bridge
        .handles
        .release_generation(&bridge.host, &lease1)
        .await;
    bridge
        .handles
        .check_file(successor, &crate::tests::scope(), &lease2)
        .unwrap();
    bridge
        .handles
        .release_generation(&bridge.host, &lease2)
        .await;
    let closed_err = bridge
        .execute(
            "net-after-resume".into(),
            lease2,
            5000,
            HostRequest::NetCloseSocket {
                socket: SocketHandle(HandleId(sock.0.0)),
            },
            CancellationToken::new(),
        )
        .await
        .0
        .unwrap_err();
    assert_eq!(closed_err.code, ErrorCode::NotFound);
    let _ = udp;
    server_task.abort();
}

#[tokio::test]
async fn local_bridge_fs_list_stream_respects_depth_and_closes_on_cancel() {
    use microcrab_host_api::filesystem::{ListOptions, ListStreamBatch};

    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("a/b")).unwrap();
    std::fs::write(dir.path().join("a/top.txt"), b"top").unwrap();
    std::fs::write(dir.path().join("a/b/deep.txt"), b"deep").unwrap();
    std::fs::write(dir.path().join("a/.hidden.txt"), b"hidden").unwrap();

    let (bridge, token) = Bridge::open(dir.path()).unwrap();
    let (_cred, lease) = crate::tests::pair(&bridge, token).await;

    let first: ListStreamBatch = serde_json::from_value(
        bridge
            .execute(
                "stream-open-1".into(),
                lease.clone(),
                5000,
                HostRequest::FsListStreamOpen {
                    paths: vec!["a".into()],
                    options: ListOptions {
                        recursive: true,
                        include_hidden: false,
                        depth: Some(1),
                    },
                    batch_size: 1,
                },
                CancellationToken::new(),
            )
            .await
            .0
            .unwrap(),
    )
    .unwrap();
    assert!(!first.eof);
    let stream_handle = first.handle.expect("expected active cursor handle");

    let mut names: Vec<String> = first.entries.into_iter().map(|entry| entry.name).collect();
    let mut eof = first.eof;
    let mut read_calls = 0usize;
    while !eof {
        read_calls += 1;
        let next: ListStreamBatch = serde_json::from_value(
            bridge
                .execute(
                    format!("stream-read-{read_calls}"),
                    lease.clone(),
                    5000,
                    HostRequest::FsListStreamRead {
                        handle: stream_handle,
                        max_entries: 16,
                    },
                    CancellationToken::new(),
                )
                .await
                .0
                .unwrap(),
        )
        .unwrap();
        names.extend(next.entries.into_iter().map(|entry| entry.name));
        eof = next.eof;
        assert!(
            read_calls <= 4,
            "stream did not terminate within expected reads"
        );
    }
    assert!(read_calls >= 1);
    names.sort();
    assert_eq!(names, vec!["b", "top.txt"]);

    // Early close on a second stream removes the handle immediately.
    let opened: ListStreamBatch = serde_json::from_value(
        bridge
            .execute(
                "stream-open-2".into(),
                lease.clone(),
                5000,
                HostRequest::FsListStreamOpen {
                    paths: vec![".".into()],
                    options: ListOptions {
                        recursive: false,
                        include_hidden: true,
                        depth: Some(1),
                    },
                    batch_size: 1,
                },
                CancellationToken::new(),
            )
            .await
            .0
            .unwrap(),
    )
    .unwrap();
    let cancel_handle = opened.handle.expect("expected second stream handle");
    bridge
        .execute(
            "stream-close-2".into(),
            lease.clone(),
            5000,
            HostRequest::FsListStreamClose {
                handle: cancel_handle,
            },
            CancellationToken::new(),
        )
        .await
        .0
        .unwrap();
    let after_close = bridge
        .execute(
            "stream-read-after-close".into(),
            lease,
            5000,
            HostRequest::FsListStreamRead {
                handle: cancel_handle,
                max_entries: 8,
            },
            CancellationToken::new(),
        )
        .await
        .0
        .unwrap_err();
    assert_eq!(after_close.code, ErrorCode::NotFound);
}
