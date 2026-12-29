import {
  CommandError,
  type ApiClient,
  type HostLifecycleTrigger,
} from "../../client/api";
import {
  hostCarrier,
  hostLocator,
  hostPreferenceScope,
  rememberHost,
} from "../../client/host-locators";
import {
  clearHostQuarantine,
  hostTerminalCode,
  preparedHostCandidate,
  prepareHostCandidate,
  quarantinedHost,
  quarantineHost,
} from "../../client/host-quarantine";
import { getLocalProfileForProject } from "../../client/ssh-local-store";
import type {
  AgentInfo,
  AppState,
  BrowserHostFlavor,
  NativeHostCause,
  NativeHostReadiness,
  NativeHostState,
  NativeProject,
  NativeSnapshot,
} from "../../client/types";
import { t } from "../../i18n";
import {
  hostStatePatch,
  projectHostSnapshot,
  selectedProjectId,
} from "../host-readiness";

export interface StoreHostControllerDeps {
  getState: () => AppState;
  observingCreation: (id: string) => boolean;
  update: (value: Partial<AppState>) => void;
  getApi: () => ApiClient;
  getLifecycle: () => number;
  getAttaching: () => number;
  supports: (method: string) => boolean;
  call: <T = any>(
    method: string,
    params?: Record<string, unknown>,
    sessionId?: string,
  ) => Promise<T>;
  toast: (text: string, kind?: string) => void;
  newChat: (activateBrowser?: boolean) => void | Promise<void>;
  clearComposer: () => void;
  applyDraftAgentDefaults: () => void;
  refreshDraftDefaults: () => Promise<void>;
  attach: (
    sessionId: string,
    silent?: boolean,
    loadMore?: boolean,
    preserveComposer?: boolean,
    activateRuntime?: boolean,
  ) => Promise<void>;
  snapshot: (snapshot: NativeSnapshot) => void;
}

/** Owns Project Host and browser conversation host readiness, observation, watch, catalog, and attachment. */
export class StoreHostController {
  private hostAttempt = 0;
  private hostRefresh = 0;
  private hostStateRevision = 0;
  private projectAgentCatalogRead = 0;
  private projectHostWatch?: {
    projectId: string;
    owner: string;
    cycle: number;
    retry: number;
    pending?: NativeHostState | null;
  };
  private hostObservation?: {
    projectId: string;
    attempt: number;
    cycle: number;
    navigation: number;
    owner?: string;
    dirty: boolean;
  };
  private hostAttachment: { attempt: number; projectId: string } | null = null;
  private draftConversationId: string | null = null;
  private draftConversationOwner: string | null = null;
  private browserPreparation: {
    id: string;
    flavor: BrowserHostFlavor;
    attempt: number;
    cycle: number;
    owner?: string;
    promise: Promise<void>;
  } | null = null;
  private browserPrepared: {
    id: string;
    flavor: BrowserHostFlavor;
    cycle: number;
    owner: string;
  } | null = null;

  constructor(private readonly deps: StoreHostControllerDeps) {}

  get attempt(): number {
    return this.hostAttempt;
  }

  bumpAttempt(): number {
    return ++this.hostAttempt;
  }

  get stateRevision(): number {
    return this.hostStateRevision;
  }

  bumpStateRevision(): number {
    return ++this.hostStateRevision;
  }

  invalidateCatalogReads() {
    this.projectAgentCatalogRead++;
  }

  get attachment() {
    return this.hostAttachment;
  }

  setAttachment(attachment: { attempt: number; projectId: string } | null) {
    this.hostAttachment = attachment;
  }

  clearAttachment(attachment: { attempt: number; projectId: string }) {
    if (this.hostAttachment === attachment) {
      this.hostAttachment = null;
      this.flushProjectHostWatch();
    }
  }

  getDraftConversationId(): string | null {
    return this.draftConversationId;
  }

  setDraftConversationId(id: string | null) {
    this.draftConversationId = id;
  }

  ensureDraftConversationId(): string {
    return (this.draftConversationId ??= crypto.randomUUID());
  }

  clearBrowserPrepared() {
    this.browserPrepared = null;
  }

  clearBrowserDraftState() {
    this.hostAttempt++;
    this.draftConversationId = crypto.randomUUID();
    this.browserPrepared = null;
    this.browserPreparation = null;
  }

  onUpdateStateChange(
    oldHost: AppState["hostConnection"],
    value: Partial<AppState>,
  ) {
    if (
      this.projectHostWatch?.pending !== undefined &&
      (oldHost !== this.deps.getState().hostConnection ||
        Object.hasOwn(value, "sessionAttachingId"))
    )
      queueMicrotask(() => this.flushProjectHostWatch());
  }

  onAuthCancelled() {
    this.hostAttempt++;
    this.browserPrepared = null;
  }

  onGlobalSocketClosed() {
    this.browserPrepared = null;
    const host = this.deps.getState().hostConnection;
    if (host?.conversationId) this.hostAttempt++;
    if (
      host?.projectId &&
      (host.carrierMode === "browser_relay_active" ||
        (!host.carrierMode && host.effectiveTransport === "relay"))
    )
      this.suspendHost(host.projectId);
    ++this.hostStateRevision;
  }

  savedDraftFlavor(): BrowserHostFlavor {
    return "browser_sandbox";
  }

  draftFlavor(): BrowserHostFlavor | undefined {
    return this.deps.getState().draftWorkspace.kind === "browser_sandbox"
      ? "browser_sandbox"
      : undefined;
  }

  hostScope() {
    return hostPreferenceScope(
      this.deps.getApi().base,
      this.deps.getState().authSession,
    );
  }

  hostReadyFor(projectId: string) {
    const state = this.deps.getState();
    const api = this.deps.getApi();
    const host = state.hostConnection;
    if (
      host?.projectId !== projectId ||
      host.state !== "ready" ||
      !host.connected
    )
      return false;
    if (host.carrierMode === "browser_relay_active")
      return api.hasOpenRelayFor(projectId, host.connectionGeneration);
    if (host.carrierMode) return host.carrierMode !== "detached";
    const transport =
      (api.currentHostProject() === projectId
        ? api.currentHostTransport()
        : null) ??
      host.effectiveTransport ??
      host.transport;
    return transport !== "relay" || api.hasOpenRelayFor(projectId);
  }

  rememberHostTerminal(projectId: string, code: unknown, reason?: unknown) {
    if (!hostTerminalCode(code)) return;
    const state = this.deps.getState();
    const project = state.projects.find((item) => item.id === projectId);
    const connection = state.hostConnection;
    if (!project || connection?.projectId !== projectId) return;
    const candidate = preparedHostCandidate(
      this.hostScope(),
      projectId,
      connection.endpoint || hostLocator(this.hostScope(), project),
      project.root || ".",
    );
    if (candidate) quarantineHost(candidate, code, reason);
  }

