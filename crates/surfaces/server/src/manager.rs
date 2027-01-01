//! Authenticated Session ownership. Accepted commands and activation are tracked;
//! sockets own subscriptions only. Registry/admission locks never cover async IO.
mod agent_init;
pub(crate) mod assembly;
#[cfg(test)]
pub(crate) use assembly::test_child_journals;
mod attachments;
mod audit;
mod auto_compaction;
pub(crate) mod bindings;
mod cleanup;
use cleanup::{CleanupDetail, ManagedCleanup};
mod cancellation;
mod child_input;
mod child_inspection;
mod child_permissions;
pub(crate) mod citations;
pub(crate) mod client_tools;
pub(crate) mod commands;
mod compaction;
mod conversation_flavors;
pub(crate) mod conversations;
pub(crate) mod dashboard;
mod desktop_daemon;
mod deletion;
mod detached;
pub(crate) mod direct;
mod display;
pub(crate) mod execution_history;
pub(crate) mod external_inbox;
pub(crate) mod external_speakers;
pub(crate) mod fork;
pub(crate) mod git_skills;
mod hibernation;
mod host_inspection;
#[cfg(test)]
#[path = "../tests/support/host_shell_fixture.rs"]
mod host_shell_fixture;
#[cfg(test)]
mod host_tests;
mod hub;
mod images;
mod inbox;
pub(crate) mod library;
mod model;
mod model_metadata;
#[cfg(test)]
mod model_tests;
mod naming;
mod observation;
mod permission_ask;
pub(crate) mod preferences;
mod presentation;
mod prompt_defaults;
pub(crate) mod prompt_history;
pub(crate) mod providers;
pub(crate) mod question_images;
pub(crate) mod relay_keys;
pub(crate) mod relay_runtime;
mod round_limit;
pub(crate) mod session_watch;
pub(crate) mod settings;
mod statistics;
#[cfg(test)]
mod storage_fixture;
pub(crate) mod teamwork;
#[cfg(test)]
mod tests;
#[cfg(test)]
#[expect(
    dead_code,
    reason = "Shared typed fixture also provides embedding helpers used by separate integration test targets"
)]
#[path = "../tests/support/typed_agent_fixture.rs"]
mod typed_agent_fixture;
pub(crate) mod user_agents;
mod view;
use crate::storage::domain::{Directory, SessionRecord};
use crate::{
    auth::Principal,
    config::{Config, Storage},
};
#[cfg(test)]
pub(crate) use hub::Hub;
pub use hub::{
    Notification, ResyncReason, SessionRuntimeEvent, Subscription, SubscriptionReceiver,
};
pub(crate) use hub::{Reception, preview_delta_field, publication};
use microcrab_creator::{Children, UsageLedger, audit::NativeAuditor};
use microcrab_host_api::Host;
use microcrab_protocol::application::{Command, WireError};
use microcrab_session::{Error, Session};
use microcrab_storage::CreatorJournal;
pub use model::image_hosting::{PreparedImageHostingRoute, ProviderImageHosting};
use serde_json::Value;
use std::{
    collections::HashMap,
    future::Future,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};
use tokio::{
    sync::{Mutex as AsyncMutex, Semaphore, oneshot},
    task::JoinSet,
};

#[derive(Clone, Debug, Default)]
pub(in crate::manager) struct DialogueLiveness {
    pub(in crate::manager) sse_count: usize,
    pub(in crate::manager) internal_subscribers: usize,
    pub(in crate::manager) disconnected_at: Option<std::time::Instant>,
    pub(in crate::manager) closed: bool,
}

struct ExternalMessagingState {
    speaker_gates: Mutex<HashMap<String, std::sync::Weak<AsyncMutex<()>>>>,
    markers: Mutex<HashMap<(String, String), std::sync::Weak<()>>>,
    quarantine: Mutex<std::collections::HashSet<String>>,
    dialogue_liveness: Mutex<HashMap<(String, String), DialogueLiveness>>,
    dialogue_grace: std::time::Duration,
}
struct AdmissionPermits {
    library: Arc<Semaphore>,
    citation: Arc<Semaphore>,
    external_reply: Arc<Semaphore>,
    external_reply_stop: tokio_util::sync::CancellationToken,
    session: Arc<Semaphore>,
    control: Arc<Semaphore>,
}
struct ShutdownState {
    closed: AtomicBool,
    hibernation_stop: tokio_util::sync::CancellationToken,
    hibernation_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    tasks: Mutex<JoinSet<()>>,
    gate: AsyncMutex<()>,
    result: Mutex<Option<Result<(), String>>>,
}
struct NamingState {
    task: AsyncMutex<Option<naming::Task>>,
    auto: AtomicBool,
    guest_rename_active: AtomicBool,
    admission: Arc<naming::Admission>,
    token: tokio_util::sync::CancellationToken,
}
struct ManagedFlags {
    closing: AtomicBool,
    close_token: tokio_util::sync::CancellationToken,
    faulted: AtomicBool,
    suspended: AtomicBool,
}

pub(crate) async fn open_app_storage(
    config: &Config,
) -> Result<crate::storage::app::AppStorage, Error> {
    open_app_storage_with_binding(config, None).await
}

pub(crate) async fn open_app_storage_with_binding(
    config: &Config,
    expected_binding: Option<&crate::storage::binding::TargetReceipt>,
) -> Result<crate::storage::app::AppStorage, Error> {
    let namespace = config.data_dir.to_string_lossy().into_owned();
    let frame_cap = config.max_frame_bytes;
    let res = match config.storage {
        Storage::File => {
            #[cfg(feature = "storage-file")]
            {
                let root = config.data_dir.join("storage");
                match expected_binding {
                    Some(binding) => crate::storage::app::AppStorage::open_file_managed(
                        root, namespace, frame_cap, binding,
                    ),
                    None => crate::storage::app::AppStorage::open_file(root, namespace, frame_cap),
                }
            }
            #[cfg(not(feature = "storage-file"))]
            {
                let _ = expected_binding;
                return Err(Error::config("File storage support is not compiled"));
            }
        }
        Storage::Sqlite => {
            #[cfg(feature = "storage-sqlite")]
            {
                let path = config.data_dir.join("storage.sqlite");
                match expected_binding {
                    Some(binding) => crate::storage::app::AppStorage::open_sqlite_managed(
                        path, namespace, frame_cap, binding,
                    ),
                    None => {
                        crate::storage::app::AppStorage::open_sqlite(path, namespace, frame_cap)
                    }
                }
            }
            #[cfg(not(feature = "storage-sqlite"))]
            {
                let _ = expected_binding;
                return Err(Error::config("SQLite support is not compiled"));
            }
        }
        Storage::Postgres => {
            #[cfg(feature = "storage-postgres")]
            {
                let pg = config.postgres.as_ref().ok_or_else(|| {
                    Error::config("postgres configuration is required when storage = \"postgres\"")
                })?;
                pg.validate().map_err(|e| {
                    Error::config_with_private("Invalid postgres configuration", e.to_string())
                })?;
                let url = pg.resolved_url().map_err(|e| {
                    Error::config_with_private("Invalid postgres URL", e.to_string())
                })?;
                let options = crate::storage::app::PostgresOpenOptions {
                    url,
                    schema: pg.schema.clone(),
                    namespace,
                    frame_cap,
                    max_conns: pg.max_conns,
                    read_only: false,
                };
                match expected_binding {
                    Some(binding) => {
                        crate::storage::app::AppStorage::open_postgres_managed(options, binding)
                            .await
                    }
                    None => crate::storage::app::AppStorage::open_postgres(options).await,
                }
            }
            #[cfg(not(feature = "storage-postgres"))]
            {
                return Err(Error::config("PostgreSQL support is not compiled"));
            }
        }
    };
    res.map_err(crate::storage::orchestrator::map_store_error)
}

