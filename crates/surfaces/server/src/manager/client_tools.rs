//! Generic browser-owned tool execution. Catalog admission belongs to explicit
//! session epoch boundaries; socket binding only leases an already frozen catalog.
mod bridge;
mod decisions;
mod model;
mod store;
#[cfg(test)]
mod tests;

pub(crate) use bridge::ClientTools;
pub(in crate::manager) fn decisions_in_dir(
    session_dir: &std::path::Path,
    kind: &str,
    session_id: &str,
) -> Result<Vec<serde_json::Value>, microcrab_session::Error> {
    Ok(decisions::DecisionStore::open(session_dir)?.for_session(kind, session_id))
}
pub(super) use model::validate_catalog;
pub(crate) use model::{
    BindRequest, CallRecord, ClientToolDefinition, ClientToolPhase, OutputRequest, PrepareRequest,
    ResultRequest, SecretRequest,
};
#[cfg(test)]
use model::{BindSnapshot, CallStatus, ClientRole};
use serde::{Deserialize, Serialize};

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClientCallsQuery {
    pub(crate) cursor: Option<usize>,
    pub(crate) limit: Option<usize>,
}
