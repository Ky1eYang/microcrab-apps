//! History inspection never assembles an agent or touches a remote workspace.
use super::{Manager, hub::Hub, safe, view};
use crate::config::Storage;
use microcrab_protocol::application::WireError;
use microcrab_session::{Error, Journal};
use microcrab_storage::{CreatorJournal, SessionRecord};
use serde_json::{Value, json};
use std::sync::Arc;

/// Projection budget: at most this many dormant sessions, and only heads whose
/// checkpoint file is at most `DORMANT_NODE_BYTES`, stay resident.
const DORMANT_VIEWS: usize = 8;
const DORMANT_NODE_BYTES: u64 = 16 * 1024 * 1024;

/// The journal-derived part of a dormant view at one published manifest.
/// Every field is a pure function of the manifest bytes and the immutable,
/// content-addressed checkpoint nodes they name, so a byte-equal manifest proves
/// an entry current without opening (restoring, hashing and projecting) the
/// journal again. Undo/redo availability also depends only on those nodes and
/// the manifest's redo stack; it is filled lazily.
#[derive(Default)]
pub(super) struct Dormant {
    session_id: String,
    manifest: Option<(Vec<u8>, Option<Vec<u8>>)>,
    recover: Option<microcrab_session::Recover>,
    history: Option<microcrab_storage::JournalCursor>,
    travel_failure: Option<microcrab_session::runtime::journal::TravelFailureRecord>,
    model_selection: Option<microcrab_storage::ModelSelection>,
    request_head: Option<String>,
    measurement: Option<microcrab_session::context::ContextMeasurement>,
    messages: Vec<Value>,
    historical_heads: Vec<(u64, Option<String>)>,
    page_error: Option<Value>,
    history_available: std::sync::OnceLock<microcrab_storage::history::HistoryAvailable>,
}
/// History page identity for a non-active Session, based on the published head.
pub(super) fn detached_lineage(
    instance: &impl std::fmt::Display,
    history: Option<&microcrab_storage::JournalCursor>,
) -> String {
    format!(
        "detached:{}:{}",
        instance,
        history.map_or("empty", |cursor| cursor.checkpoint_id.as_str())
    )
}

impl Dormant {
    fn lineage(&self, instance: &impl std::fmt::Display) -> String {
        detached_lineage(instance, self.history.as_ref())
    }
    fn display(&self) -> view::DisplayMessages {
        view::DisplayMessages {
            messages: self.messages.clone(),
            historical_heads: self.historical_heads.clone(),
            legacy_completions: Default::default(),
            projection_error: self.page_error.clone(),
        }
    }
}