  /** Execution fences retain a live relay; only known transport loss retires its attempt. */
  suspendHost(
    projectId?: string,
    cause?: NativeHostCause,
    readiness?: NativeHostReadiness,
    preserveTransport = false,
  ) {
    if (!projectId) return;
    const state = this.deps.getState();
    const connection = state.hostConnection;
    const matched = connection?.projectId === projectId;
    if (
      matched &&
      readiness &&
      (connection.connectionGeneration ??
        connection.readiness?.connection_generation) &&
      readiness.connection_generation !==
        (connection.connectionGeneration ??
          connection.readiness?.connection_generation)
    )
      return;
    const connected =
      readiness?.connected ??
      (preserveTransport && matched && connection.connected === true);
    if (matched) {
      const terminalCause = readiness?.cause ?? cause;
      if (!connection.observeRoute)
        this.rememberHostTerminal(projectId, terminalCause?.code);
      ++this.hostStateRevision;
      if (!connected) this.hostAttempt++;
    }
    this.deps.update({
      ...(matched
        ? {
            agents: [],
            hostConnection: {
              ...connection,
              ...(readiness
                ? hostStatePatch({
                    readiness,
                    connected: readiness.connected,
                    ready: readiness.ready,
                  })
                : {
                    state: connected ? "unready" : "suspended",
                    connected,
                    readiness: undefined,
                    cause: cause ?? connection.cause,
                    reason: cause?.code ?? "host_detached",
                  }),
              catalogReady: false,
              catalogError: undefined,
              restoringSession:
                !!state.sessionId && selectedProjectId(state) === projectId,
            },
          }
        : {}),
      projects: state.projects.map((project) =>
        project.id === projectId
          ? {
              ...project,
              host_connected: connected,
              status: connected ? "online" : "offline",
              ...(connected ? { provisional: false } : {}),
            }
          : project,
      ),
      knownProjects: state.knownProjects.map((project) =>
        project.id === projectId
          ? {
              ...project,
              host_connected: connected,
              status: connected ? "online" : "offline",
              ...(connected ? { provisional: false } : {}),
            }
          : project,
      ),
    });
  }

  selectProjectDraft(project: NativeProject, kind: "local" | "remote", preserveComposer = false) {
    const state = this.deps.getState();
    if (!preserveComposer && !state.sessionId && project.id !== state.draftWorkspace.projectId)
      this.deps.clearComposer();
    this.setDraftConversationId(null);
    try {
      localStorage.setItem("microcrab.host-project.v2:" + this.hostScope(), project.id);
    } catch {
      // The current selection remains authoritative without persistent storage.
    }
    this.deps.update({
      draftWorkspace: { kind, projectId: project.id, path: project.root, label: project.name },
      showWorkspaceDropdown: false,
    });
  }

  async resumeProject(
    projectId: string,
    trigger: HostLifecycleTrigger,
    restoreSession = true,
  ) {
    const state = this.deps.getState();
    const api = this.deps.getApi();
    const previous = state.hostConnection;
    const attempt = ++this.hostAttempt;
    const cycle = this.deps.getLifecycle();
    const owner = state.authSession?.principal?.owner;
    const revision = this.hostStateRevision;
    const navigation = this.deps.getAttaching();
    const selected = selectedProjectId(state);
    const project = state.projects.find((item) => item.id === projectId);
    const current = () => {
      const latest = this.deps.getState();
      return (
        attempt === this.hostAttempt &&
        cycle === this.deps.getLifecycle() &&
        revision === this.hostStateRevision &&
        navigation === this.deps.getAttaching() &&
        owner === latest.authSession?.principal?.owner &&
        !!latest.authSession?.authenticated &&
        selected === selectedProjectId(latest) &&
        !!latest.projects.find(
          (item) =>
            item.id === projectId &&
            item.root === project?.root &&
            item.host_id === project?.host_id &&
            item.workspace_id === project?.workspace_id,
        )
      );
    };
    if (!owner || !project) return;
    this.deps.update({
      agents: [],
      hostConnection: {
        ...(previous?.projectId === projectId ? previous : undefined),
        state: "connecting",
        projectId,
        connected: false,
        catalogReady: false,
        restoringSession: !!state.sessionId && selected === projectId,
      },
    });
    if (api.currentHostProject() && api.currentHostProject() !== projectId)
      // Release only this tab's previous relay, never a route observed by GET.
      void api.releaseHostObservation(trigger).catch(() => {});
    try {
      const view = await api.request<NativeHostState>("project.host_state", {
        project_id: projectId,
      });
      if (!current()) return;
      const snapshot = projectHostSnapshot(view, projectId, project);
      if (!snapshot.detached) {
        this.applyHostObservation(
          projectId,
          snapshot,
          previous?.projectId === projectId ? previous : undefined,
        );
        const appliedRevision = this.hostStateRevision;
        const applied = () => {
          const latest = this.deps.getState();
          return (
            attempt === this.hostAttempt &&
            cycle === this.deps.getLifecycle() &&
            owner === latest.authSession?.principal?.owner &&
            !!latest.authSession?.authenticated &&
            appliedRevision === this.hostStateRevision &&
            selected === selectedProjectId(latest)
          );
        };
        await this.finishHostObservation(projectId, applied, restoreSession);
        return;
      }
      // The only automatic attach is a saved-locator resume after a definitive
      // detached observation. The Server also fences route insertion after GET.
      if (
        snapshot.carrier !== "detached" ||
        (previous?.projectId === projectId && previous.observeRoute)
      ) {
        this.applyHostObservation(projectId, snapshot);
        return;
      }
      const endpoint = hostLocator(this.hostScope(), project);
      if (!endpoint) {
        this.applyHostObservation(projectId, snapshot);
        return;
      }
      this.deps.update({
        hostConnection: { state: "detached", projectId, endpoint },
      });
      try {
        await this.connectHost(
          projectId,
          endpoint,
          undefined,
          undefined,
          trigger,
          restoreSession,
          true,
        );
      } catch (error) {
        const latest = this.deps.getState();
        if (
          error instanceof CommandError &&
          error.code === "host_route_observation_changed" &&
          cycle === this.deps.getLifecycle() &&
          owner === latest.authSession?.principal?.owner &&
          navigation === this.deps.getAttaching() &&
          latest.hostConnection?.projectId === projectId &&
          latest.hostConnection.reason === error.code
        )
          await this.refreshHost(false, false, restoreSession);
        // Failed resumes need explicit recovery. Never retry Pair or a mutation.
      }
    } catch (error) {
      if (current()) this.failHostObservation(projectId, error);
    }
  }

