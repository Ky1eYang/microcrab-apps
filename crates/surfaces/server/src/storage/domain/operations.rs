//! Shared operation binding, lifecycle phase, and owner-receipt domain contracts.

use microcrab_storage::ir::{Digest32, StoreError, StoreResult, validate_id};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Session,
    Configuration,
    Library,
    Teamwork,
    RelayKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationPhase {
    Admitted,
    Running,
    Uncertain,
    Succeeded,
    Failed,
}

impl OperationPhase {
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed)
    }
}

/// Typed payload carried on owner-only receipts (replaces JSON-in-string `generated_id`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OwnerOutcomePayload {
    #[default]
    None,
    GeneratedId {
        id: String,
    },
    TeamworkCleanup {
        team_session_id: String,
    },
}

/// Bounded receipt stored on owner-only commands (where `sid` is `None`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerReceipt {
    pub object_id: String,
    pub committed_rev: u64,
    pub outcome: String,
    #[serde(default)]
    pub payload: OwnerOutcomePayload,
}

impl OwnerReceipt {
    pub fn generated_id(&self) -> Option<&str> {
        match &self.payload {
            OwnerOutcomePayload::GeneratedId { id } => Some(id.as_str()),
            _ => None,
        }
    }

    pub fn teamwork_cleanup_session(&self) -> Option<&str> {
        match &self.payload {
            OwnerOutcomePayload::TeamworkCleanup { team_session_id } => {
                Some(team_session_id.as_str())
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestBinding {
    pub op_id: String,
    pub owner: String,
    pub target_kind: TargetKind,
    pub session_id: Option<String>,
    pub subject: Option<String>,
    pub method: String,
    pub input_hash: Digest32,
}

impl RequestBinding {
    pub fn validate(&self) -> StoreResult<()> {
        validate_id("op_id", &self.op_id)?;
        validate_id("owner", &self.owner)?;
        validate_id("method", &self.method)?;
        if self.target_kind == TargetKind::Session {
            let sid = self.session_id.as_deref().ok_or_else(|| {
                StoreError::InvalidInput("session operation requires session_id".into())
            })?;
            validate_id("session_id", sid)?;
        } else {
            if self.session_id.is_some() {
                return Err(StoreError::InvalidInput(
                    "owner-only operation must not carry session_id".into(),
                ));
            }
            let subject = self.subject.as_deref().ok_or_else(|| {
                StoreError::InvalidInput("owner-only operation requires canonical subject".into())
            })?;
            validate_id("subject", subject)?;
        }
        Ok(())
    }
}