pub struct Manager {
    pub(crate) config: Config,
    model_metadata: Arc<model_metadata::ModelMetadata>,
    pub(crate) dashboard: dashboard::Dashboard,
    pub(crate) relay_keys: relay_keys::RelayKeys,
    pub(crate) relay_runtime: relay_runtime::RelayRuntime,
    pub(crate) projects: crate::project::ProjectRegistry,
    host: Arc<dyn Host>,
    embedded: bool,
    pub(crate) storage: crate::storage::app::AppStorage,
    pins: crate::storage::orchestrator::execution::AppExecutionPins,
    conversation_flavors: Arc<conversation_flavors::Flavors>,
    routes: AsyncMutex<HashMap<String, bindings::Route<bindings::ProjectCarrier>>>,
    project_host_changes: tokio::sync::broadcast::Sender<String>,
    direct_hosts: direct::Hosts,
    conversation_routes: AsyncMutex<HashMap<String, bindings::Route>>,
    // Serialize canonical identity lookup, immutable pin publication and metadata finalization.
    identity_gate: AsyncMutex<()>,
    external_messaging: ExternalMessagingState,
    deployment: Mutex<Option<crate::deployment::DeploymentGuard>>,
    next_route: AtomicU64,
    directory: Arc<dyn Directory>,
    pub(crate) configuration: Arc<dyn crate::storage::domain::configuration::Configuration>,
    registry: Mutex<HashMap<String, Arc<Slot>>>,
    resolution_cleanup: Mutex<HashMap<(String, String), Arc<assembly::resolution::PendingCleanup>>>,
    journal_open_gates: Mutex<HashMap<String, std::sync::Weak<AsyncMutex<()>>>>,
    read_hubs: Mutex<HashMap<String, std::sync::Weak<hub::Hub>>>,
    /// Runtime-only child selection authority, isolated by owner/root/actual child.
    #[expect(
        clippy::type_complexity,
        reason = "The single child Journal registry retains exact owner, root and child identity"
    )]
    child_journals:
        Arc<Mutex<HashMap<(String, String, String), microcrab_storage::CreatorJournal>>>,
    /// Dormant journal projections keyed by exact manifest bytes (bounded LRU).
    dormant_views: Mutex<std::collections::VecDeque<Arc<detached::Dormant>>>,
    display_windows: Arc<display::window::Cache>,
    /// Owner-level `sessions.changed` publication.
    session_watch: session_watch::SessionWatch,
    client_tool_owners:
        Mutex<HashMap<String, Arc<tokio::sync::OnceCell<Arc<client_tools::ClientTools>>>>>,
    instance: String,
    self_ref: std::sync::Weak<Manager>,
    client_override: Option<Arc<dyn microcrab_session::Client>>,
    pub(crate) personal_library: Arc<dyn crate::storage::domain::library::PersonalLibrary>,
    pub(crate) teamworks: Arc<dyn crate::storage::domain::TeamworkStore>,
    pub(in crate::manager) teamwork_broker: teamwork::BrokerState,
    pub(in crate::manager) user_agents: user_agents::UserAgentsState,
    pub(crate) git_skills: git_skills::GitSkillsService,
    caller_vault_keys: Mutex<HashMap<(String, String), ZeroizingVaultKey>>,
    pending_create_vault_keys: Mutex<HashMap<(String, String), (usize, ZeroizingVaultKey)>>,
    permits: AdmissionPermits,
    shutdown: ShutdownState,
}

const MAX_CALLER_VAULT_KEYS: usize = 4096;
pub(in crate::manager) const INVALID_VAULT_KEY_HEX: &str =
    "key_hex must be 64 non-zero hex characters";

/// Ephemeral 32-byte composite KEK kept only in memory and zeroized on drop.
struct ZeroizingVaultKey([u8; 32]);

impl Drop for ZeroizingVaultKey {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            *byte = 0;
        }
        std::hint::black_box(&mut self.0);
        std::sync::atomic::compiler_fence(Ordering::SeqCst);
    }
}

/// RAII guard releasing a staged `session.create` caller vault key on drop.
/// Holds no lock guard so async HTTP futures remain `Send`.
pub(crate) struct StagedCreateVaultKey<'a> {
    manager: &'a Manager,
    owner: &'a str,
    request_id: &'a str,
}

impl Drop for StagedCreateVaultKey<'_> {
    fn drop(&mut self) {
        let mut map = self
            .manager
            .pending_create_vault_keys
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let map_key = (self.owner.to_owned(), self.request_id.to_owned());
        if let Some((refs, _)) = map.get_mut(&map_key)
            && *refs > 1
        {
            *refs -= 1;
            return;
        }
        map.remove(&map_key);
    }
}

/// Decode a strict 64-character ASCII hexadecimal non-zero 256-bit caller vault key.
/// Never echoes the raw string in error messages.
pub(crate) fn decode_vault_key_hex(raw: &str) -> Result<[u8; 32], &'static str> {
    let bytes = raw.as_bytes();
    if bytes.len() != 64 {
        return Err(INVALID_VAULT_KEY_HEX);
    }
    let hex_val = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let mut out = [0u8; 32];
    let mut nonzero = false;
    for (idx, chunk) in bytes.chunks_exact(2).enumerate() {
        let hi = hex_val(chunk[0]).ok_or(INVALID_VAULT_KEY_HEX)?;
        let lo = hex_val(chunk[1]).ok_or(INVALID_VAULT_KEY_HEX)?;
        let val = (hi << 4) | lo;
        nonzero |= val != 0;
        out[idx] = val;
    }
    if !nonzero {
        return Err(INVALID_VAULT_KEY_HEX);
    }
    Ok(out)
}
struct Slot {
    project_id: Option<String>,
    session_id: String,
    active: AsyncMutex<Option<Arc<Managed>>>,
    pending_suspension: Mutex<Option<microcrab_session::InterruptReason>>,
    initializing: AtomicBool,
    initialization_deferred: AtomicBool,
    last_activity_ms: AtomicU64,
    pending_attaches: AtomicUsize,
}
impl Slot {
    fn touch(&self) {
        self.last_activity_ms.store(now(), Ordering::Release);
    }
    fn idle_ms(&self, current_ms: u64) -> u64 {
        current_ms.saturating_sub(self.last_activity_ms.load(Ordering::Acquire))
    }
    /// Caller holds `active`. Consume route loss once, including before a runtime
    /// exists; event publication and admission errors stay with the caller.
    fn take_pending_suspension(&self, active: Option<&Managed>) -> bool {
        let Some(reason) = self
            .pending_suspension
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        else {
            return false;
        };
        if let Some(managed) = active {
            let had_active_turn =
                managed.hub.operation().is_some() || managed.session.inbox_snapshot().active;
            let diagnostic = cancellation::wire(Some(&reason));
            let detail = diagnostic
                .details
                .as_ref()
                .expect("cancellation projection has details");
            tracing::info!(event="session.suspended_interrupt", project_id=self.project_id.as_deref(),
                session_id=%self.session_id, cause_code=detail["cancel_reason"].as_str(),
                host_detach_code=detail["host_detach_code"].as_str(), had_active_turn);
            managed.flags.suspended.store(true, Ordering::Release);
            managed.session.interrupt_with_reason(reason);
        }
        true
    }
}
struct Managed {
    host_flavor: Option<conversation_flavors::HostFlavor>,
    session: Session,
    slot: std::sync::Weak<Slot>,
    routing: model::Routing,
    applied_roles: std::sync::Mutex<model::AppliedRoles>,
    journal: CreatorJournal,
    host: Arc<dyn Host>,
    children: Children,
    auditor: Arc<NativeAuditor>,
    client_tools: Arc<client_tools::ClientTools>,
    permission_ask: Arc<permission_ask::PermissionAsk>,
    presentations: Arc<presentation::Presentations>,
    round_limit: Arc<round_limit::RoundLimit>,
    ledger: UsageLedger,
    aggregate: UsageLedger,
    statistics: statistics::Statistics,
    statistics_events: AsyncMutex<Option<tokio::task::JoinHandle<()>>>,
    record: AsyncMutex<SessionRecord>,
    commands: AsyncMutex<()>,
    worker: AsyncMutex<Option<tokio::task::JoinHandle<()>>>,
    child_drivers: AsyncMutex<JoinSet<Result<(), WireError>>>,
    child_factory: Arc<microcrab_creator::delegate::NativeChildFactory>,
    live_child_controllers: Arc<
        Mutex<HashMap<String, std::sync::Weak<microcrab_session::policy::PermissionController>>>,
    >,
    tool_task_events: AsyncMutex<Option<tokio::task::JoinHandle<()>>>,
    naming: NamingState,
    hub: Arc<hub::Hub>,
    flags: ManagedFlags,
    component: Option<String>,
    /// Resolved only from this assembly's exact component and fixed Agent.
    default_mode: Result<Option<String>, String>,
    cleanup: AsyncMutex<Option<ManagedCleanup>>,
}
impl Manager {
    #[cfg(not(test))]
    pub(crate) fn start_model_metadata(&self) {
        self.model_metadata.start();
    }