  connectBrowserConversation(
    id: string,
    draft = false,
    reconnect = false,
  ): Promise<void> {
    const state = this.deps.getState();
    const flavor = draft
      ? this.draftFlavor()
      : state.sessions.find((session) => session.id === id)?.hostFlavor;
    if (flavor !== "browser_sandbox")
      return Promise.reject(Error(t("browserHost.bindingChanged")));
    const pending = this.browserPreparation;
    const owner = state.authSession?.principal?.owner;
    if (draft && owner) {
      if (
        this.draftConversationOwner &&
        this.draftConversationOwner !== owner
      ) {
        id = crypto.randomUUID();
        this.draftConversationId = id;
      }
      this.draftConversationOwner = owner;
    }
    const cycle = this.deps.getLifecycle();
    if (
      !reconnect &&
      pending?.id === id &&
      pending.flavor === flavor &&
      pending.attempt === this.hostAttempt &&
      pending.cycle === cycle &&
      pending.owner === owner
    )
      return pending.promise;
    const host = state.hostConnection;
    if (
      !reconnect &&
      this.browserPrepared?.id === id &&
      this.browserPrepared.flavor === flavor &&
      this.browserPrepared.cycle === cycle &&
      this.browserPrepared.owner === owner &&
      host?.conversationId === id &&
      host.hostFlavor === flavor &&
      host.state === "ready" &&
      host.connected &&
      host.catalogReady &&
      state.agents.length
    )
      return Promise.resolve();
    if (reconnect && this.browserPrepared?.id === id)
      this.browserPrepared = null;
    const promise = this.prepareBrowserConversation(
      id,
      draft,
      flavor,
      reconnect,
    );
    const preparation = {
      id,
      flavor,
      attempt: this.hostAttempt,
      cycle,
      owner,
      promise,
    };
    this.browserPreparation = preparation;
    const settled = () => {
      if (this.browserPreparation === preparation)
        this.browserPreparation = null;
    };
    void promise.then(settled, settled);
    return promise;
  }

  private async prepareBrowserConversation(
    id: string,
    draft: boolean,
    flavor: BrowserHostFlavor,
    reconnect = false,
  ) {
    const owner = this.deps.getState().authSession?.principal?.owner;
    if (!owner) throw Error(t("browserHost.authenticationRequired"));
    const attempt = ++this.hostAttempt;
    const cycle = this.deps.getLifecycle();
    const current = () => {
      const latest = this.deps.getState();
      return (
        attempt === this.hostAttempt &&
        cycle === this.deps.getLifecycle() &&
        latest.authSession?.principal?.owner === owner &&
        (draft
          ? latest.sessionId === null &&
            this.draftFlavor() === flavor &&
            this.draftConversationId === id
          : latest.sessionId === id &&
            latest.sessions.find((session) => session.id === id)
              ?.hostFlavor === flavor)
      );
    };
    this.deps.update({
      hostConnection: {
        state: "connecting",
        conversationId: id,
        hostFlavor: flavor,
        connected: false,
      },
      agents: [],
    });
    try {
      const browser = await this.deps
        .getApi()
        .connectBrowserConversation(id, owner, flavor, false, reconnect);
      if (!current()) return;
      const catalog = await this.deps.call<{ items: AgentInfo[] }>(
        "agent.catalog",
        { conversation_id: id },
        undefined,
      );
      if (!current()) return;
      if (!catalog.items.length)
        throw Error(t("browserHost.catalogUnavailable"));
      this.deps.update({
        agents: catalog.items,
        hostConnection: {
          state: "ready",
          connected: true,
          catalogReady: true,
          serverOwned: browser.serverOwned === true,
          browserParticipant: browser.participant === true,
          conversationId: id,
          hostFlavor: flavor,
        },
      });
      this.deps.applyDraftAgentDefaults();
      this.browserPrepared = { id, flavor, cycle, owner };
      if (draft) this.draftConversationId = id;
    } catch (error) {
      if (this.browserPrepared?.id === id) this.browserPrepared = null;
      if (current())
        this.deps.update({
          hostConnection: {
            state: "suspended",
            connected: false,
            conversationId: id,
            hostFlavor: flavor,
            catalogError: String(error),
          },
        });
      throw error;
    }
  }

  async loadHostCatalog(projectId: string) {
    const state = this.deps.getState();
    if (selectedProjectId(state) !== projectId || !this.hostReadyFor(projectId))
      return;
    const navigation = this.deps.getAttaching();
    const attempt = this.hostAttempt;
    const cycle = this.deps.getLifecycle();
    const revision = this.hostStateRevision;
    const owner = state.authSession?.principal?.owner;
    const host = state.hostConnection!;
    const api = this.deps.getApi();
    const ticket = ++this.projectAgentCatalogRead;
    const currentHost = () => {
      const latest = this.deps.getState();
      return (
        attempt === this.hostAttempt &&
        cycle === this.deps.getLifecycle() &&
        revision === this.hostStateRevision &&
        api === this.deps.getApi() &&
        owner === latest.authSession?.principal?.owner &&
        !!latest.authSession?.authenticated &&
        host.connectionGeneration ===
          latest.hostConnection?.connectionGeneration &&
        host.carrierMode === latest.hostConnection?.carrierMode &&
        this.hostReadyFor(projectId)
      );
    };
    const current = () =>
      ticket === this.projectAgentCatalogRead &&
      currentHost() &&
      navigation === this.deps.getAttaching() &&
      projectId === selectedProjectId(this.deps.getState());
    try {
      const catalog = await this.deps.call<{ items: AgentInfo[] }>(
        "agent.catalog",
        { project_id: projectId },
        undefined,
      );
      if (!current()) return;
      if (!catalog.items.length)
        throw Error(t("error.host.noAvailableComponents"));
      if (
        catalog.items.some(
          (item) => typeof item.component !== "string" || !item.component,
        )
      )
        throw Error(t("error.host.missingComponentId"));
      this.deps.update({
        agents: catalog.items,
        hostConnection: {
          ...this.deps.getState().hostConnection!,
          catalogError: undefined,
          catalogReady: true,
        },
      });
      this.deps.applyDraftAgentDefaults();
    } catch (error) {
      if (current())
        this.deps.update({
          agents: [],
          hostConnection: {
            ...this.deps.getState().hostConnection!,
            catalogReady: false,
            catalogError:
              error instanceof Error ? error.message : String(error),
          },
        });
    }
  }

