//! Single-threaded, one shell per isolated Worker. The embedding bridge must
//! finish the current continuation before calling any other exported function.
use serde_json::{json, Value};
use std::{cell::RefCell, collections::BTreeMap};
use wasmsh_fs::Vfs;
use wasmsh_protocol::HostCommand;
use wasmsh_runtime::{ExternalCommandResult, WorkerRuntime};
use wasmsh_utils::net_types::{HttpRequest, HttpResponse, NetworkBackend, NetworkError};

const BODY: usize = 4 << 20;
const META: usize = 128 << 10;
// A 4 MiB WriteFile in the upstream JSON protocol needs up to 4 bytes per octet.
const COMMAND: usize = BODY * 4 + META;
const STACK_BYTES: usize = 1 << 20;
static mut STACK: [u32; STACK_BYTES / 4] = [0; STACK_BYTES / 4];

#[no_mangle]
pub extern "C" fn stack() -> *mut u32 {
    std::ptr::addr_of_mut!(STACK).cast()
}
#[no_mangle]
pub extern "C" fn stack_size() -> usize {
    STACK_BYTES
}

#[link(wasm_import_module = "broker")]
extern "C" {
    fn invoke(
        meta: *const u8,
        len: usize,
        data: *const u8,
        size: usize,
        out: *mut u8,
        capacity: usize,
    ) -> usize;
}

#[derive(serde::Deserialize)]
struct FileDelta {
    path: String,
    #[serde(default)]
    directory: bool,
    #[serde(default)]
    remove: bool,
    #[serde(default)]
    len: usize,
}

#[derive(serde::Deserialize)]
struct Reply {
    status: i32,
    #[serde(default)]
    headers: Vec<(String, String)>,
    #[serde(default)]
    error: String,
    #[serde(default)]
    stdout_len: Option<usize>,
    #[serde(default)]
    files: Vec<FileDelta>,
    #[serde(default)]
    more: bool,
}

