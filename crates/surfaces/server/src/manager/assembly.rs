//! Complete native creator assembly. Child sessions inherit live permission ceilings
//! and the selected Journal backend; preview observation stays on the main client.
use super::{Managed, Manager, hub::Hub, view};
use crate::config::{Agent, Config, Storage};
use async_trait::async_trait;
use microcrab_agent_types::catalog::AgentIdentity;
use microcrab_agent_types::{AgentInfo, AgentRole};
use microcrab_auditor::Auditor;
use microcrab_creator::{
    Children, UsageAuditor, UsageLedger,
    audit::{NativeAuditor, RecorderOptions},
    delegate::{
        ChildAuditorFactory, ChildJournalFactory, NativeChildFactory, NativeDelegateConfig,
    },
};
use microcrab_host_api::Host;
use microcrab_protocol::application::WireError;
use microcrab_session::{
    Error, Session,
    runtime::{
        BuiltinTool, Runtime, ToolRegistration,
        wasm::{ResolveBootstrap, WasmAgent},
    },
};
use microcrab_storage::{CreatorJournal, SessionRecord, history::JournalOptions};
#[cfg(feature = "storage-sqlite")]
use std::path::PathBuf;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::Mutex;

#[cfg(test)]
mod component_selection_tests;
mod projection_retry;
pub(super) mod resolution;
use projection_retry::ProjectionRetry;

#[derive(Clone)]
pub(super) struct ComponentCatalog {
    pub digest: String,
    source: Agent,
    pub agents: Vec<AgentInfo>,
}

pub(super) struct CatalogOutcome {
    pub components: Vec<ComponentCatalog>,
    execution_failure: Option<Error>,
}

impl CatalogOutcome {
    pub(super) fn discovered(self) -> Result<Vec<ComponentCatalog>, Error> {
        if self.components.is_empty()
            && let Some(error) = self.execution_failure
        {
            return Err(error);
        }
        Ok(self.components)
    }
}

impl ComponentCatalog {
    pub(super) fn mode(&self) -> Option<&str> {
        self.source.mode.as_deref()
    }
}

pub(super) struct MainComponent {
    pub digest: String,
    pub source: Agent,
    pub catalog: microcrab_agent_types::catalog::StaticCatalog,
}

impl MainComponent {
    /// Pin the complete declaration before narrowing the selection to main modes.
    pub(super) fn discovery_digest(&self) -> Result<String, Error> {
        microcrab_storage::history::content_hash(&self.catalog.agents())
    }

    pub(super) fn main_agent(&self, name: &str) -> Option<&AgentIdentity> {
        self.catalog.agents().iter().find(|agent| {
            agent.name == name && agent.modes.iter().any(|mode| mode.role.allows_main())
        })
    }
}

/// One request owns the Guest from prompt validation through activation.
pub(super) struct PreparedAgent {
    component: ComponentCatalog,
    guest: WasmAgent,
    host: Arc<dyn Host>,
    agent: String,
    mode: String,
}

impl PreparedAgent {
    #[cfg(test)]
    pub(super) fn load(
        source: Agent,
        digest: &str,
        host: Arc<dyn Host>,
        agent: String,
        mode: String,
    ) -> Result<Self, Error> {
        let (component, guest) = load_pinned(
            vec![source],
            digest,
            host.clone(),
            Some((&agent, &mode)),
            None,
        )?;
        if !guest.agents().iter().any(|entry| {
            entry.name == agent
                && entry
                    .modes
                    .iter()
                    .any(|m| m.name == mode && m.role.allows_main())
        }) {
            return Err(Error::config("Selected main Agent mode is unavailable"));
        }
        Ok(Self {
            component,
            guest,
            host,
            agent,
            mode,
        })
    }

    pub(super) fn agents(&self) -> &[AgentInfo] {
        &self.component.agents
    }

    fn admit(
        self,
        candidates: &[Agent],
        digest: &str,
        host: &Arc<dyn Host>,
        agent: Option<&str>,
        mode: Option<&str>,
    ) -> Result<(ComponentCatalog, WasmAgent), Error> {
        if !Arc::ptr_eq(&self.host, host) {
            return Err(Error::config(
                "Session Host changed during Agent preparation",
            ));
        }
        if Some(self.agent.as_str()) != agent || Some(self.mode.as_str()) != mode {
            return Err(Error::config(
                "Session Agent or mode changed during preparation",
            ));
        }
        if self.component.digest != digest || !candidates.contains(&self.component.source) {
            return Err(pinned_component_unavailable(digest));
        }
        let (_, current) = microcrab_app_bootstrap::agent::catalog(&self.component.source.path)?;
        if current != digest {
            return Err(pinned_component_unavailable(digest));
        }
        Ok((self.component, self.guest))
    }
}

/// The visible list and create admission must agree on which components can
/// supply a main Agent. This scan never instantiates a Guest or needs a Host.
pub(super) fn main_components(sources: Vec<Agent>) -> (Vec<MainComponent>, usize) {
    let mut seen = std::collections::BTreeSet::new();
    let mut components = Vec::new();
    let mut unavailable = 0;
    for source in sources {
        let (catalog, digest) = match microcrab_app_bootstrap::agent::catalog(&source.path) {
            Ok(result) => result,
            Err(error) => {
                unavailable += 1;
                tracing::warn!(reason = %error.diagnostic_reason(), "Agent catalog entry unavailable");
                continue;
            }
        };
        if seen.insert(digest.clone())
            && catalog
                .agents()
                .iter()
                .any(|agent| agent.modes.iter().any(|mode| mode.role.allows_main()))
        {
            components.push(MainComponent {
                digest,
                source,
                catalog,
            });
        }
    }
    (components, unavailable)
}

pub(super) fn select_component<'a>(
    components: &'a [MainComponent],
    requested: Option<&str>,
    embedded: bool,
) -> Result<Option<&'a MainComponent>, WireError> {
    if let Some(digest) = requested {
        return components
            .iter()
            .find(|component| component.digest == digest)
            .map(Some)
            .ok_or_else(|| {
                WireError::new("component_unavailable", "Selected component is unavailable")
            });
    }
    match components {
        [only] => Ok(Some(only)),
        [] if embedded => Ok(None),
        [] => Err(WireError::new(
            "component_unavailable",
            "No backend agent component is configured",
        )),
        _ => Err(WireError::new(
            "component_required",
            "Select the exact agent component digest",
        )),
    }
}

pub(super) async fn component_catalog(
    config: &Config,
    host: Arc<dyn Host>,
    restore: bool,
) -> Result<CatalogOutcome, Error> {
    let candidates: Vec<_> = config
        .configured_agents()
        .filter(|source| restore || !source.restore_only)
        .cloned()
        .collect();
    component_catalog_for_candidates(candidates, host).await
}

async fn component_catalog_for_candidates(
    candidates: Vec<Agent>,
    host: Arc<dyn Host>,
) -> Result<CatalogOutcome, Error> {
    tokio::task::spawn_blocking(move || {
        let mut catalogs = Vec::<ComponentCatalog>::new();
        let mut execution_failure = None;
        for source in candidates {
            match load(&source, host.clone()) {
                Ok((agent, digest)) => {
                    if !catalogs.iter().any(|entry| entry.digest == digest) {
                        catalogs.push(ComponentCatalog {
                            digest,
                            source,
                            agents: agent.agents().to_vec(),
                        });
                    }
                }
                Err(error) => {
                    let wasm_failure = match &error {
                        Error::Diagnostic(diagnostic) => diagnostic.wasm_failure,
                        _ => None,
                    };
                    tracing::warn!(
                        reason = %error.diagnostic_reason(),
                        wasm_failure = ?wasm_failure,
                        agent = ?source.name,
                        path = ?source.path,
                        "Skipping unavailable Agent component"
                    );
                    if wasm_failure.is_some() && execution_failure.is_none() {
                        execution_failure = Some(error);
                    }
                }
            }
        }
        Ok(CatalogOutcome {
            components: catalogs,
            execution_failure,
        })
    })
    .await
    .map_err(|_| Error::protocol("catalog worker failed"))?
}

fn load(source: &Agent, host: Arc<dyn Host>) -> Result<(WasmAgent, String), Error> {
    let (agent, digest) = microcrab_app_bootstrap::agent::load(&source.path, host)?;
    validate_server_tools(&agent)?;
    Ok((agent, digest))
}

