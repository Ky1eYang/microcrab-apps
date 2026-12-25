//! Generic browser-owned tool execution. Catalog admission belongs to explicit
//! session epoch boundaries; socket binding only leases an already frozen catalog.
mod bridge;
mod decisions;
mod model;
mod store;
#[cfg(test)]
mod tests;

pub(crate) use bridge::ClientTools;
pub(in crate::manager) async fn decisions_for_session_storage(
    storage: &crate::storage::app::AppStorage,
    owner: &str,
    parent_session_id: &str,
    kind: &str,
    session_id: &str,
) -> Result<Vec<serde_json::Value>, microcrab_session::Error> {
    let store =
        decisions::DecisionStore::open_with_storage(storage.clone(), owner, parent_session_id)
            .await?;
    Ok(store.for_session(kind, session_id))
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
