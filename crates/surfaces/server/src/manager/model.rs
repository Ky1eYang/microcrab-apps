pub(super) mod admission;
pub(super) mod image_hosting;
#[cfg(all(test, feature = "storage-file"))]
mod media_tests;
// Session-local provider routing. Manager owns mutation under its command gate;
// requests retain an immutable target before awaiting so retries never change it.
use super::{Managed, Manager, hub::Hub};
use crate::config::Config;
use async_trait::async_trait;
use microcrab_auditor::{Auditor, VariableView};
use microcrab_creator::{RetryPolicy, RetryingClient};
use microcrab_protocol::{Response, application::WireError};
use microcrab_session::{Client, Error};
use microcrab_storage::{ModelSelection, SessionRecord};
use microcrab_generate_transport::{Content, ModelAttempt, ModelEvent, ResponseOutcome};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub(super) struct Target {
    selection: ModelSelection,
    witness: String,
    legacy_witness: Option<String>,
    main: Arc<dyn Client>,
    child: Arc<dyn Client>,
    recordable: Option<RetryingClient>,
    dashboard_model: Option<super::dashboard::Model>,
    context_window_tokens: Option<u64>,
    model_output: ModelOutput,
}

impl Target {
    fn matches_restore_witness(&self, witness: &str) -> bool {
        self.witness == witness || self.legacy_witness.as_deref() == Some(witness)
    }
}

#[derive(Clone, Copy)]
struct ModelOutput {
    configured: Option<std::num::NonZeroU32>,
    provider_limit: Option<std::num::NonZeroU32>,
}

#[derive(Clone, Copy, serde::Serialize)]
struct OutputBudget {
    configured: u32,
    effective: u32,
    cap_source: Option<&'static str>,
}

impl ModelOutput {
    fn effective(self, cap: (u32, &'static str)) -> OutputBudget {
        let configured = self.configured.map_or(32_768, std::num::NonZeroU32::get);
        let candidates = [
            (configured, None),
            (
                self.provider_limit
                    .map_or(u32::MAX, std::num::NonZeroU32::get),
                Some("provider"),
            ),
            (cap.0, Some(cap.1)),
        ];
        let (effective, cap_source) = candidates
            .into_iter()
            .min_by_key(|(limit, _)| *limit)
            .unwrap_or((configured, None));
        OutputBudget {
            configured,
            effective,
            cap_source,
        }
    }
}

#[derive(Clone)]
pub(super) struct Routing {
    target: Arc<Mutex<Arc<Target>>>,
    epoch_targets: Arc<Mutex<std::collections::BTreeMap<u64, Arc<Target>>>>,
    output_budget: Arc<Mutex<Option<OutputBudget>>>,
    anchors: Arc<Mutex<Option<Arc<super::display::anchors::Anchors>>>>,
    dashboard: Option<super::dashboard::SessionSink>,
}
#[derive(Clone)]
struct RoutedClient {
    routing: Routing,
    main: bool,
    fingerprint: bool,
    recording: Option<Arc<microcrab_creator::display::DisplayRecorder>>,
    anchors: Option<Arc<super::display::anchors::Anchors>>,
}
struct RouteEstimator {
    routing: Routing,
    config: Config,
    metadata: Arc<super::model_metadata::ModelMetadata>,
}
impl microcrab_session::context::TokenEstimator for RouteEstimator {
    fn estimate(
        &self,
        content: &Content,
    ) -> Result<Option<microcrab_session::context::TokenEstimate>, Error> {
        let target = self
            .routing
            .target
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let selection = target.selection.clone();
        let Some(window) = target
            .context_window_tokens
            .or_else(|| self.metadata.context_window(&self.config, &selection))
        else {
            return Ok(None);
        };
        microcrab_session::context::TokenEstimate::conservative_text(
            content,
            format!(
                "{}:{}:{}",
                selection.provider_id,
                selection.model,
                selection.variant.as_deref().unwrap_or("default")
            ),
            window,
        )
    }
}
impl Routing {
    pub(super) fn witness(&self) -> String {
        self.target
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .witness
            .clone()
    }

