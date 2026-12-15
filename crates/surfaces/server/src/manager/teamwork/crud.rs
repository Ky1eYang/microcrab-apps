//! Owner-scoped Teamwork CRUD, Host project validation, and member external-speaker synchronization.
use super::{
    super::{Manager, commands, now, safe, unavailable},
    check_member_shape, generate_teamwork_id, speaker_identity_for, validate_opt_in_list,
};
use microcrab_protocol::application::{Command, VERSION, WireError};
use microcrab_storage::{TeamworkMember, TeamworkRecord, teamwork::TEAMWORK_RECORD_VERSION};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateTeamworkRequest {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) description: String,
    pub(crate) host_project_id: String,
    #[serde(default)]
    pub(crate) component: Option<String>,
    #[serde(default)]
    pub(crate) agent: Option<String>,
    #[serde(default)]
    pub(crate) mode: Option<String>,
    #[serde(default)]
    pub(crate) model_selection: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateTeamworkRequest {
    pub(crate) expected_revision: u64,
    #[serde(default)]
    pub(crate) name: Option<String>,
    #[serde(default)]
    pub(crate) description: Option<String>,
    #[serde(default)]
    pub(crate) host_project_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemberInput {
    pub(crate) alias: String,
    pub(crate) project_id: String,
    pub(crate) session_id: String,
    #[serde(default)]
    pub(crate) role_summary: String,
    #[serde(default = "default_enabled")]
    pub(crate) enabled: bool,
}

fn default_enabled() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReplaceMembersRequest {
    pub(crate) expected_revision: u64,
    pub(crate) members: Vec<MemberInput>,
    #[serde(default)]
    pub(crate) enable_project_external_messaging: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct OpenDialogueSummary {
    pub(crate) dialogue_id: String,
    pub(crate) admitted_turn: Option<u64>,
    pub(crate) chunks_received: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) forwarding_error: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct TeamworkMemberView {
    pub(crate) alias: String,
    pub(crate) project_id: String,
    pub(crate) project_name: Option<String>,
    pub(crate) session_id: String,
    pub(crate) session_title: Option<String>,
    pub(crate) agent: Option<String>,
    pub(crate) agent_description: String,
    pub(crate) mode: Option<String>,
    pub(crate) mode_description: String,
    pub(crate) role_summary: String,
    pub(crate) enabled: bool,
    pub(crate) available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) diagnostic: Option<&'static str>,
    pub(crate) session_status: String,
    pub(crate) external_messaging_enabled: bool,
    pub(crate) open_dialogues: Vec<OpenDialogueSummary>,
}

#[derive(Debug, Serialize)]
pub(crate) struct TeamworkView {
    pub(crate) id: String,
    pub(crate) owner: String,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) host_project_id: String,
    pub(crate) host_project_name: Option<String>,
    pub(crate) host_connected: bool,
    pub(crate) teamwork_session_id: String,
    pub(crate) teamwork_session_status: String,
    pub(crate) revision: u64,
    pub(crate) created_at_ms: u64,
    pub(crate) updated_at_ms: u64,
    pub(crate) members: Vec<TeamworkMemberView>,
}

fn not_found() -> WireError {
    WireError::new("not_found", "Teamwork was not found")
}

fn invalid_params(message: impl Into<String>) -> WireError {
    WireError::new("invalid_params", message)
}

fn map_store_error(error: microcrab_session::Error) -> WireError {
    let reason = error.diagnostic_reason();
    if reason.contains("teamwork revision conflict") {
        WireError::new("revision_conflict", "Teamwork changed; reload before saving")
    } else if matches!(error, microcrab_session::Error::Config(_)) {
        WireError::new("invalid_params", reason)
    } else {
        safe(error)
    }
}

async fn session_runtime_status(manager: &Manager, owner: &str, session_id: &str) -> String {
    let slot = manager
        .registry
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(session_id)
        .cloned();
    if let Some(slot) = slot
        && let Some(managed) = slot.active.lock().await.as_ref()
    {
            let rec = managed.record.lock().await;
            if rec.owner == owner {
                if managed.flags.faulted.load(std::sync::atomic::Ordering::Acquire) {
                    return "faulted".into();
                }
                if managed.hub.operation().is_some()
                    || managed.session.inbox_snapshot().active
                {
                    return "running".into();
                }
                return "idle".into();
            }
    }
    "idle".into()
}