impl Manager {
    #[cfg(test)]
    pub(super) async fn inspect_messages(
        &self,
        record: &SessionRecord,
    ) -> Result<Vec<Value>, WireError> {
        let _journal_open = self.journal_open_gate(&record.id).lock_owned().await;
        Ok(self.inspect_message_source(record).await?.0.messages)
    }
    pub(super) async fn inspect_message_page(
        &self,
        record: &SessionRecord,
        params: &super::commands::Messages,
    ) -> Result<Value, WireError> {
        let journal_open = self.journal_open_gate(&record.id).lock_owned().await;
        let slot = self
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&record.id)
            .cloned();
        if let Some(slot) = slot {
            let active = slot.active.lock().await.clone();
            if let Some(managed) = active {
                // The expensive projection has its own lineage/Context witness.
                // Do not hold the activation gate or Slot::active during its IO.
                drop(journal_open);
                let page = view::live_message_page(&managed, &record.id, params).await?;
                let current = self
                    .registry
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .get(&record.id)
                    .cloned();
                if current.is_none_or(|current| !Arc::ptr_eq(&slot, &current))
                    || slot
                        .active
                        .lock()
                        .await
                        .as_ref()
                        .is_none_or(|current| !Arc::ptr_eq(&managed, current))
                {
                    return Err(WireError::new(
                        "stale_history",
                        "The Session runtime changed while reading history",
                    ));
                }
                return Ok(page);
            }
        }
        drop(journal_open);
        let (display, lineage, epoch, head) = self.dormant_message_source(record, false).await?;
        let items = display.messages;
        let mut page = view::message_page(
            items.clone(),
            &lineage,
            epoch,
            params.before_cursor,
            params.limit.unwrap_or(64),
            params.lineage.as_deref(),
            params.before_message_id.as_deref(),
            params.after_message_id.as_deref(),
        )?;
        if let Some(page_items) = page["items"].as_array_mut() {
            super::statistics::Statistics::new(&self.config, &record.id)
                .scoped(&record.owner)
                .message_usage(
                    head.clone(),
                    &items,
                    page_items,
                    &display.legacy_completions,
                )
                .await;
        }
        super::statistics::Statistics::new(&self.config, &record.id)
            .scoped(&record.owner)
            .turn_usage(
                head,
                &display.historical_heads,
                &items,
                &mut page["history_view"],
            )
            .await;
        let active = self
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&record.id)
            .cloned();
        if let Some(slot) = active
            && slot.active.lock().await.is_some()
        {
            return Err(WireError::new(
                "stale_history",
                "The Session activated while reading history",
            ));
        }
        if record.pending_resolution.is_some() {
            let current = self.record(&record.owner, &record.id).await?;
            if current.pending_resolution != record.pending_resolution {
                return Err(WireError::new(
                    "stale_history",
                    "Session opened while reading history",
                ));
            }
        }
        let cursor = self
            .inspect_detached_cursor(&record.id)
            .await
            .map_err(safe)?;
        if lineage != detached_lineage(&self.instance, cursor.as_ref())
            || !self.project_visible(record).await
        {
            return Err(WireError::new(
                "stale_history",
                "The selected Session history changed while reading the page",
            ));
        }
        Ok(page)
    }
    pub(super) async fn inspect_message_source(
        &self,
        record: &SessionRecord,
    ) -> Result<(view::DisplayMessages, String, u64, Option<String>), WireError> {
        let slot = self
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&record.id)
            .cloned();
        let active = match slot {
            Some(slot) => slot.active.lock().await.clone(),
            None => None,
        };
        if let Some(managed) = active.as_ref() {
            let capture = view::coherent_messages(managed, &record.id)
                .await
                .map_err(safe)?;
            return Ok((
                capture.display,
                capture.journal.lineage,
                capture.epoch,
                capture.request_head,
            ));
        }
        self.dormant_message_source(record, true).await
    }

    async fn dormant_message_source(
        &self,
        record: &SessionRecord,
        annotate: bool,
    ) -> Result<(view::DisplayMessages, String, u64, Option<String>), WireError> {
        let dormant = self.dormant(record, false).await.map_err(safe)?;
        let lineage = dormant.lineage(&self.instance);
        let epoch = dormant
            .recover
            .as_ref()
            .map_or(0, |recover| recover.state.epoch_id);
        let mut display = dormant.display();
        if annotate {
            display.legacy_completions = self
                .annotate_detached_display(record, &mut display.messages)
                .await;
        }
        let request_head = dormant.request_head.clone();
        let bridge = self.client_tools(&record.id).await.map_err(safe)?;
        view::link_client_results(&bridge, &record.id, &mut display.messages).await;
        Ok((display, lineage, epoch, request_head))
    }
    async fn annotate_detached_display(
        &self,
        record: &SessionRecord,
        messages: &mut [Value],
    ) -> super::display::anchors::LegacyCompletions {
        if messages.is_empty() {
            return Default::default();
        }
        let source = super::display::source(
            &self.config,
            &record.owner,
            &record.id,
            &record.id,
            self.config.data_dir.join("sessions").join(&record.id),
        );
        match super::display::anchors::annotate_messages(source, messages).await {
            Ok(evidence) => evidence,
            Err(cause) => {
                tracing::debug!(error = %cause, "dormant canonical display identity unavailable");
                Default::default()
            }
        }
    }
    /// Published manifest and optional mutation-ledger bytes of a file journal;
    /// `None` (never cached) for SQLite storage, a missing journal, or a linked file.
    async fn dormant_manifest(&self, id: &str) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
        if !matches!(self.config.storage, Storage::File) {
            return None;
        }
        let journal = self
            .config
            .data_dir
            .join("sessions")
            .join(id)
            .join("journal");
        let path = journal.join("manifest.json");
        let metadata = tokio::fs::symlink_metadata(&path).await.ok()?;
        if !metadata.is_file() || metadata.len() > 64 * 1024 {
            return None;
        }
        let manifest = tokio::fs::read(path).await.ok()?;
        let ledger_witness = Self::mutation_ledger_witness(&journal).await?;
        Some((manifest, ledger_witness))
    }
    /// Build an O(1) cache-invalidation witness across mutation-ledger.json and
    /// mutation-ledger.wal using file metadata plus the WAL's trailing 64 bytes.
    async fn mutation_ledger_witness(journal: &std::path::Path) -> Option<Option<Vec<u8>>> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let mut witness = Vec::new();
        let mut any = false;
        for name in ["mutation-ledger.json", "mutation_ledger.wal"] {
            let file_path = journal.join(name);
            match tokio::fs::symlink_metadata(&file_path).await {
                Ok(meta) => {
                    if !meta.is_file() {
                        return None;
                    }
                    any = true;
                    witness.extend_from_slice(&meta.len().to_le_bytes());
                    let nanos = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map_or(0u128, |d| d.as_nanos());
                    witness.extend_from_slice(&nanos.to_le_bytes());
                    if name == "mutation-ledger.json" && meta.len() <= 64 * 1024 {
                        witness.extend_from_slice(&tokio::fs::read(&file_path).await.ok()?);
                    } else if let Ok(mut file) = tokio::fs::File::open(&file_path).await {
                        let tail_start = meta.len().saturating_sub(64);
                        if file
                            .seek(std::io::SeekFrom::Start(tail_start))
                            .await
                            .is_ok()
                        {
                            let mut tail = Vec::new();
                            let _ = file.read_to_end(&mut tail).await;
                            witness.extend_from_slice(&tail);
                        }
                    }
                    witness.push(0xff);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    witness.push(0x00);
                }
                Err(_) => return None,
            }
        }
        Some(any.then_some(witness))
    }
    /// Drop a session's resident projection (deletion, privacy).
    pub(super) fn forget_dormant(&self, id: &str) {
        self.dormant_views
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|entry| entry.session_id != id);
    }
    /// The dormant journal projection, from the manifest-keyed cache when the
    /// published manifest is byte-equal; otherwise one journal open computes it.
    /// With `history`, undo/redo availability is resolved too. Callers own
    /// journal-open admission and have already excluded an active runtime.
    pub(super) async fn dormant(
        &self,
        record: &SessionRecord,
        history: bool,
    ) -> Result<Arc<Dormant>, Error> {
        // A crash between the first Journal commit and directory publication
        // leaves a real head. Only synthesize an empty view when it is absent.
        if record.pending_resolution.is_some()
            && self.inspect_detached_cursor(&record.id).await?.is_none()
        {
            return Ok(Arc::new(Dormant {
                session_id: record.id.clone(),
                model_selection: record.model_selection.clone(),
                ..Default::default()
            }));
        }
        let manifest = self.dormant_manifest(&record.id).await;
        let cached = manifest.as_ref().and_then(|manifest| {
            let mut views = self
                .dormant_views
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let index = views.iter().position(|entry| {
                entry.session_id == record.id && entry.manifest.as_ref() == Some(manifest)
            })?;
            let entry = views.remove(index)?;
            views.push_front(entry.clone());
            Some(entry)
        });
        if let Some(entry) = cached.as_ref()
            && (!history || entry.history_available.get().is_some())
        {
            return Ok(entry.clone());
        }
        let (journal, recover) = self.inspect_journal(record).await?;
        // The opened journal holds its exclusive lock: these bytes name exactly
        // the head that was restored.
        let opened = self.dormant_manifest(&record.id).await;
        let entry = match cached {
            Some(entry) if opened.is_some() && entry.manifest == opened => entry,
            _ => {
                let history_cursor = journal.cursor().await;
                let travel_failure = journal.travel_failure().await?;
                let request_head = journal
                    .history_anchor()
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .request_head
                    .clone();
                // Measurement and display projection both walk the whole
                // Context; run measurement on a blocking worker meanwhile.
                let measuring = recover.as_ref().map(|recover| {
                    let context = recover.context.clone();
                    tokio::task::spawn_blocking(move || {
                        microcrab_session::context::Context::from_snapshot(context)
                            .and_then(|context| context.measure())
                    })
                });
                let display = match recover.as_ref() {
                    Some(recover) => {
                        view::display_messages(
                            &journal,
                            recover.context.compaction.as_ref(),
                            recover.context.items.clone(),
                            recover.state.epoch_id,
                            &record.id,
                        )
                        .await?
                    }
                    None => view::DisplayMessages::default(),
                };
                let measurement = match measuring {
                    Some(measuring) => Some(
                        measuring
                            .await
                            .map_err(|_| Error::protocol("context measurement worker failed"))??,
                    ),
                    None => None,
                };
                let resident = match (opened.as_ref(), history_cursor.as_ref()) {
                    (Some(_), Some(cursor)) => tokio::fs::metadata(
                        self.config
                            .data_dir
                            .join("sessions")
                            .join(&record.id)
                            .join("journal")
                            .join("nodes")
                            .join(format!("{}.json", cursor.checkpoint_id)),
                    )
                    .await
                    .is_ok_and(|metadata| metadata.len() <= DORMANT_NODE_BYTES),
                    (Some(_), None) => true,
                    _ => false,
                };
                Arc::new(Dormant {
                    session_id: record.id.clone(),
                    manifest: if resident { opened } else { None },
                    recover,
                    history: history_cursor,
                    travel_failure,
                    model_selection: journal.model_selection().await,
                    request_head,
                    measurement,
                    messages: display.messages,
                    historical_heads: display.historical_heads,
                    page_error: display.projection_error,
                    history_available: std::sync::OnceLock::new(),
                })
            }
        };
        if history && entry.history_available.get().is_none() {
            let available = journal.history_available().await;
            journal.close().await?;
            let _ = entry.history_available.set(available?);
        } else {
            journal.close().await?;
        }
        if entry.manifest.is_some() {
            let mut views = self
                .dormant_views
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            views.retain(|resident| resident.session_id != record.id);
            views.push_front(entry.clone());
            views.truncate(DORMANT_VIEWS);
        }
        Ok(entry)
    }
    /// After a session goes dormant, project it in the background so the next
    /// attach answers from the cache; availability follows the lazy probe.
    pub(super) fn warm_dormant(&self, record: SessionRecord) {
        let Some(manager) = self.self_ref.upgrade() else {
            return;
        };
        let _ = self.track(async move {
            let _journal_open = manager.journal_open_gate(&record.id).lock_owned().await;
            let slot = manager
                .registry
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(&record.id)
                .cloned();
            if let Some(slot) = slot
                && slot.active.lock().await.is_some()
            {
                return;
            }
            if let Err(error) = manager.dormant(&record, false).await {
                tracing::debug!(reason=%microcrab_protocol::diagnostic::describe(&error,2048), "dormant projection warm-up failed");
            }
        });
    }
    /// Test-only owner-scoped full inspection (the retired `session.get`).
    #[cfg(test)]
    pub(crate) async fn inspect_owned(&self, owner: &str, id: &str) -> Result<Value, WireError> {
        let record = self.record(owner, id).await?;
        self.inspect(&record).await
    }
    pub(super) async fn inspect(&self, record: &SessionRecord) -> Result<Value, WireError> {
        let _journal_open = self.journal_open_gate(&record.id).lock_owned().await;
        self.inspect_locked(record).await
    }
    /// A failed first resolution can change retry eligibility or consume the
    /// revision without publishing a runtime to refresh existing subscribers.
    pub(super) async fn publish_pending_failure(&self, record: &SessionRecord) {
        let _gate = self.journal_open_gate(&record.id).lock_owned().await;
        let hub = self
            .read_hubs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&record.id)
            .and_then(std::sync::Weak::upgrade);
        let Some(hub) = hub else {
            return;
        };
        match self.inspect_view(record, true).await {
            Ok(snapshot) => {
                hub.replace(snapshot);
            }
            Err(error) => {
                tracing::warn!(code = %error.code, "Unable to publish pending Agent failure")
            }
        }
    }
    /// Caller owns journal-open admission through inspection and any read-Hub
    /// publication. A subscription must not recursively acquire the same gate.
    async fn inspect_locked(&self, record: &SessionRecord) -> Result<Value, WireError> {
        self.inspect_view(record, false).await
    }
    /// With `lazy_history`, a dormant view reports `history_available: null`;
    /// the attach path probes navigation metadata after the
    /// subscription is already answered.
    async fn inspect_view(
        &self,
        record: &SessionRecord,
        lazy_history: bool,
    ) -> Result<Value, WireError> {
        // Archive owns journal-open admission through cleanup and publication.
        // A read may have captured its record before waiting for that owner;
        // reload only after the fence so reconciliation observes the settled fact.
        let current = self.record(&record.owner, &record.id).await?;
        let record = &current;
        let slot = self
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&record.id)
            .cloned();
        // Release Slot.active before the O(history) refresh; the journal gate
        // still excludes activation, archive and deletion for this session.
        let active = match slot {
            Some(slot) => slot.active.lock().await.clone(),
            None => None,
        };
        {
            if let Some(managed) = active.as_ref() {
                let mut snapshot = self.refresh(managed).await.map_err(safe)?;
                snapshot["host_connected"] =
                    json!(self.embedded || self.record_host(record).await.is_ok());
                return Ok(snapshot);
            }
        }
        // Journal projection, pins, client tools, operation receipts and display
        // metadata are independent reads; answer from whichever is slowest.
        let display_source = super::display::source(
            &self.config,
            &record.owner,
            &record.id,
            &record.id,
            self.config.data_dir.join("sessions").join(&record.id),
        );
        let (dormant, pin, conversation_pin, bridge, operations, display_revision) = tokio::try_join!(
            async { Ok::<_, WireError>(self.dormant(record, !lazy_history).await) },
            async { self.pins.session(&record.id).await.map_err(safe) },
            async {
                self.pins
                    .conversation_session(&record.id)
                    .await
                    .map_err(safe)
            },
            async { self.client_tools(&record.id).await.map_err(safe) },
            async {
                self.directory
                    .list_operations(&record.owner, &record.id)
                    .await
                    .map_err(safe)
            },
            async {
                tokio::task::spawn_blocking(move || display_source.revision())
                    .await
                    .map_err(|_| {
                        WireError::new("display_unavailable", "Display metadata worker failed")
                    })
            },
        )?;
        let dormant = match dormant {
            Ok(dormant) => dormant,
            Err(error) if lazy_history => {
                let diagnostic = view::history_diagnostic(error, "recovery");
                let status = if diagnostic["code"] == "history_format_unsupported" {
                    "closed"
                } else {
                    "faulted"
                };
                let mut session = view::session(self, record, &self.config.provider.model, status);
                view::project_pending_resolution(self, record, &mut session).await?;
                session["accepts_user_input"] = json!(false);
                let lineage = format!("unavailable:{}:{}", self.instance, record.id);
                return Ok(view::complete_snapshot(json!({
                    "session":session,
                    "history":null,
                    "history_available":null,
                    "travel_failure":null,
                    "history_recovery_error":diagnostic,
                    "history_view":{"lineage":lineage,"epoch":0,"message_count":0,
                        "start_cursor":0,"end_cursor":0,"turns":[]},
                    "messages":[],
                    "messages_truncated":false,
                    "executions":null,
                    "executions_omitted":true,
                    "permission":{"config":record.permissions,"revision":0},
                    "operations":[],
                    "inbox":{"items":[],"active":false,"paused":false},
                })));
            }
            Err(error) => return Err(safe(error)),
        };
        let mut operations = operations;
        let recover = dormant.recover.as_ref();
        let history = dormant.history.clone();
        let history_available = dormant
            .history_available
            .get()
            .map_or(Value::Null, |available| json!(available));
        let request_head = dormant.request_head.clone();
        let marker = recover.and_then(|recover| recover.context.compaction.clone());
        let measurement = dormant.measurement.as_ref();
        let display = dormant.display();
        let mut messages = display.messages;
        let legacy_completions = if lazy_history {
            Default::default()
        } else {
            self.annotate_detached_display(record, &mut messages).await
        };
        let mut session = view::session(
            self,
            record,
            &self.config.provider.model,
            if record.archived { "closed" } else { "idle" },
        );
        session["mode"] = if record.pending_resolution.is_some() {
            json!(record.mode)
        } else {
            json!(recover.and_then(|recover| recover.state.selected_mode.as_deref()))
        };
        view::communication_identity(
            &mut session,
            recover
                .and_then(|recover| recover.state.communication.as_ref())
                .map(|communication| &communication.identity),
        );
        if let Some(kind) = recover.and_then(|recover| recover.state.session_kind.as_ref()) {
            session["kind"] = json!(kind);
        }
        session["component"] = if self.embedded && record.pending_resolution.is_some() {
            json!(
                self.pins
                    .component(&record.id)
                    .await
                    .map_err(safe)?
                    .and_then(|pin| pin.component_digest)
            )
        } else {
            json!(
                pin.and_then(|pin| pin.component_digest)
                    .or_else(|| conversation_pin.and_then(|pin| pin.component_digest))
            )
        };
        let executions: Vec<_> = recover
            .as_ref()
            .map(|recover| {
                recover
                    .state
                    .executions
                    .iter()
                    .map(|row| {
                        let mut row = row.metadata();
                        if row.status.is_pending() {
                            row.status =
                                microcrab_session::runtime::execution::ExecutionStatus::Interrupted;
                        }
                        row
                    })
                    .collect()
            })
            .unwrap_or_default();
        view::link_client_results(&bridge, &record.id, &mut messages).await;
        let selected_invocation_ids = view::selected_client_invocations(&messages);
        let compactions = view::compactions(marker.as_ref(), &messages);
        let statistics = if !lazy_history && let Some(measurement) = measurement {
            super::statistics::Statistics::with_metadata(
                &self.config,
                &record.id,
                self.model_metadata.clone(),
            )
            .scoped(&record.owner)
            .detached(
                record,
                measurement,
                request_head.clone(),
                &operations,
                dormant.model_selection.as_ref(),
            )
            .await
            .map_err(safe)?
        } else {
            Value::Null
        };
        view::retain_context_failures(&mut operations, &messages);
        let superseded_failure_operation_ids =
            view::retry_supersession(&mut operations, &messages).map_err(safe)?;
        let retry_operation = if !record.archived
            && let Some(recover) = recover.as_ref()
            && recover
                .continuation
                .as_ref()
                .is_some_and(|continuation| continuation.request_prepared)
        {
            view::retry_operation_id(
                &operations,
                &view::retry_witness(&recover.context, &recover.state).map_err(safe)?,
            )
        } else {
            None
        };
        session["retry_ready"] = json!(retry_operation.is_some());
        session["auto_compaction_retry_available"] = json!(
            record
                .auto_compaction
                .as_ref()
                .unwrap_or(&self.config.auto_compaction)
                .enabled
                && recover
                    .as_ref()
                    .is_some_and(|recover| recover.context.auto_compaction_retry
                        && !recover
                            .continuation
                            .as_ref()
                            .is_some_and(|continuation| continuation.request_prepared))
        );
        session["retry_operation_id"] = json!(retry_operation);
        let agent_init = recover
            .as_ref()
            .map(|recover| recover.state.agent_init.clone())
            .unwrap_or_default();
        let agent_initialization_pending = recover
            .as_ref()
            .is_some_and(|recover| recover.state.agent_initialization_pending);
        let rebuild = super::assembly::resolution::interrupted(self, record).await?;
        let first_start = !rebuild
            && (record.pending_resolution.is_some()
                || recover
                    .as_ref()
                    .is_some_and(|point| point.state.unstarted_agent_fork()));
        session["agent_initialization_deferred"] = json!(first_start);
        session["agent_init_pending"] = json!(first_start);
        session["agent_init_retry_required"] = json!(
            rebuild
                || (!first_start
                    && recover.as_ref().is_some_and(|point| {
                        point.state.agent_startup()
                            != microcrab_session::state::AgentStartup::Published
                    }))
        );
        if rebuild {
            session["accepts_user_input"] = json!(false);
        }
        let mut page = view::page(messages.clone(), None, 64);
        if let Some(items) = page["items"].as_array_mut() {
            super::statistics::Statistics::new(&self.config, &record.id)
                .scoped(&record.owner)
                .message_usage(request_head.clone(), &messages, items, &legacy_completions)
                .await;
        }
        let lineage = dormant.lineage(&self.instance);
        let epoch = recover.map_or(0, |recover| recover.state.epoch_id);
        let mut history_view = view::history_view(&messages, &page, &lineage, epoch, None);
        super::statistics::Statistics::new(&self.config, &record.id)
            .scoped(&record.owner)
            .turn_usage(
                request_head,
                &display.historical_heads,
                &messages,
                &mut history_view,
            )
            .await;
        let (operations, truncated) = view::operation_page(operations, retry_operation.as_deref());
        let operations = view::project_operation_results(
            operations,
            &superseded_failure_operation_ids,
            retry_operation.as_deref(),
        );
        let mut client_tools = serde_json::to_value(bridge.snapshot().await)
            .map_err(|_| safe(Error::protocol("client tool snapshot serialization failed")))?;
        client_tools["selected_invocation_ids"] = json!(selected_invocation_ids);
        let display = display_revision
            .map(|revision| match revision {
                Some(high) => json!({"high_water":high,"coverage":"available"}),
                None => json!({"high_water":0,"coverage":"missing"}),
            })
            .unwrap_or_else(|_| json!({"high_water":0,"coverage":"unavailable"}));
        let mut state = dormant_current_state(recover, false).map_err(safe)?;
        state["agent_init"] = json!(agent_init);
        state["agent_initialization_pending"] = json!(agent_initialization_pending);
        Ok(view::complete_snapshot(
            json!({"history_page_error":dormant.page_error,"display":display,"inbox":{"items":[],"active":false,"paused":false},"statistics":statistics,"compactions":compactions,"history_available":history_available,"travel_failure":dormant.travel_failure,"client_tools":client_tools,"slash_catalog":[],"session":session,"messages":page["items"],"messages_truncated":page["truncated"],"next_cursor":page["next_cursor"],"history_view":history_view,"history":history,"operations":operations,"superseded_failure_operation_ids":superseded_failure_operation_ids,"operations_truncated":truncated,"state":state,"executions":executions,"host_connected":false}),
        ))
    }
    pub(super) async fn inspect_detached_cursor(
        &self,
        id: &str,
    ) -> Result<Option<microcrab_storage::JournalCursor>, Error> {
        let cursor = match self.config.storage {
            Storage::File => {
                #[cfg(feature = "storage-file")]
                {
                    let directory = self.config.data_dir.join("sessions").join(id);
                    if !tokio::fs::try_exists(&directory).await? {
                        return Ok(None);
                    }
                    microcrab_storage::history::FileJournal::inspect_cursor(directory).await?
                }
                #[cfg(not(feature = "storage-file"))]
                return Err(Error::config("File storage is not compiled"));
            }
            Storage::Sqlite => {
                #[cfg(feature = "storage-sqlite")]
                {
                    microcrab_storage::history::SqliteJournal::inspect_cursor(
                        self.config.data_dir.join("storage.sqlite"),
                        id.to_owned(),
                    )
                    .await?
                }
                #[cfg(not(feature = "storage-sqlite"))]
                return Err(Error::config("SQLite storage is not compiled"));
            }
        };
        if cursor
            .as_ref()
            .is_some_and(|cursor| cursor.session_id != id)
        {
            return Err(Error::protocol("Journal cursor belongs to another Session"));
        }
        Ok(cursor)
    }

    /// Owner inspection never admits a Guest or manufactures a live edit witness.
    pub(super) async fn inspect_state(
        &self,
        owner: &str,
        id: &str,
        method: &str,
    ) -> Result<Value, WireError> {
        use super::commands::{STATE_GET, STATE_METADATA};
        let _gate = self.journal_open_gate(id).lock_owned().await;
        let record = self.visible_record(owner, id).await?;
        if let Some(managed) = super::settings::active(self, &record.id).await
            && managed.session.agent_initialization_complete()
            && !managed
                .flags
                .suspended
                .load(std::sync::atomic::Ordering::Acquire)
            && !managed
                .flags
                .closing
                .load(std::sync::atomic::Ordering::Acquire)
            && !managed
                .flags
                .faulted
                .load(std::sync::atomic::Ordering::Acquire)
        {
            let state = managed.session.state_handle();
            return match method {
                STATE_GET => state.view_all().map_err(safe),
                STATE_METADATA => state.variable_metadata().map_err(safe),
                _ => Ok(json!(state.inspection().map_err(safe)?)),
            };
        }
        let point = self
            .inspect_detached_head(&record.id)
            .await
            .map_err(safe)?
            .ok_or_else(|| {
                WireError::new("history_unavailable", "No saved Session State is available")
            })?;
        if point.cursor.session_id != record.id || point.checkpoint.session_id != record.id {
            return Err(WireError::new(
                "storage_unavailable",
                "Saved State belongs to another Session",
            ));
        }
        let recover = &point.checkpoint.recover;
        let metadata = recover.state.inspection_metadata().map_err(safe)?;
        if method == STATE_METADATA {
            return Ok(metadata);
        }
        let mut values = dormant_current_state(Some(recover), true).map_err(safe)?;
        values["agent_init"] = json!(recover.state.agent_init);
        values["agent_initialization_pending"] = json!(recover.state.agent_initialization_pending);
        if method == STATE_GET {
            return Ok(values);
        }
        let mut descriptors = serde_json::Map::new();
        for name in values
            .as_object()
            .expect("State projection is an object")
            .keys()
        {
            let custom = metadata.get(name).is_some()
                && !matches!(name.as_str(), "agent_init" | "agent_initialization_pending");
            descriptors.insert(
                name.clone(),
                json!({
                    "kind": if custom { "custom" } else { "framework" },
                    "editable": false, "owner_editable": false, "deletable": false,
                    "reason": "Saved Session State is read-only",
                }),
            );
        }
        Ok(
            json!({"values":values, "metadata":metadata, "descriptors":descriptors,
            "witness":{"checkpoint_id":point.cursor.checkpoint_id}}),
        )
    }

    /// Inspect a selected head without opening or creating a journal. Callers
    /// hold journal-open admission and verify the checkpoint's Session identity.
    pub(super) async fn inspect_detached_head(
        &self,
        id: &str,
    ) -> Result<Option<microcrab_storage::history::RestorePoint>, Error> {
        match self.config.storage {
            Storage::File => {
                #[cfg(feature = "storage-file")]
                {
                    let directory = self.config.data_dir.join("sessions").join(id);
                    // Owner records without a journal directory are valid and
                    // don't authorize constructing one on a history read.
                    if !tokio::fs::try_exists(&directory).await? {
                        return Ok(None);
                    }
                    microcrab_storage::history::FileJournal::inspect_head(directory).await
                }
                #[cfg(not(feature = "storage-file"))]
                Err(Error::config("File storage is not compiled"))
            }
            Storage::Sqlite => {
                #[cfg(feature = "storage-sqlite")]
                {
                    microcrab_storage::history::SqliteJournal::inspect_head(
                        self.config.data_dir.join("storage.sqlite"),
                        id.to_owned(),
                    )
                    .await
                }
                #[cfg(not(feature = "storage-sqlite"))]
                Err(Error::config("SQLite storage is not compiled"))
            }
        }
    }

    pub(super) async fn inspect_last_travel(
        &self,
        id: &str,
    ) -> Result<Option<microcrab_storage::history::TravelCommit>, Error> {
        match self.config.storage {
            Storage::File => {
                #[cfg(feature = "storage-file")]
                {
                    let directory = self.config.data_dir.join("sessions").join(id);
                    microcrab_storage::history::FileJournal::inspect_last_travel(
                        directory,
                        id.to_owned(),
                    )
                    .await
                }
                #[cfg(not(feature = "storage-file"))]
                Err(Error::config("File storage is not compiled"))
            }
            Storage::Sqlite => {
                #[cfg(feature = "storage-sqlite")]
                {
                    microcrab_storage::history::SqliteJournal::inspect_last_travel(
                        self.config.data_dir.join("storage.sqlite"),
                        id.to_owned(),
                    )
                    .await
                }
                #[cfg(not(feature = "storage-sqlite"))]
                Err(Error::config("SQLite storage is not compiled"))
            }
        }
    }

    /// Both callers retain journal-open admission until the returned Journal is
    /// closed. This helper must not be used by unguarded transport handlers.
    pub(super) async fn inspect_journal(
        &self,
        record: &SessionRecord,
    ) -> Result<(CreatorJournal, Option<microcrab_session::Recover>), Error> {
        match self.config.storage {
            Storage::File => {
                #[cfg(feature = "storage-file")]
                {
                    let directory = self.config.data_dir.join("sessions").join(&record.id);
                    CreatorJournal::open_with_options(
                        directory
                            .to_str()
                            .ok_or_else(|| Error::config("storage path is not UTF8"))?,
                        record.id.clone(),
                        true,
                        true,
                        microcrab_storage::history::JournalOptions {
                            max_frame_bytes: self.config.max_frame_bytes,
                        },
                    )
                    .await
                }
                #[cfg(not(feature = "storage-file"))]
                {
                    Err(Error::config("File storage is not compiled"))
                }
            }
            Storage::Sqlite => {
                #[cfg(feature = "storage-sqlite")]
                {
                    CreatorJournal::open_sqlite_with_options(
                        self.config.data_dir.join("storage.sqlite"),
                        record.id.clone(),
                        true,
                        microcrab_storage::history::JournalOptions {
                            max_frame_bytes: self.config.max_frame_bytes,
                        },
                    )
                    .await
                }
                #[cfg(not(feature = "storage-sqlite"))]
                {
                    Err(Error::config("SQLite storage is not compiled"))
                }
            }
        }
    }
    #[cfg(test)]
    pub(super) async fn inspect_subscription(
        &self,
        record: &SessionRecord,
    ) -> Result<super::Subscription, WireError> {
        self.inspect_subscription_with_lineage(record, None).await
    }

    pub(super) async fn inspect_subscription_with_lineage(
        &self,
        record: &SessionRecord,
        lineage: Option<&str>,
    ) -> Result<super::Subscription, WireError> {
        let started = std::time::Instant::now();
        let _journal_open = self.journal_open_gate(&record.id).lock_owned().await;
        let gate_wait_ms = started.elapsed().as_millis() as u64;
        // Authorization and record availability can change while waiting for the gate.
        let current = self
            .directory
            .get(&record.owner, &record.id)
            .await
            .map_err(safe)?
            .ok_or_else(super::unavailable)?;
        if !self.project_visible(&current).await {
            return Err(super::unavailable());
        }
        let record = &current;
        let slot = self
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&record.id)
            .cloned();
        let active = match slot {
            Some(slot) => slot.active.lock().await.clone(),
            None => None,
        };
        if let Some(managed) = active.as_ref() {
            if let Some(lineage) = lineage {
                let before = managed.journal.display_witness().await;
                let subscription = managed.hub.subscribe();
                let committed = managed.journal.display_witness().await;
                if before.lineage == committed.lineage
                    && lineage == committed.lineage
                    && subscription.snapshot["history_view"]["lineage"].as_str() == Some(lineage)
                {
                    tracing::info!(
                        event = "ws.attach.phase",
                        path = "published_resume",
                        gate_wait_ms,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "Prepared Session subscription"
                    );
                    return Ok(subscription);
                }
            }
            // First attachment and genuine lineage changes preserve the already
            // admitted input guarantee; only verified same-lineage resumes use
            // the published barrier directly. The existing transition publisher
            // is the sole background refresh owner and supplies later increments.
            let refresh_started = std::time::Instant::now();
            let refresh = view::refresh_for_attach(
                self.directory.as_ref(),
                managed,
                &self.config.provider.model,
            )
            .await;
            tracing::info!(
                event = "ws.attach.phase",
                path = "initial_refresh",
                gate_wait_ms,
                refresh_ms = refresh_started.elapsed().as_millis() as u64,
                ok = refresh.is_ok(),
                "Prepared Session subscription"
            );
            refresh.map_err(super::safe)?;
            let subscription = managed.hub.subscribe();
            let history_pending = subscription.snapshot["history_available"].is_null();
            if let Some(manager) = self.self_ref.upgrade() {
                let managed = managed.clone();
                let expected = subscription.snapshot["history"].clone();
                let lineage = view_lineage(&subscription.snapshot);
                let _ = self.track(async move {
                    let before = managed.journal.display_witness().await;
                    if lineage.as_deref() != Some(before.lineage.as_str())
                        || serde_json::to_value(&before.cursor).ok().as_ref() != Some(&expected)
                    {
                        return;
                    }
                    if history_pending {
                        let result = managed.journal.history_available().await;
                        let travel_failure = managed.journal.travel_failure().await;
                        if managed.journal.display_witness().await == before {
                            managed.hub.patch_history(
                                &expected,
                                lineage.as_deref(),
                                view::history_fields(result, travel_failure),
                            );
                        }
                    }
                    if let Err(error) = manager.refresh(&managed).await {
                        tracing::debug!(reason = %error.diagnostic_reason(), "deferred active Session projection unavailable");
                    }
                });
            }
            return Ok(subscription);
        }
        let snapshot = self.inspect_view(record, true).await?;
        let deferred = snapshot["history_recovery_error"].is_null()
            && (snapshot["history_available"].is_null() || snapshot["statistics"].is_null());
        let (hub, subscription) = {
            let mut hubs = self
                .read_hubs
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            // The registry never owns conversation bytes. Serialize pruning,
            // reuse and lease creation so a last disconnect cannot retire another
            // subscriber's Hub or admit more concurrent owners than the cap.
            let mut owners = Vec::new();
            hubs.retain(|_, hub| match hub.upgrade() {
                Some(hub) => {
                    owners.push(hub);
                    true
                }
                None => false,
            });
            let existing = hubs.get(&record.id).and_then(std::sync::Weak::upgrade);
            let _ = &self.config.max_active_sessions;
            let hub = existing.unwrap_or_else(|| Arc::new(Hub::new()));
            hubs.insert(record.id.clone(), Arc::downgrade(&hub));
            hub.replace(snapshot);
            let mut subscription = hub.subscribe();
            subscription._observation_owner = Some(hub.clone());
            (hub, subscription)
        };
        if deferred && let Some(manager) = self.self_ref.upgrade() {
            self.probe_history(
                manager,
                record.clone(),
                hub,
                subscription.snapshot["history"].clone(),
                view_lineage(&subscription.snapshot),
            );
        }
        Ok(subscription)
    }
    /// Undo/redo availability can traverse several headers, so a
    /// dormant attach answers first and publishes it as a `session.meta` patch.
    /// The probe re-enters journal-open admission, so it is ordered against
    /// activation, archive and deletion; a hub that is no longer the session's
    /// read hub (activated or retired meanwhile) is left untouched.
    fn probe_history(
        &self,
        manager: Arc<Manager>,
        record: SessionRecord,
        hub: Arc<Hub>,
        expected: Value,
        lineage: Option<String>,
    ) {
        let hub = Arc::downgrade(&hub);
        let _ = self.track(async move {
            let _journal_open = manager.journal_open_gate(&record.id).lock_owned().await;
            let current = manager
                .read_hubs
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(&record.id)
                .is_some_and(|current| current.ptr_eq(&hub) && current.strong_count() > 0);
            if !current {
                return;
            }
            let dormant = match manager.dormant(&record, true).await {
                Ok(dormant) => dormant,
                Err(error) => {
                    if let Some(hub) = hub.upgrade() {
                        hub.patch_history(
                            &expected,
                            lineage.as_deref(),
                            view::history_fields(Err(error), Ok(None)),
                        );
                    }
                    return;
                }
            };
            if lineage.as_deref() != Some(dormant.lineage(&manager.instance).as_str())
                || serde_json::to_value(&dormant.history).ok().as_ref() != Some(&expected)
            {
                return;
            }
            if let Some(available) = dormant.history_available.get().copied()
                && let Some(hub) = hub.upgrade()
            {
                hub.patch_history(
                    &expected,
                    lineage.as_deref(),
                    view::history_fields(Ok(available), Ok(dormant.travel_failure.clone())),
                );
            }
            drop(_journal_open);
            let Some(measurement) = dormant.measurement.as_ref() else { return; };
            let optional = async {
                let operations = manager.directory.list_operations(&record.owner, &record.id).await?;
                super::statistics::Statistics::with_metadata(
                    &manager.config, &record.id, manager.model_metadata.clone(),
                ).scoped(&record.owner).detached(
                    &record, measurement, dormant.request_head.clone(), &operations,
                    dormant.model_selection.as_ref(),
                ).await
            }.await;
            let mut fields = serde_json::Map::new();
            match optional {
                Ok(statistics) => { fields.insert("statistics".to_string(), statistics); }
                Err(error) => {
                    tracing::debug!(reason = %error.diagnostic_reason(), "deferred detached Session statistics unavailable");
                    fields.insert("statistics_error".to_string(), json!({"code":"history_statistics_unavailable","stage":"statistics"}));
                }
            }
            let still_current = manager.read_hubs.lock().unwrap_or_else(|error| error.into_inner())
                .get(&record.id)
                .is_some_and(|published| published.ptr_eq(&hub));
            if still_current && let Some(hub) = hub.upgrade() {
                hub.patch_history(&expected, lineage.as_deref(), fields);
            }
        });
    }
}

