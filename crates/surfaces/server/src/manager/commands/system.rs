//! Global, project, provider, model, host, and session-list command dispatch.
use super::super::{Manager, safe, unavailable};
use super::{
    METHODS, SERVER_CAPABILITIES, SESSION_LIST, build,
    params::{
        CatalogParams, CreateProject, DeleteProject, Empty, HostReconcile, ProjectOperations,
        ProjectParams, RenameProject, invalid, list_item, parse, serialization, validate_text,
    },
};
use crate::auth::Principal;
use microcrab_protocol::application::{Command, WireError};
use serde_json::{Value, json};

fn static_agent_catalog(sources: Vec<crate::config::Agent>) -> Value {
    let (components, unavailable) = super::super::assembly::main_components(sources);
    let mut items = Vec::new();
    for component in components {
        for agent in component.catalog.into_main_agents() {
            items.push(json!({"component":component.digest,"name":agent.name,"modes":agent.modes}));
        }
    }
    json!({"items":items, "unavailable":unavailable})
}

#[test]
fn static_catalog_keeps_healthy_unique_main_modes_without_guest_exports() {
    use microcrab_agent_types::catalog::StaticCatalog;
    use sha2::{Digest, Sha256};

    let dir = tempfile::tempdir().unwrap();
    let valid = dir.path().join("mixed.wasm");
    let invalid = dir.path().join("broken.wasm");
    let mut bytes = wat::parse_str("(component)").unwrap();
    let metadata = json!([{"name":"mixed","modes":[
        {"name":"chat","description":"","prompt":"","role":"both"},
        {"name":"child","description":"","prompt":"","role":"sub_agent"}
    ]}]);
    StaticCatalog::from_json(metadata.to_string().as_bytes())
        .unwrap()
        .append_to(&mut bytes)
        .unwrap();
    std::fs::write(&valid, &bytes).unwrap();
    std::fs::write(&invalid, b"broken").unwrap();
    let sources = [&invalid, &valid, &valid]
        .into_iter()
        .map(|path| serde_json::from_value(json!({"path":path})).unwrap())
        .collect();
    assert_eq!(
        static_agent_catalog(sources),
        json!({
            "items":[{"component":format!("{:x}", Sha256::digest(&bytes)),
                      "name":"mixed","modes":[metadata[0]["modes"][0]]}],
            "unavailable":1
        })
    );
}

pub(super) async fn try_dispatch(
    manager: &Manager,
    principal: &Principal,
    command: &Command,
) -> Option<Result<Value, WireError>> {
    match dispatch_inner(manager, principal, command).await {
        Ok(Some(value)) => Some(Ok(value)),
        Ok(None) => None,
        Err(error) => Some(Err(error)),
    }
}

