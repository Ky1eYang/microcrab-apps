import { CommandError, type ApiClient } from "../../client/api";
import { navigateLoginPage, suppressAutomaticLogin } from "../../client/auth";
import type { ClientToolController } from "../../client/client-tool-controller";
import { isDirectUserSource } from "../../client/input-source";
import { mergeHistoryPage, sameSelectedHistory } from "../../client/loaded-messages";
import { createTranscript } from "../../client/projector";
import { SessionSocket } from "../../client/socket/session";
import { traceEvent } from "../../client/trace";
import type {
  AppAction,
  AppState,
  Block,
  NativeExecutionContentPage,
  NativeProject,
  NativeSnapshot,
  NativeSubscription,
  SessionPluginTab,
  SessionViewMode,
  Transcript,
} from "../../client/types";
import { t } from "../../i18n";
import type { ClientPlugins } from "../client-plugins";
import { selectedProjectId } from "../host-readiness";
import { parseLocation, sessionPath, type AppRoute } from "../model";
import type { RoundLimitController } from "../round-limit";
import type { CompactionController } from "./compaction";
import type { StoreHostController } from "./host-controller";
import type { MessageImageFallbackRegistry } from "./image-fallbacks";
import type { InboxAndSubmissionController } from "./inbox-turn";
import type { PermissionController } from "./permissions";
import type { SessionDetailsController } from "./session-events";
import type { SessionListController } from "./session-list";

export interface InterruptFence {
  sessionId: string;
  operations: Set<string>;
  stopped: Block[];
  any: boolean;
  settled: Promise<void>;
  release: () => void;
}

export interface PrimaryDispatchContext {
  getState: () => AppState;
  update: (value: Partial<AppState>) => void;
  getApi: () => ApiClient;
  getLifecycle: () => number;
  bumpLifecycle: () => void;
  getAttaching: () => number;
  bumpAttaching: () => void;
  getSubscription: () => NativeSubscription | null;
  clearSubscription: () => void;
  getSessionSocket: () => SessionSocket | null;
  getCreationObserver: () => string | null;
  getReceiveSuspended: () => NativeSubscription | null;
  getInterruptFence: () => InterruptFence | null;
  getExpandedPluginReturn: () => { sessionId: string | null; path: string } | null;
  setExpandedPluginReturn: (value: { sessionId: string | null; path: string } | null) => void;
  clearReturnedComposer: () => void;
  clearAuthTimer: () => void;
  historyReads: WeakSet<NativeSubscription>;
  loadedSubscriptions: WeakSet<NativeSubscription>;
  historyTargets: WeakMap<NativeSubscription, NativeSnapshot>;
  historyResetPending: WeakSet<NativeSubscription>;
  previewSockets: Set<SessionSocket>;
  sessionCache: Map<string, { snapshot: NativeSnapshot; transcript: Transcript }>;
  roundLimits: RoundLimitController;
  permissions: PermissionController;
  details: SessionDetailsController;
  clientTools: ClientToolController;
  host: StoreHostController;
  inboxTurn: InboxAndSubmissionController;
  compaction: CompactionController;
  plugins: ClientPlugins;
  sessionList: SessionListController;
  imageFallbacks: MessageImageFallbackRegistry;
  call: <T = any>(
    method: string,
    params?: Record<string, unknown>,
    sessionId?: string,
    interactionId?: string,
  ) => Promise<T>;
  toast: (text: string, kind?: string) => void;
  requireAuth: () => void;
  clearSessionMemory: () => void;
  clearComposer: () => void;
  stopSessionSocket: () => void;
  switchApiBase: (raw: string | null) => Promise<string | undefined>;
  connect: () => Promise<void>;
  leaveCreation: () => void;
  checkCreation: (operationId: string) => Promise<void>;
  newChat: (activateBrowser?: boolean) => Promise<void> | void;
  dispatch: (action: AppAction) => Promise<any>;
  snapshot: (
    snapshot: NativeSnapshot,
    previous?: NativeSnapshot,
    target?: NativeSnapshot,
    canonicalUnchanged?: boolean,
  ) => void;
  requestDisplay: (
    subscription: NativeSubscription,
    messages?: NativeSnapshot["messages"],
    preview?: boolean,
    attempt?: string | null,
    failures?: string[],
  ) => void;
  attach: (
    id: string,
    preserveComposer?: boolean,
    historyOnly?: boolean,
    requireOpen?: boolean,
    activateRuntime?: boolean,
    stillRequested?: () => boolean,
  ) => Promise<void>;
  showSessionRoute: (route: AppRoute) => void;
  selectSessionTab: (viewMode: SessionViewMode, sessionPluginTab?: SessionPluginTab | null) => void;
  route: () => void;
  openDashboard: (value: unknown) => void;
  closeDashboard: () => void;
  pasteImages: (files: File[]) => Promise<void>;
  stopLocally: (sessionId: string) => InterruptFence;
  releaseInterrupt: () => void;
}