async fn refresh_live_coordinator_state(manager: &Manager, owner: &str, session_id: &str) {
    let slot = manager
        .registry
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(session_id)
        .cloned();
    let Some(slot) = slot else {
        return;
    };
    let managed = slot.active.lock().await.clone();
    let Some(managed) = managed else {
        return;
    };
    let same_owner = managed.record.lock().await.owner == owner;
    if same_owner {
        let _ = managed.session.refresh_references().await;
    }
}

fn static_member_mode<'a>(
    components: &'a [super::super::assembly::MainComponent],
    digest: Option<&str>,
    name: &str,
    mode: &str,
) -> Option<&'a str> {
    let mut matches = components
        .iter()
        .filter(|component| digest.is_none_or(|pin| component.digest == pin))
        .filter_map(|component| component.main_agent(name));
    let agent = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    agent.modes.iter().find(|entry| entry.name == mode && entry.role.allows_main())
        .map(|entry| entry.description.as_str())
}

async fn resolve_member_agent_descriptions(
    manager: &Manager,
    owner: &str,
    sessions: &[Option<microcrab_storage::SessionRecord>],
) -> Vec<(String, String)> {
    let mut descriptions = vec![Default::default(); sessions.len()];
    let mut missing = Vec::new();
    let root = manager.config.data_dir.join("sessions");
    for (index, session) in sessions.iter().enumerate() {
        let Some(record) = session else { continue };
        let Some(name) = record.agent.as_deref() else { continue };
        let Ok(point) = manager.child_checkpoint(&root.join(&record.id), &record.id).await else {
            tracing::warn!("Cannot inspect Teamwork member checkpoint for display");
            continue;
        };
        let recover = point.as_ref().map(|point| &point.checkpoint.recover);
        let history = recover.and_then(|recover| recover.agent.as_ref());
        if history.is_some_and(|agent| agent.name() != Some(name)) {
            continue;
        }
        let description = history.and_then(|agent| agent.description()).unwrap_or_default();
        descriptions[index] = (description.to_owned(), String::new());
        let Some(mode) = record.mode.as_deref() else { continue };
        if let Some(text) = history.and_then(|agent| agent.mode_description(mode)) {
            descriptions[index].1 = text.to_owned();
            continue;
        }
        // A failed pin lookup is not evidence of an unpinned Session.
        let Ok(pin) = manager.pins.session(&record.id).await else {
            tracing::warn!("Cannot inspect Teamwork member pin for display");
            continue;
        };
        let recorded = recover.and_then(|recover| recover.state.agent_component());
        let pinned = pin.and_then(|pin| pin.component_digest);
        if let (Some(a), Some(b)) = (recorded, pinned.as_deref()) && a != b {
            continue;
        }
        missing.push((index, recorded.map(str::to_owned).or(pinned), name, mode));
    }
    if !missing.is_empty() {
        let sources = manager.resolve_owner_agent_sources(owner, false).await;
        let Ok((components, unavailable)) = tokio::task::spawn_blocking(move || {
            super::super::assembly::main_components(sources)
        }).await else {
            tracing::warn!("Teamwork member catalog worker failed");
            return descriptions;
        };
        for (index, digest, name, mode) in missing {
            if digest.is_none() && unavailable != 0 {
                continue;
            }
            if let Some(text) = static_member_mode(&components, digest.as_deref(), name, mode) {
                descriptions[index].1 = text.to_owned();
            }
        }
    }
    descriptions
}

pub(crate) async fn project_teamwork_view(
    manager: &Manager,
    owner: &str,
    record: TeamworkRecord,
) -> Result<TeamworkView, WireError> {
    project_teamwork_view_inner(manager, owner, record, true).await
}

pub(crate) async fn project_teamwork_topology_summary(
    manager: &Manager,
    owner: &str,
    record: TeamworkRecord,
) -> Result<TeamworkView, WireError> {
    project_teamwork_view_inner(manager, owner, record, false).await
}

