//! GET /api/v1/a2a/sessions/{session_id}/.well-known/agent-card.json
use super::{
    authenticate_gate,
    dto::{AgentCapabilities, AgentCard, AgentInterface, AgentSkill},
};
use crate::{Application, route::body_frames};
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use serde_json::{Map, json};
use std::sync::Arc;

pub(super) async fn get_card(
    State(state): State<Arc<Application>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(key) = super::bearer(&headers) else {
        return super::not_found().into_response();
    };
    let auth = match authenticate_gate(&state, &key, &session_id).await {
        Ok(auth) => auth,
        Err(error) => return error.into_response(),
    };
    let short_id: String = auth.session_id.chars().take(8).collect();
    let Some(endpoints) = state.manager.config.speaker_endpoints(&session_id) else {
        return super::not_found().into_response();
    };
    let url = endpoints.rpc_url;
    let mut security_schemes = Map::new();
    security_schemes.insert(
        "bearerAuth".into(),
        json!({
            "type": "http",
            "scheme": "bearer"
        }),
    );
    let mut bearer_req = Map::new();
    bearer_req.insert("bearerAuth".into(), json!([]));

    let card = AgentCard {
        name: format!("microcrab-session-{short_id}"),
        description: "Submit text to this Session and read its explicit external replies.".into(),
        url: url.clone(),
        version: env!("CARGO_PKG_VERSION"),
        protocol_version: "0.3.0",
        preferred_transport: "JSONRPC",
        additional_interfaces: vec![AgentInterface {
            url,
            transport: "JSONRPC",
        }],
        supports_authenticated_extended_card: false,
        capabilities: AgentCapabilities {
            streaming: true,
            push_notifications: false,
            state_transition_history: false,
            extensions: vec![json!({
                "uri": super::EXTENSION,
                "description": "Observe an admitted operation and close an external dialogue",
                "required": false,
                "params": {"methods": [super::OBSERVE, super::CLOSE], "noReply": "automatic-at-turn-settlement"}
            })],
        },
        security_schemes,
        security: vec![bearer_req],
        default_input_modes: vec!["text/plain"],
        default_output_modes: vec!["text/plain"],
        skills: vec![AgentSkill {
            id: "session_dialogue",
            name: "External Dialogue",
            description: "Submit text input to this governed MicroCrab session and observe explicit external replies.",
            tags: vec!["microcrab", "dialogue"],
        }],
    };
    body_frames::json_response(card, state.manager.config.max_frame_bytes)
}
