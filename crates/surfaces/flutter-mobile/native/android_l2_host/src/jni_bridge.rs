//! Android JNI bridge for `com.microcrab.microcrab_mobile.host.NativeL2Bridge`.
//!
//! IMPORTANT: Bashkit uses `stacker`/`psm` (`rust_psm_on_stack`) to switch to
//! heap-allocated stack segments during command execution. Calling back into
//! ART/JNI while executing on a `psm`-switched stack trips ART's CheckJNI
//! transition-frame validation (`invalid JNI transition frame reference`).
//!
//! To keep every JNI call on a real, unmodified OS pthread stack (and keep
//! local references tightly bounded), each execution spawns a dedicated
//! single-thread broker dispatcher that attaches to the JVM once and executes
//! synchronous workspace/network callbacks sent over an `mpsc` channel.

use crate::broker::{
    BrokerError, DirItem, EntryStat, NetworkBroker, NetworkHopRequest, NetworkHopResponse,
    WorkspaceBroker,
};
use crate::executor::{ExecutionOutput, L2ExecutionLimits, builtin_count, execute_script};
use async_trait::async_trait;
use jni::JNIEnv;
use jni::JavaVM;
use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JString, JValue};
use jni::sys::{JNI_FALSE, JNI_TRUE, jboolean, jint, jlong, jstring};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;

const TAG_OK_BYTES: u8 = 0;
const TAG_OK_JSON: u8 = 1;
const TAG_ERROR: u8 = 2;

static ACTIVE_EXECUTIONS: OnceLock<Mutex<HashMap<i64, Arc<AtomicBool>>>> = OnceLock::new();

fn active_map() -> &'static Mutex<HashMap<i64, Arc<AtomicBool>>> {
    ACTIVE_EXECUTIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

struct ActiveGuard(i64);
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = active_map().lock() {
            map.remove(&self.0);
        }
    }
}

#[derive(Serialize)]
struct WorkspaceCallRequest<'a> {
    op: &'a str,
    path: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    path2: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    offset: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_entries: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recursive: Option<bool>,
}

#[derive(Deserialize)]
struct WireBrokerError {
    code: String,
    message: String,
}

#[derive(Deserialize)]
struct WireNetworkMeta {
    status: u16,
    #[serde(default)]
    headers: Vec<(String, String)>,
}

fn decode_broker_error(payload: &[u8]) -> BrokerError {
    match serde_json::from_slice::<WireBrokerError>(payload) {
        Ok(err) => BrokerError::from_code(&err.code, err.message),
        Err(_) => BrokerError::Io(String::from_utf8_lossy(payload).into_owned()),
    }
}

enum BrokerCall {
    Workspace {
        req_json: String,
        data: Vec<u8>,
        reply: mpsc::SyncSender<Result<(u8, Vec<u8>), BrokerError>>,
    },
    Network {
        req_json: String,
        body: Vec<u8>,
        reply: mpsc::SyncSender<Result<NetworkHopResponse, BrokerError>>,
    },
}

fn invoke_workspace_jni(
    env: &mut JNIEnv<'_>,
    callback: &GlobalRef,
    req_json: &str,
    data: &[u8],
) -> Result<(u8, Vec<u8>), BrokerError> {
    env.with_local_frame(16, |env| -> jni::errors::Result<Result<(u8, Vec<u8>), BrokerError>> {
        let j_req = match env.new_string(req_json) {
            Ok(s) => s,
            Err(e) => return Ok(Err(BrokerError::Io(format!("JNI string alloc failed: {e}")))),
        };
        let j_data = match env.byte_array_from_slice(data) {
            Ok(a) => a,
            Err(e) => return Ok(Err(BrokerError::Io(format!("JNI byte array alloc failed: {e}")))),
        };

        let result = env.call_method(
            callback.as_obj(),
            "onWorkspaceCall",
            "(Ljava/lang/String;[B)[B",
            &[JValue::Object(&j_req), JValue::Object(&j_data)],
        );
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
            return Ok(Err(BrokerError::Unavailable(
                "workspace broker threw exception".into(),
            )));
        }
        let j_resp_obj = match result.and_then(|v| v.l()) {
            Ok(o) => o,
            Err(e) => {
                return Ok(Err(BrokerError::Unavailable(format!(
                    "workspace callback failed: {e}"
                ))));
            }
        };
        if j_resp_obj.is_null() {
            return Ok(Err(BrokerError::Unavailable(
                "workspace broker returned null".into(),
            )));
        }
        let j_resp = JByteArray::from(j_resp_obj);
        let bytes = match env.convert_byte_array(j_resp) {
            Ok(b) => b,
            Err(e) => {
                return Ok(Err(BrokerError::Io(format!(
                    "workspace reply read failed: {e}"
                ))));
            }
        };
        if bytes.is_empty() {
            return Ok(Err(BrokerError::Io("empty workspace broker reply".into())));
        }
        Ok(Ok((bytes[0], bytes[1..].to_vec())))
    })
    .map_err(|e| BrokerError::Unavailable(format!("JNI local frame failed: {e}")))?
}