/** Handles the primary action dispatch branches after secondary and popup dispatchers decline. */
export async function handlePrimaryDispatch(
  ctx: PrimaryDispatchContext,
  action: AppAction,
): Promise<any> {
  const state = ctx.getState();
  switch (action.type) {
    case "ReplyRoundLimit":
      return await ctx.roundLimits.reply(
        action.requestId,
        action.decision,
      );
    case "ReplyPermission":
      return await ctx.permissions.reply(
        action.requestId,
        action.decision,
        action.userReason,
      );
    case "AlwaysAllowPermission":
      return await ctx.permissions.alwaysAllow(action.requestId);
    case "RefreshPermissions":
      return await ctx.permissions.refresh();
    case "FocusPermissionPanel":
      ctx.update({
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
      return await ctx.details.loadChildPermission(action.childId);
    case "SaveChildPermission":
      return await ctx.details.saveChildPermission(
        action.childId,
        action.expectedRevision,
        action.overrides,
        action.revokeGrantIds,
      );
    case "OpenSubAgentDetail":
      return await ctx.details.loadChild(
        String(action.value ?? ""),
        false,
        true,
      );
    case "RefreshSubAgentDetail":
      return state.popup.type === "subagentDetail"
        ? await ctx.details.loadChild(state.popup.childId)
        : undefined;
    case "LoadEarlierChildMessages":
      return state.popup.type === "subagentDetail"
        ? await ctx.details.loadChild(state.popup.childId, true)
        : undefined;
    case "LoadMoreChildren":
      return await ctx.details.loadChildren(true);
    case "TakeOverBrowserHost": {
      const id = state.sessionId;
      const owner = state.authSession?.principal?.owner;
      if (!id || !owner || state.hostConnection?.conversationId !== id ||
          state.hostConnection.hostFlavor !== "browser_sandbox" || !state.hostConnection.browserParticipant)
        throw Error(t("browserHost.bindingChanged"));
      const browser = await ctx.getApi().connectBrowserConversation(id, owner, "browser_sandbox", true);
      if (ctx.getState().sessionId === id) ctx.update({ hostConnection: { ...ctx.getState().hostConnection!,
        serverOwned: browser.serverOwned === true, browserParticipant: browser.participant === true } });
      return;
    }
    case "ReplyQuestion":
    case "RejectQuestion":
      return await ctx.clientTools.answer(
        action.requestId,
        action.answers,
        action.type === "RejectQuestion",
      );
    case "GetRequestAudit":
      return await ctx.getApi().request(
        "audit.requests",
        action.selector,
        action.sessionId ?? state.sessionId ?? undefined,
      );
    case "ReadExecutionContent":
      return await ctx.getApi().request<NativeExecutionContentPage>(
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
      return await ctx.getApi().request(
        "executions.read",
        {
          execution_id: action.executionId,
          cursor: action.cursor ?? 0,
          max_bytes: action.maxBytes ?? 16384,
        },
        action.sessionId ?? state.sessionId ?? undefined,
      );
    case "CancelExecution":
      return await ctx.getApi().request(
        "executions.cancel",
        { execution_id: action.executionId },
        action.sessionId ?? state.sessionId ?? undefined,
      );
    case "GetPublicState": {
      const view = await ctx.getApi().request<AppState["publicState"]>(
        "state.get",
        {},
        state.sessionId ?? undefined,
      );
      ctx.update({ publicState: view ?? null, publicStateOmitted: false });
      if (state.sessionId && view) {
        ctx.plugins.onObservedState(view, state.sessionId);
      }
      return view;
    }
    case "CreateProject": {
      const result = await ctx.call<NativeProject>("project.create", {
        name: action.name,
        root: action.root || ".",
      });
      if (result) {
        ctx.update({
          projects: [...ctx.getState().projects, result],
          knownProjects: [
            ...ctx.getState().knownProjects,
            { id: result.id, name: result.name, path: result.root },
          ],
        });
        ctx.toast(
          t("toast.projectCreated", { name: result.name }),
          "info",
        );
      }
      return result;
    }
    case "CreateConnectedProject": {
      const cycle = ctx.getLifecycle();
      const navigation = ctx.getAttaching();
      const selection = selectedProjectId(ctx.getState());
      const popup = ctx.getState().popup;
      const owner = ctx.getState().authSession?.principal?.owner;
      const current = () =>
        cycle === ctx.getLifecycle() &&
        owner === ctx.getState().authSession?.principal?.owner &&
        ctx.getState().authSession?.authenticated;
      const project = await ctx.call<NativeProject>("project.create", {
        name: action.name,
        root: action.root || ".",
      });
      if (!current()) return;
      ctx.update({
        projects: [...ctx.getState().projects, project],
        knownProjects: [
          ...ctx.getState().knownProjects,
          { ...project, path: project.root },
        ],
      });
      if (
        navigation !== ctx.getAttaching() || selection !== selectedProjectId(ctx.getState()) ||
        popup !== ctx.getState().popup
      ) return;
      try {
        const descriptor = await ctx.host.connectHost(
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
        if (ctx.getState().hostConnection?.projectId !== selectedId) return;
        if (descriptor.existingProjectId) {
          try {
            await ctx.getApi().request("project.delete_provisional", {
              project_id: project.id,
            });
            if (!current()) return;
            ctx.update({
              projects: ctx.getState().projects.filter(
                (p) => p.id !== project.id,
              ),
              knownProjects: ctx.getState().knownProjects.filter(
                (p) => p.id !== project.id,
              ),
            });
          } catch {
            ctx.toast(t("toast.provisionalProjectKept"));
          }
        }
        return descriptor.existingProjectId
          ? descriptor
          : ctx.getState().projects.find((p) => p.id === selectedId);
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
        action.projectId !== ctx.getState().hostConnection?.projectId
      )
        return;
      return ctx.host.refreshHost(action.reconcile === true);
    case "ReconnectBrowserHost":
    case "RetryHostCatalog": {
      if (
        action.type === "RetryHostCatalog" &&
        (!action.projectId ||
          action.projectId !== ctx.getState().hostConnection?.projectId)
      )
        return;
      if (state.hostConnection?.projectId)
        await ctx.host.loadHostCatalog(state.hostConnection.projectId);
      else {
        const activeFlavor = state.sessionId
          ? state.sessions.find((session) => session.id === state.sessionId)
              ?.hostFlavor
          : undefined;
        if (activeFlavor === "android_sandbox") return;
        const ticket = ctx.getAttaching();
        const id =
          state.sessionId ?? ctx.host.ensureDraftConversationId();
        await ctx.host.connectBrowserConversation(
          id,
          !state.sessionId,
          action.type === "ReconnectBrowserHost",
        );
        const current = () => ticket === ctx.getAttaching() && ctx.getState().sessionId === id;
        if (state.sessionId && current() && ctx.getCreationObserver() !== id)
          await ctx.host.openHostSession(null, id, current);
      }
      return;
    }
    case "ConnectHost":
      return await ctx.host.connectHost(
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
        action.projectId !== ctx.getState().hostConnection?.projectId ||
        !ctx.getState().projects.some((p) => p.id === action.projectId) ||
        ctx.getState().hostConnection?.localControl === false ||
        !ctx.host.localHostControl(action.projectId)
      )
        return;
      const cycle = ctx.getLifecycle();
      const owner = ctx.getState().authSession?.principal?.owner;
      const attempt = ctx.host.bumpAttempt();
      await ctx.getApi().disconnectHost();
      if (
        attempt !== ctx.host.attempt ||
        cycle !== ctx.getLifecycle() ||
        owner !== ctx.getState().authSession?.principal?.owner ||
        ctx.getState().hostConnection?.projectId !== action.projectId
      )
        return;
      const currentProjectId = action.projectId;
      ctx.update({
        agents: [],
        projects: ctx.getState().projects.map((p) =>
          p.id === currentProjectId
            ? { ...p, host_connected: false, status: "offline" }
            : p,
        ),
        knownProjects: ctx.getState().knownProjects.map((p) =>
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
      ctx.requireAuth();
      return;
    case "CanonicalImageLoaded":
      if (ctx.imageFallbacks.markCanonicalLoaded(action.fallbackUrl)) {
        ctx.update({
          transcript: {
            ...ctx.getState().transcript,
            blocks: ctx.getState().transcript.blocks.map((block) =>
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
      suppressAutomaticLogin(ctx.getApi().base);
      ctx.update({ authSession: { authenticated: false } });
      ctx.clearSessionMemory();
      ctx.clearReturnedComposer();
      ctx.clearAuthTimer();
      ctx.inboxTurn.clearAll();
      ctx.update({
        inboxMutations: {},
        inboxRetrieved: {},
        composerFocusRequest: undefined,
      });
      ctx.update({
        inboxPending: false,
        historyMutationPending: false,
        retryPending: false,
        retryOperationId: null,
      });
      ctx.clearComposer();
      ctx.permissions.reset();
      ctx.details.bumpAllReads();
      ctx.update({
        childList: null,
        childListError: null,
        childListLoading: false,
      });
      ctx.clientTools.reset();
      ctx.host.bumpAttempt();
      ctx.bumpLifecycle();
      ctx.bumpAttaching();
      ctx.stopSessionSocket();
      ctx.clearSubscription();
      ctx.update({ agents: [], hostConnection: { state: "detached" } });
      const api = ctx.getApi();
      const cycle = ctx.getLifecycle();
      let endSession: string | undefined;
      try {
        await api.disconnectHost(true, { trigger: "action:logout" });
        if (cycle !== ctx.getLifecycle() || api !== ctx.getApi()) return;
        endSession = await api.logout();
      } catch (error) {
        if (cycle !== ctx.getLifecycle() || api !== ctx.getApi()) return;
        throw error;
      }
      if (cycle !== ctx.getLifecycle() || api !== ctx.getApi()) return;
      ctx.stopSessionSocket();
      api.stop();
      ctx.bumpAttaching();
      ctx.clearSubscription();
      ctx.update({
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
      else navigateLoginPage(ctx.getApi().base, "?signed_out=1");
      return;
    }
    case "SetApiBase":
      return ctx.switchApiBase(action.value);
    case "ResetApiBase":
      return ctx.switchApiBase(null);
    case "Reconnect":
      return ctx.connect();
    case "ProbeHealth": {
      const api = ctx.getApi();
      const cycle = ctx.getLifecycle();
      await api.health();
      if (api !== ctx.getApi() || cycle !== ctx.getLifecycle()) return;
      return ctx.toast(t("toast.serviceAvailable"), "success");
    }
    case "LeaveCreation":
      return ctx.leaveCreation();
    case "CheckCreation":
      return ctx.checkCreation(action.value);
    case "NewBrowserChat":
      // Sessions (+) explicitly leaves the current Project. Keep generic
      // NewChat's remembered Project behavior for its other callers.
      ctx.newChat(false);
      ctx.host.setDraftConversationId(crypto.randomUUID());
      return ctx.dispatch({ type: "SelectDraftWorkspace" });
    case "NewChat":
      return ctx.newChat();
    case "LoadEarlier": {
      let current = ctx.getSubscription();
      if (
        !current ||
        current.snapshot.next_cursor == null ||
        ctx.historyReads.has(current)
      )
        return;
      const reads = [current];
      ctx.historyReads.add(current);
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
          const requestTicket = ctx.getAttaching();
          const resetRevision = ctx.getState().transcript.historyResetRevision;
          const active = () => requestSubscription === ctx.getSubscription() &&
            requestTicket === ctx.getAttaching() &&
            ctx.getReceiveSuspended() !== requestSubscription &&
            !ctx.historyResetPending.has(requestSubscription) &&
            ctx.getState().transcript.historyResetRevision === resetRevision;
          const history = JSON.stringify(selected.history);
          try {
            const page = await ctx.call<{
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
            ctx.snapshot(
              merged,
              current.snapshot,
              ctx.historyTargets.get(current) ?? current.snapshot,
            );
            ctx.loadedSubscriptions.add(current);
            if (current.snapshot.display?.high_water)
              ctx.requestDisplay(current, page.items);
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
            const ticket = ctx.getAttaching();
            await ctx.attach(id, true, true);
            if (
              ctx.getAttaching() !== ticket ||
              ctx.getState().sessionId !== id ||
              !ctx.getSubscription() ||
              ctx.getSubscription() === current
            )
              return;
            current = ctx.getSubscription()!;
            if (
              current.snapshot.next_cursor == null ||
              ctx.historyReads.has(current)
            )
              return;
            reads.push(current);
            ctx.historyReads.add(current);
          }
        }
      } finally {
        for (const read of reads) ctx.historyReads.delete(read);
      }
      return;
    }
    case "GetSessionSnapshot": {
      // Read-only preview: the session cache, else one WebSocket page.
      const id = String(action.value ?? "");
      const cached =
        ctx.getSubscription()?.snapshot.session.id === id
          ? ctx.getSubscription()!.snapshot
          : ctx.sessionCache.get(id)?.snapshot;
      if (cached) return cached;
      // Search preview observes the exact target path without selecting it,
      // claiming an executor or touching the global Host transport.
      const api = ctx.getApi();
      const observer = new SessionSocket(
        (path) => api.url(path),
        undefined,
        undefined,
        () => api.applicationFrameBytes,
        () => ctx.getState().capabilities?.features.session_bootstrap_batches === true,
      );
      const cycle = ctx.getLifecycle();
      ctx.previewSockets.add(observer);
      const current = () => ctx.previewSockets.has(observer) &&
        api === ctx.getApi() && cycle === ctx.getLifecycle();
      try {
        const preview = await observer.open(
          id,
          {},
          {
            event: () => {},
            authRequired: () => { if (current()) ctx.requireAuth(); },
          },
        );
        return current() ? preview.snapshot : undefined;
      } catch (error) {
        if (current()) throw error;
        return undefined;
      } finally {
        ctx.previewSockets.delete(observer);
        observer.stop();
      }
    }
    case "RecoverSessionTransport": {
      if (state.sessionTransportRecovery !== "failed" || state.sessionAttachingId ||
          !state.authSession?.authenticated || state.authRequired ||
          state.page !== "conversation" || state.popup.type === "subagentDetail" ||
          ctx.getSessionSocket()?.selectedId !== state.sessionId) return;
      return await ctx.getSessionSocket()?.refresh();
    }
    case "Attach": {
      if (state.sessionAttachingId === action.value) return;
      const targetId = String(action.value ?? "");
      if (targetId === state.sessionId && ctx.getSubscription() &&
          (state.page !== "conversation" || state.viewMode === "plugin-management")) {
        const nextHash = `#/${sessionPath(targetId)}`;
        if (location.hash !== nextHash) history.pushState(null, "", nextHash);
        ctx.update({ pluginWorkspace: null });
        ctx.showSessionRoute({ page: "conversation", sessionId: targetId });
        return;
      }
      if (state.page !== "conversation" && targetId) {
        const nextHash = `#/${sessionPath(targetId)}`;
        if (location.hash !== nextHash) history.pushState(null, "", nextHash);
      }
      return await ctx.attach(action.value);
    }
    case "OpenPlugins":
    case "OpenPluginsPage": {
      const route = parseLocation(location.pathname, location.hash);
      const sessionId = state.page === "plugin" ? route.sessionId : state.sessionId;
      if (sessionId && state.sessionId === sessionId && ctx.getSubscription()) {
        if (
          state.page !== "conversation" ||
          state.popup.type !== "none" ||
          state.rightOverlayOpen
        )
          ctx.update({
            page: "conversation",
            pluginId: null,
            pluginWorkspace: null,
            rightOverlayOpen: false,
            popup: { type: "none" },
          });
        ctx.selectSessionTab("plugin-management");
        return;
      }
      const returnPath = state.page === "plugins" || state.page === "plugin"
        ? state.pluginReturnPath : location.hash || "#/";
      if (location.hash !== "#/plugins") history.pushState(null, "", "#/plugins");
      ctx.update({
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
      ctx.update({
        pluginWorkspace: { type: "view", pluginId: action.id },
        popup:
          state.popup.type === "settings" ? state.popup : { type: "none" },
      });
      return;
    }
    case "ClosePluginPage": {
      if (state.pluginWorkspace) {
        ctx.update({ pluginWorkspace: null });
        return;
      }
      const expandedPluginReturn = ctx.getExpandedPluginReturn();
      const expandedReturn =
        state.page === "plugin" &&
        expandedPluginReturn?.sessionId === state.sessionId
          ? expandedPluginReturn.path
          : null;
      const route = parseLocation(location.pathname, location.hash);
      const path = expandedReturn || state.pluginReturnPath ||
        (route.sessionId ? `#/${sessionPath(route.sessionId)}` : "#/");
      ctx.setExpandedPluginReturn(null);
      const destination = parseLocation(location.pathname, path);
      history.pushState(null, "", path);
      if (destination.page !== "plugins") ctx.update({ pluginReturnPath: null });
      ctx.route();
      return;
    }
    case "OpenDashboard":
      ctx.openDashboard(action.value);
      return;
    case "CloseDashboard":
      ctx.closeDashboard();
      return;
    case "SetAccountPreferences":
      ctx.update({ accountPreferences: action.value });
      return;
    case "Navigate":
      ctx.update({ page: action.value });
      return;
    case "RouteChanged":
      return ctx.route();
    case "AddSlashChip":
      ctx.update({
        composerSlashChips: [...state.composerSlashChips, action.chip].slice(
          0,
          32,
        ),
      });
      return;
    case "RemoveSlashChip":
      ctx.update({
        composerSlashChips: state.composerSlashChips.filter(
          (_, index) => index !== action.index,
        ),
      });
      return;
    case "PasteComposerImages":
      return await ctx.pasteImages(action.files ?? []);
    case "RemoveComposerImage": {
      if (state.isCreatingSession) return;
      const image = state.composerImages.find((item) => item.id === action.value);
      if (image) URL.revokeObjectURL(image.previewUrl);
      ctx.update({
        composerImages: state.composerImages.filter(
          (item) => item.id !== action.value,
        ),
      });
      return;
    }
    case "RetryAgentInit":
      return await ctx.compaction.recoverSession("session.retry_agent_init");
    case "RetryAutoCompaction":
      return await ctx.compaction.recoverSession("session.retry_auto_compaction");
    case "ReopenFaultedSession": {
      const id = state.sessionId;
      if (!id || state.sessionRecoveryPending || state.transcript.sessionStatus !== "faulted") return;
      ctx.update({ sessionRecoveryPending: true });
      try {
        const revision = ctx.getSubscription()?.snapshot.session.revision;
        const params = ctx.getApi().applicationFrameBytes !== undefined && Number.isSafeInteger(revision)
          ? { expected_revision: revision }
          : {};
        await ctx.call("session.close", params, id);
        if (ctx.getState().sessionId === id)
          await ctx.attach(id, true, false, true);
      } finally {
        ctx.update({ sessionRecoveryPending: false });
      }
      return;
    }
    case "CheckSessionRecovery": {
      const request = ctx.compaction.getRecoveryRequest(state.sessionId ?? "");
      if (request)
        return await ctx.compaction.recoverSession(
          request.method as
            | "session.retry_agent_init"
            | "session.retry_auto_compaction",
        );
      return;
    }
    case "Compact":
      return await ctx.compaction.compact(action.instruction ?? "");
    case "ResumeInboxInput":
    case "TakeInboxInput":
    case "UpdateInboxInput":
    case "RemoveInboxInput":
      return await ctx.inboxTurn.mutateInbox(action);
    case "RestoreInboxInput":
      return ctx.inboxTurn.restoreInboxInput();
    case "DiscardInboxInput": {
      const remaining = { ...state.inboxRetrieved };
      if (state.sessionId) delete remaining[state.sessionId];
      ctx.update({ inboxRetrieved: remaining });
      return;
    }
    case "BypassPluginsOnce":
      ctx.plugins.allowBypassOnce();
      return;
    case "QueueInput":
      return await ctx.inboxTurn.submitInbox("queue");
    case "SteerInput":
      return await ctx.inboxTurn.submitInbox("steer", action.onAdmitted);
    case "Submit":
      // Queue and steer have their own actions. A leftover mode must not
      // fall through into an ordinary turn.
      if (action.mode) throw Error(t("composer.inbox.unavailable"));
      return await ctx.inboxTurn.submit(action.onAdmitted);
    case "Interrupt": {
      const sessionId = ctx.getState().sessionId;
      const stop = sessionId ? ctx.stopLocally(sessionId) : null;
      try {
        await ctx.call("session.interrupt");
      } catch (error) {
        if (stop && ctx.getInterruptFence() === stop) {
          // The turn keeps running: its blocks resume streaming.
          for (const block of stop.stopped)
            if (block.stream === "stopped") block.stream = "streaming";
          ctx.releaseInterrupt();
        }
        throw error;
      }
      // Nothing was running (an inbox-only stop): no settlement follows.
      if (
        stop &&
        ctx.getInterruptFence() === stop &&
        ctx.getState().transcript.sessionStatus !== "busy"
      )
        ctx.releaseInterrupt();
      ctx.toast(t("toast.interruptRequested"), "success");
      return;
    }
    case "RefreshProjects": {
      const cycle = ctx.getLifecycle();
      const listed = await ctx.call<{ items: NativeProject[] }>(
        "project.list",
        {},
        undefined,
      );
      if (cycle !== ctx.getLifecycle()) return;
      ctx.update({
        projects: listed.items,
        knownProjects: listed.items.map((p) => ({ ...p, path: p.root })),
      });
      return listed.items;
    }
    case "RefreshSessions": {
      await ctx.sessionList.reload();
      return;
    }
    case "SshConfigHosts":
      return ctx.getApi().sshConfigHosts();
    case "SshEnsureKeypair":
      return ctx.getApi().sshEnsureKeypair();
    case "SshRemoveKnownHost":
      return ctx.getApi().sshRemoveKnownHost(action.host, action.port);
    case "SshSaveVaultProfile":
      return ctx.getApi().sshSaveVaultProfile(action.profile);
    case "SshDeleteVaultProfile":
      return ctx.getApi().sshDeleteVaultProfile(action.id);
    case "SshDeleteVaultKey":
      return ctx.getApi().sshDeleteVaultKey(action.id);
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
}
