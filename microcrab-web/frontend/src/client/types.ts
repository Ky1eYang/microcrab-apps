import type { NativeWireError } from "./failure";
import type { AccentPreset, ResolvedTheme, ThemePreference } from "./theme";
import type { LocalePreference, ResolvedLocale } from "../i18n/locale";
import type { BrowserAuthSession } from "./auth";
import type { Question } from "./client-tools";

export interface NativeModelSelection {
  provider_id: string;
  model: string;
  variant?: string | null;
}

export const MODEL_PROTOCOLS = [
  "openai-compatible",
  "openai",
  "openai-responses",
  "anthropic",
  "google",
  "systemone",
  "openai-decision",
  "google-decision",
] as const;

export type ModelProtocol = (typeof MODEL_PROTOCOLS)[number];

export function isDecisionProtocol(protocol?: string | null): boolean {
  return (
    protocol === "systemone" ||
    protocol === "openai-decision" ||
    protocol === "google-decision"
  );
}

export interface NativeModelCatalog {
  default_model_selection?: NativeModelSelection;
  metadata_status?: {
    fetched_at_ms: number | null;
    models: number;
    last_error: string | null;
    enabled: boolean;
    refresh_interval_secs: number;
  };
  items: {
    id: string;
    name: string;
    provider_id: string;
    protocol: ModelProtocol;
    variants: string[];
    context_window_tokens?: number | null;
  }[];
}

export type BrowserHostFlavor = "browser_sandbox";
export type ConversationHostFlavor = "browser_sandbox" | "android_sandbox";

export interface ModelOutputTokenBudget {
  configured: number;
  effective: number;
  cap_source: "provider" | "administrator_ceiling" | "administrator" | "owner" | "project" | "session" | null;
}

import type { SessionVaultWireState } from "./session-vault";

export interface NativeSession {
  /** Present only when an actual conversation Host grant exists. */
  host_flavor?: ConversationHostFlavor;
  kind?: "interactive" | "delegated" | "one_shot";
  parent_session_id?: string | null;
  agent_id?: string | null;
  depth?: number | null;
  interaction?: "persistent" | "return" | null;
  current_role?: "main_agent" | "sub_agent" | "both" | null;
  accepts_user_input?: boolean;
  id: string;
  title: string;
  project_id: string | null;
  status: "idle" | "running" | "faulted" | "closed";
  awaiting_interaction?: boolean;
  agent: string | null;
  /** Runtime-applied mode when the Server has scoped evidence. */
  mode: string | null;
  /** Creator configuration, distinct from an Agent's runtime choice. */
  configured_mode?: string | null;
  model: string;
  model_selection?: NativeModelSelection;
  functional_generate?: NativeModelSelection | null;
  delegate_generate?: NativeModelSelection | null;
  functional_decision?: NativeModelSelection | null;
  applied_model_selection?: NativeModelSelection | null;
  turn_model_selection?: NativeModelSelection | null;
  pending_model_change?: boolean;
  output_token_budget?: ModelOutputTokenBudget | null;
  created_at_ms: number;
  updated_at_ms: number;
  revision: number;
  archived: boolean;
  retry_ready?: boolean;
  agent_init_retry_required?: boolean;
  agent_initialization_deferred?: boolean;
  auto_compaction_retry_available?: boolean;
  retry_operation_id?: string | null;
  /** Workspace reachability when the host/backend reports it. */
  reachable?: boolean | null;
  /** Optional encrypted vault envelope and public surrogate metadata. */
  vault?: SessionVaultWireState;
}
export interface NativeToolDiagnostic {
  code: string;
  layer: string;
  phase: string;
  effects: string;
  operation_effects?: string | null;
  message?: string;
  reason?: string | null;
  user_reason?: string | null;
  json_line?: number | null;
  json_column?: number | null;
  evidence_id?: string | null;
  retryable?: boolean;
  operation?: string | null;
  requested_timeout_ms?: number | null;
  effective_timeout_ms?: number | null;
  elapsed_ms?: number | null;
  limit_owner?: string | null;
  causes?: string[];
}
export interface NativeExecutionOutput {
  channels: string[];
  bytes: number;
  start_cursor: number;
  end_cursor: number;
  closed: boolean;
}
export interface NativeExecutionOutputPage {
  execution_id: number;
  chunks: {
    channel: string | null;
    content: string;
    cursor: number;
    next_cursor: number;
  }[];
  cursor: number;
  next_cursor: number;
  end_cursor: number;
  start_cursor: number;
  closed: boolean;
  revision: number;
}
export interface NativeExecutionContentPage {
  source_hash: string | null;
  session_id: string;
  execution_id: number;
  call_id: string;
  field: "arguments" | "result";
  content: string;
  cursor: number;
  next_cursor: number;
  end_cursor: number;
  revision: number;
  available: boolean;
}
export type ToolPresentation = "message-receipt" | "reference" | "plugin-artifact";

export interface NativeExecution {
  presentation?: ToolPresentation;
  subject?: PermissionRequest["subject"];
  delegate_child?: { session_id: string; target: string } | null;
  output_availability?: "none" | "retained" | "released";
  arguments_available?: boolean;
  result_available?: boolean;
  capabilities?: { input: boolean };
  execution_id: number;
  session_id: string;
  call_id: string;
  operation_id?: string;
  epoch?: number;
  turn?: number;
  round?: number;
  tool: string;
  agent: string;
  mode: string | null;
  status:
    | "running"
    | "waiting"
    | "cancelling"
    | "succeeded"
    | "failed"
    | "cancelled"
    | "interrupted";
  failure?: {
    kind: "failed" | "timeout" | "cancelled";
    code: string;
    message: string;
    retryable: boolean;
  };
  diagnostic?: NativeToolDiagnostic;
  output?: NativeExecutionOutput;
  started_at_unix_ms?: number;
  elapsed_ms?: number;
  result?: string;
}
export interface NativePart {
  type: "text" | "image";
  text?: string;
  media_type?: string | null;
  source_omitted?: boolean;
  source?:
    | { type: "data"; media_type: string; data: number[] }
    | { type: "attachment"; attachment_id: string }
    | { type: "url"; url: string };
}
export interface NativeAttachmentPart {
  type: "attachment";
  attachment_type: "audio" | "video" | "binary";
  media_type: string;
  data: readonly number[];
}
export interface HistoryPosition {
  epoch: number;
  turn: number;
  round: number;
}
export type NativeInputSource =
  | "framework"
  | { agent: { agent_id: string; exchange?: { exchange_id: string; intent: "send" | "reply" } } }
  | { external: { identity: string } };

export type DisplayExecutionStatus = "failed" | "cancelled" | "interrupted";
export interface DisplayExecutionCertificate {
  id: number;
  status?: DisplayExecutionStatus;
}