fn validate_server_tools(agent: &WasmAgent) -> Result<(), Error> {
    if agent
        .tools()
        .iter()
        .any(|tool| super::external_speakers::admission::reserved(&tool.definition().name))
    {
        return Err(Error::config(
            "Agent tool name is reserved by the Server external messaging catalog",
        ));
    }
    Ok(())
}

/// Pin all Agent and Mode identities, never a Host-dependent tool projection.
pub(super) fn identity_digest(agents: &[AgentInfo]) -> Result<String, Error> {
    let identities: Vec<_> = agents
        .iter()
        .map(microcrab_agent_types::catalog::AgentIdentity::from)
        .collect();
    microcrab_storage::history::content_hash(&identities)
}

pub(super) fn load_pinned(
    candidates: Vec<Agent>,
    digest: &str,
    host: Arc<dyn Host>,
    selection: Option<(&str, &str)>,
    bootstrap: Option<&ResolveBootstrap>,
) -> Result<(ComponentCatalog, WasmAgent), Error> {
    for source in candidates {
        let guest = match microcrab_app_bootstrap::agent::load_if_pinned(
            &source.path,
            digest,
            host.clone(),
            selection,
            bootstrap,
        ) {
            Ok(Some(guest)) => guest,
            Ok(None) => continue,
            Err(Error::Io(error)) => {
                tracing::warn!(kind = ?error.kind(), "Cannot read registered Agent candidate");
                continue;
            }
            Err(error) => return Err(error),
        };
        validate_server_tools(&guest)?;
        let component = ComponentCatalog {
            digest: digest.to_owned(),
            source,
            agents: guest.selection_catalog(),
        };
        return Ok((component, guest));
    }
    Err(pinned_component_unavailable(digest))
}

fn pinned_selection<'a>(
    agent: Option<&'a str>,
    mode: Option<&'a str>,
) -> Result<Option<(&'a str, &'a str)>, Error> {
    match (agent, mode) {
        (Some(agent), Some(mode)) => Ok(Some((agent, mode))),
        (None, None) => Ok(None),
        (Some(_), None) => Err(Error::config("Pinned Agent is missing its Session mode")),
        (None, Some(_)) => Err(Error::config("Pinned Session mode is missing its Agent")),
    }
}

fn default_mode(
    component: Option<&ComponentCatalog>,
    record: &SessionRecord,
    session: &Session,
) -> Result<Option<String>, String> {
    let Some(component) = component else {
        return if record.agent.is_none() {
            Ok(None)
        } else {
            Err("Pinned Agent has no pinned component for its default mode".into())
        };
    };
    let name = record
        .agent
        .as_ref()
        .ok_or("Pinned component has no fixed Session Agent for its default mode")?;
    let agent = component
        .agents
        .iter()
        .find(|agent| &agent.name == name)
        .ok_or("Fixed Session Agent is unavailable in the pinned component")?;
    if let Some(mode) = component.mode() {
        session.validate_mode(mode).map_err(|error| {
            format!(
                "Pinned component default mode is unavailable for the fixed Session Agent: {}",
                error.diagnostic_reason()
            )
        })?;
        return Ok(Some(mode.to_owned()));
    }
    agent
        .modes
        .iter()
        .find(|mode| session.validate_mode(&mode.name).is_ok())
        .map(|mode| Some(mode.name.clone()))
        .ok_or_else(|| "Fixed Session Agent has no valid default mode for this Session kind".into())
}

fn pinned_component_unavailable(digest: &str) -> Error {
    use microcrab_session::ErrorReason;

    const PUBLIC_REMEDY: &str = "Restore the exact Agent component to the configured Server catalog, or start a new Session with the current Agent. The saved Agent pin has not changed.";
    const PRIVATE_REMEDY: &str = "Restore the exact Agent component to the Server's configured Agent catalog, or start a new Session with the current Agent. This Session's Agent pin has not changed.";

    let short = if digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        format!(" (SHA-256 {}…)", digest[..16].to_ascii_lowercase())
    } else {
        String::new()
    };
    Error::Config(ErrorReason::with_private(
        &format!("pinned agent component unavailable{short}. {PUBLIC_REMEDY}"),
        format!("pinned agent component unavailable (SHA-256 {digest}). {PRIVATE_REMEDY}"),
    ))
}

#[cfg(test)]
pub(super) async fn create(
    manager: &Manager,
    record: SessionRecord,
    restore: bool,
) -> Result<Arc<Managed>, Error> {
    create_from(manager, record, restore, None, None).await
}
pub(super) async fn open_session_journal(
    manager: &Manager,
    record: &SessionRecord,
    directory: &Path,
    restore: bool,
) -> Result<
    (
        CreatorJournal,
        Option<microcrab_session::runtime::journal::Recover>,
    ),
    Error,
> {
    let options = JournalOptions {
        max_frame_bytes: manager.config.max_frame_bytes,
    };
    match manager.config.storage {
        #[cfg(feature = "storage-file")]
        Storage::File => {
            CreatorJournal::open_with_options(
                directory
                    .to_str()
                    .ok_or_else(|| Error::config("storage path is not UTF8"))?,
                record.id.clone(),
                true,
                restore,
                options,
            )
            .await
        }
        #[cfg(not(feature = "storage-file"))]
        Storage::File => Err(Error::config("File storage support is not compiled")),
        #[cfg(feature = "storage-sqlite")]
        Storage::Sqlite => {
            CreatorJournal::open_sqlite_with_options(
                manager.config.data_dir.join("storage.sqlite"),
                record.id.clone(),
                restore,
                options,
            )
            .await
        }
        #[cfg(not(feature = "storage-sqlite"))]
        Storage::Sqlite => Err(Error::config("SQLite support is not compiled")),
    }
}

#[cfg(test)]
pub(super) async fn create_from(
    manager: &Manager,
    record: SessionRecord,
    restore: bool,
    fork_source: Option<&super::fork::Source>,
    prepared: Option<PreparedAgent>,
) -> Result<Arc<Managed>, Error> {
    create_admitted(manager, record, restore, fork_source, prepared, None).await
}

fn check_retained_limits(
    manager: &Manager,
    limits: &microcrab_session::Limits,
) -> Result<(), Error> {
    let saved = crate::config::settings::encoded_limits(limits)?;
    let ceilings = crate::config::settings::encoded_limits(&manager.config.limit_ceilings)?;
    for (field, value) in saved.as_object().expect("Limits serialize as object") {
        if value
            .as_u64()
            .zip(ceilings[field].as_u64())
            .is_some_and(|(value, ceiling)| value > ceiling)
        {
            return Err(Error::Config(format!("Frozen Session limits.{field} exceeds the administrator hard ceiling; explicit configuration reconciliation is required").into()));
        }
    }
    Ok(())
}

