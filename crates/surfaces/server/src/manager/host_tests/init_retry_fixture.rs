//! Shared actual WASM construction and authenticated executor setup for init tests.
use super::*;
use crate::manager::{host_shell_fixture, typed_agent_fixture};

pub(super) fn configuration(root: &std::path::Path, mode: &str, effects: bool) -> Config {
    configured_guest(root, mode, effects, false)
}

pub(super) fn resolve_fixture(root: &std::path::Path) -> Config {
    configured_guest(root, "restricted", false, true)
}

pub(super) fn configured_guest(
    root: &std::path::Path,
    mode: &str,
    effects: bool,
    probe: bool,
) -> Config {
    let mut configuration = config(root);
    configuration.storage = crate::config::Storage::File;
    let catalog = r#"[{"name":"init-shell","modes":[{"name":"execute","role":"both","permissions":[{"tool":{"kind":"exact","value":"echo"},"args":[],"action":"allow"}]},{"name":"restricted","role":"both","permissions":[{"tool":{"kind":"exact","value":"echo"},"args":[],"action":"deny"}]},{"name":"ask","role":"both","permissions":[{"tool":{"kind":"exact","value":"echo"},"args":[],"action":"ask"}]}],"variables":{},"tools":[{"name":"echo","description":"fixture","parameters":{"type":"object"}}]}]"#;
    let source = host_shell_fixture::shell_component_source(probe, catalog, 0);
    let init = if effects {
        typed_agent_fixture::READY_INIT_BODY.replacen("(local $result i32)", "(local $result i32) (local $probe i32)\n i32.const 1 i32.const 1 i32.const 0 i32.const 0 i32.const 0 i32.const 0 call $invoke local.set $probe\n local.get $probe i32.load8_u if unreachable end", 1)
    } else {
        typed_agent_fixture::READY_INIT_BODY.into()
    };
    let path = root.join("init-fixture.wasm");
    std::fs::write(
        &path,
        typed_agent_fixture::component_with_init(&source, &init, catalog),
    )
    .unwrap();
    configuration.agent = Some(crate::config::Agent {
        path,
        name: Some("init-shell".into()),
        mode: Some(mode.into()),
        restore_only: false,
    });
    configuration
}
/// Delegate to the real process backend and count successful admissions. Init
/// cleanup may kill a fast shell before it writes a file; its returned native
/// handle is the deterministic witness that the Host actually launched it.
pub(super) struct ObservedHost {
    local: microcrab_host_native::NativeHost,
    pub cancel_next_read: std::sync::atomic::AtomicBool,
    pub detach_on_launch: std::sync::Mutex<Option<Arc<client_tools::ClientTools>>>,
    pub reject_release: std::sync::atomic::AtomicBool,
    pub releases: std::sync::Mutex<Vec<ProcessHandle>>,
    pub launches: std::sync::atomic::AtomicUsize,
}
impl ObservedHost {
    async fn launched(&self) {
        self.launches
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let detach = self.detach_on_launch.lock().unwrap().take();
        if let Some(tools) = detach {
            tools.detach("executor").await.unwrap();
        }
    }
}
use microcrab_host_api::{
    Capabilities, HostInfo, Platform,
    process::{ExitStatus, ProcessHandle, ProcessStatus},
    types::{OpContext, Result as HostResult},
};
#[async_trait::async_trait]
impl ProcessApi for ObservedHost {
    fn has_running_processes(&self) -> bool {
        self.local.has_running_processes()
    }
    fn has_unresolved_cleanup(&self) -> bool {
        self.local.has_unresolved_cleanup()
    }
    fn watch(&self, handle: ProcessHandle) -> HostResult<tokio::sync::watch::Receiver<u64>> {
        self.local.watch(handle)
    }
    async fn spawn(
        &self,
        ctx: &OpContext,
        spec: microcrab_host_api::process::ProcessSpec,
    ) -> HostResult<ProcessHandle> {
        let handle = self.local.spawn(ctx, spec).await?;
        self.launched().await;
        Ok(handle)
    }
    async fn status(&self, ctx: &OpContext, handle: ProcessHandle) -> HostResult<ProcessStatus> {
        ProcessApi::status(&self.local, ctx, handle).await
    }
    async fn wait(&self, ctx: &OpContext, handle: ProcessHandle) -> HostResult<ExitStatus> {
        ProcessApi::wait(&self.local, ctx, handle).await
    }
    async fn kill_tree(
        &self,
        ctx: &OpContext,
        handle: ProcessHandle,
        force: bool,
    ) -> HostResult<()> {
        self.local.kill_tree(ctx, handle, force).await
    }
    async fn release(&self, ctx: &OpContext, handle: ProcessHandle) -> HostResult<()> {
        self.releases.lock().unwrap().push(handle);
        if self.reject_release.load(Ordering::Acquire) {
            return Err(microcrab_host_api::HostError::new(
                microcrab_host_api::ErrorCategory::Io,
                "fixture withheld process release acknowledgement",
            ));
        }
        self.local.release(ctx, handle).await
    }
}
#[async_trait::async_trait]
impl ShellApi for ObservedHost {
    async fn launch(&self, ctx: &OpContext, request: ShellRequest) -> HostResult<ProcessHandle> {
        let handle = self.local.launch(ctx, request).await?;
        self.launched().await;
        Ok(handle)
    }
    async fn capture_status(
        &self,
        ctx: &OpContext,
        handle: ProcessHandle,
    ) -> HostResult<microcrab_host_api::ShellCaptureStatus> {
        self.local.capture_status(ctx, handle).await
    }
    async fn read(
        &self,
        ctx: &OpContext,
        handle: ProcessHandle,
        from: Option<microcrab_host_api::ShellPosition>,
    ) -> HostResult<microcrab_host_api::ShellOutput> {
        ShellApi::read(&self.local, ctx, handle, from).await
    }
    async fn drain(
        &self,
        ctx: &OpContext,
        handle: ProcessHandle,
        max_bytes: usize,
    ) -> HostResult<microcrab_host_api::ShellOutput> {
        self.local.drain(ctx, handle, max_bytes).await
    }
    async fn write(
        &self,
        ctx: &OpContext,
        handle: ProcessHandle,
        data: Vec<u8>,
        eof: bool,
    ) -> HostResult<()> {
        ShellApi::write(&self.local, ctx, handle, data, eof).await
    }
}
impl FsApi for ObservedHost {}
impl NetApi for ObservedHost {}
impl HostAPI for ObservedHost {
    fn platform(&self) -> Platform {
        self.local.platform()
    }
    fn capabilities(&self) -> &Capabilities {
        self.local.capabilities()
    }
}
#[async_trait::async_trait]
impl Host for ObservedHost {
    fn tool_capabilities(&self) -> Vec<String> {
        vec!["read".into(), "glob".into()]
    }
    async fn glob(
        &self,
        request: microcrab_host_api::GlobRequest,
        cancellation: CancellationToken,
    ) -> Result<microcrab_host_api::GlobOutput, ToolError> {
        self.local.glob(request, cancellation).await
    }
    async fn read_text(
        &self,
        request: microcrab_host_api::ReadRequest,
        cancellation: CancellationToken,
    ) -> Result<microcrab_host_api::ReadOutput, ToolError> {
        if self.cancel_next_read.swap(false, Ordering::SeqCst) {
            cancellation.cancel();
            return Err(ToolError::Cancelled);
        }
        self.local.read_text(request, cancellation).await
    }
    fn info(&self) -> Result<HostInfo, ToolError> {
        self.local.info()
    }
    async fn normalize_resource(
        &self,
        path: std::path::PathBuf,
        cancellation: CancellationToken,
    ) -> Result<String, ToolError> {
        self.local.normalize_resource(path, cancellation).await
    }
}
pub(super) fn host(root: &std::path::Path) -> Arc<ObservedHost> {
    Arc::new(ObservedHost {
        cancel_next_read: std::sync::atomic::AtomicBool::new(false),
        detach_on_launch: std::sync::Mutex::new(None),
        reject_release: std::sync::atomic::AtomicBool::new(false),
        releases: std::sync::Mutex::new(Vec::new()),
        local: microcrab_host_native::NativeHost::new(root.join("project-a"), Default::default())
            .unwrap(),
        launches: std::sync::atomic::AtomicUsize::new(0),
    })
}
pub(super) async fn admit(
    manager: &Arc<Manager>,
    mode: &str,
) -> crate::storage::domain::SessionRecord {
    admit_component(manager, "owner", mode, None).await.unwrap()
}