    pub(super) fn estimator(
        &self,
        manager: &Manager,
    ) -> Arc<dyn microcrab_session::context::TokenEstimator> {
        Arc::new(RouteEstimator {
            routing: self.clone(),
            config: manager.config.clone(),
            metadata: manager.model_metadata.clone(),
        })
    }
    pub(super) fn new(target: Target) -> Self {
        Self {
            target: Arc::new(Mutex::new(Arc::new(target))),
            epoch_targets: Arc::default(),
            output_budget: Arc::default(),
            anchors: Arc::new(Mutex::new(None)),
            dashboard: None,
        }
    }
    pub(in crate::manager) fn with_dashboard(
        mut self,
        dashboard: super::dashboard::SessionSink,
    ) -> Self {
        self.dashboard = Some(dashboard);
        self
    }
    pub(in crate::manager) fn dashboard_sink(&self) -> Option<super::dashboard::SessionSink> {
        self.dashboard.clone()
    }
    pub(in crate::manager) fn for_child(&self, session_id: &str) -> Self {
        let mut routing = self.frozen();
        routing.dashboard = self
            .dashboard
            .as_ref()
            .map(|sink| sink.for_session(session_id));
        routing
    }
    pub(super) fn install_anchors(&self, anchors: Arc<super::display::anchors::Anchors>) {
        *self.anchors.lock().unwrap_or_else(|e| e.into_inner()) = Some(anchors);
    }
    pub(super) async fn annotate_display_messages(
        &self,
        messages: &mut [serde_json::Value],
    ) -> Result<super::display::anchors::LegacyCompletions, String> {
        let anchors = self
            .anchors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match anchors {
            Some(anchors) => anchors.annotate_messages(messages).await,
            None => Ok(Default::default()),
        }
    }
    pub(super) fn prepare_display_retry(&self, attempt: Option<String>) {
        if let Some(anchors) = self
            .anchors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            match attempt {
                Some(attempt) => anchors.prepare_retry(attempt),
                None => anchors.clear_retry(),
            }
        }
    }
    pub(super) fn pin_epoch(&self, epoch: u64) {
        let target = self
            .target
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        self.epoch_targets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(epoch, target);
    }
    pub(super) fn frozen_for_epoch(&self, epoch: u64) -> Self {
        let mut captured = self.frozen();
        if let Some(target) = self
            .epoch_targets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&epoch)
            .cloned()
        {
            captured.target = Arc::new(Mutex::new(target));
        }
        captured
    }
    pub(super) fn epoch_client(&self, epoch: u64) -> Arc<dyn Client> {
        let pinned = self
            .epoch_targets
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&epoch)
            .cloned();
        let Some(target) = pinned else {
            return self.client(false);
        };
        let mut routing = self.frozen();
        routing.target = Arc::new(Mutex::new(target));
        Arc::new(RoutedClient {
            routing,
            main: false,
            fingerprint: false,
            recording: None,
            anchors: None,
        })
    }
    pub(super) fn selection(&self) -> ModelSelection {
        self.target
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .selection
            .clone()
    }
    fn frozen(&self) -> Self {
        Self {
            target: Arc::new(Mutex::new(
                self.target
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone(),
            )),
            anchors: self.anchors.clone(),
            epoch_targets: self.epoch_targets.clone(),
            output_budget: Arc::new(Mutex::new(
                *self.output_budget.lock().unwrap_or_else(|e| e.into_inner()),
            )),
            dashboard: self.dashboard.clone(),
        }
    }
    pub(super) fn client(&self, main: bool) -> Arc<dyn Client> {
        Arc::new(RoutedClient {
            routing: if main { self.clone() } else { self.frozen() },
            main,
            fingerprint: true,
            recording: None,
            anchors: None,
        })
    }
    pub(super) fn recorded_child(
        &self,
        recording: Arc<microcrab_creator::display::DisplayRecorder>,
        id: String,
        source: microcrab_storage::display::DisplaySource,
        failure: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Arc<dyn Client> {
        let anchors = super::display::anchors::Anchors::new(id, source, recording.clone());
        anchors.set_failure_handler(failure);
        Arc::new(RoutedClient {
            routing: self.frozen(),
            main: false,
            fingerprint: true,
            anchors: Some(anchors),
            recording: Some(recording),
        })
    }
    /// Infallible publication after acknowledged Directory CAS. Never await here.
    fn publish(&self, target: Target) {
        *self
            .target
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Arc::new(target);
        self.output_budget
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }
}
impl RoutedClient {
    fn snapshot(&self, visible: bool) -> (Arc<dyn Client>, Arc<Target>) {
        let target = self
            .routing
            .target
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let client = if !visible {
            target.child.clone()
        } else if self.main {
            target.main.clone()
        } else if let (Some(recording), Some(client)) = (&self.recording, &target.recordable) {
            Arc::new(client.clone().with_recording(recording.clone()))
        } else {
            target.child.clone()
        };
        (client, target)
    }

