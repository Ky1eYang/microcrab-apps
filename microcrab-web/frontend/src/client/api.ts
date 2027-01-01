import { transportFetch, openTransportWebSocket } from "./transport";
import { validateExecutionHistory } from "./execution-history";
import { parseStateInspection } from "./state-inspection";
import {
  decodeNativeStateInspection,
  type NativeStateInspection,
} from "./native-state-inspection";
import {
  normalizeSettingsSnapshot,
  validateReferences,
  validatePublicProvider,
} from "./settings";
import {
  diagnosticMessage,
  reportDiagnostic,
  silenceDiagnostic,
} from "./diagnostics";
import { BrowserConversations, BrowserHostTransport } from "./browser-host";
import { encodeCommand, MAX_FRAME_BYTES as MAX_FRAME } from "./socket/codec";
import {
  advertisedFrameBytes,
  ApplicationFrameReader,
  ApplicationFrameWriter,
  fitsFrame,
} from "./socket/application-frames";
import type { HostDescriptor, HostConnectionState } from "./host";
import type { BrowserAuthSession } from "./auth";
import {
  isUnavailableSessionChange,
  validateSessionList,
} from "./session-availability";
import {
  validateCurrentPermissionResponse,
  validatePolicySnapshot,
  type CurrentPermissionList,
  type CurrentPermissionResponse,
} from "./permissions";
import type { NativeHostState, NativeHostStateDetails, NativeOwnerEvent } from "./types";
import type {
  CreateTeamworkRequest,
  ReplaceTeamworkMembersRequest,
  TeamworkView,
  UpdateTeamworkRequest,
} from "./teamworks";
import { traceEvent } from "./trace";
export { CommandError } from "./errors";
import { CommandError } from "./errors";
import { TransportDiagnosticStreak } from "./transport-diagnostics";
import { t } from "../i18n";
import type { ChildTurnOperation, ChildTurnRequest, ChildTurnScope } from "./child-turns";
import { boundedCitationBlob, type CitationRequest } from "./citations";
import type { SpeakerKey, SpeakerOperationReceipt, SpeakerOperationResponse, SpeakerScope, SpeakerSnapshot, SpeakerUpdate } from "./external-speakers";
import type { QuestionImageRequest } from "./question-images";
import {
  commandTimeout,
  defaultApiBase,
  HTTP_QUERIES,
  isCrossOriginApiBase,
  logoutRedirect,
  MAX_PENDING,
  MUTATIONS,
  normalizeBaseUrl,
  readConfiguredApiBase,
  resolveApiBase,
  saveConfiguredApiBase,
  SESSION_METHODS,
  SESSION_MUTATIONS,
  SESSION_QUERIES,
  type Handlers,
  type HostLifecycleTrigger,
  type HttpCall,
  type Pending,
  type SessionTransport,
} from "./api/routes";
import { HostTransportController } from "./api/host-transport";
import { UserResourceClient } from "./api/user-resources";
import { getOrCreateCallerVaultKeyHex } from "./vault-key";
import { clearAllSessionVaults } from "./session-vault";

export {
  defaultApiBase,
  isCrossOriginApiBase,
  normalizeBaseUrl,
  readConfiguredApiBase,
  resolveApiBase,
  saveConfiguredApiBase,
  logoutRedirect,
  type HostLifecycleTrigger,
  type SessionTransport,
};

/** Unauthenticated liveness probe for standalone /login and pre-connect validation. */
export async function probeBackendHealth(
  rawBase: string,
  externalSignal?: AbortSignal,
): Promise<{ base: string; ok: boolean; status: number }> {
  const base = normalizeBaseUrl(rawBase);
  const controller = new AbortController();
  const abortFromCaller = () => controller.abort(externalSignal?.reason);
  if (externalSignal?.aborted) abortFromCaller();
  else externalSignal?.addEventListener("abort", abortFromCaller, { once: true });
  const timer = setTimeout(
    () =>
      controller.abort(new DOMException("Request timed out", "TimeoutError")),
    5000,
  );
  try {
    const response = await transportFetch(new URL("api/health", base).toString(), {
      method: "GET",
      credentials: "include",
      cache: "no-store",
      headers: { Accept: "application/json" },
      signal: controller.signal,
    });
    if (!response.ok) throw Error(`Health check failed (${response.status})`);
    const contentType = response.headers.get("content-type")?.toLowerCase() ?? "";
    if (!contentType.includes("application/json"))
      throw Error("Endpoint is not a MicroCrab API server");
    const payload = (await response.json().catch(() => null)) as
      | { status?: unknown }
      | null;
    if (
      !payload ||
      typeof payload !== "object" ||
      Array.isArray(payload) ||
      payload.status !== "ok"
    )
      throw Error("Endpoint is not a MicroCrab API server");
    return { base, ok: true, status: response.status };
  } finally {
    clearTimeout(timer);
    externalSignal?.removeEventListener("abort", abortFromCaller);
  }
}

/** Command retry is owned by the caller. Socket reconnect only restores observation. */
export class ApiClient {
  readonly base: string;
  private socket: WebSocket | null = null;
  private writer: ApplicationFrameWriter | null = null;
  private reader: ApplicationFrameReader | null = null;
  private socketDiagnostics = new TransportDiagnosticStreak("global_socket");
  private authenticatedOwnerId: string | null = null;
  readonly tabId = crypto.randomUUID();

  private readonly httpCall: HttpCall = (
    url,
    method,
    body,
    timeout,
    contentType,
    requestId,
    trigger,
    signal,
    binary,
    executorLease,
    sensitive,
    readOnlyRequest,
    decodeSuccess,
    acceptHeader,
  ) =>
    this.http(
      url,
      method,
      body,
      timeout,
      contentType,
      requestId,
      trigger,
      signal,
      binary,
      executorLease,
      sensitive,
      readOnlyRequest,
      decodeSuccess,
      acceptHeader,
    );

  private readonly host = new HostTransportController({
    url: (path) => this.url(path),
    http: this.httpCall,
    command: (method, params) => this.command(method, params),
    getSocket: () => this.socket,
  });

  private readonly userResources = new UserResourceClient({
    tabId: this.tabId,
    url: (path) => this.url(path),
    pendingCount: () => this.httpPending.size + this.pending.size,
    http: this.httpCall,
  });

  stopProjectHostWatch() {
    this.host.stopProjectHostWatch();
  }

  watchProjectHost(
    projectId: string,
    update: (summary: NativeHostState | undefined) => void,
  ) {
    this.host.watchProjectHost(projectId, update);
  }

  currentHostProject() {
    return this.host.currentHostProject();
  }

  currentHostTransport() {
    return this.host.currentHostTransport();
  }

  ownsHostGeneration(
    projectId: string,
    generation: string | null | undefined,
  ) {
    return this.host.ownsHostGeneration(projectId, generation);
  }

  hasOpenRelayFor(projectId: string, generation?: string | null) {
    return this.host.hasOpenRelayFor(projectId, generation);
  }

