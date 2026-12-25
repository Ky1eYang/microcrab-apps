import { inboxMutationBusy } from "./inbox-draft";
import { ChildInputDocuments } from "../client/child-input-documents";
import {
  requestDocumentLeave,
  retainDocumentDrafts,
  verifyRecoveredDraftOwner,
} from "../client/document-leave";
import { documentLeaveSelector } from "../client/document-leave-actions";
import { userTaskInputAllowed } from "../client/session-kind";
import { isDirectUserSource } from "../client/input-source";
import { ClientPlugins } from "./client-plugins";
import { reportDiagnostic } from "../client/diagnostics";
import { applyDisplayWindow, mergeDisplayMessage, readDisplayWindow } from "../client/display-window";
import {
  validateImageBatch,
  validateImageFile,
} from "./image-attachments";
import { createConversationRegistry } from "../client/conversation/registry";
import { publishTranscript } from "../client/conversation/assembler";
import { RoundLimitController } from "./round-limit";
import { traceEvent } from "../client/trace";
import {
  coherentHistoryRange,
  mergeHistoryPage,
  retainLoadedMessages,
  sameSelectedHistory,
  type HistoryPage,
} from "../client/loaded-messages";
import { turnFitsBudget } from "./composer-draft";
import { advertisedFrameBytes } from "../client/socket/application-frames";
import { hostReadiness, selectedProjectId } from "./host-readiness";
import { isNativeStatistics } from "../client/statistics";
import { t } from "../i18n";
import type { ComposerImage, SlashInvocationInput } from "../client/types";
import { hostPreferenceScope } from "../client/host-locators";

/** Visited sessions rendered from memory on return (v0.1.14 Q5). */
const SESSION_CACHE_LIMIT = 8;
const RECEIVE_FRAME_LIMIT = 512;
const RECEIVE_BYTE_LIMIT = 16 * 1024 * 1024;

function canDeferLiveProjection(event: NativeEvent): boolean {
  if (event.event !== "model_observation") return false;
  const { data } = event;
  return data.display_graph_version === 1 &&
    Number.isSafeInteger(data.live_revision) &&
    typeof data.attempt_id === "string" &&
    (data.phase === "text_delta" || data.phase === "reasoning_delta" ||
      data.phase === "tool_call_delta");
}

const LIVE_PHASES = new Set([
  "started",
  "text_delta",
  "reasoning_delta",
  "tool_call_delta",
]);
import {
  ApiClient,
  CommandError,
  defaultApiBase,
  normalizeBaseUrl,
  saveConfiguredApiBase,
  type HostLifecycleTrigger,
} from "../client/api";
import { failureText } from "../client/failure";
import { materialize } from "../client/increments";

import {
  CLIENT_TOOL_DEFINITIONS,
  parseTodos,
  todosFromHistory,
  type ClientToolDefinition,
} from "../client/client-tools";
import {
  ClientToolController,
  type ClientBinding,
  type ClientCatalog,
} from "../client/client-tool-controller";
import {
  navigateLoginPage,
  rememberAuthReturn,
  takeAuthReturn,
  suppressAutomaticLogin,
  clearAutomaticLogin,
} from "../client/auth";
import {
  applySnapshot,
  applyEvent,
  flushProjectedDisplay,
  createTranscript,
  suspendPreviews,
  sessionView,
  subscriptionOrder,
} from "../client/projector";
import { SessionSocket } from "../client/socket/session";
import type {
  AppState,
  AppAction,
  SessionPluginTab,
  SessionViewMode,
  CompactLifecycle,
  NativeEvent,
  NativeExecutionContentPage,
  NativeDisplayBlockPage,
  NativePartialOutput,
  NativeDisplayMessageEvidence,
  NativeOwnerEvent,
  NativeSession,
  NativeSnapshot,
  NativeSubscription,
  NativeProject,
  NativeHostReadiness,
  NativeOperation,
  NativeSessionList,
  Capabilities,
  AgentInfo,
  NativeModelCatalog,
  PermissionRequests,
  Transcript,
  Block,
} from "../client/types";
import type { SettingsSnapshot } from "../client/settings";
import {
  initialState,
  effectiveDraftDefaults,
  parseLocation,
  sessionPath,
  modelChoices,
  type AppRoute,
} from "./model";
import {
  dashboardHash,
  parseDashboardPath,
  type DashboardLocation,
} from "../client/dashboard-route";
import { savePreference } from "../client/storage";
import {
  applyAccent,
  applyTheme,
  watchSystemTheme,
} from "../client/theme";
import { syncLocaleFromPreference } from "../i18n";
import { PermissionController } from "./store/permissions";
import { CompactionController } from "./store/compaction";
import { SessionDetailsController } from "./store/session-events";
import { StoreHostController } from "./store/host-controller";
import { InboxAndSubmissionController } from "./store/inbox-turn";
import { MessageImageFallbackRegistry } from "./store/image-fallbacks";
import { handlePopupDispatch } from "./store/dispatch-popups";
import { handleSecondaryDispatch } from "./store/dispatch-actions";

function currentHistoryIndex() {
  return (window as Window & {
    navigation?: { currentEntry: { index: number } | null };
  }).navigation?.currentEntry?.index;
}

export class AppStore {
  state: AppState = initialState();
  readonly conversation = createConversationRegistry();
  readonly childInputs = new ChildInputDocuments();
  api = new ApiClient(this.state.apiBase);
  private expandedPluginReturn: {
    sessionId: string | null;
    path: string;
  } | null = null;
  readonly plugins = new ClientPlugins(
    () => this.api,
    (value, sessionId) => {
      if (sessionId === this.state.sessionId)
        this.update({
          publicState: (value as AppState["publicState"]) ?? null,
          publicStateOmitted: false,
        });
    },
    (message) => this.toast(message, "error"),
  );
  constructor() {
    publishTranscript(this.conversation, this.state.transcript);
    this.api.setSessionTransport(() => this.sessionSocket);
  }
  private defaultsRead = 0;
  private catalogRead = 0;
  private draftAgentExplicit = false;
  private draftModeExplicit = false;

  private draftAgentRow(name: string, renderedRow?: AgentInfo) {
    const state = this.state;
    return state.agents.find((item) => {
      if (item.name !== name) return false;
      if (renderedRow) return item === renderedRow;
      return (
        name !== state.draftAgent ||
        state.draftAgentComponent === undefined ||
        item.component === state.draftAgentComponent
      );
    });
  }

  private selectDraftAgent(row: AgentInfo, mode: string) {
    this.draftAgentExplicit = true;
    this.draftModeExplicit = true;
    this.update({
      draftAgent: row.name,
      draftMode: mode,
      draftAgentComponent: row.component,
    });
  }

  private applyDraftAgentDefaults() {
    if (this.state.sessionId || this.state.isCreatingSession) return;
    const defaults = effectiveDraftDefaults(this.state);
    if (
      !defaults ||
      !Object.hasOwn(defaults, "agent") ||
      !Object.hasOwn(defaults, "mode")
    ) {
      this.update({
        draftAgent: this.draftAgentExplicit ? this.state.draftAgent : "",
        draftMode: this.draftModeExplicit ? this.state.draftMode : "",
      });
      return;
    }
    const name = this.draftAgentExplicit ? this.state.draftAgent : defaults.agent;
    const agent = name ? this.draftAgentRow(name) : this.state.agents[0];
    const inheritedMode = this.draftAgentExplicit ? null : defaults.mode;
    const modes = agent?.modes.filter((mode) => mode.role !== "sub_agent") ?? [];
    this.update({
      draftAgent: name ?? agent?.name ?? "",
      draftMode: this.draftModeExplicit
        ? this.state.draftMode
        : inheritedMode ?? modes[0]?.name ?? "",
    });
  }

  private async refreshDraftDefaults() {
    const ticket = ++this.defaultsRead;
    const cycle = this.lifecycle;
    const api = this.api;
    const owner = this.state.authSession?.principal?.owner;
    const projectId = this.state.draftWorkspace.projectId;
    const current = () =>
      ticket === this.defaultsRead &&
      cycle === this.lifecycle &&
      api === this.api &&
      owner === this.state.authSession?.principal?.owner;
    const requests = [api.request<SettingsSnapshot>("settings.get")];
    if (projectId)
      requests.push(
        api.request<SettingsSnapshot>("project.settings.get", {
          project_id: projectId,
        }),
      );
    const results = await Promise.allSettled(requests);
    if (!current()) return;
    if (results[0].status === "fulfilled")
      this.update({ userSessionDefaults: results[0].value.effective });
    if (
      projectId &&
      projectId === this.state.draftWorkspace.projectId &&
      results[1]?.status === "fulfilled"
    )
      this.update({
        projectSessionDefaults: {
          projectId,
          effective: results[1].value.effective,
        },
      });
    this.applyDraftAgentDefaults();
    for (const result of results)
      if (result.status === "rejected") this.toast(String(result.reason));
  }

  private async refreshModelCatalog() {
    const ticket = ++this.catalogRead;
    const cycle = this.lifecycle;
    const api = this.api;
    const owner = this.state.authSession?.principal?.owner;
    const catalog = await api.request<NativeModelCatalog>("model.list");
    if (
      ticket !== this.catalogRead ||
      cycle !== this.lifecycle ||
      api !== this.api ||
      owner !== this.state.authSession?.principal?.owner
    )
      return;
    this.update({
      availableModels: modelChoices(catalog),
      modelMetadataStatus: catalog.metadata_status ?? null,
    });
  }