    fn dashboard_auditor<'a>(
        &'a self,
        target: &'a Target,
        auditor: &'a dyn Auditor,
    ) -> Option<super::dashboard::SessionAuditor<'a>> {
        Some(
            self.routing
                .dashboard
                .as_ref()?
                .wrap(auditor, target.dashboard_model.as_ref()?),
        )
    }
}
#[async_trait]
impl Client for RoutedClient {
    async fn observe_input_admitted(
        &self,
        epoch: u64,
        items: &[microcrab_generate_transport::ContentItem],
        submissions: &[(usize, String)],
    ) {
        let anchors = if self.main {
            self.routing
                .anchors
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        } else {
            self.anchors.clone()
        };
        if let Some(anchors) = anchors {
            anchors.observe_input(epoch, items, submissions).await;
        }
    }
    async fn observe_admitted(
        &self,
        epoch: u64,
        items: &[microcrab_generate_transport::ContentItem],
        producer: Option<&str>,
    ) {
        let anchors = if self.main {
            self.routing
                .anchors
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        } else {
            self.anchors.clone()
        };
        if let Some(anchors) = anchors {
            anchors.observe(epoch, items, producer).await;
        }
    }
    async fn observe_response_admitted(
        &self,
        epoch: u64,
        items: &[microcrab_generate_transport::ContentItem],
        assistant_index: usize,
        attempt: Option<&ModelAttempt>,
    ) {
        let anchors = if self.main {
            self.routing
                .anchors
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        } else {
            self.anchors.clone()
        };
        if let Some(anchors) = anchors {
            anchors
                .observe_response(
                    epoch,
                    items,
                    assistant_index,
                    attempt.map(|attempt| attempt.call_id.as_str()),
                    attempt
                        .and_then(|attempt| attempt.response_completed_at_ms)
                        .map(|ms| ms.get()),
                )
                .await;
        }
    }
    async fn observe_tool_result_admitted(
        &self,
        epoch: u64,
        items: &[microcrab_generate_transport::ContentItem],
        assistant_index: usize,
        call_index: usize,
        execution_id: u64,
        terminal_status: Option<&str>,
    ) {
        let anchors = if self.main {
            self.routing
                .anchors
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        } else {
            self.anchors.clone()
        };
        if let Some(anchors) = anchors {
            anchors
                .observe_tool_result(
                    epoch,
                    items,
                    assistant_index,
                    call_index,
                    execution_id,
                    terminal_status,
                )
                .await;
        }
    }
    async fn stream_admitted(
        &self,
        content: &Content,
        auditor: &dyn Auditor,
        variables: &dyn VariableView,
        cancellation: CancellationToken,
        events: Option<mpsc::Sender<ModelEvent>>,
    ) -> Result<Response, microcrab_generate_transport::Error> {
        self.stream_admitted_outcome(content, auditor, variables, cancellation, events)
            .await
            .map(|outcome| outcome.response)
    }
    async fn stream_admitted_outcome(
        &self,
        content: &Content,
        auditor: &dyn Auditor,
        variables: &dyn VariableView,
        cancellation: CancellationToken,
        events: Option<mpsc::Sender<ModelEvent>>,
    ) -> Result<ResponseOutcome, microcrab_generate_transport::Error> {
        let (client, target) = self.snapshot(true);
        let dashboard = self.dashboard_auditor(&target, auditor);
        let auditor = dashboard
            .as_ref()
            .map_or(auditor, |observer| observer as &dyn Auditor);
        let measured = self
            .fingerprint
            .then(|| {
                super::statistics::FingerprintAuditor::new(auditor, content, &target.selection)
            })
            .transpose()?;
        let auditor = measured
            .as_ref()
            .map_or(auditor, |observer| observer as &dyn Auditor);
        client
            .stream_admitted_outcome(content, auditor, variables, cancellation, events)
            .await
    }
    async fn complete(
        &self,
        content: &Content,
        auditor: &dyn Auditor,
        variables: &dyn VariableView,
        cancellation: CancellationToken,
    ) -> Result<Response, microcrab_generate_transport::Error> {
        let (client, target) = self.snapshot(false);
        let dashboard = self.dashboard_auditor(&target, auditor);
        let auditor = dashboard
            .as_ref()
            .map_or(auditor, |observer| observer as &dyn Auditor);
        let measured = self
            .fingerprint
            .then(|| {
                super::statistics::FingerprintAuditor::new(auditor, content, &target.selection)
            })
            .transpose()?;
        let auditor = measured
            .as_ref()
            .map_or(auditor, |observer| observer as &dyn Auditor);
        client
            .complete(content, auditor, variables, cancellation)
            .await
    }
    async fn stream(
        &self,
        content: &Content,
        auditor: &dyn Auditor,
        variables: &dyn VariableView,
        cancellation: CancellationToken,
        events: Option<mpsc::Sender<ModelEvent>>,
    ) -> Result<Response, microcrab_generate_transport::Error> {
        let (client, target) = self.snapshot(false);
        let dashboard = self.dashboard_auditor(&target, auditor);
        let auditor = dashboard
            .as_ref()
            .map_or(auditor, |observer| observer as &dyn Auditor);
        let measured = self
            .fingerprint
            .then(|| {
                super::statistics::FingerprintAuditor::new(auditor, content, &target.selection)
            })
            .transpose()?;
        let auditor = measured
            .as_ref()
            .map_or(auditor, |observer| observer as &dyn Auditor);
        client
            .stream(content, auditor, variables, cancellation, events)
            .await
    }
}