  applyHostObservation(
    projectId: string,
    {
      carrier,
      generation,
      descriptor,
      detached,
      ...patch
    }: ReturnType<typeof projectHostSnapshot>,
    previous?: AppState["hostConnection"],
  ) {
    const state = this.deps.getState();
    const api = this.deps.getApi();
    const prior = previous ?? state.hostConnection;
    const { connectionGeneration: oldGeneration } = prior ?? {};
    const exactLocal = api.ownsHostGeneration(projectId, generation);
    const localTransport =
      api.currentHostProject() === projectId ? api.currentHostTransport() : null;
    const activeRelay =
      carrier === "browser_relay" &&
      api.hasOpenRelayFor(projectId, generation ?? null);
    const carrierMode =
      carrier === "browser_relay"
        ? activeRelay
          ? "browser_relay_active"
          : "browser_relay_passive"
        : carrier;
    if (
      carrier &&
      localTransport &&
      (localTransport === "relay" ? !activeRelay : !exactLocal)
    )
      void api.releaseHostObservation("action:refresh_host").catch(() => {});
    // The historical GET has no carrier proof. Preserve a locally known connection,
    // but don't borrow readiness from an unidentified peer route.
    const legacyLocal =
      !carrier &&
      !!localTransport &&
      (!generation || !oldGeneration || exactLocal);
    if (!carrier && patch.connected && !legacyLocal) patch.state = "unready";
    const effectiveTransport =
      carrier === "browser_relay"
        ? "relay"
        : carrier === "server_direct_grpc"
          ? "grpc"
          : carrier === "server_direct_ssh"
            ? "ssh"
            : carrier === "server_direct_outbound"
              ? "outbound"
              : legacyLocal
                ? (localTransport ?? undefined)
                : undefined;
    const changed =
      prior?.projectId !== projectId ||
      oldGeneration !== generation ||
      prior?.state !== patch.state ||
      prior?.connected !== patch.connected ||
      prior?.carrierMode !== carrierMode;
    if (changed) ++this.hostStateRevision;
    const projectOnline = <T extends { id: string }>(item: T) =>
      item.id !== projectId
        ? item
        : {
            ...item,
            host_connected: patch.connected,
            status: patch.connected ? "online" : "offline",
            ...(patch.connected ? { provisional: false } : {}),
          };
    const pinnedSession =
      !!state.sessionId && selectedProjectId(state) === projectId;
    this.deps.update({
      ...(changed || patch.state !== "ready" ? { agents: [] } : {}),
      hostConnection: {
        ...state.hostConnection,
        ...patch,
        projectId,
        carrierMode,
        connectionGeneration: generation,
        descriptor,
        workspace:
          descriptor?.workspace_root ??
          (legacyLocal ? prior?.workspace : undefined),
        effectiveTransport,
        observeRoute: !!carrier || !legacyLocal || prior?.observeRoute,
        localControl:
          patch.connected &&
          (carrier === "browser_relay"
            ? activeRelay
            : exactLocal || legacyLocal),
        ...(changed || patch.state !== "ready"
          ? {
              catalogReady: false,
              catalogError: undefined,
              restoringSession: pinnedSession,
              operations: undefined,
            }
          : {
              // resumeProject cleared the published catalog while validating selection.
              catalogReady: previous ? false : prior?.catalogReady,
              catalogError: previous ? undefined : prior?.catalogError,
            }),
        recoverAddress: detached && !prior?.endpoint,
        debugError: undefined,
      },
      ...(changed
        ? {
            projects: state.projects.map(projectOnline),
            knownProjects: state.knownProjects.map(projectOnline),
          }
        : {}),
    });
  }

  failHostObservation(projectId: string, error: unknown) {
    ++this.hostStateRevision;
    const state = this.deps.getState();
    this.deps.update({
      agents: [],
      hostConnection: {
        ...state.hostConnection,
        projectId,
        state: "suspended",
        connected: false,
        observeRoute: true,
        catalogReady: false,
        catalogError: undefined,
        localControl: false,
        restoringSession:
          !!state.sessionId && selectedProjectId(state) === projectId,
        reason: "host_observation_failed",
        cause: undefined,
        debugError: error instanceof Error ? error.message : String(error),
      },
    });
  }

  async finishHostObservation(
    projectId: string,
    current: () => boolean,
    restore: boolean,
    retryCatalog = false,
  ) {
    if (!current() || !this.hostReadyFor(projectId)) return;
    const host = this.deps.getState().hostConnection!;
    if (!host.catalogReady && (!host.catalogError || retryCatalog))
      await this.loadHostCatalog(projectId);
    const afterCatalog = this.deps.getState();
    if (
      !current() ||
      !this.hostReadyFor(projectId) ||
      !afterCatalog.hostConnection?.catalogReady ||
      !restore ||
      !afterCatalog.hostConnection.restoringSession ||
      this.hostAttachment
    )
      return;
    const attachment = { attempt: this.hostAttempt, projectId };
    this.hostAttachment = attachment;
    try {
      if ((await this.restoreHostSession(projectId, current)) && current())
        this.deps.update({
          hostConnection: {
            ...this.deps.getState().hostConnection!,
            restoringSession: false,
          },
        });
    } finally {
      if (this.hostAttachment === attachment) {
        this.hostAttachment = null;
        this.flushProjectHostWatch();
      }
    }
  }

  localHostControl(projectId: string) {
    const api = this.deps.getApi();
    const host = this.deps.getState().hostConnection;
    if (host?.projectId !== projectId || host.localControl === false || api.currentHostProject() !== projectId)
      return false;
    return host?.connectionGeneration
      ? host.effectiveTransport === "relay"
        ? api.hasOpenRelayFor(projectId, host.connectionGeneration)
        : api.ownsHostGeneration(projectId, host.connectionGeneration)
      : !host?.carrierMode;
  }

  syncProjectHostWatch() {
    const state = this.deps.getState();
    const api = this.deps.getApi();
    const projectId = selectedProjectId(state);
    const owner = state.authSession?.principal?.owner;
    const previous = this.projectHostWatch;
    const cycle = this.deps.getLifecycle();
    if (
      !projectId ||
      !owner ||
      state.connection !== "ws" ||
      !state.authSession?.authenticated ||
      !this.deps.supports("project.host_watch")
    ) {
      this.projectHostWatch = undefined;
      api.stopProjectHostWatch();
      return;
    }
    if (
      previous?.projectId === projectId &&
      previous.owner === owner &&
      previous.cycle === cycle
    )
      return;
    this.beginProjectHostWatch({
      projectId,
      owner,
      cycle,
      retry: 0,
    });
  }