export interface NativeMessage {
  /** Exact trusted submission admission certificate; absent in historical bytes. */
  submission_operation_id?: string;
  canonical_source_id?: string;
  /** Server-observed completion for this exact admitted Assistant response. */
  response_completed_at_ms?: number;
  /** Display-only usage for this exact selected assistant response; absent means unknown. */
  usage?: NativeUsage | null;
  content_truncated?: boolean;
  compaction?: {
    id: string;
    epoch: number;
    summary: string;
    message_id: string;
    summary_truncated?: boolean;
  };
  source?: NativeInputSource;
  content_omitted?: boolean;
  client_invocation_id?: string | null;
  position?: HistoryPosition | null;
  id: string;
  role: "user" | "assistant" | "tool";
  text: string | null;
  parts: (NativePart | NativeAttachmentPart)[];
  tool_calls: {
    id: string;
    name: string;
    arguments: unknown;
    builtin?: "delegate" | null;
    presentation?: ToolPresentation;
    /** Display certificate for this exact selected call in the owning Session. */
    execution_id?: number;
    execution_status?: DisplayExecutionStatus;
  }[];
  /** Tool result display certificate, including its owner and admitted call slot. */
  execution_id?: number;
  execution_status?: DisplayExecutionStatus;
  execution_session_id?: string;
  execution_call_source_id?: string;
  execution_call_index?: number;
  tool_builtin?: "delegate" | null;
  presentation?: ToolPresentation;
  call_id?: string;
  tool_name?: string;
}
export interface NativeChildSummary {
  agent_id?: string | null;
  depth?: number | null;
  interaction?: "persistent" | "return" | null;
  parent_session_id?: string | null;
  current_role?: "main_agent" | "sub_agent" | "both" | null;
  accepts_user_input?: boolean;
  id: string;
  name: string;
  status: string;
  availability: "persisted" | "pending" | "unavailable";
  editable?: boolean;
  controlling_session_id?: string;
  history_path?: string;
}
export interface NativeChildren {
  parent_session_id: string;
  children: NativeChildSummary[];
  next_cursor: string | null;
  limit: number;
}
export interface NativeChildDetail extends NativeChildSummary {
  display?: NativeSnapshot["display"];
  /** Client-only display hydration; never serialized into a model message. */
  display_blocks?: NativeDisplayBlockSlice[];
  display_coverage?: "available" | "missing" | "unavailable";
  history_view?: NativeHistoryView;
  parent_session_id: string;
  messages: NativeMessage[];
  next_cursor: number | null;
  messages_truncated: boolean;
  receipt: Record<string, unknown> | null;
  usage: unknown;
  executions: NativeExecution[];
  executions_truncated?: boolean;
  history: unknown;
}
export interface ConditionalConfirmationContext {
  claim: string;
  reason: string;
}
export interface PermissionRequest {
  presentation?: ToolPresentation;
  phase?: "waiting_user" | "review_grace";
  controller_id?: number;
  owning_session_id?: string;
  review?: { action: "allow" | "deny"; reason: string };
  confirmation?: ConditionalConfirmationContext;
  request_id: string;
  parent_session_id: string;
  session_id: string;
  call_id: string;
  agent: string;
  mode: string;
  tool: string;
  subject?:
    | { kind: "tool" }
    | {
        kind: "agent_init";
        component: string;
        generation: number;
        attempt: number;
      }
    | {
        kind: "agent_lifecycle";
        component: string;
        event: string;
      };
  arguments: unknown;
  revision: number;
  created_at_ms: number;
  expires_at_ms: number;
}
export interface PermissionSettled {
  request_id: string;
  parent_session_id: string;
  session_id?: string;
  call_id?: string;
  revision?: number;
  agent?: string;
  mode?: string;
  tool?: string;
  owning_session_id?: string;
  controller_id?: number;
  responder_socket?: string | null;
  decision: "allow" | "deny";
  source?: "user" | "review" | "unavailable" | "cancelled" | "timeout";
  review_reason?: string | null;
  reason?: string | null;
  user_reason?: string | null;
  remembered?: boolean;
}
export interface DelegatedGrant {
  grant_id: string;
  delegate_call_id: string;
  child_session_id: string;
  target_agent: string;
  target_mode: string;
  project_id?: string | null;
  parent_controller_id: number;
  parent_revision: number;
  rules: Permission[];
  revoked: boolean;
}
export interface ChildPermissionProjection {
  revision: number;
  editable: boolean;
  controlling_session_id: string;
  parent_session_id: string;
  child_id: string;
  agent: string;
  mode?: string | null;
  interaction?: "persistent" | "return" | null;
  status: string;
  effective_permissions: {
    inherited?: Record<string, unknown> | null;
    overrides: Permission[];
    active_delegated_grants: DelegatedGrant[];
  };
  inherited_rules?: Record<string, unknown> | null;
  user_overrides: Permission[];
  delegated_grants: DelegatedGrant[];
  recorded_decisions: PermissionSettled[];
}
export interface ChildStatusEvent {
  parent_session_id: string;
  controlling_session_id?: string;
  child_id: string;
  name?: string;
  target?: string;
  execution_id?: number;
  call_id?: string;
  status: string;
  interaction?: "persistent" | "return" | null;
  mode?: string | null;
  accepts_user_input?: boolean;
  editable?: boolean;
  history_path?: string;
}
export interface PermissionRequests {
  decisions?: PermissionSettled[];
  parent_session_id: string;
  requests: PermissionRequest[];
  interactive_ask: boolean;
  remembered_grants: false;
  executor_connected: boolean;
  server_now_ms?: number;
}
export interface PermissionRequestView extends PermissionRequest {
  disabled: boolean;
  observer: boolean;
  submitting: boolean;
  canAlwaysAllow?: boolean;
  serverClockOffsetMs?: number;
  localDeadlineMs?: number;
}
export interface RoundLimitRequest {
  request_id: string;
  parent_session_id: string;
  session_id: string;
  epoch: number;
  turn_id: string;
  /** Which renewable consumption checkpoint asked. */
  kind: "rounds" | "tool_calls" | "context_bytes";
  /** Used quantity in the unit named by `kind`. */
  used: number;
  /** Additional quantity a Continue decision grants. */
  block: number;
  created_at_ms: number;
}
export interface RoundLimitRequests {
  parent_session_id: string;
  requests: RoundLimitRequest[];
  executor_connected: boolean;
}
export interface RoundLimitRequestView extends RoundLimitRequest {
  disabled: boolean;
  observer: boolean;
  submitting: boolean;
}
export type PermissionAction = "allow" | "ask" | "deny";
export interface PermissionMatcher {
  kind: "exact" | "glob" | "regex";
  value: string;
}
export interface ArgumentPredicate {
  pointer: string;
  matcher: PermissionMatcher;
}
export interface Permission {
  agent?: string | null;
  mode?: string | null;
  tool?: PermissionMatcher | null;
  args?: ArgumentPredicate[];
  action: PermissionAction;
}
export type CompiledToolPolicy =
  | { kind: "static"; action: PermissionAction }
  | {
      kind: "conditional";
      branches: {
        args: ArgumentPredicate[];
        action: PermissionAction;
        source?: string;
      }[];
      default_action: PermissionAction;
    }
  | { kind: "all_of"; policies: CompiledToolPolicy[] };