    pub(crate) fn stage_create_vault_key<'a>(
        &'a self,
        owner: &'a str,
        request_id: &'a str,
        key: [u8; 32],
    ) -> StagedCreateVaultKey<'a> {
        let mut map = self
            .pending_create_vault_keys
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let map_key = (owner.to_owned(), request_id.to_owned());
        if let Some((refs, _)) = map.get_mut(&map_key) {
            *refs = refs.saturating_add(1);
        } else {
            if map.len() >= MAX_CALLER_VAULT_KEYS
                && let Some(evict) = map.keys().next().cloned()
            {
                map.remove(&evict);
            }
            map.insert(map_key, (1, ZeroizingVaultKey(key)));
        }
        StagedCreateVaultKey {
            manager: self,
            owner,
            request_id,
        }
    }

    pub(in crate::manager) fn promote_create_vault_key(
        &self,
        owner: &str,
        request_id: &str,
        session_id: &str,
    ) {
        let key = self
            .pending_create_vault_keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(owner.to_owned(), request_id.to_owned()))
            .map(|(_, entry)| entry.0);
        if let Some(key) = key {
            self.store_caller_vault_key(owner, session_id, key, true);
        }
    }

    fn store_caller_vault_key(
        &self,
        owner: &str,
        session_id: &str,
        key: [u8; 32],
        overwrite: bool,
    ) {
        let mut map = self
            .caller_vault_keys
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let map_key = (owner.to_owned(), session_id.to_owned());
        let exists = map.contains_key(&map_key);
        if exists && !overwrite {
            return;
        }
        if !exists
            && map.len() >= MAX_CALLER_VAULT_KEYS
            && let Some(evict) = map.keys().next().cloned()
        {
            map.remove(&evict);
        }
        map.insert(map_key, ZeroizingVaultKey(key));
    }

    pub(in crate::manager) fn lookup_caller_vault_key(
        &self,
        owner: &str,
        session_id: &str,
    ) -> Option<[u8; 32]> {
        self.caller_vault_keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(owner.to_owned(), session_id.to_owned()))
            .map(|entry| entry.0)
    }

    pub(in crate::manager) fn purge_caller_vault_key(&self, owner: &str, session_id: &str) {
        self.caller_vault_keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(owner.to_owned(), session_id.to_owned()));
    }

    pub(in crate::manager) fn purge_caller_vault_key_by_session(&self, session_id: &str) {
        self.caller_vault_keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(_, sid), _| sid != session_id);
    }

    /// Opportunistically bind a header-supplied caller composite key after verifying ownership.
    /// Never overwrites an already-stored key or silently re-keys an already-unlocked session.
    pub(crate) async fn opportunistic_header_vault_key(
        &self,
        principal: &Principal,
        session_id: &str,
        key: [u8; 32],
    ) {
        if self
            .visible_record(&principal.owner, session_id)
            .await
            .is_err()
        {
            return;
        }
        let slot = self
            .registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned();
        if let Some(slot) = slot
            && let Some(managed) = slot.active.lock().await.clone()
        {
            let current = managed.session.vault_unlock_status();
            if !matches!(
                current,
                microcrab_session::VaultUnlockStatus::AwaitingCallerKey
                    | microcrab_session::VaultUnlockStatus::CallerKeyMismatch
            ) {
                return;
            }
            match managed.session.provide_caller_vault_key(key) {
                Ok(microcrab_session::VaultUnlockStatus::Unlocked) => {
                    self.store_caller_vault_key(&principal.owner, session_id, key, true);
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::debug!(
                        session_id = %session_id,
                        reason = %error.diagnostic_reason(),
                        "Opportunistic vault key update skipped"
                    );
                }
            }
            return;
        }
        // Dormant session: stage only if absent so a second device cannot overwrite an existing key.
        self.store_caller_vault_key(&principal.owner, session_id, key, false);
    }

    /// Explicitly install and verify a caller composite key against the target session's
    /// `VaultCipherBox`, activating a dormant session so the returned status is authoritative.
    /// Refuses silent re-keying of an already-unlocked session under a different caller key.
    pub(in crate::manager) async fn unlock_session_vault(
        &self,
        owner: &str,
        record: SessionRecord,
        key: [u8; 32],
    ) -> Result<
        (
            microcrab_session::VaultUnlockStatus,
            Option<String>,
            Vec<microcrab_session::PublicVaultSurrogate>,
        ),
        WireError,
    > {
        let session_id = record.id.clone();
        let managed = self.activate_delivery(record).await?;
        let current = managed.session.vault_unlock_status();
        let snapshot = |status| {
            Ok((
                status,
                managed.session.sealed_vault(),
                managed.session.public_vault_surrogates(),
            ))
        };
        if current == microcrab_session::VaultUnlockStatus::ScopeOrIntegrityMismatch {
            return snapshot(current);
        }
        if current == microcrab_session::VaultUnlockStatus::Unlocked
            && let Some(existing) = self.lookup_caller_vault_key(owner, &session_id)
        {
            return snapshot(if existing == key {
                microcrab_session::VaultUnlockStatus::Unlocked
            } else {
                microcrab_session::VaultUnlockStatus::CallerKeyMismatch
            });
        }
        let status = managed
            .session
            .provide_caller_vault_key(key)
            .map_err(safe)?;
        match status {
            microcrab_session::VaultUnlockStatus::Unlocked => {
                self.store_caller_vault_key(owner, &session_id, key, true);
            }
            microcrab_session::VaultUnlockStatus::CallerKeyMismatch
            | microcrab_session::VaultUnlockStatus::ScopeOrIntegrityMismatch => {
                if self.lookup_caller_vault_key(owner, &session_id) == Some(key) {
                    self.purge_caller_vault_key(owner, &session_id);
                }
            }
            _ => {}
        }
        snapshot(status)
    }
    async fn client_tools(
        &self,
        session_id: &str,
    ) -> Result<Arc<client_tools::ClientTools>, Error> {
        let cell = {
            let mut owners = self
                .client_tool_owners
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            owners
                .entry(session_id.to_owned())
                .or_insert_with(|| Arc::new(tokio::sync::OnceCell::new()))
                .clone()
        };
        let storage = self.storage.clone();
        cell.get_or_try_init(|| async move {
            let owner = storage
                .backend()
                .session_owner_global(session_id)
                .await
                .map_err(crate::storage::orchestrator::map_store_error)?
                .unwrap_or_else(|| "owner".into());
            client_tools::ClientTools::open_with_storage(storage, owner, session_id).await
        })
        .await
        .cloned()
    }

    pub(crate) async fn client_tool_command(
        &self,
        principal: &Principal,
        socket_id: &str,
        command: &Command,
    ) -> Result<Value, WireError> {
        let id = command.session_id.as_deref().ok_or_else(unavailable)?;
        let _record = self.record(&principal.owner, id).await?;
        let tools = self.client_tools(id).await.map_err(safe)?;
        match command.method.as_str() {
            "client_tools.decision" => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Request {
                    kind: String,
                    request_id: String,
                }
                let params = commands::parse::<Request>(command)?;
                if !matches!(params.kind.as_str(), "permission" | "round_limit")
                    || params.request_id.len() > 128
                {
                    return Err(WireError::new(
                        "invalid_params",
                        "Invalid interaction receipt identity",
                    ));
                }
                tools
                    .with_participant(socket_id, |participant| {
                        if !participant {
                            return Err(WireError::new(
                                "permission_denied",
                                "Bound owner participant required",
                            ));
                        }
                        tools
                            .decision(&params.kind, &params.request_id)
                            .ok_or_else(|| {
                                WireError::new("not_found", "Interaction outcome not retained")
                            })
                    })
                    .await
            }
            "client_tools.arguments" => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Request {
                    invocation_id: String,
                    lease_id: String,
                }
                let params = commands::parse::<Request>(command)?;
                let arguments = tools
                    .private_arguments(socket_id, &params.invocation_id, &params.lease_id)
                    .await
                    .map_err(safe)?;
                Ok(serde_json::json!({"invocation_id":params.invocation_id,"arguments":arguments}))
            }
            "client_tools.secret" => {
                let params = commands::parse::<client_tools::SecretRequest>(command)?;
                serde_json::to_value(tools.secret(socket_id, params).await.map_err(safe)?)
                    .map_err(|_| unavailable())
            }
            "client_tools.secret_operation" => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Request {
                    operation_id: String,
                }
                let params = commands::parse::<Request>(command)?;
                tools
                    .secret_operation(socket_id, &params.operation_id)
                    .await
                    .map_err(safe)
            }
            commands::CLIENT_TOOLS_BIND => {
                let params = commands::parse::<client_tools::BindRequest>(command)?;
                serde_json::to_value(tools.bind(socket_id, &params).await.map_err(safe)?)
                    .map_err(|_| unavailable())
            }
            commands::CLIENT_TOOLS_RESULT => {
                let params = commands::parse::<client_tools::ResultRequest>(command)?;
                serde_json::to_value(tools.result(socket_id, &params).await.map_err(safe)?)
                    .map_err(|_| unavailable())
            }
            commands::CLIENT_TOOLS_OUTPUT => {
                let params = commands::parse::<client_tools::OutputRequest>(command)?;
                serde_json::to_value(tools.output(socket_id, &params).await.map_err(safe)?)
                    .map_err(|_| unavailable())
            }
            commands::CLIENT_TOOLS_PREPARE => {
                let params = commands::parse::<client_tools::PrepareRequest>(command)?;
                serde_json::to_value(tools.prepare(socket_id, &params).await.map_err(safe)?)
                    .map_err(|_| unavailable())
            }
            commands::CLIENT_TOOLS_UNBIND => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Unbind {
                    lease_id: String,
                }
                let params = commands::parse::<Unbind>(command)?;
                let detached = tools
                    .unbind(socket_id, &params.lease_id)
                    .await
                    .map_err(safe)?;
                Ok(serde_json::json!({"detached":detached}))
            }
            _ => Err(unavailable()),
        }
    }

    pub(crate) async fn detach_client_tools(&self, socket_id: &str) {
        let cells: Vec<_> = self
            .client_tool_owners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for cell in cells {
            if let Some(tools) = cell.get()
                && let Err(error) = tools.detach(socket_id).await
            {
                tracing::warn!(error_code = %safe(error).code, "Client tool detach failed");
            }
        }
    }

    pub async fn new(config: Config) -> Result<Arc<Self>, Error> {
        let deployment = crate::deployment::DeploymentGuard::acquire_ownership(&config.data_dir)?;
        Self::initialize(
            config,
            Arc::new(crate::noop::NoopHost),
            None,
            false,
            Some(deployment),
        )
        .await
    }
    /// Reuse one caller-owned execution backend for catalog, main and child
    /// sessions, including restoration. The data directory is exclusively owned.
    pub async fn with_host(config: Config, host: Arc<dyn Host>) -> Result<Arc<Self>, Error> {
        let deployment = crate::deployment::DeploymentGuard::acquire_ownership(&config.data_dir)?;
        Self::initialize(config, host, None, true, Some(deployment)).await
    }
    pub(crate) async fn for_application(
        config: Config,
        host: Option<Arc<dyn Host>>,
        deployment: crate::deployment::DeploymentGuard,
    ) -> Result<Arc<Self>, Error> {
        let embedded = host.is_some();
        let host = host.unwrap_or_else(|| Arc::new(crate::noop::NoopHost));
        Self::initialize(config, host, None, embedded, Some(deployment)).await
    }
    #[cfg(feature = "storage-sqlite")]
    pub(crate) async fn for_managed_application(
        config: Config,
        host: Option<Arc<dyn Host>>,
        expected_binding: crate::storage::binding::TargetReceipt,
    ) -> Result<Arc<Self>, Error> {
        let embedded = host.is_some();
        let host = host.unwrap_or_else(|| Arc::new(crate::noop::NoopHost));
        config.validate_storage_namespace().map_err(|error| {
            Error::config_with_private("Server storage namespace is invalid", error.to_string())
        })?;
        let storage = open_app_storage_with_binding(&config, Some(&expected_binding)).await?;
        let directory: Arc<dyn Directory> = Arc::new(
            crate::storage::orchestrator::directory::AppDirectory::new(storage.clone()),
        );
        Self::initialize_storage(config, host, None, embedded, storage, directory, None).await
    }
    #[cfg(test)]
    pub(crate) async fn with_client(
        config: Config,
        client: Arc<dyn microcrab_session::Client>,
    ) -> Result<Arc<Self>, Error> {
        let host = crate::host::startup_local_host(&config)?;
        Self::initialize_test(config, host, Some(client), true).await
    }
    #[cfg(test)]
    pub(crate) async fn with_test_storage(
        config: Config,
        client: Arc<dyn microcrab_session::Client>,
        storage: crate::storage::app::AppStorage,
    ) -> Result<Arc<Self>, Error> {
        let host = crate::host::startup_local_host(&config)?;
        let deployment = crate::deployment::DeploymentGuard::acquire_ownership(&config.data_dir)?;
        let directory = Arc::new(crate::storage::orchestrator::directory::AppDirectory::new(
            storage.clone(),
        ));
        Self::initialize_storage(
            config,
            host,
            Some(client),
            true,
            storage,
            directory,
            Some(deployment),
        )
        .await
    }
    #[cfg(test)]
    async fn initialize_test(
        config: Config,
        host: Arc<dyn Host>,
        client: Option<Arc<dyn microcrab_session::Client>>,
        embedded: bool,
    ) -> Result<Arc<Self>, Error> {
        let deployment = crate::deployment::DeploymentGuard::acquire_ownership(&config.data_dir)?;
        Self::initialize(config, host, client, embedded, Some(deployment)).await
    }
    async fn initialize(
        config: Config,
        host: Arc<dyn Host>,
        client_override: Option<Arc<dyn microcrab_session::Client>>,
        embedded: bool,
        deployment: Option<crate::deployment::DeploymentGuard>,
    ) -> Result<Arc<Self>, Error> {
        config.validate_storage_namespace().map_err(|error| {
            Error::config_with_private("Server storage namespace is invalid", error.to_string())
        })?;
        let storage = open_app_storage(&config).await?;
        let directory: Arc<dyn Directory> = Arc::new(
            crate::storage::orchestrator::directory::AppDirectory::new(storage.clone()),
        );
        Self::initialize_storage(
            config,
            host,
            client_override,
            embedded,
            storage,
            directory,
            deployment,
        )
        .await
    }
    async fn initialize_storage(
        config: Config,
        host: Arc<dyn Host>,
        client_override: Option<Arc<dyn microcrab_session::Client>>,
        embedded: bool,
        storage: crate::storage::app::AppStorage,
        directory: Arc<dyn Directory>,
        deployment: Option<crate::deployment::DeploymentGuard>,
    ) -> Result<Arc<Self>, Error> {
        let configuration: Arc<dyn crate::storage::domain::configuration::Configuration> = Arc::new(
            crate::storage::orchestrator::configuration::AppConfiguration::new(storage.clone()),
        );
        let personal_library: Arc<dyn crate::storage::domain::library::PersonalLibrary> = Arc::new(
            crate::storage::orchestrator::library::AppPersonalLibrary::new(storage.clone()),
        );
        let teamworks: Arc<dyn crate::storage::domain::TeamworkStore> = Arc::new(
            crate::storage::orchestrator::teamwork::AppTeamworkStore::new(storage.clone()),
        );
        config
            .session_defaults
            .validate(&config.active_limit_ceilings())
            .map_err(|e| Error::Config(e.into()))?;
        let unowned = directory.unavailable_unowned_count().await?;
        if unowned != 0 {
            tracing::warn!(
                unavailable_records = unowned,
                "Directory contains unavailable records without valid owner attribution; original bytes retained"
            );
        }
        // Explicit embeddings report a guest execution failure when no candidate loads.
        // Native discovery runs against the selected Host at admission.
        if embedded
            && let Err(error) = assembly::component_catalog(&config, host.clone(), false)
                .await
                .and_then(assembly::CatalogOutcome::discovered)
        {
            let _ = directory.close().await;
            return Err(error);
        }
        let pins = crate::storage::orchestrator::execution::AppExecutionPins::new(storage.clone());
        let conversation_flavors =
            Arc::new(conversation_flavors::Flavors::open_with_pins(&config.data_dir, &pins).await?);
        let projects = crate::project::ProjectRegistry::new(&config.data_dir)?;
        let model_metadata = model_metadata::ModelMetadata::open(&config).await?;
        let dashboard = dashboard::Dashboard::open_with_storage(storage.clone()).await?;
        let relay_keys = relay_keys::RelayKeys::open_with_storage(storage.clone());
        let relay_runtime = relay_runtime::RelayRuntime::new(&config.relay);
        let session_watch = session_watch::SessionWatch::new();
        let directory: Arc<dyn Directory> = Arc::new(session_watch::WatchedDirectory {
            inner: directory,
            dirty: session_watch.dirty(),
        });
        let manager = Arc::new_cyclic(|weak| Self {
            config,
            model_metadata,
            dashboard,
            relay_keys,
            relay_runtime,
            projects,
            host,
            embedded,
            storage,
            pins,
            conversation_flavors,
            routes: AsyncMutex::new(HashMap::new()),
            project_host_changes: tokio::sync::broadcast::channel(128).0,
            direct_hosts: direct::Hosts::default(),
            conversation_routes: AsyncMutex::new(HashMap::new()),
            identity_gate: AsyncMutex::new(()),
            external_messaging: ExternalMessagingState {
                speaker_gates: Mutex::new(HashMap::new()),
                markers: Mutex::new(HashMap::new()),
                quarantine: Mutex::new(std::collections::HashSet::new()),
                dialogue_liveness: Mutex::new(HashMap::new()),
                dialogue_grace: std::time::Duration::from_secs(30),
            },
            deployment: Mutex::new(deployment),
            next_route: AtomicU64::new(1),
            directory,
            configuration,
            registry: Mutex::new(HashMap::new()),
            resolution_cleanup: Mutex::new(HashMap::new()),
            journal_open_gates: Mutex::new(HashMap::new()),
            read_hubs: Mutex::new(HashMap::new()),
            child_journals: Arc::new(Mutex::new(HashMap::new())),
            dormant_views: Mutex::new(std::collections::VecDeque::new()),
            display_windows: Arc::default(),
            session_watch,
            client_tool_owners: Mutex::new(HashMap::new()),
            instance: uuid::Uuid::new_v4().to_string(),
            self_ref: weak.clone(),
            client_override,
            personal_library,
            teamworks,
            teamwork_broker: teamwork::BrokerState::default(),
            user_agents: user_agents::UserAgentsState::default(),
            git_skills: git_skills::GitSkillsService::new(),
            caller_vault_keys: Mutex::new(HashMap::new()),
            pending_create_vault_keys: Mutex::new(HashMap::new()),
            permits: AdmissionPermits {
                library: Arc::new(Semaphore::new(4)),
                citation: Arc::new(Semaphore::new(4)),
                external_reply: Arc::new(Semaphore::new(32)),
                external_reply_stop: tokio_util::sync::CancellationToken::new(),
                session: Arc::new(Semaphore::new(128)),
                control: Arc::new(Semaphore::new(16)),
            },
            shutdown: ShutdownState {
                closed: AtomicBool::new(false),
                hibernation_stop: tokio_util::sync::CancellationToken::new(),
                hibernation_task: Mutex::new(None),
                tasks: Mutex::new(JoinSet::new()),
                gate: AsyncMutex::new(()),
                result: Mutex::new(None),
            },
        });
        manager.session_watch.start(Arc::downgrade(&manager));
        manager.start_idle_hibernation_sweeper();
        deletion::resume_pending_cleanup(&manager)
            .await
            .map_err(|error| {
                Error::config_with_private(
                    "Pending Session deletion recovery failed; inspect durable cleanup receipts",
                    format!(
                        "Deletion recovery failed ({}): {}",
                        error.code, error.message
                    ),
                )
            })?;
        Ok(manager)
    }
    /// Open/inspect/activate/archive transitions share this admission gate. Its weak
    /// index is pruned on lookup, so dormant history does not consume active or
    /// observation capacity. Lock order is journal gate, then Slot.active.
    fn journal_open_gate(&self, id: &str) -> Arc<AsyncMutex<()>> {
        let mut gates = self
            .journal_open_gates
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        gates.retain(|_, gate| gate.strong_count() > 0);
        if let Some(gate) = gates.get(id).and_then(std::sync::Weak::upgrade) {
            return gate;
        }
        let gate = Arc::new(AsyncMutex::new(()));
        gates.insert(id.to_owned(), Arc::downgrade(&gate));
        gate
    }
    fn track<T: Send + 'static>(
        &self,
        future: impl Future<Output = T> + Send + 'static,
    ) -> Result<oneshot::Receiver<T>, WireError> {
        let mut tasks = self
            .shutdown
            .tasks
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if self.shutdown.closed.load(Ordering::Acquire) {
            return Err(WireError::new("closed", "Server is shutting down"));
        }
        while tasks.try_join_next().is_some() {}
        let (sender, receiver) = oneshot::channel();
        tasks.spawn(tracing::Instrument::in_current_span(async move {
            let result = future.await;
            let _ = sender.send(result);
        }));
        Ok(receiver)
    }
    pub async fn command(
        &self,
        principal: &Principal,
        command: &Command,
    ) -> Result<Value, WireError> {
        Box::pin(self.command_with_sender(principal, command, None)).await
    }

    /// Socket identity comes from the authenticated connection, never parameters.
    pub(crate) async fn command_with_sender(
        &self,
        principal: &Principal,
        command: &Command,
        sender_socket: Option<String>,
    ) -> Result<Value, WireError> {
        command.validate()?;
        if principal.expires_at <= now() / 1000 {
            return Err(WireError::new("unauthenticated", "Authentication expired"));
        }
        let lane = if matches!(
            command.method.as_str(),
            "session.interrupt"
                | "session.subscribe"
                | "session.unsubscribe"
                | "session.blocks"
                | "session.display_blocks"
                | "session.get"
                | "session.list"
                | "session.status"
                | "session.pending"
                | "permission.reply"
                | "round_limit.reply"
        ) {
            &self.permits.control
        } else {
            &self.permits.session
        };
        let permit = lane
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| WireError::new("closed", "Manager unavailable"))?;
        let manager = self
            .self_ref
            .upgrade()
            .ok_or_else(|| WireError::new("closed", "Manager unavailable"))?;
        let principal = principal.clone();
        let command = command.clone();
        let cmd_session_id = command.session_id.clone();
        self.track(async move {
            let _permit = permit;
            if let Some(sid) = cmd_session_id.as_deref()
                && let Some(slot) = manager
                    .registry
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(sid)
                    .cloned()
            {
                slot.touch();
            }
            let out = Box::pin(commands::execute_with_sender(
                &manager,
                &principal,
                &command,
                sender_socket,
            ))
            .await;
            if let Some(sid) = cmd_session_id.as_deref()
                && let Some(slot) = manager
                    .registry
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(sid)
                    .cloned()
            {
                slot.touch();
            }
            out
        })?
        .await
        .map_err(|_| WireError::new("operation_failed", "Command owner failed"))?
    }
    async fn visible_record(&self, owner: &str, id: &str) -> Result<SessionRecord, WireError> {
        if !crate::config::valid_id(id) {
            return Err(unavailable());
        }
        let record = match self.directory.get(owner, id).await {
            Ok(Some(record)) => record,
            Ok(None) | Err(Error::Denied(_)) => return Err(unavailable()),
            Err(error) => return Err(safe(error)),
        };
        if !self.project_visible(&record).await {
            return Err(unavailable());
        }
        Ok(record)
    }
    async fn record(&self, owner: &str, id: &str) -> Result<SessionRecord, WireError> {
        let record = self.visible_record(owner, id).await?;
        if record.model_selection.is_none() {
            // Legacy model selection migration is a write. Refuse a retired
            // live catalog even when the record predates model selection.
            // The selected head reader also works while an inspection caller
            // owns journal-open admission; never reacquire that gate here.
            self.check_retired_checkpoint(id).await?;
            return self.selected_record(record).await;
        }
        Ok(record)
    }
    async fn check_retired_checkpoint(
        &self,
        id: &str,
    ) -> Result<Option<Box<microcrab_session::SessionState>>, WireError> {
        if let Some(point) = self.inspect_detached_head(id).await.map_err(safe)? {
            if point.cursor.session_id != id || point.checkpoint.session_id != id {
                return Err(WireError::new(
                    "storage_unavailable",
                    "Selected catalog history belongs to another Session",
                ));
            }
            external_speakers::admission::check_retired(&point.checkpoint.recover.context.tools)?;
            return Ok(Some(Box::new(point.checkpoint.recover.state)));
        }
        Ok(None)
    }
    async fn active(
        &self,
        record: SessionRecord,
        restore: bool,
    ) -> Result<Arc<Managed>, WireError> {
        self.activate(record, restore, None, false).await
    }
    async fn validate_delivery(
        &self,
        record: &SessionRecord,
        managed: &Managed,
    ) -> Result<(), WireError> {
        if record.archived || !self.record_allowed(record) {
            return Err(unavailable());
        }
        if !self.embedded {
            self.record_host(record).await?;
        }
        if managed.flags.closing.load(Ordering::Acquire)
            || managed.flags.faulted.load(Ordering::Acquire)
        {
            return Err(WireError::new("closed", "Session requires reopening"));
        }
        if managed.flags.suspended.load(Ordering::Acquire) {
            return Err(WireError::new(
                "host_detached",
                "Host detached before delivery",
            ));
        }
        Ok(())
    }
    async fn activate_delivery(&self, record: SessionRecord) -> Result<Arc<Managed>, WireError> {
        let result = self
            .activate_with_agent(
                record.clone(),
                true,
                None,
                false,
                None,
                agent_init::Activation::Delivery,
            )
            .await;
        if let Err(mut error) = result {
            agent_init::mark_interrupted(self, &record.owner, &record.id, &mut error).await;
            return Err(error);
        }
        result
    }
    async fn activate(
        &self,
        record: SessionRecord,
        restore: bool,
        fork_source: Option<fork::Source>,
        allow_blocked_init: bool,
    ) -> Result<Arc<Managed>, WireError> {
        self.activate_with_agent(
            record,
            restore,
            fork_source,
            allow_blocked_init,
            None,
            agent_init::Activation::Ordinary,
        )
        .await
    }
    async fn activate_with_agent(
        &self,
        record: SessionRecord,
        restore: bool,
        fork_source: Option<fork::Source>,
        allow_blocked_init: bool,
        prepared: Option<assembly::PreparedAgent>,
        activation: agent_init::Activation,
    ) -> Result<Arc<Managed>, WireError> {
        if !self.record_allowed(&record) {
            return Err(unavailable());
        }
        if record.archived {
            return Err(WireError::new("archived", "Session is archived"));
        }
        let manager = self
            .self_ref
            .upgrade()
            .ok_or_else(|| WireError::new("closed", "Manager unavailable"))?;
        self.track(Box::pin(async move {
            let mut activation = activation;
            let delivery = matches!(activation, agent_init::Activation::Delivery);
            let mut delivery_route = None;
            let (journal_open, record, rebuild, already_live, cold) = loop {
            let journal_open = match &mut activation {
                agent_init::Activation::Rebuild { gate, .. } => match gate.take() {
                    Some(held) => held,
                    None => manager.journal_open_gate(&record.id).lock_owned().await,
                },
                _ => manager.journal_open_gate(&record.id).lock_owned().await,
            };
            // Archive uses this same gate. Refresh after waiting so a restore
            // captured before DELETE cannot reopen an already archived writer.
            let record = manager
                .directory
                .get(&record.owner, &record.id)
                .await
                .map_err(safe)?
                .ok_or_else(unavailable)?;
            if record.archived {
                return Err(WireError::new("archived", "Session is archived"));
            }
            let rebuild = match &activation {
                agent_init::Activation::Rebuild { operation_id, revision, .. } => {
                    if record.revision != *revision || !agent_init::needs_rebuild(&manager, &record).await? {
                        return Err(WireError::new("revision_conflict", "Session changed before Agent rebuild"));
                    }
                    Some(operation_id.as_str())
                }
                _ => None,
            };
            if record.pending_resolution.is_some() && (delivery || matches!(activation, agent_init::Activation::Ordinary) || fork_source.is_some()) {
                if assembly::resolution::interrupted(&manager, &record).await? {
                    return Err(agent_init::rebuild_required());
                }
                return Err(agent_init::deferred_error());
            }
            // Reject known retired execution evidence before slot publication,
            // model selector migration, or checking the live Host route.
            let live = settings::active(&manager, &record.id).await;
            if delivery && let Some(managed) = live.as_ref() {
                if managed.flags.closing.load(Ordering::Acquire) || managed.flags.faulted.load(Ordering::Acquire) {
                    return Err(unavailable());
                }
                if record.agent.is_some() && !managed.session.agent_initialization_complete() {
                    return Err(agent_init::failure(&managed.session).unwrap_or_else(agent_init::pending_error));
                }
            }
            let already_live = live.is_some();
            if already_live && agent_init::running(&manager, &record.id)
                && assembly::resolution::interrupted(&manager, &record).await?
            {
                return Err(agent_init::pending_error());
            }
            use microcrab_session::state::AgentStartup;
            let saved = if restore && record.pending_resolution.is_none() && fork_source.is_none() && !already_live {
                manager.check_retired_checkpoint(&record.id).await?
            } else { None };
            if record.pending_resolution.is_none() && !already_live
                && assembly::resolution::interrupted(&manager, &record).await?
                && (rebuild.is_none() || saved.is_none())
            {
                return Err(agent_init::rebuild_required());
            }
            if let Some(state) = saved.as_deref() && record.agent.is_some() && rebuild.is_none() {
                if let Some(error) = agent_init::saved_failure(state) {
                    return Err(error);
                }
                if matches!(activation, agent_init::Activation::Ordinary)
                    || (delivery && state.agent_startup() != AgentStartup::Published)
                {
                    return Err(agent_init::deferred_error());
                }
            }
            let cold = !already_live && restore && fork_source.is_none() && prepared.is_none()
                && record.pending_resolution.is_none() && record.agent.is_some();
            if cold {
                if saved.is_none() {
                    return Err(WireError::new("history_unavailable", "Agent restore requires the selected Session checkpoint"));
                }
                assembly::resolution::validate_initial_identity(&manager, &record).await?;
            }
            drop(saved);
            if delivery && delivery_route.is_none() {
                // Project deletion locks Host identity before the Journal. Resume
                // outside this gate, then repeat all admission checks under it.
                drop(journal_open);
                delivery_route = Some(Box::pin(agent_init::ExecutionRoute::delivery(&manager, &record)).await?);
                continue;
            }
            break (journal_open, record, rebuild, already_live, cold);
            };
            // Admission precedes capacity eviction. An unbound open cannot displace another Session.
            let captured;
            let route = if let agent_init::Activation::Rebuild { route, .. } = &activation {
                Some(route)
            } else if let Some(route) = &delivery_route {
                route.validate()?;
                Some(route)
            } else if cold || record.pending_resolution.is_some() {
                captured = agent_init::ExecutionRoute::capture(&manager, &record).await?;
                Some(&captured)
            } else {
                None
            };
            let record = manager.selected_record(record).await?;
            // Activation witnesses the project decision, but releases the owner
            // fence before Core restore, initialization or checkpointing.
            let _activation_marker = manager.reserve_project_catalog_operation(&record).await?;
            loop {
                let slot = {
                    let existing_or_candidates: Result<Arc<Slot>, Vec<(String, Arc<Slot>)>> = {
                        let registry = manager
                            .registry
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        if let Some(slot) = registry.get(&record.id) {
                            Ok(slot.clone())
                        } else if registry.len() >= manager.config.max_active_sessions {
                            Err(registry
                                .iter()
                                .filter(|(id, _)| *id != &record.id)
                                .map(|(id, slot)| (id.clone(), slot.clone()))
                                .collect())
                        } else {
                            Err(Vec::new())
                        }
                    };
                    match existing_or_candidates {
                        Ok(slot) => slot,
                        Err(candidates) => {
                            hibernation::evict_for_capacity(&manager, &record.id, candidates).await;
                            let mut registry = manager
                                .registry
                                .lock()
                                .unwrap_or_else(|error| error.into_inner());
                            if let Some(slot) = registry.get(&record.id) {
                                slot.clone()
                            } else {
                                let slot = Arc::new(Slot {
                                    project_id: record.project_id.clone(),
                                    session_id: record.id.clone(),
                                    active: AsyncMutex::new(None),
                                    pending_suspension: Mutex::new(None),
                                    initializing: AtomicBool::new(false),
                                    initialization_deferred: AtomicBool::new(false),
                                    last_activity_ms: AtomicU64::new(now()),
                                    pending_attaches: AtomicUsize::new(0),
                                });
                                registry.insert(record.id.clone(), slot.clone());
                                slot
                            }
                        }
                    }
                };
                let mut active = slot.active.lock().await;
                // Close/project retirement can remove a Slot while this activation
                // waits for its guard. Never publish into that retired identity.
                let current = manager
                    .registry
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .get(&record.id)
                    .is_some_and(|current| Arc::ptr_eq(current, &slot));
                if !current {
                    continue;
                }
                if !manager.record_allowed(&record) {
                    return Err(unavailable());
                }
                if slot.take_pending_suspension(active.as_deref()) {
                    if let Some(session) = active.as_ref() {
                        session.hub.publish(SessionRuntimeEvent::HostConnection(
                            serde_json::json!({"state":"detached","reason":"explicit_reopen_required"}),
                        ));
                    }
                    return Err(WireError::new(
                        "host_detached",
                        "Host route changed; reopen the session",
                    ));
                }
                if !manager.embedded {
                    manager.record_host(&record).await?;
                }
                if let Some(session) = active.as_ref() {
                    if delivery {
                        if let Some(route) = route { route.validate()?; }
                        if session.flags.faulted.load(Ordering::Acquire) { return Err(unavailable()); }
                    }
                    if slot.initializing.load(Ordering::Acquire) && !allow_blocked_init {
                        return Err(agent_init::pending_error());
                    }
                    if session.flags.closing.load(Ordering::Acquire) {
                        return Err(WireError::new("closed", "Session is closing"));
                    }
                    if session.flags.suspended.load(Ordering::Acquire) {
                        if session.hub.operation().is_some() {
                            return Err(WireError::new(
                                "busy",
                                "Interrupted turn is still settling",
                            ));
                        }
                        // Host identity/root/component pins remain authoritative. Old
                        // full-workspace bytes are historical data, not attach gates.
                        session.flags.suspended.store(false, Ordering::Release);
                    }
                    if slot.initialization_deferred.load(Ordering::Acquire) && !allow_blocked_init {
                        return Err(agent_init::deferred_error());
                    }
                    if !allow_blocked_init
                        && let Some(error) = agent_init::failure(&session.session)
                    {
                        return Err(error);
                    }
                    return Ok(session.clone());
                }
                if manager.shutdown.closed.load(Ordering::Acquire) {
                    return Err(WireError::new("closed", "Server is shutting down"));
                }
                if already_live {
                    return Err(WireError::new("closed", "Session closed during activation; reopen it"));
                }
                if record.model_selection.is_none() {
                    return Err(model::selection_required());
                }
                if let Some(route) = route { route.validate()?; }
                let speaker_owner = record.owner.clone();
                let speaker_project = record.project_id.clone();
                let speaker_session = record.id.clone();
                let assembly_started = std::time::Instant::now();
                // Revision for Rebuild was already consumed under the unbroken
                // journal_open_gate in agent_init::rebuild.
                let pending_revision = record.pending_resolution.as_ref().map(|_| record.revision);
                let (record, restore, prepared) = if record.pending_resolution.is_some() {
                    let route = route.ok_or_else(agent_init::executor_required)?;
                    let (record, guest, resume) = Box::pin(assembly::PreparedAgent::open_pending(
                        &manager, record, rebuild, route,
                    )).await?;
                    (record, resume, Some(guest))
                } else {
                    (record, restore, prepared)
                };
                let operation;
                let cold_route = if cold {
                    operation = rebuild.map(str::to_owned).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                    assembly::resolution::settle_cleanup(&manager, &record.owner, &record.id).await?;
                    Some((operation.as_str(), route.ok_or_else(agent_init::executor_required)?))
                } else if rebuild.is_some() && pending_revision.is_none() {
                    return Err(WireError::new("operation_conflict", "Agent restore requires its original resolution evidence"));
                } else {
                    None
                };
                let assembled = Box::pin(assembly::create_admitted(
                    &manager, record, restore, fork_source.as_ref(), prepared, cold_route,
                )).await;
                tracing::info!(
                    event = "session.activation.assembled",
                    elapsed_ms = assembly_started.elapsed().as_millis() as u64,
                    restore,
                    success = assembled.is_ok(),
                    "Session runtime assembly finished"
                );
                let managed = match assembled {
                    Ok(managed) => managed,
                    Err(error) => {
                        if delivery && let Some((operation, _)) = cold_route
                            && assembly::resolution::undispatched_restore(
                                &manager, &speaker_owner, &speaker_session, operation,
                            ).await?
                        {
                            return Err(WireError::new("host_detached", error.diagnostic_reason()));
                        }
                        return Err(safe(error));
                    }
                };
                let eager = managed.session.agent_initialization_complete();
                let prepare = async {
                let speakers = {
                    let _owner = manager.speaker_gate(&speaker_owner).lock_owned().await;
                    manager.synchronize_external_speakers_locked(&speaker_owner,speaker_project.as_deref(),&speaker_session,&managed.session).await
                };
                speakers?;
                if let Some(route) = route { route.validate()?; }
                // A completed initialization permit (including no-WASM Sessions)
                // needs no interactive guest work. Preserve serialized eager start
                // under the existing locks, so concurrent opens reuse its result.
                if eager {
                    agent_init::start(&managed.session, "already_initialized")
                        .await
                        .map_err(safe)?;
                    if fork_source.is_some() {
                        // A pending epoch has no navigable baseline until materialization.
                        if managed.session.context_snapshot().map_err(safe)?.pending_epoch {
                            microcrab_session::Journal::commit(
                                &managed.journal,
                                managed.session.checkpoint().await.map_err(safe)?,
                            ).await.map_err(safe)?;
                        } else {
                            managed.session.checkpoint_navigation().await.map_err(safe)?;
                        }
                    }
                }
                let initialization = if eager && !cold {
                    None
                } else {
                    Some(agent_init::Admission::acquire(slot.clone())?)
                };
                if let Some(route) = route { route.validate()?; }
                if let Some(revision) = pending_revision {
                    let publish = async {
                        if !restore {
                            microcrab_session::Journal::commit(&managed.journal, managed.session.checkpoint().await?).await?;
                        }
                        let record = managed.record.lock().await.clone();
                        manager.directory.replace(&speaker_owner, revision, record).await
                    }.await;
                    publish.map_err(safe)?;
                }
                Ok::<_, WireError>(initialization)
                }.await;
                let initialization = match prepare {
                    Ok(permit) => permit,
                    Err(error) => return Err(manager.abort_activation(&managed, &mut active, error).await),
                };
                // A restored fork reached this point only after explicit open
                // captured its own executor. Do not ask it to open a second time.
                if rebuild.is_some() || (cold && matches!(activation, agent_init::Activation::Open)) {
                    slot.initialization_deferred.store(false, Ordering::Release);
                }
                *active = Some(managed.clone());
                let suspended = slot.take_pending_suspension(Some(&managed));
                drop(active);
                drop(journal_open);
                let startup = async {
                if suspended || managed.flags.suspended.load(Ordering::Acquire) {
                    return Err(WireError::new("host_detached", "Host route changed before Agent startup; reopen the session"));
                }
                if let agent_init::Activation::Rebuild { route, .. } = &activation {
                    route.validate()?;
                    if !eager {
                        let started = if restore {
                            Box::pin(managed.session.retry_agent_init()).await
                        } else {
                            agent_init::start(&managed.session, "rebuild").await
                        };
                        started.map_err(|error| agent_init::failure(&managed.session).unwrap_or_else(|| safe(error)))?;
                    }
                } else if slot.initialization_deferred.load(Ordering::Acquire) {
                    if pending_revision.is_some() {
                        return Ok(());
                    }
                    // A cold fork already has its own Journal head. Reopening must not
                    // advance it or admit ordinary commands ahead of executor binding.
                    if restore && managed.session.state().unstarted_agent_fork() {
                        return if allow_blocked_init {
                            Ok(())
                        } else {
                            Err(agent_init::deferred_error())
                        };
                    }
                    // Admit identity and persist the pending batch before exposing
                    // create completion. Guest effects wait for bind then open.
                    microcrab_session::Journal::commit(
                        &managed.journal,
                        managed.session.checkpoint().await.map_err(safe)?,
                    )
                    .await
                    .map_err(safe)?;
                    return Ok(());
                }
                if rebuild.is_none() && !eager
                    && (!allow_blocked_init || agent_init::failure(&managed.session).is_none())
                {
                    // Agent setup commits the destination baseline with its receipt.
                    let started = agent_init::start(&managed.session, "activation").await;
                    if let Err(error) = started {
                        if let Some(failure) = agent_init::failure(&managed.session) {
                            return Err(failure);
                        }
                        return Err(safe(error));
                    }
                }
                Ok(())
                }.await;
                if let Some((operation, route)) = cold_route {
                    let _journal = manager.journal_open_gate(&speaker_session).lock_owned().await;
                    let mut active = slot.active.lock().await;
                    if !active.as_ref().is_some_and(|live| Arc::ptr_eq(live, &managed)) {
                        return Err(unavailable());
                    }
                    let published = async {
                        startup?;
                        route.validate()?;
                        if managed.flags.closing.load(Ordering::Acquire) || managed.flags.suspended.load(Ordering::Acquire) {
                            return Err(unavailable());
                        }
                        assembly::resolution::publish_restore(&manager, &speaker_owner, &speaker_session, operation).await
                    }.await;
                    if let Err(error) = published {
                        return Err(manager.abort_activation(&managed, &mut active, error).await);
                    }
                } else if let Err(error) = startup {
                    if managed.session.is_faulted() || (agent_init::failure(&managed.session).is_none()
                        && !slot.initialization_deferred.load(Ordering::Acquire)) {
                        let mut active = slot.active.lock().await;
                        if active.as_ref().is_some_and(|live| Arc::ptr_eq(live, &managed)) {
                            return Err(manager.abort_activation(&managed, &mut active, error).await);
                        }
                    }
                    return Err(error);
                }
                // A failed startup must still notify the original dormant observer.
                manager.read_hubs.lock().unwrap_or_else(|error| error.into_inner()).remove(&speaker_session);
                drop(initialization);
                if managed.flags.closing.load(Ordering::Acquire) {
                    return Err(WireError::new("closed", "Session is closing"));
                }
                let current_record = managed.record.lock().await.clone();
                if !manager.record_allowed(&current_record) {
                    managed.flags.suspended.store(true, Ordering::Release);
                    managed.session.interrupt_with_reason(microcrab_session::InterruptReason::HostDetached {
                        code: microcrab_session::HostDetachCode::Unavailable,
                    });
                    return Err(unavailable());
                }
                if slot.take_pending_suspension(Some(&managed))
                    || managed.flags.suspended.load(Ordering::Acquire)
                {
                    managed.hub.publish(SessionRuntimeEvent::HostConnection(
                        serde_json::json!({"state":"detached","reason":"explicit_reopen_required"}),
                    ));
                    return Err(WireError::new(
                        "host_detached",
                        "Host route changed; reopen the session",
                    ));
                }
                if !allow_blocked_init && let Some(error) = agent_init::failure(&managed.session) {
                    return Err(error);
                }
                slot.touch();
                return Ok(managed);
            }
        }))?
        .await
        .map_err(|_| WireError::new("operation_failed", "Activation owner failed"))?
    }
    pub async fn subscribe(
        &self,
        principal: &Principal,
        id: &str,
    ) -> Result<Subscription, WireError> {
        self.subscribe_with_lineage(principal, id, None).await
    }

    pub(crate) async fn subscribe_with_lineage(
        &self,
        principal: &Principal,
        id: &str,
        lineage: Option<&str>,
    ) -> Result<Subscription, WireError> {
        if principal.expires_at <= now() / 1000 {
            return Err(WireError::new("unauthenticated", "Authentication expired"));
        }
        let permit = self
            .permits
            .control
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| WireError::new("closed", "Manager unavailable"))?;
        let _permit = permit;
        if self.shutdown.closed.load(Ordering::Acquire) {
            return Err(WireError::new("closed", "Server is shutting down"));
        }
        if !crate::config::valid_id(id) {
            return Err(unavailable());
        }
        // Read preparation belongs to the socket, not a detached task. Legacy
        // metadata migration, when required, retains its original owner task.
        let mut record = self
            .directory
            .get(&principal.owner, id)
            .await
            .map_err(safe)?
            .ok_or_else(unavailable)?;
        if record.model_selection.is_none() {
            let manager = self
                .self_ref
                .upgrade()
                .ok_or_else(|| WireError::new("closed", "Manager unavailable"))?;
            let owner = principal.owner.clone();
            let id = id.to_owned();
            record = self
                .track(async move { manager.record(&owner, &id).await })?
                .await
                .map_err(|_| {
                    WireError::new("operation_failed", "Subscription metadata owner failed")
                })??;
        }
        self.inspect_subscription_with_lineage(&record, lineage)
            .await
    }
    /// Interactive requests that were outstanding when a client attached; the
    /// attach result carries them so the client needs no follow-up queries.
    pub async fn pending_requests(&self, principal: &Principal, id: &str) -> Value {
        let permissions = self
            .permission_requests(principal, id)
            .await
            .unwrap_or(Value::Null);
        let round_limits = self
            .round_limit_requests(principal, id)
            .await
            .unwrap_or(Value::Null);
        serde_json::json!({"permissions": permissions, "round_limits": round_limits})
    }
    async fn refresh(&self, managed: &Managed) -> Result<Value, Error> {
        view::refresh(self.directory.as_ref(), managed, self.config.legacy_model()).await
    }
    pub fn stop_relay(&self) {
        self.relay_runtime.stop();
    }

    pub async fn close(&self) -> Result<(), Error> {
        let manager = self.self_ref.upgrade().ok_or(Error::Closed)?;
        tokio::spawn(async move { manager.shutdown_inner().await })
            .await
            .map_err(|_| Error::Protocol("shutdown owner failed".into()))?
    }
}
pub(crate) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}
fn unavailable() -> WireError {
    WireError::new("not_found", "Session unavailable")
}
pub(crate) fn safe(error: Error) -> WireError {
    use microcrab_protocol::diagnostic::{json_reason, sanitize};
    let description = error.diagnostic_reason();
    let mut wire = match &error {
        Error::PendingInput(error) => {
            use microcrab_session::PendingInputError as Kind;
            let code = match error {
                Kind::InboxChanged => "inbox_changed",
                Kind::NotFound => "inbox_item_not_found",
                Kind::RevisionConflict => "inbox_revision_conflict",
                Kind::Claimed => "inbox_item_claimed",
                Kind::NotFirst => "inbox_item_not_first",
                Kind::Continuation => "inbox_continuation_pending",
            };
            WireError::new(code, &description)
        }
        Error::StateObservationConflict => {
            let mut wire = WireError::new("state_changed", &description);
            wire.details = Some(Box::new(
                serde_json::json!({"reason":description,"retryable":true}),
            ));
            wire
        }
        Error::ExpiredResult(_) => WireError::new("result_expired", &description),
        Error::VariableConflict => WireError::new("variable_conflict", &description),
        Error::VariableForbidden(_) => WireError::new("variable_forbidden", &description),
        Error::Busy => WireError::new("busy", &description),
        Error::IncompatibleModelCatalog => {
            WireError::new("legacy_external_dialogue_catalog", &description)
        }
        Error::ModelCatalogContinuationMismatch => {
            WireError::new("external_messaging_continuation_mismatch", &description)
        }
        Error::Closed => WireError::new("closed", &description),
        Error::Cancelled => WireError::new("cancelled", &description),
        Error::ExecutionInterrupted => WireError::new("execution_interrupted", &description),
        Error::Config(reason)
            if reason.public_reason() == Some("session faulted; create a new session") =>
        {
            WireError::new("session_faulted", "Session recovery is required")
        }
        Error::Config(reason)
            if reason
                .public_reason()
                .is_some_and(|r| r.starts_with("model_selection_required:")) =>
        {
            WireError::new(
                "model_selection_required",
                "No model is selected; configure a provider and select a model before starting a model turn",
            )
        }
        Error::Config(_) => WireError::new("invalid_request", &description),
        Error::Denied(_) => WireError::new("permission_denied", &description),
        Error::Transport | Error::TransportFailure(_) => WireError::new("transport", &description),
        Error::ProviderStatus { status, detail } => {
            let mut wire = WireError::new("provider_status", &description);
            let mut obj = serde_json::json!({ "provider_status": status });
            if let Some(detail) = detail {
                for (key, value) in [
                    ("provider_code", detail.provider_code()),
                    ("provider_type", detail.provider_type()),
                    ("reason", detail.message()),
                ] {
                    if let Some(value) = value {
                        obj[key] = serde_json::json!(value);
                    }
                }
            }
            wire.details = Some(Box::new(obj));
            wire
        }
        Error::ProviderTimeout => WireError::new("provider_timeout", &description),
        Error::Protocol(_) => WireError::new("protocol", &description),
        Error::Provider(cause) => {
            let mut wire = WireError::new(
                if cause.protocol_error().is_some() {
                    "protocol"
                } else {
                    "provider"
                },
                &description,
            );
            let mut details = serde_json::json!({"reason":description});
            if let Some(limit) = cause.output_limit_details() {
                details["provider_code"] = serde_json::json!("model_output_limit");
                details["finish_reason"] = serde_json::json!(limit.finish_reason);
                details["max_output_tokens"] = serde_json::json!(limit.max_output_tokens);
                if let Some(tokens) = limit.output_tokens {
                    details["output_tokens"] = serde_json::json!(tokens);
                }
            }
            if let Some(empty) = cause.empty_completion_details() {
                details["provider_code"] = serde_json::json!("empty_assistant_response");
                details["reasoning_present"] = serde_json::json!(empty.reasoning_present);
                details["finish_reason"] = serde_json::json!(match empty.finish {
                    microcrab_generate_transport::EmptyCompletionFinish::Stop => "stop",
                    microcrab_generate_transport::EmptyCompletionFinish::Length => "length",
                    microcrab_generate_transport::EmptyCompletionFinish::Unknown => "unknown",
                });
            }
            if let Some(failure) = cause.failure_details() {
                if let Some(kind) = failure.kind() {
                    details["provider_type"] = serde_json::json!(kind);
                }
                if let Some(status) = failure.status() {
                    details["provider_status"] = serde_json::json!(status);
                    wire.message.push_str(&format!(" (HTTP {status})"));
                }
            }
            wire.details = Some(Box::new(details));
            wire
        }
        Error::Json(source) => {
            let reason = json_reason(source);
            let mut wire = WireError::new("invalid_request", &reason);
            wire.details = Some(Box::new(
                serde_json::json!({"reason":reason,"category":format!("{:?}", source.classify()).to_lowercase(),"line":source.line(),"column":source.column()}),
            ));
            wire
        }
        Error::Io(source) => {
            let reason = sanitize(&source.to_string(), 2048);
            let mut wire = WireError::new("io", &reason);
            let mut details =
                serde_json::json!({"kind":format!("{:?}", source.kind()),"reason":reason});
            if let Some(code) = source.raw_os_error() {
                details["raw_os_error"] = serde_json::json!(code);
            }
            wire.details = Some(Box::new(details));
            wire
        }
        Error::ToolFailure(failure) => {
            let message = sanitize(&failure.message, 4096);
            let mut wire = WireError::new("tool_failure", &message);
            wire.details = Some(Box::new(
                serde_json::json!({"kind":failure.kind,"retryable":failure.retryable,"tool_code":sanitize(&failure.code,128),"reason":message}),
            ));
            wire
        }
        Error::Diagnostic(diagnostic) => {
            let mut diagnostic = diagnostic.as_ref().clone();
            diagnostic.reason = diagnostic.reason.as_ref().map(|reason| {
                microcrab_session::observation::diagnostics::SafeDiagnosticReason::new(
                    reason.as_str(),
                )
            });
            let mut wire = WireError::new("operation_failed", diagnostic.summary());
            wire.details = Some(Box::new(serde_json::json!({"diagnostic":diagnostic})));
            wire
        }
        Error::ProviderIdleTimeout(timeout) => {
            let mut wire = WireError::new("provider_timeout", "Model stream became inactive");
            let mut details = serde_json::json!({"reason":"idle_timeout"});
            for (name, value) in [
                ("timeout_ms", Some(timeout.timeout_ms)),
                ("elapsed_ms", Some(timeout.elapsed_ms)),
                ("first_token_ms", timeout.first_token_ms),
                ("streamed_bytes", Some(timeout.streamed_bytes)),
                ("streamed_chars", Some(timeout.streamed_chars)),
            ] {
                if let Some(value) = value.filter(|value| *value < (1u64 << 53)) {
                    details[name] = serde_json::json!(value);
                }
            }
            wire.details = Some(Box::new(details));
            wire
        }
        Error::Limit(limit) => {
            let mut details = serde_json::json!({"reason":limit.kind.as_str(),"pre_effect":limit.is_pre_effect()});
            for (name, value) in [
                ("calls", limit.calls),
                ("required_bytes", limit.required_bytes),
                ("budget_bytes", limit.budget_bytes),
                ("required_count", limit.required_count),
                ("budget_count", limit.budget_count),
            ] {
                if let Some(value) = value.filter(|value| (*value as u128) < (1u128 << 53)) {
                    details[name] = serde_json::json!(value);
                }
            }
            let code = if limit.kind == microcrab_session::LimitKind::ProviderRequest
                && limit.is_pre_effect()
            {
                details["sent"] = serde_json::json!(false);
                "request_too_large"
            } else {
                "limit"
            };
            let mut wire = WireError::new(code, limit.safe_message());
            wire.details = Some(Box::new(details));
            wire
        }
        Error::Tool(_)
        | Error::Lifecycle(_)
        | Error::Audit(_)
        | Error::Wasm(_)
        | Error::Reference(_) => WireError::new("operation_failed", &description),
    };
    if wire.details.is_none() {
        wire.details = Some(Box::new(serde_json::json!({"reason":description})));
    }
    // This is the already sanitized public projection; never format the original error.
    tracing::warn!(code=%wire.code, reason=%wire.message, "Session operation failed");
    wire
}
