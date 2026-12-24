//! Server-injected Mode-A Teamwork coordinator tools. Injected strictly into root
//! `teamwork_session_id` sessions; never inherited by delegated child sessions.
use super::{super::Manager, broker, crud};
use async_trait::async_trait;
use microcrab_permission::{Action, Matcher, Permission};
use microcrab_protocol::ToolDefinition;
use microcrab_session::{
    Error,
    execution::FinalOutput,
    runtime::tool::{Tool, ToolContext, ToolOutput},
};
use crate::storage::domain::TeamworkRecord;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{Arc, Weak};

pub(crate) const TOOL_STATUS: &str = "teamwork_status";
pub(crate) const TOOL_DISPATCH: &str = "teamwork_dispatch";
pub(crate) const TOOL_CLOSE_DIALOGUE: &str = "teamwork_close_dialogue";

pub(in crate::manager) fn reserved(name: &str) -> bool {
    matches!(name, TOOL_STATUS | TOOL_DISPATCH | TOOL_CLOSE_DIALOGUE)
}

pub(super) fn build_coordinator_tools(
    manager: &Manager,
    record: TeamworkRecord,
) -> Vec<Arc<dyn Tool>> {
    let scope = Arc::new(TeamworkToolScope {
        manager: manager.self_ref.clone(),
        owner: record.owner,
        teamwork_id: record.id,
    });
    vec![
        Arc::new(TeamworkStatusTool {
            scope: scope.clone(),
        }),
        Arc::new(DispatchTool {
            scope: scope.clone(),
        }),
        Arc::new(CloseDialogueTool { scope }),
    ]
}

struct TeamworkToolScope {
    manager: Weak<Manager>,
    owner: String,
    teamwork_id: String,
}

impl TeamworkToolScope {
    fn manager(&self) -> Result<Arc<Manager>, Error> {
        self.manager.upgrade().ok_or(Error::Closed)
    }
}

struct TeamworkStatusTool {
    scope: Arc<TeamworkToolScope>,
}

#[async_trait]
impl Tool for TeamworkStatusTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            attachment_types: Vec::new(),
            name: TOOL_STATUS.into(),
            description: "Query real-time Teamwork member runtime status (session_status, available, diagnostic, open_dialogues). Static member topology and agent descriptions are already projected in <state><teamwork>; use this tool when you need live execution status or active dialogue IDs.".into(),
            parameters: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        }
    }

    fn permission_defaults(&self) -> Vec<Permission> {
        vec![Permission {
            agent: None,
            mode: None,
            tool: Some(Matcher::Exact(TOOL_STATUS.into())),
            args: vec![],
            action: Action::Allow,
        }]
    }

    async fn execute(&self, _arguments: Value, _context: ToolContext) -> Result<ToolOutput, Error> {
        let manager = self.scope.manager()?;
        let view = crud::get_teamwork(&manager, &self.scope.owner, &self.scope.teamwork_id)
            .await
            .map_err(|err| Error::tool_dynamic(err.message))?;
        let content = serde_json::to_value(view.members)
            .map_err(|err| Error::tool_dynamic(err.to_string()))?
            .to_string();
        Ok(ToolOutput::Final(FinalOutput {
            content,
            failure: None,
            attachments: Vec::new(),
        }))
    }
}

