//! Pure two-phase Sans-I/O Server-domain state tables composed beside `RuntimeStateKernel`.
//!
//! Every `prepare_*` method takes `&self` and returns `PreparedCommit<T, AppWalDelta>` without
//! mutating memory. Durable backends persist `content_ops` and `deltas` before calling `apply`.

use super::AppWalDelta;
use crate::storage::domain::client_tools::{
    ClientCallRow, ClientCatalogRow, InteractionReceiptRow,
};
use crate::storage::domain::configuration::ConfigurationEntry;
use crate::storage::domain::dialogue_reply::DialogueReplyEntry;
use crate::storage::domain::directory::{DirectoryPayload, OperationEntry, SessionDescriptor};
use crate::storage::domain::execution::{ExecutionPinEntry, ExecutionPinKind};
use crate::storage::domain::library::{LibraryMountEntry, LibraryObjectEntry, MountTargetKind};
use crate::storage::domain::operations::{
    OperationPhase, OwnerOutcomePayload, OwnerReceipt, RequestBinding, TargetKind,
};
use crate::storage::domain::server_rows::{DashboardEventRow, RelayKeyRow};
use crate::storage::domain::teamwork::TeamworkEntry;
use crate::storage::orchestrator::dashboard::{
    decide_dashboard_row_insert, is_dashboard_event_expired, validate_and_dedup_dashboard_rows,
};
use crate::storage::orchestrator::envelopes::{check_replacement, session_id};
use crate::storage::orchestrator::quota::{
    check_library_create_quota, library_revision_number, project_library_cas_quota,
    project_library_delete_bytes,
};
use crate::storage::orchestrator::receipts::{
    OwnerMutation, decode_replayed_owner_receipt, prepare_teamwork_cleanup,
};
use microcrab_storage::ir::{
    ContentDomain, ContentOp, Digest32, OwnerScope, PreparedCommit, SessionScope, SessionStateKind,
    StoreError, StoreResult, WriteCounts, validate_id,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// Compact O(1) Server-domain delta record serialized in `File` WAL frames.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ServerDelta {
    PurgeSession {
        owner: String,
        sid: String,
    },
    OwnerBytes {
        owner: String,
        bytes: u64,
    },
    Session(SessionDescriptor),
    Operation(OperationEntry),
    OperationRemoved(String),
    Pin(ExecutionPinEntry),
    DialogueReply(DialogueReplyEntry),
    Configuration(ConfigurationEntry),
    Teamwork(TeamworkEntry),
    TeamworkRemoved(String),
    LibraryObject(LibraryObjectEntry),
    LibraryObjectRemoved(String),
    LibraryMountAdded(String),
    LibraryMountRemoved(String),
    DashboardSince(u64),
    DashboardEvent(DashboardEventRow),
    DashboardEventRemoved(String),
    RelayKey(RelayKeyRow),
    RelayKeyRemoved {
        owner: String,
        key_id: String,
        digest_hex: String,
    },
    ClientCatalog(ClientCatalogRow),
    ClientCall(ClientCallRow),
    InteractionReceipt(InteractionReceiptRow),
}

/// Pure Server-domain tables backed by JSON-serializable `String`-keyed `BTreeMap`s.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ServerStateKernel {
    pub owners: BTreeMap<String, u64>,
    pub sessions: BTreeMap<String, SessionDescriptor>,
    pub operations: BTreeMap<String, OperationEntry>,
    pub pins: BTreeMap<String, ExecutionPinEntry>,
    pub dialogue_replies: BTreeMap<String, DialogueReplyEntry>,
    pub configuration: BTreeMap<String, ConfigurationEntry>,
    pub teamworks: BTreeMap<String, TeamworkEntry>,
    pub library_objects: BTreeMap<String, LibraryObjectEntry>,
    pub library_mounts: HashSet<String>,
    #[serde(default)]
    pub dashboard_events: BTreeMap<String, DashboardEventRow>,
    #[serde(default)]
    pub relay_keys: BTreeMap<String, RelayKeyRow>,
    #[serde(default)]
    pub relay_key_digests: BTreeMap<String, String>,
    #[serde(default)]
    pub client_catalogs: BTreeMap<String, ClientCatalogRow>,
    #[serde(default)]
    pub client_calls: BTreeMap<String, ClientCallRow>,
    #[serde(default)]
    pub interaction_receipts: BTreeMap<String, InteractionReceiptRow>,
}

pub(super) fn push_directory_payload_ops(
    ops: &mut Vec<ContentOp>,
    domain: &ContentDomain,
    payload: &DirectoryPayload,
) {
    for segment in &payload.segments {
        ops.push(ContentOp::Put {
            domain: domain.clone(),
            bytes: segment.clone(),
        });
    }
    ops.push(ContentOp::Put {
        domain: domain.clone(),
        bytes: payload.manifest.clone(),
    });
}

fn bind_library_ops(
    entry: &mut LibraryObjectEntry,
    bytes: Option<&[u8]>,
    ops: &mut Vec<ContentOp>,
) -> StoreResult<()> {
    let domain = ContentDomain::OwnerLibrary {
        owner: entry.owner.clone(),
    };
    domain.validate()?;
    validate_id("library object", &entry.object_id)?;
    if let Some(raw) = bytes {
        entry.digest = Some(Digest32::of_bytes(raw));
        entry.logical_bytes = raw.len() as u64;
        ops.push(ContentOp::Put {
            domain,
            bytes: raw.to_vec(),
        });
    } else if let Some(digest) = entry.digest {
        ops.push(ContentOp::VerifyExisting {
            domain,
            digest,
            expected_len: entry.logical_bytes,
        });
    }
    Ok(())
}

impl ServerStateKernel {
    pub fn apply(&mut self, delta: ServerDelta) {
        match delta {
            ServerDelta::PurgeSession { owner, sid } => {
                let prefix = format!("{owner}\0{sid}\0");
                let mount = format!("{owner}\0session\0{sid}\0");
                if let Some(session) = self.sessions.get_mut(&sid) {
                    session.settings = None;
                    session.creator = None;
                    session.pending_op = None;
                    session.title.clear();
                    session.agent = None;
                    session.scope.project_id = None;
                    session.state = SessionStateKind::Retired;
                }
                for op in self.operations.values_mut().filter(|op| {
                    op.binding.owner == owner && op.binding.session_id.as_deref() == Some(&sid)
                }) {
                    op.result = None;
                    op.settled_commit = None;
                }
                self.pins.retain(|_, p| p.owner != owner || p.scope != sid);
                self.library_mounts.retain(|k| !k.starts_with(&mount));
                self.dialogue_replies.retain(|k, _| !k.starts_with(&prefix));
                self.client_catalogs.retain(|k, _| !k.starts_with(&prefix));
                self.client_calls.retain(|k, _| !k.starts_with(&prefix));
                self.interaction_receipts
                    .retain(|k, _| !k.starts_with(&prefix));
            }
            ServerDelta::OwnerBytes { owner, bytes } => {
                self.owners.insert(owner, bytes);
            }
            ServerDelta::Session(s) => {
                self.sessions.insert(s.scope.session_id.clone(), s);
            }
            ServerDelta::Operation(o) => {
                self.operations.insert(o.binding.op_id.clone(), o);
            }
            ServerDelta::OperationRemoved(op_id) => {
                self.operations.remove(&op_id);
            }
            ServerDelta::Pin(p) => {
                let k = format!("{}\0{:?}\0{}", p.owner, p.kind, p.binding);
                self.pins.insert(k, p);
            }
            ServerDelta::DialogueReply(r) => {
                let k = format!("{}\0{}\0{}", r.owner, r.session_id, r.reply_id);
                self.dialogue_replies.insert(k, r);
            }
            ServerDelta::Configuration(c) => {
                let k = format!("{}\0{}\0{}", c.owner, c.kind, c.target);
                self.configuration.insert(k, c);
            }
            ServerDelta::Teamwork(t) => {
                let k = format!("{}\0{}", t.owner, t.team_id);
                self.teamworks.insert(k, t);
            }
            ServerDelta::TeamworkRemoved(k) => {
                self.teamworks.remove(&k);
            }
            ServerDelta::LibraryObject(o) => {
                let k = format!("{}\0{}", o.owner, o.object_id);
                self.library_objects.insert(k, o);
            }
            ServerDelta::LibraryObjectRemoved(k) => {
                self.library_objects.remove(&k);
            }
            ServerDelta::LibraryMountAdded(k) => {
                self.library_mounts.insert(k);
            }
            ServerDelta::LibraryMountRemoved(k) => {
                self.library_mounts.remove(&k);
            }
            ServerDelta::DashboardSince(_) => {}
            ServerDelta::DashboardEvent(row) => {
                let k = format!("{}\0{}\0{}", row.owner, row.source, row.origin);
                self.dashboard_events.insert(k, row);
            }
            ServerDelta::DashboardEventRemoved(k) => {
                self.dashboard_events.remove(&k);
            }
            ServerDelta::RelayKey(row) => {
                let k = format!("{}\0{}", row.owner, row.key_id);
                let dh = row.digest.to_hex();
                self.relay_key_digests.insert(dh, k.clone());
                self.relay_keys.insert(k, row);
            }
            ServerDelta::RelayKeyRemoved {
                owner,
                key_id,
                digest_hex,
            } => {
                let k = format!("{owner}\0{key_id}");
                self.relay_keys.remove(&k);
                self.relay_key_digests.remove(&digest_hex);
            }
            ServerDelta::ClientCatalog(row) => {
                if row.configured {
                    for existing in self.client_catalogs.values_mut() {
                        if existing.owner == row.owner && existing.session_id == row.session_id {
                            existing.configured = false;
                        }
                    }
                }
                if row.staged {
                    for existing in self.client_catalogs.values_mut() {
                        if existing.owner == row.owner && existing.session_id == row.session_id {
                            existing.staged = false;
                        }
                    }
                }
                let k = format!(
                    "{}\0{}\0{}\0{}",
                    row.owner,
                    row.session_id,
                    row.epoch,
                    row.digest.to_hex()
                );
                self.client_catalogs.insert(k, row);
            }
            ServerDelta::ClientCall(row) => {
                let k = format!("{}\0{}\0{}", row.owner, row.session_id, row.invocation);
                self.client_calls.insert(k, row);
            }
            ServerDelta::InteractionReceipt(row) => {
                let k = format!(
                    "{}\0{}\0{}\0{}",
                    row.owner, row.session_id, row.kind, row.decision_id
                );
                self.interaction_receipts.insert(k, row);
            }
        }
    }

