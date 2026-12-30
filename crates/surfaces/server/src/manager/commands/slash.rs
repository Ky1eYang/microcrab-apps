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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum SlashCommandOwnerKind {
    Server,
    Agent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct SlashCatalogEntry {
    name: String,
    canonical_name: String,
    owner: SlashCommandOwnerKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_id: Option<String>,
    description: String,
    usage: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    args: Vec<SlashArgSpec>,
    allow_while_busy: bool,
}

#[derive(Clone, Debug)]
struct ServerSlashRegistry {
    entries: Vec<SlashCatalogEntry>,
}

impl ServerSlashRegistry {
    fn build(agent_id: Option<&str>, guest_commands: Vec<SlashCommandSpec>) -> Self {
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

    fn resolve(&self, raw_name: &str) -> Option<&SlashCatalogEntry> {
        let normalized = normalize_name(raw_name);
        if normalized.is_empty() {
            return None;
        }
        self.entries
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(&normalized))
    }
}

pub(in crate::manager) async fn catalog_value(session: &microcrab_session::Session) -> Value {
    let agent_id = session
        .communication_identity()
        .map(|identity| identity.agent_id.as_str().to_owned());
    let guest_commands = session.list_slash_commands().await.unwrap_or_default();
    let registry = ServerSlashRegistry::build(agent_id.as_deref(), guest_commands);
    serde_json::to_value(&registry.entries).unwrap_or_else(|_| json!([]))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SlashBatchParams {
    commands: Vec<SlashInvocation>,
    #[serde(default)]
    user_input: Option<SessionInput>,
    #[serde(default)]
    sealed_vault_delta: Option<String>,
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
            super::apply_sealed_vault_delta(
                manager,
                &managed,
                &record,
                params.sealed_vault_delta.as_deref(),
            )?;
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
}