struct DispatchTool {
    scope: Arc<TeamworkToolScope>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DispatchArgs {
    alias: String,
    body: String,
    #[serde(default)]
    references: Vec<RefArg>,
    #[serde(default = "default_yield_ms")]
    yield_ms: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RefArg {
    ref_id: String,
}

fn default_yield_ms() -> u32 {
    5000
}

#[async_trait]
impl Tool for DispatchTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            attachment_types: Vec::new(),
            name: TOOL_DISPATCH.into(),
            description: "Dispatch an asynchronous request to a bound Teamwork member Session across Projects. Optionally shares read-only PersonalLibrary ref_ids and waits up to yield_ms for an initial response. When the result has pending=true (status='open'), member replies are queued and delivered as a NEW turn only after you finish the current turn — briefly inform the user and end your turn instead of calling sleep or polling in the same turn, because sleeping blocks delivery of queued replies.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "alias": { "type": "string", "minLength": 1, "maxLength": 64 },
                    "body": { "type": "string", "minLength": 1, "maxLength": 8192 },
                    "references": {
                        "type": "array",
                        "maxItems": 16,
                        "items": {
                            "type": "object",
                            "properties": {
                                "ref_id": { "type": "string", "minLength": 1 }
                            },
                            "required": ["ref_id"],
                            "additionalProperties": false
                        }
                    },
                    "yield_ms": { "type": "integer", "minimum": 0, "maximum": 30000, "default": 5000 }
                },
                "required": ["alias", "body"],
                "additionalProperties": false
            }),
        }
    }

    fn permission_defaults(&self) -> Vec<Permission> {
        vec![Permission {
            agent: None,
            mode: None,
            tool: Some(Matcher::Exact(TOOL_DISPATCH.into())),
            args: vec![],
            action: Action::Ask,
        }]
    }

    async fn execute(&self, arguments: Value, _context: ToolContext) -> Result<ToolOutput, Error> {
        let args: DispatchArgs = serde_json::from_value(arguments)
            .map_err(|err| Error::tool_dynamic(err.to_string()))?;
        let manager = self.scope.manager()?;
        let ref_ids: Vec<String> = args.references.into_iter().map(|r| r.ref_id).collect();
        let outcome = broker::dispatch(
            &manager,
            &self.scope.owner,
            &self.scope.teamwork_id,
            &args.alias,
            &args.body,
            &ref_ids,
            args.yield_ms,
        )
        .await
        .map_err(|err| Error::tool_dynamic(format!("{}: {}", err.code, err.message)))?;
        let content = serde_json::to_value(outcome)
            .map_err(|err| Error::tool_dynamic(err.to_string()))?
            .to_string();
        Ok(ToolOutput::Final(FinalOutput {
            content,
            failure: None,
            attachments: Vec::new(),
        }))
    }
}

struct CloseDialogueTool {
    scope: Arc<TeamworkToolScope>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CloseDialogueArgs {
    alias: String,
    dialogue_id: String,
}

#[async_trait]
impl Tool for CloseDialogueTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            attachment_types: Vec::new(),
            name: TOOL_CLOSE_DIALOGUE.into(),
            description: "Close an open Teamwork dialogue with a member Session so no further cross-turn replies are accepted on that dialogue_id.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "alias": { "type": "string", "minLength": 1, "maxLength": 64 },
                    "dialogue_id": { "type": "string", "pattern": "^[0-9a-f]{8}$", "minLength": 8, "maxLength": 8 }
                },
                "required": ["alias", "dialogue_id"],
                "additionalProperties": false
            }),
        }
    }

    fn permission_defaults(&self) -> Vec<Permission> {
        vec![Permission {
            agent: None,
            mode: None,
            tool: Some(Matcher::Exact(TOOL_CLOSE_DIALOGUE.into())),
            args: vec![],
            action: Action::Allow,
        }]
    }

    async fn execute(&self, arguments: Value, _context: ToolContext) -> Result<ToolOutput, Error> {
        let args: CloseDialogueArgs = serde_json::from_value(arguments)
            .map_err(|err| Error::tool_dynamic(err.to_string()))?;
        let manager = self.scope.manager()?;
        let res = broker::close_dialogue(
            &manager,
            &self.scope.owner,
            &self.scope.teamwork_id,
            Some(&args.alias),
            &args.dialogue_id,
        )
        .await
        .map_err(|err| Error::tool_dynamic(format!("{}: {}", err.code, err.message)))?;
        Ok(ToolOutput::Final(FinalOutput {
            content: res.to_string(),
            failure: None,
            attachments: Vec::new(),
        }))
    }
}