  private beginProjectHostWatch(
    watch: NonNullable<StoreHostController["projectHostWatch"]>,
  ) {
    this.projectHostWatch = watch;
    this.deps.getApi().watchProjectHost(watch.projectId, (summary) => {
      const current = () => {
        const latest = this.deps.getState();
        return (
          this.projectHostWatch === watch &&
          watch.cycle === this.deps.getLifecycle() &&
          watch.owner === latest.authSession?.principal?.owner &&
          watch.projectId === selectedProjectId(latest) &&
          latest.connection === "ws"
        );
      };
      if (!current()) return;
      watch.pending = summary ?? null;
      if (summary) watch.retry = 0;
      this.flushProjectHostWatch();
      if (!summary && watch.retry === 0)
        setTimeout(() => {
          if (current())
            this.beginProjectHostWatch({
              ...watch,
              retry: 1,
              pending: undefined,
            });
        }, 500);
    });
  }

  flushProjectHostWatch() {
    const watch = this.projectHostWatch;
    const state = this.deps.getState();
    const host = state.hostConnection;
    const current = () => {
      const latest = this.deps.getState();
      return (
        !!watch &&
        this.projectHostWatch === watch &&
        watch.cycle === this.deps.getLifecycle() &&
        watch.owner === latest.authSession?.principal?.owner &&
        watch.projectId === selectedProjectId(latest) &&
        latest.connection === "ws"
      );
    };
    if (
      !watch ||
      watch.pending === undefined ||
      !current() ||
      !host ||
      host.projectId !== watch.projectId ||
      host.state === "connecting" ||
      this.hostAttachment ||
      state.sessionAttachingId
    )
      return;
    const summary = watch.pending;
    watch.pending = undefined;
    if (!summary) {
      this.failHostObservation(
        watch.projectId,
        Error("Project Host observation unavailable"),
      );
      return;
    }
    // A deferred event from before a successful attach must not roll back its exact generation.
    const known = host.connectionGeneration;
    const observed = summary.connection_generation;
    if (
      known &&
      ((!observed && summary.carrier_mode === "detached") ||
        (observed &&
          /^\d+$/.test(known) &&
          /^\d+$/.test(observed) &&
          BigInt(observed) < BigInt(known)))
    )
      return;
    const project = this.deps
      .getState()
      .projects.find((item) => item.id === watch.projectId);
    let snapshot: ReturnType<typeof projectHostSnapshot>;
    try {
      snapshot = projectHostSnapshot(summary, watch.projectId, project);
    } catch (error) {
      this.failHostObservation(watch.projectId, error);
      return;
    }
    ++this.hostRefresh;
    this.applyHostObservation(watch.projectId, snapshot);
    const revision = this.hostStateRevision;
    void this.finishHostObservation(
      watch.projectId,
      () => current() && revision === this.hostStateRevision,
      true,
    );
  }

  async observeHostChange(force = false, invalidated = false) {
    if (this.deps.supports("project.host_watch")) return;
    const state = this.deps.getState();
    const host = state.hostConnection;
    const canObserve = () => {
      const latest = this.deps.getState();
      return (
        !this.hostAttachment &&
        !latest.sessionAttachingId &&
        document.visibilityState !== "hidden" &&
        latest.connection === "ws"
      );
    };
    if (
      !canObserve() ||
      !host?.projectId ||
      (!host.observeRoute && !force) ||
      host.state === "connecting" ||
      selectedProjectId(state) !== host.projectId
    )
      return;
    const run = this.hostObservation;
    const sameScope = (observation: NonNullable<typeof run>) => {
      const latest = this.deps.getState();
      return (
        observation.projectId === selectedProjectId(latest) &&
        observation.attempt === this.hostAttempt &&
        observation.cycle === this.deps.getLifecycle() &&
        observation.navigation === this.deps.getAttaching() &&
        observation.owner === latest.authSession?.principal?.owner
      );
    };
    if (run && sameScope(run)) {
      if (invalidated) run.dirty = true;
      return;
    }
    const observation = {
      projectId: host.projectId,
      attempt: this.hostAttempt,
      cycle: this.deps.getLifecycle(),
      navigation: this.deps.getAttaching(),
      owner: state.authSession?.principal?.owner,
      dirty: false,
    };
    this.hostObservation = observation;
    try {
      await this.refreshHost(false, false);
      if (
        observation.dirty &&
        this.hostObservation === observation &&
        sameScope(observation) &&
        canObserve()
      ) {
        // At most one follow-up for invalidations received during this read.
        // A later event/compatibility tick owns any subsequent observation.
        await this.refreshHost(false, false);
      }
    } finally {
      if (this.hostObservation === observation)
        this.hostObservation = undefined;
    }
  }

  async refreshHost(reconcile = false, debug = true, restore = true) {
    const state = this.deps.getState();
    const api = this.deps.getApi();
    const host = state.hostConnection;
    const projectId = host?.projectId;
    if (
      !projectId ||
      !state.authSession?.authenticated ||
      host.state === "connecting" ||
      (reconcile &&
        (host.localControl === false || !this.localHostControl(projectId)))
    )
      return;
    const ticket = ++this.hostRefresh;
    let revision = this.hostStateRevision;
    const attempt = this.hostAttempt;
    const cycle = this.deps.getLifecycle();
    const owner = state.authSession?.principal?.owner;
    const selected = selectedProjectId(state);
    const sessionId = state.sessionId;
    const current = () => {
      const latest = this.deps.getState();
      return (
        ticket === this.hostRefresh &&
        revision === this.hostStateRevision &&
        attempt === this.hostAttempt &&
        cycle === this.deps.getLifecycle() &&
        owner === latest.authSession?.principal?.owner &&
        !!latest.authSession?.authenticated &&
        selected === selectedProjectId(latest) &&
        sessionId === latest.sessionId &&
        latest.hostConnection?.projectId === projectId
      );
    };
    try {
      const view = await api.request<NativeHostState>(
        reconcile ? "project.host_reconcile" : "project.host_state",
        {
          project_id: projectId,
          ...(reconcile && host.connectionGeneration
            ? { connection_generation: host.connectionGeneration }
            : {}),
        },
      );
      if (!current()) return;
      const snapshot = projectHostSnapshot(
        view,
        projectId,
        this.deps.getState().projects.find((item) => item.id === projectId),
      );
      this.applyHostObservation(projectId, snapshot);
      revision = this.hostStateRevision;
      await this.finishHostObservation(projectId, current, restore, debug);
      if (!current() || !debug) return;
      try {
        const records = await api.request<{
          connection_generation?: string | null;
          operations: NonNullable<AppState["hostConnection"]>["operations"];
        }>("project.operations", { project_id: projectId, limit: 100 });
        if (
          current() &&
          (records.connection_generation === undefined ||
            records.connection_generation === snapshot.generation)
        )
          this.deps.update({
            hostConnection: {
              ...this.deps.getState().hostConnection!,
              operations: records.operations,
            },
          });
      } catch (error) {
        if (current())
          this.deps.update({
            hostConnection: {
              ...this.deps.getState().hostConnection!,
              debugError: String(error),
            },
          });
      }
    } catch (error) {
      if (current()) this.failHostObservation(projectId, error);
    }
  }