export interface PermissionOwner {
  controller: number;
  revision: number;
  agent: string;
  mode: string;
}
export type CompiledToolPolicyRow = CompiledToolPolicy & {
  tool: { kind: "exact"; value: string };
  owners?: PermissionOwner[];
};
export interface SessionPermissionConfig {
  overrides: Permission[];
  review: boolean;
  agent?: string;
  mode?: string;
  defaults?: Permission[];
  provider_defaults?: Permission[];
}
export interface SessionToolInventory {
  agent: string;
  modes: {
    name: string;
    current: boolean;
    tools: {
      name: string;
      description: string;
      parameters?: unknown;
      [key: string]: unknown;
    }[];
    policy: SessionPermissionConfig;
    compiled: CompiledToolPolicyRow[];
    /** Optional controller/revision evidence; never used as local authority. */
    owners?: {
      controller: number;
      revision: number;
      agent: string;
      mode: string;
    }[];
  }[];
}
export interface PolicySnapshot {
  revision: number;
  config: SessionPermissionConfig;
  tool_inventory?: SessionToolInventory;
}
export interface NativeOperation {
  version: number;
  id: string;
  session_id: string;
  owner: string;
  method: string;
  payload_hash: string;
  status:
    | "accepted"
    | "running"
    | "applied"
    | "rejected"
    | "recovery_pending"
    | "completed"
    | "cancelled"
    | "failed"
    | "interrupted"
    | "unknown";
  result: unknown;
  revision: number;
  created_at_ms: number;
  updated_at_ms: number;
}
export interface ComposerImage {
  id: string;
  name: string;
  mediaType: string;
  data?: number[];
  file?: File;
  attachment?: { id: string; sessionId: string; bytes?: number };
  previewUrl: string;
}
export interface NativeCompaction {
  id: string;
  epoch: number;
  summary: string;
  message_id: string;
  instruction?: string;
  created_at_ms?: number;
}
export interface CompactLifecycle {
  operation_id: string;
  status: "running" | "completed" | "failed" | "cancelled";
  summary?: string;
  error?: { code: string; message: string };
}
export interface NativeUsage {
  input_tokens?: number | null;
  output_tokens?: number | null;
  reasoning_tokens?: number | null;
  cache_read_tokens?: number | null;
  cache_write_tokens?: number | null;
  total_tokens?: number | null;
  uncached_input_tokens?: number | null;
  non_reasoning_output_tokens?: number | null;
  samples?: number;
  [key: string]: unknown;
}
export interface NativeReportedCache {
  scope: "reported_samples";
  attempted_samples: number;
  paired_samples: number;
  input_tokens: number | null;
  cache_read_tokens: number | null;
  cache_hit_rate: number | null;
}
export interface NativeStatistics {
  context: {
    scope: "current_selected_context";
    provenance: "context_budget_json_v1";
    epoch: number;
    pending_epoch: boolean;
    bytes: number;
    limit_bytes: number;
    remaining_bytes: number;
    categories: Record<
      | "system"
      | "tools"
      | "state"
      | "user"
      | "assistant"
      | "tool_result"
      | "framing",
      number
    >;
    counts: {
      items: number;
      tool_definitions: number;
      pending_tool_calls: number;
      state_frames: number;
      user_messages: number;
      assistant_messages: number;
      tool_results: number;
      tool_calls: number;
      turns: number | null;
      steps: number;
    };
    fingerprint: string;
  };
  activity: {
    scope: "selected_context_history";
    turns: number | null;
    steps: number;
    tool_calls: number;
    execution?: {
      active: boolean;
      started_at_ms: number | null;
      ended_at_ms: number | null;
      elapsed_ms: number | null;
    };
    operation: {
      id: string;
      kind: string;
      status: string;
      started_at_ms: number;
      ended_at_ms: number | null;
      elapsed_ms: number | null;
    } | null;
  };
  usage: {
    scope: "append_only_consumption";
    main: NativeUsage;
    aggregate: NativeUsage;
    main_cache_hit_rate: number | null;
    aggregate_cache_hit_rate: number | null;
    main_reported_cache?: NativeReportedCache;
    aggregate_reported_cache?: NativeReportedCache;
  };
  provider: {
    scope: "latest_main_provider_attempt";
    latest_prompt: {
      request_hash: string;
      call_id: string;
      epoch: number;
      turn: number | null;
      round: number | null;
      input_tokens: number | null;
      started_at_ms: number | null;
      ended_at_ms: number | null;
      freshness: "current" | "stale" | "unknown";
      freshness_reason: string;
    } | null;
    timing: {
      request_hash: string;
      call_id: string;
      started_at_ms: number | null;
      ended_at_ms: number | null;
      elapsed_ms: number | null;
      generation_ms: number | null;
      first_token_ms: number | null;
      output_tokens: number | null;
      tokens_per_second: number | null;
      rate_basis: "request_average" | "generation_interval" | null;
      timing_source?: "transport_stream" | null;
      request_tokens_per_second?: number | null;
    } | null;
    audit_sequence: number | null;
    available: boolean;
  };
  model: {
    context_window_tokens: number | null;
    measured_headroom_tokens: number | null;
    headroom_reason: string;
  };
}
export interface NativeInbox {
  inbox_id?: string;
  items: {
    id: number;
    revision?: number;
    claimed?: boolean;
    mode: "queue" | "steer";
    submission_operation_id?: string;
    input: { parts: NativePart[]; variables?: unknown };
  }[];
  paused: boolean;
  active: boolean;
}
/** Bounded display-only evidence owned by a selected failed operation receipt. */
export interface NativePartialOutput {
  call_id: string;
  epoch: number;
  turn: number | null;
  round: number | null;
  text?: string;
  reasoning?: string;
  truncated?: boolean;
  display_ref?: { attempt_id: string; high_water: number };
}
export interface NativeHistoryView {
  lineage: string;
  epoch: number;
  message_count: number;
  start_cursor: number;
  end_cursor: number;
  turns: {
    epoch: number;
    turn: number;
    tool_calls: number;
    ordinary_tool_calls: number;
    delegate_calls: number;
    usage?: {
      input_tokens: number | null;
      output_tokens: number | null;
      audit_sequence: number | null;
    };
  }[];
}
export interface NativeDisplayObservation {
  phase: string;
  call_id: string;
  epoch: number;
  turn: number | null;
  round: number | null;
  subagent?: string | null;
  operation_id?: string;
  text?: string;
  reason?: string;
  /** Only display_binding certifies this clock; deltas and validation do not. */
  response_completed_at_ms?: number;
  [key: string]: unknown;
}
export interface NativeDisplayRecord {
  sequence: number;
  attempt_id: string;
  event: NativeDisplayObservation;
}
export interface NativeDisplayBlockSlice {
  block: import("./display-graph").DisplayBlockIdentity;
  message_id: string | null;
  offset: number;
  total_bytes: number;
  text: string;
  revision: number;
  stamp: {
    call_id?: string;
    operation_id?: string;
    epoch?: number;
    turn?: number;
    round?: number;
    tool_name?: string;
    tool_id?: string;
  } | null;
}
export interface NativeDisplayBlockPage {
  history_lineage: string;
  coverage: "available" | "preparing" | "unavailable";
  blocks: NativeDisplayBlockSlice[];
  next_cursor: { block_id: string; offset: number } | null;
  messages?: Record<string, NativeDisplayMessageEvidence> | null;
}
export type NativeDisplayMessageEvidence = Partial<Pick<NativeMessage,
  "canonical_source_id" | "response_completed_at_ms" | "submission_operation_id" |
  "execution_id" | "execution_session_id" | "execution_call_source_id" |
  "execution_call_index" | "execution_status"
>> & {
  calls?: { slot: number; call_id: string; execution_id: number;
    execution_status?: NativeMessage["execution_status"] }[];
};
export interface DisplayReplayAttempt {
  event: NativeDisplayObservation;
  chunks: Record<number, string>;
  offsets?: Record<number, number>;
  reasoningBytes?: number;
  terminal?: "validated" | "invalidated";
  terminalSequence?: number;
  firstSequence: number;
}
export interface DisplayReplayState {
  /** Contiguous committed scan coverage, including intentionally filtered rows. */
  watermark: number;
  sessionId: string;
  lineage?: string;
  seen: Record<number, true>;
  attempts: Record<string, DisplayReplayAttempt>;
}
export interface HistoryTransition {
  operation_id: string;
  expected_checkpoint_id: string;
  committed_checkpoint_id: string;
  direction: "undo" | "redo";
  previous_lineage: string;
  lineage: string;
  retained_message_id?: string | null;
}
export interface SlashArgSpec {
  name: string;
  description: string;
  required?: boolean;
}

export interface SlashCatalogEntry {
  name: string;
  canonical_name: string;
  owner: "server" | "agent";
  agent_id?: string | null;
  description: string;
  usage: string;
  args?: SlashArgSpec[];
  allow_while_busy: boolean;
}

export interface SlashInvocationInput {
  command: string;
  raw_args: string;
}