pub(super) async fn create_admitted(
    manager: &Manager,
    record: SessionRecord,
    restore: bool,
    fork_source: Option<&super::fork::Source>,
    prepared: Option<PreparedAgent>,
    cold_route: Option<(&str, &super::agent_init::ExecutionRoute)>,
) -> Result<Arc<Managed>, Error> {
    let directory = manager.config.data_dir.join("sessions").join(&record.id);
    let host = manager.session_host(&record).await?;
    let pin = manager.pins.session(&record.id).await?;
    let conversation_pin = manager.pins.conversation_session(&record.id).await?;
    let embedded_component = if manager.embedded {
        manager.pins.component(&record.id).await?
    } else {
        None
    };
    let component_identity = pin
        .as_ref()
        .map(|pin| (&pin.component_digest, &pin.discovery_digest))
        .or_else(|| {
            conversation_pin
                .as_ref()
                .map(|pin| (&pin.component_digest, &pin.discovery_digest))
        })
        .or_else(|| {
            embedded_component
                .as_ref()
                .map(|pin| (&pin.component_digest, &pin.discovery_digest))
        });
    if prepared.is_some()
        && (fork_source.is_some() || !matches!(component_identity, Some((Some(_), _))))
    {
        return Err(Error::config(
            "Prepared Agent requires a new pinned Session",
        ));
    }
    // Read the recovery head once, before Resolve. Fresh assembly must still
    // validate the component before creating a destination Journal.
    let retained = if restore {
        Some(open_session_journal(manager, &record, &directory, true).await?)
    } else {
        None
    };
    // A crash may leave just the pre-start checkpoint before directory CAS.
    // Rebuilding it must never repeat an admitted creation or replace history.
    let unpublished = prepared.is_some() && restore;
    if unpublished
        && !retained
            .as_ref()
            .and_then(|(_, point)| point.as_ref())
            .is_some_and(|point| {
                point.state.agent_startup() == microcrab_session::state::AgentStartup::PendingCreate
                    && point.context.items.is_empty()
                    && point.prompt_config == record.prompt_config
            })
    {
        return Err(Error::lifecycle(
            "Agent rebuild requires an unstarted initial checkpoint",
        ));
    }
    let fork_capture = match fork_source {
        Some(source) => Some(Box::new(
            source
                .session
                .prepare_fork(source.selected_mode.as_deref())
                .await?,
        )),
        None => None,
    };
    let selected = match component_identity {
        Some((Some(digest), discovery)) => {
            let mut bootstrap = if record.agent.is_none() {
                None
            } else if let Some(capture) = &fork_capture {
                Some(capture.resolve_bootstrap()?)
            } else {
                retained
                    .as_ref()
                    .and_then(|(_, head)| head.as_ref())
                    .map(ResolveBootstrap::from_recover)
                    .transpose()?
            };
            let candidates = manager
                .resolve_owner_agent_sources(&record.owner, restore)
                .await;
            let digest = digest.clone();
            let host = host.clone();
            let agent = record.agent.clone();
            // The configured preference can differ from the mode selected by
            // the retained Journal. Forks use their selected source checkpoint.
            let mode = retained
                .as_ref()
                .and_then(|(_, head)| head.as_ref())
                .and_then(|head| head.state.selected_mode.clone())
                .or_else(|| fork_source.and_then(|source| source.selected_mode.clone()))
                .or_else(|| record.mode.clone());
            let prepared = if let Some((operation, route)) = cold_route {
                let head = retained
                    .as_ref()
                    .and_then(|(_, point)| point.as_ref())
                    .ok_or_else(|| {
                        Error::lifecycle("Cold Resolve requires selected Session history")
                    })?;
                check_retained_limits(manager, &head.state.limits)?;
                let sources = candidates.clone();
                let expected = digest.clone();
                let component = tokio::task::spawn_blocking(move || {
                    main_components(sources)
                        .0
                        .into_iter()
                        .find(|entry| entry.digest == expected)
                        .ok_or_else(|| pinned_component_unavailable(&expected))
                })
                .await
                .map_err(|_| Error::protocol("Agent catalog worker failed"))??;
                if component.discovery_digest()? != *discovery {
                    return Err(Error::config(
                        "pinned agent discovery differs from session identity",
                    ));
                }
                let mut selected = record.clone();
                selected.mode = mode.clone();
                Some(
                    Box::pin(PreparedAgent::resolve_fresh(
                        manager,
                        &selected,
                        &component,
                        host.clone(),
                        super::assembly::resolution::ResolveFreshInput {
                            limits: head.state.limits.clone(),
                            operation_id: operation,
                            bootstrap: bootstrap.take(),
                            route,
                        },
                    ))
                    .await?,
                )
            } else {
                prepared
            };
            Some(
                tokio::task::spawn_blocking(move || match prepared {
                    Some(prepared) => prepared.admit(
                        &candidates,
                        &digest,
                        &host,
                        agent.as_deref(),
                        mode.as_deref(),
                    ),
                    None => load_pinned(
                        candidates,
                        &digest,
                        host,
                        pinned_selection(agent.as_deref(), mode.as_deref())?,
                        bootstrap.as_ref(),
                    ),
                })
                .await
                .map_err(|_| Error::protocol("Agent selection worker failed"))??,
            )
        }
        Some((None, _)) => None,
        None if manager.embedded => {
            let candidates = manager
                .resolve_owner_agent_sources(&record.owner, false)
                .await;
            let host = host.clone();
            tokio::task::spawn_blocking(move || {
                let mut failure = None;
                for source in candidates {
                    match load(&source, host.clone()) {
                        Ok((guest, digest)) => {
                            let component = ComponentCatalog {
                                digest,
                                source,
                                agents: guest.selection_catalog(),
                            };
                            return Ok(Some((component, guest)));
                        }
                        Err(error @ Error::Diagnostic(_)) if failure.is_none() => {
                            failure = Some(error)
                        }
                        Err(_) => continue,
                    }
                }
                failure.map_or(Ok(None), Err)
            })
            .await
            .map_err(|_| Error::protocol("Agent selection worker failed"))??
        }
        None => return Err(Error::config("session execution identity is missing")),
    };
    let (component, loaded) = selected.unzip();
    let component = component.as_ref();
    if let Some((_, discovery_digest)) = component_identity {
        let discovered = component.map_or(&[][..], |component| component.agents.as_slice());
        if identity_digest(discovered)? != *discovery_digest {
            return Err(Error::config(
                "pinned agent discovery differs from session identity",
            ));
        }
    }
    let prompt_config = record.prompt_config.clone().unwrap_or_default();
    prompt_config.validate()?;
    if !restore && fork_source.is_none() {
        let selected_agent = record.agent.as_ref().and_then(|name| {
            component
                .and_then(|component| component.agents.iter().find(|agent| &agent.name == name))
        });
        prompt_config.render_system(selected_agent)?;
    }
    let component_digest = component.map(|component| component.digest.clone());
    let storage = directory.clone();
    let usage_config = manager.config.clone();
    #[cfg(feature = "storage-sqlite")]
    let usage_scope =
        microcrab_storage::audit::AuditScope::new(&record.owner, &record.id, &record.id);
    let (ledger, aggregate) = tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&storage)?;
        let max_frame_bytes = usage_config.max_frame_bytes;
        let (ledger, aggregate) = match usage_config.storage {
            Storage::File => (
                UsageLedger::open_named_with_frame_bytes(
                    Some(&storage),
                    "usage.jsonl",
                    max_frame_bytes,
                )?,
                UsageLedger::open_named_with_frame_bytes(
                    Some(&storage),
                    "aggregate_usage.jsonl",
                    max_frame_bytes,
                )?,
            ),
            Storage::Sqlite => {
                #[cfg(feature = "storage-sqlite")]
                {
                    let database = usage_config.data_dir.join("storage.sqlite");
                    (
                        UsageLedger::open_sqlite_with_frame_bytes(
                            &database,
                            usage_scope.clone(),
                            "usage.jsonl",
                            max_frame_bytes,
                        )?,
                        UsageLedger::open_sqlite_with_frame_bytes(
                            &database,
                            usage_scope,
                            "aggregate_usage.jsonl",
                            max_frame_bytes,
                        )?,
                    )
                }
                #[cfg(not(feature = "storage-sqlite"))]
                {
                    return Err(Error::config("SQLite support is not compiled"));
                }
            }
        };
        Ok::<_, Error>((ledger, aggregate))
    })
    .await
    .map_err(|_| Error::protocol("Session assembly worker failed"))??;
    let catalog = component
        .map(|component| component.agents.clone())
        .unwrap_or_default();
    let agent = if let Some(name) = record.agent.as_ref() {
        Some(
            loaded
                .as_ref()
                .map_or(&[][..], WasmAgent::agents)
                .iter()
                .find(|agent| {
                    &agent.name == name
                        && agent
                            .modes
                            .iter()
                            .any(|mode| matches!(mode.role, AgentRole::MainAgent | AgentRole::Both))
                })
                .cloned()
                .ok_or_else(|| Error::config("main agent unavailable"))?,
        )
    } else {
        None
    };
    let wasm = loaded
        .as_ref()
        .map(|loaded| loaded.tools())
        .unwrap_or_default();
    let model_admission = super::external_speakers::admission::Admission::new(manager, &record);
    let (journal, mut recover) = match retained {
        Some(opened) => opened,
        None => open_session_journal(manager, &record, &directory, false).await?,
    };
    // Runtime history witnesses a legacy Session's first resolved configuration.
    // Child factories must use the same snapshot as restore/fork, even when the
    // older creator record has no field yet.
    let prompt_config = super::prompt_defaults::retained(
        prompt_config,
        recover.as_ref(),
        fork_source.map(|source| source.session.prompt_config()),
    );
    prompt_config.validate()?;
    let stored_provenance = manager
        .configuration
        .get(&record.owner, "session_prompt_provenance", &record.id)
        .await?
        .and_then(|entry| entry.value)
        .and_then(|value| {
            serde_json::from_value::<microcrab_session::PromptProvenance>(value).ok()
        });
    let client_tools = manager.client_tools(&record.id).await?;
    if let Some(recover) = recover.as_ref() {
        client_tools
            .reconcile_catalog(&recover.context.tools)
            .await?;
    }
    let external = client_tools.registrations().await;
    let mut tools: Vec<_> = wasm.into_iter().map(ToolRegistration::Wasm).collect();
    tools.extend(external.iter().cloned());
    let mut teamwork_tools = Vec::new();
    super::teamwork::extend_external_tools_for_session(
        manager,
        &record.owner,
        &record.id,
        &mut teamwork_tools,
    )
    .await?;
    tools.extend(teamwork_tools.into_iter().map(ToolRegistration::External));
    if let Some(reply) = model_admission.initial_registration().await? {
        tools.push(ToolRegistration::DialogueReply(reply));
    }
    tools.extend([
        ToolRegistration::Builtin(BuiltinTool::Reference),
        ToolRegistration::Builtin(BuiltinTool::Job),
        ToolRegistration::Builtin(BuiltinTool::Sleep),
    ]);
    // Core retains the exact frozen definitions on restore/fork and rejects
    // unadvertised calls; this only registers the applicable native wiring.
    tools.extend(
        microcrab_app_bootstrap::agent_builtins(agent.as_ref(), &catalog)
            .map(ToolRegistration::Builtin),
    );
    let hub = manager
        .read_hubs
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&record.id)
        .and_then(std::sync::Weak::upgrade)
        .unwrap_or_else(|| Arc::new(Hub::new()));
    // Runtime status changes (idle/running/closed) reach the owner's list.
    manager.watch_hub(&hub, &record.owner, &record.id);
    let presentations = Arc::new(super::presentation::Presentations::default());
    let permission_ask = super::permission_ask::PermissionAsk::new(
        record.id.clone(),
        client_tools.clone(),
        hub.clone(),
        presentations.clone(),
    );
    let round_limit =
        super::round_limit::RoundLimit::new(record.id.clone(), client_tools.clone(), hub.clone());
    let attachments = super::attachments::SessionAttachments::new(
        &manager.config.data_dir,
        &record.id,
        manager.config.max_frame_bytes,
    );
    let runtime = Runtime::new(tools, permission_ask.clone())?;
    let runtime = match &loaded {
        Some(guest) => runtime.with_agent_binding(guest.lifecycle())?,
        None => runtime,
    };
    let permissions = runtime.permission_controller();
    let tool_hub = Arc::downgrade(&hub);
    let client_tool_changes = Arc::new(tokio::sync::Notify::new());
    permission_ask.set_change_notifier(client_tool_changes.clone());
    let tool_change = client_tool_changes.clone();
    client_tools.set_observer(Arc::new(move |event| {
        let payload = serde_json::json!({"call": event.call});
        let published = match event.phase {
            super::client_tools::ClientToolPhase::Requested => {
                super::SessionRuntimeEvent::ClientToolRequested(payload)
            }
            super::client_tools::ClientToolPhase::Prepared => {
                super::SessionRuntimeEvent::ClientToolPrepared(payload)
            }
            super::client_tools::ClientToolPhase::Paused => {
                super::SessionRuntimeEvent::ClientToolPaused(payload)
            }
            super::client_tools::ClientToolPhase::Settled => {
                super::SessionRuntimeEvent::ClientToolSettled(payload)
            }
            super::client_tools::ClientToolPhase::CancelRequested => {
                super::SessionRuntimeEvent::ClientToolCancelRequested(payload)
            }
        };
        if let Some(hub) = tool_hub.upgrade() {
            hub.publish(published);
        }
        tool_change.notify_one();
    }));
    let selection = record
        .model_selection
        .as_ref()
        .ok_or_else(|| Error::config("session model selection is missing"))?;
    let selected_route = journal.model_selection().await;
    let legacy_cursor = if selected_route.is_none() {
        journal.cursor().await
    } else {
        None
    };
    let known_legacy = match &legacy_cursor {
        Some(cursor) => super::model::admission::legacy_selection(manager, &record, cursor)
            .await?
            .or_else(|| Some(selection.clone())),
        None => None,
    };
    let applied_selection = fork_source
        .map(|source| source.route.clone())
        .or(selected_route)
        .or(known_legacy.clone())
        .unwrap_or_else(|| selection.clone());
    let legacy_witness = legacy_cursor.zip(known_legacy);
    let auditor = NativeAuditor::open_source_with_observer(
        super::audit::source(
            &manager.config,
            &record.owner,
            &record.id,
            &record.id,
            directory.clone(),
        ),
        journal.history_anchor(),
        RecorderOptions {
            max_frame_bytes: manager.config.max_frame_bytes,
            ..Default::default()
        },
        Some(super::audit::observer(hub.clone())),
    )
    .await
    .map_err(|error| {
        Error::audit_with_private(
            "Session audit recorder could not be opened",
            error.to_string(),
        )
    })?;
    // Creator persists display observations outside Context and ordinary audit retention.
    let display_source = super::display::source(
        &manager.config,
        &record.owner,
        &record.id,
        &record.id,
        directory.clone(),
    );
    let inspect_display = display_source.clone();
    let display_high = tokio::task::spawn_blocking(move || inspect_display.revision())
        .await
        .map_err(|_| Error::audit("display inspection worker failed"))
        .and_then(|result| result)
        .map(|head| head.unwrap_or(0));
    let display_anchor = journal.history_anchor();
    // The Hub owns the recorder; callbacks must never own the Hub or its
    // observer-owning auditor back, otherwise the blocking writer cannot drain.
    let display_auditor = Arc::downgrade(&auditor);
    let display_hub = Arc::downgrade(&hub);
    let committed_hub = Arc::downgrade(&hub);
    let failed_hub = Arc::downgrade(&hub);
    let recorder = microcrab_creator::display::DisplayRecorder::open_with_frame_bytes(
        display_source.clone(),
        Arc::new(move |observation| {
            let anchor = display_anchor.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let operation = display_hub.upgrade().and_then(|hub|hub.operation()).unwrap_or_else(|| format!("inbox:{}:{}",observation.epoch,observation.turn.unwrap_or_default()));
            let identity=display_auditor.upgrade().and_then(|auditor|auditor.request_head(&observation.call_id));
            serde_json::json!({"operation_id":operation,"request_identity":identity,
                "parent_request":anchor.request_head,"history_head":anchor.history_head,"display_lineage":anchor.display_lineage})
        }),
        Arc::new(move |record| {if let Some(hub)=committed_hub.upgrade(){hub.recorded(record);}}),
        Arc::new(move |message| {if let Some(hub)=failed_hub.upgrade(){hub.display_failed(message);}}),
        manager.config.max_frame_bytes,
    ).await;
    let mut anchors = None;
    match (recorder, display_high) {
        (Ok(recorder), Ok(high)) => {
            journal.install_commit_observer(Arc::new(super::display::CheckpointDisplay {
                recorder: recorder.clone(),
                hub: Arc::downgrade(&hub),
                child: None,
            }))?;
            let display_anchors = super::display::anchors::Anchors::new(
                record.id.clone(),
                display_source,
                recorder.clone(),
            );
            let projection_hub = Arc::downgrade(&hub);
            display_anchors.set_failure_handler(Arc::new(move |cause| {
                if let Some(hub) = projection_hub.upgrade() {
                    hub.display_failed(cause);
                }
            }));
            anchors = Some(display_anchors);
            hub.install_recording(recorder, high);
        }
        (Ok(recorder), Err(error)) => {
            let _ = recorder.close().await;
            hub.display_failed(super::safe(error).message);
        }
        (Err(error), _) => hub.display_failed(super::safe(error).message),
    }
    let routing = super::model::Routing::new(
        super::model::target(manager, &record.owner, &applied_selection, hub.clone()).await?,
    )
    .with_dashboard(super::dashboard::SessionSink::new(
        manager.dashboard.clone(),
        &record.owner,
        &record.id,
    ));
    routing.pin_epoch(recover.as_ref().map_or(0, |recover| recover.context.epoch));
    let route_admission = super::model::admission::Admission::new(
        manager,
        &record,
        routing.clone(),
        hub.clone(),
        journal.clone(),
        legacy_witness,
    );
    if let Some(anchors) = anchors {
        routing.install_anchors(anchors);
    }
    let observed_executions = Arc::new(std::sync::Mutex::new(None));
    let observed = super::observation::ObservedAuditor {
        inner: auditor.clone(),
        hub: hub.clone(),
        calls: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        executions: observed_executions.clone(),
        presentations: presentations.clone(),
    };
    let usage = UsageAuditor::new(ledger.clone(), aggregate.clone(), Arc::new(observed));
    let children = Children::default();
    let saved_settings = manager
        .configuration
        .get(&record.owner, "session_effective", &record.id)
        .await?
        .and_then(|record| record.value)
        .map(crate::config::settings::SettingsOverrides::from_stored)
        .transpose()?;
    let roles = match &saved_settings {
        Some(settings) => super::model::model_roles(manager, &record.owner, &record.id, settings, hub.clone()).await?,
        None => Default::default(),
    };
    let limits = match saved_settings.as_ref() {
        Some(settings) => {
            crate::config::settings::limits(&settings.limits, &manager.config.limit_ceilings)
                .map_err(|e| Error::Config(e.into()))?
        }
        None => crate::config::settings::default_limits(),
    };
    // The approved legacy-default projection applies only when this Session did
    // not explicitly configure that field. Mutate the in-memory restore input,
    // never the selected content-addressed node or its frozen Context/State bytes.
    if let Some(recover) = recover.as_mut() {
        let explicit = |field: &str| {
            saved_settings
                .as_ref()
                .is_some_and(|settings| settings.limits.contains_key(field))
        };
        if !explicit("max_rounds") && recover.state.limits.max_rounds == 16 {
            recover.state.limits.max_rounds = crate::config::settings::default_limits()
                .max_rounds
                .min(manager.config.limit_ceilings.max_rounds);
        }
        const LEGACY_CONTEXT_BYTES: usize = 2 * 1024 * 1024;
        if !explicit("max_context_bytes")
            && recover.state.limits.max_context_bytes == LEGACY_CONTEXT_BYTES
            && recover.context.max_bytes == LEGACY_CONTEXT_BYTES
        {
            let current = crate::config::settings::default_limits()
                .max_context_bytes
                .min(manager.config.limit_ceilings.max_context_bytes);
            recover.state.limits.max_context_bytes = current;
            recover.context.max_bytes = current;
        }
    }
    // All remaining frozen custom values retain authority, constrained by the
    // administrator ceiling without silently clipping historical configuration.
    if let Some(recover) = recover.as_ref() {
        check_retained_limits(manager, &recover.state.limits)?;
    }
    let child_client = routing.client(false);
    let live_child_controllers: Arc<
        std::sync::Mutex<
            std::collections::HashMap<
                String,
                std::sync::Weak<microcrab_session::policy::PermissionController>,
            >,
        >,
    > = Arc::default();
    let child_factory = Arc::new(
        NativeChildFactory::new(NativeDelegateConfig {
            children: children.clone(),
            aggregate: aggregate.clone(),
            client: child_client,
            host: host.clone(),
            agent_binding: loaded.as_ref().map(WasmAgent::lifecycle),
            wasm: vec![],
            external: external
                .into_iter()
                .filter_map(|registration| match registration {
                    ToolRegistration::External(tool) => Some(tool),
                    _ => None,
                })
                .collect(),
            catalog: catalog.clone(),
            permissions,
            limits: limits.clone(),
            directory: directory.clone(),
            disk: true,
            system: None,
            auditors: Some(Arc::new(AuditFactory {
                hub: hub.clone(),
                config: manager.config.clone(),
                owner: record.owner.clone(),
                root: record.id.clone(),
            })),
            journals: Some(Arc::new(JournalFactory {
                restore: false,
                parent_id: record.id.clone(),
                child_indexes: Some(manager.child_indexes.clone()),
                #[cfg(feature = "storage-sqlite")]
                owner: record.owner.clone(),
                #[cfg(feature = "storage-sqlite")]
                root: record.id.clone(),
                storage: manager.config.storage,
                journal_options: JournalOptions {
                    max_frame_bytes: manager.config.max_frame_bytes,
                },
                #[cfg(feature = "storage-sqlite")]
                database: manager.config.data_dir.join("storage.sqlite"),
            })),
        })
        .prompt_config(prompt_config.clone())
        .with_model_roles(roles.clone())
        .with_child_configuration(Arc::new(InteractionChildConfiguration {
            tools: client_tools.clone(),
            owner: record.owner.clone(),
            project_id: record.project_id.clone(),
            configuration: manager.configuration.clone(),
            live_controllers: live_child_controllers.clone(),
        }))
        .with_external_source(Arc::new(ClientToolSource(client_tools.clone())))
        .with_permission_adapter(permission_ask.clone())
        .with_round_limit_callback(round_limit.clone())
        .with_attachment_resolver(attachments.clone())
        .with_display_factory(Arc::new(super::display::ChildDisplay::new(
            manager.self_ref.clone(),
            manager.config.clone(),
            record.owner.clone(),
            record.id.clone(),
            routing.clone(),
            hub.clone(),
            manager.child_journals.clone(),
        ))),
    );
    let delegate = microcrab_creator::delegate::OwnedDelegateExecutor::new(
        children.clone(),
        child_factory.clone(),
    );
    let runtime = runtime.with_delegate_executor(Arc::new(delegate));
    let main_client = routing.client(true);
    let naming_admission = super::naming::Admission::new(manager, main_client);
    let prompt_provenance = fork_source
        .map(|source| source.session.prompt_provenance().clone())
        .or_else(|| {
            stored_provenance.filter(|_| {
                recover
                    .as_ref()
                    .is_none_or(|point| point.prompt_config.is_some())
            })
        })
        .unwrap_or_else(|| prompt_config.infer_provenance(agent.as_ref()));
    let builder = Session::builder_arc(naming_admission.clone(), runtime)
        .model_roles(roles)
        .prompt_config(prompt_config)
        .prompt_provenance(prompt_provenance)
        .model_admission(model_admission)
        .turn_routing(route_admission)
        .auto_compaction(
            record
                .auto_compaction
                .clone()
                .unwrap_or_else(|| manager.config.auto_compaction.clone()),
            routing.estimator(manager),
        )
        .round_limit_callback(round_limit.clone())
        .attachment_resolver(attachments)
        .permissions(microcrab_permission::PermissionConfig {
            overrides: record.permissions.clone(),
            review: record.review,
            ..Default::default()
        })
        .session_id(record.id.clone())
        .host(host.clone())
        .limits(limits)
        .catalog(catalog)
        .is_main(true)
        .auditor(usage)
        .journal(journal.clone())
        .dialogue_reply_store_with(super::external_inbox::reply::store_factory(
            &manager.config,
            &record,
        ));
    let builder = if let Some(agent) = agent {
        builder.agent(agent)
    } else {
        builder
    };
    // Publish Managed before Session.start: effectful init may ask the existing
    // socket executor for permission. Slot owns startup admission, cancellation
    // and failure publication after this pure build/restore phase returns.
    let initial_mode = match fork_source {
        Some(source) => source.selected_mode.as_deref(),
        None if recover.is_none() => record.mode.as_deref(),
        None => None,
    };
    let fresh_session = fork_source.is_none() && recover.is_none();
    if fresh_session && let Some(project_id) = record.project_id.as_deref() {
        manager
            .personal_library
            .mount_project_to_session(&record.owner, project_id, &record.id)
            .await?;
    }
    let assembled_refs = assemble_session_references(manager, &record, host.clone()).await?;
    let builder = builder
        .references(assembled_refs)
        .default_writable_reference("references");

    let initialized = async {
        let preparation = match (fork_capture, recover) {
            (Some(capture), _) => {
                microcrab_app_bootstrap::session::Preparation::PreparedFork(capture)
            }
            (None, Some(recover)) => {
                microcrab_app_bootstrap::session::Preparation::Restore(Box::new(recover))
            }
            (None, None) => microcrab_app_bootstrap::session::Preparation::Create,
        };
        let session = microcrab_app_bootstrap::session::prepare(builder, preparation).await?;
        if let Err(error) = session
            .permission_controller()
            .bind_project_id(record.project_id.as_deref())
        {
            let _ = session.close().await;
            return Err(Error::config_with_private(
                error.public_reason(),
                error.to_string(),
            ));
        }
        // A fork retains its historical mode, even if the source's live/manual
        // selection or the copied creator configuration has since changed.
        // Restore already applies the exact saved policy in Core.
        if let Some(mode) = initial_mode
            && (fork_source.is_none() || session.state().selected_mode.as_deref() != Some(mode))
            && let Err(error) = session.select_mode(mode).await
        {
            let _ = session.close().await;
            return Err(error);
        }
        client_tools.install_secret_state(&session).await?;
        Ok::<Session, Error>(session)
    }
    .await;
    let session = match initialized {
        Ok(session) => session,
        Err(error) => {
            let _ = children.close().await;
            let _ = auditor.close().await;
            let _ = microcrab_session::Journal::close(&journal).await;
            return Err(error);
        }
    };
    if let Some(registrations) = client_tools.pending_registrations().await {
        let mut pending: Vec<Arc<dyn microcrab_session::runtime::tool::Tool>> = registrations
            .into_iter()
            .filter_map(|entry| match entry {
                ToolRegistration::External(tool) => Some(tool),
                _ => None,
            })
            .collect();
        super::teamwork::extend_external_tools_for_session(
            manager,
            &record.owner,
            &record.id,
            &mut pending,
        )
        .await?;
        session.replace_external_tools(pending).await?;
    }
    *observed_executions
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(Arc::downgrade(&session.executions()));
    let slot = manager
        .registry
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&record.id)
        .cloned();
    // A Chat Only fork still waits for explicit open, without a browser executor.
    if let Some(slot) = &slot {
        let state = session.state();
        if state.unstarted_agent_fork()
            || ((fresh_session || unpublished)
                && state.agent_startup() == microcrab_session::state::AgentStartup::PendingCreate
                && super::agent_init::defer_for_record(manager, &record))
        {
            slot.initialization_deferred.store(true, Ordering::Release);
        }
    }
    let default_mode = default_mode(component, &record, &session);
    let managed = Arc::new(Managed {
        host_flavor: record
            .project_id
            .is_none()
            .then(|| manager.conversation_flavors.get(&record.owner, &record.id))
            .flatten(),
        session,
        slot: slot.as_ref().map(Arc::downgrade).unwrap_or_default(),
        routing,
        applied_roles: std::sync::Mutex::new(
            saved_settings
                .as_ref()
                .map(super::model::AppliedRoles::from_settings)
                .unwrap_or_default(),
        ),
        journal,
        host,
        children,
        auditor,
        client_tools,
        permission_ask,
        presentations: presentations.clone(),
        round_limit,
        ledger,
        aggregate,
        statistics: super::statistics::Statistics::with_metadata(
            &manager.config,
            &record.id,
            manager.model_metadata.clone(),
        )
        .scoped(&record.owner),
        statistics_events: Mutex::new(None),
        record: Mutex::new(record.clone()),
        commands: Mutex::new(()),
        worker: Mutex::new(None),
        child_drivers: Mutex::new(tokio::task::JoinSet::new()),
        child_factory,
        live_child_controllers,
        tool_task_events: Mutex::new(None),
        naming: super::NamingState {
            task: Mutex::new(None),
            auto: AtomicBool::new(
                saved_settings
                    .as_ref()
                    .and_then(|settings| settings.auto_naming)
                    .unwrap_or(manager.config.auto_rename),
            ),
            guest_rename_active: AtomicBool::new(false),
            admission: naming_admission.clone(),
            token: tokio_util::sync::CancellationToken::new(),
        },
        hub,
        flags: super::ManagedFlags {
            closing: AtomicBool::new(false),
            close_token: tokio_util::sync::CancellationToken::new(),
            faulted: AtomicBool::new(false),
            suspended: AtomicBool::new(false),
        },
        component: component_digest,
        default_mode,
        cleanup: Mutex::new(None),
    });
    naming_admission.install(&managed);
    // The Session persists task transitions and owns autonomous turns. This
    // watcher only publishes their read model, including idle answer wake-ups
    // which have no public command worker to refresh the finished transcript.
    // It holds no Managed owner while waiting and exits on close.
    let task_registry = managed.session.executions();
    let mut task_changes = task_registry.subscribe();
    let mut completed_turns = managed.session.subscribe_turns();
    let mut inbox_activity = managed.session.subscribe_activity();
    // The Context watch follows admitted input, validated replies and real tool
    // results. Streaming observations remain advisory and never enter snapshots.
    let mut conversation_changes = managed.session.context_measurement_changes();
    let mut executor_changes = managed.client_tools.executor_changes();
    let task_client_tools = Arc::downgrade(&managed.client_tools);
    let mut turn_changes = managed.hub.turn_changes();
    let task_hub = managed.hub.clone();
    let task_close = managed.flags.close_token.clone();
    let task_owner = Arc::downgrade(&managed);
    let task_manager = manager.self_ref.clone();
    let child_status_owner = record.owner.clone();
    let child_status_parent = record.id.clone();
    *managed.tool_task_events.lock().await = Some(tokio::spawn(async move {
        let mut projection = ProjectionRetry::default();
        let mut last_child_statuses: std::collections::HashMap<String, serde_json::Value> =
            std::collections::HashMap::new();
        let mut last_synced_revs: std::collections::HashMap<String, u64> =
            std::collections::HashMap::new();
        loop {
            let mut notification = true;
            tokio::select! {
                biased;
                _ = task_close.cancelled() => break,
                // Keep the timer ahead of busy event sources: an event storm must
                // not postpone the capped retry indefinitely.
                _ = ProjectionRetry::wait(projection.deadline()) => notification = false,
                changed = task_changes.changed() => {
                    if changed.is_err() { break; }
                    let snapshots = task_registry.snapshot();
                    match super::presentation::executions(&snapshots, &presentations) {
                        Ok(rows) => task_hub.executions(rows),
                        Err(error) => tracing::warn!(reason = %microcrab_protocol::diagnostic::json_reason(&error), "Tool task projection failed"),
                    }
                    let owner_opt = task_owner.upgrade();
                    let manager_opt = task_manager.upgrade();
                    for row in snapshots {
                        let Some(binding) = row.delegate_child else {
                            continue;
                        };
                        let live = owner_opt
                            .as_ref()
                            .and_then(|o| o.session.inspect_child(&binding.session_id, &binding.target).ok());
                        let ctrl = owner_opt
                            .as_ref()
                            .and_then(|o| {
                                o.live_child_controllers
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .get(&binding.session_id)
                                    .and_then(std::sync::Weak::upgrade)
                            })
                            .or_else(|| live.as_ref().map(|s| s.permission_controller()));
                        if let (Some(ctrl), Some(mgr)) = (ctrl, manager_opt.as_ref())
                            && let Ok(snap) = ctrl.snapshot()
                            && last_synced_revs.get(&binding.session_id).copied() != Some(snap.revision)
                        {
                            match super::child_permissions::sync_live_child_permissions(
                                mgr.configuration.as_ref(),
                                &child_status_owner,
                                &binding.session_id,
                                &ctrl,
                            )
                            .await
                            {
                                Ok(()) => {
                                    last_synced_revs.insert(binding.session_id.clone(), snap.revision);
                                }
                                Err(err) => {
                                    tracing::debug!(error = %err, child_id = %binding.session_id, "Child permission sync skipped");
                                }
                            }
                        }
                        let interaction = live
                            .as_ref()
                            .and_then(|s| s.communication_identity().map(|c| c.interaction));
                        let mode = live.as_ref().and_then(|s| s.state().selected_mode);
                        let accepts_user_input = owner_opt
                            .as_ref()
                            .and_then(|o| o.session.child_accepts_user_input(&binding.session_id).ok())
                            .unwrap_or(false);
                        let status_str = serde_json::to_value(row.status)
                            .ok()
                            .and_then(|v| v.as_str().map(str::to_owned))
                            .unwrap_or_else(|| "unknown".into());
                        let editable = super::child_permissions::is_child_editable(
                            &status_str,
                            interaction,
                            accepts_user_input,
                            true,
                        );
                        let payload = serde_json::json!({
                            "parent_session_id": child_status_parent,
                            "controlling_session_id": child_status_parent,
                            "child_id": binding.session_id,
                            "name": binding.target,
                            "target": binding.target,
                            "execution_id": row.execution_id.0,
                            "call_id": row.call_id,
                            "status": status_str,
                            "interaction": interaction,
                            "mode": mode,
                            "accepts_user_input": accepts_user_input,
                            "editable": editable,
                            "history_path": format!("/api/v1/sessions/{child_status_parent}/children/{}", binding.session_id),
                        });
                        if last_child_statuses.get(&binding.session_id) != Some(&payload) {
                            last_child_statuses.insert(binding.session_id, payload.clone());
                            task_hub.publish(super::SessionRuntimeEvent::ChildStatus(payload));
                        }
                    }
                }
                turn = completed_turns.recv() => {
                    match turn {
                        Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            if let (Some(managed), Some(manager)) = (task_owner.upgrade(), task_manager.upgrade())
                                && managed.session.take_pending_rename()
                            {
                                super::naming::start_guest_rename(managed, manager);
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
                changed = inbox_activity.changed() => {
                    if changed.is_err() { break; }
                }
                changed = executor_changes.changed() => {
                    if changed.is_err() { break; }
                    let lease = executor_changes.borrow_and_update().clone();
                    if !lease.as_ref().is_some_and(|lease| task_client_tools.upgrade().is_some_and(|tools| tools.input_handoff_notified(lease))) {
                        task_hub.publish(super::SessionRuntimeEvent::ClientToolsLeaseChanged(
                            serde_json::json!({"executor_connected": lease.is_some()}),
                        ));
                    }
                    continue;
                }
                changed = conversation_changes.changed() => {
                    if changed.is_err() { break; }
                }
                changed = turn_changes.changed() => {
                    if changed.is_err() { break; }
                }
                _ = client_tool_changes.notified() => {}
            }
            if notification {
                projection.changed();
            }
            let (Some(owner), Some(manager)) = (task_owner.upgrade(), task_manager.upgrade())
            else {
                break;
            };
            if owner.flags.closing.load(Ordering::Acquire) {
                break;
            }
            let settlement = tokio::select! {
                biased;
                _ = task_close.cancelled() => break,
                result = async {
                    super::inbox::settle_round_stop(&manager, &owner).await?;
                    super::inbox::settle_failure(&manager, &owner).await
                } => result,
            };
            if let Err(error) = settlement {
                tracing::warn!(error_code = %super::safe(error).code, "Autonomous inbox failure receipt publication failed");
                owner
                    .hub
                    .publish(super::SessionRuntimeEvent::ResyncRequired(
                        super::ResyncReason::InboxReceiptFailed,
                    ));
            }
            let Some(generation) = projection.attempt(tokio::time::Instant::now()) else {
                continue;
            };
            let refreshed = tokio::select! {
                biased;
                _ = task_close.cancelled() => break,
                result = view::refresh_for_observer(manager.directory.as_ref(), &owner, &manager.config.provider.model) => result,
            };
            let resync = projection.finished(
                generation,
                refreshed.as_ref().map(|_| ()),
                tokio::time::Instant::now(),
            );
            if resync && let Err(error) = refreshed {
                tracing::warn!(error_code = %super::safe(error).code, "Session transition snapshot refresh failed");
                owner
                    .hub
                    .publish(super::SessionRuntimeEvent::ResyncRequired(
                        super::ResyncReason::InboxSnapshotFailed,
                    ));
            }
        }
    }));
    let mut measurement_changes = managed.session.context_measurement_changes();
    let mut metadata_changes = manager.model_metadata.changes();
    let mut statistics_notifications = managed.hub.subscribe().receiver;
    let statistics_close = managed.flags.close_token.clone();
    let statistics_owner = Arc::downgrade(&managed);
    let statistics_manager = manager.self_ref.clone();
    *managed.statistics_events.lock().await = Some(tokio::spawn(async move {
        loop {
            let refresh = tokio::select! {
                biased;
                _ = statistics_close.cancelled() => break,
                changed = measurement_changes.changed() => { if changed.is_err() { break; } true },
                changed = metadata_changes.changed() => { if changed.is_err() { break; } true },
                event = statistics_notifications.recv() => match event {
                    Ok(event) => matches!(&event.event, super::SessionRuntimeEvent::AuditAvailable(_)),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => true,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            };
            if !refresh {
                continue;
            }
            let (Some(owner), Some(manager)) =
                (statistics_owner.upgrade(), statistics_manager.upgrade())
            else {
                break;
            };
            let result = async {
                let record = owner.record.lock().await.clone();
                let witness = super::statistics::PublicationWitness::capture(&owner, &record)?;
                let operations = manager
                    .directory
                    .list_operations(&record.owner, &record.id)
                    .await?;
                let value = owner
                    .statistics
                    .snapshot(&owner, &record, &operations, &witness)
                    .await?;
                witness.publish(&owner, value, false).await
            };
            let result = tokio::select! {
                biased;
                _ = statistics_close.cancelled() => break,
                result = result => result,
            };
            match result {
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(error_code = %super::safe(error).code, "Statistics projection failed")
                }
            }
        }
    }));
    // A retained accepted/running receipt from a previous process is ambiguous:
    // reconcile it visibly; never rerun an external effect on restoration.
    let initialized = async {
        for mut operation in manager
            .directory
            .list_operations(&record.owner, &record.id)
            .await?
        {
            if super::commands::project_restart_interruption(&manager.instance, &mut operation) {
                let revision = operation.revision;
                operation.revision += 1;
                operation.updated_at_ms = super::now().max(operation.updated_at_ms);
                manager
                    .directory
                    .replace_operation(&record.owner, revision, operation)
                    .await?;
            }
        }
        view::refresh(
            manager.directory.as_ref(),
            &managed,
            &manager.config.provider.model,
        )
        .await?;
        Ok::<_, Error>(())
    }
    .await;
    if let Err(error) = initialized {
        let _ = manager.close_managed(&managed).await;
        return Err(error);
    }
    Ok(managed)
}
struct ClientToolSource(Arc<super::client_tools::ClientTools>);
#[async_trait]
impl microcrab_creator::delegate::ExternalToolSource for ClientToolSource {
    async fn tools(&self) -> Result<Vec<Arc<dyn microcrab_session::runtime::tool::Tool>>, Error> {
        Ok(self
            .0
            .registrations()
            .await
            .into_iter()
            .filter_map(|registration| match registration {
                ToolRegistration::External(tool) => Some(tool),
                _ => None,
            })
            .collect())
    }
}

struct InteractionChildConfiguration {
    tools: Arc<super::client_tools::ClientTools>,
    owner: String,
    project_id: Option<String>,
    configuration: Arc<dyn microcrab_storage::configuration::Configuration>,
    live_controllers: Arc<
        std::sync::Mutex<
            std::collections::HashMap<
                String,
                std::sync::Weak<microcrab_session::policy::PermissionController>,
            >,
        >,
    >,
}
#[async_trait::async_trait]
impl microcrab_creator::delegate::ChildConfiguration for InteractionChildConfiguration {
    fn validate_guest(&self, guest: &WasmAgent) -> Result<(), Error> {
        validate_server_tools(guest)
    }

    async fn apply(&self, child: &Session) -> Result<(), Error> {
        self.tools.install_secret_state(child).await?;
        child
            .permission_controller()
            .bind_project_id(self.project_id.as_deref())
            .map_err(|error| {
                Error::config_with_private(error.public_reason(), error.to_string())
            })?;
        super::child_permissions::hydrate_live_child(
            self.configuration.as_ref(),
            &self.owner,
            child,
        )
        .await?;
        self.live_controllers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                child.process_control().session_id().to_owned(),
                Arc::downgrade(&child.permission_controller()),
            );
        super::naming::spawn_child_rename_watcher(
            child.clone(),
            self.owner.clone(),
            self.configuration.clone(),
        );
        Ok(())
    }
}

pub(super) async fn restore_child(
    manager: &Manager,
    parent: &Managed,
    directory: &Path,
    id: &str,
) -> Result<Session, Error> {
    let record = parent.record.lock().await.clone();
    let factory = JournalFactory {
        restore: true,
        parent_id: record.id.clone(),
        child_indexes: Some(manager.child_indexes.clone()),
        storage: manager.config.storage,
        journal_options: JournalOptions {
            max_frame_bytes: manager.config.max_frame_bytes,
        },
        #[cfg(feature = "storage-sqlite")]
        owner: record.owner,
        #[cfg(feature = "storage-sqlite")]
        root: record.id,
        #[cfg(feature = "storage-sqlite")]
        database: manager.config.data_dir.join("storage.sqlite"),
    };
    // Register the exact existing owner/root/child audit scope through the same port.
    // Opening this Journal does not allocate a child directory or record.
    let journal = factory.open(directory, id).await?;
    let child = parent
        .child_factory
        .restore_child(&parent.session, directory, journal)
        .await?;
    Ok(child.session)
}

struct JournalFactory {
    restore: bool,
    parent_id: String,
    child_indexes: Option<
        Arc<
            std::sync::Mutex<
                std::collections::HashMap<String, super::child_inspection::ChildIndex>,
            >,
        >,
    >,
    storage: Storage,
    journal_options: JournalOptions,
    #[cfg(feature = "storage-sqlite")]
    owner: String,
    #[cfg(feature = "storage-sqlite")]
    root: String,
    #[cfg(feature = "storage-sqlite")]
    database: PathBuf,
}
#[async_trait]
impl ChildJournalFactory for JournalFactory {
    async fn usage(
        &self,
        directory: &Path,
        session_id: &str,
    ) -> Result<Option<UsageLedger>, Error> {
        #[cfg(not(feature = "storage-sqlite"))]
        let _ = session_id;
        let max_frame_bytes = self.journal_options.max_frame_bytes;
        if self.storage == Storage::File {
            let directory = directory.to_owned();
            return tokio::task::spawn_blocking(move || {
                UsageLedger::open_named_with_frame_bytes(
                    Some(&directory),
                    "usage.jsonl",
                    max_frame_bytes,
                )
            })
            .await
            .map_err(|_| Error::audit("child usage open worker failed"))?
            .map(Some);
        }
        #[cfg(feature = "storage-sqlite")]
        {
            let database = self.database.clone();
            let scope =
                microcrab_storage::audit::AuditScope::new(&self.owner, &self.root, session_id);
            tokio::task::spawn_blocking(move || {
                UsageLedger::open_sqlite_with_frame_bytes(
                    &database,
                    scope,
                    "usage.jsonl",
                    max_frame_bytes,
                )
            })
            .await
            .map_err(|_| Error::audit("child usage open worker failed"))?
            .map(Some)
        }
        #[cfg(not(feature = "storage-sqlite"))]
        {
            Err(Error::config("SQLite support is not compiled"))
        }
    }

    async fn open(&self, directory: &Path, session_id: &str) -> Result<CreatorJournal, Error> {
        let newly_created = !self.restore && !directory.join("creator.json").exists();
        let journal = match self.storage {
            Storage::File => {
                #[cfg(feature = "storage-file")]
                {
                    CreatorJournal::open_with_options(
                        directory
                            .to_str()
                            .ok_or_else(|| Error::config("child path is not UTF8"))?,
                        session_id.into(),
                        true,
                        self.restore,
                        self.journal_options,
                    )
                    .await?
                    .0
                }
                #[cfg(not(feature = "storage-file"))]
                {
                    return Err(Error::config("File storage support is not compiled"));
                }
            }
            Storage::Sqlite => {
                #[cfg(feature = "storage-sqlite")]
                {
                    let source = microcrab_storage::audit::AuditSource::Sqlite {
                        database: self.database.clone(),
                        scope: microcrab_storage::audit::AuditScope::new(
                            &self.owner,
                            &self.root,
                            session_id,
                        ),
                    };
                    // Register scope before a child Journal can commit. A failed
                    // partial assembly still belongs to its root's hard deletion.
                    tokio::task::spawn_blocking(move || source.open().map(drop))
                        .await
                        .map_err(|_| Error::audit("child scope worker failed"))??;
                    CreatorJournal::open_sqlite_with_options(
                        &self.database,
                        session_id.into(),
                        self.restore,
                        self.journal_options,
                    )
                    .await?
                    .0
                }
                #[cfg(not(feature = "storage-sqlite"))]
                {
                    return Err(Error::config("SQLite support is not compiled"));
                }
            }
        };
        if newly_created && let Some(cache) = &self.child_indexes {
            let cache = cache.clone();
            let parent_id = self.parent_id.clone();
            let directory = directory.to_owned();
            let child_id = session_id.to_owned();
            tokio::task::spawn_blocking(move || {
                super::child_inspection::record_child_index(
                    &cache, &parent_id, &directory, &child_id,
                )
            })
            .await
            .map_err(|_| Error::audit("child index worker failed"))??;
        }
        Ok(journal)
    }
}
struct AuditFactory {
    hub: Arc<Hub>,
    config: Config,
    owner: String,
    root: String,
}
#[async_trait]
impl ChildAuditorFactory for AuditFactory {
    async fn create(
        &self,
        directory: &Path,
        journal: &CreatorJournal,
    ) -> Result<Arc<dyn Auditor>, Error> {
        self.create_native(directory, journal)
            .await?
            .map(|auditor| auditor as Arc<dyn Auditor>)
            .ok_or_else(|| Error::audit("Native child auditor unavailable"))
    }
    async fn create_native(
        &self,
        directory: &Path,
        journal: &CreatorJournal,
    ) -> Result<Option<Arc<NativeAuditor>>, Error> {
        let child_session_id = directory
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| Error::config("child audit identity unavailable"))?
            .to_owned();
        let source = super::audit::source(
            &self.config,
            &self.owner,
            &self.root,
            &child_session_id,
            directory.to_owned(),
        );
        let hub = self.hub.clone();
        let observer: microcrab_creator::audit::CommitObserver = Arc::new(move |commit| {
            if let Ok(mut value) = serde_json::to_value(commit) {
                value["child_session_id"] = serde_json::json!(child_session_id);
                hub.publish(super::SessionRuntimeEvent::AuditAvailable(value));
            }
        });
        NativeAuditor::open_source_with_observer(
            source,
            journal.history_anchor(),
            RecorderOptions {
                max_frame_bytes: self.config.max_frame_bytes,
                ..Default::default()
            },
            Some(observer),
        )
        .await
        .map(Some)
        .map_err(|error| {
            Error::audit_with_private(
                "Child Session audit recorder could not be opened",
                error.to_string(),
            )
        })
    }
}

