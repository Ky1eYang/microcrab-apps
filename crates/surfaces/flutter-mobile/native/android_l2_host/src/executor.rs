//! Bounded Bashkit execution wrapper and canonical descriptor digest helper.

use crate::bashkit_adapter::{
    BashkitFsAdapter, BashkitHttpAdapter, FsAdapterLimits, brokered_network_allowlist,
};
use crate::broker::{NetworkBroker, WorkspaceBroker};
use bashkit::{Bash, ExecutionLimits};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Serializable resource limits passed across JNI or constructed by tests.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct L2ExecutionLimits {
    pub max_commands: usize,
    pub max_loop_iterations: usize,
    pub max_total_loop_iterations: usize,
    pub max_function_depth: usize,
    pub max_work_units: u64,
    pub max_read_bytes: usize,
    pub max_write_bytes: usize,
    pub max_output_bytes: usize,
    pub max_dir_entries: usize,
    pub timeout_ms: u64,
    pub max_http_response_bytes: usize,
    pub allow_credentials: bool,
}

impl Default for L2ExecutionLimits {
    fn default() -> Self {
        Self {
            max_commands: 10_000,
            max_loop_iterations: 10_000,
            max_total_loop_iterations: 100_000,
            max_function_depth: 16,
            max_work_units: 100_000_000,
            max_read_bytes: 4 * 1024 * 1024,
            max_write_bytes: 4 * 1024 * 1024,
            max_output_bytes: 1024 * 1024,
            max_dir_entries: 4096,
            timeout_ms: 30_000,
            max_http_response_bytes: 2 * 1024 * 1024,
            allow_credentials: false,
        }
    }
}

/// Result returned from one isolated Bashkit command execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub cancelled: bool,
    pub timed_out: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Build a configured `Bash` instance backed exclusively by host brokers.
pub fn build_bash<W, N>(
    cwd: &str,
    workspace: Arc<W>,
    network: Arc<N>,
    limits: &L2ExecutionLimits,
    cancelled: Arc<AtomicBool>,
) -> Bash
where
    W: WorkspaceBroker + 'static,
    N: NetworkBroker + 'static,
{
    let fs_limits = FsAdapterLimits {
        max_read_bytes: limits.max_read_bytes,
        max_write_bytes: limits.max_write_bytes,
        max_dir_entries: limits.max_dir_entries,
    };
    let fs = Arc::new(BashkitFsAdapter::new(workspace, fs_limits, cancelled.clone()));
    let http = Arc::new(BashkitHttpAdapter::new(
        network,
        cancelled,
        limits.allow_credentials,
        limits.max_http_response_bytes,
    ));

    let bash_limits = ExecutionLimits::default()
        .max_commands(limits.max_commands)
        .max_loop_iterations(limits.max_loop_iterations)
        .max_total_loop_iterations(limits.max_total_loop_iterations)
        .max_function_depth(limits.max_function_depth)
        .max_work_units(limits.max_work_units)
        .max_stdout_bytes(limits.max_output_bytes)
        .max_stderr_bytes(limits.max_output_bytes)
        .timeout(Duration::from_millis(limits.timeout_ms.max(1)));

    Bash::builder()
        .rootfs(false)
        .cwd(if cwd.is_empty() { "/" } else { cwd })
        .fs(fs)
        .network(brokered_network_allowlist())
        .http_transport(http)
        .limits(bash_limits)
        .build()
}

/// Return the number of built-in commands compiled into this Bashkit build.
pub fn builtin_count() -> usize {
    Bash::new().builtin_names().len()
}