export interface SlashControlOutputReceipt {
  command: string;
  raw_args: string;
  output: string;
  visibility: "recorded" | "ephemeral";
  rejected: boolean;
}

export interface SlashSettlementReceipt {
  epoch_id: number;
  turn_id: number;
  command: string;
  raw_args: string;
  output: string;
  visibility: "recorded" | "ephemeral";
  rejected: boolean;
  llm_calls: number;
  tokens_used: number;
  invocations?: SlashInvocationInput[];
  control_outputs?: SlashControlOutputReceipt[];
}

export interface NativeSnapshot {
  history_transition?: HistoryTransition | null;
  history_recovery_error?: {
    code: string;
    stage: string;
    format?: number;
    required_format?: number;
  } | null;
  display?: {
    high_water: number;
    coverage: "available" | "missing" | "unavailable";
  };
  history_view?: NativeHistoryView;
  /** Local reconciliation marker; never provider or canonical Context data. */
  history_gap?: boolean;
  inbox?: NativeInbox;
  restored_input?: { message_id: string; parts: NativePart[] };
  statistics?: NativeStatistics;
  compactions?: NativeCompaction[];
  session: NativeSession;
  messages: NativeMessage[];
  messages_truncated?: boolean;
  next_cursor?: number | null;
  permission: PolicySnapshot;
  operations: NativeOperation[];
  /** Retained invocation history; independent of current model-facing State. */
  executions?: NativeExecution[] | null;
  executions_omitted?: boolean;
  executions_truncated?: boolean;
  superseded_failure_operation_ids?: string[];
  history: unknown;
  history_available?: { undo: boolean; redo: boolean } | null;
  travel_failure?: TravelFailureRecord | null;
  usage: unknown;
  state?: unknown;
  state_omitted?: boolean;
  client_tools?: unknown;
  slash_catalog?: SlashCatalogEntry[];
}

export interface MutationInvocation {
  epoch_id: number;
  turn_id: number;
  round_id: number;
  call_id: string;
  tool_name: string;
}

export interface HostEffectReceipt {
  sequence: number;
  kind: string;
  paths: string[];
  status: "committed" | "partial_move" | "failed" | "uncertain";
  version?: string | null;
  bytes: number;
  source_removed?: boolean;
  destination_written?: boolean;
  diagnostic?: string | null;
}

export interface TravelFailureRecord {
  operation_id: string;
  direction: "undo" | "redo";
  expected_head: string;
  target_head: string;
  failed_invocation: MutationInvocation;
  last_verified_step?: number | null;
  known_effects?: HostEffectReceipt[];
  uncertain_effects?: HostEffectReceipt[];
  failure_code: string;
  failure_message: string;
}
export interface ControlModelEvent {
  phase:
    | "started"
    | "reasoning_delta"
    | "deciding"
    | "settled"
    | "failed"
    | "cancelled";
  call_id: string;
  kind?: "decision" | "generate";
  backend?: "native" | "generated";
  model?: string | null;
  question_ids?: string[];
  operation_id?: string | null;
  text?: string;
  outcome?: string | null;
  elapsed_ms?: number | null;
}

export interface ControlModelActivity {
  callId: string;
  phase: "waiting" | "thinking" | "deciding";
  kind: "decision" | "generate";
  backend?: "native" | "generated";
  model?: string | null;
  operationId?: string | null;
  thinking: string;
  startedAt: number;
}

/** Closed wire vocabulary matching server manager/hub.rs SessionRuntimeEvent.
 * Payloads without a frontend DTO remain unknown, as the server owns their facts. */
export type SessionEventFrame =
  | { event: "session.meta"; data: Partial<NativeSnapshot> }
  | { event: "blocks.page"; data: import("./increments").BlocksEvent }
  | { event: "blocks.upsert"; data: import("./increments").BlocksEvent }
  | {
      event: "history.reset";
      data: { lineage?: string; epoch?: number; reason?: string };
    }
  | { event: "session"; data: NativeSession }
  | { event: "turn"; data: NativeOperation }
  | { event: "tool"; data: Record<string, unknown> }
  | { event: "model_observation"; data: NativeDisplayObservation }
  | { event: "control_model"; data: ControlModelEvent }
  | { event: "display.dirty"; data: { attempt_id?: string | null } }
  | { event: "display.unavailable"; data: unknown }
  | { event: "executions.updated"; data: { items: NativeExecution[] } }
  | { event: "statistics.updated"; data: NativeStatistics }
  | { event: "compaction"; data: CompactLifecycle }
  | { event: "permission.requested"; data: { request: PermissionRequest } }
  | { event: "permission.updated"; data: { request: PermissionRequest } }
  | {
      event: "permission.settled";
      data: PermissionSettled;
    }
  | { event: "client_tools.lease_changed"; data: { executor_connected: boolean } }
  | { event: "round_limit.requested"; data: { request: RoundLimitRequest } }
  | {
      event: "round_limit.settled";
      data: {
        request_id: string;
        parent_session_id?: string;
      };
    }
  | {
      event: "client_tool.requested";
      data: { call: import("./client-tool-controller").ClientInvocation };
    }
  | {
      event: "client_tool.prepared";
      data: { call: import("./client-tool-controller").ClientInvocation };
    }
  | {
      event: "client_tool.paused";
      data: { call: import("./client-tool-controller").ClientInvocation };
    }
  | {
      event: "client_tool.settled";
      data: { call: import("./client-tool-controller").ClientInvocation };
    }
  | {
      event: "client_tool.cancel_requested";
      data: { call: import("./client-tool-controller").ClientInvocation };
    }
  | { event: "audit.available"; data: unknown }
  | { event: "child.display.available"; data: unknown }
  | { event: "child.display.unavailable"; data: unknown }
  | { event: "child.status"; data: ChildStatusEvent }
  | { event: "child.permission.updated"; data: ChildPermissionProjection }
  | { event: "host_detached"; data: { readiness?: NativeHostReadiness } }
  | { event: "host_connection"; data: unknown }
  | {
      event: "session.slash_catalog_updated";
      data: { items: SlashCatalogEntry[] };
    }
  | {
      event: "resync_required";
      data: {
        reason:
          | "slow_consumer"
          | "receipt_publication_failed"
          | "snapshot_failed"
          | "inbox_receipt_failed"
          | "inbox_snapshot_failed"
          | "naming_receipt_failed";
      };
    };

