//! Parent-owned desktop daemon. The only external transport is stdin/stdout NDJSON.
//! Virtual WebSockets reuse the existing Axum routes over in-memory duplex streams.
use crate::{Application, config::Config};
use axum::{
    Router,
    body::Body,
    http::{HeaderMap, HeaderName, HeaderValue, Request},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{collections::HashMap, path::PathBuf, sync::Arc};
use tokio::{
    sync::mpsc,
    task::{AbortHandle, JoinHandle},
};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
use tower::ServiceExt;

pub const MAX_FRAME: usize = 16 * 1024 * 1024;
const ORIGIN: &str = "http://127.0.0.1:4096";
type Res<T> = Result<T, Box<dyn std::error::Error>>;

pub struct Options {
    pub config: Option<PathBuf>,
    pub data_root: PathBuf,
    pub work_dir: Option<PathBuf>,
}

pub fn parse_options(args: Vec<String>) -> Res<Options> {
    let mut config = None;
    let mut data = None;
    let mut work = None;
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let slot = match arg.as_str() {
            "--config" => &mut config,
            "--data-dir" => &mut data,
            "--work-dir" => &mut work,
            _ => return Err(format!("invalid --stdio-daemon argument: {arg}").into()),
        };
        let value = it
            .next()
            .filter(|v| !v.is_empty() && !v.starts_with("--"))
            .ok_or("missing --stdio-daemon argument value")?;
        if slot.replace(PathBuf::from(value)).is_some() {
            return Err("duplicate --stdio-daemon argument".into());
        }
    }
    let data_root = data.unwrap_or_else(|| PathBuf::from(".microcrab-desktop"));
    Ok(Options {
        config,
        data_root,
        work_dir: work,
    })
}

fn random_secret() -> Res<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn load_config(options: &Options) -> Res<Config> {
    std::fs::create_dir_all(&options.data_root)?;
    let root = options.data_root.canonicalize()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
    }
    let work = options
        .work_dir
        .clone()
        .unwrap_or_else(|| root.join("workspace"));
    std::fs::create_dir_all(&work)?;
    let work = work.canonicalize()?;
    let custom = options.config.clone().or_else(|| {
        let p = root.join("config.jsonc");
        p.exists().then_some(p)
    });
    let mut config = if let Some(path) = custom {
        Config::read_in(path, &work)?
    } else {
        let mut value = json!({
            "data_dir": root.join("data"),
            "frontend_dir": root.join("frontend"),
            "model_metadata": {"enabled": false},
            "auth": {"client_id":"microcrab-desktop-local","redirect_uri":format!("{ORIGIN}/api/auth/callback"),"jwt_secret":random_secret()?}
        });
        // Provider credentials remain environment references on first launch.
        if let (Ok(base), Ok(_)) = (
            std::env::var("MICROCRAB_LLM_BASE_URL"),
            std::env::var("MICROCRAB_LLM_API_KEY"),
        ) {
            value["provider"] = json!({
                "endpoint": format!("{}/chat/completions", base.trim_end_matches('/')),
                "model": std::env::var("MICROCRAB_LLM_MODEL").unwrap_or_else(|_| "gpt-4.1-mini".into()),
                "api_key": "env:MICROCRAB_LLM_API_KEY"
            });
        }
        if let Some(agent) = bundled_agent(&root) {
            value["agent"] = json!({"path":agent,"name":"coding","mode":"plan"});
        }
        let mut c: Config = serde_json::from_value(value)?;
        c.validate_configured_provider()?;
        c.resolve(&work)?;
        c.validate_storage_namespace()?;
        c
    };
    // Trust comes exclusively from owning the child process pipes. Each daemon
    // instance gets its own signing key; no token is returned to the WebView.
    config.auth = serde_json::from_value(json!({
        "dev_oidc": false,
        "discovery": false,
        "issuer": format!("{ORIGIN}"),
        "client_id": "microcrab-desktop-local",
        "authorization_endpoint": format!("{ORIGIN}/authorize"),
        "token_endpoint": format!("{ORIGIN}/token"),
        "jwks_uri": format!("{ORIGIN}/jwks"),
        "redirect_uri": format!("{ORIGIN}/api/auth/callback"),
        "allowed_origins": [ORIGIN],
        "jwt_secret": random_secret()?,
        "cookie_secure": false,
        "allow_http_loopback": true
    }))?;
    Ok(config)
}

fn bundled_agent(root: &std::path::Path) -> Option<PathBuf> {
    let mut candidates = vec![root.join("agents/coding.wasm")];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("agents/coding.wasm"));
            candidates.push(dir.join("../lib/microcrab-desktop/agents/coding.wasm"));
            candidates.push(dir.join("../share/microcrab-desktop/agents/coding.wasm"));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

