//! Bounded projection of terminal upstream facts. Only the worker reads pending
//! Usage bodies. Reports read projected rows and never inspect raw auditor data.
mod report;
mod store;
#[cfg(test)]
mod tests;

use crate::storage::usage_bridge::{Publication, UsageMetricsBridge};
use microcrab_auditor::{
    AuditBody, AuditOutcome, Auditor, AuditorError, BoxFuture, HookContext, Injection,
};
use microcrab_generate_transport::Protocol;
use microcrab_protocol::{Moment, Usage};
use microcrab_session::runtime::control_model::TerminalObservation;
pub(crate) use report::{Filter, Range, Window};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
pub(crate) use store::Dashboard;
use uuid::Uuid;

pub(crate) const DAY_MS: u64 = 86_400_000;
const RETENTION_MS: u64 = 30 * DAY_MS;
const CAPACITY: usize = 4096;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Source {
    Session,
    Relay,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Accepted,
    Unavailable,
    InvalidResponse,
    LimitExceeded,
    Cancelled,
    TimedOut,
}

impl From<AuditOutcome> for Outcome {
    fn from(value: AuditOutcome) -> Self {
        match value {
            AuditOutcome::Accepted => Self::Accepted,
            AuditOutcome::Unavailable => Self::Unavailable,
            AuditOutcome::InvalidResponse => Self::InvalidResponse,
            AuditOutcome::LimitExceeded => Self::LimitExceeded,
            AuditOutcome::Cancelled => Self::Cancelled,
            AuditOutcome::TimedOut => Self::TimedOut,
        }
    }
}

impl Outcome {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Unavailable => "unavailable",
            Self::InvalidResponse => "invalid_response",
            Self::LimitExceeded => "limit_exceeded",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
        }
    }
}

/// Only public route identifiers, never an endpoint, auth information or variant data.
#[derive(Clone)]
pub(crate) struct Model {
    pub provider_id: String,
    pub model: String,
    pub protocol: Option<Protocol>,
}

pub(crate) struct Terminal {
    pub outcome: Outcome,
    pub status_code: Option<u16>,
    pub latency_ms: Option<u64>,
    pub ttft_ms: Option<u64>,
    pub usage: Option<Usage>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Event {
    pub(crate) event_id: Uuid,
    pub(crate) ts_ms: u64,
    pub(crate) request_id: Option<String>,
    pub(crate) source: Source,
    pub(crate) source_id: String,
    pub(crate) source_label: Option<String>,
    pub(crate) provider_id: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) protocol: Option<Protocol>,
    pub(crate) outcome: Outcome,
    pub(crate) status_code: Option<u16>,
    pub(crate) latency_ms: Option<u64>,
    pub(crate) ttft_ms: Option<u64>,
    pub(crate) usage: Option<Counters>,
}

/// Dimension-only projection metadata stored in `stream_events.metrics`.
/// Token counters live strictly in `stream_events.body` (single authority).
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DimensionMetrics {
    pub(crate) event_id: Uuid,
    pub(crate) ts_ms: u64,
    pub(crate) request_id: Option<String>,
    pub(crate) source: Source,
    pub(crate) source_id: String,
    pub(crate) source_label: Option<String>,
    pub(crate) provider_id: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) protocol: Option<Protocol>,
    pub(crate) outcome: Outcome,
    pub(crate) status_code: Option<u16>,
    pub(crate) latency_ms: Option<u64>,
    pub(crate) ttft_ms: Option<u64>,
}

impl From<&Event> for DimensionMetrics {
    fn from(ev: &Event) -> Self {
        Self {
            event_id: ev.event_id,
            ts_ms: ev.ts_ms,
            request_id: ev.request_id.clone(),
            source: ev.source,
            source_id: ev.source_id.clone(),
            source_label: ev.source_label.clone(),
            provider_id: ev.provider_id.clone(),
            model: ev.model.clone(),
            protocol: ev.protocol,
            outcome: ev.outcome,
            status_code: ev.status_code,
            latency_ms: ev.latency_ms,
            ttft_ms: ev.ttft_ms,
        }
    }
}

impl DimensionMetrics {
    pub(crate) fn into_event(self, usage: Option<Counters>) -> Event {
        Event {
            event_id: self.event_id,
            ts_ms: self.ts_ms,
            request_id: self.request_id,
            source: self.source,
            source_id: self.source_id,
            source_label: self.source_label,
            provider_id: self.provider_id,
            model: self.model,
            protocol: self.protocol,
            outcome: self.outcome,
            status_code: self.status_code,
            latency_ms: self.latency_ms,
            ttft_ms: self.ttft_ms,
            usage,
        }
    }
}