/// Execute one script against brokered workspace and network boundaries.
///
/// The caller may set `external_cancel` from another thread to abort execution.
/// That flag is wired into both Bashkit's internal interpreter cancellation token
/// and the FS/HTTP adapters so cancellation stops pending interpreter loops and
/// blocks any subsequent broker calls.
pub async fn execute_script<W, N>(
    script: &str,
    cwd: &str,
    workspace: Arc<W>,
    network: Arc<N>,
    limits: &L2ExecutionLimits,
    external_cancel: Arc<AtomicBool>,
) -> ExecutionOutput
where
    W: WorkspaceBroker + 'static,
    N: NetworkBroker + 'static,
{
    if external_cancel.load(Ordering::Acquire) {
        return ExecutionOutput {
            exit_code: 130,
            stdout: String::new(),
            stderr: "execution cancelled\n".into(),
            cancelled: true,
            timed_out: false,
            error: Some("cancelled".into()),
        };
    }

    let mut bash = build_bash(cwd, workspace, network, limits, external_cancel.clone());
    let bash_cancel = bash.cancellation_token();
    let forwarder_done = Arc::new(AtomicBool::new(false));
    let forwarder = {
        let ext = external_cancel.clone();
        let bc = bash_cancel.clone();
        let done = forwarder_done.clone();
        tokio::spawn(async move {
            while !done.load(Ordering::Acquire) {
                if ext.load(Ordering::Acquire) {
                    bc.store(true, Ordering::Release);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
    };

    let timeout = Duration::from_millis(limits.timeout_ms.max(1));
    let run = tokio::time::timeout(timeout, bash.exec(script)).await;

    forwarder_done.store(true, Ordering::Release);
    forwarder.abort();

    let was_cancelled = external_cancel.load(Ordering::Acquire);
    match run {
        Ok(Ok(res)) => ExecutionOutput {
            exit_code: res.exit_code,
            stdout: res.stdout.to_string(),
            stderr: res.stderr.to_string(),
            cancelled: was_cancelled,
            timed_out: false,
            error: None,
        },
        Ok(Err(err)) => {
            let msg = err.to_string();
            let lower = msg.to_ascii_lowercase();
            let cancelled = was_cancelled || lower.contains("cancel");
            let timed_out = !cancelled && lower.contains("timed out");
            ExecutionOutput {
                exit_code: if cancelled { 130 } else if timed_out { 124 } else { 1 },
                stdout: String::new(),
                stderr: format!("{msg}\n"),
                cancelled,
                timed_out,
                error: Some(msg),
            }
        }
        Err(_) => {
            bash_cancel.store(true, Ordering::Release);
            external_cancel.store(true, Ordering::Release);
            ExecutionOutput {
                exit_code: 124,
                stdout: String::new(),
                stderr: "execution timed out\n".into(),
                cancelled: was_cancelled,
                timed_out: true,
                error: Some("timeout".into()),
            }
        }
    }
}

/// Compute lowercase hex SHA-256 matching `crates/hosts/protocol/src/digest.rs`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Compute canonical `descriptor_fingerprint` matching
/// `crates/hosts/protocol/src/digest.rs`:
/// clears `descriptor_digest` and `bridge_instance_id`, sorts
/// `tool_capabilities` and `supported_primitives`, preserves canonical
/// `HostDescriptor` / `HostInfo` field declaration order, and hashes compact JSON.
pub fn descriptor_fingerprint(descriptor_json: &str) -> Result<String, String> {
    #[derive(Serialize, Deserialize)]
    struct CanonicalHostFeatures {
        process_pty: bool,
        process_kill_tree: bool,
        fs_watch: bool,
        fs_symlink: bool,
        net_listen: bool,
        net_udp: bool,
    }
    #[derive(Serialize, Deserialize)]
    struct CanonicalHostResources {
        platform: String,
        features: CanonicalHostFeatures,
    }
    #[derive(Serialize, Deserialize)]
    struct CanonicalPythonInfo {
        implementation: String,
        version: Option<String>,
    }
    #[derive(Serialize, Deserialize)]
    struct CanonicalVirtualShellInfo {
        engine: String,
        python: Option<CanonicalPythonInfo>,
    }
    #[derive(Serialize, Deserialize)]
    struct CanonicalHostInfo {
        os_family: String,
        os: String,
        arch: String,
        shell: String,
        path_separator: String,
        newline: String,
        capabilities: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resources: Option<CanonicalHostResources>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        virtual_shell: Option<CanonicalVirtualShellInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    }
    #[derive(Serialize, Deserialize)]
    struct CanonicalHostDescriptor {
        protocol_version: u32,
        host_id: String,
        workspace_id: String,
        bridge_instance_id: String,
        workspace_root: String,
        platform: String,
        info: CanonicalHostInfo,
        tool_capabilities: Vec<String>,
        supported_primitives: Vec<String>,
        descriptor_digest: String,
    }

    let mut desc: CanonicalHostDescriptor = serde_json::from_str(descriptor_json)
        .map_err(|e| format!("invalid descriptor JSON: {e}"))?;
    desc.descriptor_digest.clear();
    desc.bridge_instance_id.clear();
    desc.tool_capabilities.sort();
    desc.supported_primitives.sort();
    let bytes = serde_json::to_vec(&desc).map_err(|e| format!("cannot encode descriptor: {e}"))?;
    Ok(sha256_hex(&bytes))
}