fn invoke_network_jni(
    env: &mut JNIEnv<'_>,
    callback: &GlobalRef,
    req_json: &str,
    body: &[u8],
) -> Result<NetworkHopResponse, BrokerError> {
    env.with_local_frame(16, |env| -> jni::errors::Result<Result<NetworkHopResponse, BrokerError>> {
        let j_req = match env.new_string(req_json) {
            Ok(s) => s,
            Err(e) => return Ok(Err(BrokerError::Io(format!("JNI string alloc failed: {e}")))),
        };
        let j_body = match env.byte_array_from_slice(body) {
            Ok(a) => a,
            Err(e) => return Ok(Err(BrokerError::Io(format!("JNI byte array alloc failed: {e}")))),
        };

        let result = env.call_method(
            callback.as_obj(),
            "onNetworkCall",
            "(Ljava/lang/String;[B)[B",
            &[JValue::Object(&j_req), JValue::Object(&j_body)],
        );
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
            return Ok(Err(BrokerError::Unavailable(
                "network broker threw exception".into(),
            )));
        }
        let j_resp_obj = match result.and_then(|v| v.l()) {
            Ok(o) => o,
            Err(e) => {
                return Ok(Err(BrokerError::Unavailable(format!(
                    "network callback failed: {e}"
                ))));
            }
        };
        if j_resp_obj.is_null() {
            return Ok(Err(BrokerError::Unavailable(
                "network broker returned null".into(),
            )));
        }
        let j_resp = JByteArray::from(j_resp_obj);
        let bytes = match env.convert_byte_array(j_resp) {
            Ok(b) => b,
            Err(e) => {
                return Ok(Err(BrokerError::Io(format!(
                    "network reply read failed: {e}"
                ))));
            }
        };
        if bytes.is_empty() {
            return Ok(Err(BrokerError::Io("empty network broker reply".into())));
        }
        match bytes[0] {
            TAG_OK_BYTES => {
                if bytes.len() < 5 {
                    return Ok(Err(BrokerError::Io("truncated network reply header".into())));
                }
                let meta_len = u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]) as usize;
                let body_start = match 5usize.checked_add(meta_len) {
                    Some(v) => v,
                    None => return Ok(Err(BrokerError::Io("network reply header overflow".into()))),
                };
                if bytes.len() < body_start {
                    return Ok(Err(BrokerError::Io("truncated network reply metadata".into())));
                }
                let meta: WireNetworkMeta = match serde_json::from_slice(&bytes[5..body_start]) {
                    Ok(m) => m,
                    Err(e) => {
                        return Ok(Err(BrokerError::Io(format!(
                            "invalid network reply metadata: {e}"
                        ))));
                    }
                };
                Ok(Ok(NetworkHopResponse {
                    status: meta.status,
                    headers: meta.headers,
                    body: bytes[body_start..].to_vec(),
                }))
            }
            TAG_ERROR => Ok(Err(decode_broker_error(&bytes[1..]))),
            other => Ok(Err(BrokerError::Io(format!(
                "unexpected network reply tag: {other}"
            )))),
        }
    })
    .map_err(|e| BrokerError::Unavailable(format!("JNI local frame failed: {e}")))?
}

struct JniCallbackBridge {
    tx: mpsc::Sender<BrokerCall>,
}