pub(super) fn parse_model_id(raw: &str) -> Result<ModelSelection, Error> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed
            .bytes()
            .any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace())
    {
        return Err(Error::tool(
            "invalid model_id; expected 'provider/model[@variant]' or 'user:provider/model[@variant]'",
        ));
    }
    let Some((provider_id, rest)) = trimmed.split_once('/') else {
        return Err(Error::tool(
            "invalid model_id; expected 'provider/model[@variant]' or 'user:provider/model[@variant]'",
        ));
    };
    if provider_id.is_empty() || provider_id == "user:" || rest.is_empty() {
        return Err(Error::tool(
            "invalid model_id; expected 'provider/model[@variant]' or 'user:provider/model[@variant]'",
        ));
    }
    let (model, variant) = match rest.rsplit_once('@') {
        Some((m, v)) => {
            if m.is_empty() || v.is_empty() {
                return Err(Error::tool(
                    "invalid model_id; model and @variant must be non-empty",
                ));
            }
            (m, Some(v.to_owned()))
        }
        None => (rest, None),
    };
    Ok(normalize(ModelSelection {
        provider_id: provider_id.to_owned(),
        model: model.to_owned(),
        variant,
    }))
}

pub(super) fn normalize(mut selection: ModelSelection) -> ModelSelection {
    if selection
        .variant
        .as_deref()
        .is_some_and(|variant| variant.is_empty() || variant == "default")
    {
        selection.variant = None;
    }
    selection
}
pub(super) fn default_selection(config: &Config) -> ModelSelection {
    ModelSelection {
        provider_id: config.default_provider_id().to_owned(),
        model: config.provider.model.clone(),
        variant: None,
    }
}
pub(super) fn validate(config: &Config, selection: &ModelSelection) -> Result<(), WireError> {
    config
        .resolve_selection(
            &selection.provider_id,
            &selection.model,
            selection.variant.as_deref(),
        )
        .map(|_| ())
        .map_err(|error| {
            WireError::new(
                "model_unavailable",
                microcrab_protocol::diagnostic::describe(&error, 1800),
            )
        })
}
fn retry_policy() -> RetryPolicy {
    RetryPolicy {
        attempts: 6,
        backoff_ms: 1_000,
    }
}