  private clientTools = new ClientToolController(
    () => this.api,
    () => this.projectClientTools(),
    (error) => this.toast(String(error)),
    (name, args, signal, invocation) =>
      this.plugins.execute(name, args, signal, invocation),
  );
  private roundLimits = new RoundLimitController(
    () => this.api,
    () => this.state,
    (patch) => this.update(patch),
    () =>
      this.clientTools.sessionId === this.state.sessionId &&
      this.clientTools.binding?.role === "executor"
        ? (this.clientTools.binding.lease_id ?? null)
        : null,
    async () => {},
    () => this.clientTools.sessionId === this.state.sessionId && this.clientTools.canInteract,
  );
  private projectClientTools() {
    const binding = this.clientTools.binding;
    const durableResults = new Map(
      (binding?.calls ?? [])
        .filter((call) => call.status === "completed")
        .map((call) => [call.invocation_id, call.result]),
    );
    let todos = todosFromHistory(this.state.transcript.blocks, durableResults);
    const selectedIds: string[] | undefined =
      this.state.selectedClientInvocationIds;
    if (selectedIds && binding && !binding.calls_truncated) {
      todos = [];
      const records = new Map(
        binding.calls.map((call) => [call.invocation_id, call]),
      );
      for (const id of selectedIds) {
        const call = records.get(id);
        if (call?.tool === "update_todo_list" && call.status === "completed")
          try {
            todos = parseTodos(call.result);
          } catch {
            /* Invalid historical results never replace a successful list. */
          }
      }
    }
    for (const block of this.state.transcript.blocks) {
      if (!block.temporary || block.tool?.name !== "update_todo_list") continue;
      const origin = block.preview;
      const call = binding?.calls.find(
        (call) =>
          call.session_id === this.state.sessionId &&
          call.call_id === block.callId &&
          call.epoch === origin?.epoch &&
          call.turn_id === origin?.turn &&
          call.round_id === origin?.round &&
          call.status === "completed",
      );
      if (call)
        try {
          todos = parseTodos(call.result);
        } catch {
          /* Missing results do not replace history. */
        }
    }
    this.update({
      clientTools: binding,
      transcript: {
        ...this.state.transcript,
        pendingPermission: this.permissions.projection(),
        pendingQuestions: this.clientTools.questions,
        todos,
      },
    });
    this.roundLimits?.project();
  }
  private executionHistoryRead = 0;
  private executionHistoryRevision = 0;
  private async refreshExecutionHistory(sessionId: string) {
    const ticket = ++this.executionHistoryRead;
    const revision = this.executionHistoryRevision;
    const lifecycle = this.lifecycle;
    const subscription = this.subscription;
    const current = () =>
      ticket === this.executionHistoryRead &&
      lifecycle === this.lifecycle &&
      subscription === this.subscription &&
      this.state.sessionId === sessionId &&
      revision === this.executionHistoryRevision;
    const items: import("../client/types").NativeExecution[] = [];
    let cursor = 0;
    try {
      for (let page = 0; page < 64; page++) {
        const next = await this.api.request<{
          items: import("../client/types").NativeExecution[];
          next_cursor: number | null;
        }>("executions.list", { cursor, limit: 64 }, sessionId);
        if (!current()) return;
        items.push(...next.items);
        if (next.next_cursor === null) {
          if (subscription)
            subscription.snapshot = {
              ...subscription.snapshot,
              executions: items,
              executions_omitted: false,
            };
          this.update({
            executionHistory: items,
            executionHistoryTruncated: false,
          });
          return;
        }
        if (next.next_cursor <= cursor)
          throw Error("Execution history cursor did not advance");
        cursor = next.next_cursor;
      }
      if (current())
        this.update({
          executionHistory: items,
          executionHistoryTruncated: true,
        });
    } catch (failure) {
      if (current())
        this.toast(
          failure instanceof Error ? failure.message : String(failure),
        );
    }
  }
  private readonly permissions = new PermissionController({
    getState: () => this.state,
    update: (value) => this.update(value),
    getLifecycle: () => this.lifecycle,
    getClientTools: () => this.clientTools,
    getSessionSocket: () => this.sessionSocket,
    getApi: () => this.api,
    supports: (method) => this.supports(method),
    resetRoundLimits: (parent) => this.roundLimits.reset(parent),
    toast: (text, kind) => this.toast(text, kind),
  });
  private readonly details = new SessionDetailsController({
    getState: () => this.state,
    update: (value) => this.update(value),
    getLifecycle: () => this.lifecycle,
    getAttaching: () => this.attaching,
    getSubscription: () => this.subscription,
    getApi: () => this.api,
    supports: (method) => this.supports(method),
    call: (method, params, sessionId) => this.call(method, params, sessionId),
  });
  private readonly host = new StoreHostController({
    getState: () => this.state,
    clearComposer: () => this.clearComposer(),
    observingCreation: (id) => this.creationObserver === id,
    update: (value) => this.update(value),
    getApi: () => this.api,
    getLifecycle: () => this.lifecycle,
    getAttaching: () => this.attaching,
    supports: (method) => this.supports(method),
    call: (method, params, sessionId) => this.call(method, params, sessionId),
    toast: (text, kind) => this.toast(text, kind),
    newChat: (activateBrowser) => this.newChat(activateBrowser),
    applyDraftAgentDefaults: () => this.applyDraftAgentDefaults(),
    refreshDraftDefaults: () => this.refreshDraftDefaults(),
    attach: (sessionId, silent, loadMore, preserveComposer, activateRuntime) =>
      this.attach(sessionId, silent, loadMore, preserveComposer, activateRuntime),
    snapshot: (snapshot) => this.snapshot(snapshot),
  });
  private readonly compaction = new CompactionController({
    getState: () => this.state,
    prepareRebuild: (id) => this.claimCreation(id),
    update: (value) => this.update(value),
    getLifecycle: () => this.lifecycle,
    getComposerRoute: () => this.composerRoute,
    getDraftEpoch: () => this.draftEpoch,
    getSubscription: () => this.subscription,
    refreshSelected: async (id) => {
      const socket = this.sessionSocket;
      if (socket?.selectedId !== id || this.state.sessionAttachingId)
        throw Error(t("sessionRecovery.checkFirst"));
      // A replacement already in progress may predate the terminal receipt.
      if (socket.status) await socket.refresh();
      if (socket !== this.sessionSocket || socket.sessionId !== id || this.state.sessionAttachingId)
        throw Error(t("sessionRecovery.checkFirst"));
      await socket.refresh();
      if (socket !== this.sessionSocket || this.subscription?.snapshot.session.id !== id)
        throw Error(t("sessionRecovery.checkFirst"));
    },
    supports: (method) => this.supports(method),
    editableComposer: () => this.editableComposer(),
    clearComposer: () => this.clearComposer(),
    snapshot: (snapshot) => this.snapshot(snapshot),
    call: (method, params, sessionId) => this.call(method, params, sessionId),
  });
  private readonly imageFallbacks = new MessageImageFallbackRegistry();
  private currentMemoryScope(): string {
    return (
      this.memoryScope ??
      JSON.stringify([
        this.api.base,
        this.state.authSession?.principal?.owner ?? null,
      ])
    );
  }
  private readonly inboxTurn = new InboxAndSubmissionController({
    getState: () => this.state,
    update: (value) => this.update(value),
    getApi: () => this.api,
    getPlugins: () => this.plugins,
    getLifecycle: () => this.lifecycle,
    getAttaching: () => this.attaching,
    getComposerRoute: () => this.composerRoute,
    getDraftEpoch: () => this.draftEpoch,
    editableComposer: () => this.editableComposer(),
    clearComposer: () => this.clearComposer(),
    toast: (text, kind) => this.toast(text, kind),
    call: (method, params, sessionId) => this.call(method, params, sessionId),
    compact: (instruction, sourceDraft) =>
      this.compaction.compact(instruction, sourceDraft),
    draftAgentRow: (name, renderedRow) => this.draftAgentRow(name, renderedRow),
    toolDefinitions: () => this.toolDefinitions(),
    upsert: (session) => this.upsert(session),
    openObservedCreation: (id) => this.creationObserver === id
      ? this.attach(id, true, false, true) : undefined,
    attach: (sessionId, silent, loadMore, preserveComposer, activateRuntime) =>
      this.attach(sessionId, silent, loadMore, preserveComposer, activateRuntime),
    getDraftFlavor: () => this.host.draftFlavor(),
    ensureDraftConversationId: () => this.host.ensureDraftConversationId(),
    getDraftConversationId: () => this.host.getDraftConversationId(),
    connectBrowserConversation: (id, draft) =>
      this.host.connectBrowserConversation(id, draft),
    getInterruptFence: () => this.interruptFence,
    captureImageFallbacks: (sessionId, operationId, images) =>
      this.imageFallbacks.captureInitial(
        this.currentMemoryScope(),
        sessionId,
        operationId,
        images,
      ),
    reconcileImageFallbacks: (sessionId, operationId, prepared, parts) =>
      this.imageFallbacks.reconcileSubmittedParts(
        this.currentMemoryScope(),
        sessionId,
        operationId,
        prepared,
        parts,
      ),
    promoteImageFallbacks: (sessionId, operationId) =>
      this.imageFallbacks.promoteSession(
        this.currentMemoryScope(),
        sessionId,
        operationId,
      ),
    retireImageFallbacks: (operationId) =>
      this.imageFallbacks.retireOperation(operationId),
  });
  submitSecret(requestId: string, values: Record<string, string>) {
    return this.clientTools.submitSecret(requestId, values);
  }
  declineSecret(requestId: string) {
    return this.clientTools.declineSecret(requestId);
  }
  observeSecret(requestId: string) {
    return this.clientTools.observeSecret(requestId);
  }
  private toolDefinitions(): ClientToolDefinition[] {
    return [...CLIENT_TOOL_DEFINITIONS];
  }
  private listeners = new Set<() => void>();
  private subscription: NativeSubscription | null = null;
  /**
   * Owner-level `sessions.watch`. While the initial list loads, increments are
   * buffered (`buffer`) and applied on top of it in order.
   */
  private sessionWatch: {
    id: string;
    generation: string;
    sequence: number;
    buffer: NativeOwnerEvent[] | null;
  } | null = null;
  /** List events that raced ahead of their watch result (bounded). */
  private earlyListEvents: NativeOwnerEvent[] = [];
  private sessionWatchTicket = 0;
  /** The committed Session socket. A replacement is installed only after its
   * barrier snapshot arrives, and the previous socket is closed after that. */
  private sessionSocket: SessionSocket | null = null;
  private openingSession: {
    id: string;
    socket: SessionSocket;
    restore: () => void;
  } | null = null;
  private deferredSessionRecovery: SessionSocket | null = null;
  /** Closes the committed Session socket. Closing releases its subscription and
   * every executor lease it bound, so a caller that still needs the executor
   * rebinds on the replacement socket afterwards. */
  private stopSessionSocket() {
    if (this.receiveTimer !== null) clearTimeout(this.receiveTimer);
    this.receiveTimer = null;
    this.receiveQueue = [];
    this.receiveQueueBytes = 0;
    this.pendingDisplayProjection = null;
    this.droppedPreview = null;
    this.appliedPreview = 0;
    this.displayRead = null;
    const socket = this.sessionSocket;
    this.sessionSocket = null;
    this.deferredSessionRecovery = null;
    socket?.stop();
    this.openingSession?.socket.stop();
    this.openingSession = null;
    if (this.state.sessionTransportRecovery) this.update({ sessionTransportRecovery: null });
  }
  private lifecycle = 0;
  private attaching = 0;
  // Same-session subscription resyncs do not invalidate draft operations.
  private composerRoute = 0;
  private homeVisit = 0;
  private creationObserver: string | null = null;
  private hostPoll?: ReturnType<typeof setInterval>;
  private started = false;
  private bootstrapping = 0;
  private unwatchTheme: () => void = () => {};
  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };
  getSnapshot = () => this.state;
  /** A requested stop: the live blocks were finished locally, later deltas
   * of the stopped operations are dropped, and the composer is input-ready
   * until the runtime reports the turn settled. */
  private interruptFence: {
    sessionId: string;
    operations: Set<string>;
    stopped: Block[];
    any: boolean;
    settled: Promise<void>;
    release: () => void;
  } | null = null;
  update(value: Partial<AppState>) {
    const previous = this.state;
    this.state = { ...previous, ...value };
    if (previous.page !== "home" && this.state.page === "home") this.homeVisit++;
    const projectChanged =
      selectedProjectId(previous) !== selectedProjectId(this.state);
    const workspaceKindChanged =
      previous.draftWorkspace.kind !== this.state.draftWorkspace.kind;
    const ownerChanged =
      previous.authSession?.principal?.owner !==
      this.state.authSession?.principal?.owner;
    const oldHost = previous.hostConnection;
    const host = this.state.hostConnection;
    const hostRouteChanged =
      oldHost?.projectId !== host?.projectId ||
      oldHost?.connectionGeneration !== host?.connectionGeneration ||
      oldHost?.carrierMode !== host?.carrierMode ||
      oldHost?.conversationId !== host?.conversationId ||
      oldHost?.hostFlavor !== host?.hostFlavor;
    if (
      projectChanged || workspaceKindChanged || hostRouteChanged || ownerChanged
    )
      this.host.invalidateCatalogReads();
    // A catalog cannot make a different Project or Host route ready.
    if (
      previous.agents === this.state.agents &&
      previous.hostConnection?.catalogReady &&
      (hostRouteChanged || projectChanged || ownerChanged)
    ) {
      this.state.agents = [];
      this.state.hostConnection = host && { ...host, catalogReady: false };
    }
    if (previous.sessionId !== this.state.sessionId)
      this.state.draftAgentComponent = undefined;
    if (
      previous.sessionId !== this.state.sessionId ||
      previous.authSession?.principal?.owner !==
        this.state.authSession?.principal?.owner
    )
      this.state.sessionPluginTab = null;
    if ((ownerChanged || !this.state.sessionId) && this.state.viewMode === "plugin-management")
      this.state.viewMode = "chat";
    if (projectChanged || ownerChanged || previous.connection !== this.state.connection ||
        previous.capabilities !== this.state.capabilities)
      this.host.syncProjectHostWatch();
    this.host.onUpdateStateChange(oldHost, value);
    this.plugins.sync(this.state);
    if (Object.hasOwn(value, "transcript"))
      publishTranscript(this.conversation, this.state.transcript);
    for (const listener of this.listeners) listener();
  }
  toast(text: string, kind = "warn") {
    this.update({ toast: { text, kind, generation: ++this.state.toastSeq } });
  }
  supports(method: string) {
    return this.state.capabilities?.methods.includes(method) === true;
  }
  private async call<T = any>(
    method: string,
    params: Record<string, unknown> = {},
    sessionId = this.state.sessionId ?? undefined,
    interactionId?: string,
  ): Promise<T> {
    // TODO(native-capabilities): wire missing operations without removing their UI.
    if (!this.supports(method))
      throw new CommandError(
        "unsupported",
        t("error.unsupported", { name: method, todo: method }),
      );
    const attempt = this.host.attempt;
    const cycle = this.lifecycle;
    const owner = this.state.authSession?.principal?.owner;
    const routeGeneration = this.state.hostConnection?.connectionGeneration;
    const projectId =
      typeof params.project_id === "string"
        ? params.project_id
        : this.state.sessions.find((session) => session.id === sessionId)
            ?.projectID;
    try {
      return await this.api.request<T>(
        method,
        params,
        sessionId,
        undefined,
        interactionId,
      );
    } catch (error) {
      if (error instanceof CommandError && error.code === "host_detached") {
        if (attempt === this.host.attempt && cycle === this.lifecycle &&
            owner === this.state.authSession?.principal?.owner &&
            routeGeneration === this.state.hostConnection?.connectionGeneration) {
          const readiness = error.details?.readiness as
            NativeHostReadiness | undefined;
          this.host.suspendHost(
            projectId ?? undefined,
            { code: error.code, message: error.message },
            readiness,
            true,
          );
          if (this.state.hostConnection?.projectId === projectId &&
              (this.state.hostConnection?.observeRoute || !readiness))
            void this.host.observeHostChange(true, true);
        }
      }
      throw error;
    }
  }
  private returnedComposer: string | null = null;
  private authTimer: ReturnType<typeof setTimeout> | undefined;
  private authCheck: Promise<void> | null = null;
  private scheduleAuthCheck() {
    clearTimeout(this.authTimer);
    const expires = this.state.authSession?.principal?.expires_at;
    if (!this.state.authSession?.authenticated || !Number.isFinite(expires))
      return;
    // Browsers clamp long timers to a signed 32-bit delay. Recheck the current
    // cookie at the deadline; another tab may have explicitly signed in again.
    const remaining = expires! * 1000 - Date.now();
    this.authTimer = setTimeout(
      () => void this.checkAuth(),
      Math.min(24 * 60 * 60 * 1000, remaining > 0 ? remaining : 30000),
    );
  }
  private requireAuth(verifiedOwner?: string) {
    const owner = this.state.authSession?.principal?.owner;
    const changedOwner = verifiedOwner !== undefined && verifiedOwner !== owner;
    if (changedOwner) {
      // A verified identity switch is not an expired same-owner session. Never
      // retain old-owner editor text or invoke its discarded leave continuation.
      verifyRecoveredDraftOwner(verifiedOwner);
      takeAuthReturn(verifiedOwner);
    }
    if (this.state.authRequired) return;
    const api = this.api;
    if (owner && !changedOwner) {
      rememberAuthReturn(
        owner,
        location.pathname + location.hash,
        this.state.composer,
        api.base,
      );
      retainDocumentDrafts(owner, () => this.navigateAfterAuthReceipts(cycle, api));
    }
    clearTimeout(this.authTimer);
    this.lifecycle++;
    this.bootstrapping++;
    this.attaching++;
    this.details.bumpAllReads();
    this.host.onAuthCancelled();
    this.subscription = null;
    this.stopSessionSocket();
    api.clearHostCredentials();
    api.stop();
    this.clientTools.reset();
    this.permissions.reset();
    // Expiry suspends authority, not the user's selected view or unsent input.
    this.update({
      authSession: { authenticated: false },
      authRequired: true,
      ...(this.state.pendingSessionCreation ? {
        pendingSessionCreation: null,
        isCreatingSession: false,
        page: "home",
      } : {}),
      connection: "disconnected",
      sessionAttachingId: null,
      hostConnection: {
        ...this.state.hostConnection,
        state: "detached",
        connected: false,
        catalogReady: false,
      },
    });
    const cycle = this.lifecycle;
    this.navigateAfterAuthReceipts(cycle, api);
  }
  private navigateAfterAuthReceipts(cycle: number, api = this.api) {
    void api.finishAuthReceipts().then(() => {
      if (
        this.started &&
        cycle === this.lifecycle &&
        api === this.api &&
        this.state.authRequired
      )
        navigateLoginPage(api.base, location.search);
    });
  }
  private checkAuth = (): Promise<void> => {
    if (!this.started || !this.state.authSession?.authenticated)
      return Promise.resolve();
    if (this.authCheck) return this.authCheck;
    const cycle = this.lifecycle;
    const api = this.api;
    const owner = this.state.authSession.principal?.owner;
    const check = api
      .browserSession()
      .then((value) => {
        if (!this.started || cycle !== this.lifecycle || api !== this.api) return;
        if (!value.authenticated || value.principal?.owner !== owner) {
          this.requireAuth(
            value.authenticated ? value.principal?.owner : undefined,
          );
          return;
        }
        this.update({ authSession: value });
        this.scheduleAuthCheck();
      })
      .catch(() => {
        if (!this.started || cycle !== this.lifecycle || api !== this.api) return;
        this.authTimer = setTimeout(() => void this.checkAuth(), 30000);
      })
      .finally(() => {
        if (this.authCheck === check) this.authCheck = null;
      });
    this.authCheck = check;
    return check;
  };
  private foregroundAuth = () => {
    if (document.visibilityState !== "hidden")
      void this.checkAuth().then(() => this.host.observeHostChange());
  };
  start() {
    if (this.started) return;
    this.started = true;
    this.applyTheme(this.state.theme);
    this.applyAccent(this.state.accent);
    const resolvedLocale = syncLocaleFromPreference(this.state.locale);
    if (resolvedLocale !== this.state.resolvedLocale) {
      this.state = { ...this.state, resolvedLocale };
    }
    this.unwatchTheme = watchSystemTheme(() => {
      if (this.state.theme === "system") this.applyTheme("system");
    });
    this.hostPoll = setInterval(() => void this.host.observeHostChange(), 5000);
    window.addEventListener("hashchange", this.route);
    window.addEventListener("focus", this.foregroundAuth);
    document.addEventListener("visibilitychange", this.foregroundAuth);
    window.addEventListener("pageshow", this.authPageShow);
    void this.connect();
  }
  stop() {
    this.clearSessionMemory();
    this.clearComposer();
    this.plugins.dispose();
    this.clientTools.reset();
    this.started = false;
    this.lifecycle++;
    if (this.state.pendingSessionCreation)
      this.update({ pendingSessionCreation: null, isCreatingSession: false, page: "home" });
    this.attaching++;
    this.stopSessionSocket();
    this.api.stop();
    this.unwatchTheme();
    window.removeEventListener("hashchange", this.route);
    window.removeEventListener("focus", this.foregroundAuth);
    document.removeEventListener("visibilitychange", this.foregroundAuth);
    clearTimeout(this.authTimer);
    clearInterval(this.hostPoll);
    window.removeEventListener("pageshow", this.authPageShow);
  }
  private closeMenus() {
    const s = this.state;
    if (
      s.menuSession ||
      s.menuProject ||
      s.showWorkspaceDropdown ||
      s.showRunningToolsMenu ||
      s.showSubagentsMenu
    )
      this.update({
        menuSession: null,
        menuProject: null,
        showWorkspaceDropdown: false,
        showRunningToolsMenu: false,
        showSubagentsMenu: false,
      });
  }
  /** Resolve and publish the theme; only the preference is persisted. */
  private applyTheme(preference: AppState["theme"]) {
    const resolvedTheme = applyTheme(preference);
    if (
      preference !== this.state.theme ||
      resolvedTheme !== this.state.resolvedTheme
    )
      this.update({ theme: preference, resolvedTheme });
  }
  private applyAccent(preset: AppState["accent"]) {
    const accent = applyAccent(preset);
    if (accent !== this.state.accent) this.update({ accent });
  }
  private dashboardReturnPath: string | null = null;
  private showDashboard(destination: DashboardLocation, previousHash?: string) {
    if (this.state.page !== "dashboard" && previousHash !== undefined) {
      const previous = parseLocation(location.pathname, previousHash);
      this.dashboardReturnPath =
        previous.page === "dashboard"
          ? null
          : previousHash ||
            (this.state.sessionId ? `#/${sessionPath(this.state.sessionId)}` : "#/");
    }
    this.update({
      page: "dashboard",
      dashboardTab: destination.tab,
      dashboardSubTab: destination.subTab,
      consoleSettingsSection: destination.settings,
      pluginId: null,
      pluginWorkspace: null,
      rightOverlayOpen: false,
      popup: { type: "none" },
    });
  }
  private openDashboard(value: unknown) {
    let raw = "dashboard";
    if (typeof value === "string") {
      raw = value === "" ? "dashboard" : value.startsWith("dashboard") ? value : `dashboard/${value}`;
    } else if (value && typeof value === "object") {
      const v = value as Partial<DashboardLocation>;
      if (v.tab) {
        const hash = dashboardHash(v.tab, { subTab: v.subTab, settings: v.settings });
        raw = hash.replace(/^#\//, "");
      }
    }
    const destination = parseDashboardPath(raw) ?? {
      tab: "dashboard",
      subTab: "overview",
      settings: "providers",
    };
    const previous = location.hash;
    const next = dashboardHash(destination.tab, {
      subTab: destination.subTab,
      settings: destination.settings,
    });
    if (next !== previous) history.pushState(null, "", next);
    this.showDashboard(destination, previous);
  }
  private closeDashboard() {
    const target =
      this.dashboardReturnPath ||
      (this.state.sessionId ? `#/${sessionPath(this.state.sessionId)}` : "#/");
    this.dashboardReturnPath = null;
    if (location.hash !== target) history.pushState(null, "", target);
    this.route();
  }
  private syncAccountPreferencesPatch(
    patch: Partial<{ theme: AppState["theme"]; locale: AppState["locale"] }>,
  ) {
    const owner = this.state.authSession?.principal?.owner;
    const current = this.state.accountPreferences;
    if (!owner || !current) return;
    const api = this.api;
    const cycle = this.lifecycle;
    const next = {
      expected_revision: current.revision,
      operation_id: crypto.randomUUID(),
      dashboard_default_range: current.dashboard_default_range,
      low_cache_hit_warn_pct: current.low_cache_hit_warn_pct,
      relay_default_selection: current.relay_default_selection,
      default_conversation_flavor: current.default_conversation_flavor,
      theme: patch.theme ?? current.theme,
      locale: patch.locale ?? current.locale,
    };
    void api
      .saveAccountPreferences(owner, next)
      .then((saved) => {
        if (
          api === this.api &&
          cycle === this.lifecycle &&
          this.state.authSession?.principal?.owner === owner
        ) {
          this.update({ accountPreferences: saved });
        }
      })
      .catch(() => {});
  }
  private loadAccountPreferences(cycle: number) {
    const owner = this.state.authSession?.principal?.owner;
    if (!owner) return;
    void this.api
      .readAccountPreferences(owner)
      .then((prefs) => {
        if (
          cycle !== this.lifecycle ||
          this.state.authSession?.principal?.owner !== owner
        )
          return;
        this.update({ accountPreferences: prefs });
        if (prefs.theme) {
          savePreference("theme", prefs.theme);
          this.applyTheme(prefs.theme);
        }
        if (prefs.locale) {
          savePreference("locale", prefs.locale);
          const resolvedLocale = syncLocaleFromPreference(prefs.locale);
          if (
            prefs.locale !== this.state.locale ||
            resolvedLocale !== this.state.resolvedLocale
          ) {
            this.update({ locale: prefs.locale, resolvedLocale });
          }
        }
      })
      .catch(() => {});
  }
  private sessionRouteEntry?: { url: string; index?: number; historyState: unknown };
  private restoringRoute?: { url: string; resume?: () => void };
  private approvedRoute?: string;
  private rememberSessionRoute() {
    this.sessionRouteEntry = {
      url: location.href,
      index: currentHistoryIndex(),
      historyState: history.state,
    };
  }
  private selectSessionTab(viewMode: SessionViewMode, sessionPluginTab: SessionPluginTab | null = null) {
    const { sessionId, page } = this.state;
    if (page === "conversation" && sessionId) {
      const base = `#/${sessionPath(sessionId)}`;
      const nextHash = viewMode === "plugin-management" ? `${base}/plugins` : base;
      const route = parseLocation(location.pathname, location.hash);
      const entry = { sessionView: { sessionId, viewMode, sessionPluginTab } };
      if (location.hash !== nextHash && (route.viewMode || viewMode === "plugin-management")) {
        history.pushState(entry, "", nextHash);
      } else {
        history.replaceState({ ...history.state, ...entry }, "");
      }
      this.rememberSessionRoute();
    }
    this.update({ viewMode, sessionPluginTab });
  }
  private showSessionRoute(route: AppRoute) {
    const sessionView = history.state?.sessionView;
    const ordinaryView = sessionView?.sessionId === route.sessionId &&
      ["chat", "trajectory", "state", "prompt"].includes(sessionView.viewMode)
      ? sessionView : null;
    const changingTab = route.viewMode === "plugin-management" ||
      this.state.viewMode === "plugin-management" || ordinaryView !== null;
    this.rememberSessionRoute();
    this.update({
      page: "conversation",
      pluginId: null,
      ...(changingTab ? {
        viewMode: route.viewMode ?? ordinaryView?.viewMode ?? "chat",
        sessionPluginTab: route.viewMode ? null : ordinaryView?.sessionPluginTab ?? null,
      } : {}),
    });
  }
  private route = (event?: HashChangeEvent, priorHash?: string) => {
    if (this.state.pendingSessionCreation) {
      if (location.hash) history.replaceState(history.state, "", location.pathname + location.search);
      return;
    }
    const target = location.href;
    if (event && event.newURL !== target) return;
    if (event && this.restoringRoute?.url === target) {
      const restoration = this.restoringRoute;
      this.restoringRoute = undefined;
      restoration.resume?.();
      return;
    }
    const approved = this.approvedRoute === target;
    this.approvedRoute = undefined;
    const route = parseLocation(location.pathname, location.hash);
    const sameSessionTabs = route.page === "conversation" &&
      this.state.page === "conversation" &&
      route.sessionId === this.state.sessionId;
    const managementChanged = sameSessionTabs &&
      (route.viewMode === "plugin-management") !== (this.state.viewMode === "plugin-management");
    const changesView =
      route.page !== this.state.page ||
      (route.sessionId && route.sessionId !== this.state.sessionId) ||
      (route.pluginId ?? null) !== (this.state.pluginId ?? null) ||
      managementChanged ||
      (route.dashboard &&
        (route.dashboard.tab !== this.state.dashboardTab ||
          route.dashboard.subTab !== this.state.dashboardSubTab ||
          route.dashboard.settings !== this.state.consoleSettingsSection));
    const leavingManager = this.state.page === "conversation" &&
      this.state.viewMode === "plugin-management";
    const source = this.sessionRouteEntry;
    const previous = event && leavingManager ? source?.url ?? event.oldURL : event?.oldURL;
    const previousHash = previous ? new URL(previous).hash : priorHash;
    if (previous && changesView && !approved) {
      const cycle = this.lifecycle;
      const owner = this.state.authSession?.principal?.owner;
      const session = this.state.sessionId;
      const index = currentHistoryIndex();
      const delta = (managementChanged || leavingManager) &&
        source?.url === previous && source.index !== undefined && index !== undefined
        ? source.index - index : 0;
      const selector = managementChanged
        ? documentLeaveSelector({ type: "SelectViewTab", value: route.viewMode ?? "chat" }, this.state)
        : null;
      const targetState = history.state;
      let synchronous = true;
      let allowed = false;
      let resume: () => void;
      if (selector !== undefined) requestDocumentLeave(() => {
        if (
          cycle !== this.lifecycle ||
          owner !== this.state.authSession?.principal?.owner ||
          session !== this.state.sessionId
        )
          return;
        if (synchronous) allowed = true;
        else resume();
      }, selector ?? undefined);
      else allowed = true;
      synchronous = false;
      if (!allowed) {
        if (delta) {
          // Move back to the guarded entry without overwriting either history entry.
          const restoration: NonNullable<AppStore["restoringRoute"]> = { url: previous };
          this.restoringRoute = restoration;
          resume = () => {
            const traverse = () => {
              this.approvedRoute = target;
              history.go(-delta);
            };
            if (this.restoringRoute === restoration) restoration.resume = traverse;
            else if (location.href === previous) traverse();
          };
          history.go(delta);
        } else {
          history.replaceState(source?.url === previous ? source.historyState : null, "", previous);
          resume = () => {
            if (location.href !== previous) return;
            history.replaceState(targetState, "", target);
            if (route.dashboard) this.showDashboard(route.dashboard, previousHash);
            else this.route(undefined, previousHash);
          };
        }
        return;
      }
    }
    // Back, Forward and typed hashes leave app menus and their click-outside backdrop behind.
    this.closeMenus();
    if (route.page === "plugins" || route.page === "plugin") {
      if (route.page === "plugin" && previousHash !== undefined) {
        const origin = parseLocation(location.pathname, previousHash);
        if (origin.sessionId === route.sessionId && origin.viewMode === "plugin-management")
          this.expandedPluginReturn = { sessionId: route.sessionId, path: previousHash };
      }
      const show = () => {
        if (location.href === target)
          this.update({
            page: route.page,
            pluginId: route.pluginId ?? null,
            rightOverlayOpen: false,
          });
      };
      if (
        route.sessionId &&
        route.sessionId !== this.state.sessionId &&
        this.state.connection === "ws"
      )
        void this.attach(route.sessionId, false)
          .then(show)
          .catch((error) => this.toast(String(error)));
      else show();
      return;
    }
    if (route.sessionId && route.sessionId === this.state.sessionId && this.subscription) {
      this.showSessionRoute(route);
      return;
    }
    if (route.sessionId && this.state.connection === "ws")
      void this.attach(route.sessionId).catch((e) => this.toast(String(e)));
    else if (route.dashboard) this.showDashboard(route.dashboard, previousHash);
    else if (route.page === "home")
      this.update({
        page: "home",
        pluginId: null,
        pluginWorkspace: null,
        rightOverlayOpen: false,
      });
  };
  private authPageShow = (event: PageTransitionEvent) => {
    if (event.persisted) {
      if (this.state.authRequired)
        navigateLoginPage(this.api.base, location.search);
      else void this.checkAuth();
    }
  };
  private async connect() {
    if (this.state.authRequired) return;
    const cycle = ++this.lifecycle;
    const api = this.api;
    this.permissions.reset();
    this.details.bumpAllReads();
    this.update({
      childList: null,
      sessionAttachingId: null,
      childListError: null,
      childListLoading: false,
      modelMetadataPending: false,
      modelMetadataError: null,
      popup: { type: "none" },
    });
    this.stopSessionSocket();
    api.stop();
    this.subscription = null;
    suspendPreviews(this.state.transcript);
    this.update({
      connection: "connecting",
      transcript: { ...this.state.transcript },
    });
    try {
      const auth = await api.browserSession();
      if (cycle !== this.lifecycle || !this.started || api !== this.api) return;
      const ownerScope =
        auth.authenticated && auth.principal?.owner
          ? JSON.stringify([api.base, auth.principal.owner])
          : null;
      if (ownerScope && this.memoryScope !== ownerScope) {
        const changedOwner = this.memoryScope !== null;
        this.clearSessionMemory();
        if (changedOwner) {
          this.draftAgentExplicit = false;
          this.draftModeExplicit = false;
          this.clearComposer();
          this.update({
            draftModel: null,
            userSessionDefaults: null,
            projectSessionDefaults: null,
            draftAgent: "",
            draftMode: "",
            sessionId: null,
            transcript: createTranscript(),
            sessions: [],
            statistics: null,
            publicState: null,
            executionHistory: [],
            executionHistorySessionId: null,
            executionHistoryTruncated: false,
            policy: null,
            history: null,
            historyAvailable: null,
            travelFailure: null,
            slashCatalog: [],
          });
        }
        this.memoryScope = ownerScope;
      }
      if (!auth.authenticated) {
        this.requireAuth();
        return;
      }
      this.update({ authSession: auth, authRequired: false });
      if (auth.principal) {
        verifyRecoveredDraftOwner(auth.principal.owner);
        const returned = takeAuthReturn(auth.principal.owner, api.base);
        if (returned) {
          history.replaceState(null, "", returned.route);
          this.returnedComposer = returned.composer;
        }
      }
      const initialDashboard = parseLocation(location.pathname, location.hash).dashboard;
      if (initialDashboard && this.state.page !== "dashboard") {
        this.showDashboard(initialDashboard);
      }
      this.scheduleAuthCheck();
      clearAutomaticLogin(api.base);
      api.connect({
        event: (event) => {
          if (cycle === this.lifecycle && api === this.api)
            this.receiveSessionList(event);
        },
        authRequired: () => {
          if (cycle === this.lifecycle && api === this.api) this.requireAuth();
        },
        open: () => {
          if (cycle === this.lifecycle && api === this.api)
            void this.bootstrap(cycle).catch((e) => this.toast(String(e)));
        },
        close: () => {
          if (cycle !== this.lifecycle || api !== this.api) return;
          this.stopSessionSocket();
          this.subscription = null;
          this.sessionWatch = null;
          this.earlyListEvents = [];
          this.sessionWatchTicket++;
          this.host.onGlobalSocketClosed();
          this.permissions.reset();
          this.details.bumpAllReads();
          this.clientTools.reset();
          this.bootstrapping++;
          this.attaching++;
          suspendPreviews(this.state.transcript);
          traceEvent("connection.closed", {
            outcome: "cancelled",
            sessionId: this.state.sessionId ?? undefined,
          });
          this.update({
            connection: "disconnected",
            sessionAttachingId: null,
            transcript: { ...this.state.transcript },
          });
          void this.checkAuth();
        },
        error: (error) => {
          if (cycle === this.lifecycle && api === this.api)
            this.toast(error.message);
        },
      });
    } catch (error) {
      if (cycle === this.lifecycle && api === this.api) {
        this.update({ connection: "disconnected" });
        if (!this.state.authSession?.authenticated)
          navigateLoginPage(api.base, location.search);
        else this.toast(String(error));
      }
    }
  }
  private async switchApiBase(raw: string | null): Promise<string | undefined> {
    const requested = raw === null ? defaultApiBase() : normalizeBaseUrl(raw);
    if (requested !== this.api.base) {
      const state = this.state;
      if (state.pendingSessionCreation || state.isCreatingSession ||
          state.savedCreations.some((item) => !item.rejected && !item.persistedSessionId) ||
          state.forkPending || Object.keys(state.forkUnknown ?? {}).length ||
          state.compactOperation?.outcomeUnknown || this.compaction.hasPendingRecovery() ||
          this.inboxTurn.hasPendingOperations() ||
          Object.values(state.inboxMutations ?? {}).some((item) => inboxMutationBusy(item.status)))
        throw Error(t("backendServer.outstanding"));
      if ((state.composer || state.composerImages.length || this.returnedComposer ||
          this.homeDraft || this.drafts.size || state.savedCreations.length ||
          state.draftText || state.attachments?.length) &&
          !window.confirm(t("backendServer.discardDrafts"))) return;
    }
    const nextBase = saveConfiguredApiBase(raw);
    if (nextBase === this.api.base && requested === this.api.base) {
      if (this.state.connection !== "ws" && !this.state.authRequired)
        await this.connect();
      return nextBase;
    }
    clearTimeout(this.authTimer);
    this.lifecycle++;
    this.bootstrapping++;
    this.attaching++;
    this.defaultsRead++;
    this.catalogRead++;
    this.sessionWatchTicket++;
    this.earlyListEvents = [];
    this.authCheck = null;
    this.details.bumpAllReads();
    this.inboxTurn.clearAll();
    this.permissions.reset();
    this.clientTools.reset();
    this.roundLimits.reset();
    this.host.onAuthCancelled();
    this.host.invalidateCatalogReads();
    this.host.setDraftConversationId(null);
    this.stopSessionSocket();
    this.subscription = null;
    this.sessionWatch = null;
    this.returnedComposer = null;
    this.unavailableSessions.clear();
    this.expandedPluginReturn = null;
    this.clearSessionMemory();
    this.draftAgentExplicit = false;
    this.draftModeExplicit = false;
    this.clearComposer();
    this.plugins.dispose();
    this.api.stop();
    this.api = new ApiClient(nextBase);
    this.api.setSessionTransport(() => this.sessionSocket);
    history.replaceState(
      history.state,
      "",
      "/" + location.search,
    );
    this.update({
      apiBase: nextBase,
      authSession: null,
      authRequired: false,
      connection: "disconnected",
      page: "home",
      viewMode: "chat",
      sessionPluginTab: null,
      pluginId: null,
      pluginReturnPath: null,
      pluginWorkspace: null,
      popup: { type: "none" },
      menuSession: null,
      menuProject: null,
      sandboxSession: null,
      currentWorkspace: "",
      selectedClientInvocationIds: [],
      showWorkspaceDropdown: false,
      showRunningToolsMenu: false,
      showSubagentsMenu: false,
      filter: "",
      sessionId: null,
      sessionAttachingId: null,
      sessions: [],
      conversationIds: [],
      transcript: createTranscript(),
      statistics: null,
      roundLimitRequests: [],
      compactInflight: false,
      compactOperation: null,
      autoCompactionRetryAvailable: false,
      sessionRecoveryPending: false,
      sessionRecoveryUnknown: false,
      sessionTransportRecovery: null,
      modeSelectionPending: false,
      modelSelectionPending: false,
      imageIntakePending: false,
      pendingSessionCreation: null,
      isCreatingSession: false,
      forkPending: null,
      forkUnknown: {},
      forkTargets: {},
      historyAvailable: null,
      travelFailure: null,
      policy: null,
      history: null,
      historyTruncated: false,
      slashCatalog: [],
      capabilities: null,
      accountPreferences: null,
      projects: [],
      knownProjects: [],
      teamworks: [],
      agents: [],
      models: [],
      availableModels: [],
      modelMetadataStatus: null,
      modelMetadataPending: false,
      modelMetadataError: null,
      draftAgent: "",
      draftAgentComponent: undefined,
      draftMode: "plan",
      draftModel: null,
      userSessionDefaults: null,
      projectSessionDefaults: null,
      draftWorkspace: { kind: "browser_sandbox" },
      draftText: "",
      attachments: [],
      inboxMutations: {},
      inboxRetrieved: {},
      composerFocusRequest: undefined,
      inboxPending: false,
      historyMutationPending: false,
      retryPending: false,
      retryOperationId: null,
      childList: null,
      childListError: null,
      childListLoading: false,
      executionHistory: [],
      executionHistorySessionId: null,
      executionHistoryTruncated: false,
      publicState: null,
      publicStateOmitted: false,
      agentInitRetryRequired: false,
      hostConnection: {
        state: "detached",
        connected: false,
        reason: undefined,
      },
    });
    await this.connect();
    return nextBase;
  }
  private async bootstrap(cycle: number) {
    const ticket = ++this.bootstrapping;
    const navigation = this.attaching;
    const api = this.api;
    const current = () =>
      cycle === this.lifecycle && ticket === this.bootstrapping && api === this.api;
    let capabilities: Capabilities;
    try {
      capabilities = await api.request<Capabilities>(
        "server.capabilities",
      );
    } catch (error) {
      if (current()) {
        this.update({ connection: "disconnected", sessionAttachingId: null });
        traceEvent("bootstrap.capabilities", {
          outcome: "failed",
          code: error instanceof CommandError ? error.code : "client_error",
        });
      }
      throw error;
    }
    if (!current()) return;
    api.configureLimits(capabilities.limits);
    this.update({ capabilities, connection: "ws" });
    const interactionId = crypto.randomUUID();
    const route = parseLocation(location.pathname, location.hash);
    traceEvent("bootstrap", { interactionId, outcome: "started" });
    let initialAttach: Promise<void> | undefined;
    const resumeSelection = (id: string) => this.attach(id, false, id === this.creationObserver);
    const projectsLoaded = this.call<{ items: NativeProject[] }>(
      "project.list", {}, undefined, interactionId,
    ).then((value) => {
      // Session activation may finish before model/default settings reads.
      if (current()) this.update({ projects: value.items });
      return value;
    });
    const results = await Promise.allSettled([
      projectsLoaded,
      this.call<NativeModelCatalog>("model.list", {}, undefined, interactionId),
      // Watch first: every change after the watch is registered is either in
      // the list below or delivered as an increment on top of it.
      this.watchSessions(current)
        .then(() =>
          this.call<NativeSessionList>(
            "session.list",
            {},
            undefined,
            interactionId,
          ),
        )
        .then(async (value) => {
          if (current()) {
            this.update({
              sessions: value.items.filter((s) => !s.archived).map(sessionView),
            });
            this.reportUnavailableSessions(value.unavailable);
            this.flushSessionWatch();
            traceEvent("sessions.published", {
              interactionId,
              outcome: "succeeded",
              count: value.items.length,
            });
            const id = this.state.sessionId ?? route.sessionId;
            await projectsLoaded.catch(() => {});
            if (current() &&
              id &&
              this.attaching === navigation &&
              value.items.some((s) => s.id === id)
            )
              initialAttach = resumeSelection(id).catch((error) =>
                this.toast(String(error)),
              );
          }
          return value;
        }),
    ]);
    if (!current()) return;
    for (const result of results) {
      if (result.status === "rejected") this.toast(String(result.reason));
    }
    const projects =
      results[0].status === "fulfilled"
        ? results[0].value
        : { items: this.state.projects };
    const models =
      results[1].status === "fulfilled"
        ? results[1].value
        : ({ items: [] } as NativeModelCatalog);
    const sessions =
      results[2].status === "fulfilled" ? results[2].value : null;
    void api
      .listTeamworks()
      .then((res) => {
        if (current()) this.update({ teamworks: res.items });
      })
      .catch(() => {});
    traceEvent("bootstrap.catalogs", {
      interactionId,
      outcome: results.every((r) => r.status === "fulfilled")
        ? "succeeded"
        : "failed",
      count: results.filter((r) => r.status === "fulfilled").length,
    });
    const activeId = this.state.sessionId ?? route.sessionId;
    let savedProject: string | null = null;
    try {
      savedProject = localStorage.getItem(
        "microcrab.host-project.v2:" +
          hostPreferenceScope(this.api.base, this.state.authSession),
      );
    } catch {}
    const requestedProject =
      sessions?.items.find((session) => session.id === activeId)?.project_id ??
      this.state.sessions.find((session) => session.id === activeId)
        ?.projectID ??
      savedProject ??
      this.state.draftWorkspace.projectId;
    const activeRecord = sessions?.items.find(
      (session) => session.id === activeId,
    );
    const browserSelected =
      activeRecord?.project_id === null ||
      this.state.sessions.find((session) => session.id === activeId)
        ?.projectID === null ||
      (!activeId && (savedProject === "" || this.host.getDraftConversationId() !== null));
    // Catalog order is not a workspace choice. Only a pinned Session or an
    // explicitly remembered/draft Project may select the native Host path.
    const chosen = browserSelected
      ? undefined
      : projects.items.find((project) => project.id === requestedProject);
    const availableModels =
      results[1].status === "fulfilled"
        ? modelChoices(models)
        : this.state.availableModels;
    this.update({
      knownProjects: this.state.projects.map((p) => ({ ...p, path: p.root })),
      availableModels,
      modelMetadataStatus:
        results[1].status === "fulfilled"
          ? (models.metadata_status ?? null)
          : this.state.modelMetadataStatus,
      userSessionDefaults:
        results[1].status === "fulfilled"
          ? {
              ...this.state.userSessionDefaults,
              model_selection: models.default_model_selection ?? null,
            }
          : this.state.userSessionDefaults,
      sessions: sessions
        ? sessions.items.filter((s) => !s.archived).map(sessionView)
        : this.state.sessions,
      ...(this.attaching === navigation || initialAttach ? { draftWorkspace: chosen
        ? {
            kind: "local",
            projectId: chosen.id,
            path: chosen.root,
            label: chosen.name,
          }
        : { kind: this.host.savedDraftFlavor() } } : {}),
    });
    this.loadAccountPreferences(cycle);
    await this.refreshDraftDefaults();
    if (!current()) return;
    if (route.dashboard) this.showDashboard(route.dashboard);
    const id = this.state.sessionId ?? route.sessionId;
    if (initialAttach) await initialAttach;
    else if (id && this.attaching === navigation) {
      if (!sessions || sessions.items.some((session) => session.id === id))
        await resumeSelection(id).catch((error) => this.toast(String(error)));
      else this.newChat();
    }
    if (!current()) return;
    const currentRoute = parseLocation(location.pathname, location.hash);
    if (
      (currentRoute.page === "plugins" || currentRoute.page === "plugin") &&
      (!currentRoute.sessionId ||
        currentRoute.sessionId === this.state.sessionId)
    )
      this.update({
        page: currentRoute.page,
        pluginId: currentRoute.pluginId ?? null,
      });
    if (this.returnedComposer !== null) {
      this.update({ composer: this.returnedComposer });
      this.returnedComposer = null;
    }
    if (chosen && !this.state.sessionId && this.attaching === navigation &&
        this.state.draftWorkspace.projectId === chosen.id)
      await this.host.resumeProject(chosen.id, "resume_project:bootstrap");
    else if (!chosen && !id) {
      const draftId = this.host.ensureDraftConversationId();
      await this.host.connectBrowserConversation(
        draftId,
        true,
      ).catch((error) => this.toast(String(error)));
    }
  }
  /** Start (or restart) the owner-level list watch; false when unavailable. */
  private async watchSessions(current: () => boolean = () => true) {
    const ticket = ++this.sessionWatchTicket;
    this.sessionWatch = null;
    if (!this.supports("sessions.watch")) return false;
    try {
      const result = await this.api.request<{
        subscription_id: string;
        generation: string;
        sequence: number;
      }>("sessions.watch", {}, undefined);
      if (!current() || ticket !== this.sessionWatchTicket) return false;
      this.sessionWatch = {
        id: result.subscription_id,
        generation: result.generation,
        sequence: result.sequence,
        buffer: [],
      };
      const early = this.earlyListEvents.filter(
        (event) => event.subscription_id === result.subscription_id,
      );
      this.earlyListEvents = [];
      for (const event of early) this.receiveSessionList(event);
      return true;
    } catch (error) {
      if (current() && ticket === this.sessionWatchTicket)
        reportDiagnostic("store", "sessions.watch", error, undefined, "warn");
      return false;
    }
  }
  /** Apply increments that arrived while the initial list was loading. */
  private flushSessionWatch() {
    const watch = this.sessionWatch;
    if (!watch?.buffer) return;
    const buffered = watch.buffer;
    watch.buffer = null;
    for (const event of buffered) this.applySessionChange(event);
  }
  /** Full list reload: only on demand or when the watch must resync. */
  private async reloadSessions() {
    const lifecycle = this.lifecycle;
    await this.watchSessions(() => lifecycle === this.lifecycle);
    const result = await this.call<NativeSessionList>(
      "session.list",
      {},
      undefined,
    );
    if (lifecycle !== this.lifecycle) return;
    this.update({
      sessions: result.items
        .filter((s) => !s.archived)
        .map((s) => sessionView(this.preserveSelectedModeFromList(s))),
    });
    this.reportUnavailableSessions(result.unavailable);
    this.flushSessionWatch();
  }
  /** Route an owner-level list event; true when it was one. */
  private receiveSessionList(event: NativeOwnerEvent) {
    const watch = this.sessionWatch;
    if (!watch || event.subscription_id !== watch.id) {
      if (
        event.event === "sessions.changed" ||
        event.event === "session.cleanup_failed" ||
        (event.event === "resync_required" && event.session_id === "")
      ) {
        if (!watch && this.earlyListEvents.length < 256)
          this.earlyListEvents.push(event);
        return true;
      }
      return false;
    }
    if (
      event.generation !== watch.generation ||
      event.sequence !== watch.sequence + 1 ||
      event.event === "resync_required"
    ) {
      this.sessionWatch = null;
      void this.reloadSessions().catch((error) => this.toast(String(error)));
      return true;
    }
    watch.sequence = event.sequence;
    if (watch.buffer) watch.buffer.push(event);
    else this.applySessionChange(event);
    return true;
  }
  private unavailableSessions = new Map<string, string>();
  private unavailableLifecycle = -1;
  private reportUnavailableSessions(
    entries: NativeSessionList["unavailable"],
    replace = true,
  ) {
    if (this.unavailableLifecycle !== this.lifecycle) {
      this.unavailableSessions.clear();
      this.unavailableLifecycle = this.lifecycle;
    }
    const changed = entries.filter(
      (entry) => this.unavailableSessions.get(entry.id) !== entry.reason,
    );
    if (replace) this.unavailableSessions.clear();
    for (const entry of entries)
      this.unavailableSessions.set(entry.id, entry.reason);
    if (changed.length)
      this.toast(
        t("toast.sessionsUnavailable", {
          count: this.unavailableSessions.size,
          details: changed
            .map((entry) => `${entry.id}: ${entry.reason}`)
            .join("\n"),
        }),
        "error",
      );
  }
  private applySessionChange(event: NativeOwnerEvent) {
    if (event.event === "session.cleanup_failed") {
      this.toast(t("toast.sessionCleanupFailed"));
      return;
    }
    if (event.event !== "sessions.changed") return;
    const data = event.data;
    if (data.op === "unavailable") {
      this.reportUnavailableSessions(
        [{ id: data.session_id, reason: data.error.message }],
        false,
      );
      this.update({
        sessions: this.state.sessions.filter((s) => s.id !== data.session_id),
      });
      return;
    }
    if (data.op === "remove") {
      this.imageFallbacks.clearSession(data.session_id);
      this.unavailableSessions.delete(data.session_id);
      if (!this.state.sessions.some((s) => s.id === data.session_id)) return;
      this.update({
        sessions: this.state.sessions.filter((s) => s.id !== data.session_id),
      });
      return;
    }
    if (data.op !== "upsert" || typeof data.session?.id !== "string") return;
    this.unavailableSessions.delete(data.session.id);
    const existing = this.state.sessions.find((s) => s.id === data.session.id);
    // A list item never moves backwards; equal revisions carry status changes.
    if (existing?.revision != null && existing.revision > data.session.revision) return;
    this.upsert(this.preserveSelectedModeFromList(data.session));
    this.update({ sessions: [...this.state.sessions] });
  }
  private preserveSelectedModeFromList(listed: NativeSession): NativeSession {
    // The owner list can report configuration without loading a Session's
    // selected Journal. Its null does not invalidate ordered Session metadata.
    const selected = this.subscription?.snapshot.session;
    return listed.configured_mode !== undefined &&
      listed.mode === null &&
      listed.id === this.state.sessionId &&
      selected?.id === listed.id
      ? { ...listed, mode: selected.mode }
      : listed;
  }
  private upsert(session: NativeSession) {
    const view = sessionView(session);
    this.state.sessions = this.state.sessions.filter(
      (s) => s.id !== session.id,
    );
    if (!session.archived) this.state.sessions.unshift(view);
  }
  private historyReads = new WeakSet<NativeSubscription>();
  private loadedSubscriptions = new WeakSet<NativeSubscription>();
  private historyGaps = new WeakSet<NativeSubscription>();
  private historyTargets = new WeakMap<NativeSubscription, NativeSnapshot>();
  // Upserts refer to the socket's latest page, even while the visible history
  // is holding an older verified prefix and waiting for an adjacent read.
  private socketWindows = new WeakMap<NativeSubscription, NativeSnapshot>();
  private historyResetPending = new WeakSet<NativeSubscription>();
  private async recoverHistoryGap(
    current: NativeSubscription,
    target: NativeSnapshot,
  ) {
    if (this.historyGaps.has(current)) return;
    this.historyGaps.add(current);
    const resetRevision = this.state.transcript.historyResetRevision;
    const active = () => current === this.subscription &&
      this.receiveSuspended !== current && !this.historyResetPending.has(current) &&
      this.state.transcript.historyResetRevision === resetRevision;
    try {
      while (
        active() &&
        current.snapshot.history_gap &&
        sameSelectedHistory(current.snapshot, target)
      ) {
        const previous = current.snapshot;
        const boundary = previous.messages.at(-1)?.id;
        if (!boundary || !previous.history_view) return;
        const page = await this.call<HistoryPage>(
          "session.blocks",
          {
            after_message_id: boundary,
            lineage: previous.history_view.lineage,
            limit: 64,
          },
          previous.session.id,
        );
        if (
          !active() ||
          !page.items.length ||
          !page.history_view ||
          !sameSelectedHistory(previous, current.snapshot) ||
          page.history_view.lineage !== previous.history_view.lineage ||
          page.history_view.epoch !== previous.history_view.epoch ||
          page.history_view.end_cursor <= previous.history_view.end_cursor ||
          page.history_view.start_cursor !== previous.history_view.end_cursor
        )
          return;
        const joined = mergeHistoryPage(current.snapshot, page);
        if (!joined) return;
        const latest = this.historyTargets.get(current) ?? target;
        if (!sameSelectedHistory(previous, latest)) return;
        // A range witness is not authority to replay stale Session metadata.
        const targetView: NativeSnapshot = {
          ...current.snapshot,
          messages: latest.messages,
          messages_truncated: latest.messages_truncated,
          next_cursor: latest.next_cursor,
          history_view: latest.history_view,
          history_gap: false,
        };
        this.snapshot(retainLoadedMessages(targetView, joined), joined, latest);
      }
    } catch (error) {
      if (active())
        reportDiagnostic(
          "store",
          "recoverHistoryGap",
          error,
          undefined,
          "warn",
        );
      // Keep the explicit gap and the last proven content; a later snapshot can retry.
    } finally {
      this.historyGaps.delete(current);
      const latest = this.historyTargets.get(current);
      if (
        current === this.subscription &&
        this.receiveSuspended !== current &&
        !this.historyResetPending.has(current) &&
        current.snapshot.history_gap &&
        latest &&
        (!active() || !sameSelectedHistory(target, latest))
      )
        void this.recoverHistoryGap(current, latest);
    }
  }
  private recoveryState(snapshot: NativeSnapshot) {
    return {
      retryOperationId: snapshot.session.retry_ready
        ? (snapshot.session.retry_operation_id ?? null)
        : null,
      inboxPending: this.inboxTurn.hasInboxRequest(snapshot.session.id),
      retryPending: this.inboxTurn.hasRetryRequest(snapshot.session.id),
      agentInitRetryRequired:
        snapshot.session.agent_init_retry_required === true,
      autoCompactionRetryAvailable:
        snapshot.session.auto_compaction_retry_available === true,
      sessionRecoveryUnknown: this.compaction.hasRecoveryRequest(snapshot.session.id),
      sessionRecoveryPending: this.compaction.isRecoveryActive(snapshot.session.id),
    };
  }
  private snapshot(
    snapshot: NativeSnapshot,
    previous = this.subscription?.snapshot,
    target = snapshot,
    canonicalUnchanged = false,
  ) {
    snapshot = retainLoadedMessages(snapshot, previous);
    const display = this.displayRead;
    if (display && display.lineage === snapshot.history_view?.lineage &&
      display.subscription.snapshot.session.id === snapshot.session.id && display.evidence.size) {
      snapshot = { ...snapshot, messages: snapshot.messages.map((message) => mergeDisplayMessage(message, display.evidence.get(message.id))) };
    }
    const staleProjection =
      snapshot.session.id === this.state.sessionId &&
      snapshot.session.revision <
        (this.state.sessions.find((item) => item.id === snapshot.session.id)
          ?.revision ?? 0);
    if (this.subscription?.snapshot.session.id === snapshot.session.id) {
      const outstanding = this.historyTargets.get(this.subscription);
      const latest =
        outstanding &&
        sameSelectedHistory(outstanding, target) &&
        coherentHistoryRange(outstanding) &&
        coherentHistoryRange(target) &&
        outstanding.history_view!.end_cursor > target.history_view!.end_cursor
          ? outstanding
          : target;
      this.historyTargets.set(this.subscription, latest);
      if (
        sameSelectedHistory(snapshot, latest) &&
        coherentHistoryRange(snapshot) &&
        coherentHistoryRange(latest)
      )
        snapshot = {
          ...snapshot,
          history_gap:
            snapshot.history_view!.end_cursor < latest.history_view!.end_cursor,
        };
      // The selected stream needs these rows for its next upsert even when
      // the separate session list has already seen a newer metadata revision.
      this.subscription.snapshot = snapshot;
      // Metadata carries no new range evidence and cannot retry a failed read.
      if (snapshot.history_gap && !canonicalUnchanged)
        void this.recoverHistoryGap(this.subscription, latest);
    }
    if (staleProjection) {
      for (const receipt of snapshot.operations)
        this.inboxTurn.reconcileSubmission(receipt);
      return;
    }
    this.upsert(snapshot.session);
    const selectedDisplay = display?.lineage === snapshot.history_view?.lineage &&
      display?.subscription.snapshot.session.id === snapshot.session.id ? display : null;
    const presentation = selectedDisplay?.failedEvidence.size ? {
      ...snapshot,
      operations: snapshot.operations.map((operation) => {
        const content = selectedDisplay.failedEvidence.get(operation.id);
        const result = operation.result as { partial_output?: NativePartialOutput } | null;
        return content && result?.partial_output?.display_ref ? {
          ...operation, result: { ...result, partial_output: { ...result.partial_output, ...content } },
        } : operation;
      }),
    } : snapshot;
    const nextTranscript = {
      ...applySnapshot(
        presentation,
        this.state.transcript,
        this.api.base,
        canonicalUnchanged,
      ),
      ...(snapshot.display
        ? { displayCoverage: snapshot.display.coverage }
        : {}),
      pendingPermission: this.permissions.projection(),
      interrupting:
        this.interruptFence?.sessionId === snapshot.session.id &&
        snapshot.session.status === "running",
    };
    this.imageFallbacks.applyToTranscript(
      this.currentMemoryScope(),
      snapshot.session.id,
      nextTranscript,
    );
    this.update({
      transcript: nextTranscript,
      policy: snapshot.permission,
      history: snapshot.history,
      historyAvailable: snapshot.history_available ?? null,
      travelFailure: snapshot.travel_failure ?? null,
      ...this.recoveryState(snapshot),
      sessions: [...this.state.sessions],
      draftMode: snapshot.session.mode ?? "",
      draftAgent: snapshot.session.agent ?? "",
      historyTruncated: snapshot.messages_truncated === true,
      publicState: snapshot.state ?? null,
      executionHistory:
        snapshot.executions ??
        (this.state.executionHistorySessionId === snapshot.session.id
          ? (this.state.executionHistory ?? [])
          : []),
      executionHistorySessionId: snapshot.session.id,
      executionHistoryTruncated: snapshot.executions_truncated === true,
      statistics: snapshot.statistics ?? null,
      publicStateOmitted: snapshot.state_omitted === true,
      slashCatalog: Array.isArray(snapshot.slash_catalog)
        ? snapshot.slash_catalog
        : this.state.sessionId === snapshot.session.id
          ? this.state.slashCatalog
          : [],
      selectedClientInvocationIds: (
        snapshot.client_tools as ClientCatalog | undefined
      )?.selected_invocation_ids,
    });
    if (!canonicalUnchanged && this.subscription && target.display?.high_water) {
      this.requestDisplay(this.subscription, target.messages);
    }
    if (this.subscription) {
      const failures = snapshot.operations.filter((operation) =>
        ["failed", "cancelled"].includes(operation.status) &&
        (operation.result as { partial_output?: NativePartialOutput } | null)?.partial_output?.display_ref,
      );
      if (failures.length) this.requestDisplay(this.subscription, [], false, null, failures.map((operation) => operation.id));
    }
    if (snapshot.executions_omitted === true)
      void this.refreshExecutionHistory(snapshot.session.id);
    if (
      this.interruptFence?.sessionId === snapshot.session.id &&
      snapshot.session.status !== "running"
    )
      this.releaseInterrupt();
    if (snapshot.client_tools && this.clientTools.binding) {
      this.clientTools.reconcileSnapshot(snapshot.client_tools as ClientBinding);
    }
    this.projectClientTools();
    this.compaction.syncCompact(snapshot);
    for (const receipt of snapshot.operations)
      this.inboxTurn.reconcileSubmission(receipt);
    if (this.inboxTurn.hasUnknownSubmission(snapshot.session.id))
      this.update({ isCreatingSession: true });
  }
  /** Visited sessions, least recent first. Memory only: never browser storage. */
  private memoryScope: string | null = null;
  /** Private cached views and image URLs never cross an owner/server boundary. */
  private previewSockets = new Set<SessionSocket>();
  private clearSessionMemory() {
    for (const socket of this.previewSockets) socket.stop();
    this.previewSockets.clear();
    this.releaseInterrupt();
    this.creationObserver = null;
    for (const entry of this.state.savedCreations)
      for (const image of entry.composerImages) URL.revokeObjectURL(image.previewUrl);
    if (this.state.savedCreations.length) this.update({ savedCreations: [] });
    this.compaction.clearRecovery();
    this.imageFallbacks.clearAll();
    this.sessionCache.clear();
    if (this.homeDraft) {
      for (const image of this.homeDraft.composerImages)
        URL.revokeObjectURL(image.previewUrl);
      this.homeDraft = null;
    }
    for (const draft of this.drafts.values())
      for (const image of draft.composerImages)
        URL.revokeObjectURL(image.previewUrl);
    this.drafts.clear();
    this.memoryScope = null;
  }
  private sessionCache = new Map<
    string,
    { snapshot: NativeSnapshot; transcript: Transcript }
  >();
  /** Unsent Home (new-conversation) composer draft retained across session switches. Memory only. */
  private homeDraft: {
    composer: string;
    composerImages: ComposerImage[];
    composerSlashChips: SlashInvocationInput[];
  } | null = null;
  /** Per-session composer drafts, images and slash chips included. Memory only. */
  private drafts = new Map<
    string,
    {
      composer: string;
      composerImages: ComposerImage[];
      composerSlashChips: SlashInvocationInput[];
    }
  >();
  private cacheSession() {
    const current = this.subscription;
    const id = this.state.sessionId;
    if (
      !this.memoryScope ||
      !current ||
      !id ||
      current.snapshot.session.id !== id
    )
      return;
    this.sessionCache.delete(id);
    this.sessionCache.set(id, {
      snapshot: structuredClone(current.snapshot),
      transcript: structuredClone(this.state.transcript),
    });
    while (this.sessionCache.size > SESSION_CACHE_LIMIT)
      this.sessionCache.delete(this.sessionCache.keys().next().value!);
  }
  private forgetSession(id: string) {
    this.imageFallbacks.clearSession(id);
    this.sessionCache.delete(id);
    const draft = this.drafts.get(id);
    if (draft)
      for (const image of draft.composerImages)
        URL.revokeObjectURL(image.previewUrl);
    this.drafts.delete(id);
  }
  /** Keep the outgoing session's (or Home's) draft and show the incoming one's. */
  private swapComposer(from: string | null, to: string | null) {
    ++this.draftEpoch;
    this.intakeCount = 0;
    const hasDraft = !!(
      this.state.composer ||
      this.state.composerImages.length ||
      this.state.composerSlashChips.length
    );
    if (from === null) {
      if (
        this.homeDraft &&
        this.homeDraft.composerImages !== this.state.composerImages
      ) {
        for (const image of this.homeDraft.composerImages)
          URL.revokeObjectURL(image.previewUrl);
      }
      this.homeDraft = hasDraft
        ? {
            composer: this.state.composer,
            composerImages: this.state.composerImages,
            composerSlashChips: this.state.composerSlashChips,
          }
        : null;
    } else if (hasDraft) {
      this.drafts.set(from, {
        composer: this.state.composer,
        composerImages: this.state.composerImages,
        composerSlashChips: this.state.composerSlashChips,
      });
    } else {
      this.drafts.delete(from);
      for (const image of this.state.composerImages)
        URL.revokeObjectURL(image.previewUrl);
    }
    const draft = to === null ? this.homeDraft : this.drafts.get(to);
    if (to === null) this.homeDraft = null;
    else this.drafts.delete(to);
    this.update({
      composer: draft?.composer ?? "",
      composerImages: draft?.composerImages ?? [],
      composerSlashChips: draft?.composerSlashChips ?? [],
      imageIntakePending: false,
    });
  }
  private recordFirstFrame(id: string, started: number, source: string) {
    if (typeof requestAnimationFrame === "undefined") return;
    requestAnimationFrame(() => {
      const elapsed = performance.now() - started;
      const target = globalThis as unknown as {
        __mcSwitchFrames?: { id: string; source: string; ms: number }[];
      };
      (target.__mcSwitchFrames ??= []).push({ id, source, ms: elapsed });
      traceEvent("session.first_frame", {
        sessionId: id,
        outcome: "succeeded",
        elapsedMs: elapsed,
        code: source,
      });
    });
  }
  /** A reopened socket arrives with a fresh barrier. Adopt it in place and
   * rebind the executor: the closed socket released its lease. */
  private resubscribed(
    socket: SessionSocket,
    subscription: NativeSubscription,
  ) {
    if (
      socket !== this.sessionSocket ||
      socket.sessionId !== this.state.sessionId
    )
      return;
    const previous = this.subscription;
    this.socketWindows.set(subscription, subscription.snapshot);
    this.subscription = subscription;
    if (
      previous &&
      this.loadedSubscriptions.has(previous) &&
      previous.snapshot.session.id === subscription.snapshot.session.id &&
      sameSelectedHistory(previous.snapshot, subscription.snapshot)
    )
      this.loadedSubscriptions.add(subscription);
    this.snapshot(subscription.snapshot, previous?.snapshot);
    this.update({ imageRetryEpoch: (this.state.imageRetryEpoch ?? 0) + 1 });
    if (subscription.snapshot.session.status === "running")
      this.requestDisplay(subscription, [], true);
    this.recordAppliedSessionBoundary(subscription, subscription.sequence);
    this.permissions.refresh(subscription.pending?.permissions ?? null);
    this.roundLimits.refresh(subscription.pending?.round_limits ?? null);
    if (this.clientTools.sessionId === subscription.snapshot.session.id)
      void this.bindClientTools(
        subscription.snapshot.session.id,
        subscription.snapshot,
        this.attaching,
      ).catch((error) => this.toast(String(error)));
  }
  private async bindClientTools(
    id: string,
    snapshot: NativeSnapshot,
    ticket: number,
  ) {
    if (!this.supports("client_tools.bind")) return;
    const catalog = snapshot.client_tools as ClientCatalog | undefined;
    if (!catalog) return;
    if (ticket === this.attaching && this.state.sessionId === id)
      await this.clientTools.bind(id, catalog);
  }
  private async claimCreation(id: string) {
    if (this.creationObserver !== id) return;
    const subscription = this.subscription;
    const ticket = this.attaching;
    if (subscription?.snapshot.session.id !== id || this.openingSession)
      throw Error(t("sessionRecovery.unavailable"));
    await this.bindClientTools(id, subscription.snapshot, ticket);
    if (ticket !== this.attaching || this.state.sessionId !== id || this.subscription !== subscription)
      throw Error(t("sessionRecovery.unavailable"));
    this.creationObserver = null;
  }
  async attach(
    id: string,
    preserveComposer = false,
    historyOnly = false,
    requireOpen = false,
    activateRuntime = true,
    stillRequested?: () => boolean,
  ) {
    if (this.state.pendingSessionCreation || !this.state.authSession?.authenticated || this.openingSession?.id === id) return;
    const outgoingOpening = this.openingSession;
    if (outgoingOpening) {
      this.attaching++;
      this.openingSession = null;
      outgoingOpening.socket.stop("selection_replaced");
      outgoingOpening.restore();
    }
    // An already-selected Session shares its observer's refresh instead of
    // competing with a second subscription for the same ID.
    const committed = this.sessionSocket;
    if (this.state.sessionId === id && committed?.selectedId === id) {
      if (outgoingOpening) this.update({ sessionAttachingId: null });
      this.deferredSessionRecovery = null;
      const ticket = this.attaching;
      const recovering = !!committed.status;
      const subscription = await committed.refresh();
      this.update({ imageRetryEpoch: (this.state.imageRetryEpoch ?? 0) + 1 });
      // Joining a transport recovery restores observation only. Explicit
      // healthy-session navigation retains its existing activation behavior.
      if (recovering || historyOnly || !activateRuntime ||
          ticket !== this.attaching || committed !== this.sessionSocket ||
          this.state.sessionId !== id) return;
      if (this.creationObserver === id) await this.claimCreation(id);
      await this.activateSelectedSession(id, ticket, subscription, requireOpen);
      return;
    }
    const ticket = ++this.attaching;
    const changing = id !== this.state.sessionId;
    const selectedRoute = () => {
      const route = parseLocation(location.pathname, location.hash);
      if (route.page === "dashboard")
        return changing && this.state.viewMode === "plugin-management"
          ? { viewMode: "chat" as const } : {};
      const sameSession = route.sessionId === id;
      const expanded = sameSession && route.page === "plugin";
      const management = sameSession && route.viewMode === "plugin-management";
      return {
        page: expanded ? route.page : "conversation",
        pluginId: expanded ? route.pluginId ?? null : null,
        ...(management ? { viewMode: "plugin-management" as const, rightOverlayOpen: false }
          : this.state.viewMode === "plugin-management" ? { viewMode: "chat" as const }
          : {}),
      };
    };
    const interactionId = crypto.randomUUID();
    const started = performance.now();
    traceEvent("session.attach", {
      interactionId,
      sessionId: id,
      outcome: "started",
    });
    const popupAtAttach = this.state.popup;
    const scope = JSON.stringify([
      this.api.base,
      this.state.authSession.principal?.owner,
    ]);
    if (scope !== this.memoryScope) this.clearSessionMemory();
    this.memoryScope = scope;
    if (changing) {
      this.imageFallbacks.retainSession(scope, id);
      this.releaseInterrupt();
    }
    const previous = this.subscription;
    const outgoing = this.state.sessionId;
    // A visited session renders from memory before any I/O. Its attachment
    // then resumes from the cached boundary and applies only what changed.
    // A conditional return must not preview a Session before committing navigation.
    const cached = changing && !stillRequested ? this.sessionCache.get(id) : undefined;
    let shown: {
      sessionId: string | null;
      page: AppState["page"];
      transcript: Transcript;
      subscription: NativeSubscription | null;
      swapped: boolean;
      view: Partial<AppState>;
    } | null = null;
    if (cached) {
      this.cacheSession();
      shown = {
        sessionId: this.state.sessionId,
        page: this.state.page,
        transcript: this.state.transcript,
        subscription: previous,
        swapped: !preserveComposer,
        view: {
          statistics: this.state.statistics,
          viewMode: this.state.viewMode,
          pluginId: this.state.pluginId,
          retryOperationId: this.state.retryOperationId,
          inboxPending: this.state.inboxPending,
          retryPending: this.state.retryPending,
          agentInitRetryRequired: this.state.agentInitRetryRequired,
          autoCompactionRetryAvailable: this.state.autoCompactionRetryAvailable,
          sessionRecoveryUnknown: this.state.sessionRecoveryUnknown,
          sessionRecoveryPending: this.state.sessionRecoveryPending,
          historyTruncated: this.state.historyTruncated,
          publicState: this.state.publicState,
          executionHistory: this.state.executionHistory,
          executionHistorySessionId: this.state.executionHistorySessionId,
          executionHistoryTruncated: this.state.executionHistoryTruncated,
          policy: this.state.policy,
          history: this.state.history,
          historyAvailable: this.state.historyAvailable,
          travelFailure: this.state.travelFailure,
          slashCatalog: this.state.slashCatalog,
        },
      };
      // The outgoing subscription's events no longer describe the view.
      this.subscription = null;
      this.composerRoute++;
      if (!preserveComposer) this.swapComposer(outgoing, id);
      const transcript = {
        ...structuredClone(cached.transcript),
        pendingPermission: null,
      };
      suspendPreviews(transcript);
      this.update({
        sessionId: id,
        ...selectedRoute(),
        sessionAttachingId: id,
        sessionTransportRecovery: null,
        transcript,
        statistics: cached.snapshot.statistics ?? null,
        ...this.recoveryState(cached.snapshot),
        historyTruncated: cached.snapshot.messages_truncated === true,
        publicState: cached.snapshot.state ?? null,
        executionHistory: cached.snapshot.executions ?? [],
        executionHistorySessionId: cached.snapshot.session.id,
        executionHistoryTruncated:
          cached.snapshot.executions_truncated === true,
        policy: cached.snapshot.permission,
        history: cached.snapshot.history,
        historyAvailable: cached.snapshot.history_available ?? null,
        travelFailure: cached.snapshot.travel_failure ?? null,
        slashCatalog: cached.snapshot.slash_catalog ?? [],
      });
      this.recordFirstFrame(id, started, "cache");
    } else if (changing) this.cacheSession();
    // Install the replacement only after its coherent view arrives. A failed
    // attachment keeps the previous conversation available for an explicit retry.
    this.update({ sessionAttachingId: id });
    const base =
      previous?.snapshot.session.id === id
        ? previous.snapshot
        : cached?.snapshot;
    const socket = new SessionSocket(
      (path) => this.api.url(path),
      () => this.displaySubscriptionParams(id),
      (view) => this.appliedSessionBoundaries.get(view),
      () => this.api.applicationFrameBytes,
      () => this.state.capabilities?.features.session_bootstrap_batches === true,
    );
    const restore = () => {
      if (!shown) return;
      if (shown.swapped) this.swapComposer(id, shown.sessionId);
      this.composerRoute++;
      this.subscription = shown.subscription;
      this.update({
        ...shown.view,
        sessionId: shown.sessionId,
        sessionTransportRecovery: this.sessionSocket?.status ?? null,
        page: shown.page,
        transcript: shown.transcript,
      });
      // Frames of the outgoing subscription were not applied during preview.
      if (shown.subscription) this.deferredSessionRecovery = this.sessionSocket;
    };
    this.openingSession = { id, socket, restore };
    let subscription: NativeSubscription;
    try {
      subscription = await socket.open(
        id,
        this.displaySubscriptionParams(id),
        {
          event: (event, textBytes, wireSequence) => {
            if (this.sessionSocket === socket) this.receive(event, textBytes, wireSequence);
          },
          resubscribed: (next) => this.resubscribed(socket, next),
          authRequired: () => this.requireAuth(),
          recovery: (status) => {
            if (this.sessionSocket !== socket) return;
            if (status) this.clientTools.transportDisconnected(id);
            if (this.state.sessionId !== id) return;
            if (status) {
              this.suspendReceive(false);
              suspendPreviews(this.state.transcript);
              this.update({
                sessionTransportRecovery: status,
                transcript: { ...this.state.transcript },
              });
              return;
            }
            this.update({ sessionTransportRecovery: status });
          },
        },
      );
    } catch (error) {
      socket.stop();
      traceEvent("session.attach", {
        interactionId,
        sessionId: id,
        outcome: ticket !== this.attaching ? "stale" : "failed",
        code: error instanceof CommandError ? error.code : "client_error",
      });
      if (ticket !== this.attaching || this.openingSession?.socket !== socket) return;
      restore();
      const recovery = this.deferredSessionRecovery;
      this.deferredSessionRecovery = null;
      if (recovery && recovery === this.sessionSocket) recovery.reconnect();
      throw error;
    } finally {
      if (this.openingSession?.socket === socket) {
        this.openingSession = null;
        this.update({ sessionAttachingId: null });
      }
    }
    if (ticket !== this.attaching || !socket.sessionId || (stillRequested && !stillRequested())) {
      traceEvent("session.attach", {
        interactionId,
        sessionId: id,
        outcome: "stale",
      });
      // A newer attach already replaced this socket. Closing it releases the
      // subscription the server opened for the stale selection.
      socket.stop();
      return;
    }
    // The visible conversation retains its executor and questions until the
    // replacement view commits. In particular, an old executor release must
    // not precede the target attachment on the socket's control lane.
    if (changing) {
      this.update({
        historyMutationPending: false,
        inboxPending: this.inboxTurn.hasInboxRequest(id),
        retryPending: this.inboxTurn.hasRetryRequest(id),
        retryOperationId: null,
      });
      this.permissions.reset(id);
      this.details.bumpAllReads();
      this.update({
        childList: null,
        childListError: null,
        childListLoading: false,
        popup:
          this.state.popup !== popupAtAttach &&
          ["search", "settings"].includes(this.state.popup.type)
            ? this.state.popup
            : { type: "none" },
      });
      this.clientTools.reset();
    }
    this.socketWindows.set(subscription, subscription.snapshot);
    this.subscription = subscription;
    if (
      previous &&
      this.loadedSubscriptions.has(previous) &&
      previous.snapshot.session.id === subscription.snapshot.session.id &&
      sameSelectedHistory(previous.snapshot, subscription.snapshot)
    )
      this.loadedSubscriptions.add(subscription);
    // Commit before releasing the old socket: its close frees the executor
    // lease, and the replacement claims it afterwards.
    const retired = this.sessionSocket;
    this.sessionSocket = socket;
    if (historyOnly && !activateRuntime) this.creationObserver = id;
    else if (changing) this.creationObserver = null;
    this.deferredSessionRecovery = null;
    retired?.stop("selection_replaced");
    if (changing && !shown) {
      this.composerRoute++;
      if (!preserveComposer) this.swapComposer(outgoing, id);
    }
    this.update({
      sessionId: id,
      ...selectedRoute(),
      sessionTransportRecovery: null,
      connection: "ws",
      ...(changing
        ? { modeSelectionPending: false, modelSelectionPending: false }
        : {}),
      ...(changing && !preserveComposer ? { isCreatingSession: false } : {}),
    });
    if (parseLocation(location.pathname, location.hash).sessionId === id)
      this.rememberSessionRoute();
    this.snapshot(subscription.snapshot, base ?? previous?.snapshot);
    this.update({ imageRetryEpoch: (this.state.imageRetryEpoch ?? 0) + 1 });
    if (subscription.snapshot.session.status === "running")
      this.requestDisplay(subscription, [], true);
    this.recordAppliedSessionBoundary(subscription, subscription.sequence);
    if (changing && !shown) this.recordFirstFrame(id, started, "server");
    if (this.state.popup.type === "subagentDetail" && this.state.popup.detail)
      void this.details.hydrateChildDisplay(
        this.state.popup.detail,
        this.details.currentChildRead,
        this.lifecycle,
      );
    traceEvent("session.snapshot.applied", {
      interactionId,
      sessionId: id,
      outcome: "succeeded",
      count: subscription.snapshot.messages.length,
    });
    // Paging reconciliation only replaces the observation subscription. It must
    // not claim the client executor or open/resume a runtime as a side effect.
    // Closing the previous socket already released its executor lease, so the
    // same selection rebinds on the replacement without reopening the runtime.
    if (historyOnly) {
      if (ticket === this.attaching && this.clientTools.sessionId === id)
        await this.bindClientTools(id, subscription.snapshot, ticket);
      return;
    }
    await this.bindClientTools(id, subscription.snapshot, ticket);
    if (ticket !== this.attaching || this.state.sessionId !== id) return;
    if (this.permissions.parent !== id) this.permissions.reset(id);
    // Pending requests arrive with the attachment; no follow-up queries.
    this.permissions.refresh(
      (subscription.pending?.permissions ?? null) as PermissionRequests | null,
    );
    this.roundLimits.refresh(subscription.pending?.round_limits ?? null);
    if (!activateRuntime) {
      if (changing) location.hash = sessionPath(id);
      return;
    }
    await this.activateSelectedSession(id, ticket, subscription, requireOpen);
  }
  private async activateSelectedSession(
    id: string,
    ticket: number,
    subscription: NativeSubscription,
    requireOpen: boolean,
  ) {
    this.creationObserver = null;
    const projectId = subscription.snapshot.session.project_id ?? this.state.sessions.find(
      (session) => session.id === id,
    )?.projectID;
    const freshInitialization =
      subscription.snapshot.session.agent_initialization_deferred === true;
    const route = parseLocation(location.pathname, location.hash);
    if (
      route.page !== "dashboard" &&
      !(route.sessionId === id && (route.viewMode === "plugin-management" || route.page === "plugin"))
    )
      location.hash = sessionPath(id);
    const historyError = subscription.snapshot.history_recovery_error;
    if (historyError) {
      if (ticket === this.attaching) {
        const message = historyError.code === "history_format_unsupported"
          ? t("conversation.historyFormatUnsupported", {
              format: historyError.format ?? 5,
              required: historyError.required_format ?? 6,
            })
          : t("conversation.historyReadOnly");
        this.toast(message, "error");
      }
      return;
    }
    if (subscription.snapshot.session.host_flavor === "browser_sandbox") {
      try {
        await this.host.connectBrowserConversation(id);
        const current = () => ticket === this.attaching && this.state.sessionId === id;
        if (current()) {
          const opened = await this.host.openHostSession(null, id, current);
          if (opened && freshInitialization && current())
            this.snapshot(opened);
          if (!opened && requireOpen && current()) throw Error(t("sessionRecovery.initNotice"));
        }
      } catch (error) {
        if (requireOpen) throw error;
        if (ticket === this.attaching) this.toast(String(error));
      }
    } else if (projectId) {
      // History is already mounted. This attachment alone owns activation.
      await this.host.resumeProject(projectId, "resume_project:attach", false);
      if (ticket !== this.attaching || this.state.sessionId !== id) return;
      if (!this.host.hostReadyFor(projectId) || !this.state.hostConnection?.catalogReady) {
        if (requireOpen)
          throw new CommandError(
            this.state.hostConnection?.cause?.code ?? "host_detached",
            this.state.hostConnection?.cause?.message ??
              t("host.readiness.reconnectRequired"),
          );
        return;
      }
      if (this.state.hostConnection?.restoringSession) {
        const attachment = { attempt: this.host.attempt, projectId };
        this.host.setAttachment(attachment);
        try {
          const cycle = this.lifecycle;
          const attempt = this.host.attempt;
          const revision = this.host.stateRevision;
          const owner = this.state.authSession?.principal?.owner;
          const current = () =>
            ticket === this.attaching &&
            revision === this.host.stateRevision &&
            owner === this.state.authSession?.principal?.owner &&
            this.host.hostReadyFor(projectId) &&
            this.state.sessionId === id &&
            cycle === this.lifecycle &&
            attempt === this.host.attempt;
          const opened = await this.host.openHostSession(projectId, id, current);
          if (opened && freshInitialization && current()) this.snapshot(opened);
          if (
            (opened || this.state.agentInitRetryRequired) &&
            current() &&
            this.state.hostConnection?.projectId === projectId
          )
            this.update({
              hostConnection: {
                ...this.state.hostConnection,
                restoringSession: false,
              },
            });
          if (!opened && requireOpen && current()) throw Error(t("sessionRecovery.initNotice"));
        } catch (error) {
          if (requireOpen) throw error;
          if (ticket === this.attaching)
            this.toast(error instanceof Error ? error.message : String(error));
        } finally {
          this.host.clearAttachment(attachment);
        }
      }
    }
  }
  private displaySubscriptionParams(id: string): {
    history_lineage?: string;
  } {
    const lineage =
      (this.state.sessionId === id
        ? this.state.transcript.historyView?.lineage
        : undefined) ??
      (this.subscription?.snapshot.session.id === id
        ? this.subscription.snapshot.history_view?.lineage
        : this.sessionCache.get(id)?.snapshot.history_view?.lineage);
    return { history_lineage: lineage };
  }
  private appliedSessionBoundaries = new WeakMap<NativeSubscription, { applied: number }>();
  private recordAppliedSessionBoundary(subscription: NativeSubscription, applied: number) {
    this.appliedSessionBoundaries.set(subscription, { applied });
  }
  private droppedPreview: {
    subscription: NativeSubscription;
    through: number;
    from: number;
    wireSequence: number;
  } | null = null;
  private displayRead: {
    subscription: NativeSubscription;
    lineage: string;
    messages: Set<string>;
    verified: Set<string>;
    evidence: Map<string, NativeDisplayMessageEvidence>;
    failures: Set<string>;
    verifiedFailures: Set<string>;
    failedEvidence: Map<string, { text?: string; reasoning?: string }>;
    preview: boolean;
    attempt: string | null;
    running: boolean;
  } | null = null;
  private requestDisplay(
    subscription: NativeSubscription,
    messages: NativeSnapshot["messages"] = [],
    preview = false,
    attempt: string | null = null,
    failures: string[] = [],
  ) {
    const lineage = subscription.snapshot.history_view?.lineage;
    if (!lineage || !this.supports("display.blocks")) return;
    if (this.displayRead?.subscription !== subscription || this.displayRead.lineage !== lineage) {
      this.displayRead = { subscription, lineage, messages: new Set(), verified: new Set(), evidence: new Map(),
        failures: new Set(), verifiedFailures: new Set(), failedEvidence: new Map(),
        preview: false, attempt: null, running: false };
    }
    const read = this.displayRead;
    for (const message of messages) {
      if (!read.verified.has(message.id)) read.messages.add(message.id);
    }
    for (const operation of failures) {
      if (!read.verifiedFailures.has(operation)) read.failures.add(operation);
    }
    if (preview) {
      read.preview = true;
      read.attempt = attempt;
    }
    if (read.running || (!read.messages.size && !read.preview && !read.failures.size)) return;
    read.running = true;
    setTimeout(() => void this.readDisplay(read), 16);
  }
  private async readDisplay(read: NonNullable<AppStore["displayRead"]>) {
    const sessionId = read.subscription.snapshot.session.id;
    const current = () => this.displayRead === read && this.subscription === read.subscription &&
      this.receiveSuspended !== read.subscription && this.state.sessionId === sessionId &&
      this.state.transcript.historyView?.lineage === read.lineage;
    try {
      while (current() && (read.messages.size || read.preview || read.failures.size)) {
        const messages = [...read.messages].slice(0, 64);
        const failed = messages.length ? undefined : read.failures.values().next().value;
        const preview = messages.length === 0 && !failed && read.preview;
        const attempt = preview ? read.attempt : null;
        if (preview) {
          read.preview = false;
          read.attempt = null;
        }
        if (failed) {
          read.failures.delete(failed);
          read.verifiedFailures.add(failed);
        }
        for (const id of messages) read.messages.delete(id);
        await readDisplayWindow(read.lineage, current, (cursor) => this.call<NativeDisplayBlockPage>(
          "display.blocks", { history_lineage: read.lineage, message_ids: messages,
            active_preview: preview, attempt_id: attempt, failed_operation_id: failed, cursor }, sessionId,
        ), (blocks, coverage, evidence) => {
          if (failed) {
            const content = read.failedEvidence.get(failed) ?? {};
            for (const block of blocks) {
              const type = block.block.block_type;
              if (type === "text" || type === "reasoning") content[type] = (content[type] ?? "") + block.text;
            }
            read.failedEvidence.set(failed, content);
            this.snapshot(read.subscription.snapshot, undefined, read.subscription.snapshot, true);
            return;
          }
          const loaded = new Set(read.subscription.snapshot.messages.map((message) => message.id));
          let enrich = false;
          for (const [id, message] of Object.entries(evidence ?? {})) {
            if (!loaded.has(id)) continue;
            read.evidence.set(id, message);
            enrich = true;
          }
          if (enrich) this.snapshot(read.subscription.snapshot, undefined, read.subscription.snapshot, true);
          const transcript = this.state.transcript;
          applyDisplayWindow(transcript, sessionId, blocks.filter((block) => !block.message_id || loaded.has(block.message_id)));
          this.update({ transcript: { ...transcript, displayCoverage: coverage } });
        });
        if (current()) for (const id of messages) {
          read.verified.add(id);
          read.messages.delete(id);
        }
      }
    } catch (error) {
      if (current()) reportDiagnostic("session_socket", "display.blocks", error, undefined, "warn");
    } finally {
      read.running = false;
      if (current() && (read.messages.size || read.preview || read.failures.size)) this.requestDisplay(read.subscription);
    }
  }
  private receiveQueue: {
    event: NativeEvent;
    subscription: NativeSubscription;
    bytes: number;
    wireSequence: number;
  }[] = [];
  private receiveQueueBytes = 0;
  private receiveTimer: ReturnType<typeof setTimeout> | null = null;
  private drainingReceive = false;
  private appliedPreview = 0;
  private receiveSuspended: NativeSubscription | null = null;
  private suspendReceive(reconnect = true) {
    const subscription = this.subscription;
    if (!subscription || this.receiveSuspended === subscription) return;
    this.flushReceivedDisplay();
    this.receiveSuspended = subscription;
    if (this.receiveTimer !== null) clearTimeout(this.receiveTimer);
    this.receiveTimer = null;
    this.receiveQueue = [];
    this.receiveQueueBytes = 0;
    this.droppedPreview = null;
    this.appliedPreview = 0;
    this.displayRead = null;
    if (reconnect) this.sessionSocket?.reconnect();
  }
  private pendingDisplayProjection: {
    transcript: Transcript;
    sessionId: string;
  } | null = null;
  private flushReceivedDisplay() {
    const pending = this.pendingDisplayProjection;
    this.pendingDisplayProjection = null;
    if (!pending || pending.transcript !== this.state.transcript) return;
    flushProjectedDisplay(pending.transcript, pending.sessionId);
    this.update({ transcript: { ...pending.transcript } });
  }
  private receiveQueueFits(bytes: number) {
    return this.receiveQueue.length < RECEIVE_FRAME_LIMIT &&
      this.receiveQueueBytes + bytes <= RECEIVE_BYTE_LIMIT;
  }
  private receive(event: NativeEvent, bytes: number, wireSequence: number) {
    const subscription = this.subscription;
    if (!subscription || this.receiveSuspended === subscription ||
      event.subscription_id !== subscription.subscription_id) return;
    const defer = canDeferLiveProjection(event);
    if (!defer) {
      if (this.receiveQueue.length || this.droppedPreview) this.drainReceive(true);
      if (this.subscription === subscription && this.receiveSuspended !== subscription)
        this.receiveNow(event, wireSequence);
      this.acknowledgePreview();
      return;
    }
    if (this.droppedPreview) {
      this.drainReceive();
      if (this.subscription !== subscription || this.receiveSuspended === subscription) return;
      if (this.droppedPreview) {
        this.droppedPreview.through = event.sequence;
        this.droppedPreview.wireSequence = wireSequence;
        this.observePreviewCredit(event);
        return;
      }
    }
    if (!this.receiveQueueFits(bytes)) {
      this.drainReceive();
      if (this.subscription !== subscription || this.receiveSuspended === subscription) return;
      if (!this.receiveQueueFits(bytes)) {
        this.droppedPreview = { subscription, through: event.sequence, from: event.sequence, wireSequence };
        this.observePreviewCredit(event);
        return;
      }
    }
    this.receiveQueue.push({ event, subscription, bytes, wireSequence });
    this.receiveQueueBytes += bytes;
    if (this.receiveTimer === null)
      this.receiveTimer = setTimeout(() => this.drainReceive(), 0);
  }
  private drainReceive(throughReliableBoundary = false) {
    if (this.receiveTimer !== null) clearTimeout(this.receiveTimer);
    this.receiveTimer = null;
    const started = performance.now();
    this.drainingReceive = true;
    try {
      do {
        const next = this.receiveQueue.shift();
        if (!next) break;
        this.receiveQueueBytes -= next.bytes;
        // A replacement subscribe owns its own ordered stream. Unprocessed old
        // bytes never certify receipt on that replacement's watermark.
        if (next.subscription === this.subscription)
          this.receiveNow(next.event, next.wireSequence);
      } while (this.receiveQueue.length && (throughReliableBoundary || performance.now() - started < 8));
      const dropped = this.droppedPreview;
      if (!this.receiveQueue.length && dropped) {
        this.droppedPreview = null;
        if (dropped.subscription === this.subscription && dropped.from === dropped.subscription.sequence + 1) {
          dropped.subscription.sequence = dropped.through;
          this.recordAppliedSessionBoundary(dropped.subscription, dropped.wireSequence);
          this.requestDisplay(dropped.subscription, [], true);
        }
      }
    } finally {
      this.flushReceivedDisplay();
      this.acknowledgePreview();
      this.drainingReceive = false;
      if (this.receiveQueue.length && this.receiveTimer === null)
        this.receiveTimer = setTimeout(() => this.drainReceive(), 0);
    }
  }
  private receiveNow(event: NativeEvent, wireSequence: number) {
    const subscription = this.subscription;
    const applied = this.applyReceivedEvent(event, wireSequence);
    if (applied && subscription && subscription === this.subscription) {
      this.recordAppliedSessionBoundary(subscription, wireSequence);
      this.observePreviewCredit(event);
    }
  }
  private observePreviewCredit(event: NativeEvent) {
    if (event.event === "model_observation" && typeof event.data.preview_progress === "number" &&
      Number.isSafeInteger(event.data.preview_progress) && event.data.preview_progress > this.appliedPreview)
      this.appliedPreview = event.data.preview_progress;
  }
  private acknowledgePreview() {
    if (!this.appliedPreview) return;
    this.sessionSocket?.acknowledgeDisplay(this.appliedPreview);
    this.appliedPreview = 0;
  }
  private applyReceivedEvent(event: NativeEvent, wireSequence: number): boolean | undefined {
    if (!this.subscription || this.receiveSuspended === this.subscription)
      return;
    const order = subscriptionOrder(this.subscription, event);
    if (order === "other" || order === "duplicate") return;
    if (event.event === "turn")
      this.plugins.registry?.observe("runtime-event", {
        event: "turn",
        operation_id: event.data.id ?? null,
        status: event.data.status ?? null,
        method: event.data.method ?? null,
      });
    if (event.event === "session")
      this.plugins.registry?.observe("runtime-event", {
        event: "session",
        session_id: event.data.id,
        status: event.data.status,
      });
    if (
      event.event === "host_detached" &&
      event.generation === this.subscription.generation
    ) {
      const projectId = this.state.sessions.find(
        (session) => session.id === event.session_id,
      )?.projectID;
      // project.attach deliberately suspends the previous Session admission.
      // Its generation-less notice must not revoke the replacement attempt.
      // Attachment identity and explicit session.open + subscribe below still
      // have to succeed; relay failures and detached API responses remain fatal.
      const establishing =
        this.host.attachment?.attempt === this.host.attempt &&
        this.host.attachment?.projectId === projectId;
      const data = event.data as { readiness?: NativeHostReadiness };
      if (!establishing || data.readiness) {
        this.host.suspendHost(projectId ?? undefined, undefined, data.readiness);
        void this.host.observeHostChange(false, true);
      }
    }
    if (order === "gap" || event.event === "resync_required") {
      reportDiagnostic(
        "session_socket",
        "resync",
        {
          code: order === "gap" ? "sequence_gap" : "resync_required",
          message: "Session event stream requires reconciliation",
          details: {
            operation: event.event,
            received_sequence: wireSequence,
            applied_sequence: this.appliedSessionBoundaries.get(this.subscription)?.applied,
          },
        },
        undefined,
        "warn",
      );
      // A transport gap suspends advisory updates, not already witnessed model
      // responses or execution details. The replacement barrier arrives through
      // `resubscribed` and reconciles retained identities in place.
      this.flushReceivedDisplay();
      suspendPreviews(this.state.transcript);
      this.update({ transcript: { ...this.state.transcript } });
      if (
        this.state.sessionAttachingId &&
        this.state.sessionAttachingId !== this.state.sessionId
      ) {
        // The explicit target owns the next selection. Retain this recovery
        // only for a failed target; a successful commit releases the old socket.
        this.deferredSessionRecovery = this.sessionSocket;
        this.suspendReceive(false);
      } else this.suspendReceive();
      return;
    }
    this.subscription.sequence = event.sequence;
    const deferredDisplay = this.drainingReceive && canDeferLiveProjection(event);
    if (!deferredDisplay) this.flushReceivedDisplay();
    if (this.fenced(event)) return true;
    if (deferredDisplay) {
      applyEvent(this.state.transcript, event, false);
      this.pendingDisplayProjection = {
        transcript: this.state.transcript,
        sessionId: event.session_id,
      };
      return true;
    }
    switch (event.event) {
      case "display.dirty":
        this.requestDisplay(this.subscription, [], true, event.data.attempt_id ?? null);
        return true;
      case "round_limit.requested":
      case "round_limit.settled":
        this.roundLimits.receive(event);
        break;
      case "permission.updated":
      case "permission.requested":
        this.permissions.onPermissionRequested(event.data.request);
        break;
      case "permission.settled":
        this.permissions.onPermissionSettled(event.data);
        break;
      case "client_tools.lease_changed":
        this.clientTools.leaseChanged(event.data.executor_connected);
        break;
      case "client_tool.requested":
      case "client_tool.prepared":
      case "client_tool.paused":
      case "client_tool.settled":
      case "client_tool.cancel_requested":
        this.clientTools.receive(event.event, event.data.call);
        break;
      case "statistics.updated":
        if (isNativeStatistics(event.data)) {
          this.subscription.snapshot = {
            ...this.subscription.snapshot,
            statistics: event.data,
          };
          this.update({ statistics: event.data });
        }
        return true;
      case "compaction":
        this.compaction.compactLifecycle(event.session_id, event.data);
        break;
      case "executions.updated": {
        this.executionHistoryRevision++;
        const items = event.data.items;
        this.update({
          executionHistory: items,
        });
        this.subscription.snapshot = {
          ...this.subscription.snapshot,
          executions: items,
          executions_omitted: false,
        };
        break;
      }
      case "audit.available":
        this.update({ auditRevision: (this.state.auditRevision ?? 0) + 1 });
        return true;
      case "session.meta":
      case "blocks.page":
      case "blocks.upsert": {
        const wire = this.socketWindows.get(this.subscription)!;
        const next = materialize(wire, event.event, event.data);
        if (next.incomplete) {
          reportDiagnostic(
            "session_socket",
            "resync",
            {
              code: "incomplete_increment",
              message: "Session increment could not be applied to the current view",
              details: {
                operation: event.event,
                received_sequence: wireSequence,
                applied_sequence: this.appliedSessionBoundaries.get(this.subscription)?.applied,
              },
            },
            undefined,
            "warn",
          );
          this.suspendReceive();
          return;
        }
        if (event.event === "blocks.upsert" && event.data.transition) {
          this.update({
            transcript: {
              ...this.state.transcript,
              historyResetRevision: (this.state.transcript.historyResetRevision ?? 0) + 1,
            },
          });
          this.plugins.resetHistory();
        }
        this.socketWindows.set(this.subscription, next.view);
        if (event.event === "session.meta") {
          const projected = materialize(this.subscription.snapshot, event.event, event.data).view;
          this.snapshot(projected, undefined, this.historyTargets.get(this.subscription) ?? wire, true);
        } else {
          this.historyResetPending.delete(this.subscription);
          const { messages, messages_truncated, next_cursor, history_view } = next.view;
          this.snapshot({
            ...this.subscription.snapshot,
            messages,
            messages_truncated,
            next_cursor,
            history_view,
          });
        }
        return true;
      }
      case "history.reset":
        this.historyResetPending.add(this.subscription);
        this.historyTargets.delete(this.subscription);
        this.displayRead = null;
        this.update({
          transcript: {
            ...this.state.transcript,
            historyResetRevision:
              (this.state.transcript.historyResetRevision ?? 0) + 1,
          },
        });
        this.plugins.resetHistory();
        return true; // The authoritative blocks.page follows on this subscription.
      case "tool":
        applyEvent(this.state.transcript, event);
        void this.details.hydrateExecution(event);
        break;
      case "session":
        applyEvent(this.state.transcript, event);
        this.upsert(event.data);
        break;
      case "turn":
        applyEvent(this.state.transcript, event);
        this.inboxTurn.reconcileSubmission(event.data);
        break;
      case "model_observation":
      case "control_model":
      case "display.unavailable":
      case "child.display.available":
      case "child.display.unavailable":
        // Model and display traffic says nothing about the Project Host route.
        break;
      case "child.status":
        this.details.onChildStatus(event.data);
        break;
      case "child.permission.updated":
        this.details.onChildPermissionUpdated(event.data);
        break;
      case "host_connection":
        // A generation-less carrier notice is only an invalidation hint.
        void this.host.observeHostChange(false, true);
        break;
      case "host_detached":
        break;
      case "session.slash_catalog_updated":
        this.subscription.snapshot = {
          ...this.subscription.snapshot,
          slash_catalog: event.data.items,
        };
        this.update({ slashCatalog: event.data.items });
        return true;
      default: {
        const unhandled: never = event;
        return unhandled;
      }
    }
    // Tool, Session and Turn require projection before their side effects above.
    if (
      event.event !== "tool" &&
      event.event !== "session" &&
      event.event !== "turn"
    )
      applyEvent(this.state.transcript, event);
    this.update({
      transcript: { ...this.state.transcript },
    });
    return true;
  }
  /** Finish the generating blocks where they are, without waiting for the
   * runtime: text already shown is kept verbatim and nothing is re-rendered
   * but those live blocks. */
  private stopLocally(sessionId: string) {
    this.releaseInterrupt();
    const transcript = this.state.transcript;
    const operations = new Set<string>(
      transcript.turnLifecycle?.sessionId === sessionId
        ? transcript.turnLifecycle.activeOperationIds
        : [],
    );
    const stopped: Block[] = [];
    for (const block of transcript.blocks) {
      if (block.stream !== "streaming") continue;
      block.stream = "stopped";
      stopped.push(block);
      if (block.preview) operations.add(block.preview.operationId ?? "");
    }
    let release = () => {};
    const settled = new Promise<void>((resolve) => (release = resolve));
    const fence = {
      sessionId,
      operations,
      stopped,
      any: operations.size === 0,
      settled,
      release,
    };
    this.interruptFence = fence;
    this.update({
      transcript: {
        ...transcript,
        interrupting: true,
        pendingSlashOps: [],
        slashPending: false,
        controlModelActivity: null,
      },
    });
    return fence;
  }
  private releaseInterrupt() {
    const fence = this.interruptFence;
    if (!fence) return;
    this.interruptFence = null;
    fence.release();
    if (this.state.transcript.interrupting)
      this.update({
        transcript: { ...this.state.transcript, interrupting: false },
      });
  }
  /** Drops the stopped turn's late live deltas; lifts once it settles or a
   * new turn starts. */
  private fenced(event: NativeEvent) {
    const fence = this.interruptFence;
    if (!fence) return false;
    if (fence.sessionId !== this.state.sessionId) {
      this.releaseInterrupt();
      return false;
    }
    if (event.session_id !== fence.sessionId) return false;
    const data = (event.data ?? {}) as Record<string, any>;
    if (event.event === "model_observation") {
      const operation = data.operation_id ?? "";
      return (
        LIVE_PHASES.has(data.phase) &&
        (fence.any || fence.operations.has(operation))
      );
    }
    if (event.event === "control_model") {
      const operation = data.operation_id ?? "";
      return (
        ["started", "reasoning_delta", "deciding"].includes(data.phase) &&
        (fence.any || !operation || fence.operations.has(operation))
      );
    }
    if (event.event === "session" && data.status !== "running")
      queueMicrotask(
        () => this.interruptFence === fence && this.releaseInterrupt(),
      );
    if (event.event === "turn" && typeof data.id === "string") {
      const active = data.status === "accepted" || data.status === "running";
      if (active && !fence.operations.has(data.id) && !fence.any)
        this.releaseInterrupt();
    }
    return false;
  }
  private draftEpoch = 0;
  private intakeCount = 0;
  private clearComposer() {
    ++this.draftEpoch;
    this.intakeCount = 0;
    for (const image of this.state.composerImages)
      URL.revokeObjectURL(image.previewUrl);
    this.update({
      composer: "",
      composerSlashChips: [],
      composerImages: [],
      imageIntakePending: false,
    });
  }
  private editableComposer() {
    const selected = this.state.sessions.find(
      (item) => item.id === this.state.sessionId,
    );
    return (
      this.state.connection === "ws" &&
      !!this.state.authSession?.authenticated &&
      !this.state.agentInitRetryRequired &&
      userTaskInputAllowed(selected, this.state.publicState)
    );
  }
  private async pasteImages(files: File[]) {
    if (!this.editableComposer() || !files.length) return;
    if (this.state.capabilities?.features.image_data !== true)
      throw Error(t("composer.images.unsupported"));
    const epoch = this.draftEpoch,
      route = this.composerRoute,
      cycle = this.lifecycle;
    const id = this.state.sessionId,
      project = this.state.draftWorkspace.projectId;
    const current = () =>
      epoch === this.draftEpoch &&
      route === this.composerRoute &&
      cycle === this.lifecycle &&
      id === this.state.sessionId &&
      project === this.state.draftWorkspace.projectId;
    const limits = this.state.capabilities?.limits;
    this.intakeCount++;
    this.update({ imageIntakePending: true });
    const prepared: ComposerImage[] = [];
    try {
      validateImageBatch(
        [
          ...this.state.composerImages,
          ...files.map((file) => ({
            id: "",
            name: file.name,
            mediaType: file.type,
            file,
            previewUrl: "",
          })),
        ],
        this.state.capabilities?.limits,
      );
      for (const file of files) {
        await validateImageFile(file, this.state.capabilities?.limits);
        if (!current()) return;
        prepared.push({
          id: crypto.randomUUID(),
          name: file.name,
          mediaType: file.type,
          file,
          previewUrl: URL.createObjectURL(file),
        });
      }
      if (!current()) return;
      validateImageBatch(
        [...this.state.composerImages, ...prepared],
        this.state.capabilities?.limits,
      );
      if (
        advertisedFrameBytes(limits?.max_frame_bytes) === undefined &&
        !turnFitsBudget(
          this.state.composer,
          [...this.state.composerImages, ...prepared],
          limits?.command_bytes ?? 1024 * 1024,
        )
      )
        throw Error(t("composer.images.tooLarge"));
      this.update({
        composerImages: [...this.state.composerImages, ...prepared],
      });
      prepared.length = 0; // Current draft now owns every object URL.
    } finally {
      for (const image of prepared) URL.revokeObjectURL(image.previewUrl);
      if (current()) {
        this.intakeCount--;
        this.update({ imageIntakePending: this.intakeCount > 0 });
      }
    }
  }
  /** Configuration acknowledgement carries no canonical/history range authority.
   * Merge only configured facts into the latest subscription; never roll back a
   * newer live operation, statistics or retained display suffix with an HTTP view. */
  private configurationReceipt(
    session: NativeSession,
    modeAtRequest?: NativeSession["mode"],
  ) {
    const existing = this.state.sessions.find((item) => item.id === session.id);
    if (
      session.id !== this.state.sessionId ||
      session.revision < (existing?.revision ?? 0)
    )
      return;
    const current = this.subscription?.snapshot;
    if (!current || current.session.id !== session.id) return;
    if (session.revision < current.session.revision) return;
    const newerConfiguration = session.revision > current.session.revision;
    // null is an ordered fact (unknown applied route / no unfinished Turn).
    // Only an absent field can use the initial receipt as its first evidence.
    const applied =
      current.session.applied_model_selection !== undefined
        ? current.session.applied_model_selection
        : session.applied_model_selection;
    const turn =
      current.session.turn_model_selection !== undefined
        ? current.session.turn_model_selection
        : session.turn_model_selection;
    const configured = newerConfiguration
      ? session.model_selection
      : current.session.model_selection;
    const normalize = (selection: NativeSession["model_selection"]) =>
      selection
        ? JSON.stringify([
            selection.provider_id,
            selection.model,
            selection.variant ?? null,
          ])
        : null;
    const pending =
      !newerConfiguration && current.session.pending_model_change !== undefined
        ? current.session.pending_model_change
        : applied
          ? normalize(configured) !== normalize(applied)
          : session.pending_model_change;
    const metadata = {
      ...current.session,
      revision: session.revision,
      updated_at_ms: newerConfiguration
        ? session.updated_at_ms
        : current.session.updated_at_ms,
      model: newerConfiguration ? session.model : current.session.model,
      model_selection: configured,
      applied_model_selection: applied,
      turn_model_selection: turn,
      pending_model_change: pending,
      configured_mode: newerConfiguration
        ? session.configured_mode
        : current.session.configured_mode !== undefined
          ? current.session.configured_mode
          : session.configured_mode,
      // A manual mode acknowledgement may precede its metadata event. It may
      // seed the mode only if no ordered event changed it while the call waited.
      // Unrelated configuration responses do not own the live applied mode.
      mode:
        newerConfiguration &&
        (session.configured_mode === undefined ||
          (modeAtRequest !== undefined && modeAtRequest === current.session.mode))
          ? session.mode
          : current.session.mode,
    };
    this.subscription!.snapshot = { ...current, session: metadata };
    this.upsert(metadata);
    this.update({
      sessions: [...this.state.sessions],
      draftMode: metadata.mode ?? "",
    });
  }

  private async setMode(mode: string, requestedAgent?: string, renderedRow?: AgentInfo) {
    const state = this.state;
    const selected = state.sessions.find((item) => item.id === state.sessionId);
    const name = selected?.agent ?? state.draftAgent;
    const agent = state.sessionId
      ? state.agents.find((item) => item.name === (requestedAgent ?? name))
      : this.draftAgentRow(requestedAgent ?? name, renderedRow);
    if (
      !this.editableComposer() ||
      state.sessionAttachingId ||
      selected?.archived ||
      state.isCreatingSession ||
      state.modeSelectionPending ||
      state.modelSelectionPending ||
      !hostReadiness(state).ready ||
      (!!state.sessionId && !this.supports("session.set_mode"))
    )
      throw Error(t("composer.mode.unavailable"));
    if (
      !agent ||
      !agent.modes.some(
        (item) => item.name === mode && item.role !== "sub_agent",
      )
    )
      throw Error(t("composer.mode.empty"));
    if (!state.sessionId) {
      this.selectDraftAgent(agent, mode);
      return;
    }
    if (agent.name !== name) throw Error(t("composer.mode.pinned"));
    const id = state.sessionId,
      route = this.composerRoute,
      cycle = this.lifecycle;
    const modeAtRequest = this.subscription?.snapshot.session.mode;
    this.update({ modeSelectionPending: true });
    try {
      const snapshot = await this.call<NativeSnapshot>(
        "session.set_mode",
        { mode, expected_revision: selected?.revision },
        id,
      );
      if (
        cycle !== this.lifecycle ||
        route !== this.composerRoute ||
        this.state.sessionId !== id
      )
        return;
      const current = this.state.sessions.find((item) => item.id === id);
      if (snapshot.session.revision < (current?.revision ?? 0)) return;
      this.configurationReceipt(snapshot.session, modeAtRequest);
    } finally {
      if (
        cycle === this.lifecycle &&
        route === this.composerRoute &&
        this.state.sessionId === id
      )
        this.update({ modeSelectionPending: false });
    }
  }
  private leaveCreation() {
    const pending = this.state.pendingSessionCreation;
    if (!pending?.operationId) return;
    const { composer, composerImages, savedCreations } = this.state;
    // Transfer ownership of image URLs, not copies subject to clearComposer().
    this.update({
      savedCreations: [...savedCreations, {
        operationId: pending.operationId, conversationId: pending.conversationId,
        workspace: pending.workspace,
        composer, composerImages, reason: pending.stopped,
      }],
      composer: "", composerImages: [], pendingSessionCreation: null, isCreatingSession: false,
    });
    if (pending.conversationId) this.host.clearBrowserDraftState();
    return this.newChat();
  }

  private async checkCreation(operationId: string) {
    const entry = this.state.savedCreations.find((item) => item.operationId === operationId);
    if (!entry || this.state.savedCreations.some((item) => item.checking) ||
        this.state.page !== "home" || this.state.pendingSessionCreation) return;
    const cycle = this.lifecycle;
    const route = this.composerRoute;
    const ticket = this.attaching;
    const visit = this.homeVisit;
    const current = () => cycle === this.lifecycle && route === this.composerRoute &&
      visit === this.homeVisit && this.state.page === "home" && parseLocation(location.pathname, location.hash).page === "home" &&
      !this.state.pendingSessionCreation;
    const replace = (patch?: Partial<typeof entry>) => {
      this.update({ savedCreations: this.state.savedCreations.flatMap((item) =>
        item.operationId !== operationId ? [item] : patch ? [{ ...item, ...patch }] : []) });
    };
    const restore = () => {
      if (this.state.composer || this.state.composerImages.length || this.state.imageIntakePending) {
        this.toast(t("conversation.draftOccupied"));
        return;
      }
      this.draftEpoch++;
      this.update({ composer: entry.composer, composerImages: entry.composerImages });
      replace();
    };
    if (entry.rejected) {
      const original = entry.workspace;
      const currentProject = this.host.draftFlavor() ? undefined : this.state.draftWorkspace.projectId;
      if (original.projectId !== currentProject ||
          (!original.projectId && original.kind !== this.state.draftWorkspace.kind)) {
        this.toast(t("conversation.draftWorkspaceMismatch"));
        return;
      }
      if (this.state.sessionId) this.newChat(false);
      return restore();
    }
    replace({ checking: true });
    try {
      const { session, failure } = entry.persistedSessionId ? {} :
        await this.inboxTurn.readCreation(operationId, entry.conversationId);
      if (!current() || ticket !== this.attaching || this.openingSession) return;
      const id = entry.persistedSessionId ?? session?.id ?? failure?.details?.creation_session_id;
      if (!entry.persistedSessionId) replace({ reason: failure ? failureText(failure) : session ? undefined : t("conversation.creationAccepted"),
        rejected: !!failure && !id });
      if (typeof id !== "string" || !id) return;
      if (this.drafts.has(id)) return this.toast(t("conversation.draftOccupied"));
      if (session) this.upsert(session);
      const opening = this.attach(id, false, true, false, false, current);
      const selected = this.attaching;
      await opening;
      if (cycle !== this.lifecycle || selected !== this.attaching || this.state.sessionId !== id ||
          visit !== this.homeVisit || (this.getSnapshot().page !== "conversation" && !current())) return;
      this.creationObserver = id;
      location.hash = sessionPath(id);
      restore();
      if (failure) this.toast(failureText(failure), "error");
      else if (entry.persistedSessionId && entry.reason) this.toast(entry.reason, "error");
    } catch (error) {
      if (cycle === this.lifecycle)
        replace({ reason: error instanceof CommandError ? failureText(error) : String(error) });
    } finally {
      replace({ checking: false });
    }
  }
  private newChat(activateBrowser = true): Promise<void> | void {
    if (this.state.pendingSessionCreation) return;
    this.creationObserver = null;
    this.draftAgentExplicit = false;
    this.draftModeExplicit = false;
    this.update({ draftModel: null, draftAgentComponent: undefined });
    this.releaseInterrupt();
    this.composerRoute++;
    this.cacheSession();
    // The outgoing session keeps its draft for when the user returns.
    this.swapComposer(this.state.sessionId, null);
    this.update({
      historyMutationPending: false,
      inboxPending: false,
      retryPending: false,
      retryOperationId: null,
      modeSelectionPending: false,
      modelSelectionPending: false,
      compactInflight: false,
      compactOperation: null,
      agentInitRetryRequired: false,
      autoCompactionRetryAvailable: false,
      sessionRecoveryPending: false,
      sessionRecoveryUnknown: false,
      statistics: null,
      isCreatingSession: false,
    });
    this.permissions.reset();
    this.details.bumpAllReads();
    this.update({
      childList: null,
      childListError: null,
      childListLoading: false,
    });
    this.imageFallbacks.clearAll();
    this.clientTools.reset();
    this.subscription = null;
    this.attaching++;
    this.stopSessionSocket();
    this.update({
      page: "home",
      sessionId: null,
      sessionAttachingId: null,
      composerSlashChips: [],
      slashCatalog: [],
      transcript: createTranscript(),
      policy: null,
      history: null,
      historyAvailable: null,
      travelFailure: null,
      popup: { type: "none" },
      menuSession: null,
    });
    location.hash = "";
    this.applyDraftAgentDefaults();
    void this.refreshDraftDefaults();
    if (
      activateBrowser &&
      !!this.host.draftFlavor() &&
      this.state.authSession?.authenticated
    ) {
      const draftId = crypto.randomUUID();
      this.host.setDraftConversationId(draftId);
      return this.host.connectBrowserConversation(
        draftId,
        true,
      ).catch((error) => this.toast(String(error)));
    }
  }
  private popupDispatchContext() {
    return {
      getState: () => this.state,
      update: (value: Partial<AppState>) => this.update(value),
      getApi: () => this.api,
      getLifecycle: () => this.lifecycle,
      getSubscription: () => this.subscription,
      hasSessionWatch: () => !!this.sessionWatch,
      hostScope: () => this.host.hostScope(),
      bumpHostAttempt: () => {
        this.host.bumpAttempt();
      },
      bumpChildRead: () => {
        this.details.bumpChildRead();
      },
      call: <T = any>(
        method: string,
        params?: Record<string, unknown>,
        sessionId?: string,
      ) => this.call<T>(method, params, sessionId),
      upsert: (session: NativeSession) => this.upsert(session),
      newChat: (activateBrowser?: boolean) => this.newChat(activateBrowser),
      forgetSession: (id: string) => this.forgetSession(id),
      refreshDraftDefaults: () => this.refreshDraftDefaults(),
      compact: (instruction: string) => this.compaction.compact(instruction),
      toast: (text: string, kind?: string) => this.toast(text, kind),
      dispatch: (action: AppAction) => this.dispatch(action),
    };
  }
  connectHost(
    projectId: string,
    requestedEndpoint?: string,
    pairingToken?: string,
    transport?: "relay" | "grpc",
    trigger?: HostLifecycleTrigger,
    restoreSession?: boolean,
    automatic?: boolean,
  ) {
    return this.host.connectHost(
      projectId,
      requestedEndpoint,
      pairingToken,
      transport,
      trigger,
      restoreSession,
      automatic,
    );
  }
  hostReadyFor(projectId: string) {
    return this.host.hostReadyFor(projectId);
  }
  loadHostCatalog(projectId: string) {
    return this.host.loadHostCatalog(projectId);
  }
  resumeProject(
    projectId: string,
    trigger: HostLifecycleTrigger,
    restoreSession?: boolean,
  ) {
    return this.host.resumeProject(projectId, trigger, restoreSession);
  }
  compactLifecycle(sessionId: string, lifecycle: CompactLifecycle) {
    return this.compaction.compactLifecycle(sessionId, lifecycle);
  }
  hydrateExecution(event: NativeEvent) {
    return this.details.hydrateExecution(event);
  }
  reconcileSubmission(receipt: NativeOperation) {
    return this.inboxTurn.reconcileSubmission(receipt);
  }
  submit() {
    return this.inboxTurn.submit();
  }
  private secondaryDispatchContext() {
    return {
      getState: () => this.state,
      update: (value: Partial<AppState>) => this.update(value),
      getApi: () => this.api,
      getPlugins: () => this.plugins,
      getLifecycle: () => this.lifecycle,
      getAttaching: () => this.attaching,
      getComposerRoute: () => this.composerRoute,
      getDraftEpoch: () => this.draftEpoch,
      bumpCatalogRead: () => ++this.catalogRead,
      getCatalogRead: () => this.catalogRead,
      getSubscription: () => this.subscription,
      supports: (method: string) => this.supports(method),
      editableComposer: () => this.editableComposer(),
      clearComposer: () => this.clearComposer(),
      toast: (text: string, kind?: string) => this.toast(text, kind),
      call: <T = any>(
        method: string,
        params?: Record<string, unknown>,
        sessionId?: string,
      ) => this.call<T>(method, params, sessionId),
      snapshot: (snapshot: NativeSnapshot) => this.snapshot(snapshot),
      upsert: (session: NativeSession) => this.upsert(session),
      attach: (sessionId: string) => this.attach(sessionId),
      reloadHistory: (sessionId: string) => this.attach(sessionId, true, true),
      newChat: (activateBrowser?: boolean) => this.newChat(activateBrowser),
      configurationReceipt: (session: NativeSession) =>
        this.configurationReceipt(session),
      setMode: (mode: string, requestedAgent?: string, renderedRow?: AgentInfo) =>
        this.setMode(mode, requestedAgent, renderedRow),
      draftAgentRow: (name: string, renderedRow?: AgentInfo) =>
        this.draftAgentRow(name, renderedRow),
      selectDraftAgent: (row: AgentInfo, mode: string) =>
        this.selectDraftAgent(row, mode),
      applyDraftAgentDefaults: () => this.applyDraftAgentDefaults(),
      refreshDraftDefaults: () => this.refreshDraftDefaults(),
      refreshModelCatalog: () => this.refreshModelCatalog(),
      hostScope: () => this.host.hostScope(),
      hostReadyFor: (projectId: string) => this.host.hostReadyFor(projectId),
      loadHostCatalog: (projectId: string) =>
        this.host.loadHostCatalog(projectId),
      resumeProject: (projectId: string, trigger: import("../client/api").HostLifecycleTrigger) =>
        this.host.resumeProject(projectId, trigger),
      getDraftFlavor: () => this.host.draftFlavor(),
      getDraftConversationId: () => this.host.getDraftConversationId(),
      selectProjectDraft: (project: NativeProject) => this.host.selectProjectDraft(project, "local"),
      clearBrowserDraftState: () => this.host.clearBrowserDraftState(),
      ensureDraftConversationId: () => this.host.ensureDraftConversationId(),
      connectBrowserConversation: (id: string, draft?: boolean) =>
        this.host.connectBrowserConversation(id, draft),
      reconcileSubmission: (receipt: NativeOperation) =>
        this.inboxTurn.reconcileSubmission(receipt),
      hasRetryRequest: (sessionId: string) =>
        this.inboxTurn.hasRetryRequest(sessionId),
      setRetryRequest: (
        sessionId: string,
        entry: { operationId: string; route: number; history: string },
      ) => this.inboxTurn.setRetryRequest(sessionId, entry),
      deleteRetryRequest: (sessionId: string) =>
        this.inboxTurn.deleteRetryRequest(sessionId),
      applyTheme: (preference: AppState["theme"]) => this.applyTheme(preference),
      applyAccent: (preset: AppState["accent"]) => this.applyAccent(preset),
      syncAccountPreferencesPatch: (patch: {
        theme?: AppState["theme"];
        locale?: AppState["locale"];
      }) => this.syncAccountPreferencesPatch(patch),
      loadChildren: (append?: boolean) => this.details.loadChildren(append),
      selectSessionTab: (mode: SessionViewMode, tab?: SessionPluginTab | null) =>
        this.selectSessionTab(mode, tab),
    };
  }
  private approvedDocumentLeaves = new WeakSet<AppAction>();
  private creationBlocks(action: AppAction) {
    if (!this.state.pendingSessionCreation) return false;
    switch (action.type) {
      case "Attach":
      case "NewChat":
      case "NewBrowserChat":
      case "SelectSearchSession":
      case "CreateSessionInProject":
      case "SelectKnownProject":
      case "SelectDraftWorkspace":
      case "Navigate":
      case "RouteChanged":
      case "OpenDashboard":
      case "CloseDashboard":
      case "OpenPlugins":
      case "OpenPluginsPage":
      case "OpenPlugin":
      case "ClosePluginPage":
      case "OpenSubAgentDetail":
      case "SelectViewTab":
      case "SelectPluginTab":
      case "Reconnect":
      case "SetComposer":
      case "AddSlashChip":
      case "RemoveSlashChip":
      case "PasteComposerImages":
        return true;
      default:
        return false;
    }
  }
  async dispatch(action: AppAction): Promise<any> {
    if (this.creationBlocks(action)) return;
    const bypass = this.approvedDocumentLeaves.delete(action);
    const leaveSelector = bypass
      ? undefined
      : documentLeaveSelector(action, this.state);
    if (leaveSelector !== undefined) {
      const cycle = this.lifecycle;
      const owner = this.state.authSession?.principal?.owner;
      const session = this.state.sessionId;
      const popup = this.state.popup;
      const popupGuard = popup.type === "projectSettings" ||
        (popup.type === "settings" && popup.tab === "session-config");
      let synchronous = true;
      let allowed = false;
      requestDocumentLeave(() => {
        if (
          cycle !== this.lifecycle ||
          owner !== this.state.authSession?.principal?.owner ||
          session !== this.state.sessionId ||
          (popupGuard && popup !== this.state.popup)
        )
          return;
        if (synchronous) allowed = true;
        else {
          this.approvedDocumentLeaves.add(action);
          void this.dispatch(action);
        }
      }, leaveSelector ?? undefined, action.type === "SetProjectSettingsTab" ? "tab" : undefined);
      synchronous = false;
      if (!allowed) return;
    }
    if (this.creationBlocks(action)) return;
    const state = this.state;
    try {
      const secondary = await handleSecondaryDispatch(
        this.secondaryDispatchContext(),
        action,
      );
      if (secondary.handled) {
        if (secondary.mutateTranscript)
          this.update({ transcript: { ...this.state.transcript } });
        return secondary.result;
      }
      if (await handlePopupDispatch(this.popupDispatchContext(), action))
        return;
      switch (action.type) {
        case "ReplyRoundLimit":
          return await this.roundLimits.reply(
            action.requestId,
            action.decision,
          );
        case "ReplyPermission":
          return await this.permissions.reply(
            action.requestId,
            action.decision,
            action.userReason,
          );
        case "AlwaysAllowPermission":
          return await this.permissions.alwaysAllow(action.requestId);
        case "RefreshPermissions":
          return await this.permissions.refresh();
        case "FocusPermissionPanel":
          this.update({
            page: "conversation",
            viewMode: "chat",
            sessionPluginTab: null,
            focusedPermissionKey: action.requestKey ?? "__panel__",
            ...(state.popup.type === "subagentDetail"
              ? { popup: { type: "none" } }
              : {}),
          });
          return;
        case "LoadChildPermission":
          return await this.details.loadChildPermission(action.childId);
        case "SaveChildPermission":
          return await this.details.saveChildPermission(
            action.childId,
            action.expectedRevision,
            action.overrides,
            action.revokeGrantIds,
          );
        case "OpenSubAgentDetail":
          return await this.details.loadChild(
            String(action.value ?? ""),
            false,
            true,
          );
        case "RefreshSubAgentDetail":
          return state.popup.type === "subagentDetail"
            ? await this.details.loadChild(state.popup.childId)
            : undefined;
        case "LoadEarlierChildMessages":
          return state.popup.type === "subagentDetail"
            ? await this.details.loadChild(state.popup.childId, true)
            : undefined;
        case "LoadMoreChildren":
          return await this.details.loadChildren(true);
        case "TakeOverBrowserHost": {
          const id = state.sessionId;
          const owner = state.authSession?.principal?.owner;
          if (!id || !owner || state.hostConnection?.conversationId !== id ||
              state.hostConnection.hostFlavor !== "browser_sandbox" || !state.hostConnection.browserParticipant)
            throw Error(t("browserHost.bindingChanged"));
          const browser = await this.api.connectBrowserConversation(id, owner, "browser_sandbox", true);
          if (this.state.sessionId === id) this.update({ hostConnection: { ...this.state.hostConnection!,
            serverOwned: browser.serverOwned === true, browserParticipant: browser.participant === true } });
          return;
        }
        case "ReplyQuestion":
        case "RejectQuestion":
          return await this.clientTools.answer(
            action.requestId,
            action.answers,
            action.type === "RejectQuestion",
          );
        case "GetRequestAudit":
          return await this.api.request(
            "audit.requests",
            action.selector,
            action.sessionId ?? state.sessionId ?? undefined,
          );
        case "ReadExecutionContent":
          return await this.api.request<NativeExecutionContentPage>(
            "executions.content",
            {
              execution_id: action.executionId,
              field: action.field,
              cursor: action.cursor ?? 0,
              max_bytes: action.maxBytes ?? 16384,
            },
            action.sessionId ?? state.sessionId ?? undefined,
          );
        case "ReadExecutionOutput":
          return await this.api.request(
            "executions.read",
            {
              execution_id: action.executionId,
              cursor: action.cursor ?? 0,
              max_bytes: action.maxBytes ?? 16384,
            },
            action.sessionId ?? state.sessionId ?? undefined,
          );
        case "CancelExecution":
          return await this.api.request(
            "executions.cancel",
            { execution_id: action.executionId },
            action.sessionId ?? state.sessionId ?? undefined,
          );
        case "GetPublicState": {
          const view = await this.api.request<AppState["publicState"]>(
            "state.get",
            {},
            state.sessionId ?? undefined,
          );
          this.update({ publicState: view ?? null, publicStateOmitted: false });
          return view;
        }
        case "CreateProject": {
          const result = await this.call<NativeProject>("project.create", {
            name: action.name,
            root: action.root || ".",
          });
          if (result) {
            this.update({
              projects: [...this.state.projects, result],
              knownProjects: [
                ...this.state.knownProjects,
                { id: result.id, name: result.name, path: result.root },
              ],
            });
            this.toast(
              t("toast.projectCreated", { name: result.name }),
              "info",
            );
          }
          return result;
        }
        case "CreateConnectedProject": {
          const cycle = this.lifecycle;
          const navigation = this.attaching;
          const selection = selectedProjectId(this.state);
          const popup = this.state.popup;
          const owner = this.state.authSession?.principal?.owner;
          const current = () =>
            cycle === this.lifecycle &&
            owner === this.state.authSession?.principal?.owner &&
            this.state.authSession?.authenticated;
          const project = await this.call<NativeProject>("project.create", {
            name: action.name,
            root: action.root || ".",
          });
          if (!current()) return;
          this.update({
            projects: [...this.state.projects, project],
            knownProjects: [
              ...this.state.knownProjects,
              { ...project, path: project.root },
            ],
          });
          if (
            navigation !== this.attaching || selection !== selectedProjectId(this.state) ||
            popup !== this.state.popup
          ) return;
          try {
            const descriptor = await this.host.connectHost(
              project.id,
              action.endpoint,
              action.pairingToken,
              action.transport,
              "action:connect_host",
              true,
              false,
              action.ssh,
            );
            if (!current()) return;
            if (!descriptor) return;
            const selectedId = descriptor.existingProjectId ?? project.id;
            if (this.state.hostConnection?.projectId !== selectedId) return;
            if (descriptor.existingProjectId) {
              try {
                await this.api.request("project.delete_provisional", {
                  project_id: project.id,
                });
                if (!current()) return;
                this.update({
                  projects: this.state.projects.filter(
                    (p) => p.id !== project.id,
                  ),
                  knownProjects: this.state.knownProjects.filter(
                    (p) => p.id !== project.id,
                  ),
                });
              } catch {
                this.toast(t("toast.provisionalProjectKept"));
              }
            }
            return descriptor.existingProjectId
              ? descriptor
              : this.state.projects.find((p) => p.id === selectedId);
          } catch (error) {
            // Keep an uncertain provisional record visible for explicit retry.
            if (current() && error instanceof Error)
              Object.assign(error, { provisionalProjectId: project.id });
            throw error;
          }
        }
        case "RefreshHostState":
          if (
            !action.projectId ||
            action.projectId !== this.state.hostConnection?.projectId
          )
            return;
          return this.host.refreshHost(action.reconcile === true);
        case "ReconnectBrowserHost":
        case "RetryHostCatalog": {
          if (
            action.type === "RetryHostCatalog" &&
            (!action.projectId ||
              action.projectId !== this.state.hostConnection?.projectId)
          )
            return;
          if (state.hostConnection?.projectId)
            await this.host.loadHostCatalog(state.hostConnection.projectId);
          else {
            const activeFlavor = state.sessionId
              ? state.sessions.find((session) => session.id === state.sessionId)
                  ?.hostFlavor
              : undefined;
            if (activeFlavor === "android_sandbox") return;
            const ticket = this.attaching;
            const id =
              state.sessionId ?? this.host.ensureDraftConversationId();
            await this.host.connectBrowserConversation(id, !state.sessionId);
            const current = () => ticket === this.attaching && this.state.sessionId === id;
            if (state.sessionId && current() && this.creationObserver !== id)
              await this.host.openHostSession(null, id, current);
          }
          return;
        }
        case "ConnectHost":
          return await this.host.connectHost(
            action.projectId,
            action.endpoint,
            action.pairingToken?.trim() || undefined,
            action.transport,
            "action:connect_host",
            true,
            false,
            action.ssh,
          );
        case "DisconnectHost": {
          if (
            !action.projectId ||
            action.projectId !== this.state.hostConnection?.projectId ||
            !this.state.projects.some((p) => p.id === action.projectId) ||
            this.state.hostConnection?.localControl === false ||
            !this.host.localHostControl(action.projectId)
          )
            return;
          const cycle = this.lifecycle;
          const owner = this.state.authSession?.principal?.owner;
          const attempt = this.host.bumpAttempt();
          await this.api.disconnectHost();
          if (
            attempt !== this.host.attempt ||
            cycle !== this.lifecycle ||
            owner !== this.state.authSession?.principal?.owner ||
            this.state.hostConnection?.projectId !== action.projectId
          )
            return;
          const currentProjectId = action.projectId;
          this.update({
            agents: [],
            projects: this.state.projects.map((p) =>
              p.id === currentProjectId
                ? { ...p, host_connected: false, status: "offline" }
                : p,
            ),
            knownProjects: this.state.knownProjects.map((p) =>
              p.id === currentProjectId
                ? { ...p, host_connected: false, status: "offline" }
                : p,
            ),
            hostConnection: {
              ...state.hostConnection,
              state: "detached",
              connected: false,
              reason: undefined,
            },
          });
          return;
        }
        case "Login":
          this.requireAuth();
          return;
        case "CanonicalImageLoaded":
          if (this.imageFallbacks.markCanonicalLoaded(action.fallbackUrl)) {
            this.update({
              transcript: {
                ...this.state.transcript,
                blocks: this.state.transcript.blocks.map((block) =>
                  block.payload.attachments?.some(
                    (att) => att.fallbackUrl === action.fallbackUrl,
                  )
                    ? {
                        ...block,
                        payload: {
                          ...block.payload,
                          attachments: block.payload.attachments.map((att) =>
                            att.fallbackUrl === action.fallbackUrl
                              ? { ...att, fallbackUrl: undefined }
                              : att,
                          ),
                        },
                      }
                    : block,
                ),
              },
            });
          }
          return;
        case "Logout": {
          suppressAutomaticLogin(this.api.base);
          this.update({ authSession: { authenticated: false } });
          this.clearSessionMemory();
          this.returnedComposer = null;
          clearTimeout(this.authTimer);
          this.inboxTurn.clearAll();
          this.update({
            inboxMutations: {},
            inboxRetrieved: {},
            composerFocusRequest: undefined,
          });
          this.update({
            inboxPending: false,
            historyMutationPending: false,
            retryPending: false,
            retryOperationId: null,
          });
          this.clearComposer();
          this.permissions.reset();
          this.details.bumpAllReads();
          this.update({
            childList: null,
            childListError: null,
            childListLoading: false,
          });
          this.clientTools.reset();
          this.host.bumpAttempt();
          this.lifecycle++;
          this.attaching++;
          this.stopSessionSocket();
          this.subscription = null;
          this.update({ agents: [], hostConnection: { state: "detached" } });
          const api = this.api;
          const cycle = this.lifecycle;
          let endSession: string | undefined;
          try {
            await api.disconnectHost(true, { trigger: "action:logout" });
            if (cycle !== this.lifecycle || api !== this.api) return;
            endSession = await api.logout();
          } catch (error) {
            if (cycle !== this.lifecycle || api !== this.api) return;
            throw error;
          }
          if (cycle !== this.lifecycle || api !== this.api) return;
          this.stopSessionSocket();
          this.api.stop();
          this.attaching++;
          this.subscription = null;
          this.update({
            page: "home",
            popup: { type: "none" },
            authSession: { authenticated: false },
            hostConnection: { state: "detached" },
            connection: "disconnected",
            pendingSessionCreation: null,
            isCreatingSession: false,
            forkPending: null,
            forkUnknown: {},
            forkTargets: {},
            historyAvailable: null,
            travelFailure: null,
            sessions: [],
            transcript: createTranscript(),
            sessionId: null,
            policy: null,
            history: null,
            historyTruncated: false,
            capabilities: null,
            projects: [],
            knownProjects: [],
            agents: [],
            models: [],
            availableModels: [],
            modelMetadataStatus: null,
            modelMetadataPending: false,
            modelMetadataError: null,
            draftAgent: "",
            draftMode: "plan",
            draftModel: null,
            userSessionDefaults: null,
            projectSessionDefaults: null,
            draftWorkspace: { kind: "browser_sandbox" },
            draftText: "",
            attachments: [],
          });
          history.replaceState(
            history.state,
            "",
            location.pathname + location.search,
          );
          // Finish SSO logout at the IdP so its session cannot silently sign
          // the browser back in on the next login.
          if (endSession) window.location.assign(endSession);
          else navigateLoginPage(this.api.base, "?signed_out=1");
          return;
        }
        case "SetApiBase":
          return this.switchApiBase(action.value);
        case "ResetApiBase":
          return this.switchApiBase(null);
        case "Reconnect":
          return this.connect();
        case "ProbeHealth": {
          const api = this.api;
          const cycle = this.lifecycle;
          await api.health();
          if (api !== this.api || cycle !== this.lifecycle) return;
          return this.toast(t("toast.serviceAvailable"), "success");
        }
        case "LeaveCreation":
          return this.leaveCreation();
        case "CheckCreation":
          return this.checkCreation(action.value);
        case "NewBrowserChat":
          // Sessions (+) explicitly leaves the current Project. Keep generic
          // NewChat's remembered Project behavior for its other callers.
          this.newChat(false);
          this.host.setDraftConversationId(crypto.randomUUID());
          return this.dispatch({ type: "SelectDraftWorkspace" });
        case "NewChat":
          return this.newChat();
        case "LoadEarlier": {
          let current = this.subscription;
          if (
            !current ||
            current.snapshot.next_cursor == null ||
            this.historyReads.has(current)
          )
            return;
          const reads = [current];
          this.historyReads.add(current);
          const interactionId = crypto.randomUUID();
          traceEvent("history.load", {
            interactionId,
            sessionId: current.snapshot.session.id,
            outcome: "started",
          });
          try {
            let retriedStale = false;
            while (current.snapshot.next_cursor != null) {
              const selected = current.snapshot;
              const requestSubscription = current;
              const requestTicket = this.attaching;
              const resetRevision = this.state.transcript.historyResetRevision;
              const active = () => requestSubscription === this.subscription &&
                requestTicket === this.attaching &&
                this.receiveSuspended !== requestSubscription &&
                !this.historyResetPending.has(requestSubscription) &&
                this.state.transcript.historyResetRevision === resetRevision;
              const history = JSON.stringify(selected.history);
              try {
                const page = await this.call<{
                  items: NativeSnapshot["messages"];
                  history_view?: NativeSnapshot["history_view"];
                  truncated: boolean;
                  next_cursor: number | null;
                }>(
                  "session.blocks",
                  {
                    before_cursor: selected.next_cursor,
                    ...(selected.history_view && selected.messages[0]
                      ? {
                          before_message_id: selected.messages[0].id,
                          lineage: selected.history_view.lineage,
                        }
                      : {}),
                    limit: 64,
                  },
                  selected.session.id,
                  interactionId,
                );
                if (!active()) return;
                if (selected.history_view
                  ? !sameSelectedHistory(selected, current.snapshot)
                  : history !== JSON.stringify(current.snapshot.history)) return;
                if (selected.history_view &&
                    page.history_view?.lineage !== selected.history_view.lineage) {
                  if (action.untilUserTurn) throw Error(t("conversation.historyChanged"));
                  return;
                }
                const merged = mergeHistoryPage(current.snapshot, page);
                if (!merged) throw Error(t("conversation.historyChanged"));
                const prepended = (current.snapshot.history_view?.start_cursor ?? 0) -
                  (merged.history_view?.start_cursor ?? 0);
                if (action.untilUserTurn && merged.next_cursor != null && (
                  prepended <= 0 || merged.next_cursor >= selected.next_cursor!
                )) throw Error(t("conversation.historyChanged"));
                this.snapshot(
                  merged,
                  current.snapshot,
                  this.historyTargets.get(current) ?? current.snapshot,
                );
                this.loadedSubscriptions.add(current);
                if (current.snapshot.display?.high_water)
                  this.requestDisplay(current, page.items);
                traceEvent("history.load", {
                  interactionId,
                  sessionId: selected.session.id,
                  outcome: "succeeded",
                  count: page.items.length,
                });
                if (!action.untilUserTurn) return;
                const user = merged.messages.slice(0, prepended).reverse().find(
                  (message) => message.role === "user" &&
                    isDirectUserSource(message.source) &&
                    (message.text || message.parts?.length),
                );
                if (user || merged.next_cursor == null)
                  return { turnMessageId: user?.id ?? null };
              } catch (error) {
                if (!active()) return;
                if (
                  action.untilUserTurn ||
                  !(error instanceof CommandError) ||
                  error.code !== "stale_history"
                )
                  throw error;
                if (retriedStale) throw Error(t("conversation.historyChanged"));
                retriedStale = true;
                // A boundary is meaningful only under its exact selected lineage.
                // Re-subscribe rather than remove the witness or splice an old branch.
                // attach owns the snapshot/delta handoff and retains proven loaded rows.
                const id = selected.session.id;
                const ticket = this.attaching;
                await this.attach(id, true, true);
                if (
                  this.attaching !== ticket ||
                  this.state.sessionId !== id ||
                  !this.subscription ||
                  this.subscription === current
                )
                  return;
                current = this.subscription;
                if (
                  current.snapshot.next_cursor == null ||
                  this.historyReads.has(current)
                )
                  return;
                reads.push(current);
                this.historyReads.add(current);
              }
            }
          } finally {
            for (const read of reads) this.historyReads.delete(read);
          }
          return;
        }
        case "GetSessionSnapshot": {
          // Read-only preview: the session cache, else one WebSocket page.
          const id = String(action.value ?? "");
          const cached =
            this.subscription?.snapshot.session.id === id
              ? this.subscription.snapshot
              : this.sessionCache.get(id)?.snapshot;
          if (cached) return cached;
          // Search preview observes the exact target path without selecting it,
          // claiming an executor or touching the global Host transport.
          const api = this.api;
          const observer = new SessionSocket(
            (path) => api.url(path),
            undefined,
            undefined,
            () => api.applicationFrameBytes,
            () => this.state.capabilities?.features.session_bootstrap_batches === true,
          );
          const cycle = this.lifecycle;
          this.previewSockets.add(observer);
          const current = () => this.previewSockets.has(observer) &&
            api === this.api && cycle === this.lifecycle;
          try {
            const preview = await observer.open(
              id,
              {},
              {
                event: () => {},
                authRequired: () => { if (current()) this.requireAuth(); },
              },
            );
            return current() ? preview.snapshot : undefined;
          } catch (error) {
            if (current()) throw error;
            return undefined;
          } finally {
            this.previewSockets.delete(observer);
            observer.stop();
          }
        }
        case "RecoverSessionTransport": {
          if (state.sessionTransportRecovery !== "failed" || state.sessionAttachingId ||
              !state.authSession?.authenticated || state.authRequired ||
              state.page !== "conversation" || state.popup.type === "subagentDetail" ||
              this.sessionSocket?.selectedId !== state.sessionId) return;
          return await this.sessionSocket?.refresh();
        }
        case "Attach": {
          if (state.sessionAttachingId === action.value) return;
          const targetId = String(action.value ?? "");
          if (targetId === state.sessionId && this.subscription &&
              (state.page !== "conversation" || state.viewMode === "plugin-management")) {
            const nextHash = `#/${sessionPath(targetId)}`;
            if (location.hash !== nextHash) history.pushState(null, "", nextHash);
            this.update({ pluginWorkspace: null });
            this.showSessionRoute({ page: "conversation", sessionId: targetId });
            return;
          }
          if (state.page !== "conversation" && targetId) {
            const nextHash = `#/${sessionPath(targetId)}`;
            if (location.hash !== nextHash) history.pushState(null, "", nextHash);
          }
          return await this.attach(action.value);
        }
        case "OpenPlugins":
        case "OpenPluginsPage": {
          const route = parseLocation(location.pathname, location.hash);
          const sessionId = state.page === "plugin" ? route.sessionId : state.sessionId;
          if (sessionId && state.sessionId === sessionId && this.subscription) {
            if (
              state.page !== "conversation" ||
              state.popup.type !== "none" ||
              state.rightOverlayOpen
            )
              this.update({
                page: "conversation",
                pluginId: null,
                pluginWorkspace: null,
                rightOverlayOpen: false,
                popup: { type: "none" },
              });
            this.selectSessionTab("plugin-management");
            return;
          }
          const returnPath = state.page === "plugins" || state.page === "plugin"
            ? state.pluginReturnPath : location.hash || "#/";
          if (location.hash !== "#/plugins") history.pushState(null, "", "#/plugins");
          this.update({
            page: "plugins",
            pluginId: null,
            pluginWorkspace: null,
            pluginReturnPath: returnPath ?? null,
            rightOverlayOpen: false,
            popup: { type: "none" },
          });
          return;
        }
        case "OpenPlugin": {
          this.update({
            pluginWorkspace: { type: "view", pluginId: action.id },
            popup:
              state.popup.type === "settings" ? state.popup : { type: "none" },
          });
          return;
        }
        case "ClosePluginPage": {
          if (state.pluginWorkspace) {
            this.update({ pluginWorkspace: null });
            return;
          }
          const expandedReturn =
            state.page === "plugin" &&
            this.expandedPluginReturn?.sessionId === state.sessionId
              ? this.expandedPluginReturn.path
              : null;
          const route = parseLocation(location.pathname, location.hash);
          const path = expandedReturn || state.pluginReturnPath ||
            (route.sessionId ? `#/${sessionPath(route.sessionId)}` : "#/");
          this.expandedPluginReturn = null;
          const destination = parseLocation(location.pathname, path);
          history.pushState(null, "", path);
          if (destination.page !== "plugins") this.update({ pluginReturnPath: null });
          this.route();
          return;
        }
        case "OpenDashboard":
          this.openDashboard(action.value);
          return;
        case "CloseDashboard":
          this.closeDashboard();
          return;
        case "SetAccountPreferences":
          this.update({ accountPreferences: action.value });
          return;
        case "Navigate":
          this.update({ page: action.value });
          return;
        case "RouteChanged":
          return this.route();
        case "SetComposer":
          this.update({ composer: String(action.value) });
          return;
        case "AddSlashChip":
          this.update({
            composerSlashChips: [...state.composerSlashChips, action.chip].slice(
              0,
              32,
            ),
          });
          return;
        case "RemoveSlashChip":
          this.update({
            composerSlashChips: state.composerSlashChips.filter(
              (_, index) => index !== action.index,
            ),
          });
          return;
        case "PasteComposerImages":
          return await this.pasteImages(action.files ?? []);
        case "RemoveComposerImage": {
          if (state.isCreatingSession) return;
          const image = state.composerImages.find((item) => item.id === action.value);
          if (image) URL.revokeObjectURL(image.previewUrl);
          this.update({
            composerImages: state.composerImages.filter(
              (item) => item.id !== action.value,
            ),
          });
          return;
        }
        case "RetryAgentInit":
          return await this.compaction.recoverSession("session.retry_agent_init");
        case "RetryAutoCompaction":
          return await this.compaction.recoverSession("session.retry_auto_compaction");
        case "ReopenFaultedSession": {
          const id = state.sessionId;
          if (!id || state.sessionRecoveryPending || state.transcript.sessionStatus !== "faulted") return;
          this.update({ sessionRecoveryPending: true });
          try {
            const revision = this.subscription?.snapshot.session.revision;
            const params = this.api.applicationFrameBytes !== undefined && Number.isSafeInteger(revision)
              ? { expected_revision: revision }
              : {};
            await this.call("session.close", params, id);
            if (this.state.sessionId === id)
              await this.attach(id, true, false, true);
          } finally {
            this.update({ sessionRecoveryPending: false });
          }
          return;
        }
        case "CheckSessionRecovery": {
          const request = this.compaction.getRecoveryRequest(state.sessionId ?? "");
          if (request)
            return await this.compaction.recoverSession(
              request.method as
                | "session.retry_agent_init"
                | "session.retry_auto_compaction",
            );
          return;
        }
        case "Compact":
          return await this.compaction.compact(action.instruction ?? "");
        case "SetFilter":
          this.update({ filter: action.value });
          return;
        case "ResumeInboxInput":
        case "TakeInboxInput":
        case "UpdateInboxInput":
        case "RemoveInboxInput":
          return await this.inboxTurn.mutateInbox(action);
        case "RestoreInboxInput":
          return this.inboxTurn.restoreInboxInput();
        case "DiscardInboxInput": {
          const remaining = { ...state.inboxRetrieved };
          if (state.sessionId) delete remaining[state.sessionId];
          this.update({ inboxRetrieved: remaining });
          return;
        }
        case "BypassPluginsOnce":
          this.plugins.allowBypassOnce();
          return;
        case "QueueInput":
          return await this.inboxTurn.submitInbox("queue");
        case "SteerInput":
          return await this.inboxTurn.submitInbox("steer", action.onAdmitted);
        case "Submit":
          // Queue and steer have their own actions. A leftover mode must not
          // fall through into an ordinary turn.
          if (action.mode) throw Error(t("composer.inbox.unavailable"));
          return await this.inboxTurn.submit(action.onAdmitted);
        case "Interrupt": {
          const sessionId = this.state.sessionId;
          const stop = sessionId ? this.stopLocally(sessionId) : null;
          try {
            await this.call("session.interrupt");
          } catch (error) {
            if (stop && this.interruptFence === stop) {
              // The turn keeps running: its blocks resume streaming.
              for (const block of stop.stopped)
                if (block.stream === "stopped") block.stream = "streaming";
              this.releaseInterrupt();
            }
            throw error;
          }
          // Nothing was running (an inbox-only stop): no settlement follows.
          if (
            stop &&
            this.interruptFence === stop &&
            this.state.transcript.sessionStatus !== "busy"
          )
            this.releaseInterrupt();
          this.toast(t("toast.interruptRequested"), "success");
          return;
        }
        case "RefreshProjects": {
          const cycle = this.lifecycle;
          const listed = await this.call<{ items: NativeProject[] }>(
            "project.list",
            {},
            undefined,
          );
          if (cycle !== this.lifecycle) return;
          this.update({
            projects: listed.items,
            knownProjects: listed.items.map((p) => ({ ...p, path: p.root })),
          });
          return listed.items;
        }
        case "RefreshSessions": {
          await this.reloadSessions();
          return;
        }
        case "SshConfigHosts":
          return this.api.sshConfigHosts();
        case "SshEnsureKeypair":
          return this.api.sshEnsureKeypair();
        case "SshRemoveKnownHost":
          return this.api.sshRemoveKnownHost(action.host, action.port);
        case "SshSaveVaultProfile":
          return this.api.sshSaveVaultProfile(action.profile);
        case "SshDeleteVaultProfile":
          return this.api.sshDeleteVaultProfile(action.id);
        case "SshDeleteVaultKey":
          return this.api.sshDeleteVaultKey(action.id);
        default:
          // TODO(native-ui-actions): map remaining inherited actions to capability-owned APIs.
          throw new CommandError(
            "unsupported",
            t("error.unsupported", {
              name: action.type,
              todo: `native-ui-actions/${action.type}`,
            }),
          );
      }
    } catch (error) {
      reportDiagnostic("store", action.type, error);
      if (
        [
          "SettingsRequest",
          "GetRequestAudit",
          "LoadSessionPermissions",
          "SaveSessionPermissions",
          "SshConfigHosts",
          "SshEnsureKeypair",
          "SshRemoveKnownHost",
          "SshSaveVaultProfile",
          "SshDeleteVaultProfile",
          "SshDeleteVaultKey",
        ].includes(action.type)
      )
        throw error;
      this.toast(error instanceof Error ? error.message : String(error));
      if (
        [
          "ConnectHost",
          "CreateConnectedProject",
          "ReadExecutionOutput",
          "ReadExecutionContent",
          "CancelExecution",
          "GetSessionSnapshot",
          "SetPermissions",
        ].includes(action.type)
      )
        throw error;
      return undefined;
    }
  }
}