pub(super) async fn admit_component(
    manager: &Arc<Manager>,
    owner: &str,
    mode: &str,
    component: Option<&str>,
) -> Result<crate::storage::domain::SessionRecord, microcrab_protocol::application::WireError> {
    let create: Command = serde_json::from_value(json!({
        "v":1, "type":"command", "request_id":uuid::Uuid::new_v4().to_string(),
        "method":commands::SESSION_CREATE, "params":{
            "project_id":"a", "agent":"init-shell", "mode":mode, "component":component,
            "operation_id":uuid::Uuid::new_v4().to_string()
        }
    }))
    .unwrap();
    let admitted = commands::create(manager, owner, &create).await?;
    let id = admitted["id"].as_str().unwrap();
    assert_eq!(admitted["agent_initialization_deferred"], true);
    assert!(!manager.registry.lock().unwrap().contains_key(id));
    let permissions = commands::execute(
        manager,
        &Principal::for_test(owner),
        &command(commands::PERMISSION_GET, id, json!({})),
    )
    .await?;
    assert!(permissions["current"].is_null());
    let revision = permissions["revision"].as_u64().unwrap();
    // An explicit tool denial does not apply to the registered creation callback.
    let overrides = json!([{"mode":"restricted","tool":{"kind":"exact","value":"echo"},"args":[],"action":"deny"}]);
    commands::execute(
        manager,
        &Principal::for_test(owner),
        &command(
            commands::PERMISSION_SET,
            id,
            json!({"expected_revision":revision,"overrides":overrides,"review":false}),
        ),
    )
    .await
    .unwrap();
    let record = manager.record(owner, id).await?;
    assert!(record.pending_resolution.is_some() && record.prompt_config.is_none());
    assert!(
        manager
            .configuration
            .get(owner, "session_initial_resolve", id)
            .await
            .unwrap()
            .is_none()
    );
    Ok(record)
}
pub(super) async fn live(manager: &Arc<Manager>, id: &str) -> Arc<Managed> {
    let slot = manager.registry.lock().unwrap().get(id).cloned().unwrap();
    let managed = slot.active.lock().await.clone().unwrap();
    let record = managed.record.lock().await;
    assert!(record.pending_resolution.is_none() && record.prompt_config.is_some());
    drop(record);
    managed
}
pub(super) async fn bind(manager: &Arc<Manager>, managed: &Arc<Managed>) -> String {
    let id = managed.record.lock().await.id.clone();
    bind_id(manager, &id).await
}
pub(super) async fn bind_id(manager: &Arc<Manager>, id: &str) -> String {
    let digest = manager
        .client_tools(id)
        .await
        .unwrap()
        .snapshot()
        .await
        .catalog_digest;
    manager
        .client_tool_command(
            &Principal::for_test("owner"),
            "executor",
            &command(
                commands::CLIENT_TOOLS_BIND,
                id,
                json!({"client_id":"init-test","catalog_digest":digest}),
            ),
        )
        .await
        .unwrap()["lease_id"]
        .as_str()
        .unwrap()
        .to_owned()
}
