//! MicroCrab Android L2 isolated host library.
//!
//! Provides runtime-independent workspace and network broker traits
//! (`broker`), a Bashkit adapter over those traits (`bashkit_adapter`),
//! bounded script execution and canonical descriptor digesting (`executor`),
//! and Android JNI bindings (`jni_bridge`).

pub mod bashkit_adapter;
pub mod broker;
pub mod executor;

#[cfg(target_os = "android")]
pub mod jni_bridge;

pub use bashkit_adapter::{BashkitFsAdapter, BashkitHttpAdapter, FsAdapterLimits};
pub use broker::{
    BrokerError, DirItem, EntryKind, EntryStat, NetworkBroker, NetworkHopRequest,
    NetworkHopResponse, WorkspaceBroker, is_credential_header, normalize_virtual_path,
};
pub use executor::{
    ExecutionOutput, L2ExecutionLimits, build_bash, builtin_count, descriptor_fingerprint,
    execute_script, sha256_hex,
};

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct MemWorkspace {
        files: Mutex<BTreeMap<String, Vec<u8>>>,
        dirs: Mutex<BTreeMap<String, ()>>,
        max_file_bytes: usize,
    }

    impl MemWorkspace {
        fn new(max_file_bytes: usize) -> Self {
            let mut dirs = BTreeMap::new();
            dirs.insert("/".into(), ());
            Self {
                files: Mutex::new(BTreeMap::new()),
                dirs: Mutex::new(dirs),
                max_file_bytes,
            }
        }

        fn insert_dir(&self, path: &str) {
            self.dirs.lock().unwrap().insert(path.into(), ());
        }

        fn insert_file(&self, path: &str, data: impl AsRef<[u8]>) {
            self.files
                .lock()
                .unwrap()
                .insert(path.into(), data.as_ref().to_vec());
        }

        fn get_text(&self, path: &str) -> Option<String> {
            self.files
                .lock()
                .unwrap()
                .get(path)
                .map(|b| String::from_utf8(b.clone()).unwrap())
        }
    }

    #[async_trait]
    impl WorkspaceBroker for MemWorkspace {
        async fn stat(&self, path: &str) -> Result<EntryStat, BrokerError> {
            let p = normalize_virtual_path(path)?;
            if p == "/etc/passwd" || p.starts_with("/etc/") {
                return Err(BrokerError::PermissionDenied("host path denied".into()));
            }
            if self.dirs.lock().unwrap().contains_key(&p) {
                return Ok(EntryStat {
                    kind: EntryKind::Directory,
                    size: 0,
                    modified_ms: None,
                });
            }
            if let Some(data) = self.files.lock().unwrap().get(&p) {
                return Ok(EntryStat {
                    kind: EntryKind::File,
                    size: data.len() as u64,
                    modified_ms: None,
                });
            }
            Err(BrokerError::NotFound(p))
        }

        async fn exists(&self, path: &str) -> Result<bool, BrokerError> {
            let p = normalize_virtual_path(path)?;
            if p.starts_with("/etc/") {
                return Ok(false);
            }
            Ok(self.dirs.lock().unwrap().contains_key(&p)
                || self.files.lock().unwrap().contains_key(&p))
        }

        async fn read_dir(
            &self,
            path: &str,
            max_entries: usize,
        ) -> Result<Vec<DirItem>, BrokerError> {
            let p = normalize_virtual_path(path)?;
            if !self.dirs.lock().unwrap().contains_key(&p) {
                return Err(BrokerError::NotFound(p));
            }
            let prefix = if p == "/" {
                "/".to_string()
            } else {
                format!("{p}/")
            };
            let mut items = BTreeMap::new();
            for dir in self.dirs.lock().unwrap().keys() {
                if let Some(rest) = dir.strip_prefix(&prefix) {
                    if !rest.is_empty() && !rest.contains('/') {
                        items.insert(
                            rest.to_string(),
                            DirItem {
                                name: rest.to_string(),
                                stat: EntryStat {
                                    kind: EntryKind::Directory,
                                    size: 0,
                                    modified_ms: None,
                                },
                            },
                        );
                    }
                }
            }
            for (file, data) in self.files.lock().unwrap().iter() {
                if let Some(rest) = file.strip_prefix(&prefix) {
                    if !rest.is_empty() && !rest.contains('/') {
                        items.insert(
                            rest.to_string(),
                            DirItem {
                                name: rest.to_string(),
                                stat: EntryStat {
                                    kind: EntryKind::File,
                                    size: data.len() as u64,
                                    modified_ms: None,
                                },
                            },
                        );
                    }
                }
            }
            let out: Vec<DirItem> = items.into_values().take(max_entries + 1).collect();
            if out.len() > max_entries {
                return Err(BrokerError::TooLarge("too many directory entries".into()));
            }
            Ok(out)
        }

        async fn read_range(
            &self,
            path: &str,
            offset: u64,
            max_bytes: usize,
        ) -> Result<Vec<u8>, BrokerError> {
            let p = normalize_virtual_path(path)?;
            if p.starts_with("/etc/") {
                return Err(BrokerError::PermissionDenied("host path denied".into()));
            }
            let files = self.files.lock().unwrap();
            let data = files.get(&p).ok_or_else(|| BrokerError::NotFound(p.clone()))?;
            if data.len() > self.max_file_bytes {
                return Err(BrokerError::TooLarge(format!(
                    "file exceeds broker cap {}",
                    self.max_file_bytes
                )));
            }
            let start = offset.min(data.len() as u64) as usize;
            let end = start.saturating_add(max_bytes).min(data.len());
            Ok(data[start..end].to_vec())
        }

        async fn write_file(&self, path: &str, data: &[u8]) -> Result<(), BrokerError> {
            let p = normalize_virtual_path(path)?;
            if data.len() > self.max_file_bytes {
                return Err(BrokerError::TooLarge("write exceeds broker cap".into()));
            }
            let parent = match p.rsplit_once('/') {
                Some(("", _)) => "/",
                Some((dir, _)) => dir,
                None => "/",
            };
            if !self.dirs.lock().unwrap().contains_key(parent) {
                return Err(BrokerError::ParentNotFound(parent.into()));
            }
            self.files.lock().unwrap().insert(p, data.to_vec());
            Ok(())
        }

        async fn append_file(&self, path: &str, data: &[u8]) -> Result<(), BrokerError> {
            let p = normalize_virtual_path(path)?;
            let mut files = self.files.lock().unwrap();
            let existing_len = files.get(&p).map(|b| b.len()).unwrap_or(0);
            if existing_len.saturating_add(data.len()) > self.max_file_bytes {
                return Err(BrokerError::TooLarge("append exceeds broker cap".into()));
            }
            files.entry(p).or_default().extend_from_slice(data);
            Ok(())
        }

        async fn mkdir(&self, path: &str, recursive: bool) -> Result<(), BrokerError> {
            let p = normalize_virtual_path(path)?;
            let mut dirs = self.dirs.lock().unwrap();
            if recursive {
                let mut cur = String::new();
                for part in p.trim_start_matches('/').split('/') {
                    if part.is_empty() {
                        continue;
                    }
                    cur.push('/');
                    cur.push_str(part);
                    dirs.insert(cur.clone(), ());
                }
                Ok(())
            } else {
                let parent = match p.rsplit_once('/') {
                    Some(("", _)) => "/",
                    Some((dir, _)) => dir,
                    None => "/",
                };
                if !dirs.contains_key(parent) {
                    return Err(BrokerError::ParentNotFound(parent.into()));
                }
                if dirs.contains_key(&p) {
                    return Err(BrokerError::AlreadyExists(p));
                }
                dirs.insert(p, ());
                Ok(())
            }
        }

        async fn remove(&self, path: &str, _recursive: bool) -> Result<(), BrokerError> {
            let p = normalize_virtual_path(path)?;
            if self.files.lock().unwrap().remove(&p).is_some()
                || self.dirs.lock().unwrap().remove(&p).is_some()
            {
                Ok(())
            } else {
                Err(BrokerError::NotFound(p))
            }
        }

        async fn rename(&self, from: &str, to: &str) -> Result<(), BrokerError> {
            let f = normalize_virtual_path(from)?;
            let t = normalize_virtual_path(to)?;
            let mut files = self.files.lock().unwrap();
            let data = files.remove(&f).ok_or_else(|| BrokerError::NotFound(f))?;
            files.insert(t, data);
            Ok(())
        }
    }

    struct MockNetwork {
        revoked: AtomicBool,
        seen: Mutex<Vec<(String, Vec<(String, String)>)>>,
    }

    impl MockNetwork {
        fn new() -> Self {
            Self {
                revoked: AtomicBool::new(false),
                seen: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl NetworkBroker for MockNetwork {
        async fn execute_hop(
            &self,
            request: NetworkHopRequest,
        ) -> Result<NetworkHopResponse, BrokerError> {
            if self.revoked.load(Ordering::Acquire) {
                return Err(BrokerError::Unavailable("broker lease revoked".into()));
            }
            self.seen
                .lock()
                .unwrap()
                .push((request.url.clone(), request.headers.clone()));
            match request.url.as_str() {
                "https://fixture.invalid/ok" => Ok(NetworkHopResponse {
                    status: 200,
                    headers: vec![("content-type".into(), "text/plain".into())],
                    body: b"broker-ok".to_vec(),
                }),
                "https://fixture.invalid/redirect-local" => Ok(NetworkHopResponse {
                    status: 302,
                    headers: vec![("location".into(), "http://127.0.0.1:8080/secret".into())],
                    body: Vec::new(),
                }),
                url if url.contains("127.0.0.1") || url.contains("10.0.0.1") || url.contains("localhost") => {
                    Err(BrokerError::PermissionDenied("private/loopback destination denied".into()))
                }
                _ => Err(BrokerError::PermissionDenied("not allowed".into())),
            }
        }
    }

    #[tokio::test]
    async fn pipeline_through_workspace_broker() {
        let ws = Arc::new(MemWorkspace::new(4096));
        ws.insert_dir("/logs");
        ws.insert_dir("/reports");
        ws.insert_file("/logs/app.txt", "error z\ninfo\nerror a\n");
        let net = Arc::new(MockNetwork::new());
        let out = execute_script(
            "grep error logs/app.txt | sort | head -n 10 > reports/errors.txt",
            "/",
            ws.clone(),
            net,
            &L2ExecutionLimits::default(),
            Arc::new(AtomicBool::new(false)),
        )
        .await;
        assert_eq!(out.exit_code, 0, "stderr={}", out.stderr);
        assert_eq!(
            ws.get_text("/reports/errors.txt").as_deref(),
            Some("error a\nerror z\n")
        );
    }

    #[tokio::test]
    async fn traversal_oversize_and_unsupported_rejected() {
        assert!(normalize_virtual_path("../secret").is_err());
        assert!(normalize_virtual_path("/logs/../secret").is_err());
        assert!(normalize_virtual_path("a\\b").is_err());
        assert!(normalize_virtual_path("a\0b").is_err());

        let ws = Arc::new(MemWorkspace::new(4096));
        ws.insert_dir("/logs");
        ws.insert_file("/logs/big.txt", vec![b'A'; 4097]);
        let net = Arc::new(MockNetwork::new());
        let limits = L2ExecutionLimits {
            max_read_bytes: 4096,
            max_write_bytes: 4096,
            ..Default::default()
        };

        for cmd in [
            "cat /etc/passwd",
            "cat ../secret",
            "cat /../secret",
            "cat logs/big.txt",
            "ln -s /logs/big.txt /link",
            "chmod 777 /logs/big.txt",
        ] {
            let out = execute_script(
                cmd,
                "/",
                ws.clone(),
                net.clone(),
                &limits,
                Arc::new(AtomicBool::new(false)),
            )
            .await;
            assert_ne!(out.exit_code, 0, "expected failure for: {cmd} (stdout={})", out.stdout);
        }

        // Direct adapter check for oversize write & symlink/read_link/chmod
        let adapter = BashkitFsAdapter::new(
            ws.clone(),
            FsAdapterLimits {
                max_read_bytes: 4096,
                max_write_bytes: 4096,
                max_dir_entries: 64,
            },
            Arc::new(AtomicBool::new(false)),
        );
        use bashkit::FileSystem;
        assert!(
            adapter
                .write_file(std::path::Path::new("/big"), &vec![0u8; 4097])
                .await
                .is_err()
        );
        assert!(
            adapter
                .symlink(std::path::Path::new("/a"), std::path::Path::new("/b"))
                .await
                .is_err()
        );
        assert!(
            adapter
                .read_link(std::path::Path::new("/a"))
                .await
                .is_err()
        );
        assert!(adapter.chmod(std::path::Path::new("/a"), 0o600).await.is_err());
    }

    #[tokio::test]
    async fn large_producer_early_consumer_and_cancellation() {
        let ws = Arc::new(MemWorkspace::new(4096));
        let net = Arc::new(MockNetwork::new());
        let limits = L2ExecutionLimits {
            max_loop_iterations: 64,
            max_total_loop_iterations: 128,
            ..Default::default()
        };

        // Early consumer: seq 1 1000 | head -n 10
        let out = execute_script(
            "seq 1 1000 | head -n 10",
            "/",
            ws.clone(),
            net.clone(),
            &limits,
            Arc::new(AtomicBool::new(false)),
        )
        .await;
        assert_eq!(out.exit_code, 0, "stderr={}", out.stderr);
        assert_eq!(out.stdout.lines().count(), 10);

        // Loop budget enforcement
        let looped = execute_script(
            "while true; do :; done",
            "/",
            ws.clone(),
            net.clone(),
            &limits,
            Arc::new(AtomicBool::new(false)),
        )
        .await;
        assert_ne!(looped.exit_code, 0);

        // Pre-set cancellation fails fast
        let cancel = Arc::new(AtomicBool::new(true));
        let cancelled = execute_script("echo never", "/", ws, net, &limits, cancel).await;
        assert!(cancelled.cancelled);
        assert_ne!(cancelled.exit_code, 0);
        assert!(cancelled.stdout.is_empty());
    }

    #[tokio::test]
    async fn brokered_http_policy_redirect_credentials_and_revocation() {
        let ws = Arc::new(MemWorkspace::new(4096));
        let net = Arc::new(MockNetwork::new());
        let limits = L2ExecutionLimits::default();

        // Allowed URL succeeds and ambient Cookie/Authorization headers are stripped.
        let ok = execute_script(
            "curl -H 'Cookie: sid=secret' -H 'Authorization: Bearer tok' -H 'X-Safe: yes' https://fixture.invalid/ok",
            "/",
            ws.clone(),
            net.clone(),
            &limits,
            Arc::new(AtomicBool::new(false)),
        )
        .await;
        assert_eq!(ok.exit_code, 0, "stderr={}", ok.stderr);
        assert_eq!(ok.stdout.trim(), "broker-ok");
        {
            let seen = net.seen.lock().unwrap();
            let (_, headers) = &seen[0];
            assert!(
                headers.iter().all(|(k, _)| !is_credential_header(k)),
                "credential header leaked: {headers:?}"
            );
            assert!(
                headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("x-safe") && v == "yes"),
                "safe header missing: {headers:?}"
            );
        }

        // Denied private IP, loopback, and redirect-to-localhost
        for cmd in [
            "curl http://127.0.0.1/deny",
            "curl http://10.0.0.1/deny",
            "curl -L https://fixture.invalid/redirect-local",
        ] {
            let out = execute_script(
                cmd,
                "/",
                ws.clone(),
                net.clone(),
                &limits,
                Arc::new(AtomicBool::new(false)),
            )
            .await;
            assert_ne!(out.exit_code, 0, "expected denial for: {cmd} stdout={}", out.stdout);
        }

        // Revoked broker fails closed
        net.revoked.store(true, Ordering::Release);
        let revoked = execute_script(
            "curl https://fixture.invalid/ok",
            "/",
            ws,
            net,
            &limits,
            Arc::new(AtomicBool::new(false)),
        )
        .await;
        assert_ne!(revoked.exit_code, 0);
        assert!(revoked.stdout.is_empty());
    }

    #[test]
    fn descriptor_fingerprint_ignores_instance_and_digest_and_sorts_lists() {
        let a = r#"{"protocol_version":2,"host_id":"h","workspace_id":"w","bridge_instance_id":"i1","workspace_root":"/workspace","platform":"android","info":{"os_family":"unix","os":"android","arch":"aarch64","shell":"bashkit","path_separator":"/","newline":"\n","capabilities":["read"]},"tool_capabilities":["write","read"],"supported_primitives":["b","a"],"descriptor_digest":"old"}"#;
        let b = r#"{"protocol_version":2,"host_id":"h","workspace_id":"w","bridge_instance_id":"i2","workspace_root":"/workspace","platform":"android","info":{"os_family":"unix","os":"android","arch":"aarch64","shell":"bashkit","path_separator":"/","newline":"\n","capabilities":["read"]},"tool_capabilities":["read","write"],"supported_primitives":["a","b"],"descriptor_digest":"different"}"#;
        assert_eq!(
            descriptor_fingerprint(a).unwrap(),
            descriptor_fingerprint(b).unwrap()
        );
    }
}