impl JniCallbackBridge {
    fn spawn(vm: JavaVM, callback: GlobalRef) -> Result<(Arc<Self>, JoinHandle<()>), String> {
        let (tx, rx) = mpsc::channel::<BrokerCall>();
        let handle = std::thread::Builder::new()
            .name("l2-jni-broker".into())
            .spawn(move || {
                let mut guard = match vm.attach_current_thread() {
                    Ok(env) => env,
                    Err(e) => {
                        for call in rx {
                            let err = BrokerError::Unavailable(format!("JNI attach failed: {e}"));
                            match call {
                                BrokerCall::Workspace { reply, .. } => {
                                    let _ = reply.send(Err(err));
                                }
                                BrokerCall::Network { reply, .. } => {
                                    let _ = reply.send(Err(err));
                                }
                            }
                        }
                        return;
                    }
                };
                for call in rx {
                    match call {
                        BrokerCall::Workspace {
                            req_json,
                            data,
                            reply,
                        } => {
                            let res = invoke_workspace_jni(&mut guard, &callback, &req_json, &data);
                            let _ = reply.send(res);
                        }
                        BrokerCall::Network {
                            req_json,
                            body,
                            reply,
                        } => {
                            let res = invoke_network_jni(&mut guard, &callback, &req_json, &body);
                            let _ = reply.send(res);
                        }
                    }
                }
            })
            .map_err(|e| format!("failed to spawn JNI broker thread: {e}"))?;
        Ok((Arc::new(Self { tx }), handle))
    }

    fn call_workspace(
        &self,
        req: &WorkspaceCallRequest<'_>,
        data: &[u8],
    ) -> Result<(u8, Vec<u8>), BrokerError> {
        let req_json = serde_json::to_string(req).map_err(|e| BrokerError::Io(e.to_string()))?;
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(BrokerCall::Workspace {
                req_json,
                data: data.to_vec(),
                reply: reply_tx,
            })
            .map_err(|_| BrokerError::Unavailable("JNI broker thread unavailable".into()))?;
        reply_rx
            .recv()
            .map_err(|_| BrokerError::Unavailable("JNI broker thread dropped reply".into()))?
    }

    fn call_network(&self, req: &NetworkHopRequest) -> Result<NetworkHopResponse, BrokerError> {
        let req_json = serde_json::to_string(req).map_err(|e| BrokerError::Io(e.to_string()))?;
        let body = req.body.clone().unwrap_or_default();
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(BrokerCall::Network {
                req_json,
                body,
                reply: reply_tx,
            })
            .map_err(|_| BrokerError::Unavailable("JNI broker thread unavailable".into()))?;
        reply_rx
            .recv()
            .map_err(|_| BrokerError::Unavailable("JNI broker thread dropped reply".into()))?
    }
}

struct JniWorkspaceBroker(Arc<JniCallbackBridge>);
struct JniNetworkBroker(Arc<JniCallbackBridge>);

#[async_trait]
impl WorkspaceBroker for JniWorkspaceBroker {
    async fn stat(&self, path: &str) -> Result<EntryStat, BrokerError> {
        let req = WorkspaceCallRequest {
            op: "stat",
            path,
            path2: None,
            offset: None,
            max_entries: None,
            max_bytes: None,
            recursive: None,
        };
        let (tag, payload) = self.0.call_workspace(&req, &[])?;
        match tag {
            TAG_OK_JSON => serde_json::from_slice(&payload)
                .map_err(|e| BrokerError::Io(format!("invalid stat JSON: {e}"))),
            TAG_ERROR => Err(decode_broker_error(&payload)),
            other => Err(BrokerError::Io(format!("unexpected stat tag: {other}"))),
        }
    }

    async fn exists(&self, path: &str) -> Result<bool, BrokerError> {
        let req = WorkspaceCallRequest {
            op: "exists",
            path,
            path2: None,
            offset: None,
            max_entries: None,
            max_bytes: None,
            recursive: None,
        };
        let (tag, payload) = self.0.call_workspace(&req, &[])?;
        match tag {
            TAG_OK_JSON => {
                #[derive(Deserialize)]
                struct ExistsReply {
                    exists: bool,
                }
                let r: ExistsReply = serde_json::from_slice(&payload)
                    .map_err(|e| BrokerError::Io(format!("invalid exists JSON: {e}")))?;
                Ok(r.exists)
            }
            TAG_ERROR => Err(decode_broker_error(&payload)),
            other => Err(BrokerError::Io(format!("unexpected exists tag: {other}"))),
        }
    }