/// Explicit allowlist: Core Usage also includes opaque provider_details.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Counters {
    pub(crate) input_tokens: Option<u64>,
    pub(crate) output_tokens: Option<u64>,
    pub(crate) cache_read_tokens: Option<u64>,
    pub(crate) cache_write_tokens: Option<u64>,
    pub(crate) reasoning_tokens: Option<u64>,
    pub(crate) uncached_input_tokens: Option<u64>,
    pub(crate) non_reasoning_output_tokens: Option<u64>,
    pub(crate) total_tokens: Option<u64>,
    pub(crate) samples: u64,
}
impl From<&Usage> for Counters {
    fn from(value: &Usage) -> Self {
        Self {
            input_tokens: value.input_tokens,
            output_tokens: value.output_tokens,
            cache_read_tokens: value.cache_read_tokens,
            cache_write_tokens: value.cache_write_tokens,
            reasoning_tokens: value.reasoning_tokens,
            uncached_input_tokens: value.uncached_input_tokens,
            non_reasoning_output_tokens: value.non_reasoning_output_tokens,
            total_tokens: value.total_tokens,
            samples: value.samples.max(1),
        }
    }
}
impl Event {
    fn key(&self) -> (u64, Uuid) {
        (self.ts_ms, self.event_id)
    }
}

/// Do not truncate or otherwise misidentify an overlong route. Public IDs use
/// non-whitespace, control-free strings and must not resemble URLs or relay keys.
fn identifier(text: &str) -> Option<String> {
    (!text.is_empty()
        && text.len() <= 256
        && !text.chars().any(|c| c.is_whitespace() || c.is_control())
        && !text.contains("://")
        && !text.contains("mc_sk_"))
    .then(|| text.to_owned())
}

fn key_label(text: &str) -> Option<String> {
    (!text.is_empty()
        && text.len() <= 256
        && !text.chars().any(char::is_control)
        && !text.contains("mc_sk_"))
    .then(|| text.to_owned())
}

fn owner_key(owner: &str) -> String {
    format!("{:x}", Sha256::digest(owner.as_bytes()))
}

fn stable_event_id(source: Source, source_id: &str, request_id: &str) -> Uuid {
    let mut hasher = Sha256::new();
    hasher.update(match source {
        Source::Session => b"session\0".as_slice(),
        Source::Relay => b"relay\0".as_slice(),
    });
    hasher.update(source_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(request_id.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    Uuid::from_bytes(bytes)
}

fn event(
    source: Source,
    source_id: &str,
    source_label: Option<String>,
    request_id: &str,
    route: &Model,
    terminal: &Terminal,
    counters: Option<&Usage>,
) -> Option<Event> {
    let source_id = identifier(source_id)?;
    let request_id = identifier(request_id)?;
    Some(Event {
        event_id: stable_event_id(source, &source_id, &request_id),
        ts_ms: super::now(),
        request_id: Some(request_id),
        source,
        source_id,
        source_label,
        provider_id: identifier(&route.provider_id),
        model: identifier(&route.model),
        protocol: route.protocol,
        outcome: terminal.outcome,
        status_code: terminal
            .status_code
            .filter(|code| (100..=599).contains(code)),
        latency_ms: terminal.latency_ms,
        ttft_ms: terminal.ttft_ms,
        usage: counters.map(Counters::from),
    })
}

impl Dashboard {
    // Contract for the independent relay dispatcher. Exactly one terminal per
    // admitted logical request; preflight and internal retries are not rows.
    #[allow(
        dead_code,
        reason = "Independent relay dispatcher is integrated separately"
    )]
    pub(crate) fn record_relay(
        &self,
        owner: &str,
        key_id: &str,
        key_name: &str,
        request_id: &str,
        route: Model,
        terminal: Terminal,
    ) {
        if let Some(row) = event(
            Source::Relay,
            key_id,
            key_label(key_name),
            request_id,
            &route,
            &terminal,
            terminal.usage.as_ref(),
        ) {
            self.record(owner_key(owner), row);
        }
    }
}

/// The routed client installs this once around each call on its immutable target.
/// Core publishes each terminal upstream attempt, including retry and drop, here;
/// forwarding keeps the existing Session/child audit and UsageLedger intact.
#[derive(Clone)]
pub(in crate::manager) struct SessionSink {
    session_id: Arc<str>,
    metrics_bridge: UsageMetricsBridge,
    shared_role: bool,
}

impl SessionSink {
    pub(super) fn new(session_id: &str, metrics_bridge: UsageMetricsBridge) -> Self {
        Self {
            session_id: Arc::from(session_id),
            metrics_bridge,
            shared_role: false,
        }
    }