async fn project_teamwork_view_inner(
    manager: &Manager,
    owner: &str,
    record: TeamworkRecord,
    include_live_status: bool,
) -> Result<TeamworkView, WireError> {
    let projects = manager.projects.list(owner).await;
    let project_map: BTreeMap<String, _> = projects
        .into_iter()
        .map(|project| (project.id.clone(), project))
        .collect();
    let host_project = project_map.get(&record.host_project_id);
    let host_project_name = host_project.map(|p| p.name.clone());
    let host_connected = if include_live_status {
        manager
            .project_host(owner, &record.host_project_id)
            .await
            .is_ok()
    } else {
        true
    };
    let teamwork_session_status = if include_live_status {
        session_runtime_status(manager, owner, &record.teamwork_session_id).await
    } else {
        "idle".into()
    };
    let active_dialogues = if include_live_status {
        manager.teamwork_broker.open_dialogues_for_teamwork(&record.id)
    } else {
        Vec::new()
    };

    let mut sessions = Vec::with_capacity(record.members.len());
    for member in &record.members {
        let session = manager
            .directory
            .get(owner, &member.session_id)
            .await
            .map_err(safe)?
            .filter(|rec| !rec.archived && rec.project_id.as_deref() == Some(member.project_id.as_str()));
        sessions.push(session);
    }
    let descriptions =
        resolve_member_agent_descriptions(manager, owner, &sessions).await;

    let mut members = Vec::with_capacity(record.members.len());
    for ((member, session), (agent_description, mode_description)) in record
        .members
        .into_iter()
        .zip(sessions)
        .zip(descriptions)
    {
        let project = project_map.get(&member.project_id);
        let available = project.is_some() && session.is_some();
        let diagnostic = if !available {
            Some("member_unavailable")
        } else {
            None
        };
        let session_status = if !include_live_status {
            String::new()
        } else if available {
            session_runtime_status(manager, owner, &member.session_id).await
        } else {
            "unavailable".into()
        };
        let external_messaging_enabled = manager
            .project_external_messaging_enabled(owner, &member.project_id)
            .await
            .unwrap_or(false);
        let open_dialogues = active_dialogues
            .iter()
            .filter(|entry| entry.alias == member.alias)
            .map(|entry| OpenDialogueSummary {
                dialogue_id: entry.dialogue_id.clone(),
                admitted_turn: entry.admitted_turn,
                chunks_received: entry.chunks_received,
                forwarding_error: entry.forwarding_error.clone(),
            })
            .collect();
        members.push(TeamworkMemberView {
            alias: member.alias,
            project_id: member.project_id,
            project_name: project.map(|p| p.name.clone()),
            session_id: member.session_id,
            session_title: session.as_ref().map(|s| s.title.clone()),
            agent: session.as_ref().and_then(|s| s.agent.clone()),
            agent_description,
            mode: session.as_ref().and_then(|s| s.mode.clone()),
            mode_description,
            role_summary: member.role_summary,
            enabled: member.enabled,
            available,
            diagnostic,
            session_status,
            external_messaging_enabled,
            open_dialogues,
        });
    }

    Ok(TeamworkView {
        id: record.id,
        owner: record.owner,
        name: record.name,
        description: record.description,
        host_project_id: record.host_project_id,
        host_project_name,
        host_connected,
        teamwork_session_id: record.teamwork_session_id,
        teamwork_session_status,
        revision: record.revision,
        created_at_ms: record.created_at_ms,
        updated_at_ms: record.updated_at_ms,
        members,
    })
}

pub(crate) async fn list_teamworks(manager: &Manager, owner: &str) -> Result<Value, WireError> {
    let records = manager.teamworks.list(owner).await.map_err(safe)?;
    let mut items = Vec::with_capacity(records.len());
    for record in records {
        items.push(project_teamwork_view(manager, owner, record).await?);
    }
    Ok(json!({ "items": items }))
}

pub(crate) async fn get_teamwork(
    manager: &Manager,
    owner: &str,
    teamwork_id: &str,
) -> Result<TeamworkView, WireError> {
    let record = manager
        .teamworks
        .get(owner, teamwork_id)
        .await
        .map_err(safe)?
        .ok_or_else(not_found)?;
    project_teamwork_view(manager, owner, record).await
}

async fn resolve_default_coordinator_agent(
    manager: &Manager,
    owner: &str,
    host_project_id: &str,
    requested_agent: Option<String>,
    requested_component: Option<String>,
) -> Result<(Option<String>, Option<String>), WireError> {
    if let Some(component) = requested_component {
        return Ok((requested_agent, Some(component)));
    }
    manager.project_host(owner, host_project_id).await?;
    let sources = manager.resolve_owner_agent_sources(owner, false).await;
    tokio::task::spawn_blocking(move || coordinator_candidate(sources, requested_agent))
        .await
        .map_err(|_| WireError::new("operation_failed", "Coordinator catalog worker failed"))
}