export type NativeEvent = SessionEventFrame & {
  v: 1;
  type: "event";
  subscription_id: string;
  generation: string;
  sequence: number;
  session_id: string;
};
export interface NativeSessionList {
  items: NativeSession[];
  unavailable: { id: string; reason: string }[];
  complete: boolean;
}
/** Owner-list notifications belong exclusively to the global socket. */
export type NativeOwnerEvent = {
  v: 1;
  type: "event";
  subscription_id: string;
  generation: string;
  sequence: number;
  session_id: string;
} & (
  | {
      event: "sessions.changed";
      data:
        | { op: "upsert"; session: NativeSession }
        | { op: "remove"; session_id: string; state?: string }
        | {
            op: "unavailable";
            session_id: string;
            error: {
              code: "session_configuration_unavailable";
              message: string;
            };
          };
    }
  | {
      event: "session.cleanup_failed";
      data: { session_id: string; stage: string; cause: unknown };
    }
  | { event: "resync_required"; data: { reason: string } }
);
export interface NativeSubscription {
  subscription_id: string;
  generation: string;
  sequence: number;
  snapshot: NativeSnapshot;
  pending?: {
    permissions?: PermissionRequests | null;
    round_limits?: RoundLimitRequests | null;
  } | null;
  resume?: { mode: "fresh" | "reset" };
}
export interface Capabilities {
  protocol: number;
  build?: { version?: string; sha256?: string | null };
  methods: string[];
  features: Record<string, unknown>;
  limits: Record<string, number>;
}
export interface NativeProject {
  id: string;
  name: string;
  root: string;
  host_id?: string;
  workspace_id?: string;
  host_connected?: boolean;
  provisional?: boolean;
  status?: "online" | "offline" | string;
}
export interface AgentPromptOverrides {
  compact?: string;
  auto_compact?: string;
  rename?: string;
  action_review?: string;
}
export type PromptTemplateSource = "default" | "agent" | "session";
export interface PromptProvenance {
  compact: PromptTemplateSource;
  auto_compact: PromptTemplateSource;
  rename: PromptTemplateSource;
  action_review: PromptTemplateSource;
}
export interface AgentInfo {
  component?: string;
  name: string;
  modes: {
    name: string;
    description?: string;
    prompt?: string;
    [key: string]: unknown;
  }[];
  prompt_overrides?: AgentPromptOverrides;
  [key: string]: unknown;
}
export interface ModelChoice {
  id: string;
  name: string;
  providerId: string;
  /** Current catalog metadata; historical requests retain their own route evidence. */
  protocol?: ModelProtocol;
  contextWindowTokens?: number | null;
  variant?: string | null;
  variants: string[];
}
export interface DraftWorkspace {
  kind: BrowserHostFlavor | "local" | "remote" | "direct-remote";
  path?: string;
  host?: string;
  label?: string;
  endpoint?: any;
  projectId?: string;
}
export interface SessionWorkspace {
  root?: string;
  kind?: string;
  host?: string;
  port?: number;
  user?: string;
}
export interface SessionView {
  hostFlavor?: ConversationHostFlavor;
  kind?: "interactive" | "delegated" | "one_shot";
  id: string;
  title: string;
  parentID?: string | null;
  projectID: string | null;
  directory?: string | null;
  workspacePath?: string;
  hostKind?: string;
  reachable?: boolean | null;
  status: string;
  awaitingInteraction?: boolean;
  agent?: string;
  mode?: string | null;
  model?: { id: string; providerId?: string; variant?: string | null } | null;
  appliedModelSelection?: NativeModelSelection | null;
  turnModelSelection?: NativeModelSelection | null;
  pendingModelChange?: boolean;
  outputTokenBudget?: ModelOutputTokenBudget | null;
  revision?: number;
  archived?: boolean;
  time?: { created?: number | null; updated?: number | null } | null;
  queueDepth?: number;
  lastActiveAt?: number;
  workspace?: SessionWorkspace;
  clientWorkspace?: { source?: string } | null;
  hostLease?: { status?: string } | null;
}
export interface QueuedItem {
  inboxId?: string;
  revision?: number;
  claimed?: boolean;
  input?: { parts: NativePart[]; variables?: unknown };
  id: string;
  sessionID: string;
  prompt: string;
  displayPrompt?: string;
  mode: "queue" | "steer";
  parts: NativePart[];
  createdAt?: number;
}
export interface BoardState {
  role: string;
  name: string;
  prefix: string;
  keyId: string;
  version: string;
  note: string;
  keys: unknown[];
  status: unknown;
  sessions: unknown[];
  audit: unknown[];
  revealed: unknown;
}
export interface PreviewIdentity {
  truncated?: boolean;
  key: string;
  operationId?: string;
  callId?: string;
  epoch?: number;
  turn?: number;
  round?: number;
  userMessageId: string;
  assistantOrdinal: number;
  canonicalMessageId?: string;
  toolIndex?: number;
}
export interface BlockAttachment {
  partId?: string;
  name?: string;
  mime?: string;
  marker?: string;
  url?: string;
  fallbackUrl?: string;
  sourceOmitted?: boolean;
}
export interface BlockTool {
  id?: string;
  name?: string;
  presentation?: ToolPresentation;
  builtin?: "delegate";
  status?: string;
  title?: string | null;
  // Intentionally flexible: carries tool-specific JSON arguments across arbitrary plugins and builtins.
  input?: any;
  callId?: string;
  childSessionId?: string | null;
  childTarget?: string | null;
  childBinding?: "execution" | "legacy";
  startedMs?: number | null;
  endedMs?: number | null;
  pending?: boolean;
}
export interface BlockPayload {
  source?: NativeInputSource;
  toolPresentation?: ToolPresentation;
  failure?: NativeWireError;
  text: string;
  bytes?: number[] | string;
  mime?: string;
  formatHint?: string;
  attachments?: BlockAttachment[];
  mediaAttachments?: readonly (NativeAttachmentPart & { partIndex: number })[];
  // Tool and provider payloads are schema-variable JSON values inspected at render time.
  structured?: any;
  content?: any[];
  outputPaths?: string[];
  providerMetadata?: any;
  observedToolOutcome?: string;
  stopReason?: string | { reason?: string; detail?: unknown } | null;
  question?: PendingQuestion | QuestionIdentity;
  tool_call_id?: string;
  auditScope?: { parentId: string; childId: string };
  auditIdentity?: string;
  auditTimingKey?: string;
  auditEpoch?: number;
  auditResponseOmitted?: boolean;
  auditSequence?: number;
  auditTurn?: number | null;
  auditAssistant?: string;
  auditStatus?: string;
  auditTimelineAt?: number;
  auditToolOutcome?: string;
  auditSelector?: Record<string, unknown>;
  auditSchemaSelector?: Record<string, unknown>;
}
export interface Block {
  submissionStatus?: "submitting" | "admitted" | "unknown";
  position?: HistoryPosition | null;
  preview?: PreviewIdentity;
  id: string;
  sessionId?: string;
  messageId: string;
  canonicalSourceId?: string;
  partId?: string;
  clientInvocationId?: string | null;
  callId?: string;
  /** Canonical call slot, independent of any presentation or provider ID. */
  toolCallIndex?: number;
  /** Label only; does not authorize runtime lookup, hydration, or actions. */
  displayExecutionId?: number;
  displayExecutionStatus?: DisplayExecutionStatus;
  /** Exact assistant occurrence certified by a canonical tool result. */
  resultExecutionCall?: { sourceId: string; index: number };
  displayIncomplete?: boolean;
  displayWindowHidden?: boolean;
  /** A canonical fallback may still be replaced by a live display producer. */
  displayBindingPending?: boolean;
  displayGraphId?: string;
  displaySegmentIds?: string[];
  displaySourceIds?: string[];
  displayAttemptId?: string;
  canonicalContent?: Record<string, NativeExecutionContentPage>;
  failureAfterMessageId?: string;
  operationId?: string;
  temporary?: boolean;
  role: string;
  kind: string;
  isCompact?: boolean;
  executionId?: number;
  execution?: NativeExecution;
  validated?: boolean;
  compaction?: NativeMessage["compaction"];
  tool?: BlockTool | null;
  payload: BlockPayload;
  stream: string;
  fold?: string;
  startedMs?: number | null;
  endedMs?: number | null;
  responseAdmission?: "admitted" | "preview";
  /** Display-only; never derived from the generic block or operation clocks. */
  responseCompletedAtMs?: number;
  auditSelector?: Record<string, unknown>;
}
/** Durable scope is required; position may be absent while its history witness is in flight. */
export interface QuestionIdentity {
  id: string;
  sessionId: string;
  parentSessionId?: string;
  callId?: string;
  epoch?: number;
  turnId?: number | null;
  roundId?: number | null;
  createdAt?: number;
}
export interface PendingQuestion extends QuestionIdentity {
  questions: Question[];
  secret?: import("./client-tools").SecretRequest;
  deadline: number;
  blockingMode: "blocking" | "deferred";
  paused: boolean;
  observer: boolean;
  awaitingConfirmation: boolean;
  /** Cleanup request revokes preview resources before the terminal receipt. */
  imageRevoked?: boolean;
  disabled: boolean;
}
export interface Transcript {
  settledReasoning?: Map<string, NativeDisplayBlockSlice>;
  settledReasoningSession?: string;
  /** Presentation revocation only; independent from transport/permission epochs. */
  historyResetRevision?: number;
  turnLifecycle?: {
    sessionId: string;
    operations: Record<string, "active" | "terminal">;
    activeOperationIds: string[];
    completionRevision: number;
  };
  displayGraph?: import("./display-graph").DisplayGraphState;
  /** Times from the current canonical window, keyed by exact source and message. */
  canonicalResponseTimes?: ReadonlyMap<string, number | undefined>;
  /** Selected canonical call certificates, shared with bound graph rows. */
  displayExecutionCertificates?: ReadonlyMap<string, DisplayExecutionCertificate>;
  displayReplay?: DisplayReplayState;
  displayCoverage?: "available" | "missing" | "unavailable";
  displayApiBase?: string;
  displayWindowBounded?: boolean;
  displayWindowSources?: string[];
  historyView?: NativeHistoryView;
  historyGap?: boolean;
  historyTruncated?: boolean;
  /** A stop was requested; the composer is input-ready while it settles. */
  interrupting?: boolean;
  blocks: Block[];
  sessionStatus: string | null;
  connected: boolean;
  pendingPermission: { requests: PermissionRequestView[] } | null;
  pendingQuestions: PendingQuestion[];
  agent: string | null;
  model: { id: string; providerId?: string; variant?: string | null } | null;
  compactionActive: boolean;
  slashPending?: boolean;
  pendingSlashOps?: string[];
  controlModelActivity?: ControlModelActivity | null;
  todos: unknown[];
  executionRows?: NativeExecution[];
  inboxId?: string;
  inboxPaused?: boolean;
  inboxActive?: boolean;
  queue: QueuedItem[];
  steer: QueuedItem[];
  usage: unknown;
  turnStartTime: number | null;
  turnFolds: Record<string, string>;
  roundFolds: Record<string, string>;
  roundAccordion: Record<string, number>;
  revertedForward: string[];
  revertBoundaryMessageId: string | null;
  revertDiffFiles: unknown[];
  revertedCount: number;
  messageShells: Record<string, unknown>;
  stickToBottom?: boolean;
  scroll?: string;
  anchoredUserId?: string | null;
}