  async connectHost(
    projectId: string,
    requestedEndpoint?: string,
    pairingToken?: string,
    transport?: "relay" | "grpc" | "ssh",
    trigger: HostLifecycleTrigger = "action:connect_host",
    restoreSession = true,
    automatic = false,
    ssh?: import("../../client/host").SshConnectParams,
  ): Promise<any> {
    const state = this.deps.getState();
    const api = this.deps.getApi();
    const project = state.projects.find((p) => p.id === projectId);
    if (!project) throw Error(t("error.host.selectAuthorizedProject"));
    const scope = this.hostScope();
    if (!scope) throw Error(t("error.host.loginRequired"));
    const endpoint = requestedEndpoint?.trim() || hostLocator(scope, project);
    if (!endpoint) {
      this.deps.update({
        hostConnection: { state: "detached", projectId, recoverAddress: true },
      });
      throw Error(t("error.host.addressNotSaved"));
    }
    const carrier = hostCarrier(endpoint);
    if (!carrier)
      throw new CommandError("invalid_request", t("hostDlg.badAddress"));
    if (transport && transport !== carrier)
      throw new CommandError("invalid_request", t("hostDlg.carrierMismatch"));
    const attempt = ++this.hostAttempt;
    const cycle = this.deps.getLifecycle();
    const navigation = this.deps.getAttaching();
    const selected = selectedProjectId(state);
    const directory = project.root || ".";
    const savedLocator = hostLocator(scope, project);
    let verified = false;
    const current = () => {
      const latestState = this.deps.getState();
      const latest = latestState.projects.find((item) => item.id === projectId);
      return (
        attempt === this.hostAttempt &&
        cycle === this.deps.getLifecycle() &&
        (!automatic ||
          verified ||
          (navigation === this.deps.getAttaching() &&
            selected === selectedProjectId(latestState))) &&
        scope === this.hostScope() &&
        !!latestState.authSession?.authenticated &&
        !!latest &&
        (verified ||
          ((latest.root || ".") === directory &&
            hostLocator(scope, latest) === savedLocator))
      );
    };
    const candidate = await prepareHostCandidate(
      scope,
      projectId,
      endpoint,
      directory,
    );
    if (!current() || navigation !== this.deps.getAttaching() ||
        selected !== selectedProjectId(this.deps.getState()) ||
        (!automatic && state.popup !== this.deps.getState().popup)) return;
    const currentState = this.deps.getState();
    if (
      currentState.sessionId &&
      currentState.sessions.find((s) => s.id === currentState.sessionId)
        ?.projectID !== projectId
    ) {
      const popup = currentState.popup;
      this.deps.newChat(false);
      this.deps.update({ popup });
    }
    const connectNavigation = this.deps.getAttaching();
    const connectSelection = selectedProjectId(this.deps.getState());
    const sameNavigation = () =>
      connectNavigation === this.deps.getAttaching() &&
      (automatic || state.popup === this.deps.getState().popup) &&
      connectSelection === selectedProjectId(this.deps.getState());
    const blocked = automatic ? quarantinedHost(candidate) : undefined;
    if (blocked) {
      this.deps.update({
        agents: [],
        hostConnection: {
          state: "suspended",
          projectId,
          endpoint,
          transport: carrier,
          connected: false,
          reason: blocked.code,
          cause: {
            code: blocked.code,
            message: t(`host.reason.${blocked.reason ?? blocked.code}`),
          },
        },
      });
      return;
    }
    this.deps.update({
      agents: [],
      hostConnection: {
        state: "connecting",
        projectId,
        endpoint,
        transport: carrier,
        connected: false,
        restoringSession: !!this.deps.getState().sessionId,
      },
    });
    const attachment = { attempt, projectId };
    this.hostAttachment = attachment;
    let effectiveSsh = ssh;
    if (carrier === "ssh" && !effectiveSsh) {
      const localProfile = await getLocalProfileForProject(projectId).catch(
        () => null,
      );
      let targetHost = "";
      try {
        targetHost = new URL(endpoint).hostname.replace(/^\[|\]$/g, "");
      } catch {
        targetHost = "";
      }
      const matchesEndpoint =
        localProfile &&
        localProfile.host.trim() &&
        (!targetHost ||
          localProfile.host.trim().toLowerCase() === targetHost.toLowerCase());
      if (localProfile && matchesEndpoint) {
        effectiveSsh = {
          host: localProfile.host,
          ...(localProfile.port ? { port: localProfile.port } : {}),
          ...(localProfile.username
            ? { username: localProfile.username }
            : {}),
          ...(localProfile.proxy_jump.length > 0
            ? {
                proxy_jump: localProfile.proxy_jump.map((hop) => ({
                  host: hop.host,
                  ...(hop.port ? { port: hop.port } : {}),
                  ...(hop.username ? { username: hop.username } : {}),
                })),
              }
            : {}),
          ...(localProfile.workspace_root
            ? { workspace_root: localProfile.workspace_root }
            : {}),
          ...(localProfile.remote_state_dir
            ? { remote_state_dir: localProfile.remote_state_dir }
            : {}),
        };
      }
    }
    try {
      let descriptor;
      let relayState = "connecting";
      let reusedRoute = false;
      try {
        descriptor = await api.connectHost(
          projectId,
          endpoint,
          pairingToken?.trim() || undefined,
          (connState, reason, details) => {
            if (!current()) return;
            ++this.hostStateRevision;
            const latestState = this.deps.getState();
            const patch = details?.readiness
              ? hostStatePatch({
                  ...details,
                  connected: details.readiness.connected,
                  ready: details.readiness.ready,
                })
              : {
                  state: connState,
                  connected:
                    connState === "ready" || connState === "reconciling",
                  readiness: undefined,
                  reason: details?.code ?? reason,
                  cause:
                    details?.reconciliation_error ??
                    (details?.message
                      ? {
                          code: details.code ?? reason ?? "connection_failed",
                          message: details.message,
                        }
                      : connState === "ready"
                        ? null
                        : latestState.hostConnection?.cause),
                };
            if (details?.message && !patch.cause) {
              patch.cause = {
                code: details.code ?? reason ?? "connection_failed",
                message: details.message,
              };
              patch.reason = patch.cause.code;
            }
            relayState = patch.state;
            reusedRoute = details?.observed_existing === true;
            const terminalCode = patch.cause?.code;
            if (hostTerminalCode(terminalCode))
              quarantineHost(candidate, terminalCode);
            this.deps.update({
              hostConnection: {
                ...latestState.hostConnection,
                projectId,
                endpoint,
                ...patch,
                connectionGeneration:
                  details?.connection_generation ??
                  details?.readiness?.connection_generation ??
                  latestState.hostConnection?.connectionGeneration,
                catalogReady:
                  patch.state === "ready" &&
                  latestState.hostConnection?.catalogReady,
                effectiveTransport:
                  connState === "ready" || connState === "reconciling"
                    ? (api.currentHostTransport() ?? undefined)
                    : undefined,
                debugError: undefined,
              },
            });
          },
          {
            directory: project.root || ".",
            expectedHostId: project.host_id || undefined,
            expectedWorkspaceId: project.workspace_id || undefined,
            onlyIfUnattached: automatic,
            trigger,
            ssh: effectiveSsh,
          },
        );
        if (!current()) return;
        if (
          (project.host_id && descriptor.host_id !== project.host_id) ||
          (project.workspace_id &&
            descriptor.workspace_id !== project.workspace_id)
        )
          throw new CommandError(
            "binding_mismatch",
            t("error.host.bridgeIdentityMismatch"),
          );
      } catch (error) {
        let failure = error;
        const duplicate = error as {
          code?: string;
          details?: {
            project_id?: string;
            existing_project_id?: string;
            descriptor?: {
              host_id: string;
              workspace_id: string;
              workspace_root: string;
            };
          };
        };
        const existingId = duplicate.details?.existing_project_id;
        if (duplicate.code === "existing_project" && !sameNavigation()) return;
        if (
          duplicate.code === "existing_project" &&
          duplicate.details?.project_id === projectId &&
          existingId && existingId !== projectId && current()
        ) {
          try {
            const projects = await this.deps.call<{ items: NativeProject[] }>(
              "project.list",
              {},
              undefined,
            );
            if (!current() || !sameNavigation()) return;
            const canonical = projects.items.find((p) => p.id === existingId);
            const verifiedDescriptor = duplicate.details?.descriptor;
            if (
              !canonical ||
              canonical.provisional ||
              !verifiedDescriptor?.host_id ||
              !verifiedDescriptor.workspace_id ||
              !verifiedDescriptor.workspace_root ||
              canonical.host_id !== verifiedDescriptor.host_id ||
              canonical.workspace_id !== verifiedDescriptor.workspace_id ||
              canonical.root !== verifiedDescriptor.workspace_root
            )
              throw new CommandError(
                "binding_mismatch",
                t("error.host.projectBindingMismatch"),
              );
            this.deps.update({
              projects: projects.items,
              hostConnection: { state: "detached", projectId: existingId, localControl: false },
              knownProjects: projects.items.map((p) => ({
                ...p,
                path: p.root,
              })),
            });
            this.selectProjectDraft(canonical, "remote", true);
            // A conflict selects an existing Project, never a new connection intent.
            const selectedExisting = () =>
              attempt === this.hostAttempt && cycle === this.deps.getLifecycle() &&
              connectNavigation === this.deps.getAttaching() &&
              scope === this.hostScope() &&
              this.deps.getState().hostConnection?.projectId === existingId &&
              selectedProjectId(this.deps.getState()) === existingId;
            if (state.draftWorkspace.projectId !== existingId)
              await this.deps.refreshDraftDefaults();
            if (!selectedExisting()) return;
            await this.refreshHost(false, false, false);
            return selectedExisting() ? { existingProjectId: existingId } : undefined;
          } catch (verificationError) {
            if (!sameNavigation()) return;
            failure = verificationError;
          }
        }
        if (current()) {
          if (failure instanceof CommandError && hostTerminalCode(failure.code))
            quarantineHost(candidate, failure.code, failure.details?.reason);
          // Api owns generation-scoped relay cleanup. Observation failures must
          // not disconnect a healthy server-owned gRPC route.
          if (current())
            this.deps.update({
              hostConnection: {
                ...this.deps.getState().hostConnection,
                state: "suspended",
                connected: false,
                cause: {
                  code:
                    (failure as { code?: string }).code ?? "connection_failed",
                  message:
                    failure instanceof Error
                      ? failure.message
                      : String(failure),
                },
                reason:
                  (failure as { code?: string }).code ?? "connection_failed",
                recoverAddress:
                  !!requestedEndpoint ||
                  [
                    "disconnected",
                    "connection_failed",
                    "connection_timeout",
                    "timed_out",
                    "outcome_unknown",
                  ].includes(duplicate.code ?? "connection_failed"),
              },
            });
        }
        throw failure;
      }
      if (!descriptor || !current()) return;
      verified = true;
      if (!hostTerminalCode(this.deps.getState().hostConnection?.cause?.code))
        clearHostQuarantine(candidate);
      rememberHost(scope, descriptor.host_id, projectId, endpoint);
      const ready = relayState === "ready";
      const effective = api.currentHostTransport();
      const latestBeforeUpdate = this.deps.getState();
      const generation = latestBeforeUpdate.hostConnection?.connectionGeneration;
      const carrierMode =
        effective === "relay"
          ? "browser_relay_active"
          : effective === "ssh"
            ? "server_direct_ssh"
            : effective === "grpc"
              ? "server_direct_grpc"
              : effective === "outbound"
                ? "server_direct_outbound"
                : undefined;
      const draftProjectChanged =
        latestBeforeUpdate.draftWorkspace.projectId !== projectId;
      this.deps.update({
        draftWorkspace: {
          kind: "remote",
          projectId,
          path: descriptor.workspace_root,
          label: project.name,
        },
        hostConnection: {
          ...latestBeforeUpdate.hostConnection,
          state: ready
            ? "ready"
            : relayState === "reconciling"
              ? "reconciling"
              : "unready",
          connected: true,
          projectId,
          endpoint,
          effectiveTransport: effective ?? undefined,
          carrierMode: generation ? carrierMode : undefined,
          observeRoute: !!generation,
          localControl: !reusedRoute || api.ownsHostGeneration(projectId, generation),
          workspace: descriptor.workspace_root,
          recoverAddress: false,
        },
        projects: latestBeforeUpdate.projects.map((p) =>
          p.id === projectId
            ? {
                ...p,
                host_id: descriptor.host_id,
                workspace_id: descriptor.workspace_id,
                root: descriptor.workspace_root,
                provisional: false,
                host_connected: true,
                status: "online",
              }
            : p,
        ),
        knownProjects: latestBeforeUpdate.knownProjects.map((p) =>
          p.id === projectId
            ? {
                ...p,
                path: descriptor.workspace_root,
                provisional: false,
                host_connected: true,
                status: "online",
              }
            : p,
        ),
      });
      // A newly connected Project has its own inherited Agent/model scope.
      // Resolve it before catalog readiness enables first send; explicit draft
      // choices remain authoritative in refreshDraftDefaults.
      if (draftProjectChanged) {
        await this.deps.refreshDraftDefaults();
        if (!current()) return descriptor;
      }
      if (ready) {
        this.deps.update({
          hostConnection: {
            ...this.deps.getState().hostConnection,
            state: "ready",
            reason: "loading_catalog",
          },
        });
        await this.loadHostCatalog(projectId);
        if (
          !current() ||
          !this.hostReadyFor(projectId) ||
          !this.deps.getState().hostConnection?.catalogReady
        )
          return descriptor;
        this.deps.update({
          hostConnection: {
            ...this.deps.getState().hostConnection,
            state: "ready",
            reason: undefined,
          },
        });
        if (
          restoreSession &&
          !(await this.restoreHostSession(projectId, current))
        )
          return;
      }
      if (
        restoreSession &&
        ready &&
        current() &&
        this.deps.getState().hostConnection?.projectId === projectId
      )
        this.deps.update({
          hostConnection: {
            ...this.deps.getState().hostConnection!,
            restoringSession: false,
          },
        });
      return descriptor;
    } finally {
      if (this.hostAttachment === attachment) {
        this.hostAttachment = null;
        this.flushProjectHostWatch();
      }
    }
  }