fn coordinator_candidate(
    sources: Vec<crate::config::Agent>,
    requested: Option<String>,
) -> (Option<String>, Option<String>) {
    let (components, _) = super::super::assembly::main_components(sources);
    let name = requested.as_deref().unwrap_or("orchestrator");
    let mut matches = components.iter().filter(|component| component.main_agent(name).is_some());
    if let (Some(component), None) = (matches.next(), matches.next()) {
        return (Some(name.to_owned()), Some(component.digest.clone()));
    }
    if requested.is_none() && let [only] = components.as_slice() {
        return (None, Some(only.digest.clone()));
    }
    (requested, None)
}

#[test]
fn coordinator_selection_reads_static_main_modes_without_executing_candidates() {
    use microcrab_agent_types::catalog::StaticCatalog;
    let dir = tempfile::tempdir().unwrap();
    let candidate = |file: &str, name: &str, role: &str| {
        let path = dir.path().join(file);
        let mut bytes = wat::parse_str("(component)").unwrap();
        let metadata = json!([{"name":name,"modes":[{
            "name":"execute", "role":role, "description":file, "prompt":""
        }]}]);
        StaticCatalog::from_json(metadata.to_string().as_bytes()).unwrap()
            .append_to(&mut bytes).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let source: crate::config::Agent = serde_json::from_value(json!({"path":path})).unwrap();
        (source, microcrab_host_protocol::sha256(&bytes))
    };
    let (child, _) = candidate("child.wasm", "orchestrator", "sub_agent");
    let (main, digest) = candidate("main.wasm", "orchestrator", "main_agent");
    let (other, other_digest) = candidate("other.wasm", "other", "both");
    let (duplicate, _) = candidate("second.wasm", "orchestrator", "both");
    let sources = vec![child.clone(), main.clone(), other.clone()];
    let (catalog, _) = super::super::assembly::main_components(sources.clone());
    let lookup = |pin: Option<&str>| static_member_mode(&catalog, pin, "orchestrator", "execute");
    assert_eq!(lookup(None), Some("main.wasm"));
    assert_eq!(lookup(Some(&digest)), Some("main.wasm"));
    assert_eq!(lookup(Some(&other_digest)), None);
    assert_eq!(lookup(Some(&"0".repeat(64))), None);
    let (ambiguous, _) = super::super::assembly::main_components(vec![main.clone(), duplicate.clone()]);
    assert_eq!(static_member_mode(&ambiguous, None, "orchestrator", "execute"), None);
    assert_eq!(static_member_mode(&ambiguous, Some(&digest), "orchestrator", "execute"), Some("main.wasm"));
    assert_eq!(coordinator_candidate(sources.clone(), None),
        (Some("orchestrator".into()), Some(digest)));
    assert_eq!(coordinator_candidate(sources, Some("other".into())),
        (Some("other".into()), Some(other_digest.clone())));
    assert_eq!(coordinator_candidate(vec![child, other], None), (None, Some(other_digest)));
    assert_eq!(coordinator_candidate(vec![main, duplicate], Some("orchestrator".into())),
        (Some("orchestrator".into()), None));
}