    pub fn check_live(
        &self,
        owner: &str,
        sid: &str,
        allow_creating: bool,
    ) -> StoreResult<&SessionDescriptor> {
        let Some(s) = self.sessions.get(sid) else {
            return Err(StoreError::NotFound(format!("session {sid} not found")));
        };
        if s.scope.owner != owner {
            return Err(StoreError::DeniedScope("owner mismatch".into()));
        }
        match s.state {
            SessionStateKind::Ready => Ok(s),
            SessionStateKind::Creating if allow_creating => Ok(s),
            SessionStateKind::Creating => Err(StoreError::Pending("session creating".into())),
            SessionStateKind::Retiring | SessionStateKind::Retired => Err(
                StoreError::SessionRetired("session retiring or retired".into()),
            ),
        }
    }

    // ---- Directory ----

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_admit_session(
        &self,
        scope: SessionScope,
        agent: Option<String>,
        title: String,
        settings_bytes: Option<Vec<u8>>,
        creator_bytes: Option<Vec<u8>>,
        binding: RequestBinding,
        now_ms: u64,
    ) -> StoreResult<PreparedCommit<(SessionDescriptor, OperationEntry), AppWalDelta>> {
        scope.validate()?;
        binding.validate()?;
        if binding.target_kind != TargetKind::Session
            || binding.session_id.as_deref() != Some(scope.session_id.as_str())
            || binding.owner != scope.owner
        {
            return Err(StoreError::InvalidInput(
                "admission binding does not match session scope".into(),
            ));
        }
        if let Some(existing) = self.operations.get(&binding.op_id) {
            if existing.binding != binding {
                return Err(StoreError::Conflict(
                    "operation id bound to different request".into(),
                ));
            }
            let sid = binding.session_id.as_deref().unwrap_or_default();
            let sess = self
                .sessions
                .get(sid)
                .cloned()
                .ok_or_else(|| StoreError::Corrupt("missing session for op".into()))?;
            return Ok(PreparedCommit::replayed((sess, existing.clone())));
        }
        if self.sessions.contains_key(&scope.session_id) {
            return Err(StoreError::Conflict("session already exists".into()));
        }
        let domain = ContentDomain::Session {
            owner: scope.owner.clone(),
            session_id: scope.session_id.clone(),
        };
        let mut content_ops = Vec::new();
        let settings = settings_bytes.map(|b| {
            let d = Digest32::of_bytes(&b);
            content_ops.push(ContentOp::Put {
                domain: domain.clone(),
                bytes: b,
            });
            d
        });
        let creator = creator_bytes.map(|b| {
            let d = Digest32::of_bytes(&b);
            content_ops.push(ContentOp::Put { domain, bytes: b });
            d
        });
        let mut deltas = Vec::with_capacity(3);
        let mut row_writes = WriteCounts {
            rows_inserted: 2,
            ..WriteCounts::zero()
        };
        if !self.owners.contains_key(&scope.owner) {
            deltas.push(AppWalDelta::Server(ServerDelta::OwnerBytes {
                owner: scope.owner.clone(),
                bytes: 0,
            }));
            row_writes.rows_inserted += 1;
        }
        let sess = SessionDescriptor {
            scope,
            agent,
            state: SessionStateKind::Creating,
            rev: 1,
            archived: false,
            title,
            pending_op: Some(binding.op_id.clone()),
            settings,
            creator,
            created_ms: now_ms,
            updated_ms: now_ms,
        };
        let op = OperationEntry {
            binding,
            phase: OperationPhase::Admitted,
            rev: 1,
            result: None,
            result_expired: false,
            error_code: None,
            settled_commit: None,
            owner_receipt: None,
            created_ms: now_ms,
            updated_ms: now_ms,
        };
        deltas.push(AppWalDelta::Server(ServerDelta::Session(sess.clone())));
        deltas.push(AppWalDelta::Server(ServerDelta::Operation(op.clone())));
        Ok(PreparedCommit {
            value: (sess, op),
            replayed: false,
            row_writes,
            content_ops,
            deltas,
        })
    }