async fn dispatch_inner(
    manager: &Manager,
    principal: &Principal,
    command: &Command,
) -> Result<Option<Value>, WireError> {
    let owner = &principal.owner;
    if command.method == "child.enter" {
        return Ok(Some(
            super::super::child_input::enter(manager, owner, command).await?,
        ));
    }
    if matches!(
        command.method.as_str(),
        "child.turn.submit" | "child.turn.get"
    ) {
        return Ok(Some(
            super::super::child_input::command(manager, owner, command).await?,
        ));
    }
    if matches!(
        command.method.as_str(),
        "project.external_speakers.operation"
            | "session.external_speakers.operation"
            | "project.external_speakers.get"
            | "project.external_speakers.set"
            | "project.external_speakers.key"
            | "session.external_speakers.get"
            | "session.external_speakers.set"
            | "session.external_speakers.key"
    ) {
        return Ok(Some(
            super::super::external_speakers::command(manager, owner, command).await?,
        ));
    }
    if command.method.starts_with("provider.") {
        return Ok(Some(
            super::super::providers::command(
                manager,
                owner,
                &command.method,
                command.params.clone(),
            )
            .await?,
        ));
    }
    if matches!(
        command.method.as_str(),
        "settings.get"
            | "settings.set"
            | "project.settings.get"
            | "project.settings.set"
            | "project.references.get"
            | "project.references.set"
            | "session.settings.get"
            | "session.settings.set"
            | "session.references.refresh"
            | "session.variables.patch"
            | "session.variables.operation"
    ) {
        return Ok(Some(
            super::super::settings::command(manager, owner, command).await?,
        ));
    }
    match command.method.as_str() {
        SERVER_CAPABILITIES => {
            let _: Empty = parse(command)?;
            let build = build::metadata().await;
            return Ok(Some(json!({
                "protocol": 1,
                "methods": METHODS,
                "features": {
                    "round_limit_confirmation": true,
                    "attachments": true,
                    "model_observations": true,
                    "interactive_ask": true,
                    "remembered_grants": false,
                    "auto_naming": manager.config.auto_rename,
                    "history_pagination": true,
                    "session_bootstrap_batches": true,
                    "image_data": true,
                    "image_path": false,
                    "image_url": false,
                    "process_execution": manager.host.tool_capabilities().iter().any(|capability| capability == "shell"),
                    "ssh_host": cfg!(feature = "ssh"),
                },
                "limits": {
                    "attachment_image_bytes": microcrab_session::admission::image::MAX_IMAGE_BYTES,
                    "attachment_images": microcrab_session::admission::image::MAX_IMAGES_PER_INPUT,
                    "attachment_message_bytes": microcrab_session::admission::image::MAX_INPUT_IMAGE_BYTES,
                    "attachment_pixels": microcrab_session::admission::image::MAX_IMAGE_PIXELS,
                    "attachment_max_side": microcrab_session::admission::image::MAX_IMAGE_DIMENSION,
                    "command_bytes": microcrab_protocol::application::MAX_FRAME_BYTES,
                    "max_frame_bytes": manager.config.max_frame_bytes,
                },
                "build": build,
            })));
        }
        "identity.current" => {
            let _: Empty = parse(command)?;
            return Ok(Some(
                json!({"id":owner,"user_id":owner,"subject":principal.subject,"name":principal.display_name,"expires_at":principal.expires_at}),
            ));
        }
        "project.host_state" => {
            let params: ProjectParams = parse(command)?;
            return Ok(Some(
                manager.host_state(principal, &params.project_id).await?,
            ));
        }
        "project.operations" => {
            let params: ProjectOperations = parse(command)?;
            return Ok(Some(
                manager
                    .host_operations(principal, &params.project_id, params.limit.unwrap_or(100))
                    .await?,
            ));
        }
        "project.host_reconcile" => {
            let params: HostReconcile = parse(command)?;
            return Ok(Some(
                manager
                    .reconcile_host(
                        principal,
                        &params.project_id,
                        params.connection_generation.as_deref(),
                    )
                    .await?,
            ));
        }
        "project.delete_provisional" => {
            let params: ProjectParams = parse(command)?;
            return Ok(Some(
                manager
                    .delete_provisional(principal, &params.project_id)
                    .await?,
            ));
        }
        "project.list" => {
            let _: Empty = parse(command)?;
            let mut items = vec![];
            for record in manager.projects.list(owner).await {
                let pin = manager
                    .pins
                    .project(&record.id)
                    .await
                    .map_err(safe)?
                    .filter(|pin| pin.owner == *owner);
                let connected = manager.project_host(owner, &record.id).await.is_ok();
                let status = if connected { "online" } else { "offline" };
                items.push(json!({
                    "id": record.id,
                    "name": record.name,
                    "root": pin.as_ref().map(|pin| &pin.workspace_root).unwrap_or(&record.root),
                    "host_id": pin.as_ref().map(|pin| &pin.host_id).or(record.host_id.as_ref()),
                    "workspace_id": pin.as_ref().map(|pin| &pin.workspace_id).or(record.workspace_id.as_ref()),
                    "provisional": record.provisional,
                    "host_connected": connected,
                    "status": status,
                }));
            }
            return Ok(Some(json!({"items":items})));
        }
        "project.create" => {
            let params: CreateProject = parse(command)?;
            validate_text(
                &params.name,
                "Project name must not be empty",
                "Project name exceeds 512 bytes",
                512,
            )?;
            let id = params
                .id
                .unwrap_or_else(|| format!("p-{}", uuid::Uuid::new_v4().simple()));
            if !crate::config::valid_id(&id) {
                return Err(invalid(
                    "Project id must contain 1 to 128 ASCII letters, digits, hyphens or underscores",
                ));
            }
            if params.host_id.is_some() || params.workspace_id.is_some() {
                return Err(WireError::new(
                    "invalid_params",
                    "Host identity is established by authenticated attachment",
                ));
            }
            let root = params.root.unwrap_or_else(|| ".".into());
            validate_text(
                &root,
                "Project root must not be empty",
                "Project root exceeds 32768 bytes",
                32768,
            )?;
            if root.contains('\0') {
                return Err(invalid("Project root must not contain NUL"));
            }
            let _identity = manager.identity_gate.lock().await;
            let record = crate::project::ProjectRecord {
                id: id.clone(),
                name: params.name,
                root: root.clone(),
                host_id: None,
                workspace_id: None,
                owners: vec![owner.to_string()],
                created_at: super::super::now(),
                archived: false,
                provisional: true,
            };
            let created = manager
                .projects
                .create(owner, record)
                .await
                .map_err(|e| WireError::new("invalid_params", e))?;
            return Ok(Some(json!({
                "id": created.id,
                "name": created.name,
                "root": created.root,
                "provisional": created.provisional,
                "status": "offline",
                "host_connected": false,
            })));
        }
        "project.rename" => {
            let params: RenameProject = parse(command)?;
            validate_text(
                &params.name,
                "Project name must not be empty",
                "Project name exceeds 512 bytes",
                512,
            )?;
            manager.editable_project(owner, &params.project_id).await?;
            let record = manager
                .projects
                .rename(owner, &params.project_id, params.name.trim().into())
                .await
                .map_err(|_| unavailable())?;
            let connected = manager.project_host(owner, &record.id).await.is_ok();
            let pin = manager
                .pins
                .project(&record.id)
                .await
                .map_err(safe)?
                .filter(|pin| pin.owner == *owner);
            return Ok(Some(
                json!({"id":record.id,"name":record.name,"root":pin.as_ref().map(|pin| &pin.workspace_root).unwrap_or(&record.root),"host_id":pin.as_ref().map(|pin| &pin.host_id).or(record.host_id.as_ref()),"workspace_id":pin.as_ref().map(|pin| &pin.workspace_id).or(record.workspace_id.as_ref()),"host_connected":connected,"status":if connected {"online"} else {"offline"}}),
            ));
        }
        "project.delete" => {
            let params: DeleteProject = parse(command)?;
            return Ok(Some(
                super::super::deletion::delete_project_with_policy(
                    manager,
                    owner,
                    &params.project_id,
                    params.force,
                )
                .await?,
            ));
        }
        "model.list" => {
            let _: Empty = parse(command)?;
            return Ok(Some(json!({
                "items": super::super::providers::choices(manager,owner).await?,
                "metadata_status": manager.model_metadata.status(),
                "default_model_selection": manager.effective_settings(owner,None,None).await?.0.model_selection.unwrap_or_else(||super::super::model::default_selection(&manager.config)),
            })));
        }
        "model.metadata" => {
            let _: Empty = parse(command)?;
            if command.session_id.is_some() {
                return Err(invalid("This command does not accept session_id"));
            }
            return Ok(Some(
                json!({"status": manager.model_metadata.status(), "snapshot": &*manager.model_metadata.snapshot()}),
            ));
        }
        "model.metadata.refresh" => {
            let _: Empty = parse(command)?;
            if command.session_id.is_some() {
                return Err(invalid("This command does not accept session_id"));
            }
            let status = manager.model_metadata.refresh().await.map_err(safe)?;
            return Ok(Some(
                json!({"metadata_status":status,"items":super::super::providers::choices(manager,owner).await?,"default_model_selection":manager.effective_settings(owner,None,None).await?.0.model_selection.unwrap_or_else(||super::super::model::default_selection(&manager.config))}),
            ));
        }
        "conversation.binding" => {
            if command.session_id.is_some() {
                return Err(invalid("This command does not accept session_id"));
            }
            let params: super::super::conversations::Binding = parse(command)?;
            return Ok(Some(
                serde_json::to_value(manager.conversation_scope(owner, params).await?)
                    .map_err(|_| serialization())?,
            ));
        }
        "conversation.attach" | "conversation.detach" => {
            return Err(WireError::new(
                "socket_required",
                "Browser attachment belongs to its authenticated socket",
            ));
        }
        "host.relay_attach" => {
            return Err(WireError::new(
                "socket_required",
                "WebSocket relay attachment belongs to its authenticated browser socket",
            ));
        }
        "project.host_outbound_start"
        | "project.host_outbound_finish"
        | "project.host_outbound_cancel" => {
            if command.session_id.is_some() {
                return Err(invalid("This command does not accept session_id"));
            }
            return Ok(Some(match command.method.as_str() {
                "project.host_outbound_start" => {
                    manager
                        .start_outbound_host(principal, parse(command)?)
                        .await
                }
                "project.host_outbound_finish" => {
                    manager
                        .finish_outbound_host(principal, parse(command)?)
                        .await
                }
                _ => {
                    manager
                        .cancel_outbound_host(principal, parse(command)?)
                        .await
                }
            }?));
        }
        "project.host_connect" => {
            if command.session_id.is_some() {
                return Err(invalid("This command does not accept session_id"));
            }
            return Ok(Some(
                manager
                    .connect_direct_host(principal, parse(command)?)
                    .await?,
            ));
        }
        "project.host_disconnect" => {
            if command.session_id.is_some() {
                return Err(invalid("This command does not accept session_id"));
            }
            return Ok(Some(
                manager
                    .disconnect_direct_host(principal, parse(command)?)
                    .await?,
            ));
        }
        "project.host_refresh" => {
            if command.session_id.is_some() {
                return Err(invalid("This command does not accept session_id"));
            }
            let params: ProjectParams = parse(command)?;
            return Ok(Some(
                manager
                    .refresh_direct_host(principal, params.project_id)
                    .await?,
            ));
        }
        super::HOST_SSH_CONFIG_HOSTS => {
            if command.session_id.is_some() {
                return Err(invalid("This command does not accept session_id"));
            }
            let _: Empty = parse(command)?;
            return Ok(Some(manager.ssh_config_hosts(owner).await?));
        }
        super::HOST_SSH_KEYGEN => {
            if command.session_id.is_some() {
                return Err(invalid("This command does not accept session_id"));
            }
            let _: Empty = parse(command)?;
            return Ok(Some(manager.ssh_ensure_keypair(owner).await?));
        }
        super::HOST_SSH_KNOWN_HOSTS_REMOVE => {
            if command.session_id.is_some() {
                return Err(invalid("This command does not accept session_id"));
            }
            return Ok(Some(
                manager
                    .ssh_remove_known_host(owner, parse(command)?)
                    .await?,
            ));
        }
        super::HOST_SSH_VAULT_SAVE_PROFILE => {
            if command.session_id.is_some() {
                return Err(invalid("This command does not accept session_id"));
            }
            return Ok(Some(
                manager
                    .ssh_save_vault_profile(owner, parse(command)?)
                    .await?,
            ));
        }
        super::HOST_SSH_VAULT_DELETE_PROFILE => {
            if command.session_id.is_some() {
                return Err(invalid("This command does not accept session_id"));
            }
            return Ok(Some(
                manager
                    .ssh_delete_vault_profile(owner, parse(command)?)
                    .await?,
            ));
        }
        super::HOST_SSH_VAULT_DELETE_KEY => {
            if command.session_id.is_some() {
                return Err(invalid("This command does not accept session_id"));
            }
            return Ok(Some(
                manager.ssh_delete_vault_key(owner, parse(command)?).await?,
            ));
        }
        "agent.catalog" => {
            let params: CatalogParams = parse(command)?;
            if !manager.embedded {
                match (
                    params.project_id.as_deref(),
                    params.conversation_id.as_deref(),
                ) {
                    (Some(project), None) => manager.project_host(owner, project).await?,
                    (None, Some(id)) => manager.conversation_host(owner, id).await?,
                    _ => return Err(invalid("Specify exactly one project_id or conversation_id")),
                };
            }
            let sources = manager.resolve_owner_agent_sources(owner, false).await;
            let result = tokio::task::spawn_blocking(move || static_agent_catalog(sources))
                .await
                .map_err(|_| WireError::new("operation_failed", "Agent catalog worker failed"))?;
            return Ok(Some(result));
        }
        SESSION_LIST => {
            let _: Empty = parse(command)?;
            let records = manager.directory.list_entries(owner).await.map_err(safe)?;
            let mut items = vec![];
            let mut unavailable = vec![];
            for entry in records {
                match entry {
                    crate::storage::domain::directory::SessionEntry::Available { record } => {
                        if let Some(item) = list_item(manager, record).await? {
                            items.push(item);
                        }
                    }
                    crate::storage::domain::directory::SessionEntry::Unavailable { id, reason } => {
                        unavailable.push(json!({"id":id,"reason":reason}));
                    }
                }
            }
            return Ok(Some(
                json!({"items":items,"complete":unavailable.is_empty(),"unavailable":unavailable}),
            ));
        }
        _ => {}
    }
    Ok(None)
}