pub(crate) async fn create_teamwork(
    manager: &Manager,
    owner: &str,
    req: CreateTeamworkRequest,
) -> Result<TeamworkView, WireError> {
    let host_project = manager
        .editable_project(owner, &req.host_project_id)
        .await?;
    if host_project.provisional {
        return Err(WireError::new(
            "project_provisional",
            "Connect the Host project before creating a Teamwork",
        ));
    }
    let id = generate_teamwork_id();
    let (chosen_agent, chosen_component) = resolve_default_coordinator_agent(
        manager,
        owner,
        &req.host_project_id,
        req.agent,
        req.component,
    )
    .await?;
    let mut create_params = json!({
        "operation_id": uuid::Uuid::new_v4().to_string(),
        "project_id": req.host_project_id,
        "title": req.name.trim(),
    });
    if let Some(component) = chosen_component {
        create_params["component"] = json!(component);
    }
    if let Some(agent) = chosen_agent {
        create_params["agent"] = json!(agent);
    }
    if let Some(mode) = req.mode {
        create_params["mode"] = json!(mode);
    }
    if let Some(model_selection) = req.model_selection {
        create_params["model_selection"] = model_selection;
    }
    let create_cmd = Command {
        v: VERSION,
        kind: microcrab_protocol::application::CommandKind::Command,
        request_id: uuid::Uuid::new_v4().to_string(),
        method: commands::SESSION_CREATE.into(),
        session_id: None,
        params: create_params,
    };
    let session_view = commands::create(manager, owner, &create_cmd).await?;
    let teamwork_session_id = session_view["id"]
        .as_str()
        .ok_or_else(|| WireError::new("operation_failed", "Teamwork session creation missing ID"))?
        .to_owned();
    let timestamp = now();
    let record = TeamworkRecord {
        version: TEAMWORK_RECORD_VERSION,
        id,
        owner: owner.to_owned(),
        name: req.name.trim().to_owned(),
        description: req.description,
        host_project_id: req.host_project_id,
        teamwork_session_id: teamwork_session_id.clone(),
        members: Vec::new(),
        revision: 1,
        created_at_ms: timestamp,
        updated_at_ms: timestamp,
    };
    check_member_shape(&record)?;
    let created = match manager.teamworks.create(record).await {
        Ok(created) => created,
        Err(error) => {
            let _ = super::super::deletion::delete_session(
                manager,
                owner,
                &teamwork_session_id,
                None,
            )
            .await;
            return Err(map_store_error(error));
        }
    };
    // Ensure a newly assembled live Teamwork session immediately sees its coordinator tools.
    let slot = manager
        .registry
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&teamwork_session_id)
        .cloned();
    if let Some(slot) = slot
        && let Some(managed) = slot.active.lock().await.as_ref()
    {
        let mut tools: Vec<std::sync::Arc<dyn microcrab_session::runtime::tool::Tool>> = managed
            .client_tools
            .registrations()
            .await
            .into_iter()
            .filter_map(|reg| match reg {
                microcrab_session::runtime::ToolRegistration::External(t) => Some(t),
                _ => None,
            })
            .collect();
        super::extend_external_tools_for_session(manager, owner, &teamwork_session_id, &mut tools)
            .await
            .map_err(safe)?;
        let _ = managed.session.replace_external_tools(tools).await;
    }
    refresh_live_coordinator_state(manager, owner, &teamwork_session_id).await;
    project_teamwork_view(manager, owner, created).await
}

pub(crate) async fn update_teamwork(
    manager: &Manager,
    owner: &str,
    teamwork_id: &str,
    req: UpdateTeamworkRequest,
) -> Result<TeamworkView, WireError> {
    let mut current = manager
        .teamworks
        .get(owner, teamwork_id)
        .await
        .map_err(safe)?
        .ok_or_else(not_found)?;
    if current.revision != req.expected_revision {
        return Err(WireError::new(
            "revision_conflict",
            "Teamwork changed; reload before saving",
        ));
    }
    if let Some(name) = req.name {
        current.name = name.trim().to_owned();
    }
    if let Some(description) = req.description {
        current.description = description;
    }
    if let Some(host_project_id) = req.host_project_id
        && host_project_id != current.host_project_id
    {
        let status = session_runtime_status(manager, owner, &current.teamwork_session_id).await;
        if status == "running" {
            return Err(WireError::new(
                "busy",
                "Cannot change Teamwork Host project while the coordinator session is running",
            ));
        }
        let host_project = manager.editable_project(owner, &host_project_id).await?;
        if host_project.provisional {
            return Err(WireError::new(
                "project_provisional",
                "Connect the Host project before binding Teamwork",
            ));
        }
        current.host_project_id = host_project_id;
    }
    current.revision = current
        .revision
        .checked_add(1)
        .ok_or_else(|| invalid_params("Teamwork revision counter exhausted"))?;
    current.updated_at_ms = now().max(current.updated_at_ms);
    check_member_shape(&current)?;
    let updated = manager
        .teamworks
        .replace(owner, req.expected_revision, current)
        .await
        .map_err(map_store_error)?;
    refresh_live_coordinator_state(manager, owner, &updated.teamwork_session_id).await;
    project_teamwork_view(manager, owner, updated).await
}

