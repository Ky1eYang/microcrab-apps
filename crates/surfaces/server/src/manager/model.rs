pub(super) mod admission;
pub(super) mod image_hosting;
#[cfg(all(test, feature = "storage-file"))]
mod media_tests;
// Session-local provider routing. Manager owns mutation under its command gate;
// requests retain an immutable target before awaiting so retries never change it.
use super::{Managed, Manager, hub::Hub};
use crate::config::Config;
use crate::storage::domain::SessionRecord;
use async_trait::async_trait;
use microcrab_auditor::{Auditor, VariableView};
use microcrab_creator::{RetryPolicy, RetryingClient};
use microcrab_generate_transport::{Content, ModelAttempt, ModelEvent, ResponseOutcome};
use microcrab_protocol::{Response, application::WireError};
use microcrab_session::decision_transport::{
    DecisionClient, DecisionError, DecisionRequest, DecisionResponse, client::DecisionObserver,
};
use microcrab_session::runtime::control_model::TerminalObservation;
use microcrab_session::{Client, Error};
use microcrab_storage::ModelSelection;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub(super) struct Target {
    selection: ModelSelection,
    protocol: microcrab_generate_transport::Protocol,
    witness: String,
    legacy_witness: Option<String>,
    main: Arc<dyn Client>,
    child: Arc<dyn Client>,
    control: Arc<dyn Client>,
    recordable: Option<RetryingClient>,
    dashboard_model: Option<super::dashboard::Model>,
    context_window_tokens: Option<u64>,
    model_output: ModelOutput,
}

