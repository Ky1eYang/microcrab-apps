//! Application-level Teamwork configuration, CRUD, Mode-A cross-Project broker,
//! and Session coordinator tools. Zero Core awareness of Project or Teamwork.
pub(crate) mod broker;
pub(crate) mod crud;
pub(crate) mod reference;
#[cfg(test)]
mod tests;
pub(crate) mod tools;

pub(in crate::manager) use broker::BrokerState;

use super::Manager;
use crate::storage::domain::TeamworkRecord;

pub(in crate::manager) fn teamwork_reply_source_identity(alias: &str) -> String {
    const PREFIX: &str = "teamwork_";
    let max_alias = 64 - PREFIX.len();
    let mut take = alias.len().min(max_alias);
    while !alias.is_char_boundary(take) {
        take = take.saturating_sub(1);
    }
    format!("{PREFIX}{}", &alias[..take])
}

pub(in crate::manager) fn speaker_identity_for(teamwork_id: &str, alias: &str) -> String {
    use sha2::{Digest, Sha256};
    let short_tw = teamwork_id.strip_prefix("tw_").unwrap_or(teamwork_id);
    let prefix = &short_tw[..short_tw.len().min(8)];
    let digest: String = Sha256::digest(alias.as_bytes())
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("tw_{prefix}_{digest}")
}

pub(in crate::manager) async fn extend_external_tools_for_session(
    manager: &Manager,
    owner: &str,
    session_id: &str,
    tools: &mut Vec<std::sync::Arc<dyn microcrab_session::runtime::tool::Tool>>,
) -> Result<(), microcrab_session::Error> {
    if let Some(record) = manager.teamworks.get_by_session(owner, session_id).await? {
        tools.extend(tools::build_coordinator_tools(manager, record));
    }
    Ok(())
}

pub(in crate::manager) fn generate_teamwork_id() -> String {
    let raw = uuid::Uuid::new_v4().simple().to_string();
    format!("tw_{}", &raw[..16])
}

pub(in crate::manager) fn validate_opt_in_list(list: &[String]) -> Result<(), microcrab_protocol::application::WireError> {
    for id in list {
        if id.is_empty() || id.len() > 256 || id.contains('\0') {
            return Err(microcrab_protocol::application::WireError::new(
                "invalid_params",
                "Invalid project_id in enable_project_external_messaging",
            ));
        }
    }
    Ok(())
}

pub(in crate::manager) fn check_member_shape(record: &TeamworkRecord) -> Result<(), microcrab_protocol::application::WireError> {
    record.validate().map_err(|err| {
        microcrab_protocol::application::WireError::new(
            "invalid_params",
            err.diagnostic_reason(),
        )
    })
}