  // Concurrent openers of the same Session (attachment activation and Host
  // restoration) share one in-flight PUT /runtime instead of racing into
  // 400 agent_init_pending.
  private hostSessionOpens = new Map<string, Promise<NativeSnapshot | null>>();

  async openHostSession(
    projectId: string | null,
    sessionId: string,
    current: () => boolean,
  ): Promise<NativeSnapshot | null> {
    const key = JSON.stringify([projectId, sessionId]);
    const pending = this.hostSessionOpens.get(key);
    if (pending) return pending;
    const opening = this.openHostSessionOnce(projectId, sessionId, current).finally(
      () => {
        if (this.hostSessionOpens.get(key) === opening)
          this.hostSessionOpens.delete(key);
      },
    );
    this.hostSessionOpens.set(key, opening);
    return opening;
  }

  private async openHostSessionOnce(
    projectId: string | null,
    sessionId: string,
    current: () => boolean,
  ): Promise<NativeSnapshot | null> {
    // A lost Guest needs a user-owned attempt, not another automatic open.
    const selected = this.deps.getState();
    if (selected.sessionId === sessionId && selected.agentInitRetryRequired)
      return null;
    try {
      return projectId
        ? await this.requestHostSession(projectId, sessionId, current)
        : await this.deps.call<NativeSnapshot>("session.open", {}, sessionId);
    } catch (error) {
      if (!(error instanceof CommandError)) throw error;
      const target = error.details?.guest_rebuild_session_id;
      const rebuild = target !== undefined ? target === sessionId :
        error.code === "agent_init_failed" && error.details?.reason === "guest_rebuild_required" &&
        error.details.retry_required === true;
      if (!rebuild) throw error;
      if (!current() || this.deps.getState().sessionId !== sessionId) return null;
      // HTTP can win the race with session.meta. Read the selected revision
      // without opening the runtime or manufacturing a local retry flag.
      if (!this.deps.getState().agentInitRetryRequired)
        await this.deps.attach(sessionId, true, true);
      if (!current() || this.deps.getState().sessionId !== sessionId) return null;
      const host = this.deps.getState().hostConnection;
      if (projectId && host?.projectId === projectId && this.deps.getState().agentInitRetryRequired)
        this.deps.update({ hostConnection: { ...host, restoringSession: false } });
      throw error;
    }
  }

