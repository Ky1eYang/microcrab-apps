//! Owner-scoped Teamwork CRUD, Host project validation, and member external-speaker synchronization.
use super::{
    super::{Manager, commands, now, safe, unavailable},
    check_member_shape, generate_teamwork_id, speaker_identity_for, validate_opt_in_list,
};
use microcrab_agent_types::AgentRole;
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
    if let Some(slot) = slot {
        if let Some(managed) = slot.active.lock().await.as_ref() {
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

async fn resolve_member_agent_descriptions(
    manager: &Manager,
    owner: &str,
    members: &[TeamworkMember],
    sessions: &[Option<microcrab_storage::SessionRecord>],
) -> Vec<(String, String)> {
    let mut catalogs_by_project: BTreeMap<
        String,
        Vec<super::super::assembly::ComponentCatalog>,
    > = BTreeMap::new();
    for (member, session) in members.iter().zip(sessions.iter()) {
        if session.as_ref().and_then(|s| s.agent.as_ref()).is_none() {
            continue;
        }
        if catalogs_by_project.contains_key(&member.project_id) {
            continue;
        }
        let host = match manager.project_host(owner, &member.project_id).await {
            Ok(host) => host,
            Err(_) => std::sync::Arc::new(super::super::user_agents::ReadOnlyProbeHost),
        };
        let project = if manager.embedded {
            None
        } else {
            Some(member.project_id.as_str())
        };
        let loaded = super::super::assembly::component_catalog_for_owner(
            manager, owner, host, project, false,
        )
        .await
        .map(|outcome| outcome.components)
        .unwrap_or_default();
        catalogs_by_project.insert(member.project_id.clone(), loaded);
    }

    let mut resolved = Vec::with_capacity(members.len());
    for (member, session) in members.iter().zip(sessions.iter()) {
        let Some(rec) = session.as_ref() else {
            resolved.push((String::new(), String::new()));
            continue;
        };
        let Some(agent_name) = rec.agent.as_deref() else {
            resolved.push((String::new(), String::new()));
            continue;
        };
        let catalogs = catalogs_by_project
            .get(&member.project_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let pinned_digest = manager
            .pins
            .session(&rec.id)
            .await
            .ok()
            .flatten()
            .and_then(|pin| pin.component_digest);
        let matched = pinned_digest
            .as_deref()
            .and_then(|digest| {
                catalogs
                    .iter()
                    .find(|comp| comp.digest == digest)
                    .and_then(|comp| comp.agents.iter().find(|agent| agent.name == agent_name))
            })
            .or_else(|| {
                catalogs
                    .iter()
                    .flat_map(|comp| comp.agents.iter())
                    .find(|agent| agent.name == agent_name)
            });
        let Some(agent_info) = matched else {
            resolved.push((String::new(), String::new()));
            continue;
        };
        let agent_description = agent_info
            .variables
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let mode_description = rec
            .mode
            .as_deref()
            .and_then(|mode_name| {
                agent_info
                    .modes
                    .iter()
                    .find(|mode| mode.name == mode_name)
                    .map(|mode| mode.description.clone())
            })
            .unwrap_or_default();
        resolved.push((agent_description, mode_description));
    }
    resolved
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
        resolve_member_agent_descriptions(manager, owner, &record.members, &sessions).await;

    let mut members = Vec::with_capacity(record.members.len());
    for ((member, session), (agent_description, mode_description)) in record
        .members
        .into_iter()
        .zip(sessions.into_iter())
        .zip(descriptions.into_iter())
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
    let host = manager.project_host(owner, host_project_id).await?;
    let project = if manager.embedded {
        None
    } else {
        Some(host_project_id)
    };
    let Ok(outcome) =
        super::super::assembly::component_catalog_for_owner(manager, owner, host, project, false)
            .await
    else {
        return Ok((requested_agent, None));
    };
    if let Some(agent_name) = requested_agent {
        let mut matches = outcome
            .components
            .iter()
            .filter(|comp| comp.agents.iter().any(|agent| agent.name == agent_name));
        let first = matches.next();
        let second = matches.next();
        let resolved_component = match (first, second) {
            (Some(comp), None) => Some(comp.digest.clone()),
            _ => None,
        };
        return Ok((Some(agent_name), resolved_component));
    }
    let mut orchestrators = outcome.components.iter().filter(|comp| {
        comp.agents.iter().any(|agent| {
            agent.name == "orchestrator"
                && agent
                    .modes
                    .iter()
                    .any(|m| matches!(m.role, AgentRole::MainAgent | AgentRole::Both))
        })
    });
    if let (Some(comp), None) = (orchestrators.next(), orchestrators.next()) {
        return Ok((Some("orchestrator".to_owned()), Some(comp.digest.clone())));
    }
    if outcome.components.len() == 1 {
        return Ok((None, Some(outcome.components[0].digest.clone())));
    }
    Ok((None, None))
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