export type PopupState =
  | { type: "none"; pending?: boolean }
  | {
      type: "settings";
      tab: "backend" | "appearance" | "session-config" | "storage" | string;
      pending?: boolean;
    }
  | {
      type: "projectSettings";
      projectId: string;
      tab: string;
      pending?: boolean;
    }
  | {
      type: "teamworkSettings";
      teamworkId: string | null;
      tab: "general" | "members" | "agent";
      pending?: boolean;
    }
  | {
      type: "sessionPermissions";
      sessionId: string;
      requestId: string;
      pending?: boolean;
    }
  | { type: "createProject"; pending?: boolean }
  | {
      type: "remoteConnect";
      projectId: string;
      error?: string;
      endpoint?: string;
      transport?: string;
      pending?: boolean;
    }
  | { type: "search"; query: string; selectedId?: string; pending?: boolean }
  | { type: "modelSelect"; query: string; pending?: boolean }
  | {
      type: "subagentDetail";
      parentId: string;
      childId: string;
      detail?: NativeChildDetail;
      loading: boolean;
      error: string | null;
      entryUnknown?: boolean;
      pending?: boolean;
      childPermission?: ChildPermissionProjection | null;
      childPermissionLoading?: boolean;
      childPermissionError?: string | null;
      childPermissionSaving?: boolean;
      childPermissionSaved?: boolean;
    }
  | {
      type: "renameProject" | "deleteProject";
      projectId: string;
      title: string;
      forceDelete?: boolean;
      deleteError?: string | null;
      pending?: boolean;
    }
  | {
      type: "rename" | "delete" | "archive" | "compact";
      sessionId: string | null;
      title: string;
      revision?: number;
      instruction?: string;
      forceDelete?: boolean;
      deleteError?: string | null;
      pending?: boolean;
    };

export interface ToastState {
  text: string;
  kind?: string;
  sticky?: boolean;
  generation: number;
}

export interface KnownProject {
  id: string;
  name: string;
  root?: string;
  path?: string;
  workspace?: string;
  host_id?: string;
  workspace_id?: string;
  host_connected?: boolean;
  status?: "online" | "offline" | string;
}