struct MemoryListener {
    rx: mpsc::UnboundedReceiver<tokio::io::DuplexStream>,
}
impl axum::serve::Listener for MemoryListener {
    type Io = tokio::io::DuplexStream;
    type Addr = ();
    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.rx.recv().await {
            Some(s) => (s, ()),
            None => std::future::pending().await,
        }
    }
    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(())
    }
}

struct Context {
    router: Router,
    state: Arc<Application>,
    token: String,
    listener: mpsc::UnboundedSender<tokio::io::DuplexStream>,
    out: mpsc::Sender<Value>,
}

fn valid_path(path: &str) -> bool {
    let base = path.split('?').next().unwrap_or("");
    (base == "/api" || base.starts_with("/api/"))
        && !path.contains('#')
        && !path.starts_with("//")
        && !base.split('/').any(|p| p == "." || p == "..")
}

fn request_headers(ctx: &Context, headers: &Value) -> Res<HeaderMap> {
    let mut result = HeaderMap::new();
    if let Some(items) = headers.as_array() {
        for item in items {
            let pair: (String, String) = serde_json::from_value(item.clone())?;
            let name = HeaderName::from_bytes(pair.0.as_bytes())?;
            if matches!(
                name.as_str(),
                "authorization"
                    | "cookie"
                    | "origin"
                    | "host"
                    | "connection"
                    | "upgrade"
                    | "content-length"
                    | "transfer-encoding"
                    | "sec-websocket-key"
                    | "sec-websocket-version"
                    | "sec-websocket-extensions"
                    | "sec-websocket-protocol"
            ) {
                continue;
            }
            result.append(name, HeaderValue::from_str(&pair.1)?);
        }
    }
    // Present the parent-owned local identity as the browser session cookie.
    // Cookie-only account routes reject any Authorization header, and a 401
    // there made the shared web UI navigate to /login and reload the desktop page.
    result.insert(
        "cookie",
        HeaderValue::from_str(&format!("microcrab_session={}", ctx.token))?,
    );
    result.insert("origin", HeaderValue::from_static(ORIGIN));
    Ok(result)
}

async fn http(ctx: Arc<Context>, frame: Value) -> Result<(), String> {
    let id = frame["req_id"].as_str().unwrap_or("").to_owned();
    let result: Res<Value> = async {
        let path = frame["path"].as_str().ok_or("missing path")?;
        if !valid_path(path) { return Err("invalid daemon API path".into()); }
        let method = axum::http::Method::from_bytes(frame["method"].as_str().ok_or("missing method")?.as_bytes())?;
        let body = match frame["body_b64"].as_str() {
            Some(b) => STANDARD.decode(b)?,
            None => Vec::new(),
        };
        let mut req = Request::builder().method(method).uri(path).body(Body::from(body))?;
        *req.headers_mut() = request_headers(&ctx, &frame["headers"])?;
        req.headers_mut().insert("host", HeaderValue::from_static("127.0.0.1:4096"));
        let response = ctx.router.clone().oneshot(req).await?;
        let status = response.status().as_u16();
        let headers: Vec<(String, String)> = response.headers().iter()
            .filter(|(k, _)| k.as_str() != "set-cookie")
            .filter_map(|(k, v)| v.to_str().ok().map(|v| (k.to_string(), v.to_owned())))
            .collect();
        let mut data = Vec::new();
        let mut stream = response.into_body().into_data_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            if data.len() + chunk.len() > (MAX_FRAME / 4) * 3 - 4096 {
                return Err("daemon HTTP response exceeds frame limit".into());
            }
            data.extend_from_slice(&chunk);
        }
        Ok(json!({"type":"http.response","req_id":id,"status":status,"headers":headers,"body_b64":STANDARD.encode(data)}))
    }.await;
    let response = result.unwrap_or_else(|e| json!({
        "type":"http.response","req_id":id,"status":502,
        "headers":[["content-type","application/json"]],
        "body_b64":STANDARD.encode(json!({"error":{"code":"daemon_transport","message":e.to_string()}}).to_string())
    }));
    ctx.out
        .send(response)
        .await
        .map_err(|_| "daemon output closed".to_owned())
}