impl Target {
    pub(super) fn matches_restore_witness(&self, witness: &str) -> bool {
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

    fn clamp_tokens(self, requested: u32) -> u32 {
        self.effective((requested.max(1), "request"))
            .effective
            .max(1)
    }
}

#[derive(Clone, Default)]
pub(super) struct AppliedRoles {
    pub functional_generate: Option<ModelSelection>,
    pub delegate_generate: Option<ModelSelection>,
    pub functional_decision: Option<ModelSelection>,
}

impl AppliedRoles {
    pub(super) fn from_settings(settings: &crate::config::settings::SettingsOverrides) -> Self {
        Self {
            functional_generate: settings
                .functional_generate
                .clone()
                .flatten()
                .map(normalize),
            delegate_generate: settings.delegate_generate.clone().flatten().map(normalize),
            functional_decision: settings
                .functional_decision
                .clone()
                .flatten()
                .map(normalize),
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
    /// Recover the exact authorized route captured when this delegation was issued.
    pub(super) fn from_delegate(client: &dyn Client) -> Result<Self, Error> {
        (client as &dyn std::any::Any)
            .downcast_ref::<RoutedClient>()
            .map(|routed| routed.routing.frozen())
            .ok_or_else(|| Error::config("delegate model lacks a Server route witness"))
    }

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
    pub(super) fn epoch_identity(&self, epoch: u64) -> Option<microcrab_session::ModelIdentity> {
        let target = self
            .epoch_targets
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&epoch)
            .cloned()
            .unwrap_or_else(|| {
                self.target
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
            });
        Some(microcrab_session::ModelIdentity {
            protocol: microcrab_session::ModelProtocol::Generate(target.protocol),
            model: target.selection.model.clone(),
            variant: target.selection.variant.clone(),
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
        source: microcrab_storage::display::DisplayArchive,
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
    fn snapshot_for(&self, visible: bool, control_plane: bool) -> (Arc<dyn Client>, Arc<Target>) {
        let target = self
            .routing
            .target
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let client = if !visible {
            if control_plane {
                target.control.clone()
            } else {
                target.child.clone()
            }
        } else if self.main {
            target.main.clone()
        } else if let (Some(recording), Some(client)) = (&self.recording, &target.recordable) {
            Arc::new(client.clone().with_recording(recording.clone()))
        } else {
            target.child.clone()
        };
        (client, target)
    }

    fn snapshot(&self, visible: bool) -> (Arc<dyn Client>, Arc<Target>) {
        self.snapshot_for(visible, false)
    }

    fn clamped_content<'a>(
        &self,
        target: &Target,
        content: &'a Content,
    ) -> std::borrow::Cow<'a, Content> {
        let cap = target.model_output.clamp_tokens(content.max_output_tokens);
        if cap < content.max_output_tokens {
            let mut adjusted = content.clone();
            adjusted.max_output_tokens = cap;
            std::borrow::Cow::Owned(adjusted)
        } else {
            std::borrow::Cow::Borrowed(content)
        }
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
        let content = self.clamped_content(&target, content);
        client
            .stream_admitted_outcome(&content, auditor, variables, cancellation, events)
            .await
    }
    async fn complete(
        &self,
        content: &Content,
        auditor: &dyn Auditor,
        variables: &dyn VariableView,
        cancellation: CancellationToken,
    ) -> Result<Response, microcrab_generate_transport::Error> {
        let control_plane =
            content.subagent.as_deref() == Some(microcrab_auditor::CONTROL_PLANE_SUBAGENT);
        let (client, target) = self.snapshot_for(false, control_plane);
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
        let content = self.clamped_content(&target, content);
        client
            .complete(&content, auditor, variables, cancellation)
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
        let control_plane =
            content.subagent.as_deref() == Some(microcrab_auditor::CONTROL_PLANE_SUBAGENT);
        let (client, target) = self.snapshot_for(false, control_plane);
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
        let content = self.clamped_content(&target, content);
        client
            .stream(&content, auditor, variables, cancellation, events)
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
pub(super) fn selection_required() -> WireError {
    WireError::new(
        "model_selection_required",
        "No model is selected; configure a provider and select a model before starting a model turn",
    )
}
pub(super) fn default_selection(config: &Config) -> Option<ModelSelection> {
    let (provider_id, model) = config.default_provider_and_model()?;
    Some(ModelSelection {
        provider_id,
        model,
        variant: None,
    })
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
    Box::pin(async move {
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
        let transport = resolved
            .provider
            .try_client_transport_config()
            .map_err(|error| {
                Error::Config(
                    format!(
                        "selected model unavailable ({}): {}",
                        error.code, error.cause
                    )
                    .into(),
                )
            })?;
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
        let model = microcrab_session::Model::generate(transport, resolved.options)?;
        let client = RetryingClient::from_model(model, retry_policy())?
            .with_function_response_media(resolved.provider.google_function_response_media);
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
    })
    .await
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
    let control = manager
        .client_override
        .clone()
        .unwrap_or_else(|| Arc::new(client.clone().with_observer(hub.clone())));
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
        protocol,
        witness,
        legacy_witness,
        main,
        child,
        control,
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

pub(super) async fn validate_roles(
    manager: &Manager,
    owner: &str,
    settings: &crate::config::settings::SettingsOverrides,
) -> Result<(), super::WireError> {
    for selection in [&settings.functional_generate, &settings.delegate_generate]
        .into_iter()
        .flatten()
        .flatten()
    {
        let normalized = normalize(selection.clone());
        let resolved = super::providers::resolve(manager, owner, &normalized).await?;
        if resolved.resolved.provider.protocol.is_decision() {
            return Err(super::WireError::new(
                "invalid_params",
                "Native Decision models can only be assigned to functional_decision",
            ));
        }
    }
    if let Some(selection) = settings
        .functional_decision
        .as_ref()
        .and_then(|s| s.as_ref())
    {
        let normalized = normalize(selection.clone());
        let resolved = super::providers::resolve(manager, owner, &normalized).await?;
        resolved
            .resolved
            .provider
            .validate_transport_route()
            .map_err(|error| {
                super::WireError::new(
                    "model_unavailable",
                    microcrab_protocol::diagnostic::describe(&error, 1800),
                )
            })?;
    }
    Ok(())
}

// Native Decision dispatch and terminal settlement happen on opposite sides
// of evaluate_observed. Bind the issued route at dispatch, never on a later
// settings lookup, and leave the transport and audit settlement unchanged.
struct RoutedDecision {
    client: Arc<dyn DecisionClient>,
    observation: TerminalObservation,
}

#[async_trait]
impl DecisionClient for RoutedDecision {
    async fn evaluate(
        &self,
        request: &DecisionRequest,
        cancellation: CancellationToken,
    ) -> Result<DecisionResponse, DecisionError> {
        self.client.evaluate(request, cancellation).await
    }

    async fn evaluate_observed(
        &self,
        request: &DecisionRequest,
        cancellation: CancellationToken,
        observer: Option<&mut dyn DecisionObserver>,
    ) -> Result<DecisionResponse, DecisionError> {
        self.observation
            .clone()
            .scope(
                self.client
                    .evaluate_observed(request, cancellation, observer),
            )
            .await
    }
}

async fn resolve_generate_role(
    manager: &Manager,
    owner: &str,
    session_routing: &Routing,
    selection: &Option<Option<ModelSelection>>,
    hub: Arc<Hub>,
    default_cap: u32,
) -> Result<Option<microcrab_session::Model<dyn Client>>, Error> {
    let Some(Some(selected)) = selection else {
        return Ok(None);
    };
    let normalized = normalize(selected.clone());
    let resolved_target = target(manager, owner, &normalized, hub).await?;
    let cap = resolved_target.model_output.clamp_tokens(default_cap);
    let identity = microcrab_session::ModelIdentity {
        protocol: microcrab_session::ModelProtocol::Generate(resolved_target.protocol),
        model: resolved_target.selection.model.clone(),
        variant: resolved_target.selection.variant.clone(),
    };
    let mut routing = Routing::new(resolved_target);
    routing.dashboard = session_routing
        .dashboard_sink()
        .map(super::dashboard::SessionSink::for_role);
    let client = routing.client(false);
    Ok(Some(
        microcrab_session::Model::from_client_with_identity(client, identity)
            .with_max_output_tokens(Some(cap)),
    ))
}

pub(super) async fn model_roles(
    manager: &Manager,
    owner: &str,
    session_routing: &Routing,
    settings: &crate::config::settings::SettingsOverrides,
    hub: Arc<Hub>,
) -> Result<microcrab_session::ModelRoles, Error> {
    Box::pin(async move {
        let functional_decision = if let Some(Some(selected)) = &settings.functional_decision {
            let normalized = normalize(selected.clone());
            let resolved = super::providers::resolve(manager, owner, &normalized)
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
            match resolved.resolved.provider.protocol {
                crate::config::ProviderProtocol::Decision(decision_protocol) => {
                    let decision_cfg = resolved
                        .resolved
                        .provider
                        .decision_transport_config(decision_protocol);
                    let mut model = microcrab_session::Model::decision(decision_cfg)
                        .map_err(|error| Error::Config(error.to_string().into()))?;
                    if let Some(sink) = session_routing.dashboard_sink() {
                        let identity = model
                            .identity()
                            .expect("configured Decision transport always has a model identity")
                            .clone();
                        let route = super::dashboard::Model {
                            provider_id: normalized.provider_id.clone(),
                            model: identity.model.clone(),
                            // The Dashboard protocol field covers Generate transports only.
                            protocol: None,
                        };
                        let routed = RoutedDecision {
                            client: model.client(),
                            observation: sink.for_role().observation(route, false),
                        };
                        model = microcrab_session::Model::from_decision_client_with_identity(
                            Arc::new(routed),
                            identity,
                        )
                        .with_max_output_tokens(model.max_output_tokens());
                    }
                    Some(microcrab_session::DecisionModel::Native(model))
                }
                crate::config::ProviderProtocol::Generate(_) => resolve_generate_role(
                    manager,
                    owner,
                    session_routing,
                    &settings.functional_decision,
                    hub.clone(),
                    4_096,
                )
                .await?
                .map(microcrab_session::DecisionModel::Generate),
            }
        } else {
            None
        };
        Ok(microcrab_session::ModelRoles {
            functional_generate: resolve_generate_role(
                manager,
                owner,
                session_routing,
                &settings.functional_generate,
                hub.clone(),
                32_768,
            )
            .await?,
            delegate_generate: resolve_generate_role(
                manager,
                owner,
                session_routing,
                &settings.delegate_generate,
                hub,
                32_768,
            )
            .await?,
            functional_decision,
        })
    })
    .await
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
        let Some(selection) = default_selection(&self.config) else {
            return Ok(record);
        };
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
    let resolved = super::providers::resolve(manager, &owner, &selection).await?;
    if resolved.resolved.provider.protocol.is_decision() {
        return Err(WireError::new(
            "invalid_params",
            "Native Decision models can only be assigned to functional_decision",
        ));
    }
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
                .flags
                .faulted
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
    let mut session = super::view::session(manager, &record, manager.config.legacy_model(), status);
    super::view::project_live_session(&mut session, &managed.session).map_err(super::safe)?;
    project_route(managed, &record, &mut session);
    snapshot["session"] = session.clone();
    managed.hub.session(session);
    Ok(snapshot)
}

/// Select a validated model on a dormant session without requiring an active
/// runtime or a configured shared default provider. Returns `Ok(None)` if the
/// session is active so the caller falls through to the live `select` path.
pub(super) async fn select_dormant(
    manager: &Manager,
    owner: &str,
    id: &str,
    command: &microcrab_protocol::application::Command,
) -> Result<Option<serde_json::Value>, WireError> {
    let params: super::commands::ModelSetting = super::commands::parse(command)?;
    // Fast pre-check before resolving provider/target: avoid duplicate work on
    // active sessions and return archived/revision_conflict ahead of model errors.
    let pre_slot = manager
        .registry
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(id)
        .cloned();
    if let Some(slot) = pre_slot
        && slot.active.lock().await.is_some()
    {
        return Ok(None);
    }
    let pre_record = manager
        .directory
        .get(owner, id)
        .await
        .map_err(super::safe)?
        .ok_or_else(super::unavailable)?;
    if pre_record.archived {
        return Err(WireError::new("archived", "Session is archived"));
    }
    if pre_record.revision != params.expected_revision {
        return Err(WireError::new(
            "revision_conflict",
            "Session revision changed",
        ));
    }
    let selection = normalize(ModelSelection {
        provider_id: params.provider_id,
        model: params.model,
        variant: params.variant,
    });
    let resolved = super::providers::resolve(manager, owner, &selection).await?;
    if resolved.resolved.provider.protocol.is_decision() {
        return Err(WireError::new(
            "invalid_params",
            "Native Decision models can only be assigned to functional_decision",
        ));
    }
    let _prepared = target(manager, owner, &selection, Arc::new(Hub::new()))
        .await
        .map_err(super::safe)?;
    let _activation = manager.journal_open_gate(id).lock_owned().await;
    let slot = manager
        .registry
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(id)
        .cloned();
    if let Some(slot) = slot
        && slot.active.lock().await.is_some()
    {
        return Ok(None);
    }
    let record = manager
        .directory
        .get(owner, id)
        .await
        .map_err(super::safe)?
        .ok_or_else(super::unavailable)?;
    if record.archived {
        return Err(WireError::new("archived", "Session is archived"));
    }
    if record.revision != params.expected_revision {
        return Err(WireError::new(
            "revision_conflict",
            "Session revision changed",
        ));
    }
    let mut next = record.clone();
    next.model_selection = Some(selection);
    next.revision = params
        .expected_revision
        .checked_add(1)
        .ok_or_else(|| WireError::new("revision_conflict", "Session revision exhausted"))?;
    next.updated_at_ms = super::now().max(record.updated_at_ms);
    let saved = manager
        .directory
        .replace(owner, params.expected_revision, next)
        .await
        .map_err(super::safe)?;
    let mut result = super::view::session(manager, &saved, manager.config.legacy_model(), "idle");
    super::view::project_pending_resolution(manager, &saved, &mut result).await?;
    Ok(Some(result))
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
    let applied_roles = managed
        .applied_roles
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    value["functional_generate"] = serde_json::json!(applied_roles.functional_generate);
    value["delegate_generate"] = serde_json::json!(applied_roles.delegate_generate);
    value["functional_decision"] = serde_json::json!(applied_roles.functional_decision);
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