  /** Releasing browser observation must never revoke a server-owned gRPC route. */
  releaseHostObservation(trigger: HostLifecycleTrigger) {
    return this.host.releaseHostObservation(trigger);
  }

  private browserEgress = new BrowserHostTransport(() => this.socket, (socket, text) =>
    socket === this.socket && this.writer
      ? this.writer.send(text)
      : Promise.reject(Error("Browser Host route lost")),
  );
  private browserHosts = new BrowserConversations(this, (frame) =>
    this.browserEgress.send(frame),
  );
  async disconnectBrowserConversation(conversationId: string) {
    return this.browserHosts.disconnect(conversationId);
  }
  async invalidateBrowserPython() {
    return this.browserHosts.invalidateAllPython();
  }
  async connectBrowserConversation(
    conversationId: string,
    owner: string,
    flavor: import("./types").BrowserHostFlavor,
    forceTakeover = false,
    reconnect = false,
  ) {
    return this.browserHosts.connect(
      conversationId,
      owner,
      flavor,
      forceTakeover,
      reconnect,
    );
  }

  /** The selected Session's socket, installed by the store after each commit.
   * Session methods go there and nowhere else; the global socket carries
   * owner-list notifications, conversation attachment and Host forwarding. */
  private sessionTransport: (() => SessionTransport | null) | null = null;
  setSessionTransport(provider: () => SessionTransport | null) {
    this.sessionTransport = provider;
  }

  connectHost(
    projectId: string,
    bridgeUrl: string,
    pairingToken: string | undefined,
    onState: (
      state: HostConnectionState,
      reason?: string,
      details?: NativeHostStateDetails,
    ) => void,
    options: {
      directory?: string;
      expectedHostId?: string;
      expectedWorkspaceId?: string;
      onlyIfUnattached?: boolean;
      trigger?: HostLifecycleTrigger;
      ssh?: import("./host").SshConnectParams;
    } = {},
  ): Promise<HostDescriptor> {
    return this.host.connectHost(
      projectId,
      bridgeUrl,
      pairingToken,
      onState,
      options,
    );
  }

  sshConfigHosts(): Promise<import("./host").SshConfigCatalog> {
    return this.host.sshConfigHosts();
  }

  sshEnsureKeypair(): Promise<import("./host").SshManagedKeypair> {
    return this.host.sshEnsureKeypair();
  }

  sshRemoveKnownHost(host: string, port = 22): Promise<{ removed: boolean }> {
    return this.host.sshRemoveKnownHost(host, port);
  }

  sshSaveVaultProfile(
    profile: import("./host").SshSaveVaultProfileRequest,
  ): Promise<{
    profile: import("./host").SshOwnerProfile;
    key?: import("./host").SshOwnerKeyMeta | null;
  }> {
    return this.host.sshSaveVaultProfile(profile);
  }

  sshDeleteVaultProfile(id: string): Promise<{ removed: boolean }> {
    return this.host.sshDeleteVaultProfile(id);
  }

  sshDeleteVaultKey(id: string): Promise<{ removed: boolean }> {
    return this.host.sshDeleteVaultKey(id);
  }