struct PreparedModelRoute {
    witness: String,
    legacy_witness: Option<String>,
    protocol: microcrab_generate_transport::Protocol,
    endpoint: url::Url,
    client: RetryingClient,
    context_window_tokens: Option<u64>,
    model_output: ModelOutput,
}

async fn prepare_route(
    manager: &Manager,
    owner: &str,
    selection: &ModelSelection,
) -> Result<PreparedModelRoute, Error> {
    let super::providers::ResolvedModel {
        resolved,
        configuration_revision,
        legacy_response_limit,
        metadata,
    } = super::providers::resolve(manager, owner, selection)
        .await
        .map_err(|error| {
            Error::Config(
                format!(
                    "selected model unavailable ({}): {}",
                    error.code, error.message
                )
                .into(),
            )
        })?;
    use sha2::Digest;
    let transport = resolved.provider.client_transport_config();
    let protocol = transport.protocol;
    let endpoint = transport.request_endpoint()?;
    let route_witness = |legacy_limit: Option<u64>| -> Result<String, serde_json::Error> {
        let mut route = serde_json::json!({
            "version": 1,
            "protocol": resolved.provider.protocol,
            "endpoint": endpoint.as_str(),
            "auth": resolved.provider.auth,
            "model": resolved.provider.model,
            "variant": resolved.options.reasoning_effort,
            "projection": "state-first-neutral-v1",
        });
        if resolved.provider.google_function_response_media {
            route["google_function_response_media"] = serde_json::json!(true);
        }
        if selection.provider_id.starts_with("user:") {
            route["owner"] = serde_json::json!(owner);
            route["provider_id"] = serde_json::json!(selection.provider_id);
            route["configuration_revision"] = serde_json::json!(configuration_revision);
            route["timeout_ms"] = serde_json::json!(resolved.provider.timeout_ms);
            match legacy_limit {
                Some(cap) => route["max_response_bytes"] = serde_json::json!(cap),
                None => {
                    route["max_request_bytes"] =
                        serde_json::json!(resolved.provider.max_request_bytes)
                }
            }
            route["credential_digest"] = serde_json::json!(
                resolved
                    .provider
                    .api_key
                    .as_ref()
                    .map(|key| format!("{:x}", sha2::Sha256::digest(key.as_bytes())))
            );
            if !resolved.provider.headers.is_empty() {
                route["headers_digest"] = serde_json::json!(format!(
                    "{:x}",
                    sha2::Sha256::digest(serde_json::to_vec(&resolved.provider.headers)?)
                ));
            }
        }
        Ok(format!(
            "{:x}",
            sha2::Sha256::digest(serde_json::to_vec(&route)?)
        ))
    };
    let witness = route_witness(None)?;
    let legacy_witness = legacy_response_limit
        .map(|cap| route_witness(Some(cap)))
        .transpose()?;
    let client = RetryingClient::new_transport(transport, retry_policy())?
        .with_function_response_media(resolved.provider.google_function_response_media)
        .with_request_options(resolved.options)?;
    Ok(PreparedModelRoute {
        witness,
        legacy_witness,
        protocol,
        endpoint,
        client,
        context_window_tokens: metadata.context_window_tokens,
        model_output: ModelOutput {
            configured: metadata.max_output_tokens,
            provider_limit: metadata.provider_output_token_limit,
        },
    })
}