async fn assemble_session_references(
    manager: &Manager,
    record: &microcrab_storage::directory::SessionRecord,
    host: Arc<dyn Host>,
) -> Result<Vec<microcrab_session::DynReference>, Error> {
    use super::library::{MediaReference, PersonalLibraryReference, SessionLibraryBacking};
    use microcrab_host_api::{
        CompositeReference, DynReference, GlobRequest, HostMarkdownReference, HostSkillsReference,
    };
    let cancel = tokio_util::sync::CancellationToken::new();
    let backing = Arc::new(SessionLibraryBacking::new(
        manager.self_ref.clone(),
        record.owner.clone(),
        record.id.clone(),
        record.project_id.clone(),
        host.clone(),
        manager.personal_library.clone(),
        manager.config.personal_library.limits(),
    ));
    let personal_ref = DynReference::new(PersonalLibraryReference::new(backing.clone()))?;
    let media_ref = DynReference::new(MediaReference::new(backing))?;

    let caps = host.tool_capabilities();
    let has_fs = caps.iter().any(|c| c == "read") && caps.iter().any(|c| c == "glob");

    let mut reference_members = vec![personal_ref];
    let mut skill_members = vec![DynReference::new(
        manager.build_git_skills_reference(
            &record.owner,
            manager
                .git_skill_repos_for_owner(&record.owner)
                .await
                .unwrap_or_default(),
        ),
    )?];

    if record.project_id.is_some() && has_fs {
        if let Ok(found_agents) = host
            .glob(
                GlobRequest {
                    root: PathBuf::from("."),
                    pattern: "AGENTS.md".into(),
                    include_hidden: false,
                    include_ignored: false,
                    include_directories: false,
                    max_results: 4,
                },
                cancel.clone(),
            )
            .await
            && !found_agents.entries.is_empty()
        {
            reference_members.push(DynReference::new(HostMarkdownReference::from_host(
                "host_markdown",
                host.clone(),
                vec![PathBuf::from("AGENTS.md")],
            ))?);
        }
        if let Ok(found_skills) = host
            .glob(
                GlobRequest {
                    root: PathBuf::from("."),
                    pattern: "**/SKILL.md".into(),
                    include_hidden: false,
                    include_ignored: false,
                    include_directories: false,
                    max_results: 64,
                },
                cancel,
            )
            .await
            && !found_skills.entries.is_empty()
        {
            skill_members.push(DynReference::new(HostSkillsReference::from_host(
                "host_skills",
                host,
                vec![PathBuf::from(".")],
            ))?);
        }
    }

    let references_kind = if reference_members.len() == 1 {
        reference_members.pop().expect("one member")
    } else {
        DynReference::new(CompositeReference::new("references", reference_members))?
    };
    let skills_kind = if skill_members.len() == 1 {
        skill_members.pop().expect("one member")
    } else {
        DynReference::new(CompositeReference::new("skills", skill_members))?
    };

    let teamwork_ref =
        DynReference::new(super::teamwork::reference::TeamworkTopologyReference::new(
            manager.self_ref.clone(),
            record.owner.clone(),
            record.id.clone(),
        ))?;

    Ok(vec![references_kind, skills_kind, media_ref, teamwork_ref])
}