fn view_lineage(snapshot: &Value) -> Option<String> {
    super::publication::lineage(snapshot).map(str::to_owned)
}

/// A dormant Session has no live resource producer. Reuse execution recovery's
/// delivery semantics to distinguish retained buffered output from Final history;
/// this creates no Session, starts no effects and never calls reference/Host code.
fn dormant_current_state(
    recover: Option<&microcrab_session::Recover>,
    owner_inspection: bool,
) -> Result<Value, Error> {
    let Some(recover) = recover else {
        return Ok(json!({}));
    };
    let mut values = if owner_inspection {
        recover.state.variables.all_values()
    } else {
        recover.state.variables.as_value()
    };
    values
        .as_object_mut()
        .expect("Variables is an object")
        .retain(|key, _| {
            key != "references" && !microcrab_protocol::is_system_reserved_state_key(key)
        });
    let registry =
        microcrab_session::runtime::execution::ExecutionRegistry::new(recover.state.limits.clone());
    registry.restore(&recover.state.executions)?;
    let executions = registry.model_projection();
    if !executions.is_empty() {
        values["executions"] = json!(executions);
    }
    if let Some(mode) = &recover.state.selected_mode {
        values["mode"] = json!(mode);
    }
    values["session"] = json!({"epoch":recover.state.epoch_id,"turn":recover.state.turn_id,"round":recover.state.round_id});
    if let Some(kind) = &recover.state.session_kind {
        values["session"]["kind"] = json!(kind);
    }
    Ok(values)
}