pub(super) async fn target(
    manager: &Manager,
    owner: &str,
    selection: &ModelSelection,
    hub: Arc<Hub>,
) -> Result<Target, Error> {
    let PreparedModelRoute {
        witness,
        legacy_witness,
        protocol,
        client,
        context_window_tokens,
        model_output,
        ..
    } = prepare_route(manager, owner, selection).await?;
    let recordable = manager.client_override.is_none().then(|| client.clone());
    let child = manager
        .client_override
        .clone()
        .unwrap_or_else(|| Arc::new(client.clone()));
    let client = if let Some(recording) = hub.recording() {
        client.with_recording(recording)
    } else {
        client
    };
    let main = manager
        .client_override
        .clone()
        .unwrap_or_else(|| Arc::new(client.with_observer(hub)));
    Ok(Target {
        selection: selection.clone(),
        witness,
        legacy_witness,
        main,
        child,
        recordable,
        dashboard_model: manager
            .client_override
            .is_none()
            .then(|| super::dashboard::Model {
                provider_id: selection.provider_id.clone(),
                model: selection.model.clone(),
                protocol: Some(protocol),
            }),
        context_window_tokens,
        model_output,
    })
}

/// Resolve a dedicated target using the existing provider catalog and retry assembly.
pub(super) async fn review_target(
    manager: &Manager,
    owner: &str,
    session_id: &str,
    selection: &microcrab_permission::ReviewModelSelection,
    hub: Arc<Hub>,
) -> Result<Arc<dyn Client>, Error> {
    let selected = normalize(ModelSelection {
        provider_id: selection.provider_id.clone(),
        model: selection.model.clone(),
        variant: selection.variant.clone(),
    });
    Ok(Routing::new(target(manager, owner, &selected, hub).await?)
        .with_dashboard(super::dashboard::SessionSink::new(
            manager.dashboard.clone(),
            owner,
            session_id,
        ))
        .client(false))
}

impl Manager {
    /// Legacy records adopt this startup's actual default exactly once. CAS races
    /// reread the durable authority; a storage failure never invents a selection.
    pub(super) async fn selected_record(
        &self,
        mut record: SessionRecord,
    ) -> Result<SessionRecord, WireError> {
        if record.model_selection.is_some() {
            return Ok(record);
        }
        let selection = default_selection(&self.config);
        validate(&self.config, &selection)?;
        let revision = record.revision;
        record.model_selection = Some(selection);
        record.revision = revision
            .checked_add(1)
            .ok_or_else(|| WireError::new("revision_conflict", "Session revision exhausted"))?;
        record.updated_at_ms = super::now().max(record.updated_at_ms);
        match self
            .directory
            .replace(&record.owner, revision, record.clone())
            .await
        {
            Ok(record) => Ok(record),
            Err(error) => {
                // A competing first read may already have migrated the record.
                let latest = self
                    .directory
                    .get(&record.owner, &record.id)
                    .await
                    .map_err(super::safe)?;
                if let Some(latest) = latest
                    && latest.model_selection.is_some()
                {
                    return Ok(latest);
                }
                Err(super::safe(error))
            }
        }
    }
}