  disconnectHost(
    revoke = false,
    options: {
      backendDetached?: boolean;
      trigger?: HostLifecycleTrigger;
      relayOnly?: boolean;
    } = {},
  ) {
    return this.host.disconnectHost(revoke, options);
  }
  private pending = new Map<string, Pending>();
  private streamScope = new AbortController();
  private httpPending = new Set<AbortController>();
  private retry: ReturnType<typeof setTimeout> | undefined;
  private failures = 0;
  // Default matches the announced server bound (one WebSocket frame); the server
  // announcement replaces it once capabilities arrive.
  private commandBytes = 1024 * 1024;
  private advertisedApplicationFrameBytes: number | undefined;
  get applicationFrameBytes() {
    return this.advertisedApplicationFrameBytes;
  }
  configureLimits(limits: Record<string, number>) {
    this.advertisedApplicationFrameBytes = advertisedFrameBytes(limits.max_frame_bytes);
    if (Number.isSafeInteger(limits.command_bytes) && limits.command_bytes > 0)
      this.commandBytes = Math.min(MAX_FRAME, limits.command_bytes);
  }
  private stopped = true;
  private handlers: Handlers = {};
  constructor(base = resolveApiBase()) {
    this.base = normalizeBaseUrl(base);
  }
  url(path: string) {
    return new URL(path.replace(/^\//, ""), this.base).toString();
  }
  async browserSession(): Promise<BrowserAuthSession> {
    const controller = new AbortController();
    let timedOut = false;
    const timer = setTimeout(() => {
      timedOut = true;
      controller.abort(new DOMException("Request timed out", "TimeoutError"));
    }, 8000);
    this.httpPending.add(controller);
    let status: number | undefined;
    try {
      const response = await transportFetch(this.url("api/auth/session"), {
        credentials: "include",
        headers: { "x-client-tab-id": this.tabId },
        signal: controller.signal,
      });
      status = response.status;
      if (response.status === 401) {
        this.setAuthenticatedOwner(null);
        const body = await response.json().catch(() => null);
        return {
          authenticated: false,
          ...(body && typeof body === "object" && body.dev_oidc === true
            ? { dev_oidc: true }
            : {}),
        };
      }
      if (!response.ok)
        throw Error(`Authentication unavailable (${response.status})`);
      const session = (await response.json()) as BrowserAuthSession;
      const nextOwner =
        session.authenticated && typeof session.principal?.owner === "string"
          ? session.principal.owner
          : null;
      this.setAuthenticatedOwner(nextOwner);
      return session;
    } catch (error) {
      if (!controller.signal.aborted || timedOut)
        reportDiagnostic("auth", "session", error, status);
      throw error;
    } finally {
      this.httpPending.delete(controller);
      clearTimeout(timer);
    }
  }
  clearHostCredentials() {
    try {
      for (const key of Object.keys(sessionStorage)) {
        if (key.startsWith("microcrab.host-relay.v2:")) {
          try {
            // The scoped prefix is a JSON tuple followed by the underlying relay key.
            const end = key.indexOf("]:microcrab.host-relay.");
            const scope = JSON.parse(
              key.slice("microcrab.host-relay.v2:".length, end + 1),
            );
            if (scope[0] === this.base) sessionStorage.removeItem(key);
          } catch {
            /* Invalid foreign storage never authorizes a credential. */
          }
        }
      }
      const prefix = "microcrab.host-relay.v2:";
      for (const key of Object.keys(sessionStorage).filter((key) =>
        key.startsWith(prefix),
      )) {
        try {
          const endpoints = JSON.parse(key.slice(prefix.length));
          if (
            new URL(endpoints[0]).origin ===
            new URL(this.base).origin.replace(/^http/, "ws")
          )
            sessionStorage.removeItem(key);
        } catch {}
      }
    } catch {}
  }
  private setAuthenticatedOwner(nextOwner: string | null): void {
    if (
      !nextOwner ||
      (this.authenticatedOwnerId && this.authenticatedOwnerId !== nextOwner)
    ) {
      clearAllSessionVaults();
    }
    this.authenticatedOwnerId = nextOwner;
  }
  /** Returns the IdP end-session URL to visit, when the server provides one. */
  async logout(): Promise<string | undefined> {
    this.setAuthenticatedOwner(null);
    this.clearHostCredentials();
    let status: number | undefined;
    try {
      const response = await transportFetch(this.url("api/auth/logout"), {
        method: "POST",
        credentials: "include",
        headers: {
          "x-client-tab-id": this.tabId,
          "x-client-trigger": "action:logout",
        },
        signal: AbortSignal.any([this.streamScope.signal, AbortSignal.timeout(8000)]),
      });
      status = response.status;
      if (!response.ok) throw Error(`Sign out failed (${response.status})`);
      // 204: local-only logout. 200 + {redirect}: RP-Initiated Logout at the IdP.
      if (response.status !== 200) return undefined;
      const body = (await response.json().catch(() => null)) as {
        redirect?: unknown;
      } | null;
      return logoutRedirect(body?.redirect);
    } catch (error) {
      reportDiagnostic("auth", "logout", error, status);
      throw error;
    }
  }
  async health() {
    return this.http(this.url("api/v1/health"), "GET", undefined, 5000);
  }
  connect(handlers: Handlers) {
    this.stop();
    this.stopped = false;
    this.handlers = handlers;
    this.open();
  }
  private open() {
    if (this.stopped) return;
    const url = new URL(this.url("api/v1/ws"));
    url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
    const socket = openTransportWebSocket(url);
    socket.binaryType = "arraybuffer";
    const reader = new ApplicationFrameReader(true);
    const writer = new ApplicationFrameWriter(socket);
    this.socket = socket;
    this.writer = writer;
    this.reader = reader;
    let diagnosticReported = false;
    let established = false;
    const opening = setTimeout(() => socket.close(), 10000);
    socket.onopen = () => {
      established = true;
      this.socketDiagnostics.connected();
      clearTimeout(opening);
      this.failures = 0;
      this.handlers.open?.();
    };
    socket.onmessage = ({ data }) => {
      if (socket !== this.socket) return;
      if (data instanceof ArrayBuffer) {
        this.host.forwardRelayBytes(data);
        return;
      }
      const decoded = reader.push(data, this.applicationFrameBytes);
      if (decoded.kind === "part") return;
      if (decoded.kind === "error") {
        diagnosticReported = true;
        reportDiagnostic("global_socket", "decode", {
          code: "invalid_result",
          message: "Invalid global WebSocket frame",
          details: { close_code: decoded.closeCode, reason: decoded.reason },
        });
        socket.close(decoded.closeCode);
        return;
      }
      const frame = decoded.frame;
      if (frame.lane === "conversation_host") {
        if (
          typeof frame.conversation_id !== "string" ||
          typeof frame.connection_generation !== "string" ||
          !Object.hasOwn(frame, "frame")
        ) {
          socket.close(4002);
          return;
        }
        this.browserHosts.receive({
          conversation_id: frame.conversation_id,
          connection_generation: frame.connection_generation,
          frame: frame.frame,
        });
        return;
      }
      if (frame.v === 1 && frame.type === "project_host_event") {
        this.host.handleProjectHostEvent(frame);
        return;
      }
      if (
        frame.v === 1 &&
        frame.type === "event" &&
        typeof frame.subscription_id === "string" &&
        typeof frame.generation === "string" &&
        Number.isSafeInteger(frame.sequence) &&
        typeof frame.session_id === "string" &&
        [
          "sessions.changed",
          "session.cleanup_failed",
          "resync_required",
        ].includes(frame.event)
      ) {
        if (
          frame.event === "sessions.changed" &&
          frame.data?.op === "unavailable" &&
          !isUnavailableSessionChange(frame.data)
        ) {
          this.handlers.error?.(
            Error(
              "sessions.changed.unavailable: expected session_id and a concrete configuration error",
            ),
          );
          socket.close(4002);
          return;
        }
        this.handlers.event?.(frame as NativeOwnerEvent);
        return;
      }
      if (frame.v !== 1 || frame.type !== "result") {
        socket.close(4002);
        return;
      }
      const pending = this.pending.get(frame.request_id);
      if (!pending) return;
      this.pending.delete(frame.request_id);
      pending.cancelDeadline?.();
      if (frame.ok === true) pending.resolve(frame.data);
      else
        pending.reject(
          new CommandError(
            frame.error?.code ?? "invalid_result",
            frame.error?.message ?? "Command failed",
            frame.error?.retryable === true,
            frame.error?.code === "outcome_unknown",
            frame.error?.details,
          ),
        );
      if (frame.ok !== true && frame.error?.code === "unauthenticated")
        this.handlers.authRequired?.();
    };
    socket.onerror = () => {
      if (socket !== this.socket || this.stopped) return;
      this.handlers.error?.(
        Error("WebSocket unavailable; sign in again if your session expired"),
      );
    };
    socket.onclose = (event) => {
      clearTimeout(opening);
      reader.reset();
      writer.stop();
      if (socket !== this.socket) return;
      if (!this.stopped && !diagnosticReported)
        this.socketDiagnostics.failure("close", {
          code: "disconnected",
          message: "Global WebSocket closed unexpectedly",
          details: {
            close_code: event.code,
            cause: event.reason,
            phase: established ? "established" : "opening",
            reason:
              event.code === 1006
                ? "abnormal_closure_no_close_frame"
                : "close_frame",
            attempt: this.failures,
            buffered_bytes: socket.bufferedAmount,
          },
        });
      this.socket = null;
      this.writer = null;
      this.reader = null;
      this.host.handleSocketClosed();
      void this.browserHosts.close();
      this.rejectPending();
      this.handlers.close?.();
      if (!this.stopped)
        this.retry = setTimeout(
          () => this.open(),
          Math.min(1000 * 2 ** this.failures++, 10000),
        );
    };
  }
  /** Only this allowlist moves to HTTP. Host route commands always use command(). */
  request<T = unknown>(
    method: string,
    params: Record<string, unknown> = {},
    sessionId?: string,
    timeout = commandTimeout(method),
    interactionId?: string,
    signal?: AbortSignal,
  ): Promise<T> {
    const requestId = crypto.randomUUID();
    return this.observe(
      method,
      sessionId,
      requestId,
      () =>
        this.requestNative<T>(
          method,
          params,
          sessionId,
          timeout,
          requestId,
          signal,
        ),
      interactionId,
    );
  }
  private readonly currentPermissionReads = new Map<
    string,
    { promise: Promise<CurrentPermissionList>; controller: AbortController; consumers: number }
  >();

  /** Share only in-flight reads for the exact owner/Session and invalidation scope. */
  readCurrentPermissions(
    owner: string,
    sessionId: string,
    scope: string,
    signal: AbortSignal,
  ): Promise<CurrentPermissionList> {
    if (signal.aborted) return Promise.reject(signal.reason);
    const key = JSON.stringify([owner, sessionId, scope]);
    let flight = this.currentPermissionReads.get(key);
    if (!flight) {
      const controller = new AbortController();
      const promise = this.request<CurrentPermissionResponse>(
        "permission.get", { view: "current" }, sessionId, 8000, undefined, controller.signal,
      ).then(({ current }) => current);
      flight = { promise, controller, consumers: 0 };
      this.currentPermissionReads.set(key, flight);
      const completed = flight;
      const clear = () => {
        if (this.currentPermissionReads.get(key) === completed)
          this.currentPermissionReads.delete(key);
      };
      void promise.then(clear, clear);
    }
    const pending = flight;
    pending.consumers++;
    return new Promise((resolve, reject) => {
      let done = false;
      const finish = () => {
        if (done) return false;
        done = true;
        signal.removeEventListener("abort", abort);
        pending.consumers--;
        return true;
      };
      const abort = () => {
        if (!finish()) return;
        if (pending.consumers === 0 && this.currentPermissionReads.get(key) === pending) {
          this.currentPermissionReads.delete(key);
          pending.controller.abort();
        }
        reject(signal.reason);
      };
      signal.addEventListener("abort", abort, { once: true });
      void pending.promise.then(
        (value) => { if (finish()) resolve(value); },
        (error) => { if (finish()) reject(error); },
      );
    });
  }

  /** Native State retains authorized value lexemes; plugin reads keep the JSON path. */
  readNativeStateInspection(
    sessionId: string,
    signal: AbortSignal,
    isCurrent: () => boolean,
  ): Promise<NativeStateInspection> {
    const method = "state.inspection";
    const requestId = crypto.randomUUID();
    return this.observe(method, sessionId, requestId, () => {
      if (signal.aborted) return Promise.reject(signal.reason);
      if (!sessionId)
        return Promise.reject(new CommandError("invalid_request", "Session is required"));
      if (this.httpPending.size + this.pending.size >= MAX_PENDING)
        return Promise.reject(new CommandError("limit_exceeded", "Too many pending requests", true));
      return this.http<NativeStateInspection>(
        this.url(`api/v1/sessions/${encodeURIComponent(sessionId)}${SESSION_QUERIES[method]}`),
        "GET",
        undefined,
        commandTimeout(method),
        "application/json",
        requestId,
        undefined,
        signal,
        false,
        undefined,
        false,
        false,
        (text, requestSignal) => decodeNativeStateInspection(text, requestSignal, isCurrent),
      );
    });
  }
  private requestNative<T = unknown>(
    method: string,
    params: Record<string, unknown>,
    sessionId: string | undefined,
    timeout: number,
    requestId: string,
    signal?: AbortSignal,
  ): Promise<T> {
    if (signal?.aborted) return Promise.reject(signal.reason);
    let verb = "GET";
    let path: string | undefined;
    let query = params;
    if (Object.hasOwn(HTTP_QUERIES, method)) path = HTTP_QUERIES[method];
    else if (method === "settings.set") {
      path = "settings";
      verb = "PUT";
    } else if (
      [
        "project.settings.get",
        "project.settings.set",
        "project.references.get",
        "project.references.set",
      ].includes(method)
    ) {
      if (typeof params.project_id !== "string" || !params.project_id)
        return Promise.reject(
          new CommandError("invalid_request", "Project is required"),
        );
      path = `projects/${encodeURIComponent(params.project_id)}/${method.includes("references") ? "references" : "settings"}`;
      verb = method.endsWith(".set") ? "PUT" : "GET";
      params = Object.fromEntries(
        Object.entries(params).filter(([key]) => key !== "project_id"),
      );
      query = {};
    } else if (
      [
        "provider.get",
        "provider.set",
        "provider.delete",
        "provider.discover",
      ].includes(method)
    ) {
      if (typeof params.provider_id !== "string" || !params.provider_id)
        return Promise.reject(
          new CommandError("invalid_request", "Provider is required"),
        );
      path = `providers/${encodeURIComponent(params.provider_id)}${method === "provider.discover" ? "/discover" : ""}`;
      verb =
        method === "provider.set"
          ? "PUT"
          : method === "provider.delete"
            ? "DELETE"
            : method === "provider.discover"
              ? "POST"
              : "GET";
      params = Object.fromEntries(
        Object.entries(params).filter(([key]) => key !== "provider_id"),
      );
      query = {};
    } else if (method === "model.metadata.refresh") {
      path = "models/metadata/refresh";
      verb = "POST";
    } else if (
      [
        "project.host_state",
        "project.operations",
        "project.host_reconcile",
      ].includes(method)
    ) {
      if (typeof params.project_id !== "string" || !params.project_id)
        return Promise.reject(
          new CommandError("invalid_request", "Project is required"),
        );
      const suffix =
        method === "project.host_state"
          ? "host-state"
          : method === "project.operations"
            ? "operations"
            : "host-reconcile";
      path = `projects/${encodeURIComponent(params.project_id)}/${suffix}`;
      query = method === "project.operations" ? { limit: 100 } : {};
      if (method === "project.host_reconcile") {
        verb = "POST";
        params = { connection_generation: params.connection_generation };
      }
    } else if (method === "agent.catalog") {
      if (
        typeof params.conversation_id === "string" &&
        params.conversation_id
      ) {
        path = `conversations/${encodeURIComponent(params.conversation_id)}/agents`;
      } else if (typeof params.project_id === "string" && params.project_id) {
        path = `projects/${encodeURIComponent(params.project_id)}/agents`;
      } else
        return Promise.reject(
          new CommandError("invalid_request", "Host scope is required"),
        );
      query = {};
    } else if (method === "project.create") {
      path = "projects";
      verb = "POST";
    } else if (method === "project.delete_provisional") {
      path = `projects/${encodeURIComponent(String(params.project_id))}/provisional`;
      verb = "DELETE";
      params = {};
    } else if (method === "project.delete" || method === "project.rename") {
      if (typeof params.project_id !== "string" || !params.project_id)
        return Promise.reject(
          new CommandError("invalid_request", "Project is required"),
        );
      path = `projects/${encodeURIComponent(params.project_id)}`;
      verb = method === "project.delete" ? "DELETE" : "PATCH";
    } else if (method === "session.create") {
      path = "sessions";
      verb = "POST";
    } else if (method === "session.create.operation") {
      if (typeof params.operation_id !== "string" || !params.operation_id)
        return Promise.reject(
          new CommandError("invalid_request", "Operation ID is required"),
        );
      path = `sessions/operations/${encodeURIComponent(params.operation_id)}`;
      query = {};
    } else if (method === "session.child") {
      if (!sessionId || typeof params.child_id !== "string" || !params.child_id)
        return Promise.reject(
          new CommandError(
            "invalid_request",
            "Parent and child identities are required",
          ),
        );
      path = `sessions/${encodeURIComponent(sessionId)}/children/${encodeURIComponent(params.child_id)}`;
      query = Object.fromEntries(
        Object.entries(params).filter(([name]) => name !== "child_id"),
      );
    } else if (
      method === "session.child.permission.get" ||
      method === "session.child.permission.set"
    ) {
      if (!sessionId || typeof params.child_id !== "string" || !params.child_id)
        return Promise.reject(
          new CommandError(
            "invalid_request",
            "Parent and child identities are required",
          ),
        );
      path = `sessions/${encodeURIComponent(sessionId)}/children/${encodeURIComponent(params.child_id)}/permission`;
      if (method === "session.child.permission.set") {
        verb = "PUT";
        const { child_id: _childId, ...rest } = params;
        params = rest;
      } else {
        query = {};
      }
    } else if (method === "executions.content") {
      if (
        !sessionId ||
        !Number.isSafeInteger(params.execution_id) ||
        Number(params.execution_id) < 1 ||
        (params.field !== "arguments" && params.field !== "result")
      )
        return Promise.reject(
          new CommandError(
            "invalid_request",
            "Session, execution and content field are required",
          ),
        );
      path = `sessions/${encodeURIComponent(sessionId)}/executions/${params.execution_id}/content`;
      query = {
        field: params.field,
        cursor: params.cursor ?? 0,
        max_bytes: params.max_bytes ?? 16384,
      };
    } else if (SESSION_METHODS.has(method)) {
      return this.sessionCommand<T>(
        method,
        params,
        sessionId,
        timeout,
        requestId,
      );
    } else if (
      Object.hasOwn(SESSION_QUERIES, method) ||
      Object.hasOwn(SESSION_MUTATIONS, method) ||
      method === "turn.get" ||
      method === "session.variables.operation"
    ) {
      if (!sessionId)
        return Promise.reject(
          new CommandError("invalid_request", "Session is required"),
        );
      path = `sessions/${encodeURIComponent(sessionId)}`;
      if (Object.hasOwn(SESSION_MUTATIONS, method)) {
        const [mutationVerb, suffix] = SESSION_MUTATIONS[method];
        verb = mutationVerb;
        path += suffix;
      } else if (
        method === "turn.get" ||
        method === "session.variables.operation"
      ) {
        if (typeof params.operation_id !== "string" || !params.operation_id)
          return Promise.reject(
            new CommandError("invalid_request", "Resource ID is required"),
          );
        path += `${method === "session.variables.operation" ? "/variables" : ""}/operations/${encodeURIComponent(params.operation_id)}`;
        query = Object.fromEntries(
          Object.entries(params).filter(([name]) => name !== "operation_id"),
        );
      } else path += SESSION_QUERIES[method];
    }
    if (path === undefined)
      return this.command<T>(method, params, sessionId, timeout, requestId);
    const url = new URL(this.url(`api/v1/${path}`));
    if (verb === "GET") {
      for (const [key, value] of Object.entries(query))
        if (value !== undefined && value !== null)
          url.searchParams.set(key, String(value));
    }
    const body = verb === "GET" ? undefined : JSON.stringify(params);
    if (body && this.applicationFrameBytes === undefined && !fitsFrame(body, this.commandBytes))
      return Promise.reject(
        new CommandError(
          "limit_exceeded",
          "Request exceeds the connection budget",
        ),
      );
    if (this.httpPending.size + this.pending.size >= MAX_PENDING)
      return Promise.reject(
        new CommandError("limit_exceeded", "Too many pending requests", true),
      );
    return this.http<T>(
      url.href,
      verb,
      body,
      timeout,
      "application/json",
      requestId,
      [
        "project.host_state",
        "project.host_reconcile",
        "project.operations",
      ].includes(method)
        ? "action:refresh_host"
        : undefined,
      signal,
    ).then((data) => {
      const value = data as any;
      let valid = true;
      if (
        [
          "session.create",
          "session.fork",
          "session.rename",
          "session.archive",
        ].includes(method)
      )
        valid = typeof value.id === "string" && value.id.length > 0;
      else if (["session.set_mode", "session.set_model"].includes(method))
        // Configuration acknowledgement has no canonical-window authority.
        // A committed metadata receipt is sufficient even without messages.
        valid =
          value.session?.id === sessionId &&
          Number.isSafeInteger(value.session.revision) &&
          value.session.revision >= 0 &&
          typeof value.session.model === "string" &&
          (value.session.mode === null ||
            typeof value.session.mode === "string");
      else if (
        ["session.open", "session.compact", "history.travel"].includes(method)
      )
        valid =
          (typeof value.session?.id === "string" && Array.isArray(value.messages)) ||
          (method === "history.travel" &&
            value.method === method &&
            value.session_id === sessionId &&
            typeof value.id === "string" &&
            typeof value.status === "string");
      else if (method === "session.list") {
        try {
          validateSessionList(value);
        } catch (failure) {
          throw new CommandError(
            "invalid_result",
            failure instanceof Error ? failure.message : String(failure),
            true,
            false,
          );
        }
      } else if (
        [
          "project.list",
          "model.list",
          "agent.catalog",
          "workspace.files",
        ].includes(method)
      )
        valid = Array.isArray(value.items);
      else if (method === "project.create" || method === "project.rename")
        valid = typeof value.id === "string" && typeof value.name === "string";
      else if (method === "project.delete") valid = value.deleted === true;
      else if (["permission.get", "permission.set"].includes(method)) {
        try {
          if (method === "permission.get" && params.view === "current")
            validateCurrentPermissionResponse(value);
          else validatePolicySnapshot(value);
        } catch (failure) {
          throw new CommandError(
            "invalid_result",
            failure instanceof Error ? failure.message : String(failure),
            true,
            verb !== "GET",
          );
        }
      } else if (method === "state.inspection") {
        try {
          parseStateInspection(value);
          valid = true;
        } catch {
          valid = false;
        }
      } else if (
        (method === "session.variables.patch" &&
          Object.hasOwn(params, "expected")) ||
        method === "session.variables.operation"
      ) {
        valid =
          value.operation_id === params.operation_id &&
          (method === "session.variables.patch"
            ? value.status === "applied" &&
              value.boundary === "next_state_patch" &&
              typeof value.commit?.changed === "boolean" &&
              typeof value.commit?.before?.runtime_instance_id === "string" &&
              typeof value.commit?.before?.variables_revision === "string" &&
              typeof value.commit?.after?.runtime_instance_id === "string" &&
              typeof value.commit?.after?.variables_revision === "string"
            : ["queued", "applied", "rejected", "unknown"].includes(
                value.status,
              ));
      } else if (method === "server.capabilities")
        valid =
          Array.isArray(value.methods) &&
          value.limits !== null &&
          typeof value.limits === "object";
      if (!valid)
        throw new CommandError(
          "invalid_result",
          "Server returned an invalid result; reconcile the receipt",
          true,
          verb !== "GET",
        );
      if (
        [
          "settings.get",
          "settings.set",
          "project.settings.get",
          "project.settings.set",
          "session.settings.get",
          "session.settings.set",
        ].includes(method)
      )
        return normalizeSettingsSnapshot(value) as T;
      if (["project.references.get", "project.references.set"].includes(method))
        validateReferences(value);
      if (
        ["provider.get", "provider.set", "provider.discover"].includes(method)
      )
        validatePublicProvider(value);
      if (method === "executions.list") {
        validateExecutionHistory(value.items, sessionId ?? "");
        if (
          value.next_cursor !== null &&
          (!Number.isSafeInteger(value.next_cursor) || value.next_cursor < 0)
        )
          throw Error("executions.next_cursor: expected cursor or null");
      }
      if (method === "provider.list") {
        if (!Array.isArray(value.items))
          throw Error("providers.items: expected array");
        value.items.forEach(validatePublicProvider);
      }
      if (method === "server.capabilities")
        this.host.setOutboundSupported(
          value.methods.includes("project.host_outbound_start"),
        );
      return data;
    });
  }
  private authReceipts = new Set<Promise<void>>();
  /** Suspension is immediate; document navigation waits for bounded received bodies. */
  async finishAuthReceipts(): Promise<void> {
    while (this.authReceipts.size) await Promise.all([...this.authReceipts]);
    // Allow request/store rejection handlers to record exact operation outcomes.
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
  }
  async callerVaultKeyHex(): Promise<string | null> {
    const owner = this.authenticatedOwnerId;
    if (!owner) return null;
    return getOrCreateCallerVaultKeyHex(this.base, owner);
  }
  async awaitSessionVaultUnlock(sessionId: string, timeoutMs = 3_000): Promise<void> {
    const socket = this.sessionTransport?.() ?? null;
    if (!socket || socket.sessionId !== sessionId) return;
    await socket.awaitVaultUnlock?.(timeoutMs);
  }

  private async http<T>(
    url: string,
    method: string,
    body: string | File | undefined,
    timeout: number | undefined,
    contentType = "application/json",
    requestId?: string,
    trigger?: HostLifecycleTrigger,
    signal?: AbortSignal,
    binary = false,
    executorLease?: string,
    sensitive = false,
    readOnlyRequest = false,
    decodeSuccess?: (text: string, signal: AbortSignal, headers: Headers) => Promise<T> | T,
    acceptHeader?: string,
  ): Promise<T> {
    const controller = new AbortController();
    const abort = () => controller.abort(signal?.reason);
    signal?.addEventListener("abort", abort, { once: true });
    if (signal?.aborted) abort();
    const mutation = method !== "GET" && !readOnlyRequest;
    let status: number | undefined;
    let finishAuthReceipt: (() => void) | undefined;
    let timedOut = false;
    const timer = timeout === undefined ? undefined : setTimeout(() => {
      timedOut = true;
      controller.abort(new DOMException("Request timed out", "TimeoutError"));
    }, timeout);
    this.httpPending.add(controller);
    try {
      let attachVaultKey = false;
      if (url.startsWith(this.base)) {
        try {
          const pathname = new URL(url).pathname;
          attachVaultKey =
            pathname.startsWith("/api/v1/") &&
            pathname !== "/api/v1/health" &&
            !pathname.startsWith("/api/v1/a2a/");
        } catch {
          attachVaultKey = false;
        }
      }
      const vaultKey = attachVaultKey
        ? await this.callerVaultKeyHex().catch(() => null)
        : null;
      const response = await transportFetch(url, {
        method,
        credentials: "include",
        cache: "no-store",
        headers: {
          Accept: binary
            ? "application/octet-stream, image/png, image/jpeg, image/gif, image/webp"
            : acceptHeader ?? "application/json",
          "x-client-tab-id": this.tabId,
          ...(trigger ? { "x-client-trigger": trigger } : {}),
          ...(body === undefined ? {} : { "Content-Type": contentType }),
          ...(requestId ? { "X-Request-ID": requestId } : {}),
          ...(executorLease ? { "X-Microcrab-Executor-Lease": executorLease } : {}),
          ...(vaultKey ? { "X-MicroCrab-Vault-Key": vaultKey } : {}),
        },
        body,
        signal: controller.signal,
      });
      status = response.status;
      if (response.status === 401) {
        this.setAuthenticatedOwner(null);
        // Auth suspension stops other traffic immediately. This already-received
        // response must finish its bounded read: it may report an admitted
        // mutation whose outcome remains unknown. Its own timeout still applies.
        this.httpPending.delete(controller);
        // Owner revocation disposes plugin effects and aborts their caller
        // signals. A received receipt belongs to this bounded read now, not
        // that effect's lifetime; retain only our own timeout/byte limits.
        signal?.removeEventListener("abort", abort);
        const receipt = new Promise<void>((resolve) => {
          finishAuthReceipt = resolve;
        });
        this.authReceipts.add(receipt);
        void receipt.then(() => this.authReceipts.delete(receipt));
        this.handlers.authRequired?.();
      }
      if (binary && response.ok)
        return await boundedCitationBlob(response, controller.signal) as T;
      // Bound reads while streaming; an unreadable success can hide an admitted mutation.
      const reader = response.body?.getReader();
      const decoder = new TextDecoder("utf-8", { fatal: !!decodeSuccess && response.ok });
      const decode = (input?: Uint8Array) => {
        try {
          return input ? decoder.decode(input, { stream: true }) : decoder.decode();
        } catch {
          throw new CommandError("invalid_result", "Server returned invalid State inspection UTF-8", true);
        }
      };
      let text = "",
        bytes = 0;
      if (reader) {
        try {
          while (true) {
            const chunk = await reader.read();
            if (chunk.done) break;
            bytes += chunk.value.byteLength;
            if (bytes > MAX_FRAME) {
              await reader.cancel();
              throw new CommandError(
                "invalid_result",
                "Response exceeds the connection budget",
                true,
                mutation,
              );
            }
            text += decode(chunk.value);
          }
          text += decode();
        } finally {
          reader.releaseLock();
        }
      }
      if (response.ok && decodeSuccess)
        return await decodeSuccess(text, controller.signal, response.headers);
      let data: any;
      try {
        data = JSON.parse(text);
      } catch (cause) {
        if (response.status === 401)
          throw new CommandError(
            "unauthenticated",
            "Authentication required",
            false,
            mutation,
          );
        throw new CommandError(
          "invalid_result",
          "Server returned an unreadable response; reconcile the receipt",
          true,
          mutation,
          { category: "syntax", reason: diagnosticMessage(cause) },
        );
      }
      if (!response.ok) {
        if (
          typeof data?.error?.code === "string" &&
          typeof data.error.message === "string"
        )
          throw new CommandError(
            data.error.code,
            data.error.code === "legacy_external_dialogue_catalog"
              ? t("session.legacyExternalDialogueCatalog")
              : data.error.message,
            data.error.retryable === true,
            data.error.code === "outcome_unknown",
            data.error.details,
          );
        if (response.status === 401)
          throw new CommandError(
            "unauthenticated",
            "Authentication required",
            false,
            mutation,
          );
        throw new CommandError(
          "invalid_result",
          `Server request failed (${response.status}); reconcile the receipt`,
          true,
          mutation,
        );
      }
      if (!data || typeof data !== "object" || Array.isArray(data))
        throw new CommandError(
          "invalid_result",
          "Server returned an invalid result; reconcile the receipt",
          true,
          mutation,
        );
      return data as T;
    } catch (error) {
      const failure =
        error instanceof CommandError
          ? error
          : new CommandError(
              timedOut ? "timed_out" : "disconnected",
              `${mutation ? "Operation outcome is unknown. Reconcile the receipt before trying again." : timedOut ? "Request timed out" : "Request connection lost"} ${diagnosticMessage(error)}`,
              true,
              mutation,
            );
      if (controller.signal.aborted && !timedOut) silenceDiagnostic(failure);
      else if (!sensitive) reportDiagnostic("http", method, failure, status);
      throw failure;
    } finally {
      clearTimeout(timer);
      signal?.removeEventListener("abort", abort);
      this.httpPending.delete(controller);
      finishAuthReceipt?.();
    }
  }
  enterChild(scope: ChildTurnScope, signal: AbortSignal): Promise<import("./types").NativeChildDetail> {
    return this.userResources.enterChild(scope, signal);
  }
  submitChildTurn(scope: ChildTurnScope, request: ChildTurnRequest, owner: string, signal: AbortSignal): Promise<ChildTurnOperation> {
    return this.userResources.submitChildTurn(scope, request, owner, signal);
  }
  getChildTurnOperation(scope: ChildTurnScope, operationId: string, owner: string, signal: AbortSignal): Promise<ChildTurnOperation> {
    return this.userResources.getChildTurnOperation(scope, operationId, owner, signal);
  }
  /** Owner settings only: never pass credentials through command observation or AppState. */
  getExternalSpeakers(scope: SpeakerScope, signal: AbortSignal): Promise<SpeakerSnapshot> {
    return this.userResources.getExternalSpeakers(scope, signal);
  }
  putExternalSpeakers(scope: SpeakerScope, update: SpeakerUpdate, signal: AbortSignal): Promise<SpeakerOperationResponse> {
    return this.userResources.putExternalSpeakers(scope, update, signal);
  }
  getExternalSpeakerOperation(scope: SpeakerScope, operationId: string, signal: AbortSignal): Promise<SpeakerOperationReceipt> {
    return this.userResources.getExternalSpeakerOperation(scope, operationId, signal);
  }
  revealExternalSpeakerKey(scope: SpeakerScope, identity: string, signal: AbortSignal): Promise<SpeakerKey> {
    return this.userResources.revealExternalSpeakerKey(scope, identity, signal);
  }
  readCitation(request: CitationRequest, signal: AbortSignal): Promise<Blob> {
    return this.userResources.readCitation(request, signal);
  }
  readQuestionImage(request: QuestionImageRequest, leaseId: string | undefined, signal: AbortSignal): Promise<Blob> {
    return this.userResources.readQuestionImage(request, leaseId, signal);
  }
  uploadImage(sessionId: string, file: File) {
    return this.userResources.uploadImage(sessionId, file, this.applicationFrameBytes === undefined ? 120_000 : undefined);
  }
  fetchMessageImage(url: string): Promise<Response> {
    return this.userResources.fetchMessageImage(url, this.streamScope.signal);
  }
  readFrozenPromptRaw(sessionId: string, lineage: string, epoch: number, signal: AbortSignal): Promise<Response> {
    return this.userResources.readFrozenPromptRaw(sessionId, lineage, epoch, AbortSignal.any([signal, this.streamScope.signal]));
  }
  libraryQuota(userId: string) {
    return this.userResources.libraryQuota(userId);
  }
  readDashboardReport<E extends keyof import("./dashboard-usage").DashboardReports>(
    userId: string,
    route: E,
    query: URLSearchParams,
    signal?: AbortSignal,
  ): Promise<import("./dashboard-usage").DashboardReports[E]> {
    return this.userResources.readDashboardReport(userId, route, query, signal);
  }
  readAccountPreferences(owner: string, signal?: AbortSignal) {
    return this.userResources.readAccountPreferences(owner, signal);
  }
  listTeamworks(signal?: AbortSignal): Promise<{ items: TeamworkView[] }> {
    return this.userResources.listTeamworks(signal);
  }
  getTeamwork(teamworkId: string, signal?: AbortSignal): Promise<TeamworkView> {
    return this.userResources.getTeamwork(teamworkId, signal);
  }
  createTeamwork(payload: CreateTeamworkRequest, signal?: AbortSignal): Promise<TeamworkView> {
    return this.userResources.createTeamwork(payload, signal);
  }
  updateTeamwork(teamworkId: string, payload: UpdateTeamworkRequest, signal?: AbortSignal): Promise<TeamworkView> {
    return this.userResources.updateTeamwork(teamworkId, payload, signal);
  }
  replaceTeamworkMembers(
    teamworkId: string,
    payload: ReplaceTeamworkMembersRequest,
    signal?: AbortSignal,
  ): Promise<TeamworkView> {
    return this.userResources.replaceTeamworkMembers(teamworkId, payload, signal);
  }
  deleteTeamwork(
    teamworkId: string,
    deleteSession = false,
    signal?: AbortSignal,
    operationId?: string,
  ): Promise<{ deleted: boolean; teamwork_id: string }> {
    return this.userResources.deleteTeamwork(teamworkId, deleteSession, signal, operationId);
  }
  closeTeamworkDialogue(
    teamworkId: string,
    dialogueId: string,
    alias?: string,
    signal?: AbortSignal,
  ): Promise<{ closed: boolean; dialogue_id: string }> {
    return this.userResources.closeTeamworkDialogue(teamworkId, dialogueId, alias, signal);
  }
  saveAccountPreferences(
    owner: string,
    payload: import("./account-preferences").SaveAccountPreferences,
    signal?: AbortSignal,
  ) {
    return this.userResources.saveAccountPreferences(owner, payload, signal);
  }
  listRelayKeys(owner: string, signal?: AbortSignal) {
    return this.userResources.listRelayKeys(owner, signal);
  }
  createRelayKey(owner: string, payload: import("./relay-keys").RelayKeyConfig) {
    return this.userResources.createRelayKey(owner, payload);
  }
  editRelayKey(
    owner: string,
    id: string,
    payload: Partial<import("./relay-keys").RelayKeyConfig> & { expected_revision: number },
  ) {
    return this.userResources.editRelayKey(owner, id, payload);
  }
  revokeRelayKey(owner: string, id: string, expected_revision: number) {
    return this.userResources.revokeRelayKey(owner, id, expected_revision);
  }
  libraryList(
    userId: string,
    filters?: {
      source_kind?: string;
      session_id?: string;
      project_id?: string;
      q?: string;
    },
  ) {
    return this.userResources.libraryList(userId, filters);
  }
  libraryUpload(
    userId: string,
    file: File,
    opts?: {
      title?: string;
      mountSessionId?: string;
      mountProjectId?: string;
      operationId?: string;
    },
  ) {
    return this.userResources.libraryUpload(userId, file, opts);
  }
  libraryCreateJson(
    userId: string,
    body: {
      title?: string;
      target?: import("./library").PersonalLibraryShortcutTarget;
      media_type?: string;
      text?: string;
      base64?: string;
      mount_session_id?: string;
      mount_project_id?: string;
      operation_id?: string;
    },
  ) {
    return this.userResources.libraryCreateJson(userId, body);
  }
  libraryUpdate(
    userId: string,
    refId: string,
    body: {
      expected_revision?: string;
      title?: string;
      media_type?: string;
      text?: string;
      base64?: string;
      target?: import("./library").PersonalLibraryShortcutTarget;
      operation_id?: string;
    },
  ) {
    return this.userResources.libraryUpdate(userId, refId, body);
  }
  libraryDelete(userId: string, refId: string, operationId?: string) {
    return this.userResources.libraryDelete(userId, refId, operationId);
  }
  libraryMountSession(
    userId: string,
    refId: string,
    sessionId: string,
    mount: boolean,
    operationId?: string,
  ) {
    return this.userResources.libraryMountSession(userId, refId, sessionId, mount, operationId);
  }
  libraryMountProject(
    userId: string,
    refId: string,
    projectId: string,
    mount: boolean,
    operationId?: string,
  ) {
    return this.userResources.libraryMountProject(userId, refId, projectId, mount, operationId);
  }
  libraryReadBlob(
    userId: string,
    refId: string,
    hint?: { sessionId?: string; projectId?: string },
    signal?: AbortSignal,
  ) {
    return this.userResources.libraryReadBlob(userId, refId, hint, signal);
  }
  listUserAgents(userId: string, projectId?: string) {
    return this.userResources.listUserAgents(userId, projectId);
  }
  probeUserAgents(userId: string, projectId?: string) {
    return this.userResources.probeUserAgents(userId, projectId);
  }
  probeUserAgent(userId: string, digest: string, projectId?: string) {
    return this.userResources.probeUserAgent(userId, digest, projectId);
  }
  uploadUserAgent(userId: string, file: File, projectId?: string) {
    return this.userResources.uploadUserAgent(userId, file, projectId);
  }
  setUserAgentEnabled(userId: string, digest: string, enabled: boolean) {
    return this.userResources.setUserAgentEnabled(userId, digest, enabled);
  }
  deleteUserAgent(userId: string, digest: string) {
    return this.userResources.deleteUserAgent(userId, digest);
  }
  private async observe<T>(
    method: string,
    sessionId: string | undefined,
    requestId: string,
    run: () => Promise<T>,
    interactionId?: string,
    transport?: "ws",
  ): Promise<T> {
    const started = performance.now();
    const fields = { method, sessionId, requestId, interactionId, transport };
    traceEvent("api.request", { ...fields, outcome: "started" });
    try {
      const result = await run();
      traceEvent("api.request", {
        ...fields,
        outcome: "succeeded",
        elapsedMs: performance.now() - started,
      });
      return result;
    } catch (error) {
      reportDiagnostic("api", method, error);
      traceEvent("api.request", {
        ...fields,
        outcome: "failed",
        elapsedMs: performance.now() - started,
        code: error instanceof CommandError ? error.code : "client_error",
      });
      throw error;
    }
  }
  command<T = unknown>(
    method: string,
    params: Record<string, unknown> = {},
    sessionId?: string,
    timeout = commandTimeout(method),
    requestId?: string,
  ): Promise<T> {
    const id = requestId ?? crypto.randomUUID();
    const run = () => {
      try {
        return this.commandNative<T>(method, params, timeout, id).catch(
          (error) => {
            reportDiagnostic("global_socket", method, error);
            throw error;
          },
        );
      } catch (error) {
        reportDiagnostic("global_socket", method, error);
        return Promise.reject(error);
      }
    };
    return requestId
      ? run()
      : this.observe(method, sessionId, id, run, undefined, "ws");
  }
  private sessionCommand<T>(
    method: string,
    params: Record<string, unknown>,
    sessionId: string | undefined,
    timeout: number,
    requestId: string,
  ): Promise<T> {
    const socket = this.sessionTransport?.() ?? null;
    if (!socket || !sessionId || socket.sessionId !== sessionId)
      return Promise.reject(
        new CommandError(
          "disconnected",
          t("session.transport.notSent"),
          true,
        ),
      );
    return socket.command<T>(
      method,
      params,
      timeout,
      requestId,
      MUTATIONS.has(method),
    );
  }
  private commandNative<T>(
    method: string,
    params: Record<string, unknown>,
    timeout: number,
    request_id: string,
  ): Promise<T> {
    const writer = this.writer;
    const reader = this.reader;
    if (!writer || !reader || this.socket?.readyState !== WebSocket.OPEN)
      return Promise.reject(
        new CommandError(
          "disconnected",
          "Connection is not ready; reconnect before sending",
          true,
        ),
      );
    if (this.pending.size >= MAX_PENDING)
      return Promise.reject(
        new CommandError("limit_exceeded", "Too many pending commands", true),
      );
    const body = encodeCommand(method, params, request_id);
    const limit = this.applicationFrameBytes;
    if (limit === undefined && !fitsFrame(body, this.commandBytes))
      return Promise.reject(
        new CommandError("limit_exceeded", "Command exceeds the connection budget"),
      );
    return new Promise<T>((resolve, reject) => {
      const mutation = MUTATIONS.has(method);
      const pending: Pending = { resolve, reject, mutation };
      this.pending.set(request_id, pending);
      void writer.send(body, limit).then(() => {
        if (this.pending.get(request_id) !== pending) return;
        pending.cancelDeadline = reader.responseDeadline(timeout, () => {
          this.pending.delete(request_id);
          reject(new CommandError(
            "timed_out",
            mutation
              ? "Command outcome is unknown. Reconcile the receipt before trying again."
              : "Command timed out",
            true,
            mutation,
          ));
        });
      }, () => {
        if (this.pending.get(request_id) !== pending) return;
        this.pending.delete(request_id);
        reject(new CommandError(
          "disconnected",
          "Connection lost while sending; reconcile the receipt",
          true,
          mutation,
        ));
      });
    });
  }
  private rejectPending() {
    for (const value of this.pending.values()) {
      value.cancelDeadline?.();
      const error = new CommandError(
        "disconnected",
        value.mutation
          ? "Connection lost. Operation outcome is unknown; reconnect to reconcile."
          : "Connection lost",
        true,
        value.mutation,
      );
      if (this.stopped) silenceDiagnostic(error);
      value.reject(error);
    }
    this.pending.clear();
  }
  stop() {
    this.host.stop();
    void this.browserHosts.close();
    this.stopped = true;
    this.streamScope.abort();
    this.streamScope = new AbortController();
    for (const controller of this.httpPending) controller.abort();
    clearTimeout(this.retry);
    this.retry = undefined;
    const socket = this.socket;
    this.socket = null;
    this.writer?.stop();
    this.writer = null;
    this.reader?.reset();
    this.reader = null;
    socket?.close();
    this.rejectPending();
  }
}