  private async requestHostSession(
    projectId: string,
    sessionId: string,
    current: () => boolean,
  ): Promise<NativeSnapshot | null> {
    const api = this.deps.getApi();
    try {
      return await api.request<NativeSnapshot>("session.open", {}, sessionId);
    } catch (error) {
      if (!(error instanceof CommandError) || error.code !== "host_detached")
        throw error;
      // Replaced routes may leave one pending suspension. Only fresh readiness
      // authorizes one activation retry; this never retries a user mutation.
      if (!current()) return null;
      const route = await api.request<NativeHostState>(
        "project.host_state",
        { project_id: projectId },
        undefined,
      );
      if (!current()) return null;
      const state = this.deps.getState();
      const snapshot = projectHostSnapshot(
        route,
        projectId,
        state.projects.find((item) => item.id === projectId),
      );
      const known = state.hostConnection?.connectionGeneration;
      if (
        snapshot.state !== "ready" ||
        (known && snapshot.generation !== known)
      ) {
        this.applyHostObservation(projectId, snapshot);
        throw error;
      }
      if (state.sessionId === sessionId && state.agentInitRetryRequired)
        return null;
      return await this.deps.call<NativeSnapshot>("session.open", {}, sessionId);
    }
  }

  async restoreHostSession(
    projectId: string,
    current: () => boolean,
  ): Promise<boolean> {
    const state = this.deps.getState();
    const sessionId = state.sessionId;
    const navigation = this.deps.getAttaching();
    const selected = () =>
      current() &&
      this.deps.getState().sessionId === sessionId &&
      this.deps.getAttaching() === navigation;
    if (
      !sessionId ||
      this.deps.observingCreation(sessionId) ||
      state.sessions.find((s) => s.id === sessionId)?.projectID !== projectId
    )
      return current();
    try {
      const opened = await this.openHostSession(projectId, sessionId, selected);
      if (!selected()) return false;
      if (!opened) return this.deps.getState().agentInitRetryRequired === true;
      await this.deps.attach(sessionId, true, false, false, false);
      return current() && this.deps.getState().sessionId === sessionId;
    } catch (error) {
      if (
        selected() &&
        error instanceof CommandError &&
        (error.code === "workspace_conflict" ||
          (this.deps.getState().agentInitRetryRequired &&
            this.deps.getState().hostConnection?.restoringSession === false))
      ) {
        // The pinned Host is live; only Session admission is refused. Preserve
        // its existing inspect/reconcile workflow and observable history.
        this.deps.toast(error.message);
        return true;
      }
      if (selected()) {
        this.deps.update({
          hostConnection: {
            ...this.deps.getState().hostConnection!,
            restoringSession: true,
            reason: (error as { code?: string }).code ?? "connection_failed",
            cause: {
              code: (error as { code?: string }).code ?? "connection_failed",
              message: error instanceof Error ? error.message : String(error),
            },
          },
        });
        this.deps.toast(
          error instanceof Error ? error.message : String(error),
        );
      }
      return false;
    }
  }
}