async fn websocket(ctx: Arc<Context>, frame: Value, mut input: mpsc::Receiver<Value>) {
    let id = frame["stream_id"].as_u64().unwrap_or(0);
    let connect = async {
        let path = frame["path"].as_str().ok_or("missing path")?;
        if !valid_path(path) {
            return Err("invalid daemon WebSocket path".into());
        }
        let mut req = format!("ws://127.0.0.1:4096{path}").into_client_request()?;
        let headers = request_headers(&ctx, &frame["headers"])?;
        for (name, value) in &headers {
            req.headers_mut().append(name.clone(), value.clone());
        }
        let (client, server) = tokio::io::duplex(256 * 1024);
        ctx.listener
            .send(server)
            .map_err(|_| "daemon listener closed")?;
        let (socket, _) = tokio_tungstenite::client_async(req, client).await?;
        Ok::<_, Box<dyn std::error::Error>>(socket)
    };
    let result: std::result::Result<_, String> =
        match tokio::time::timeout(std::time::Duration::from_secs(10), connect).await {
            Ok(Ok(s)) => Ok(s),
            Ok(Err(e)) => Err(e.to_string()),
            Err(_) => Err("daemon WebSocket open timed out".into()),
        };
    let socket = match result {
        Ok(s) => s,
        Err(reason) => {
            let _ = ctx
                .out
                .send(json!({"type":"ws.close","stream_id":id,"code":1006,"reason":reason}))
                .await;
            return;
        }
    };
    if ctx
        .out
        .send(json!({"type":"ws.opened","stream_id":id}))
        .await
        .is_err()
    {
        return;
    }
    let (mut write, mut read) = socket.split();
    let (mut code, mut reason) = (1000u16, String::new());
    loop {
        tokio::select! {
            incoming = input.recv() => {
                let Some(f) = incoming else { break };
                if f["type"] == "ws.close" {
                    code = f["code"].as_u64().unwrap_or(1000) as u16;
                    reason = f["reason"].as_str().unwrap_or("").to_owned();
                    let _ = write.close().await;
                    break;
                }
                let data = f["data"].as_str().unwrap_or("");
                let message = if f["kind"] == "binary" {
                    match STANDARD.decode(data) {
                        Ok(b) => Message::Binary(b.into()),
                        Err(_) => { code = 1007; reason = "invalid binary frame".into(); break; }
                    }
                } else {
                    Message::Text(data.to_owned().into())
                };
                if write.send(message).await.is_err() { code = 1006; break; }
            }
            outgoing = read.next() => {
                let f = match outgoing {
                    Some(Ok(Message::Text(t))) => Some(json!({"type":"ws.frame","stream_id":id,"kind":"text","data":t.to_string()})),
                    Some(Ok(Message::Binary(b))) => Some(json!({"type":"ws.frame","stream_id":id,"kind":"binary","data":STANDARD.encode(b)})),
                    Some(Ok(Message::Close(c))) => {
                        if let Some(c) = c { code = c.code.into(); reason = c.reason.to_string(); }
                        break;
                    }
                    Some(Ok(Message::Ping(_))) => { let _ = write.flush().await; None }
                    Some(Ok(_)) => None,
                    Some(Err(e)) => { code = 1006; reason = e.to_string(); break; }
                    None => { code = 1006; break; }
                };
                if let Some(f) = f {
                    if ctx.out.send(f).await.is_err() { return; }
                }
            }
        }
    }
    let _ = ctx
        .out
        .send(json!({"type":"ws.close","stream_id":id,"code":code,"reason":reason}))
        .await;
}

/// Read bounded lines without allocating beyond the protocol limit.
pub fn read_bounded_line<R: std::io::BufRead>(reader: &mut R) -> std::io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "unterminated stdio frame",
                ))
            };
        }
        if let Some(end) = buf.iter().position(|b| *b == b'\n') {
            if line.len() + end > MAX_FRAME {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "stdio frame exceeds 16 MiB",
                ));
            }
            line.extend_from_slice(&buf[..end]);
            reader.consume(end + 1);
            return Ok(Some(line));
        }
        let n = buf.len();
        if line.len() + n > MAX_FRAME {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "stdio frame exceeds 16 MiB",
            ));
        }
        line.extend_from_slice(buf);
        reader.consume(n);
    }
}

