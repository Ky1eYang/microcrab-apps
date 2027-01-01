//! Startup configuration owns server paths and secret-bearing provider/auth
//! settings. Durable project metadata belongs to the project registry.
//! Public capability/session projections never serialize this structure.
use crate::auth::AuthConfig;
mod jsonc;
pub(crate) mod provider;
pub(crate) mod relay;
pub(crate) mod settings;

/// Static startup diagnostics: never retain parser text, paths or secret values.
#[derive(Debug)]
pub struct ConfigError {
    pub stage: &'static str,
    pub code: &'static str,
    pub cause: String,
}
impl ConfigError {
    pub(super) fn new(stage: &'static str, code: &'static str) -> Self {
        Self {
            stage,
            code,
            cause: code.replace('_', " "),
        }
    }
    pub(super) fn with_cause(stage: &'static str, code: &'static str, cause: &str) -> Self {
        Self {
            stage,
            code,
            cause: microcrab_protocol::diagnostic::sanitize(cause, 2048),
        }
    }
    pub(super) fn io_source(stage: &'static str, source: &std::io::Error) -> Self {
        let mut error = Self::io(stage, source.kind());
        error.cause = format!(
            "{}; kind={:?}; os_error={:?}",
            microcrab_protocol::diagnostic::describe(source, 1800),
            source.kind(),
            source.raw_os_error()
        );
        error
    }
    pub(super) fn io(stage: &'static str, kind: std::io::ErrorKind) -> Self {
        Self::new(
            stage,
            match kind {
                std::io::ErrorKind::NotFound => "file_not_found",
                std::io::ErrorKind::PermissionDenied => "permission_denied",
                std::io::ErrorKind::InvalidData => "invalid_encoding",
                _ => "file_unavailable",
            },
        )
    }
}
impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}: {}", self.stage, self.code, self.cause)
    }
}
impl std::error::Error for ConfigError {}
#[cfg(test)]
mod tests;
use microcrab_generate_transport::{AuthMode, Protocol, TransportConfig};
use microcrab_session::{DecisionConfig, DecisionProtocol};
use serde::Deserialize;
use std::path::{Path, PathBuf};

/// Unified wire protocol selector covering both Generate and Native Decision transports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderProtocol {
    Generate(Protocol),
    Decision(DecisionProtocol),
}

impl ProviderProtocol {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Generate(protocol) => protocol.as_str(),
            Self::Decision(protocol) => protocol.as_str(),
        }
    }

    pub const fn as_generate(self) -> Option<Protocol> {
        match self {
            Self::Generate(protocol) => Some(protocol),
            Self::Decision(_) => None,
        }
    }

    pub const fn as_decision(self) -> Option<DecisionProtocol> {
        match self {
            Self::Generate(_) => None,
            Self::Decision(protocol) => Some(protocol),
        }
    }

    pub const fn is_decision(self) -> bool {
        matches!(self, Self::Decision(_))
    }

    pub const fn supports_reasoning_variants(self) -> bool {
        matches!(
            self,
            Self::Generate(Protocol::OpenaiCompatible | Protocol::OpenaiResponses)
        )
    }
}

impl std::fmt::Display for ProviderProtocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ProviderProtocol {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        if let Ok(decision) = raw.parse::<DecisionProtocol>() {
            Ok(Self::Decision(decision))
        } else if let Ok(generate) = raw.parse::<Protocol>() {
            Ok(Self::Generate(generate))
        } else {
            Err(format!("unsupported provider protocol {raw:?}"))
        }
    }
}

impl From<Protocol> for ProviderProtocol {
    fn from(protocol: Protocol) -> Self {
        Self::Generate(protocol)
    }
}

impl From<DecisionProtocol> for ProviderProtocol {
    fn from(protocol: DecisionProtocol) -> Self {
        Self::Decision(protocol)
    }
}

impl PartialEq<Protocol> for ProviderProtocol {
    fn eq(&self, other: &Protocol) -> bool {
        matches!(self, Self::Generate(protocol) if protocol == other)
    }
}

impl PartialEq<ProviderProtocol> for Protocol {
    fn eq(&self, other: &ProviderProtocol) -> bool {
        matches!(other, ProviderProtocol::Generate(protocol) if protocol == self)
    }
}

