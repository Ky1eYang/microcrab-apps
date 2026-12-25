//! Creator display archive assembly; no edge into model Context or request audit.
pub(super) mod anchors;
mod checkpoint;
mod child;
pub(super) use checkpoint::CheckpointDisplay;
pub(super) mod fork;
mod graph;
mod query;
mod selection;
pub(super) mod window;
pub(super) use child::ChildDisplay;
use microcrab_protocol::application::WireError;
use microcrab_storage::display::{DisplayArchive, DisplayScope};
pub(super) use query::query;
#[cfg(test)]
pub(super) use query::query_cached;
pub(super) use selection::{
    begin_selection, bind_failure, finish_selection, selected_attempts, unadmitted_heads,
};
fn error(message: &str) -> WireError {
    WireError::new("display_unavailable", message)
}
pub(super) fn source_with_storage(
    storage: &crate::storage::app::AppStorage,
    owner: &str,
    root: &str,
    session: &str,
) -> DisplayArchive {
    let scope = DisplayScope::new(owner, root, session);
    DisplayArchive::new(storage.runtime_port(), scope)
}