fn valid_workspace_path(path: &str) -> bool {
    path.starts_with("/workspace/")
        && !path.contains('\\')
        && !path.contains('\0')
        && !path.ends_with('/')
        && path
            .split('/')
            .skip(2)
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

fn apply_deltas(
    fs: &mut wasmsh_fs::BackendFs,
    files: &[FileDelta],
    payload: &[u8],
) -> Result<(), String> {
    let mut offset = 0usize;
    let mut ops = Vec::with_capacity(files.len());
    for delta in files {
        if !valid_workspace_path(&delta.path) {
            return Err(format!(
                "invalid Python workspace delta path: {}",
                delta.path
            ));
        }
        let end = offset
            .checked_add(delta.len)
            .filter(|&e| e <= payload.len())
            .ok_or_else(|| "Python workspace delta exceeds reply body bounds".to_string())?;
        let slice = &payload[offset..end];
        offset = end;
        ops.push((delta, slice));
    }
    if offset != payload.len() {
        return Err("Python workspace delta length mismatch".into());
    }
    // Create directories shallow-first, write files, remove files, then remove dirs deep-first.
    for (delta, _) in &ops {
        if !delta.remove && delta.directory {
            fs.create_dir(&delta.path).map_err(|e| e.to_string())?;
        }
    }
    for (delta, data) in &ops {
        if !delta.remove && !delta.directory {
            let handle = fs
                .open(&delta.path, wasmsh_fs::OpenOptions::write())
                .map_err(|e| e.to_string())?;
            let wrote = fs.write_file(handle, data);
            let _ = fs.close(handle);
            wrote.map_err(|e| e.to_string())?;
        }
    }
    for (delta, _) in &ops {
        if delta.remove && !delta.directory {
            fs.remove_file(&delta.path).map_err(|e| e.to_string())?;
        }
    }
    let mut dirs: Vec<&str> = ops
        .iter()
        .filter(|(d, _)| d.remove && d.directory)
        .map(|(d, _)| d.path.as_str())
        .collect();
    dirs.sort_by_key(|p| std::cmp::Reverse(p.len()));
    for path in dirs {
        fs.remove_dir(path).map_err(|e| e.to_string())?;
    }
    // These changes were already committed by the trusted supervisor before resuming.
    drop(fs.take_changes());
    Ok(())
}

// Keep binary HTTP payloads and stdin/stdout out of the JSON metadata.
fn call(request: Value, data: &[u8]) -> Result<(Reply, Vec<u8>), String> {
    let meta = serde_json::to_vec(&request).map_err(|e| e.to_string())?;
    if meta.len() > META || data.len() > BODY {
        return Err("broker request exceeds metadata or body limit".into());
    }
    let mut out = vec![0; 4 + META + BODY];
    // SAFETY: both input slices remain live until rewind. The trusted bridge
    // copies them before yielding and writes at most out.len() bytes on resume.
    let n = unsafe {
        invoke(
            meta.as_ptr(),
            meta.len(),
            data.as_ptr(),
            data.len(),
            out.as_mut_ptr(),
            out.len(),
        )
    };
    if !(4..=out.len()).contains(&n) {
        return Err("broker reply outside frame bounds".into());
    }
    let len = u32::from_le_bytes([out[0], out[1], out[2], out[3]]) as usize;
    if len > META || 4 + len > n || n - 4 - len > BODY {
        return Err("broker reply exceeds metadata or body limit".into());
    }
    let reply = serde_json::from_slice(&out[4..4 + len]).map_err(|e| e.to_string())?;
    Ok((reply, out[4 + len..n].to_vec()))
}

struct Broker;
impl NetworkBackend for Broker {
    fn fetch(&self, r: &HttpRequest) -> Result<HttpResponse, NetworkError> {
        let (reply, body) = call(
            json!({"kind":"http","url":r.url,"method":r.method,
            "headers":r.headers,"follow_redirects":r.follow_redirects,"has_body":r.body.is_some()}),
            r.body.as_deref().unwrap_or_default(),
        )
        .map_err(NetworkError::Other)?;
        if !reply.error.is_empty() {
            return Err(NetworkError::ConnectionFailed(reply.error));
        }
        let status = u16::try_from(reply.status)
            .ok()
            .filter(|v| (100..=599).contains(v))
            .ok_or_else(|| {
                NetworkError::Other("broker returned an out-of-range HTTP status".into())
            })?;
        Ok(HttpResponse {
            status,
            headers: reply.headers,
            body,
        })
    }
}

// A checkpoint may span several files. The last record suspends the guest
// until the supervisor acknowledges the entire change set. A rejected
// publication terminates this continuation in the trusted bridge.
fn checkpoint(fs: &mut wasmsh_fs::BackendFs) {
    let mut changes = fs
        .take_changes()
        .filter(|(path, _, _)| path.starts_with("/workspace/"))
        .peekable();
    while let Some((path, data, directory)) = changes.next() {
        let request = json!({"kind":"workspace","path":path,"directory":directory,
            "remove":data.is_none() && !directory,"last":changes.peek().is_none()});
        let meta = request.to_string();
        let body = data.unwrap_or_default();
        let mut ack = [0u8; 64];
        // SAFETY: request bytes and output space are live across Asyncify.
        // The bridge enforces the reply capacity before resuming this call.
        unsafe {
            invoke(
                meta.as_ptr(),
                meta.len(),
                body.as_ptr(),
                body.len(),
                ack.as_mut_ptr(),
                ack.len(),
            );
        }
    }
}

// Drain the already committed response. This never invokes Python again.
// Each page retains the normal 4 MiB body and 128 KiB metadata limits.
fn finish_python(
    fs: &mut wasmsh_fs::BackendFs,
    mut reply: Reply,
    mut stdout: Vec<u8>,
) -> Result<ExternalCommandResult, String> {
    let len = reply.stdout_len.unwrap_or(stdout.len());
    if len > stdout.len() {
        return Err("Python stdout length exceeds frame".into());
    }
    let mut payload = stdout.split_off(len);
    while reply.more {
        let (page, bytes) = call(json!({"kind":"python_delta"}), &[])?;
        if page.files.is_empty()
            || reply.files.len() + page.files.len() > 8192
            || payload.len() + bytes.len() > 16 << 20
        {
            return Err("Python delta exceeds workspace bounds or made no progress".into());
        }
        reply.files.extend(page.files);
        payload.extend(bytes);
        reply.more = page.more;
    }
    apply_deltas(fs, &reply.files, &payload)?;
    Ok(ExternalCommandResult {
        status: reply.status,
        stdout,
        stderr: reply.error.into_bytes(),
    })
}

fn shell() -> WorkerRuntime {
    let mut runtime = WorkerRuntime::new();
    runtime.set_network_backend(Box::new(Broker));
    runtime.set_external_handler(Box::new(|name, argv, stdin, fs, state| {
        if !matches!(name, "python" | "python3" | "pip" | "micropip") {
            return None;
        }
        // Flush any earlier shell writes in this compound command before Python reads OPFS.
        checkpoint(fs);
        let env: BTreeMap<_, _> = state
            .env
            .exported_vars()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let result = call(
            json!({"kind":"python","argv":argv,"cwd":state.cwd,
            "env":env,"has_stdin":stdin.is_some()}),
            stdin.unwrap_or_default(),
        );
        Some(
            match result.and_then(|(reply, body)| finish_python(fs, reply, body)) {
                Ok(completed) => completed,
                Err(error) => {
                    // The Host may already have published these changes. Abort this
                    // continuation even for a shell sequence using semicolons.
                    let _ = call(json!({"kind":"python_sync_failed","message":error}), &[]);
                    ExternalCommandResult {
                        status: 1,
                        stdout: vec![],
                        stderr: error.into_bytes(),
                    }
                }
            },
        )
    }));
    runtime
}

thread_local! {
    static SHELL: RefCell<WorkerRuntime> = RefCell::new(shell());
    static BUFFER: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[no_mangle]
pub extern "C" fn input(len: usize) -> *mut u8 {
    if len == 0 || len > COMMAND {
        return std::ptr::null_mut();
    }
    BUFFER.with_borrow_mut(|bytes| {
        bytes.resize(len, 0);
        bytes.as_mut_ptr()
    })
}

#[no_mangle]
pub extern "C" fn output() -> *const u8 {
    BUFFER.with_borrow(|v| v.as_ptr())
}

// The upstream ListDir flattens names with newlines and drops entry types.
// Transfer directory metadata as structured data without parsing shell output.
#[no_mangle]
pub extern "C" fn directory(create: bool) -> usize {
    let result = BUFFER
        .with_borrow(|v| serde_json::from_slice::<String>(v))
        .map_err(|e| e.to_string())
        .and_then(|path| {
            SHELL.with_borrow_mut(|rt| {
                if create {
                    rt.fs.create_dir(&path).map_err(|e| e.to_string())?;
                    return Ok(b"[]".to_vec());
                }
                let entries = rt.fs.read_dir(&path).map_err(|e| e.to_string())?;
                let records: Vec<_> = entries.iter().map(|e| (&e.name, e.is_dir)).collect();
                serde_json::to_vec(&records).map_err(|e| e.to_string())
            })
        });
    finish(result)
}

#[no_mangle]
pub extern "C" fn run() -> usize {
    let result = BUFFER
        .with_borrow(|v| serde_json::from_slice::<HostCommand>(v))
        .and_then(|command| {
            SHELL.with_borrow_mut(|rt| {
                let running = matches!(command, HostCommand::Run { .. });
                if running {
                    // Restoration is input, never a new workspace effect.
                    drop(rt.fs.take_changes());
                    rt.checkpoint = Some(checkpoint);
                }
                let events = rt.handle_command(command);
                if running {
                    checkpoint(&mut rt.fs);
                }
                serde_json::to_vec(&events)
            })
        });
    finish(result.map_err(|e| e.to_string()))
}

fn finish(result: Result<Vec<u8>, String>) -> usize {
    BUFFER.with_borrow_mut(|buffer| {
        *buffer = match result {
            Ok(bytes) if bytes.len() <= COMMAND => bytes,
            Ok(_) => b"{\"error\":\"shell event frame exceeds limit\"}".to_vec(),
            Err(e) => json!({"error":e.to_string()}).to_string().into_bytes(),
        };
        buffer.len()
    })
}