/// Caller holds Managed.commands, excluding model turns and naming starts.
/// This changes creator metadata only; Context and Journal HEAD stay untouched.
pub(super) async fn select(
    manager: &Manager,
    managed: &Managed,
    expected_revision: u64,
    selection: ModelSelection,
) -> Result<serde_json::Value, WireError> {
    let selection = normalize(selection);
    let owner = managed.record.lock().await.owner.clone();
    super::providers::resolve(manager, &owner, &selection).await?;
    // Constructibility is checked at admission, but the active route stays pinned.
    let _prepared = target(manager, &owner, &selection, managed.hub.clone())
        .await
        .map_err(super::safe)?;
    {
        let record = managed.record.lock().await;
        if record.revision != expected_revision {
            return Err(WireError::new(
                "revision_conflict",
                "Session revision changed",
            ));
        }
    }
    admission::remember_legacy_route(manager, managed)
        .await
        .map_err(super::safe)?;
    let mut record = managed.record.lock().await;
    if record.revision != expected_revision {
        return Err(WireError::new(
            "revision_conflict",
            "Session revision changed",
        ));
    }
    let mut next = record.clone();
    next.model_selection = Some(selection);
    next.revision = expected_revision
        .checked_add(1)
        .ok_or_else(|| WireError::new("revision_conflict", "Session revision exhausted"))?;
    next.updated_at_ms = super::now().max(record.updated_at_ms);
    let next = match manager
        .directory
        .replace(&record.owner, expected_revision, next)
        .await
    {
        Ok(next) => next,
        Err(error) => {
            // A failed disk publication can be ambiguous. Refuse subsequent work
            // until reopening reconciles the durable selection.
            managed
                .flags.faulted
                .store(true, std::sync::atomic::Ordering::Release);
            return Err(super::safe(error));
        }
    };

    *record = next;
    drop(record);
    let mut snapshot = managed.hub.snapshot();
    let record = managed.record.lock().await;
    let status = if managed.session.inbox_snapshot().active || managed.hub.operation().is_some() {
        "running"
    } else {
        "idle"
    };
    let mut session =
        super::view::session(manager, &record, &manager.config.provider.model, status);
    super::view::project_live_session(&mut session, &managed.session).map_err(super::safe)?;
    project_route(managed, &record, &mut session);
    snapshot["session"] = session.clone();
    managed.hub.session(session);
    Ok(snapshot)
}

pub(super) fn project_route(
    managed: &Managed,
    record: &SessionRecord,
    value: &mut serde_json::Value,
) {
    let applied = managed.routing.selection();
    let output_budget = *managed
        .routing
        .output_budget
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    value["output_token_budget"] = serde_json::json!(output_budget);
    value["applied_model_selection"] = serde_json::json!(&applied);
    value["turn_model_selection"] =
        if managed.session.has_continuation() || managed.session.inbox_snapshot().active {
            serde_json::json!(&applied)
        } else {
            serde_json::Value::Null
        };
    value["pending_model_change"] =
        serde_json::json!(record.model_selection.as_ref() != Some(&applied));
}

#[cfg(test)]
mod parse_model_id_tests {
    use super::*;

    #[test]
    fn parses_provider_model_and_optional_variant() {
        let s1 = parse_model_id("openai/gpt-4o").unwrap();
        assert_eq!(s1.provider_id, "openai");
        assert_eq!(s1.model, "gpt-4o");
        assert_eq!(s1.variant, None);

        let s2 = parse_model_id("openai/gpt-4o@high").unwrap();
        assert_eq!(s2.provider_id, "openai");
        assert_eq!(s2.model, "gpt-4o");
        assert_eq!(s2.variant.as_deref(), Some("high"));

        let s3 = parse_model_id("user:my-prov/anthropic/claude-3.5-sonnet@low").unwrap();
        assert_eq!(s3.provider_id, "user:my-prov");
        assert_eq!(s3.model, "anthropic/claude-3.5-sonnet");
        assert_eq!(s3.variant.as_deref(), Some("low"));

        let s4 = parse_model_id("openai/gpt-4o@default").unwrap();
        assert_eq!(s4.variant, None);
    }

    #[test]
    fn rejects_malformed_model_ids() {
        for bad in [
            "",
            "gpt-4o",
            "/gpt-4o",
            "user:/gpt-4o",
            "openai/",
            "openai/gpt-4o@",
            "openai/@high",
            "openai/gpt 4o",
        ] {
            assert!(parse_model_id(bad).is_err(), "expected error for {bad:?}");
        }
    }
}