pub(crate) async fn replace_teamwork_members(
    manager: &Manager,
    owner: &str,
    teamwork_id: &str,
    req: ReplaceMembersRequest,
) -> Result<TeamworkView, WireError> {
    validate_opt_in_list(&req.enable_project_external_messaging)?;
    let current = manager
        .teamworks
        .get(owner, teamwork_id)
        .await
        .map_err(safe)?
        .ok_or_else(not_found)?;
    if current.revision != req.expected_revision {
        return Err(WireError::new(
            "revision_conflict",
            "Teamwork changed; reload before saving",
        ));
    }
    let previous_speakers: BTreeMap<String, (String, String)> = current
        .members
        .iter()
        .map(|member| {
            (
                member.session_id.clone(),
                (member.project_id.clone(), member.speaker_identity.clone()),
            )
        })
        .collect();

    let mut next_members = Vec::with_capacity(req.members.len());
    let mut desired = Vec::new();
    let mut next_identities: BTreeSet<(String, String)> = BTreeSet::new();
    for item in req.members {
        let project = manager.editable_project(owner, &item.project_id).await?;
        if project.provisional {
            return Err(invalid_params(
                "Member project must be connected before binding",
            ));
        }
        let session = manager
            .directory
            .get(owner, &item.session_id)
            .await
            .map_err(safe)?
            .ok_or_else(unavailable)?;
        if session.archived || session.project_id.as_deref() != Some(item.project_id.as_str()) {
            return Err(invalid_params(
                "Teamwork member must be an active root Session belonging to the specified Project",
            ));
        }
        let speaker_identity = speaker_identity_for(&current.id, &item.alias);
        let member = TeamworkMember {
            alias: item.alias,
            project_id: item.project_id.clone(),
            session_id: item.session_id.clone(),
            role_summary: item.role_summary,
            speaker_identity: speaker_identity.clone(),
            enabled: item.enabled,
        };
        if member.enabled {
            desired.push((
                member.project_id.clone(),
                member.session_id.clone(),
                speaker_identity.clone(),
            ));
            next_identities.insert((member.session_id.clone(), speaker_identity));
        }
        next_members.push(member);
    }

    let mut candidate = current.clone();
    candidate.members = next_members;
    candidate.revision = candidate
        .revision
        .checked_add(1)
        .ok_or_else(|| invalid_params("Teamwork revision counter exhausted"))?;
    candidate.updated_at_ms = now().max(candidate.updated_at_ms);
    check_member_shape(&candidate)?;

    let mut removed = Vec::new();
    for (session_id, (_project_id, ident)) in previous_speakers {
        if !next_identities.contains(&(session_id.clone(), ident.clone())) {
            removed.push((session_id, ident));
        }
    }

    manager
        .sync_teamwork_speakers(
            owner,
            &desired,
            &removed,
            &req.enable_project_external_messaging,
        )
        .await?;

    let updated = manager
        .teamworks
        .replace(owner, req.expected_revision, candidate)
        .await
        .map_err(map_store_error)?;
    refresh_live_coordinator_state(manager, owner, &updated.teamwork_session_id).await;
    project_teamwork_view(manager, owner, updated).await
}

pub(crate) async fn delete_teamwork(
    manager: &Manager,
    owner: &str,
    teamwork_id: &str,
    delete_session: bool,
) -> Result<Value, WireError> {
    let record = manager
        .teamworks
        .get(owner, teamwork_id)
        .await
        .map_err(safe)?
        .ok_or_else(not_found)?;

    let active = manager.teamwork_broker.cancel_teamwork(&record.id);
    for (target_session_id, dialogue_id) in active {
        manager
            .close_internal_dialogue(&target_session_id, &dialogue_id)
            .await;
    }

    let removals: Vec<(String, String)> = record
        .members
        .iter()
        .map(|member| (member.session_id.clone(), member.speaker_identity.clone()))
        .collect();
    manager.revoke_teamwork_speakers(owner, &removals).await?;

    let deleted = manager
        .teamworks
        .delete(owner, &record.id)
        .await
        .map_err(safe)?;
    if !deleted {
        return Err(not_found());
    }

    if delete_session {
        let _ = super::super::deletion::delete_session(
            manager,
            owner,
            &record.teamwork_session_id,
            None,
        )
        .await?;
    } else {
        refresh_live_coordinator_state(manager, owner, &record.teamwork_session_id).await;
    }
    Ok(json!({
        "deleted": true,
        "id": record.id,
        "session_deleted": delete_session,
    }))
}