    async fn read_dir(&self, path: &str, max_entries: usize) -> Result<Vec<DirItem>, BrokerError> {
        let req = WorkspaceCallRequest {
            op: "read_dir",
            path,
            path2: None,
            offset: None,
            max_entries: Some(max_entries),
            max_bytes: None,
            recursive: None,
        };
        let (tag, payload) = self.0.call_workspace(&req, &[])?;
        match tag {
            TAG_OK_JSON => serde_json::from_slice(&payload)
                .map_err(|e| BrokerError::Io(format!("invalid read_dir JSON: {e}"))),
            TAG_ERROR => Err(decode_broker_error(&payload)),
            other => Err(BrokerError::Io(format!("unexpected read_dir tag: {other}"))),
        }
    }

    async fn read_range(
        &self,
        path: &str,
        offset: u64,
        max_bytes: usize,
    ) -> Result<Vec<u8>, BrokerError> {
        let req = WorkspaceCallRequest {
            op: "read_range",
            path,
            path2: None,
            offset: Some(offset),
            max_entries: None,
            max_bytes: Some(max_bytes),
            recursive: None,
        };
        let (tag, payload) = self.0.call_workspace(&req, &[])?;
        match tag {
            TAG_OK_BYTES => Ok(payload),
            TAG_ERROR => Err(decode_broker_error(&payload)),
            other => Err(BrokerError::Io(format!(
                "unexpected read_range tag: {other}"
            ))),
        }
    }

    async fn write_file(&self, path: &str, data: &[u8]) -> Result<(), BrokerError> {
        let req = WorkspaceCallRequest {
            op: "write_file",
            path,
            path2: None,
            offset: None,
            max_entries: None,
            max_bytes: None,
            recursive: None,
        };
        let (tag, payload) = self.0.call_workspace(&req, data)?;
        match tag {
            TAG_OK_JSON | TAG_OK_BYTES => Ok(()),
            TAG_ERROR => Err(decode_broker_error(&payload)),
            other => Err(BrokerError::Io(format!(
                "unexpected write_file tag: {other}"
            ))),
        }
    }

    async fn append_file(&self, path: &str, data: &[u8]) -> Result<(), BrokerError> {
        let req = WorkspaceCallRequest {
            op: "append_file",
            path,
            path2: None,
            offset: None,
            max_entries: None,
            max_bytes: None,
            recursive: None,
        };
        let (tag, payload) = self.0.call_workspace(&req, data)?;
        match tag {
            TAG_OK_JSON | TAG_OK_BYTES => Ok(()),
            TAG_ERROR => Err(decode_broker_error(&payload)),
            other => Err(BrokerError::Io(format!(
                "unexpected append_file tag: {other}"
            ))),
        }
    }

    async fn mkdir(&self, path: &str, recursive: bool) -> Result<(), BrokerError> {
        let req = WorkspaceCallRequest {
            op: "mkdir",
            path,
            path2: None,
            offset: None,
            max_entries: None,
            max_bytes: None,
            recursive: Some(recursive),
        };
        let (tag, payload) = self.0.call_workspace(&req, &[])?;
        match tag {
            TAG_OK_JSON | TAG_OK_BYTES => Ok(()),
            TAG_ERROR => Err(decode_broker_error(&payload)),
            other => Err(BrokerError::Io(format!("unexpected mkdir tag: {other}"))),
        }
    }

    async fn remove(&self, path: &str, recursive: bool) -> Result<(), BrokerError> {
        let req = WorkspaceCallRequest {
            op: "remove",
            path,
            path2: None,
            offset: None,
            max_entries: None,
            max_bytes: None,
            recursive: Some(recursive),
        };
        let (tag, payload) = self.0.call_workspace(&req, &[])?;
        match tag {
            TAG_OK_JSON | TAG_OK_BYTES => Ok(()),
            TAG_ERROR => Err(decode_broker_error(&payload)),
            other => Err(BrokerError::Io(format!("unexpected remove tag: {other}"))),
        }
    }