impl serde::Serialize for ProviderProtocol {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ProviderProtocol {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

pub const DEFAULT_CONFIG_PATH: &str = ".microcrab/config.jsonc";
pub(crate) const MIN_FRAME_BYTES: usize = 1024;

fn default_max_frame_bytes() -> usize {
    microcrab_protocol::application::MAX_FRAME_BYTES
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct PersonalLibraryConfig {
    pub max_user_bytes: u64,
    pub max_user_entries: u64,
    pub max_object_bytes: usize,
}
impl Default for PersonalLibraryConfig {
    fn default() -> Self {
        Self {
            max_user_bytes: crate::storage::domain::library::DEFAULT_MAX_USER_BYTES,
            max_user_entries: crate::storage::domain::library::DEFAULT_MAX_USER_ENTRIES,
            max_object_bytes: crate::storage::domain::library::DEFAULT_MAX_OBJECT_BYTES,
        }
    }
}
impl PersonalLibraryConfig {
    pub(crate) fn limits(self) -> crate::storage::domain::library::LibraryLimits {
        crate::storage::domain::library::LibraryLimits {
            max_user_bytes: self.max_user_bytes,
            max_user_entries: self.max_user_entries,
            max_object_bytes: self.max_object_bytes,
        }
    }
    pub(crate) fn validate(&self) -> Result<(), ConfigError> {
        if self.max_user_bytes == 0
            || self.max_user_entries == 0
            || self.max_object_bytes == 0
            || (self.max_object_bytes as u64) > self.max_user_bytes
        {
            return Err(ConfigError::new("personal_library", "invalid_quota"));
        }
        Ok(())
    }
}

#[derive(serde::Serialize)]
pub(crate) struct SpeakerEndpoints {
    pub(crate) card_url: String,
    pub(crate) rpc_url: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "listen")]
    pub listen: String,
    /// Canonical external API origin used in the Session Agent Card and owner settings.
    #[serde(default)]
    pub public_origin: Option<String>,
    /// Maximum encoded bytes in one application WebSocket frame.
    #[serde(default = "default_max_frame_bytes")]
    pub max_frame_bytes: usize,
    #[serde(default = "data_dir")]
    pub data_dir: PathBuf,
    #[serde(default)]
    pub storage: Storage,
    #[serde(default)]
    pub postgres: Option<PostgresConfig>,
    #[serde(default)]
    pub personal_library: PersonalLibraryConfig,
    #[serde(default)]
    pub relay: relay::RelayConfig,
    #[serde(default = "frontend_dir")]
    pub frontend_dir: PathBuf,
    pub auth: AuthConfig,
    #[serde(default)]
    pub provider: Option<Provider>,
    #[serde(default)]
    pub available_models: Vec<ModelChoice>,
    #[serde(default)]
    pub agent: Option<Agent>,
    /// Additional backend-owned components; selection uses exact content digests.
    #[serde(default)]
    pub agents: Vec<Agent>,
    #[serde(default = "enabled")]
    pub auto_rename: bool,
    #[serde(default = "microcrab_session::context::AutoCompactionPolicy::server_default")]
    pub auto_compaction: microcrab_session::context::AutoCompactionPolicy,
    /// Public model metadata is cached privately; network refresh never gates startup.
    #[serde(default)]
    pub model_metadata: ModelMetadataSettings,
    #[serde(default)]
    pub session_defaults: settings::SettingsOverrides,
    /// Administrator maximums for exposed Session limits. An omitted object uses the hard ceilings.
    #[serde(
        default = "settings::hard_limits",
        deserialize_with = "settings::deserialize_limit_ceilings"
    )]
    pub limit_ceilings: microcrab_session::Limits,
    #[serde(default = "max_sessions")]
    pub max_active_sessions: usize,
    /// Idle session hibernation timeout in seconds (`None` or `Some(0)` disables timer sweep).
    #[serde(default = "default_idle_session_timeout_secs")]
    pub idle_session_timeout_secs: Option<u64>,
    #[serde(default)]
    pub ssh_host_bins_dir: Option<PathBuf>,
    #[serde(skip)]
    pub startup_dir: PathBuf,
    #[serde(skip)]
    pub(crate) private_paths: Vec<PathBuf>,
    #[serde(skip)]
    pub(crate) provider_catalog: Option<std::sync::Arc<provider::ResolvedCatalog>>,
    #[serde(skip)]
    pub(crate) live_provider_catalog: Option<
        std::sync::Arc<std::sync::RwLock<Option<std::sync::Arc<provider::ResolvedCatalog>>>>,
    >,
    #[serde(skip)]
    pub(crate) live_agents: Option<std::sync::Arc<std::sync::RwLock<Vec<Agent>>>>,
    #[serde(skip)]
    pub(crate) live_limit_ceilings:
        Option<std::sync::Arc<std::sync::RwLock<microcrab_session::Limits>>>,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelMetadataSettings {
    pub enabled: bool,
    pub refresh_interval_secs: u64,
    pub request_timeout_ms: u64,
    pub max_response_bytes: usize,
}
impl Default for ModelMetadataSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            refresh_interval_secs: 6 * 60 * 60,
            request_timeout_ms: 20_000,
            max_response_bytes: 32 * 1024 * 1024,
        }
    }
}
impl ModelMetadataSettings {
    pub(crate) fn validate(&self) -> Result<(), ConfigError> {
        if !(60..=7 * 24 * 60 * 60).contains(&self.refresh_interval_secs)
            || !(100..=120_000).contains(&self.request_timeout_ms)
            || !(1024..=64 * 1024 * 1024).contains(&self.max_response_bytes)
        {
            return Err(ConfigError::new("model_metadata", "invalid_refresh_policy"));
        }
        Ok(())
    }
}
fn enabled() -> bool {
    true
}
fn listen() -> String {
    "127.0.0.1:4096".into()
}
pub(crate) fn data_dir() -> PathBuf {
    ".microcrab".into()
}
pub(crate) fn frontend_dir() -> PathBuf {
    "public".into()
}
fn max_sessions() -> usize {
    64
}
fn default_idle_session_timeout_secs() -> Option<u64> {
    Some(600)
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostgresConfig {
    pub url: String,
    #[serde(default = "default_pg_schema")]
    pub schema: String,
    #[serde(default = "default_pg_max_conns")]
    pub max_conns: usize,
}
impl std::fmt::Debug for PostgresConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostgresConfig")
            .field("url", &"<redacted>")
            .field("schema", &self.schema)
            .field("max_conns", &self.max_conns)
            .finish()
    }
}
fn default_pg_schema() -> String {
    "microcrab".into()
}
fn default_pg_max_conns() -> usize {
    8
}
impl PostgresConfig {
    pub(crate) fn resolved_url(&self) -> Result<String, ConfigError> {
        resolve_secret(&self.url)
            .map_err(|err| ConfigError::with_cause("postgres", "invalid_url", &err.to_string()))
    }
    pub(crate) fn validate(&self) -> Result<(), ConfigError> {
        if self.url.trim().is_empty() {
            return Err(ConfigError::new("postgres", "url_required"));
        }
        if self.max_conns == 0 || self.max_conns > 256 {
            return Err(ConfigError::new("postgres", "invalid_max_conns"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Default, serde::Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Storage {
    #[cfg_attr(not(feature = "storage-sqlite"), default)]
    File,
    #[cfg_attr(feature = "storage-sqlite", default)]
    Sqlite,
    Postgres,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct ModelChoice {
    pub id: String,
    pub name: String,
    pub provider_id: String,
    /// Effective wire protocol; endpoints and credentials remain private.
    #[serde(default = "provider_protocol")]
    pub protocol: ProviderProtocol,
    #[serde(default)]
    pub variants: Vec<String>,
    /// Explicit model capacity metadata, never an estimate of current occupancy.
    #[serde(
        default,
        deserialize_with = "deserialize_context_window_tokens",
        skip_serializing_if = "Option::is_none"
    )]
    pub context_window_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<std::num::NonZeroU32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_output_token_limit: Option<std::num::NonZeroU32>,
}

fn deserialize_context_window_tokens<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<std::num::NonZeroU64>::deserialize(deserializer)
        .map(|value| value.map(std::num::NonZeroU64::get))
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    #[serde(default = "provider_protocol")]
    pub protocol: ProviderProtocol,
    #[serde(default)]
    pub auth: AuthMode,
    pub endpoint: String,
    pub model: String,
    #[serde(default)]
    pub api_key: Option<String>,
    /// Resettable network inactivity window; preparation and user waits are excluded.
    #[serde(default = "timeout")]
    pub timeout_ms: u64,
    /// Optional ceiling for one final serialized outbound inference request.
    #[serde(default)]
    pub max_request_bytes: Option<u64>,
    /// Optional validated custom HTTP request headers applied before protocol/auth headers.
    #[serde(default)]
    pub headers: std::collections::BTreeMap<String, String>,
    /// Exact configured Google route/model API capability; never inferred by discovery.
    #[serde(default)]
    pub google_function_response_media: bool,
}
fn provider_protocol() -> ProviderProtocol {
    ProviderProtocol::Generate(Protocol::OpenaiCompatible)
}
fn timeout() -> u64 {
    60_000
}
impl Provider {
    pub(crate) fn validate_media_capability(&self) -> Result<(), ConfigError> {
        if self.google_function_response_media
            && self.protocol != ProviderProtocol::Generate(Protocol::Google)
        {
            return Err(ConfigError::new(
                "provider",
                "google_media_requires_google_protocol",
            ));
        }
        Ok(())
    }

    pub fn try_client_transport_config(&self) -> Result<TransportConfig, ConfigError> {
        let Some(protocol) = self.protocol.as_generate() else {
            return Err(ConfigError::with_cause(
                "provider",
                "unsupported_capability",
                "native Decision provider cannot be used as a Generate transport",
            ));
        };
        Ok(TransportConfig {
            protocol,
            auth: self.auth,
            endpoint: self.endpoint.clone(),
            model: self.model.clone(),
            api_key: self.api_key.clone(),
            timeout_ms: self.timeout_ms,
            max_request_bytes: self.max_request_bytes,
            headers: self.headers.clone(),
        })
    }

    pub fn decision_transport_config(&self, protocol: DecisionProtocol) -> DecisionConfig {
        DecisionConfig {
            auth: self.auth,
            protocol,
            endpoint: self.endpoint.clone(),
            model: self.model.clone(),
            api_key: self.api_key.clone(),
            timeout_ms: self.timeout_ms,
            max_request_bytes: self.max_request_bytes,
            headers: self.headers.clone(),
        }
    }

    pub(crate) fn validate_transport_config(&self) -> Result<(), ConfigError> {
        self.validate_media_capability()?;
        match self.protocol {
            ProviderProtocol::Generate(_) => self
                .try_client_transport_config()?
                .validate()
                .map_err(|error| {
                    ConfigError::with_cause(
                        "provider",
                        "invalid_options",
                        &error.diagnostic_reason(),
                    )
                }),
            ProviderProtocol::Decision(protocol) => self
                .decision_transport_config(protocol)
                .validate()
                .map_err(|error| {
                    ConfigError::with_cause(
                        "provider",
                        "invalid_options",
                        &microcrab_protocol::diagnostic::describe(&error, 2048),
                    )
                }),
        }
    }

    pub(crate) fn validate_transport_route(&self) -> Result<(), ConfigError> {
        self.validate_media_capability()?;
        match self.protocol {
            ProviderProtocol::Generate(_) => microcrab_generate_transport::TransportClient::new(
                self.try_client_transport_config()?,
            )
            .map(|_| ())
            .map_err(|error| {
                ConfigError::with_cause("provider", "invalid_options", &error.diagnostic_reason())
            }),
            ProviderProtocol::Decision(protocol) => {
                microcrab_session::create_decision_client(self.decision_transport_config(protocol))
                    .map(|_| ())
                    .map_err(|error| {
                        ConfigError::with_cause(
                            "provider",
                            "invalid_options",
                            &microcrab_protocol::diagnostic::describe(&error, 2048),
                        )
                    })
            }
        }
    }
}
#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    pub path: PathBuf,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    /// Retained bytes may reopen pinned sessions but are not offered for creation.
    #[serde(default)]
    pub restore_only: bool,
}

#[derive(Clone)]
pub(crate) struct ResolvedProviderSelection {
    pub provider: Provider,
    pub options: microcrab_generate_transport::OpenAiCompatibleRequestOptions,
}

impl Config {
    #[cfg(feature = "ssh")]
    pub(crate) fn effective_ssh_host_bins_dir(&self) -> PathBuf {
        self.ssh_host_bins_dir
            .clone()
            .unwrap_or_else(|| self.data_dir.join("host-bins"))
    }

    pub(crate) fn configured_agents(&self) -> Vec<Agent> {
        if let Some(live) = &self.live_agents {
            return live.read().unwrap_or_else(|e| e.into_inner()).clone();
        }
        self.agent.iter().chain(&self.agents).cloned().collect()
    }

    pub(crate) fn active_limit_ceilings(&self) -> microcrab_session::Limits {
        if let Some(live) = &self.live_limit_ceilings {
            return live.read().unwrap_or_else(|e| e.into_inner()).clone();
        }
        self.limit_ceilings.clone()
    }

    /// Startup discovery precedes binary logging. Replay its bounded safe diagnostics
    /// once the embedding application's subscriber is installed.
    pub fn log_provider_discovery_warnings(&self) {
        if let Some(catalog) = &self.provider_catalog {
            for (provider_id, error) in &catalog.warnings {
                let provider_id = microcrab_protocol::diagnostic::sanitize(provider_id, 128);
                tracing::warn!(provider_id = %provider_id, stage = error.stage,
                    code = error.code, cause = %error.cause,
                    "provider model discovery did not supply models; configured models remain available");
            }
        }
    }

    pub(crate) fn active_provider_catalog(
        &self,
    ) -> Option<std::sync::Arc<provider::ResolvedCatalog>> {
        if let Some(live) = &self.live_provider_catalog {
            return live.read().unwrap_or_else(|e| e.into_inner()).clone();
        }
        self.provider_catalog.clone()
    }

    pub fn has_shared_provider(&self) -> bool {
        self.active_provider_catalog()
            .is_some_and(|catalog| !catalog.providers.is_empty())
            || self.provider.is_some()
    }

    pub(crate) fn legacy_model(&self) -> Option<&str> {
        self.provider
            .as_ref()
            .map(|provider| provider.model.as_str())
    }

    pub(crate) fn default_provider_and_model(&self) -> Option<(String, String)> {
        if let Some(catalog) = self.active_provider_catalog() {
            if catalog.providers.is_empty() || catalog.default_provider_id.is_empty() {
                return None;
            }
            let model = catalog
                .providers
                .get(&catalog.default_provider_id)
                .map(|provider| provider.model.clone())
                .filter(|m| !m.is_empty())?;
            return Some((catalog.default_provider_id.clone(), model));
        }
        self.provider
            .as_ref()
            .map(|provider| provider.model.clone())
            .filter(|m| !m.is_empty())
            .map(|model| ("configured".to_owned(), model))
    }

    pub(crate) fn validate_configured_provider(
        &mut self,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let Some(provider) = &mut self.provider else {
            return Ok(());
        };
        if let Some(secret) = &mut provider.api_key {
            *secret = resolve_secret(secret)?;
        }
        provider.validate_media_capability()?;
        if provider.protocol.is_decision() {
            return Err(Box::new(ConfigError::with_cause(
                "provider",
                "unsupported_capability",
                "native Decision provider cannot be single default provider; configure under `providers` and assign to `functional_decision`",
            )));
        }
        if self.provider_catalog.is_none() || !provider.model.is_empty() {
            provider.validate_transport_route()?;
        }
        Ok(())
    }

    pub(crate) fn shared_providers(&self) -> Vec<(String, Provider)> {
        if let Some(catalog) = self.active_provider_catalog() {
            return catalog
                .providers
                .iter()
                .map(|(id, p)| (id.clone(), p.clone()))
                .collect();
        }
        match &self.provider {
            Some(provider) => vec![("configured".into(), provider.clone())],
            None => Vec::new(),
        }
    }
    pub(crate) fn shared_provider_route(&self, provider_id: &str, model: &str) -> Option<Provider> {
        if let Some(catalog) = self.active_provider_catalog() {
            return catalog
                .routes
                .get(&(provider_id.to_owned(), model.to_owned()))
                .cloned()
                .or_else(|| catalog.providers.get(provider_id).cloned());
        }
        (provider_id == "configured")
            .then(|| self.provider.clone())
            .flatten()
    }
    pub(crate) fn discover_provider(
        provider: Provider,
        id: &str,
    ) -> Result<Vec<ModelChoice>, ConfigError> {
        provider::discover_models(provider, id)
    }

    pub(crate) fn model_choices(&self) -> Vec<ModelChoice> {
        if let Some(catalog) = self.active_provider_catalog() {
            return catalog.models.clone();
        }
        let Some(provider) = &self.provider else {
            return Vec::new();
        };
        let metadata = self
            .available_models
            .iter()
            .find(|choice| choice.provider_id == "configured" && choice.id == provider.model);
        vec![ModelChoice {
            id: provider.model.clone(),
            name: provider.model.clone(),
            provider_id: "configured".into(),
            protocol: provider.protocol,
            variants: vec!["default".into()],
            context_window_tokens: metadata.and_then(|choice| choice.context_window_tokens),
            max_output_tokens: metadata.and_then(|choice| choice.max_output_tokens),
            provider_output_token_limit: None,
        }]
    }

    pub(crate) fn resolve_selection(
        &self,
        provider_id: &str,
        model: &str,
        variant: Option<&str>,
    ) -> Result<ResolvedProviderSelection, ConfigError> {
        let variant = variant.filter(|value| !value.is_empty() && *value != "default");
        let snapshot = self.active_provider_catalog();
        let choices = match &snapshot {
            Some(catalog) => catalog.models.clone(),
            None => self.model_choices(),
        };
        let choice = choices
            .iter()
            .find(|choice| choice.provider_id == provider_id && choice.id == model)
            .ok_or_else(|| ConfigError::new("model_selection", "model_not_found"))?;
        if variant.is_some_and(|variant| !choice.variants.iter().any(|allowed| allowed == variant))
        {
            return Err(ConfigError::new("model_selection", "unsupported_variant"));
        }
        let mut provider = match &snapshot {
            Some(catalog) => catalog
                .routes
                .get(&(provider_id.to_owned(), model.to_owned()))
                .cloned()
                .ok_or_else(|| ConfigError::new("model_selection", "model_route_not_found"))?,
            None => self
                .provider
                .clone()
                .ok_or_else(|| ConfigError::new("model_selection", "model_not_found"))?,
        };
        provider.validate_media_capability()?;
        if provider.protocol.is_decision() {
            return Err(ConfigError::with_cause(
                "model_selection",
                "unsupported_capability",
                "native Decision models can only be assigned to functional_decision",
            ));
        }
        if variant.is_some() && !provider.protocol.supports_reasoning_variants() {
            return Err(ConfigError::new("model_selection", "unsupported_variant"));
        }
        provider.model = model.into();
        let options = microcrab_generate_transport::OpenAiCompatibleRequestOptions {
            reasoning_effort: variant.map(str::to_owned),
        };
        options
            .validate()
            .map_err(|_| ConfigError::new("model_selection", "unsupported_variant"))?;
        Ok(ResolvedProviderSelection { provider, options })
    }

    /// Read `.microcrab/config.jsonc` relative to the startup directory.
    /// Malformed files fail closed.
    pub fn read_default() -> Result<Self, Box<dyn std::error::Error>> {
        let startup = std::env::current_dir()
            .map_err(|error| ConfigError::io_source("configuration", &error))?;
        Self::read_default_at(&startup)
    }
    pub fn read_default_in(work_dir: impl AsRef<Path>) -> Result<Self, Box<dyn std::error::Error>> {
        let work_dir = ensure_work_dir(work_dir.as_ref(), true)?;
        Self::read_default_at(&work_dir)
    }
    fn read_default_at(startup: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        Self::read_at(&startup.join(DEFAULT_CONFIG_PATH), startup)
    }
    pub fn read(path: impl AsRef<Path>) -> Result<Self, Box<dyn std::error::Error>> {
        let startup = std::env::current_dir()
            .map_err(|error| ConfigError::io_source("configuration", &error))?;
        Self::read_at(path.as_ref(), &startup)
    }
    pub fn read_in(
        path: impl AsRef<Path>,
        work_dir: impl AsRef<Path>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let work_dir = ensure_work_dir(work_dir.as_ref(), false)?;
        Self::read_at(path.as_ref(), &work_dir)
    }
    fn read_at(path: &Path, startup: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let path = path
            .canonicalize()
            .map_err(|error| ConfigError::io_source("configuration", &error))?;
        let text = provider::read_private(&path, "configuration")?;
        let mut value = jsonc::parse(&text)?;
        if let Some(single) = value.get_mut("provider") {
            provider::discard_retired_options(single);
        }
        if let Some(relay) = value.get_mut("relay") {
            relay::discard_retired_options(relay);
        }
        if let Some(limits) = value.get_mut("limit_ceilings") {
            settings::discard_retired_limits(limits);
        }
        if let Some(limits) = value
            .get_mut("session_defaults")
            .and_then(|defaults| defaults.get_mut("limits"))
        {
            settings::discard_retired_limits(limits);
        }
        let catalog = provider::resolve(&mut value)?;
        let mut config: Self = serde_json::from_value(value).map_err(|error| {
            ConfigError::with_cause(
                "configuration",
                "invalid_fields",
                &microcrab_protocol::diagnostic::json_reason(&error),
            )
        })?;
        config.private_paths.push(path);
        if let Some(catalog) = catalog {
            config.provider_catalog = Some(std::sync::Arc::new(catalog));
        }
        config.auth.jwt_secret = resolve_secret(&config.auth.jwt_secret)?;
        if let Some(secret) = &mut config.auth.client_secret {
            *secret = resolve_secret(secret)?;
        }
        if config.provider.is_none() && config.provider_catalog.is_none() {
            return Err(Box::new(ConfigError::with_cause(
                "configuration",
                "invalid_fields",
                "missing provider configuration",
            )));
        }
        config.validate_configured_provider()?;
        config.resolve(startup).map_err(|error| {
            ConfigError::with_cause(
                "configuration",
                "invalid_layout",
                &microcrab_protocol::diagnostic::describe(error.as_ref(), 2048),
            )
        })?;
        config.validate_storage_namespace()?;
        Ok(config)
    }
    /// A backend switch never imports, rewrites or silently hides old evidence.
    /// Metadata-only bounded traversal deliberately does not read private bodies.
    pub(crate) fn validate_storage_namespace(&self) -> Result<(), Box<dyn std::error::Error>> {
        let backend_label = match self.storage {
            Storage::Postgres => {
                let pg = self
                    .postgres
                    .as_ref()
                    .ok_or("postgres configuration is required when storage = \"postgres\"")?;
                pg.validate()?;
                "PostgreSQL"
            }
            Storage::Sqlite => "SQLite",
            Storage::File => return Ok(()),
        };
        if self
            .data_dir
            .join("directory/directory.json")
            .try_exists()?
        {
            return Err(format!("{backend_label} backend would hide an existing file directory; explicitly select storage=file or request a verified migration; source bytes are unchanged").into());
        }
        let root = self.data_dir.join("sessions");
        if !root.try_exists()? {
            return Ok(());
        }
        let mut pending = vec![(root, 0usize)];
        let mut remaining = 65536usize;
        while let Some((directory, depth)) = pending.pop() {
            if depth > 16 {
                return Err("storage namespace inspection depth exceeded; select the existing backend explicitly".into());
            }
            for entry in std::fs::read_dir(directory)? {
                let entry = entry?;
                remaining = remaining
                    .checked_sub(1)
                    .ok_or("storage namespace inspection budget exceeded")?;
                let kind = entry.file_type()?;
                if kind.is_symlink() {
                    return Err("storage namespace contains a link; explicit backend/migration inspection is required".into());
                }
                if !kind.is_dir() {
                    continue;
                }
                let session = entry.path();
                for name in [
                    "audit.jsonl",
                    "usage.jsonl",
                    "aggregate_usage.jsonl",
                    "journal",
                    "history",
                    "events.jsonl",
                    "plugin-audit.jsonl",
                    "plugin-audit",
                    "request",
                ] {
                    let exists = match std::fs::symlink_metadata(session.join(name)) {
                        Ok(_) => true,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                        Err(error) => return Err(error.into()),
                    };
                    if exists {
                        return Err(format!("{backend_label} backend found historical file audit/usage/Journal evidence; select storage=file for a file namespace or request an explicit byte-preserving migration for mixed SQLite history; no data was imported or changed").into());
                    }
                }
                let children = session.join("subsessions");
                if children.try_exists()? {
                    if std::fs::symlink_metadata(&children)?
                        .file_type()
                        .is_symlink()
                    {
                        return Err("storage child namespace is a link".into());
                    }
                    pending.push((children, depth + 1));
                }
            }
        }
        Ok(())
    }
    /// Only a configured Server URL can select the destination for speaker credentials.
    pub(crate) fn advertised_origin(&self) -> Option<String> {
        let origin = self
            .public_origin
            .clone()
            .or_else(|| self.auth.server_origin())?;
        let url = url::Url::parse(&origin).ok()?;
        let concrete = match url.host()? {
            url::Host::Ipv4(ip) => !ip.is_unspecified(),
            url::Host::Ipv6(ip) => !ip.is_unspecified(),
            url::Host::Domain(host) => !host.contains('*'),
        };
        (concrete && url.port() != Some(0) && crate::auth::is_valid_http_origin(&origin))
            .then_some(origin)
    }

    pub(crate) fn speaker_endpoints(&self, session: &str) -> Option<SpeakerEndpoints> {
        let origin = self.advertised_origin()?;
        let rpc = format!("{origin}/api/v1/a2a/sessions/{session}");
        Some(SpeakerEndpoints {
            card_url: format!("{rpc}/.well-known/agent-card.json"),
            rpc_url: rpc,
        })
    }

    pub(crate) fn validate_frame_bytes(&self) -> Result<(), ConfigError> {
        if self.max_frame_bytes < MIN_FRAME_BYTES {
            return Err(ConfigError::with_cause(
                "configuration",
                "invalid_max_frame_bytes",
                "max_frame_bytes must be at least 1024",
            ));
        }
        Ok(())
    }

    pub fn resolve(&mut self, startup: &Path) -> Result<(), Box<dyn std::error::Error>> {
        self.resolve_inner(startup, false)
    }

    #[cfg(feature = "storage-sqlite")]
    pub(crate) fn resolve_managed(
        &mut self,
        startup: &Path,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.resolve_inner(startup, true)
    }

    fn resolve_inner(
        &mut self,
        startup: &Path,
        managed: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.validate_frame_bytes()?;
        if self.public_origin.is_some() && self.advertised_origin().is_none() {
            return Err(ConfigError::with_cause(
                "configuration",
                "invalid_public_origin",
                "public_origin must be a canonical HTTP(S) origin with a concrete host and no trailing slash",
            ).into());
        }
        self.personal_library.validate()?;
        self.relay.validate()?;
        self.auto_compaction
            .validate()
            .map_err(|_| ConfigError::new("auto_compaction", "invalid_thresholds"))?;
        if self
            .available_models
            .iter()
            .any(|choice| choice.context_window_tokens == Some(0))
        {
            return Err(ConfigError::new("configuration", "invalid_context_window").into());
        }
        self.startup_dir = startup.canonicalize()?;
        let startup = self.startup_dir.clone();
        let private = startup.join(".microcrab");
        let resolved_data = if self.data_dir.is_absolute() {
            self.data_dir.clone()
        } else {
            startup.join(&self.data_dir)
        };
        let needs_default_private = {
            let mut norm = std::path::PathBuf::new();
            for c in resolved_data.components() {
                match c {
                    std::path::Component::CurDir => {}
                    std::path::Component::ParentDir => {
                        norm.pop();
                    }
                    other => norm.push(other.as_os_str()),
                }
            }
            norm.starts_with(&private)
        };
        if needs_default_private {
            std::fs::create_dir_all(&private)?;
        }
        let private = if private.exists() {
            private.canonicalize()?
        } else {
            private
        };
        if !self.private_paths.contains(&private) {
            self.private_paths.push(private);
        }
        // Reserve the retired private name without reading or migrating its data.
        let retired_private = startup.join(".micro-crab");
        if retired_private.exists() && !self.private_paths.contains(&retired_private) {
            self.private_paths.push(retired_private);
        }
        if !self.data_dir.is_absolute() {
            self.data_dir = startup.join(&self.data_dir);
        }
        if !self.data_dir.is_dir() {
            std::fs::create_dir_all(&self.data_dir)?;
        }
        self.data_dir = self.data_dir.canonicalize()?;
        if !managed {
            crate::deployment::require_declarative_root(&self.data_dir)?;
        }
        if let Some(bins_dir) = &mut self.ssh_host_bins_dir
            && !bins_dir.is_absolute()
        {
            *bins_dir = startup.join(&*bins_dir);
        }
        if !self.private_paths.contains(&self.data_dir) {
            self.private_paths.push(self.data_dir.clone());
        }
        if !self.frontend_dir.is_absolute() {
            self.frontend_dir = startup.join(&self.frontend_dir);
        }
        if !self.frontend_dir.is_dir() {
            std::fs::create_dir_all(&self.frontend_dir)?;
        }
        self.frontend_dir = self.frontend_dir.canonicalize()?;
        if self
            .private_paths
            .iter()
            .any(|private| private.starts_with(&self.frontend_dir))
            || self.frontend_dir.starts_with(&self.data_dir)
        {
            return Err("static asset directory overlaps server-private paths".into());
        }
        for agent in self.agent.iter_mut().chain(&mut self.agents) {
            if agent.path.as_os_str().is_empty() {
                return Err(ConfigError::new("agents", "component_path_required").into());
            }
            if !agent.path.is_absolute() {
                agent.path = startup.join(&agent.path);
            }
            let path = agent
                .path
                .canonicalize()
                .unwrap_or_else(|_| agent.path.clone());
            if path.starts_with(&self.frontend_dir) {
                return Err("selected component overlaps public static assets".into());
            }
        }
        if self.max_active_sessions == 0 || self.max_active_sessions > 4096 {
            return Err("invalid session capacity".into());
        }
        Ok(())
    }
}
fn ensure_work_dir(
    work_dir: &Path,
    create_default_private: bool,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    if !work_dir.is_dir() {
        std::fs::create_dir_all(work_dir)
            .map_err(|error| ConfigError::io_source("configuration", &error))?;
    }
    if create_default_private {
        let private = work_dir.join(".microcrab");
        if !private.is_dir() {
            std::fs::create_dir_all(&private)
                .map_err(|error| ConfigError::io_source("configuration", &error))?;
        }
    }
    work_dir
        .canonicalize()
        .map_err(|error| ConfigError::io_source("configuration", &error).into())
}

fn resolve_secret(value: &str) -> Result<String, Box<dyn std::error::Error>> {
    if let Some(name) = value.strip_prefix("env:") {
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err(
                ConfigError::new("secret_reference", "invalid_environment_reference").into(),
            );
        }
        return std::env::var(name).map_err(|_| {
            ConfigError::new("secret_reference", "environment_reference_absent").into()
        });
    }
    Ok(value.to_owned())
}
pub(crate) fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}
