//! Server slash catalog aggregation, guest-only batch validation, and `session.slash` dispatch.
use super::super::{Managed, Manager, now, safe};
use super::params::{
    Compact, browser_input_resolver, hash, idle, invalid, operation_id, parse, reconcile, replay,
    serialization, validate_input,
};
use super::{SESSION_SLASH, turn};
use crate::storage::domain::{OperationRecord, RECORD_VERSION};
use microcrab_protocol::{
    SessionInput,
    application::{Command, WireError},
};
use microcrab_session::{Error, SessionEvent, SlashArgSpec, SlashCommandSpec, SlashInvocation};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{Arc, atomic::Ordering};

const MAX_BATCH_COMMANDS: usize = 32;
const MAX_ARG_BYTES: usize = 32 * 1024;
const RESERVED_HISTORY_DIRECTIVES: &[&str] = &["undo", "redo", "rollback", "travel"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::manager) enum SlashCommandOwnerKind {
    Server,
    Agent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::manager) struct SlashCatalogEntry {
    pub(in crate::manager) name: String,
    pub(in crate::manager) canonical_name: String,
    pub(in crate::manager) owner: SlashCommandOwnerKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in crate::manager) agent_id: Option<String>,
    pub(in crate::manager) description: String,
    pub(in crate::manager) usage: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(in crate::manager) args: Vec<SlashArgSpec>,
    pub(in crate::manager) allow_while_busy: bool,
}

#[derive(Clone, Debug)]
pub(in crate::manager) struct ServerSlashRegistry {
    entries: Vec<SlashCatalogEntry>,
}

impl ServerSlashRegistry {
    pub(in crate::manager) fn build(
        agent_id: Option<&str>,
        guest_commands: Vec<SlashCommandSpec>,
    ) -> Self {
        let mut entries = vec![SlashCatalogEntry {
            name: "compact".into(),
            canonical_name: "compact".into(),
            owner: SlashCommandOwnerKind::Server,
            agent_id: None,
            description: "Compact conversation history; optional guidance".into(),
            usage: "/compact [instruction]".into(),
            args: vec![SlashArgSpec {
                name: "instruction".into(),
                description: "Optional compaction guidance".into(),
                required: false,
            }],
            allow_while_busy: false,
        }];
        let namespace = agent_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .unwrap_or("agent");
        for spec in guest_commands {
            let raw_name = spec.name.trim().trim_start_matches('/').to_owned();
            if raw_name.is_empty()
                || raw_name
                    .chars()
                    .any(|ch| ch.is_whitespace() || ch.is_control())
            {
                continue;
            }
            let lower = raw_name.to_ascii_lowercase();
            let collides = lower == "compact"
                || RESERVED_HISTORY_DIRECTIVES.contains(&lower.as_str())
                || entries
                    .iter()
                    .any(|entry| entry.name.eq_ignore_ascii_case(&raw_name));
            let exposed = if collides {
                format!("{namespace}:{raw_name}")
            } else {
                raw_name.clone()
            };
            if entries
                .iter()
                .any(|entry| entry.name.eq_ignore_ascii_case(&exposed))
            {
                continue;
            }
            entries.push(SlashCatalogEntry {
                name: exposed,
                canonical_name: raw_name,
                owner: SlashCommandOwnerKind::Agent,
                agent_id: Some(namespace.to_owned()),
                description: spec.description,
                usage: spec.usage,
                args: spec.args,
                allow_while_busy: spec.allow_while_busy,
            });
        }
        Self { entries }
    }

    pub(in crate::manager) fn entries(&self) -> &[SlashCatalogEntry] {
        &self.entries
    }

    pub(in crate::manager) fn resolve(&self, raw_name: &str) -> Option<&SlashCatalogEntry> {
        let normalized = normalize_name(raw_name);
        if normalized.is_empty() {
            return None;
        }
        self.entries
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(&normalized))
    }
}

pub(in crate::manager) async fn catalog_for_session(
    session: &microcrab_session::Session,
) -> Vec<SlashCatalogEntry> {
    let agent_id = session
        .communication_identity()
        .map(|identity| identity.agent_id.as_str().to_owned());
    let guest_commands = session.list_slash_commands().await.unwrap_or_default();
    ServerSlashRegistry::build(agent_id.as_deref(), guest_commands)
        .entries()
        .to_vec()
}