    pub fn get_session(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<SessionDescriptor>> {
        match self.sessions.get(session_id) {
            Some(s) if s.scope.owner != owner.owner => Err(StoreError::DeniedScope(
                "cross-owner session read denied".into(),
            )),
            other => Ok(other.cloned()),
        }
    }

    pub fn list_sessions(&self, owner: &OwnerScope) -> Vec<SessionDescriptor> {
        self.sessions
            .values()
            .filter(|s| s.scope.owner == owner.owner)
            .cloned()
            .collect()
    }

    pub fn list_descendants(
        &self,
        owner: &OwnerScope,
        root_session: &str,
    ) -> Vec<SessionDescriptor> {
        self.sessions
            .values()
            .filter(|s| s.scope.owner == owner.owner && s.scope.root_session == root_session)
            .cloned()
            .collect()
    }

    pub fn get_operation(
        &self,
        owner: &OwnerScope,
        op_id: &str,
    ) -> StoreResult<Option<OperationEntry>> {
        match self.operations.get(op_id) {
            Some(o) if o.binding.owner != owner.owner => {
                Err(StoreError::DeniedScope("cross-owner op read denied".into()))
            }
            other => Ok(other.cloned()),
        }
    }

    pub fn prepare_expire_operation_result(
        &self,
        owner: &OwnerScope,
        op_id: &str,
    ) -> StoreResult<PreparedCommit<OperationEntry, AppWalDelta>> {
        let mut op = self
            .operations
            .get(op_id)
            .cloned()
            .ok_or_else(|| StoreError::NotFound("op not found".into()))?;
        if op.binding.owner != owner.owner {
            return Err(StoreError::DeniedScope("cross-owner expiry denied".into()));
        }
        if !op.phase.is_terminal() {
            return Err(StoreError::Conflict(
                "cannot expire non-terminal operation".into(),
            ));
        }
        if op.result_expired {
            return Ok(PreparedCommit::replayed(op));
        }
        op.result = None;
        op.result_expired = true;
        op.rev += 1;
        Ok(PreparedCommit {
            value: op.clone(),
            replayed: false,
            row_writes: WriteCounts {
                rows_updated: 1,
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas: vec![AppWalDelta::Server(ServerDelta::Operation(op))],
        })
    }

    pub fn prepare_execute_owner_operation(
        &self,
        binding: RequestBinding,
        receipt: OwnerReceipt,
        phase: OperationPhase,
        error_code: Option<String>,
        now_ms: u64,
    ) -> StoreResult<PreparedCommit<OperationEntry, AppWalDelta>> {
        binding.validate()?;
        if let Some(existing) = self.operations.get(&binding.op_id) {
            if existing.binding != binding {
                return Err(StoreError::Conflict("owner op mismatch".into()));
            }
            return Ok(PreparedCommit::replayed(existing.clone()));
        }
        let op = OperationEntry {
            binding,
            phase,
            rev: 1,
            result: None,
            result_expired: false,
            error_code,
            settled_commit: None,
            owner_receipt: Some(receipt),
            created_ms: now_ms,
            updated_ms: now_ms,
        };
        Ok(PreparedCommit {
            value: op.clone(),
            replayed: false,
            row_writes: WriteCounts {
                rows_inserted: 1,
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas: vec![AppWalDelta::Server(ServerDelta::Operation(op))],
        })
    }

    pub fn prepare_transition_session_lifecycle(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        expected_rev: u64,
        target: SessionStateKind,
        now_ms: u64,
    ) -> StoreResult<PreparedCommit<SessionDescriptor, AppWalDelta>> {
        let mut sess = self
            .sessions
            .get(session_id)
            .cloned()
            .ok_or_else(|| StoreError::NotFound("session not found".into()))?;
        if sess.scope.owner != owner.owner {
            return Err(StoreError::DeniedScope(
                "cross-owner lifecycle denied".into(),
            ));
        }
        if sess.rev != expected_rev {
            return Err(StoreError::Conflict("stale session rev".into()));
        }
        sess.state = target;
        sess.rev += 1;
        if target == SessionStateKind::Retired {
            sess.settings = None;
            sess.creator = None;
            sess.pending_op = None;
        }
        sess.updated_ms = now_ms;
        Ok(PreparedCommit {
            value: sess.clone(),
            replayed: false,
            row_writes: WriteCounts {
                rows_updated: 1,
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas: vec![AppWalDelta::Server(ServerDelta::Session(sess))],
        })
    }

    // ---- Execution Pins ----

    pub fn prepare_put_pin(
        &self,
        entry: ExecutionPinEntry,
    ) -> StoreResult<PreparedCommit<ExecutionPinEntry, AppWalDelta>> {
        let k = format!("{}\0{:?}\0{}", entry.owner, entry.kind, entry.binding);
        if let Some(existing) = self.pins.get(&k) {
            if existing.digest != entry.digest || existing.pin_bytes != entry.pin_bytes {
                return Err(StoreError::Conflict("pin mismatch".into()));
            }
            return Ok(PreparedCommit::replayed(existing.clone()));
        }
        Ok(PreparedCommit {
            value: entry.clone(),
            replayed: false,
            row_writes: WriteCounts {
                rows_inserted: 1,
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas: vec![AppWalDelta::Server(ServerDelta::Pin(entry))],
        })
    }

    pub fn get_pin(
        &self,
        owner: &OwnerScope,
        kind: ExecutionPinKind,
        binding: &str,
    ) -> Option<ExecutionPinEntry> {
        let k = format!("{}\0{kind:?}\0{binding}", owner.owner);
        self.pins.get(&k).cloned()
    }

    // ---- Dialogue Replies ----

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_transition_reply(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: &str,
        reply_id: String,
        expected_rev: u64,
        next_state: String,
        body_bytes: &[u8],
    ) -> StoreResult<PreparedCommit<DialogueReplyEntry, AppWalDelta>> {
        self.check_live(&owner.owner, session_id, true)?;
        let rk = format!("{}\0{session_id}\0{reply_id}", owner.owner);
        let cur_rev = self.dialogue_replies.get(&rk).map_or(0, |r| r.rev);
        if cur_rev != expected_rev {
            return Err(StoreError::Conflict("stale reply rev".into()));
        }
        let body = Digest32::of_bytes(body_bytes);
        let domain = ContentDomain::Session {
            owner: owner.owner.clone(),
            session_id: session_id.to_owned(),
        };
        let entry = DialogueReplyEntry {
            owner: owner.owner.clone(),
            session_id: session_id.to_owned(),
            agent: agent.to_owned(),
            reply_id,
            rev: cur_rev + 1,
            state: next_state,
            body,
        };
        Ok(PreparedCommit {
            value: entry.clone(),
            replayed: false,
            row_writes: WriteCounts {
                rows_inserted: u64::from(cur_rev == 0),
                rows_updated: u64::from(cur_rev > 0),
                ..WriteCounts::zero()
            },
            content_ops: vec![ContentOp::Put {
                domain,
                bytes: body_bytes.to_vec(),
            }],
            deltas: vec![AppWalDelta::Server(ServerDelta::DialogueReply(entry))],
        })
    }

    // ---- Owner Store ----

    pub fn prepare_cas_configuration(
        &self,
        owner: &OwnerScope,
        kind: String,
        target: String,
        expected_rev: u64,
        deleted: bool,
        value_bytes: Option<Vec<u8>>,
    ) -> StoreResult<PreparedCommit<ConfigurationEntry, AppWalDelta>> {
        let k = format!("{}\0{kind}\0{target}", owner.owner);
        let cur_rev = self.configuration.get(&k).map_or(0, |c| c.rev);
        if cur_rev != expected_rev {
            return Err(StoreError::Conflict("stale configuration rev".into()));
        }
        let entry = ConfigurationEntry {
            owner: owner.owner.clone(),
            kind,
            target,
            rev: cur_rev + 1,
            deleted,
            value_bytes,
        };
        Ok(PreparedCommit {
            value: entry.clone(),
            replayed: false,
            row_writes: WriteCounts {
                rows_inserted: u64::from(cur_rev == 0),
                rows_updated: u64::from(cur_rev > 0),
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas: vec![AppWalDelta::Server(ServerDelta::Configuration(entry))],
        })
    }

    pub fn get_configuration(
        &self,
        owner: &OwnerScope,
        kind: &str,
        target: &str,
    ) -> Option<ConfigurationEntry> {
        self.configuration
            .get(&format!("{}\0{kind}\0{target}", owner.owner))
            .cloned()
    }

    pub fn prepare_put_teamwork(
        &self,
        mut entry: TeamworkEntry,
        expected_rev: u64,
    ) -> StoreResult<PreparedCommit<TeamworkEntry, AppWalDelta>> {
        let k = format!("{}\0{}", entry.owner, entry.team_id);
        let cur_rev = self.teamworks.get(&k).map_or(0, |t| t.rev);
        if cur_rev != expected_rev {
            return Err(StoreError::Conflict("stale teamwork rev".into()));
        }
        entry.rev = cur_rev + 1;
        Ok(PreparedCommit {
            value: entry.clone(),
            replayed: false,
            row_writes: WriteCounts {
                rows_inserted: u64::from(cur_rev == 0),
                rows_updated: u64::from(cur_rev > 0),
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas: vec![AppWalDelta::Server(ServerDelta::Teamwork(entry))],
        })
    }

    pub fn get_teamwork(&self, owner: &OwnerScope, team_id: &str) -> Option<TeamworkEntry> {
        self.teamworks
            .get(&format!("{}\0{team_id}", owner.owner))
            .cloned()
    }

    pub fn prepare_put_library_object(
        &self,
        mut entry: LibraryObjectEntry,
        bytes: Option<&[u8]>,
        quota_limit_bytes: u64,
    ) -> StoreResult<PreparedCommit<LibraryObjectEntry, AppWalDelta>> {
        let k = format!("{}\0{}", entry.owner, entry.object_id);
        let used = self.owners.get(&entry.owner).copied().unwrap_or(0);
        let old = self.library_objects.get(&k).map_or(0, |o| o.logical_bytes);
        let new_bytes = bytes.map_or(entry.logical_bytes, |b| b.len() as u64);
        let projected = project_library_cas_quota(used, old, new_bytes, quota_limit_bytes)?;
        let mut content_ops = Vec::new();
        bind_library_ops(&mut entry, bytes, &mut content_ops)?;
        Ok(PreparedCommit {
            value: entry.clone(),
            replayed: false,
            row_writes: WriteCounts {
                rows_updated: 1,
                rows_inserted: 1,
                ..WriteCounts::zero()
            },
            content_ops,
            deltas: vec![
                AppWalDelta::Server(ServerDelta::OwnerBytes {
                    owner: entry.owner.clone(),
                    bytes: projected,
                }),
                AppWalDelta::Server(ServerDelta::LibraryObject(entry)),
            ],
        })
    }

    pub fn get_library_object(
        &self,
        owner: &OwnerScope,
        object_id: &str,
    ) -> Option<LibraryObjectEntry> {
        self.library_objects
            .get(&format!("{}\0{object_id}", owner.owner))
            .cloned()
    }

    pub fn prepare_delete_library_object(
        &self,
        owner: &OwnerScope,
        object_id: &str,
    ) -> StoreResult<PreparedCommit<bool, AppWalDelta>> {
        let k = format!("{}\0{object_id}", owner.owner);
        let Some(old) = self.library_objects.get(&k).cloned() else {
            return Ok(PreparedCommit::replayed(false));
        };
        let used = self.owners.get(&owner.owner).copied().unwrap_or(0);
        let prefix = format!("{}\0", owner.owner);
        let suffix = format!("\0{object_id}");
        let mut deltas = vec![
            AppWalDelta::Server(ServerDelta::LibraryObjectRemoved(k)),
            AppWalDelta::Server(ServerDelta::OwnerBytes {
                owner: owner.owner.clone(),
                bytes: used.saturating_sub(old.logical_bytes),
            }),
        ];
        for mk in self
            .library_mounts
            .iter()
            .filter(|mk| mk.starts_with(&prefix) && mk.ends_with(&suffix))
            .cloned()
            .collect::<Vec<_>>()
        {
            deltas.push(AppWalDelta::Server(ServerDelta::LibraryMountRemoved(mk)));
        }
        Ok(PreparedCommit {
            value: true,
            replayed: false,
            row_writes: WriteCounts {
                rows_deleted: 1,
                rows_updated: 1,
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas,
        })
    }

    pub fn prepare_mount_library(
        &self,
        mount: LibraryMountEntry,
    ) -> StoreResult<PreparedCommit<LibraryMountEntry, AppWalDelta>> {
        let object = format!("{}\0{}", mount.owner, mount.object_id);
        if !self.library_objects.contains_key(&object) {
            return Err(StoreError::NotFound("library reference not found".into()));
        }
        if mount.target_kind == MountTargetKind::Session {
            self.check_live(&mount.owner, &mount.target_id, true)?;
        }
        let kind_s = match mount.target_kind {
            MountTargetKind::Session => "session",
            MountTargetKind::Project => "project",
        };
        let k = format!(
            "{}\0{kind_s}\0{}\0{}",
            mount.owner, mount.target_id, mount.object_id
        );
        if self.library_mounts.contains(&k) {
            return Ok(PreparedCommit::replayed(mount));
        }
        Ok(PreparedCommit {
            value: mount,
            replayed: false,
            row_writes: WriteCounts {
                rows_inserted: 1,
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas: vec![AppWalDelta::Server(ServerDelta::LibraryMountAdded(k))],
        })
    }

    pub fn prepare_unmount_library(
        &self,
        owner: &OwnerScope,
        target_kind: MountTargetKind,
        target_id: &str,
        object_id: &str,
    ) -> StoreResult<PreparedCommit<bool, AppWalDelta>> {
        let kind_s = match target_kind {
            MountTargetKind::Session => "session",
            MountTargetKind::Project => "project",
        };
        let k = format!("{}\0{kind_s}\0{target_id}\0{object_id}", owner.owner);
        if !self.library_mounts.contains(&k) {
            return Ok(PreparedCommit::replayed(false));
        }
        Ok(PreparedCommit {
            value: true,
            replayed: false,
            row_writes: WriteCounts {
                rows_deleted: 1,
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas: vec![AppWalDelta::Server(ServerDelta::LibraryMountRemoved(k))],
        })
    }

    pub fn owner_library_bytes(&self, owner: &OwnerScope) -> u64 {
        self.owners.get(&owner.owner).copied().unwrap_or(0)
    }

    // ---- Extensions ----

    pub fn prepare_record_dashboard_events(
        &self,
        owner: &OwnerScope,
        rows: Vec<DashboardEventRow>,
        cutoff_ms: u64,
        capacity: usize,
    ) -> StoreResult<PreparedCommit<u64, AppWalDelta>> {
        let deduped = validate_and_dedup_dashboard_rows(&owner.owner, rows)?;
        self.prepare_dashboard_rows(&owner.owner, None, deduped, false, cutoff_ms, capacity)
    }

    pub(super) fn prepare_dashboard_rows(
        &self,
        owner: &str,
        other_owner: Option<&str>,
        deduped: Vec<DashboardEventRow>,
        replay_only: bool,
        cutoff_ms: u64,
        capacity: usize,
    ) -> StoreResult<PreparedCommit<u64, AppWalDelta>> {
        let mut deltas = Vec::new();
        let mut inserted = 0u64;
        let mut removed = 0u64;
        let mut inserted_meta = Vec::new();
        for row in deduped {
            let k = format!("{owner}\0{}\0{}", row.source, row.origin);
            let existing = self
                .dashboard_events
                .get(&k)
                .map(|r| r.input_hash.as_bytes().as_slice());
            if !decide_dashboard_row_insert(existing, &row, replay_only, cutoff_ms)? {
                continue;
            }
            inserted_meta.push((k, row.occurred_ms, row.source.clone(), row.origin.clone()));
            deltas.push(AppWalDelta::Server(ServerDelta::DashboardEvent(row)));
            inserted += 1;
        }
        let mut owner_rows: Vec<(String, u64, String, String)> = Vec::new();
        for (k, r) in &self.dashboard_events {
            if r.owner != owner && Some(r.owner.as_str()) != other_owner {
                continue;
            }
            if is_dashboard_event_expired(r.occurred_ms, r.expires_ms, cutoff_ms) {
                deltas.push(AppWalDelta::Server(ServerDelta::DashboardEventRemoved(
                    k.clone(),
                )));
                removed += 1;
            } else {
                owner_rows.push((k.clone(), r.occurred_ms, r.source.clone(), r.origin.clone()));
            }
        }
        owner_rows.extend(inserted_meta);
        owner_rows.sort_unstable_by(|a, b| {
            (b.1, &b.2, &b.3)
                .cmp(&(a.1, &a.2, &a.3))
                .then_with(|| a.0.cmp(&b.0)) // owner ascending when source and origin tie
        });
        for (k, _, _, _) in owner_rows.into_iter().skip(capacity) {
            deltas.push(AppWalDelta::Server(ServerDelta::DashboardEventRemoved(k)));
            removed += 1;
        }
        Ok(PreparedCommit {
            value: inserted,
            replayed: deltas.is_empty(),
            row_writes: WriteCounts {
                rows_inserted: inserted,
                rows_deleted: removed,
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas,
        })
    }

    pub fn read_dashboard_events(
        &self,
        owner: &OwnerScope,
        cutoff_ms: u64,
        limit: usize,
    ) -> Vec<DashboardEventRow> {
        let mut rows: Vec<_> = self
            .dashboard_events
            .values()
            .filter(|r| r.owner == owner.owner && r.occurred_ms >= cutoff_ms)
            .cloned()
            .collect();
        rows.sort_unstable_by(|a, b| {
            (b.occurred_ms, &b.source, &b.origin).cmp(&(a.occurred_ms, &a.source, &a.origin))
        });
        rows.truncate(limit);
        rows
    }

    pub fn read_all_dashboard_events(
        &self,
        cutoff_ms: u64,
        limit: usize,
    ) -> Vec<crate::storage::domain::server_rows::AggregateDashboardEventRow> {
        let mut rows: Vec<_> = self
            .dashboard_events
            .values()
            .filter(|r| r.occurred_ms >= cutoff_ms)
            .collect();
        rows.sort_unstable_by(|a, b| {
            (b.occurred_ms, &b.source, &b.origin).cmp(&(a.occurred_ms, &a.source, &a.origin))
        });
        rows.truncate(limit);
        rows.into_iter()
            .map(
                |r| crate::storage::domain::server_rows::AggregateDashboardEventRow {
                    occurred_ms: r.occurred_ms,
                    metrics_bytes: r.metrics_bytes.clone(),
                },
            )
            .collect()
    }

    pub fn count_sessions_aggregate(
        &self,
    ) -> crate::storage::domain::server_rows::SessionAggregateCounts {
        let mut total = 0u64;
        let mut active = 0u64;
        let mut archived = 0u64;
        for desc in self.sessions.values() {
            if desc.state == SessionStateKind::Retired {
                continue;
            }
            total = total.saturating_add(1);
            if desc.archived {
                archived = archived.saturating_add(1);
            } else {
                active = active.saturating_add(1);
            }
        }
        crate::storage::domain::server_rows::SessionAggregateCounts {
            total,
            active,
            archived,
        }
    }

    pub fn prepare_prune_dashboard_events(
        &self,
        cutoff_ms: u64,
    ) -> PreparedCommit<u64, AppWalDelta> {
        let deltas: Vec<AppWalDelta> = self
            .dashboard_events
            .iter()
            .filter(|(_, r)| r.occurred_ms < cutoff_ms || r.expires_ms < cutoff_ms)
            .map(|(k, _)| AppWalDelta::Server(ServerDelta::DashboardEventRemoved(k.clone())))
            .collect();
        let count = deltas.len() as u64;
        PreparedCommit {
            value: count,
            replayed: count == 0,
            row_writes: WriteCounts {
                rows_deleted: count,
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas,
        }
    }

    pub fn lookup_relay_key(&self, digest: Digest32) -> Option<RelayKeyRow> {
        let dh = digest.to_hex();
        let k = self.relay_key_digests.get(&dh)?;
        self.relay_keys.get(k).cloned()
    }

    pub fn list_relay_keys(
        &self,
        owner: &OwnerScope,
        limit: usize,
    ) -> StoreResult<Vec<RelayKeyRow>> {
        let out: Vec<_> = self
            .relay_keys
            .values()
            .filter(|r| r.owner == owner.owner)
            .cloned()
            .collect();
        if out.len() > limit {
            return Err(StoreError::Corrupt(
                "oversized relay key owner index".into(),
            ));
        }
        Ok(out)
    }

    pub fn prepare_create_relay_key(
        &self,
        row: RelayKeyRow,
        max_per_owner: usize,
    ) -> StoreResult<PreparedCommit<(), AppWalDelta>> {
        let count = self
            .relay_keys
            .values()
            .filter(|r| r.owner == row.owner)
            .count();
        if count >= max_per_owner {
            return Err(StoreError::ExhaustedBudget(
                "relay key retention limit reached".into(),
            ));
        }
        let dh = row.digest.to_hex();
        if self.relay_key_digests.contains_key(&dh) {
            return Err(StoreError::Conflict("duplicate relay key digest".into()));
        }
        let k = format!("{}\0{}", row.owner, row.key_id);
        if self.relay_keys.contains_key(&k) {
            return Err(StoreError::Conflict("duplicate relay key id".into()));
        }
        Ok(PreparedCommit {
            value: (),
            replayed: false,
            row_writes: WriteCounts {
                rows_inserted: 1,
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas: vec![AppWalDelta::Server(ServerDelta::RelayKey(row))],
        })
    }

    pub fn prepare_update_relay_key(
        &self,
        owner: &OwnerScope,
        key_id: &str,
        expected_rev: u64,
        credential_bytes: Vec<u8>,
    ) -> StoreResult<PreparedCommit<RelayKeyRow, AppWalDelta>> {
        let k = format!("{}\0{key_id}", owner.owner);
        let cur = self
            .relay_keys
            .get(&k)
            .ok_or_else(|| StoreError::NotFound("relay key not found".into()))?;
        if cur.rev != expected_rev {
            return Err(StoreError::Conflict("relay key revision changed".into()));
        }
        let next_rev = expected_rev
            .checked_add(1)
            .ok_or_else(|| StoreError::Conflict("relay key revision overflow".into()))?;
        let updated = RelayKeyRow {
            owner: cur.owner.clone(),
            key_id: cur.key_id.clone(),
            digest: cur.digest,
            rev: next_rev,
            credential_bytes,
        };
        Ok(PreparedCommit {
            value: updated.clone(),
            replayed: false,
            row_writes: WriteCounts {
                rows_updated: 1,
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas: vec![AppWalDelta::Server(ServerDelta::RelayKey(updated))],
        })
    }

    pub fn prepare_delete_relay_key(
        &self,
        owner: &OwnerScope,
        key_id: &str,
        expected_rev: u64,
    ) -> StoreResult<PreparedCommit<(), AppWalDelta>> {
        let k = format!("{}\0{key_id}", owner.owner);
        let cur = self
            .relay_keys
            .get(&k)
            .ok_or_else(|| StoreError::NotFound("relay key not found".into()))?;
        if cur.rev != expected_rev {
            return Err(StoreError::Conflict("relay key revision changed".into()));
        }
        let digest_hex = cur.digest.to_hex();
        Ok(PreparedCommit {
            value: (),
            replayed: false,
            row_writes: WriteCounts {
                rows_deleted: 1,
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas: vec![AppWalDelta::Server(ServerDelta::RelayKeyRemoved {
                owner: owner.owner.clone(),
                key_id: key_id.to_owned(),
                digest_hex,
            })],
        })
    }

    pub fn prepare_touch_relay_key(
        &self,
        owner: &OwnerScope,
        key_id: &str,
        updater: Box<dyn FnOnce(Vec<u8>) -> Option<Vec<u8>> + Send + 'static>,
    ) -> PreparedCommit<bool, AppWalDelta> {
        let k = format!("{}\0{key_id}", owner.owner);
        let Some(cur) = self.relay_keys.get(&k).cloned() else {
            return PreparedCommit::replayed(false);
        };
        if let Some(bytes) = updater(cur.credential_bytes) {
            let updated = RelayKeyRow {
                credential_bytes: bytes,
                ..cur
            };
            return PreparedCommit {
                value: true,
                replayed: false,
                row_writes: WriteCounts {
                    rows_updated: 1,
                    ..WriteCounts::zero()
                },
                content_ops: Vec::new(),
                deltas: vec![AppWalDelta::Server(ServerDelta::RelayKey(updated))],
            };
        }
        PreparedCommit::replayed(false)
    }

    pub fn prepare_put_client_catalog(
        &self,
        row: ClientCatalogRow,
    ) -> StoreResult<PreparedCommit<(), AppWalDelta>> {
        self.check_live(&row.owner, &row.session_id, true)?;
        Ok(PreparedCommit {
            value: (),
            replayed: false,
            row_writes: WriteCounts {
                rows_inserted: 1,
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas: vec![AppWalDelta::Server(ServerDelta::ClientCatalog(row))],
        })
    }

    pub fn list_client_catalogs(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> Vec<ClientCatalogRow> {
        let mut out: Vec<_> = self
            .client_catalogs
            .values()
            .filter(|r| r.owner == owner.owner && r.session_id == session_id)
            .cloned()
            .collect();
        out.sort_unstable_by(|a, b| {
            (a.epoch, a.digest.as_bytes()).cmp(&(b.epoch, b.digest.as_bytes()))
        });
        out
    }

    pub fn prepare_commit_client_batch(
        &self,
        calls: Vec<ClientCallRow>,
        receipts: Vec<InteractionReceiptRow>,
    ) -> StoreResult<PreparedCommit<(), AppWalDelta>> {
        let mut deltas = Vec::with_capacity(calls.len() + receipts.len());
        let mut row_writes = WriteCounts::zero();
        for row in calls {
            self.check_live(&row.owner, &row.session_id, true)?;
            let k = format!("{}\0{}\0{}", row.owner, row.session_id, row.invocation);
            match self.client_calls.get(&k) {
                Some(prev) => {
                    if prev.rev.checked_add(1) != Some(row.rev)
                        || prev.request_bytes != row.request_bytes
                        || prev.catalog != row.catalog
                        || prev.call_id != row.call_id
                    {
                        return Err(StoreError::Conflict(
                            "client invocation revision or input changed".into(),
                        ));
                    }
                    row_writes.rows_updated += 1;
                }
                None if row.rev != 1 => {
                    return Err(StoreError::Conflict(
                        "new client invocation must start at revision 1".into(),
                    ));
                }
                None => {
                    row_writes.rows_inserted += 1;
                }
            }
            deltas.push(AppWalDelta::Server(ServerDelta::ClientCall(row)));
        }
        for row in receipts {
            self.check_live(&row.owner, &row.session_id, true)?;
            let k = format!(
                "{}\0{}\0{}\0{}",
                row.owner, row.session_id, row.kind, row.decision_id
            );
            if let Some(prev) = self.interaction_receipts.get(&k) {
                if prev.input_hash != row.input_hash {
                    return Err(StoreError::Conflict(
                        "interaction outcome is immutable".into(),
                    ));
                }
                continue;
            }
            row_writes.rows_inserted += 1;
            deltas.push(AppWalDelta::Server(ServerDelta::InteractionReceipt(row)));
        }
        Ok(PreparedCommit {
            value: (),
            replayed: deltas.is_empty(),
            row_writes,
            content_ops: Vec::new(),
            deltas,
        })
    }

    pub fn list_client_calls(&self, owner: &OwnerScope, session_id: &str) -> Vec<ClientCallRow> {
        let mut out: Vec<_> = self
            .client_calls
            .values()
            .filter(|r| r.owner == owner.owner && r.session_id == session_id)
            .cloned()
            .collect();
        out.sort_unstable_by(|a, b| {
            (a.created_ms, &a.invocation).cmp(&(b.created_ms, &b.invocation))
        });
        out
    }

    pub fn prepare_record_interaction_receipt(
        &self,
        row: InteractionReceiptRow,
    ) -> StoreResult<PreparedCommit<bool, AppWalDelta>> {
        let k = format!(
            "{}\0{}\0{}\0{}",
            row.owner, row.session_id, row.kind, row.decision_id
        );
        if let Some(prev) = self.interaction_receipts.get(&k) {
            if prev.input_hash == row.input_hash {
                return Ok(PreparedCommit::replayed(false));
            }
            return Err(StoreError::Conflict(
                "interaction outcome is immutable".into(),
            ));
        }
        Ok(PreparedCommit {
            value: true,
            replayed: false,
            row_writes: WriteCounts {
                rows_inserted: 1,
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas: vec![AppWalDelta::Server(ServerDelta::InteractionReceipt(row))],
        })
    }

    pub fn get_interaction_receipt(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        kind: &str,
        decision_id: &str,
    ) -> Option<InteractionReceiptRow> {
        let k = format!("{}\0{session_id}\0{kind}\0{decision_id}", owner.owner);
        self.interaction_receipts.get(&k).cloned()
    }

    pub fn list_interaction_receipts(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        kind: Option<&str>,
    ) -> Vec<InteractionReceiptRow> {
        let mut out: Vec<_> = self
            .interaction_receipts
            .values()
            .filter(|r| {
                r.owner == owner.owner
                    && r.session_id == session_id
                    && kind.is_none_or(|k| r.kind == k)
            })
            .cloned()
            .collect();
        out.sort_unstable_by(|a, b| (&a.kind, &a.decision_id).cmp(&(&b.kind, &b.decision_id)));
        out
    }

    pub fn session_owner_global(&self, session_id: &str) -> Option<String> {
        self.sessions.get(session_id).map(|s| s.scope.owner.clone())
    }

    pub fn list_children_page(
        &self,
        owner: &OwnerScope,
        parent_session: &str,
        after_sid: Option<&str>,
        limit: usize,
    ) -> Vec<String> {
        let mut ids: Vec<String> = self
            .sessions
            .values()
            .filter(|s| {
                s.scope.owner == owner.owner
                    && s.scope.parent_session.as_deref() == Some(parent_session)
                    && after_sid.is_none_or(|c| s.scope.session_id.as_str() > c)
            })
            .map(|s| s.scope.session_id.clone())
            .collect();
        ids.sort_unstable();
        ids.truncate(limit);
        ids
    }

    pub fn list_configurations(&self, owner: &OwnerScope, kind: &str) -> Vec<ConfigurationEntry> {
        let mut out: Vec<_> = self
            .configuration
            .values()
            .filter(|c| c.owner == owner.owner && c.kind == kind)
            .cloned()
            .collect();
        out.sort_unstable_by(|a, b| a.target.cmp(&b.target));
        out
    }

    pub fn list_teamworks(&self, owner: &OwnerScope) -> Vec<TeamworkEntry> {
        let mut out: Vec<_> = self
            .teamworks
            .values()
            .filter(|t| t.owner == owner.owner)
            .cloned()
            .collect();
        out.sort_unstable_by(|a, b| a.team_id.cmp(&b.team_id));
        out
    }

    pub fn prepare_delete_teamwork(
        &self,
        owner: &OwnerScope,
        team_id: &str,
        expected_rev: u64,
    ) -> StoreResult<PreparedCommit<bool, AppWalDelta>> {
        let k = format!("{}\0{team_id}", owner.owner);
        let Some(cur) = self.teamworks.get(&k) else {
            return Ok(PreparedCommit::replayed(false));
        };
        if cur.rev != expected_rev {
            return Err(StoreError::Conflict("teamwork revision conflict".into()));
        }
        Ok(PreparedCommit {
            value: true,
            replayed: false,
            row_writes: WriteCounts {
                rows_deleted: 1,
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas: vec![AppWalDelta::Server(ServerDelta::TeamworkRemoved(k))],
        })
    }

    pub fn list_library_objects(&self, owner: &OwnerScope) -> Vec<LibraryObjectEntry> {
        let mut out: Vec<_> = self
            .library_objects
            .values()
            .filter(|o| o.owner == owner.owner)
            .cloned()
            .collect();
        out.sort_unstable_by(|a, b| a.object_id.cmp(&b.object_id));
        out
    }

    pub fn list_library_mounts(&self, owner: &OwnerScope) -> Vec<LibraryMountEntry> {
        let mut out = Vec::new();
        for key in &self.library_mounts {
            let parts: Vec<&str> = key.split('\0').collect();
            if parts.len() == 4 && parts[0] == owner.owner {
                let target_kind = match parts[1] {
                    "session" => MountTargetKind::Session,
                    "project" => MountTargetKind::Project,
                    _ => continue,
                };
                out.push(LibraryMountEntry {
                    owner: parts[0].to_owned(),
                    target_kind,
                    target_id: parts[2].to_owned(),
                    object_id: parts[3].to_owned(),
                });
            }
        }
        out
    }

    pub fn list_pins_by_kind(
        &self,
        owner: &OwnerScope,
        kind: ExecutionPinKind,
    ) -> Vec<ExecutionPinEntry> {
        let mut out: Vec<_> = self
            .pins
            .values()
            .filter(|p| p.owner == owner.owner && p.kind == kind)
            .cloned()
            .collect();
        out.sort_unstable_by(|a, b| a.binding.cmp(&b.binding));
        out
    }

    pub fn list_session_operations(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> Vec<OperationEntry> {
        let mut out: Vec<_> = self
            .operations
            .values()
            .filter(|o| {
                o.binding.owner == owner.owner
                    && o.binding.session_id.as_deref() == Some(session_id)
            })
            .cloned()
            .collect();
        out.sort_unstable_by(|a, b| {
            (a.created_ms, &a.binding.op_id).cmp(&(b.created_ms, &b.binding.op_id))
        });
        out
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_upsert_directory_session(
        &self,
        scope: SessionScope,
        agent: Option<String>,
        title: String,
        pending_op: Option<String>,
        archived: bool,
        state: SessionStateKind,
        is_create: bool,
        expected_rev: u64,
        next_rev: u64,
        settings: DirectoryPayload,
        created_ms: u64,
        updated_ms: u64,
    ) -> StoreResult<PreparedCommit<(), AppWalDelta>> {
        if is_create {
            if self.sessions.contains_key(&scope.session_id) {
                return Err(StoreError::Conflict("session already exists".into()));
            }
        } else {
            let Some(cur) = self.sessions.get(&scope.session_id) else {
                return Err(StoreError::NotFound("session not found".into()));
            };
            if cur.scope.owner != scope.owner
                || cur.rev != expected_rev
                || cur.state == SessionStateKind::Retired
            {
                return Err(StoreError::Conflict(
                    "session revision or ownership conflict".into(),
                ));
            }
        }
        let domain = ContentDomain::Session {
            owner: scope.owner.clone(),
            session_id: scope.session_id.clone(),
        };
        let mut content_ops = Vec::new();
        let settings_digest = settings.digest();
        push_directory_payload_ops(&mut content_ops, &domain, &settings);
        let creator = self.sessions.get(&scope.session_id).and_then(|s| s.creator);
        let desc = SessionDescriptor {
            scope,
            agent,
            state,
            rev: next_rev,
            archived,
            title,
            pending_op,
            settings: Some(settings_digest),
            creator,
            created_ms,
            updated_ms,
        };
        let mut deltas = Vec::with_capacity(2);
        if is_create && !self.owners.contains_key(&desc.scope.owner) {
            deltas.push(AppWalDelta::Server(ServerDelta::OwnerBytes {
                owner: desc.scope.owner.clone(),
                bytes: 0,
            }));
        }
        deltas.push(AppWalDelta::Server(ServerDelta::Session(desc)));
        Ok(PreparedCommit {
            value: (),
            replayed: false,
            row_writes: WriteCounts {
                rows_inserted: u64::from(is_create),
                rows_updated: u64::from(!is_create),
                ..WriteCounts::zero()
            },
            content_ops,
            deltas,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_upsert_directory_operation(
        &self,
        binding: RequestBinding,
        phase: OperationPhase,
        is_create: bool,
        expected_rev: u64,
        next_rev: u64,
        result: Option<DirectoryPayload>,
        error_code: Option<String>,
        created_ms: u64,
        updated_ms: u64,
    ) -> StoreResult<PreparedCommit<(), AppWalDelta>> {
        let sid = session_id(&binding)?;
        if is_create {
            self.check_live(&binding.owner, sid, true)?;
            if self.operations.contains_key(&binding.op_id) {
                return Err(StoreError::Conflict("operation already exists".into()));
            }
        } else {
            if phase == OperationPhase::Uncertain
                && self.sessions.get(sid).is_some_and(|s| {
                    s.scope.owner == binding.owner && s.state == SessionStateKind::Retired
                })
            {
                return Err(StoreError::Conflict(
                    "cannot mark operation uncertain on retired session".into(),
                ));
            }
            let Some(cur) = self.operations.get(&binding.op_id) else {
                return Err(StoreError::NotFound("operation not found".into()));
            };
            check_replacement(cur, &binding, expected_rev, next_rev, created_ms)?;
        }
        let mut content_ops = Vec::new();
        let result_digest = match (&binding.session_id, &result) {
            (Some(sid), Some(payload)) => {
                let domain = ContentDomain::Session {
                    owner: binding.owner.clone(),
                    session_id: sid.clone(),
                };
                let d = payload.digest();
                push_directory_payload_ops(&mut content_ops, &domain, payload);
                Some(d)
            }
            _ => None,
        };
        let op = OperationEntry {
            binding,
            phase,
            rev: next_rev,
            result: result_digest,
            result_expired: false,
            error_code,
            settled_commit: None,
            owner_receipt: None,
            created_ms,
            updated_ms,
        };
        Ok(PreparedCommit {
            value: (),
            replayed: false,
            row_writes: WriteCounts {
                rows_inserted: u64::from(is_create),
                rows_updated: u64::from(!is_create),
                ..WriteCounts::zero()
            },
            content_ops,
            deltas: vec![AppWalDelta::Server(ServerDelta::Operation(op))],
        })
    }

    pub fn get_dialogue_reply(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: &str,
        reply_id: &str,
    ) -> StoreResult<Option<DialogueReplyEntry>> {
        let rk = format!("{}\0{session_id}\0{reply_id}", owner.owner);
        let Some(entry) = self.dialogue_replies.get(&rk).cloned() else {
            return Ok(None);
        };
        if entry.agent != agent {
            return Err(StoreError::DeniedScope(
                "dialogue reply agent mismatch".into(),
            ));
        }
        Ok(Some(entry))
    }

    pub fn prepare_ensure_child_session(
        &self,
        scope: SessionScope,
        now_ms: u64,
    ) -> StoreResult<PreparedCommit<(), AppWalDelta>> {
        let parent = scope
            .parent_session
            .as_deref()
            .ok_or_else(|| StoreError::InvalidInput("child session requires parent".into()))?;
        if scope.root_session == scope.session_id || parent == scope.session_id {
            return Err(StoreError::InvalidInput(
                "invalid child session scope".into(),
            ));
        }
        self.check_live(&scope.owner, parent, true)?;
        let parent_row = self
            .sessions
            .get(parent)
            .ok_or_else(|| StoreError::NotFound("parent session not found".into()))?;
        if parent_row.scope.root_session != scope.root_session
            || parent_row.scope.project_id != scope.project_id
        {
            return Err(StoreError::DeniedScope(
                "child scope does not match parent root and project".into(),
            ));
        }
        if scope.root_session != parent {
            self.check_live(&scope.owner, &scope.root_session, true)?;
        }
        if let Some(existing) = self.sessions.get(&scope.session_id) {
            if existing.scope.owner != scope.owner
                || existing.scope.root_session != scope.root_session
                || existing.scope.parent_session.as_deref() != Some(parent)
                || existing.scope.project_id != scope.project_id
            {
                return Err(StoreError::DeniedScope(
                    "child session scope mismatch".into(),
                ));
            }
            return Ok(PreparedCommit::replayed(()));
        }
        let mut deltas = Vec::new();
        if !self.owners.contains_key(&scope.owner) {
            deltas.push(AppWalDelta::Server(ServerDelta::OwnerBytes {
                owner: scope.owner.clone(),
                bytes: 0,
            }));
        }
        deltas.push(AppWalDelta::Server(ServerDelta::Session(
            SessionDescriptor {
                scope,
                agent: None,
                state: SessionStateKind::Creating,
                rev: 0,
                archived: false,
                title: String::new(),
                pending_op: None,
                settings: None,
                creator: None,
                created_ms: now_ms,
                updated_ms: now_ms,
            },
        )));
        Ok(PreparedCommit {
            value: (),
            replayed: false,
            row_writes: WriteCounts {
                rows_inserted: deltas.len() as u64,
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas,
        })
    }

    pub fn list_retiring_sessions(&self) -> Vec<(String, String)> {
        self.sessions
            .values()
            .filter(|s| {
                s.scope.session_id == s.scope.root_session
                    && (s.state == SessionStateKind::Retiring
                        || (s.state == SessionStateKind::Retired && s.settings.is_some()))
            })
            .map(|s| (s.scope.owner.clone(), s.scope.session_id.clone()))
            .collect()
    }

    pub fn prepare_create_library_object_with_mounts(
        &self,
        mut entry: LibraryObjectEntry,
        bytes: Option<&[u8]>,
        max_user_entries: u64,
        max_user_bytes: u64,
        session_mount: Option<&str>,
        project_mount: Option<&str>,
    ) -> StoreResult<PreparedCommit<LibraryObjectEntry, AppWalDelta>> {
        if let Some(sid) = session_mount {
            self.check_live(&entry.owner, sid, true)?;
        }
        let k = format!("{}\0{}", entry.owner, entry.object_id);
        if self.library_objects.contains_key(&k) {
            return Err(StoreError::Conflict(
                "library reference id already exists".into(),
            ));
        }
        let count = self
            .library_objects
            .values()
            .filter(|o| o.owner == entry.owner)
            .count() as u64;
        let used = self.owners.get(&entry.owner).copied().unwrap_or(0);
        let new_bytes = bytes.map_or(entry.logical_bytes, |b| b.len() as u64);
        let projected =
            check_library_create_quota(count, max_user_entries, used, new_bytes, max_user_bytes)?;
        let mut content_ops = Vec::new();
        bind_library_ops(&mut entry, bytes, &mut content_ops)?;
        let mut deltas = vec![
            AppWalDelta::Server(ServerDelta::OwnerBytes {
                owner: entry.owner.clone(),
                bytes: projected,
            }),
            AppWalDelta::Server(ServerDelta::LibraryObject(entry.clone())),
        ];
        if let Some(sid) = session_mount {
            deltas.push(AppWalDelta::Server(ServerDelta::LibraryMountAdded(
                format!("{}\0session\0{sid}\0{}", entry.owner, entry.object_id),
            )));
        }
        if let Some(pid) = project_mount {
            deltas.push(AppWalDelta::Server(ServerDelta::LibraryMountAdded(
                format!("{}\0project\0{pid}\0{}", entry.owner, entry.object_id),
            )));
        }
        Ok(PreparedCommit {
            value: entry,
            replayed: false,
            row_writes: WriteCounts {
                rows_inserted: deltas.len() as u64,
                ..WriteCounts::zero()
            },
            content_ops,
            deltas,
        })
    }

    pub fn prepare_cas_library_object(
        &self,
        mut entry: LibraryObjectEntry,
        bytes: Option<&[u8]>,
        quota_limit_bytes: u64,
        expected_revision: &str,
    ) -> StoreResult<PreparedCommit<LibraryObjectEntry, AppWalDelta>> {
        let k = format!("{}\0{}", entry.owner, entry.object_id);
        let cur = self
            .library_objects
            .get(&k)
            .cloned()
            .ok_or_else(|| StoreError::NotFound("library reference not found".into()))?;
        if cur.revision != expected_revision {
            return Err(StoreError::Conflict(
                "library reference revision conflict".into(),
            ));
        }
        let used = self.owners.get(&entry.owner).copied().unwrap_or(0);
        let new_bytes = bytes.map_or(entry.logical_bytes, |b| b.len() as u64);
        let projected =
            project_library_cas_quota(used, cur.logical_bytes, new_bytes, quota_limit_bytes)?;
        let mut content_ops = Vec::new();
        bind_library_ops(&mut entry, bytes, &mut content_ops)?;
        Ok(PreparedCommit {
            value: entry.clone(),
            replayed: false,
            row_writes: WriteCounts {
                rows_updated: 2,
                ..WriteCounts::zero()
            },
            content_ops,
            deltas: vec![
                AppWalDelta::Server(ServerDelta::OwnerBytes {
                    owner: entry.owner.clone(),
                    bytes: projected,
                }),
                AppWalDelta::Server(ServerDelta::LibraryObject(entry)),
            ],
        })
    }

    pub fn prepare_execute_owner_mutation_with_op(
        &self,
        binding: RequestBinding,
        mutation: OwnerMutation,
        now_ms: u64,
    ) -> StoreResult<PreparedCommit<OwnerReceipt, AppWalDelta>> {
        binding.validate()?;
        if binding.target_kind == TargetKind::Session {
            return Err(StoreError::InvalidInput(
                "owner mutation cannot use target_kind=session".into(),
            ));
        }
        let canonical = mutation.canonical_binding(&binding.op_id, &binding.owner)?;
        if binding != canonical {
            return Err(StoreError::InvalidInput(
                "owner operation binding does not match mutation".into(),
            ));
        }
        if let Some(existing) = self.operations.get(&binding.op_id) {
            let receipt = decode_replayed_owner_receipt(
                &existing.binding,
                &binding,
                existing
                    .owner_receipt
                    .as_ref()
                    .map(|r| serde_json::to_vec(r).unwrap_or_default())
                    .as_deref(),
            )?;
            return Ok(PreparedCommit::replayed(receipt));
        }
        let mut row_writes = WriteCounts::zero();
        let mut content_ops = Vec::new();
        let mut deltas = Vec::new();
        if let OwnerMutation::TeamworkPut {
            speakers: Some(update),
            ..
        }
        | OwnerMutation::TeamworkDelete {
            speakers: Some(update),
            ..
        } = &mutation
        {
            let kind = "external_speakers";
            let target = "resources";
            let revision = update.expected_rev;
            let key = format!("{}\0{kind}\0{target}", binding.owner);
            if self.configuration.get(&key).map_or(0, |row| row.rev) != revision {
                return Err(StoreError::Conflict("stale configuration rev".into()));
            }
            if let Some(bytes) = &update.bytes {
                deltas.push(AppWalDelta::Server(ServerDelta::Configuration(
                    ConfigurationEntry {
                        owner: binding.owner.clone(),
                        kind: kind.into(),
                        target: target.into(),
                        rev: revision + 1,
                        deleted: false,
                        value_bytes: Some(bytes.clone()),
                    },
                )));
                row_writes.rows_inserted += u64::from(revision == 0);
                row_writes.rows_updated += u64::from(revision > 0);
            }
        }
        let receipt = match mutation {
            OwnerMutation::ConfigurationCas {
                kind,
                target,
                expected_rev,
                deleted,
                value_bytes,
            } => {
                let k = format!("{}\0{kind}\0{target}", binding.owner);
                let cur_rev = self.configuration.get(&k).map_or(0, |c| c.rev);
                if cur_rev != expected_rev {
                    return Err(StoreError::Conflict("stale configuration rev".into()));
                }
                let next_rev = cur_rev + 1;
                deltas.push(AppWalDelta::Server(ServerDelta::Configuration(
                    ConfigurationEntry {
                        owner: binding.owner.clone(),
                        kind: kind.clone(),
                        target: target.clone(),
                        rev: next_rev,
                        deleted,
                        value_bytes,
                    },
                )));
                row_writes.rows_inserted += u64::from(cur_rev == 0);
                row_writes.rows_updated += u64::from(cur_rev > 0);
                OwnerReceipt {
                    object_id: format!("{kind}:{target}"),
                    committed_rev: next_rev,
                    outcome: if deleted { "deleted" } else { "updated" }.into(),
                    payload: OwnerOutcomePayload::None,
                }
            }
            OwnerMutation::TeamworkPut {
                entry,
                expected_rev,
                ..
            } => {
                let k = format!("{}\0{}", entry.owner, entry.team_id);
                let cur_rev = self.teamworks.get(&k).map_or(0, |t| t.rev);
                if cur_rev != expected_rev {
                    return Err(StoreError::Conflict("stale teamwork rev".into()));
                }
                let next_rev = cur_rev + 1;
                let mut stored = entry;
                stored.rev = next_rev;
                let team_id = stored.team_id.clone();
                deltas.push(AppWalDelta::Server(ServerDelta::Teamwork(stored)));
                row_writes.rows_inserted += u64::from(cur_rev == 0);
                row_writes.rows_updated += u64::from(cur_rev > 0);
                OwnerReceipt {
                    object_id: team_id.clone(),
                    committed_rev: next_rev,
                    outcome: if cur_rev == 0 { "created" } else { "updated" }.into(),
                    payload: if cur_rev == 0 {
                        OwnerOutcomePayload::GeneratedId { id: team_id }
                    } else {
                        OwnerOutcomePayload::None
                    },
                }
            }
            OwnerMutation::LibraryCreate {
                entry,
                bytes,
                max_user_entries,
                max_user_bytes,
                session_mount,
                project_mount,
            } => {
                let prepared = self.prepare_create_library_object_with_mounts(
                    entry,
                    bytes.as_deref(),
                    max_user_entries,
                    max_user_bytes,
                    session_mount.as_deref(),
                    project_mount.as_deref(),
                )?;
                let oid = prepared.value.object_id.clone();
                content_ops.extend(prepared.content_ops);
                deltas.extend(prepared.deltas);
                row_writes.rows_inserted += 1;
                OwnerReceipt {
                    object_id: oid.clone(),
                    committed_rev: 1,
                    outcome: "created".into(),
                    payload: OwnerOutcomePayload::GeneratedId { id: oid },
                }
            }
            OwnerMutation::LibraryCas {
                entry,
                bytes,
                quota_limit_bytes,
                expected_revision,
                request_hash: _,
            } => {
                let prepared = self.prepare_cas_library_object(
                    entry,
                    bytes.as_deref(),
                    quota_limit_bytes,
                    &expected_revision,
                )?;
                let oid = prepared.value.object_id.clone();
                let rev_n = library_revision_number(&prepared.value.revision);
                content_ops.extend(prepared.content_ops);
                deltas.extend(prepared.deltas);
                row_writes.rows_updated += 2;
                OwnerReceipt {
                    object_id: oid,
                    committed_rev: rev_n,
                    outcome: "updated".into(),
                    payload: OwnerOutcomePayload::None,
                }
            }
            OwnerMutation::LibraryDelete { object_id } => {
                let k = format!("{}\0{object_id}", binding.owner);
                let cur =
                    self.library_objects.get(&k).cloned().ok_or_else(|| {
                        StoreError::NotFound("library reference not found".into())
                    })?;
                let used = self.owners.get(&binding.owner).copied().unwrap_or(0);
                let next_bytes = project_library_delete_bytes(used, cur.logical_bytes);
                deltas.push(AppWalDelta::Server(ServerDelta::OwnerBytes {
                    owner: binding.owner.clone(),
                    bytes: next_bytes,
                }));
                deltas.push(AppWalDelta::Server(ServerDelta::LibraryObjectRemoved(k)));
                let suffix = format!("\0{object_id}");
                let owner_prefix = format!("{}\0", binding.owner);
                for mk in self
                    .library_mounts
                    .iter()
                    .filter(|m| m.starts_with(&owner_prefix) && m.ends_with(&suffix))
                    .cloned()
                    .collect::<Vec<_>>()
                {
                    deltas.push(AppWalDelta::Server(ServerDelta::LibraryMountRemoved(mk)));
                }
                row_writes.rows_deleted += 1;
                OwnerReceipt {
                    object_id,
                    committed_rev: 0,
                    outcome: "deleted".into(),
                    payload: OwnerOutcomePayload::None,
                }
            }
            OwnerMutation::LibraryMount {
                object_id,
                target_kind,
                target_id,
                mount,
            } => {
                let obj_k = format!("{}\0{object_id}", binding.owner);
                if !self.library_objects.contains_key(&obj_k) {
                    return Err(StoreError::NotFound("library reference not found".into()));
                }
                if mount && target_kind == "session" {
                    self.check_live(&binding.owner, &target_id, true)?;
                }
                let mk = format!("{}\0{target_kind}\0{target_id}\0{object_id}", binding.owner);
                if mount {
                    if !self.library_mounts.contains(&mk) {
                        deltas.push(AppWalDelta::Server(ServerDelta::LibraryMountAdded(mk)));
                        row_writes.rows_inserted += 1;
                    }
                } else if self.library_mounts.contains(&mk) {
                    deltas.push(AppWalDelta::Server(ServerDelta::LibraryMountRemoved(mk)));
                    row_writes.rows_deleted += 1;
                }
                OwnerReceipt {
                    object_id,
                    committed_rev: 0,
                    outcome: if mount { "mounted" } else { "unmounted" }.into(),
                    payload: OwnerOutcomePayload::None,
                }
            }
            OwnerMutation::TeamworkDelete {
                team_id,
                expected_rev,
                speakers,
                ..
            } => {
                let k = format!("{}\0{team_id}", binding.owner);
                let Some(existing) = self.teamworks.get(&k) else {
                    return Err(StoreError::NotFound("teamwork not found".into()));
                };
                let payload = prepare_teamwork_cleanup(
                    existing.team_session_id.clone(),
                    existing.rev,
                    expected_rev,
                    &existing.members_bytes,
                    speakers.as_ref(),
                )?;
                deltas.push(AppWalDelta::Server(ServerDelta::TeamworkRemoved(k)));
                row_writes.rows_deleted += 1;
                OwnerReceipt {
                    object_id: team_id,
                    committed_rev: 0,
                    outcome: "deleted".into(),
                    payload,
                }
            }
            OwnerMutation::ProjectReferencesSet {
                project_id,
                ref_ids,
            } => {
                let desired: BTreeSet<String> = ref_ids.into_iter().collect();
                for rid in &desired {
                    let obj_k = format!("{}\0{rid}", binding.owner);
                    if !self.library_objects.contains_key(&obj_k) {
                        return Err(StoreError::NotFound(format!(
                            "library reference {rid} not found"
                        )));
                    }
                }
                let prefix = format!("{}\0project\0{project_id}\0", binding.owner);
                let existing: Vec<String> = self
                    .library_mounts
                    .iter()
                    .filter(|m| m.starts_with(&prefix))
                    .cloned()
                    .collect();
                for mk in existing {
                    let rid = &mk[prefix.len()..];
                    if !desired.contains(rid) {
                        deltas.push(AppWalDelta::Server(ServerDelta::LibraryMountRemoved(mk)));
                        row_writes.rows_deleted += 1;
                    }
                }
                for rid in desired {
                    let mk = format!("{prefix}{rid}");
                    if !self.library_mounts.contains(&mk) {
                        deltas.push(AppWalDelta::Server(ServerDelta::LibraryMountAdded(mk)));
                        row_writes.rows_inserted += 1;
                    }
                }
                OwnerReceipt {
                    object_id: project_id,
                    committed_rev: 0,
                    outcome: "updated".into(),
                    payload: OwnerOutcomePayload::None,
                }
            }
        };
        deltas.push(AppWalDelta::Server(ServerDelta::Operation(
            OperationEntry {
                binding,
                phase: OperationPhase::Succeeded,
                rev: 1,
                result: None,
                result_expired: false,
                error_code: None,
                settled_commit: None,
                owner_receipt: Some(receipt.clone()),
                created_ms: now_ms,
                updated_ms: now_ms,
            },
        )));
        row_writes.rows_inserted += 1;
        Ok(PreparedCommit {
            value: receipt,
            replayed: false,
            row_writes,
            content_ops,
            deltas,
        })
    }
}
