//! Read-only SessionState projection of bound Teamwork topology and member Agent descriptions.
use super::{super::Manager, crud};
use async_trait::async_trait;
use microcrab_session::{
    Reference, ReferenceCapabilities, ReferenceContent, ReferenceEntry, ReferenceError,
    ReferenceProjection,
};
use serde_json::{Value, json};
use std::sync::{RwLock, Weak};
use tokio_util::sync::CancellationToken;

pub(in crate::manager) struct TeamworkTopologyReference {
    manager: Weak<Manager>,
    owner: String,
    session_id: String,
    exact: RwLock<Option<Value>>,
    short_model: RwLock<Option<Value>>,
}

impl TeamworkTopologyReference {
    pub(in crate::manager) fn new(manager: Weak<Manager>, owner: String, session_id: String) -> Self {
        Self {
            manager,
            owner,
            session_id,
            exact: RwLock::new(None),
            short_model: RwLock::new(None),
        }
    }
}

fn short_id(id: &str) -> String {
    if let Some(rest) = id.strip_prefix("p-") {
        let take = rest.len().min(8);
        return format!("p-{}", &rest[..take]);
    }
    let take = id.len().min(8);
    id[..take].to_owned()
}

fn build_projection_value(view: &crud::TeamworkView, short: bool) -> Value {
    let members: Vec<Value> = view
        .members
        .iter()
        .map(|member| {
            let project_id = if short {
                short_id(&member.project_id)
            } else {
                member.project_id.clone()
            };
            let session_id = if short {
                short_id(&member.session_id)
            } else {
                member.session_id.clone()
            };
            json!({
                "alias": member.alias,
                "project_id": project_id,
                "project_name": member.project_name,
                "session_id": session_id,
                "session_title": member.session_title,
                "agent": member.agent,
                "agent_description": member.agent_description,
                "mode": member.mode,
                "mode_description": member.mode_description,
                "role_summary": member.role_summary,
                "enabled": member.enabled,
                "available": member.available,
                "external_messaging_enabled": member.external_messaging_enabled,
            })
        })
        .collect();
    json!({
        "id": view.id,
        "name": view.name,
        "description": view.description,
        "revision": view.revision,
        "host_project_id": if short { short_id(&view.host_project_id) } else { view.host_project_id.clone() },
        "host_project_name": view.host_project_name,
        "members": members,
    })
}

#[async_trait]
impl Reference for TeamworkTopologyReference {
    fn kind(&self) -> &str {
        "teamwork"
    }

    fn capabilities(&self) -> ReferenceCapabilities {
        ReferenceCapabilities {
            list: false,
            expand: false,
            add: false,
            update: false,
            remove: false,
            refresh: true,
            quota: false,
        }
    }

    async fn load(&self, cancel: CancellationToken) -> Result<(), ReferenceError> {
        self.refresh(cancel).await
    }

    fn list(&self) -> Result<Vec<ReferenceEntry>, ReferenceError> {
        Ok(Vec::new())
    }

    fn projections(&self) -> Result<ReferenceProjection, ReferenceError> {
        let exact = self
            .exact
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let short_model = self
            .short_model
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        Ok(ReferenceProjection { exact, short_model })
    }

    async fn expand(
        &self,
        _id: &str,
        _cancel: CancellationToken,
    ) -> Result<Option<ReferenceContent>, ReferenceError> {
        Ok(None)
    }

    async fn refresh(&self, cancel: CancellationToken) -> Result<(), ReferenceError> {
        if cancel.is_cancelled() {
            return Err(ReferenceError::cancelled());
        }
        let Some(manager) = self.manager.upgrade() else {
            return Ok(());
        };
        let record = manager
            .teamworks
            .get_by_session(&self.owner, &self.session_id)
            .await
            .map_err(|error| ReferenceError::failed(error.diagnostic_reason()))?;
        if cancel.is_cancelled() {
            return Err(ReferenceError::cancelled());
        }
        let Some(record) = record else {
            *self.exact.write().unwrap_or_else(|e| e.into_inner()) = None;
            *self.short_model.write().unwrap_or_else(|e| e.into_inner()) = None;
            return Ok(());
        };
        let view = crud::project_teamwork_topology_summary(&manager, &self.owner, record)
            .await
            .map_err(|error| ReferenceError::failed(error.message))?;
        let exact_val = build_projection_value(&view, false);
        let short_val = build_projection_value(&view, true);
        *self.exact.write().unwrap_or_else(|e| e.into_inner()) = Some(exact_val);
        *self.short_model.write().unwrap_or_else(|e| e.into_inner()) = Some(short_val);
        Ok(())
    }
}