export type AppAction =
  | {
      type: "SettingsRequest";
      method: string;
      params?: Record<string, unknown>;
      sessionId?: string;
    }
  | {
      type: "ReplyRoundLimit";
      requestId: string;
      decision: "continue" | "stop";
    }
  | {
      type: "ReplyPermission";
      requestId: string;
      decision: "allow" | "deny" | string;
      userReason?: string;
    }
  | { type: "AlwaysAllowPermission"; requestId: string }
  | { type: "RefreshPermissions" }
  | { type: "FocusPermissionPanel"; requestKey?: string }
  | { type: "LoadChildPermission"; childId: string }
  | {
      type: "SaveChildPermission";
      childId: string;
      expectedRevision: number;
      overrides: Permission[];
      revokeGrantIds: string[];
    }
  | { type: "OpenSubAgentDetail"; value?: string }
  | { type: "RefreshSubAgentDetail" }
  | { type: "LoadEarlierChildMessages" }
  | { type: "LoadMoreChildren" }
  | { type: "TakeOverBrowserHost" }
  | {
      type: "ReplyQuestion";
      requestId: string;
      answers: { id: string; option_ids: string[]; custom: string }[];
    }
  | {
      type: "RejectQuestion";
      requestId: string;
      answers?: { id: string; option_ids: string[]; custom: string }[];
    }
  | {
      type: "GetRequestAudit";
      selector: Record<string, unknown>;
      sessionId?: string | null;
    }
  | {
      type: "ReadExecutionContent";
      executionId: number;
      field: "arguments" | "result";
      cursor?: number;
      maxBytes?: number;
      sessionId?: string | null;
    }
  | {
      type: "ReadExecutionOutput";
      executionId: number;
      cursor?: number;
      maxBytes?: number;
      sessionId?: string | null;
    }
  | {
      type: "CancelExecution";
      executionId: number;
      sessionId?: string | null;
    }
  | { type: "GetPublicState" }
  | { type: "CreateProject"; name: string; root?: string }
  | {
      type: "CreateConnectedProject";
      name: string;
      root?: string;
      endpoint?: string;
      pairingToken?: string;
      transport?: "relay" | "grpc" | "ssh";
      ssh?: import("./host").SshConnectParams;
    }
  | { type: "RefreshHostState"; projectId?: string; reconcile?: boolean }
  | { type: "ReconnectBrowserHost"; projectId?: string }
  | { type: "RetryHostCatalog"; projectId?: string }
  | {
      type: "ConnectHost";
      projectId: string;
      endpoint?: string;
      pairingToken?: string;
      transport?: "relay" | "grpc" | "ssh";
      ssh?: import("./host").SshConnectParams;
    }
  | { type: "DisconnectHost"; projectId?: string }
  | { type: "SshConfigHosts" }
  | { type: "SshEnsureKeypair" }
  | { type: "SshRemoveKnownHost"; host: string; port?: number }
  | {
      type: "SshSaveVaultProfile";
      profile: import("./host").SshSaveVaultProfileRequest;
    }
  | { type: "SshDeleteVaultProfile"; id: string }
  | { type: "SshDeleteVaultKey"; id: string }
  | { type: "SetApiBase"; value: string }
  | { type: "ResetApiBase" }
  | { type: "Login" }
  | { type: "Logout" }
  | { type: "Reconnect" }
  | { type: "ProbeHealth" }
  | { type: "NewBrowserChat" }
  | { type: "NewChat" }
  | { type: "LeaveCreation" }
  | { type: "CheckCreation"; value: string }
  | { type: "LoadEarlier"; untilUserTurn?: boolean }
  | { type: "GetSessionSnapshot"; value: string }
  | { type: "RecoverSessionTransport" }
  | { type: "Attach"; value: string }
  | { type: "OpenPlugins" }
  | { type: "OpenPluginsPage" }
  | { type: "OpenPlugin"; id: string }
  | { type: "ClosePluginPage" }
  | {
      type: "OpenDashboard";
      value?: string | Partial<import("./dashboard-route").DashboardLocation>;
    }
  | { type: "CloseDashboard" }
  | {
      type: "SetAccountPreferences";
      value: import("./account-preferences").AccountPreferences | null;
    }
  | { type: "Navigate"; value: string }
  | { type: "RouteChanged" }
  | { type: "SetComposer"; value: string }
  | { type: "AddSlashChip"; chip: SlashInvocationInput }
  | { type: "RemoveSlashChip"; index: number }
  | { type: "PasteComposerImages"; files?: File[] }
  | { type: "RemoveComposerImage"; value: string }
  | { type: "RetryAgentInit" }
  | { type: "RetryAutoCompaction" }
  | { type: "CheckSessionRecovery" }
  | { type: "ReopenFaultedSession" }
  | { type: "Compact"; instruction?: string }
  | { type: "SetFilter"; value: string }
  | {
      type:
        | "ResumeInboxInput"
        | "TakeInboxInput"
        | "UpdateInboxInput"
        | "RemoveInboxInput";
      itemId: string;
      inboxId?: string;
      expectedRevision?: number;
      input?: NativeInbox["items"][number]["input"];
      mode?: "queue" | "steer";
    }
  | { type: "RestoreInboxInput" }
  | { type: "DiscardInboxInput" }
  | { type: "BypassPluginsOnce" }
  | { type: "QueueInput" }
  | { type: "SteerInput"; onAdmitted?: () => void }
  | { type: "Submit"; mode?: string; onAdmitted?: () => void }
  | { type: "Interrupt" }
  | { type: "RefreshProjects" }
  | { type: "RefreshSessions" }
  | { type: "OpenMenu"; value: string }
  | { type: "CloseMenu" }
  | { type: "OpenProjectMenu"; value: string }
  | { type: "CloseProjectMenu" }
  | { type: "DeleteProjectGroup"; value: string }
  | { type: "RenameProjectGroup"; value: string }
  | {
      type: "OpenRename" | "OpenDelete" | "OpenArchive" | "OpenCompact";
      value?: string | null;
    }
  | { type: "SetPopupTitle"; value: string }
  | { type: "SetCompactInstruction"; value: string }
  | { type: "DismissPopup"; value?: undefined }
  | { type: "CloseRemoteConnectDialog" }
  | { type: "CloseSubAgentDetail" }
  | { type: "ConfirmPopup"; force?: boolean }
  | { type: "SelectKnownProject"; value: string }
  | { type: "CreateSessionInProject"; value: string }
  | { type: "RefreshModelMetadata" }
  | { type: "LoadModelMetadata" }
  | { type: "SelectDraftModel"; value: ModelChoice }
  | { type: "SelectModelVariant"; value: string | null }
  | {
      type: "SetAgentMode";
      mode: string;
      agent?: string;
      catalogRow?: AgentInfo;
    }
  | { type: "SetMode"; value: string }
  | { type: "SetAgent"; value: string; catalogRow?: AgentInfo }
  | { type: "OpenSessionPermissionsDialog" }
  | { type: "LoadSessionPermissions"; sessionId: string; requestId: string }
  | {
      type: "SaveSessionPermissions";
      sessionId: string;
      requestId: string;
      expectedRevision: number;
      config: SessionPermissionConfig;
    }
  | {
      type: "SetPermissions";
      expectedRevision: number;
      overrides: Permission[];
      review: boolean;
    }
  | {
      type: "ForkSession";
      value: string;
      targetMessageId?: string;
      expectedCheckpointId?: string;
    }
  | { type: "RevertTurn"; value?: string }
  | { type: "RetryTurn"; value?: string }
  | { type: "HistoryUndo" }
  | { type: "HistoryRedo" }
  | { type: "Checkpoint" }
  | { type: "ToggleTheme" }
  | { type: "SetTheme"; value: ThemePreference | string }
  | { type: "SetAccent"; value: AccentPreset | string }
  | { type: "ToggleRail" }
  | { type: "FitPluginRail" }
  | { type: "ToggleRightRail" }
  | { type: "SetRightOverlay"; value: boolean }
  | { type: "SetRightRailWidth"; value: number }
  | { type: "SetConversationWidth"; value: number }
  | { type: "ShowToast"; text?: string; value?: string; kind?: string }
  | { type: "DismissToast" }
  | { type: "OpenCreateProjectDialog" }
  | {
      type: "OpenRemoteConnectDialog";
      projectId?: string;
      value?: string;
      error?: string;
      endpoint?: string;
      transport?: string;
    }
  | {
      type: "SelectDraftWorkspace";
      value?: { kind?: BrowserHostFlavor };
    }
  | { type: "OpenSettings" }
  | { type: "SetSettingsTab"; value: string }
  | { type: "OpenProjectSettings"; value?: string; projectId?: string; tab?: string }
  | { type: "SetProjectSettingsTab"; value: string }
  | {
      type: "OpenTeamworkSettings";
      teamworkId?: string | null;
      tab?: "general" | "members" | "agent";
    }
  | { type: "SetTeamworkSettingsTab"; value: "general" | "members" | "agent" }
  | { type: "RefreshTeamworks" }
  | {
      type: "CreateTeamwork";
      payload: import("./teamworks").CreateTeamworkRequest;
      attachAfter?: boolean;
    }
  | {
      type: "UpdateTeamwork";
      teamworkId: string;
      payload: import("./teamworks").UpdateTeamworkRequest;
    }
  | {
      type: "ReplaceTeamworkMembers";
      teamworkId: string;
      payload: import("./teamworks").ReplaceTeamworkMembersRequest;
    }
  | { type: "DeleteTeamwork"; teamworkId: string; deleteSession?: boolean }
  | { type: "CloseTeamworkDialogue"; teamworkId: string; dialogueId: string; alias?: string }
  | { type: "SetLocale"; value: LocalePreference | string }
  | { type: "OpenSearch" }
  | { type: "SetSearchQuery"; value: string }
  | { type: "SelectSearchSession"; value: string }
  | { type: "OpenModelSelect" }
  | { type: "SetModelSearchQuery"; value: string }
  | { type: "ToggleWorkspaceDropdown" }
  | { type: "CloseDropdowns" }
  | { type: "CopyText"; value: string }
  | { type: "SelectPluginTab"; value: string }
  | { type: "SelectViewTab"; value: SessionViewMode }
  | { type: "ToggleRunningToolsMenu" }
  | { type: "ToggleSubagentsMenu" }
  | { type: "ToggleBlockFold"; value: string }
  | { type: "ToggleTurnFold"; value: string }
  | { type: "ToggleRoundFold"; value: string }
  | { type: "SetRoundAccordion"; turnId: string; value: number }
  | { type: "RestoreSandbox" }
  | { type: "CanonicalImageLoaded"; fallbackUrl: string };