    async fn rename(&self, from: &str, to: &str) -> Result<(), BrokerError> {
        let req = WorkspaceCallRequest {
            op: "rename",
            path: from,
            path2: Some(to),
            offset: None,
            max_entries: None,
            max_bytes: None,
            recursive: None,
        };
        let (tag, payload) = self.0.call_workspace(&req, &[])?;
        match tag {
            TAG_OK_JSON | TAG_OK_BYTES => Ok(()),
            TAG_ERROR => Err(decode_broker_error(&payload)),
            other => Err(BrokerError::Io(format!("unexpected rename tag: {other}"))),
        }
    }
}

#[async_trait]
impl NetworkBroker for JniNetworkBroker {
    async fn execute_hop(
        &self,
        request: NetworkHopRequest,
    ) -> Result<NetworkHopResponse, BrokerError> {
        self.0.call_network(&request)
    }
}

fn error_json(message: String) -> String {
    let output = ExecutionOutput {
        exit_code: 1,
        stdout: String::new(),
        stderr: format!("{message}\n"),
        cancelled: false,
        timed_out: false,
        error: Some(message),
    };
    serde_json::to_string(&output).unwrap_or_else(|_| {
        r#"{"exit_code":1,"stdout":"","stderr":"serialization error\n","cancelled":false,"timed_out":false,"error":"serialization error"}"#.into()
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_microcrab_microcrab_1mobile_host_NativeL2Bridge_nativeBuiltinCount(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
) -> jint {
    builtin_count() as jint
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_microcrab_microcrab_1mobile_host_NativeL2Bridge_nativeCancelExecution(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    execution_id: jlong,
) -> jboolean {
    let found = active_map()
        .lock()
        .ok()
        .and_then(|map| map.get(&execution_id).cloned());
    if let Some(token) = found {
        token.store(true, Ordering::Release);
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_microcrab_microcrab_1mobile_host_NativeL2Bridge_nativeExecuteCommand(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    execution_id: jlong,
    j_script: JString<'_>,
    j_cwd: JString<'_>,
    j_limits_json: JString<'_>,
    j_callback: JObject<'_>,
) -> jstring {
    let result_json = (|| -> Result<String, String> {
        let script: String = env
            .get_string(&j_script)
            .map_err(|e| format!("invalid script string: {e}"))?
            .into();
        let cwd: String = env
            .get_string(&j_cwd)
            .map_err(|e| format!("invalid cwd string: {e}"))?
            .into();
        let limits_json: String = env
            .get_string(&j_limits_json)
            .map_err(|e| format!("invalid limits string: {e}"))?
            .into();
        let limits: L2ExecutionLimits = if limits_json.trim().is_empty() {
            L2ExecutionLimits::default()
        } else {
            serde_json::from_str(&limits_json)
                .map_err(|e| format!("invalid limits JSON: {e}"))?
        };
        let vm = env
            .get_java_vm()
            .map_err(|e| format!("JavaVM unavailable: {e}"))?;
        let callback = env
            .new_global_ref(j_callback)
            .map_err(|e| format!("failed to pin callback ref: {e}"))?;

        let (bridge, broker_thread) = JniCallbackBridge::spawn(vm, callback)?;
        let workspace = Arc::new(JniWorkspaceBroker(bridge.clone()));
        let network = Arc::new(JniNetworkBroker(bridge.clone()));

        let cancel_token = Arc::new(AtomicBool::new(false));
        {
            let mut map = active_map()
                .lock()
                .map_err(|_| "active execution registry poisoned".to_string())?;
            map.insert(execution_id, cancel_token.clone());
        }
        let _guard = ActiveGuard(execution_id);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .map_err(|e| format!("failed to build tokio runtime: {e}"))?;

        let output = rt.block_on(execute_script(
            &script,
            &cwd,
            workspace,
            network,
            &limits,
            cancel_token,
        ));

        // Drop bridge sender so the broker thread exits and detaches cleanly before returning.
        drop(bridge);
        let _ = broker_thread.join();

        serde_json::to_string(&output).map_err(|e| format!("failed to serialize output: {e}"))
    })()
    .unwrap_or_else(error_json);

    match env.new_string(result_json) {
        Ok(s) => s.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}