    pub(super) fn for_session(&self, session_id: &str) -> Self {
        Self::new(session_id, self.metrics_bridge.clone())
    }

    pub(super) fn for_role(mut self) -> Self {
        self.shared_role = true;
        self
    }

    pub(super) fn observation(self, route: Model, rewritten: bool) -> TerminalObservation {
        TerminalObservation::new(move |body| self.stage(&route, body, rewritten))
    }

    fn stage(&self, route: &Model, body: &AuditBody, rewritten: bool) -> Option<Publication> {
        let request_id = body.call_id.clone()?;
        let terminal = Terminal {
            outcome: body.outcome?.into(),
            status_code: body.response_status,
            latency_ms: body.elapsed_ms,
            ttft_ms: body.first_token_ms,
            usage: None,
        };
        let ts_ms = body
            .response_completed_at_ms
            .or_else(|| {
                body.started_at_unix_ms
                    .zip(body.elapsed_ms)
                    .and_then(|(start, elapsed)| start.checked_add(elapsed))
            })
            .unwrap_or_else(super::now);
        // These are the exact coordinates used by UsageAuditor. Never pass
        // provider bodies, counters or private configuration to the bridge.
        let coordinates = serde_json::to_vec(&(
            body.subagent.as_deref(),
            body.epoch,
            body.turn_id,
            body.round,
            body.call_id.as_deref(),
            body.started_at_unix_ms,
        ))
        .expect("serializing a tuple of scalar audit coordinates cannot fail");
        let origin = format!("{:x}", Sha256::digest(&coordinates));
        let route = route.clone();
        // Shared role clients may execute for a child. The canonical local
        // ledger knows the actual session when it consumes this observation.
        let fixed = (!self.shared_role).then_some(self.session_id.as_ref());
        Some(self.metrics_bridge.stage(fixed, origin, move |session_id| {
            let mut row = event(
                Source::Session,
                session_id,
                None,
                &request_id,
                &route,
                &terminal,
                None,
            )?;
            row.ts_ms = ts_ms;
            // A rewritten request may have changed the model and its rate.
            if rewritten {
                row.model = None;
            }
            serde_json::to_vec(&DimensionMetrics::from(&row))
                .map_err(|_| tracing::warn!("Dashboard usage dimensions could not be encoded"))
                .ok()
        }))
    }

    pub(super) fn wrap<'a>(
        &'a self,
        inner: &'a dyn Auditor,
        route: &'a Model,
    ) -> SessionAuditor<'a> {
        SessionAuditor {
            sink: self,
            inner,
            route,
            model_rewritten: AtomicBool::new(false),
        }
    }
}

pub(super) struct SessionAuditor<'a> {
    sink: &'a SessionSink,
    inner: &'a dyn Auditor,
    route: &'a Model,
    model_rewritten: AtomicBool,
}
impl Auditor for SessionAuditor<'_> {
    fn is_enabled(&self) -> bool {
        true
    }
    fn publish(&self, moment: Moment, body: AuditBody) {
        if !self.inner.is_enabled() {
            return;
        }
        if moment != Moment::RoundCompleted || body.call_id.is_none() || body.outcome.is_none() {
            self.inner.publish(moment, body);
            return;
        }
        let rewritten = self.model_rewritten.swap(false, Ordering::AcqRel);
        if self.sink.shared_role
            || body.subagent.as_deref() == Some(microcrab_auditor::CONTROL_PLANE_SUBAGENT)
        {
            // A generated Decision can defer forwarding until response decoding.
            self.sink
                .clone()
                .observation(self.route.clone(), rewritten)
                .publish(body, |body| self.inner.publish(moment, body));
            return;
        }
        let _publication = self.sink.stage(self.route, &body, rewritten);
        self.inner.publish(moment, body);
    }
    fn intervene<'a>(
        &'a self,
        moment: Moment,
        context: HookContext<'a>,
    ) -> BoxFuture<'a, Result<Injection, AuditorError>> {
        Box::pin(async move {
            let injection = self.inner.intervene(moment, context).await?;
            if moment == Moment::RequestPrepared {
                self.model_rewritten
                    .store(injection.request_body.is_some(), Ordering::Release);
            }
            Ok(injection)
        })
    }
    fn flush(&self) -> BoxFuture<'_, Result<(), AuditorError>> {
        self.inner.flush()
    }
    fn observes_lifecycle(&self) -> bool {
        self.inner.observes_lifecycle()
    }
    fn publish_lifecycle(&self, span: microcrab_auditor::LifecycleSpan) {
        if self.inner.observes_lifecycle() {
            self.inner.publish_lifecycle(span);
        }
    }
}