import type {
  HostReadiness as NativeHostReadiness,
  HostReadinessCause as NativeHostCause,
  ObservedHostDescriptor,
  ProjectHostCarrier,
  ProjectHostCarrierMode,
} from "./host";
export type {
  HostReadiness as NativeHostReadiness,
  HostReadinessCause as NativeHostCause,
  HostStateDetails as NativeHostStateDetails,
} from "./host";

export interface NativeHostState {
  project_id?: string;
  carrier_mode?: ProjectHostCarrier;
  connection_generation?: string | null;
  descriptor?: ObservedHostDescriptor | null;
  connected: boolean;
  ready: boolean;
  reconciling?: boolean;
  readiness?: NativeHostReadiness | null;
  reconciliation_error?: NativeHostCause | null;
}

export type SessionViewMode =
  | "chat"
  | "trajectory"
  | "state"
  | "prompt"
  | "plugin-management";

export interface AppState {
  statistics: NativeStatistics | null;
  roundLimitRequests?: RoundLimitRequestView[];
  childList?: NativeChildren | null;
  childListLoading?: boolean;
  childListError?: string | null;
  hostConnection?: {
    state: string;
    reason?: string;
    cause?: NativeHostCause | null;
    readiness?: NativeHostReadiness;
    projectId?: string;
    conversationId?: string;
    hostFlavor?: ConversationHostFlavor;
    serverOwned?: boolean;
    browserParticipant?: boolean;
    endpoint?: string;
    transport?: "relay" | "grpc" | "ssh";
    effectiveTransport?: "relay" | "grpc" | "outbound" | "ssh";
    carrierMode?: ProjectHostCarrierMode;
    connectionGeneration?: string | null;
    descriptor?: ObservedHostDescriptor;
    /** Whether this browser explicitly established the exact current route. */
    localControl?: boolean;
    /** H1 observation was attempted, never authority to auto-connect on failure/loss. */
    observeRoute?: boolean;
    workspace?: string;
    connected?: boolean;
    catalogError?: string;
    catalogReady?: boolean;
    restoringSession?: boolean;
    recoverAddress?: boolean;
    operations?: {
      operation_id: string;
      payload_digest: string;
      state: unknown;
      reason?: { code: string; message: string };
      effects_may_have_occurred?: boolean;
    }[];
    debugError?: string;
  };
  authSession?: BrowserAuthSession | null;
  authRequired?: boolean;
  connection: string;
  page: string;
  dashboardTab?: import("./dashboard-route").DashboardTab;
  dashboardSubTab?: import("./dashboard-route").DashboardSubTab;
  consoleSettingsSection?: import("./dashboard-route").ConsoleSettingsSection;
  accountPreferences?: import("./account-preferences").AccountPreferences | null;
  pluginId?: string | null;
  pluginReturnPath?: string | null;
  pluginWorkspace?: { type: "view"; pluginId: string } | null;
  sessionId: string | null;
  sessionAttachingId?: string | null;
  sessionTransportRecovery?: "recovering" | "failed" | "forbidden" | null;
  sessions: SessionView[];
  filter: string;
  transcript: Transcript;
  composer: string;
  composerSlashChips: SlashInvocationInput[];
  slashCatalog: SlashCatalogEntry[];
  composerFocusRequest?: { sessionId: string; sequence: number };
  composerImages: ComposerImage[];
  imageRetryEpoch?: number;
  retryOperationId?: string | null;
  inboxRetrieved?: Record<
    string,
    { operationId: string; input: NativeInbox["items"][number]["input"] }
  >;
  inboxMutations?: Record<
    string,
    {
      operationId: string;
      status: string;
      error?: string;
      expectedRevision: number;
    }
  >;
  inboxPending?: boolean;
  retryPending?: boolean;
  historyMutationPending?: boolean;
  imageIntakePending: boolean;
  modeSelectionPending: boolean;
  compactOperation:
    | (CompactLifecycle & {
        sessionId: string;
        instruction: string;
        outcomeUnknown?: boolean;
      })
    | null;
  toast: ToastState | null;
  popup: PopupState;
  menuSession: string | null;
  theme: ThemePreference;
  resolvedTheme: ResolvedTheme;
  accent: AccentPreset;
  locale: LocalePreference;
  resolvedLocale: ResolvedLocale;
  compactInflight: boolean;
  agentInitRetryRequired?: boolean;
  autoCompactionRetryAvailable?: boolean;
  sessionRecoveryPending?: boolean;
  sessionRecoveryUnknown?: boolean;
  railCollapsed: boolean;
  rightRailCollapsed: boolean;
  /** Narrow layout only: the Plugins rail is open as an overlay (not persisted). */
  rightOverlayOpen: boolean;
  rightRailWidth: number;
  conversationWidth: number;
  apiBase: string;
  sandboxSession: string | null;
  currentWorkspace: string;
  draftWorkspace: DraftWorkspace;
  /** Non-null only after an explicit composer choice. */
  draftModel: ModelChoice | null;
  userSessionDefaults: Pick<
    import("./settings").SettingsValues,
    "model_selection" | "agent" | "mode"
  > | null;
  projectSessionDefaults: {
    projectId: string;
    effective: import("./settings").SettingsValues;
  } | null;
  modelSelectionPending: boolean;
  availableModels: ModelChoice[];
  models?: unknown[];
  modelMetadataStatus?: NativeModelCatalog["metadata_status"] | null;
  modelMetadataPending?: boolean;
  modelMetadataError?: string | null;
  board: BoardState;
  showWorkspaceDropdown: boolean;
  menuProject: string | null;
  pendingSessionCreation: {
    visibleSessionIds: ReadonlySet<string>;
    workspace: Pick<DraftWorkspace, "kind" | "projectId">;
    operationId?: string;
    conversationId?: string;
    stopped?: string;
  } | null;
  savedCreations: ReadonlyArray<{
    operationId: string;
    workspace: Pick<DraftWorkspace, "kind" | "projectId">;
    conversationId?: string;
    persistedSessionId?: string;
    composer: string;
    composerImages: ComposerImage[];
    checking?: boolean;
    reason?: string;
    rejected?: boolean;
  }>;
  isCreatingSession: boolean;
  viewMode: SessionViewMode;
  sessionPluginTab?: SessionPluginTab | null;
  showRunningToolsMenu: boolean;
  showSubagentsMenu: boolean;
  toastSeq: number;
  knownProjects: KnownProject[];
  conversationIds: string[];
  capabilities: Capabilities | null;
  agents: AgentInfo[];
  projects: NativeProject[];
  teamworks: import("./teamworks").TeamworkView[];
  draftAgent: string;
  /** Exact component of a manually selected draft Agent. */
  draftAgentComponent?: string;
  draftMode: string;
  draftText?: string;
  attachments?: unknown[];
  policy: PolicySnapshot | null;
  history: unknown;
  historyTruncated?: boolean;
  historyAvailable?: { undo: boolean; redo: boolean } | null;
  travelFailure?: TravelFailureRecord | null;
  forkPending?: string | null;
  forkUnknown?: Record<string, string>;
  forkTargets?: Record<string, string>;
  publicState?: { mode?: unknown; mode_prompt?: unknown } | null;
  publicStateOmitted?: boolean;
  clientTools?: import("./client-tool-controller").ClientBinding | null;
  selectedClientInvocationIds?: string[];
  executionHistory?: NativeExecution[];
  executionHistoryTruncated?: boolean;
  executionHistorySessionId?: string | null;
  auditRevision?: number;
  permissionDecisions?: PermissionSettled[];
  permissionRequests?: PermissionRequestView[];
  focusedPermissionKey?: string | null;
}

export interface SessionPluginTab {
  sessionId: string;
  pluginId: string;
}