pub(in crate::manager) async fn catalog_value(session: &microcrab_session::Session) -> Value {
    serde_json::to_value(catalog_for_session(session).await).unwrap_or_else(|_| json!([]))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SlashBatchParams {
    commands: Vec<SlashInvocation>,
    #[serde(default)]
    user_input: Option<SessionInput>,
    operation_id: String,
}

#[derive(Debug)]
enum ValidatedSlashPlan {
    ServerCompact {
        instruction: String,
    },
    AgentBatch {
        entries: Vec<SlashCatalogEntry>,
        invocations: Vec<SlashInvocation>,
        user_input: Option<SessionInput>,
    },
}

fn normalize_name(raw: &str) -> String {
    raw.trim().trim_start_matches('/').to_ascii_lowercase()
}

fn validate_batch(
    registry: &ServerSlashRegistry,
    commands: &[SlashInvocation],
    user_input: Option<&SessionInput>,
) -> Result<ValidatedSlashPlan, WireError> {
    if commands.is_empty() {
        return Err(invalid(
            "Slash command batch must contain at least one command",
        ));
    }
    if commands.len() > MAX_BATCH_COMMANDS {
        return Err(invalid("Slash command batch exceeds 32 commands"));
    }
    if let Some(input) = user_input {
        validate_input(input)?;
    }
    let composite = commands.len() > 1 || user_input.is_some();
    if !composite {
        let first = &commands[0];
        let normalized = normalize_name(&first.command);
        if normalized.is_empty() {
            return Err(invalid("Slash command name must not be empty"));
        }
        if first.raw_args.len() > MAX_ARG_BYTES {
            return Err(invalid("Slash command arguments exceed 32 KiB"));
        }
        if let Some(entry) = registry.resolve(&normalized) {
            return match entry.owner {
                SlashCommandOwnerKind::Server => Ok(ValidatedSlashPlan::ServerCompact {
                    instruction: first.raw_args.clone(),
                }),
                SlashCommandOwnerKind::Agent => Ok(ValidatedSlashPlan::AgentBatch {
                    entries: vec![entry.clone()],
                    invocations: vec![SlashInvocation {
                        command: entry.canonical_name.clone(),
                        raw_args: first.raw_args.clone(),
                    }],
                    user_input: None,
                }),
            };
        }
        return Err(WireError::new(
            "unsupported_slash_command",
            format!("Unsupported slash command '/{normalized}'"),
        ));
    }

    let mut entries = Vec::with_capacity(commands.len());
    let mut canonical = Vec::with_capacity(commands.len());
    for invocation in commands {
        let normalized = normalize_name(&invocation.command);
        if normalized.is_empty() {
            return Err(invalid("Slash command name must not be empty"));
        }
        if invocation.raw_args.len() > MAX_ARG_BYTES {
            return Err(invalid("Slash command arguments exceed 32 KiB"));
        }
        if RESERVED_HISTORY_DIRECTIVES.contains(&normalized.as_str()) {
            return Err(WireError::new(
                "unsupported_slash_batch",
                format!(
                    "Multi-command and composite slash requests only support Agent Guest slash commands; '/{normalized}' is not supported in batches"
                ),
            ));
        }
        let Some(entry) = registry.resolve(&normalized) else {
            return Err(WireError::new(
                "unsupported_slash_batch",
                format!(
                    "Multi-command and composite slash requests only support Agent Guest slash commands; '/{normalized}' is not recognized"
                ),
            ));
        };
        if entry.owner != SlashCommandOwnerKind::Agent {
            return Err(WireError::new(
                "unsupported_slash_batch",
                format!(
                    "Multi-command and composite slash requests only support Agent Guest slash commands; server command '/{normalized}' cannot be combined"
                ),
            ));
        }
        entries.push(entry.clone());
        canonical.push(SlashInvocation {
            command: entry.canonical_name.clone(),
            raw_args: invocation.raw_args.clone(),
        });
    }
    Ok(ValidatedSlashPlan::AgentBatch {
        entries,
        invocations: canonical,
        user_input: user_input.cloned(),
    })
}

pub(super) fn operation_id_for_replay(command: &Command) -> Result<String, WireError> {
    let params: SlashBatchParams = parse(command)?;
    operation_id(&params.operation_id)?;
    Ok(params.operation_id)
}

pub(super) async fn execute(
    manager: &Manager,
    managed: Arc<Managed>,
    command: &Command,
    sender_socket: Option<String>,
    gate: tokio::sync::MutexGuard<'_, ()>,
) -> Result<Value, WireError> {
    if command.method != SESSION_SLASH {
        return Err(invalid("Unexpected method for slash handler"));
    }
    let params: SlashBatchParams = parse(command)?;
    operation_id(&params.operation_id)?;
    let digest = hash(command)?;
    let record = managed.record.lock().await.clone();
    if let Some(existing) = manager
        .directory
        .get_operation(&record.owner, &params.operation_id)
        .await
        .map_err(safe)?
    {
        return replay(reconcile(manager, existing).await?, command, &digest);
    }
    let agent_id = managed
        .session
        .communication_identity()
        .map(|identity| identity.agent_id.as_str().to_owned());
    let guest_commands = managed.session.list_slash_commands().await.map_err(safe)?;
    let registry = ServerSlashRegistry::build(agent_id.as_deref(), guest_commands);
    let plan = validate_batch(&registry, &params.commands, params.user_input.as_ref())?;
    match plan {
        ValidatedSlashPlan::ServerCompact { instruction } => {
            let compact = Compact {
                instruction,
                operation_id: Some(params.operation_id),
            };
            super::super::compaction::start(manager, managed, command, compact).await
        }
        ValidatedSlashPlan::AgentBatch {
            entries,
            invocations,
            mut user_input,
        } => {
            let is_busy = idle(&managed).is_err();
            if is_busy {
                if user_input.is_some() || !entries.iter().all(|entry| entry.allow_while_busy) {
                    idle(&managed)?;
                }
                // Release the command mutex before streaming a busy-safe read-only slash
                // so active-turn settlement, steering, permissions, and close are never blocked.
                drop(gate);
                return execute_busy_read_only(
                    manager,
                    managed,
                    command,
                    params.operation_id,
                    digest,
                    invocations,
                )
                .await;
            }
            let resolver = match (sender_socket, user_input.as_mut()) {
                (Some(socket), Some(input)) => {
                    Some(browser_input_resolver(&managed, socket, input)?)
                }
                _ => None,
            };
            let anchor = managed
                .journal
                .cursor()
                .await
                .map(|cursor| cursor.checkpoint_id);
            managed
                .client_tools
                .set_history_anchor(&record.id, anchor)
                .await
                .map_err(safe)?;
            if let Some(input) = user_input.as_ref() {
                managed.naming.admission.arm(Some(input.clone()));
            }
            let timestamp = now();
            let mut operation = manager
                .directory
                .create_operation(OperationRecord {
                    version: RECORD_VERSION,
                    id: params.operation_id,
                    session_id: record.id,
                    owner: record.owner,
                    method: command.method.clone(),
                    payload_hash: digest,
                    status: "accepted".into(),
                    result: Some(json!({ "server_instance": manager.instance })),
                    revision: 0,
                    created_at_ms: timestamp,
                    updated_at_ms: timestamp,
                })
                .await
                .map_err(safe)?;
            managed.hub.set_operation(Some(operation.id.clone()));
            let cancellation = managed
                .hub
                .operation_cancellation()
                .expect("slash admission installs cancellation under the command gate");
            if let Err(error) = manager.refresh(&managed).await {
                managed.hub.set_operation(None);
                operation.status = "failed".into();
                operation.revision = 1;
                operation.updated_at_ms = now().max(operation.updated_at_ms);
                operation.result = Some(
                    json!({ "error": { "code": "snapshot_failed", "message": "Slash request was not started" } }),
                );
                let _ = manager
                    .directory
                    .replace_operation(&operation.owner.clone(), 0, operation)
                    .await;
                return Err(safe(error));
            }
            let started = managed
                .session
                .stream_agent_slash_batch_with_resolver(
                    invocations,
                    user_input,
                    Some(operation.id.clone()),
                    resolver,
                    cancellation,
                )
                .await;
            turn::settle_started_stream(manager, managed, operation, started, None).await
        }
    }
}

async fn execute_busy_read_only(
    manager: &Manager,
    managed: Arc<Managed>,
    command: &Command,
    operation_id: String,
    digest: String,
    invocations: Vec<SlashInvocation>,
) -> Result<Value, WireError> {
    let record = managed.record.lock().await.clone();
    let timestamp = now();
    let after_message_id = managed
        .hub
        .snapshot()
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| messages.last())
        .and_then(|message| message.get("id"))
        .cloned()
        .unwrap_or(Value::Null);
    let mut operation = manager
        .directory
        .create_operation(OperationRecord {
            version: RECORD_VERSION,
            id: operation_id,
            session_id: record.id,
            owner: record.owner,
            method: command.method.clone(),
            payload_hash: digest,
            status: "accepted".into(),
            result: Some(json!({ "server_instance": manager.instance })),
            revision: 0,
            created_at_ms: timestamp,
            updated_at_ms: timestamp,
        })
        .await
        .map_err(safe)?;
    let started = managed
        .session
        .stream_agent_slash_batch_with_settlement(
            invocations,
            None,
            Some(operation.id.clone()),
            managed.flags.close_token.child_token(),
        )
        .await;
    let outcome = match started {
        Ok((mut stream, settlement_guard)) => {
            let mut terminal: Result<Value, Error> = Err(Error::protocol(
                "busy slash stream ended without terminal event",
            ));
            loop {
                match stream.recv().await {
                    Some(Ok(SessionEvent::Finished {
                        outcome: mut finished,
                    })) => {
                        finished.usage.provider_details.clear();
                        terminal = serde_json::to_value(finished).map_err(Error::from);
                        break;
                    }
                    Some(Ok(SessionEvent::Model { .. })) => {}
                    Some(Err(error)) => {
                        terminal = Err(error);
                        break;
                    }
                    None => break,
                }
            }
            drop(settlement_guard);
            terminal
        }
        Err(error) => Err(error),
    };
    operation.status = match &outcome {
        Ok(_) => "completed",
        Err(Error::Cancelled) => "cancelled",
        Err(_) => "failed",
    }
    .into();
    operation.revision = 1;
    operation.updated_at_ms = now().max(operation.updated_at_ms);
    operation.result = Some(match outcome {
        Ok(mut value) => {
            value["after_message_id"] = after_message_id;
            value
        }
        Err(error) => json!({
            "error": safe(error),
            "after_message_id": after_message_id,
        }),
    });
    let receipt = match manager
        .directory
        .replace_operation(&operation.owner.clone(), 0, operation)
        .await
    {
        Ok(receipt) => receipt,
        Err(_) => {
            managed.flags.faulted.store(true, Ordering::Release);
            managed
                .hub
                .publish(super::super::SessionRuntimeEvent::ResyncRequired(
                    super::super::ResyncReason::ReceiptPublicationFailed,
                ));
            return Err(WireError::new(
                "outcome_unknown",
                "Busy slash operation outcome requires reconciliation",
            ));
        }
    };
    managed.hub.publish(super::super::SessionRuntimeEvent::Turn(
        serde_json::to_value(&receipt).map_err(|_| serialization())?,
    ));
    serde_json::to_value(receipt).map_err(|_| serialization())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::Principal;
    use microcrab_auditor::{Auditor, VariableView};
    use microcrab_generate_transport::Content;
    use microcrab_protocol::{Response, Usage};
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;
    use tokio_util::sync::CancellationToken;

    struct DummyModel {
        calls: AtomicUsize,
        block_first: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Semaphore>)>,
    }

    #[async_trait::async_trait]
    impl microcrab_session::Client for DummyModel {
        async fn complete(
            &self,
            _: &Content,
            _: &dyn Auditor,
            _: &dyn VariableView,
            token: CancellationToken,
        ) -> Result<Response, microcrab_generate_transport::Error> {
            let idx = self.calls.fetch_add(1, Ordering::SeqCst);
            if idx == 0
                && let Some((entered, release)) = &self.block_first
            {
                entered.notify_one();
                let permit = tokio::select! {
                    _ = token.cancelled() => return Err(microcrab_generate_transport::Error::Cancelled),
                    permit = release.acquire() => permit.map_err(|_| microcrab_generate_transport::Error::Cancelled)?,
                };
                permit.forget();
            }
            Ok(Response {
                provider_metadata: None,
                content: "assistant settled".into(),
                tool_calls: vec![],
                usage: Usage::default(),
            })
        }
    }

    fn universal_wasm_path() -> PathBuf {
        for ancestor in PathBuf::from(env!("CARGO_MANIFEST_DIR")).ancestors() {
            let candidate = ancestor.join("target/root-build/core/universal.wasm");
            if candidate.is_file() {
                return candidate;
            }
        }
        panic!(
            "universal.wasm not found above CARGO_MANIFEST_DIR ({})",
            env!("CARGO_MANIFEST_DIR")
        );
    }

    fn sample_registry() -> ServerSlashRegistry {
        ServerSlashRegistry::build(
            Some("universal"),
            vec![
                SlashCommandSpec {
                    name: "status".into(),
                    description: "Inspect status".into(),
                    usage: "/status".into(),
                    args: vec![],
                    allow_while_busy: true,
                },
                SlashCommandSpec {
                    name: "goal".into(),
                    description: "Set goal".into(),
                    usage: "/goal <criteria|clear>".into(),
                    args: vec![],
                    allow_while_busy: false,
                },
                SlashCommandSpec {
                    name: "compact".into(),
                    description: "Guest compact helper".into(),
                    usage: "/compact".into(),
                    args: vec![],
                    allow_while_busy: false,
                },
            ],
        )
    }

    #[test]
    fn registry_namespaces_server_collisions_and_guards_composite_batches() {
        let registry = sample_registry();
        assert_eq!(
            registry.resolve("compact").unwrap().owner,
            SlashCommandOwnerKind::Server
        );
        let guest_compact = registry.resolve("universal:compact").unwrap();
        assert_eq!(guest_compact.owner, SlashCommandOwnerKind::Agent);
        assert_eq!(guest_compact.canonical_name, "compact");

        // Standalone /compact maps cleanly to ServerCompact.
        let single_compact = validate_batch(
            &registry,
            &[SlashInvocation {
                command: "/compact".into(),
                raw_args: "keep errors".into(),
            }],
            None,
        )
        .unwrap();
        assert!(matches!(
            single_compact,
            ValidatedSlashPlan::ServerCompact { instruction } if instruction == "keep errors"
        ));

        // Composite batches with /compact, /undo, /redo, /rollback, or unknown fail explicitly.
        for bad in ["compact", "/compact", "undo", "redo", "rollback", "unknown"] {
            let err = validate_batch(
                &registry,
                &[
                    SlashInvocation {
                        command: "status".into(),
                        raw_args: String::new(),
                    },
                    SlashInvocation {
                        command: bad.into(),
                        raw_args: String::new(),
                    },
                ],
                None,
            )
            .unwrap_err();
            assert_eq!(err.code, "unsupported_slash_batch", "bad cmd: {bad}");
        }

        // /compact + user_input also rejected with unsupported_slash_batch.
        let err = validate_batch(
            &registry,
            &[SlashInvocation {
                command: "compact".into(),
                raw_args: String::new(),
            }],
            Some(&SessionInput::text("also answer")),
        )
        .unwrap_err();
        assert_eq!(err.code, "unsupported_slash_batch");

        // Multi-slash Guest + user_input succeeds and preserves canonical names.
        let plan = validate_batch(
            &registry,
            &[
                SlashInvocation {
                    command: "status".into(),
                    raw_args: String::new(),
                },
                SlashInvocation {
                    command: "/goal".into(),
                    raw_args: "finish".into(),
                },
            ],
            Some(&SessionInput::text("start now")),
        )
        .unwrap();
        match plan {
            ValidatedSlashPlan::AgentBatch {
                invocations,
                user_input,
                ..
            } => {
                assert_eq!(invocations.len(), 2);
                assert_eq!(invocations[0].command, "status");
                assert_eq!(invocations[1].command, "goal");
                assert!(user_input.is_some());
            }
            ValidatedSlashPlan::ServerCompact { .. } => panic!("expected AgentBatch"),
        }
    }

    #[cfg(feature = "storage-file")]
    #[tokio::test]
    async fn session_slash_lists_only_server_compact_for_universal_and_rejects_removed_guest_commands()
     {
        let wasm = universal_wasm_path();
        let model = Arc::new(DummyModel {
            calls: AtomicUsize::new(0),
            block_first: None,
        });
        let root = std::env::temp_dir().join(format!("microcrab-slash-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let mut config: crate::config::Config = serde_json::from_value(json!({
            "data_dir": root.join(".data"),
            "storage": "file",
            "provider": {
                "endpoint": "http://127.0.0.1:1/v1/chat/completions",
                "model": "test",
                "timeout_ms": 100
            },
            "auto_rename": false,
            "agent": { "path": wasm },
            "auth": {
                "issuer": "http://127.0.0.1:9900",
                "authorization_endpoint": "http://127.0.0.1:9900/authorize",
                "token_endpoint": "http://127.0.0.1:9900/token",
                "jwks_uri": "http://127.0.0.1:9900/jwks",
                "client_id": "test",
                "redirect_uri": "http://127.0.0.1:4096/api/auth/callback",
                "allowed_origins": ["http://127.0.0.1:4096"],
                "jwt_secret": "test-key-at-least-thirty-two-characters"
            }
        }))
        .unwrap();
        config.resolve(&root).unwrap();
        crate::project::seed_test_projects(
            &config.data_dir,
            json!([{ "id": "project", "name": "Project", "root": root, "owners": ["owner"] }]),
        );
        let manager = Manager::with_client(config, model.clone()).await.unwrap();
        let created = super::super::create(
            &manager,
            "owner",
            &serde_json::from_value(json!({
                "v": 1,
                "type": "command",
                "request_id": uuid::Uuid::new_v4().to_string(),
                "method": "session.create",
                "params": {
                    "project_id": "project",
                    "operation_id": uuid::Uuid::new_v4().to_string()
                }
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        let session_id = created["id"].as_str().unwrap().to_owned();
        let principal = Principal::for_test("owner");

        // Bind client-tools executor before session.open when host capabilities are present.
        let digest = manager
            .client_tools(&session_id)
            .await
            .unwrap()
            .snapshot()
            .await
            .catalog_digest;
        manager
            .client_tool_command(
                &principal,
                "executor",
                &serde_json::from_value(json!({
                    "v": 1,
                    "type": "command",
                    "request_id": uuid::Uuid::new_v4().to_string(),
                    "method": super::super::CLIENT_TOOLS_BIND,
                    "session_id": session_id,
                    "params": {
                        "client_id": "slash-test",
                        "catalog_digest": digest
                    }
                }))
                .unwrap(),
            )
            .await
            .unwrap();

        // Snapshot exposes slash_catalog containing only Server-owned compact for Universal.
        let opened = manager
            .command(
                &principal,
                &serde_json::from_value(json!({
                    "v": 1,
                    "type": "command",
                    "request_id": uuid::Uuid::new_v4().to_string(),
                    "method": "session.open",
                    "session_id": session_id,
                    "params": {}
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        let catalog = opened["slash_catalog"].as_array().unwrap();
        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog[0]["name"], "compact");
        assert_eq!(catalog[0]["owner"], "server");

        // Reject single removed guest command (/status or /goal) before admission.
        for (cmd, args) in [("status", ""), ("goal", "ship v0.7.5")] {
            let err = manager
                .command(
                    &principal,
                    &serde_json::from_value(json!({
                        "v": 1,
                        "type": "command",
                        "request_id": uuid::Uuid::new_v4().to_string(),
                        "method": "session.slash",
                        "session_id": session_id,
                        "params": {
                            "operation_id": uuid::Uuid::new_v4().to_string(),
                            "commands": [{ "command": cmd, "raw_args": args }]
                        }
                    }))
                    .unwrap(),
                )
                .await
                .unwrap_err();
            assert_eq!(err.code, "unsupported_slash_command");
        }

        // Reject composite request targeting removed /goal with accompanying user_input body.
        let err_with_body = manager
            .command(
                &principal,
                &serde_json::from_value(json!({
                    "v": 1,
                    "type": "command",
                    "request_id": uuid::Uuid::new_v4().to_string(),
                    "method": "session.slash",
                    "session_id": session_id,
                    "params": {
                        "operation_id": uuid::Uuid::new_v4().to_string(),
                        "commands": [{ "command": "goal", "raw_args": "build" }],
                        "user_input": { "parts": [{ "type": "text", "text": "start" }] }
                    }
                }))
                .unwrap(),
            )
            .await
            .unwrap_err();
        assert_eq!(err_with_body.code, "unsupported_slash_batch");

        // Reject composite batch mixing /goal + /compact with 0 model calls.
        let err_mixed = manager
            .command(
                &principal,
                &serde_json::from_value(json!({
                    "v": 1,
                    "type": "command",
                    "request_id": uuid::Uuid::new_v4().to_string(),
                    "method": "session.slash",
                    "session_id": session_id,
                    "params": {
                        "operation_id": uuid::Uuid::new_v4().to_string(),
                        "commands": [
                            { "command": "goal", "raw_args": "build" },
                            { "command": "compact", "raw_args": "" }
                        ]
                    }
                }))
                .unwrap(),
            )
            .await
            .unwrap_err();
        assert_eq!(err_mixed.code, "unsupported_slash_batch");
        assert_eq!(model.calls.load(Ordering::SeqCst), 0);

        manager.close().await.unwrap();
    }
}