pub async fn serve(config: Config) -> Res<()> {
    let (router, state) = crate::application(config).await?;
    let token = state.auth.issue_desktop_daemon()?;
    let (out, mut output) = mpsc::channel::<Value>(256);
    std::thread::spawn(move || {
        use std::io::Write;
        let stdout = std::io::stdout();
        let mut stdout = stdout.lock();
        while let Some(value) = output.blocking_recv() {
            let Ok(mut line) = serde_json::to_vec(&value) else {
                break;
            };
            if line.len() > MAX_FRAME {
                eprintln!("stdio output frame exceeds 16 MiB");
                break;
            }
            line.push(b'\n');
            if stdout.write_all(&line).is_err() || stdout.flush().is_err() {
                break;
            }
        }
    });
    let (input_tx, mut input) = mpsc::channel::<std::io::Result<Option<Value>>>(64);
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut reader = stdin.lock();
        loop {
            let item = match read_bounded_line(&mut reader) {
                Ok(Some(line)) => serde_json::from_slice::<Value>(&line)
                    .map(Some)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
                Ok(None) => Ok(None),
                Err(e) => Err(e),
            };
            let stop = !matches!(&item, Ok(Some(_)));
            if input_tx.blocking_send(item).is_err() || stop {
                break;
            }
        }
    });

    let (listener, rx) = mpsc::unbounded_channel();
    let server_router = router.clone();
    let server = tokio::spawn(async move {
        let _ = axum::serve(MemoryListener { rx }, server_router).await;
    });
    let ctx = Arc::new(Context {
        router,
        state: state.clone(),
        token,
        listener,
        out: out.clone(),
    });
    out.send(json!({
        "type":"daemon.ready","protocol_version":1,
        "daemon_version":env!("CARGO_PKG_VERSION"),
        "capabilities":["http","ws","native_host","notifications"]
    }))
    .await?;
    tracing::info!("microcrab stdio daemon ready");
    let monitor = tokio::spawn(state.manager.clone().monitor_desktop_daemon(out.clone()));
    let mut streams: HashMap<u64, (mpsc::Sender<Value>, JoinHandle<()>)> = HashMap::new();
    let mut requests: Vec<AbortHandle> = Vec::new();

    #[cfg(unix)]
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;

    let mut failure: Option<Box<dyn std::error::Error>> = None;
    loop {
        #[cfg(unix)]
        let terminate = term.recv();
        #[cfg(not(unix))]
        let terminate = std::future::pending::<Option<()>>();
        let frame = tokio::select! {
            f = input.recv() => f,
            _ = terminate => break,
        };
        let frame = match frame {
            Some(Ok(Some(f))) => f,
            Some(Err(e)) => {
                failure = Some(e.into());
                break;
            }
            _ => break,
        };
        match frame["type"].as_str().unwrap_or("") {
            "daemon.ping" => {
                out.send(json!({"type":"daemon.pong","seq":frame["seq"]}))
                    .await?;
            }
            "daemon.shutdown" => break,
            "http.request" => {
                requests.retain(|r| !r.is_finished());
                requests.push(tokio::spawn(http(ctx.clone(), frame)).abort_handle());
            }
            "ws.open" => {
                streams.retain(|_, (_, h)| !h.is_finished());
                let Some(id) = frame["stream_id"].as_u64() else {
                    failure = Some("ws.open missing stream_id".into());
                    break;
                };
                if streams.contains_key(&id) || streams.len() >= 256 {
                    out.send(json!({"type":"ws.close","stream_id":id,"code":1008,"reason":"duplicate stream or too many streams"})).await?;
                    continue;
                }
                let (tx, rx) = mpsc::channel(64);
                let task = tokio::spawn(websocket(ctx.clone(), frame, rx));
                streams.insert(id, (tx, task));
            }
            "ws.frame" | "ws.close" => {
                if let Some(id) = frame["stream_id"].as_u64() {
                    if let Some((tx, _)) = streams.get(&id) {
                        // A slow stream must not block daemon heartbeats and shutdown.
                        if tx.try_send(frame.clone()).is_err() {
                            if let Some((_, task)) = streams.remove(&id) {
                                if !task.is_finished() {
                                    task.abort();
                                    out.send(json!({"type":"ws.close","stream_id":id,"code":1008,"reason":"WebSocket stream unavailable or overloaded"})).await?;
                                }
                            }
                        }
                    }
                }
            }
            _ => {
                failure = Some("unknown daemon frame type".into());
                break;
            }
        }
    }
    monitor.abort();
    for (_, (_, task)) in streams {
        task.abort();
    }
    for request in requests {
        request.abort();
    }
    server.abort();
    state.manager.stop_relay();
    state.manager.stop_external_reply_reads();
    let cleanup = state.manager.close().await;
    drop(ctx);
    drop(out);
    cleanup?;
    if let Some(e) = failure {
        Err(e)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_api_paths_are_forwarded() {
        assert!(valid_path("/api/v1/sessions?x=1"));
        assert!(!valid_path("http://example.com/api/health"));
        assert!(!valid_path("//example.com/api/health"));
        assert!(!valid_path("/api/../private"));
        assert!(!valid_path("/apiv1"));
    }
    #[test]
    fn bounded_reader_rejects_truncated_frames() {
        let mut good = std::io::Cursor::new(b"{\"a\":1}\n");
        assert_eq!(read_bounded_line(&mut good).unwrap().unwrap(), b"{\"a\":1}");
        assert!(read_bounded_line(&mut good).unwrap().is_none());
        let mut bad = std::io::Cursor::new(b"{}");
        assert!(read_bounded_line(&mut bad).is_err());
    }
}
