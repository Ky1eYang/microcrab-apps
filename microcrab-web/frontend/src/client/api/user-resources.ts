import { transportFetch } from "../transport";
import {
  childTurnPath,
  validateChildOperationId,
  validateChildTurnOperation,
  type ChildTurnScope,
  type ChildTurnRequest,
  type ChildTurnOperation,
} from "../child-turns";
import {
  speakerPath,
  validateSpeakerSnapshot,
  validateSpeakerOperation,
  validateSpeakerUpdate,
  validateSpeakerKey,
  validSpeakerIdentity,
  type SpeakerScope,
  type SpeakerSnapshot,
  type SpeakerUpdate,
  type SpeakerKey,
  type SpeakerOperationResponse,
  type SpeakerOperationReceipt,
} from "../external-speakers";
import { questionImagePath, type QuestionImageRequest } from "../question-images";
import {
  citationPath,
  CITATION_TIMEOUT_MS,
  type CitationRequest,
} from "../citations";
import { CommandError } from "../errors";
import {
  teamworkCloseDialoguePath,
  teamworkListPath,
  teamworkMembersPath,
  teamworkPath,
  type CreateTeamworkRequest,
  type ReplaceTeamworkMembersRequest,
  type TeamworkView,
  type UpdateTeamworkRequest,
} from "../teamworks";
import type { NativeChildDetail } from "../types";
import {
  userAgentPath,
  userAgentProbePath,
  userAgentsPath,
  userAgentsProbePath,
  type UserAgentDeleteResponse,
  type UserAgentProbeOneResponse,
  type UserAgentsListResponse,
  type UserAgentToggleResponse,
  type UserAgentUploadResponse,
} from "../user-agents";
import { MAX_PENDING, type HttpCall } from "./routes";

export interface UserResourceClientDeps {
  readonly tabId: string;
  url: (path: string) => string;
  pendingCount: () => number;
  http: HttpCall;
}

/** HTTP resource operations scoped to children, speakers, artifacts, preferences and library. */
export class UserResourceClient {
  constructor(private readonly deps: UserResourceClientDeps) {}

  async enterChild(
    scope: ChildTurnScope,
    signal: AbortSignal,
  ): Promise<NativeChildDetail> {
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    const path = childTurnPath(scope).replace(/\/turns$/, "/enter");
    const value = await this.deps.http<NativeChildDetail>(
      this.deps.url(path),
      "POST",
      "{}",
      15000,
      "application/json",
      crypto.randomUUID(),
      undefined,
      signal,
    );
    if (
      value.parent_session_id !== scope.parentId ||
      value.id !== scope.childId ||
      !Array.isArray(value.messages) ||
      !["persisted", "pending", "unavailable"].includes(value.availability)
    )
      throw new CommandError(
        "invalid_result",
        "child.enter: detail identity or shape mismatch",
        false,
        true,
      );
    return value;
  }

  async submitChildTurn(
    scope: ChildTurnScope,
    request: ChildTurnRequest,
    owner: string,
    signal: AbortSignal,
  ): Promise<ChildTurnOperation> {
    validateChildOperationId(request.operation_id);
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    const value = await this.deps.http<unknown>(
      this.deps.url(childTurnPath(scope)),
      "POST",
      JSON.stringify(request),
      15000,
      "application/json",
      request.operation_id,
      undefined,
      signal,
    );
    try {
      validateChildTurnOperation(value, scope, request.operation_id, owner);
    } catch (error) {
      if (error instanceof CommandError) error.outcomeUnknown = true;
      throw error;
    }
    return value;
  }

  async getChildTurnOperation(
    scope: ChildTurnScope,
    operationId: string,
    owner: string,
    signal: AbortSignal,
  ): Promise<ChildTurnOperation> {
    validateChildOperationId(operationId);
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    const value = await this.deps.http<unknown>(
      this.deps.url(childTurnPath(scope) + `/${operationId}`),
      "GET",
      undefined,
      15000,
      "application/json",
      crypto.randomUUID(),
      undefined,
      signal,
    );
    validateChildTurnOperation(value, scope, operationId, owner);
    return value;
  }

  /** Owner settings only: never pass credentials through command observation or AppState. */
  private async speakerRequest<T>(
    scope: SpeakerScope,
    verb: "GET" | "PUT" | "POST",
    body: unknown,
    signal: AbortSignal,
    key = false,
  ): Promise<T> {
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    return this.deps.http<T>(
      this.deps.url(speakerPath(scope) + (key ? "/key" : "")),
      verb,
      body === undefined ? undefined : JSON.stringify(body),
      15000,
      "application/json",
      crypto.randomUUID(),
      undefined,
      signal,
      false,
      undefined,
      true,
      key,
    );
  }

  async getExternalSpeakers(
    scope: SpeakerScope,
    signal: AbortSignal,
  ): Promise<SpeakerSnapshot> {
    const value = await this.speakerRequest<unknown>(
      scope,
      "GET",
      undefined,
      signal,
    );
    validateSpeakerSnapshot(value, scope);
    return value;
  }

  async putExternalSpeakers(
    scope: SpeakerScope,
    update: SpeakerUpdate,
    signal: AbortSignal,
  ): Promise<SpeakerOperationResponse> {
    validateSpeakerUpdate(scope, update);
    try {
      const value = await this.speakerRequest<unknown>(
        scope,
        "PUT",
        update,
        signal,
      );
      try {
        validateSpeakerOperation(value, scope, update.operation_id, {
          historical: false,
          expectedEnabled: update.enabled,
        });
      } catch (error) {
        if (error instanceof CommandError) error.outcomeUnknown = true;
        throw error;
      }
      return value;
    } catch (error) {
      // Even a misbehaving endpoint must not echo an authored secret into UI or diagnostics.
      if (error instanceof CommandError) {
        let message = error.message;
        for (const binding of Object.values(update.speakers))
          if (binding.action === "set" && binding.key.kind === "custom")
            message = message.replaceAll(binding.key.value, "[redacted]");
        throw new CommandError(
          error.code,
          message,
          error.retryable,
          error.outcomeUnknown,
        );
      }
      throw error;
    }
  }

  async getExternalSpeakerOperation(
    scope: SpeakerScope,
    operationId: string,
    signal: AbortSignal,
  ): Promise<SpeakerOperationReceipt> {
    if (
      !/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(
        operationId,
      )
    )
      throw new CommandError(
        "invalid_request",
        "external-speakers.operation_id: expected canonical UUID",
      );
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    const value = await this.deps.http<unknown>(
      this.deps.url(speakerPath(scope) + `/operations/${operationId}`),
      "GET",
      undefined,
      15000,
      "application/json",
      crypto.randomUUID(),
      undefined,
      signal,
      false,
      undefined,
      true,
    );
    validateSpeakerOperation(value, scope, operationId, { historical: true });
    return value;
  }

  async revealExternalSpeakerKey(
    scope: SpeakerScope,
    identity: string,
    signal: AbortSignal,
  ): Promise<SpeakerKey> {
    if (!validSpeakerIdentity(identity))
      throw new CommandError(
        "invalid_request",
        "external-speakers.identity: invalid identity",
      );
    const value = await this.speakerRequest<unknown>(
      scope,
      "POST",
      { identity },
      signal,
      true,
    );
    validateSpeakerKey(value);
    if (value.identity !== identity)
      throw new CommandError(
        "invalid_result",
        "external-speakers.key: identity mismatch",
      );
    return value;
  }

  async readCitation(
    request: CitationRequest,
    signal: AbortSignal,
  ): Promise<Blob> {
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    return this.deps.http<Blob>(
      this.deps.url(citationPath(request)),
      "GET",
      undefined,
      CITATION_TIMEOUT_MS,
      "application/json",
      undefined,
      undefined,
      signal,
      true,
    );
  }

  async readQuestionImage(
    request: QuestionImageRequest,
    leaseId: string | undefined,
    signal: AbortSignal,
  ): Promise<Blob> {
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    const blob = await this.deps.http<Blob>(
      this.deps.url(questionImagePath(request)),
      "GET",
      undefined,
      CITATION_TIMEOUT_MS,
      "application/json",
      undefined,
      undefined,
      signal,
      true,
      leaseId,
    );
    if (!blob.type.startsWith("image/"))
      throw new CommandError(
        "unsupported_image",
        "Question reference is not a supported raster image",
      );
    return blob;
  }

  async uploadImage(sessionId: string, file: File, timeout: number | undefined) {
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    return this.deps.http<{
      attachment_id: string;
      reference_id?: string;
      media_type: string;
      bytes: number;
      width: number;
      height: number;
    }>(
      this.deps.url(
        `api/v1/sessions/${encodeURIComponent(sessionId)}/attachments`,
      ),
      "POST",
      file,
      timeout,
      file.type,
    );
  }

  async fetchMessageImage(url: string, signal: AbortSignal): Promise<Response> {
    return transportFetch(url, {
      signal,
      credentials: "include",
      cache: "no-store",
    });
  }

  async readFrozenPromptRaw(
    sessionId: string,
    lineage: string,
    epoch: number,
    signal: AbortSignal,
  ): Promise<Response> {
    const url = new URL(
      this.deps.url(
        `api/v1/sessions/${encodeURIComponent(sessionId)}/history/prompt`,
      ),
    );
    url.search = new URLSearchParams({
      history_lineage: lineage,
      epoch: String(epoch),
    }).toString();
    return transportFetch(url, {
      credentials: "include",
      cache: "no-store",
      redirect: "error",
      headers: {
        Accept: "application/json",
        "x-client-tab-id": this.deps.tabId,
      },
      signal: AbortSignal.any([signal, AbortSignal.timeout(8000)]),
    });
  }

  async libraryQuota(userId: string) {
    return this.deps.http<import("../library").PersonalLibraryQuota>(
      this.deps.url(
        `api/v1/users/${encodeURIComponent(userId)}/library/quota`,
      ),
      "GET",
      undefined,
      30000,
    );
  }

  readDashboardReport<
    E extends keyof import("../dashboard-usage").DashboardReports,
  >(
    userId: string,
    route: E,
    query: URLSearchParams,
    signal?: AbortSignal,
  ): Promise<import("../dashboard-usage").DashboardReports[E]> {
    type Report = import("../dashboard-usage").DashboardReports[E];
    const path = this.deps.url(
      `api/v1/users/${encodeURIComponent(userId)}/dashboard/${route}?${query}`,
    );
    if (route !== "logs.csv") {
      return this.deps.http<Report>(
        path,
        "GET",
        undefined,
        30000,
        undefined,
        undefined,
        undefined,
        signal,
      );
    }
    return this.deps.http<Report>(
      path,
      "GET",
      undefined,
      30000,
      undefined,
      undefined,
      undefined,
      signal,
      false,
      undefined,
      false,
      true,
      (text, _, headers) => {
        const truncated = headers.get("x-microcrab-export-truncated");
        if (
          !/^text\/csv(?:;|$)/i.test(headers.get("content-type") ?? "") ||
          (truncated !== "true" && truncated !== "false")
        ) {
          throw new CommandError(
            "invalid_result",
            "Server returned an invalid CSV export",
            true,
          );
        }
        return { text, truncated: truncated === "true" } as Report;
      },
      "text/csv",
    );
  }

  async readAccountPreferences(owner: string, signal?: AbortSignal) {
    const mod = await import("../account-preferences");
    const result = await this.deps.http<
      import("../account-preferences").AccountPreferences
    >(
      this.deps.url(`api/v1/users/${encodeURIComponent(owner)}/preferences`),
      "GET",
      undefined,
      10000,
      undefined,
      undefined,
      undefined,
      signal,
    );
    return mod.validateAccountPreferences(result);
  }

  async saveAccountPreferences(
    owner: string,
    payload: import("../account-preferences").SaveAccountPreferences,
    signal?: AbortSignal,
  ) {
    const mod = await import("../account-preferences");
    const result = await this.deps.http<
      import("../account-preferences").AccountPreferences
    >(
      this.deps.url(`api/v1/users/${encodeURIComponent(owner)}/preferences`),
      "PUT",
      JSON.stringify(payload),
      10000,
      "application/json",
      undefined,
      undefined,
      signal,
    );
    return mod.validateAccountPreferences(result, payload);
  }

  private relayKeyPath(owner: string, id?: string) {
    return this.deps.url(
      `api/v1/users/${encodeURIComponent(owner)}/api-keys${id ? `/${encodeURIComponent(id)}` : ""}`,
    );
  }

  listRelayKeys(owner: string, signal?: AbortSignal) {
    return this.deps.http<{ keys: import("../relay-keys").RelayKey[] }>(
      this.relayKeyPath(owner),
      "GET",
      undefined,
      30000,
      undefined,
      undefined,
      undefined,
      signal,
    );
  }

  createRelayKey(
    owner: string,
    payload: import("../relay-keys").RelayKeyConfig,
  ) {
    return this.deps.http<{
      key: import("../relay-keys").RelayKey;
      secret: string;
    }>(
      this.relayKeyPath(owner),
      "POST",
      JSON.stringify(payload),
      30000,
      "application/json",
      undefined,
      undefined,
      undefined,
      false,
      undefined,
      true,
    );
  }

  editRelayKey(
    owner: string,
    id: string,
    payload: Partial<import("../relay-keys").RelayKeyConfig> & {
      expected_revision: number;
    },
  ) {
    return this.deps.http<{ key: import("../relay-keys").RelayKey }>(
      this.relayKeyPath(owner, id),
      "PATCH",
      JSON.stringify(payload),
      30000,
      "application/json",
    );
  }

  revokeRelayKey(owner: string, id: string, expected_revision: number) {
    return this.deps.http<{ deleted: boolean; id: string }>(
      this.relayKeyPath(owner, id),
      "DELETE",
      JSON.stringify({ expected_revision }),
      30000,
      "application/json",
    );
  }

  async libraryList(
    userId: string,
    filters?: {
      source_kind?: string;
      session_id?: string;
      project_id?: string;
      q?: string;
    },
  ) {
    const query = new URLSearchParams();
    if (filters?.source_kind) query.set("source_kind", filters.source_kind);
    if (filters?.session_id) query.set("session_id", filters.session_id);
    if (filters?.project_id) query.set("project_id", filters.project_id);
    if (filters?.q) query.set("q", filters.q);
    const qs = query.toString();
    return this.deps.http<import("../library").PersonalLibraryListResponse>(
      this.deps.url(
        `api/v1/users/${encodeURIComponent(userId)}/library/objects${qs ? `?${qs}` : ""}`,
      ),
      "GET",
      undefined,
      30000,
    );
  }

  async libraryUpload(
    userId: string,
    file: File,
    opts?: {
      title?: string;
      mountSessionId?: string;
      mountProjectId?: string;
      operationId?: string;
    },
  ) {
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    const query = new URLSearchParams({ upload: "true" });
    if (opts?.title?.trim()) query.set("title", opts.title.trim());
    if (opts?.mountSessionId)
      query.set("mount_session_id", opts.mountSessionId);
    if (opts?.mountProjectId)
      query.set("mount_project_id", opts.mountProjectId);
    if (opts?.operationId) query.set("operation_id", opts.operationId);
    const qs = query.toString();
    return this.deps.http<import("../library").PersonalLibraryObject>(
      this.deps.url(
        `api/v1/users/${encodeURIComponent(userId)}/library/objects${qs ? `?${qs}` : ""}`,
      ),
      "POST",
      file,
      120000,
      file.type || "application/octet-stream",
    );
  }

  async libraryCreateJson(
    userId: string,
    body: {
      title?: string;
      target?: import("../library").PersonalLibraryShortcutTarget;
      media_type?: string;
      text?: string;
      base64?: string;
      mount_session_id?: string;
      mount_project_id?: string;
      operation_id?: string;
    },
  ) {
    return this.deps.http<import("../library").PersonalLibraryObject>(
      this.deps.url(
        `api/v1/users/${encodeURIComponent(userId)}/library/objects`,
      ),
      "POST",
      JSON.stringify(body),
      60000,
      "application/json",
    );
  }

  async libraryUpdate(
    userId: string,
    refId: string,
    body: {
      expected_revision?: string;
      title?: string;
      media_type?: string;
      text?: string;
      base64?: string;
      target?: import("../library").PersonalLibraryShortcutTarget;
      operation_id?: string;
    },
  ) {
    return this.deps.http<import("../library").PersonalLibraryObject>(
      this.deps.url(
        `api/v1/users/${encodeURIComponent(userId)}/library/objects/${encodeURIComponent(refId)}`,
      ),
      "PATCH",
      JSON.stringify(body),
      30000,
      "application/json",
    );
  }

  async libraryDelete(userId: string, refId: string, operationId?: string) {
    const qs = operationId
      ? `?${new URLSearchParams({ operation_id: operationId }).toString()}`
      : "";
    return this.deps.http<{
      deleted: boolean;
      id: string;
      quota: import("../library").PersonalLibraryQuota;
    }>(
      this.deps.url(
        `api/v1/users/${encodeURIComponent(userId)}/library/objects/${encodeURIComponent(refId)}${qs}`,
      ),
      "DELETE",
      undefined,
      30000,
    );
  }

  async libraryMountSession(
    userId: string,
    refId: string,
    sessionId: string,
    mount: boolean,
    operationId?: string,
  ) {
    const qs = operationId
      ? `?${new URLSearchParams({ operation_id: operationId }).toString()}`
      : "";
    return this.deps.http<import("../library").PersonalLibraryObject>(
      this.deps.url(
        `api/v1/users/${encodeURIComponent(userId)}/library/objects/${encodeURIComponent(refId)}/mounts/sessions/${encodeURIComponent(sessionId)}${qs}`,
      ),
      mount ? "PUT" : "DELETE",
      undefined,
      30000,
    );
  }

  async libraryMountProject(
    userId: string,
    refId: string,
    projectId: string,
    mount: boolean,
    operationId?: string,
  ) {
    const qs = operationId
      ? `?${new URLSearchParams({ operation_id: operationId }).toString()}`
      : "";
    return this.deps.http<import("../library").PersonalLibraryObject>(
      this.deps.url(
        `api/v1/users/${encodeURIComponent(userId)}/library/objects/${encodeURIComponent(refId)}/mounts/projects/${encodeURIComponent(projectId)}${qs}`,
      ),
      mount ? "PUT" : "DELETE",
      undefined,
      30000,
    );
  }

  async libraryReadBlob(
    userId: string,
    refId: string,
    hint?: { sessionId?: string; projectId?: string },
    signal?: AbortSignal,
  ) {
    const query = new URLSearchParams();
    if (hint?.sessionId) query.set("session_id", hint.sessionId);
    if (hint?.projectId) query.set("project_id", hint.projectId);
    const qs = query.toString();
    return this.deps.http<Blob>(
      this.deps.url(
        `api/v1/users/${encodeURIComponent(userId)}/library/objects/${encodeURIComponent(refId)}/content${qs ? `?${qs}` : ""}`,
      ),
      "GET",
      undefined,
      60000,
      "application/json",
      undefined,
      undefined,
      signal,
      true,
    );
  }

  async listTeamworks(signal?: AbortSignal): Promise<{ items: TeamworkView[] }> {
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    return this.deps.http<{ items: TeamworkView[] }>(
      this.deps.url(teamworkListPath()),
      "GET",
      undefined,
      30000,
      "application/json",
      undefined,
      undefined,
      signal,
    );
  }

  async getTeamwork(teamworkId: string, signal?: AbortSignal): Promise<TeamworkView> {
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    return this.deps.http<TeamworkView>(
      this.deps.url(teamworkPath(teamworkId)),
      "GET",
      undefined,
      30000,
      "application/json",
      undefined,
      undefined,
      signal,
    );
  }

  async createTeamwork(
    payload: CreateTeamworkRequest,
    signal?: AbortSignal,
  ): Promise<TeamworkView> {
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    return this.deps.http<TeamworkView>(
      this.deps.url(teamworkListPath()),
      "POST",
      JSON.stringify(payload),
      30000,
      "application/json",
      undefined,
      undefined,
      signal,
    );
  }

  async updateTeamwork(
    teamworkId: string,
    payload: UpdateTeamworkRequest,
    signal?: AbortSignal,
  ): Promise<TeamworkView> {
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    return this.deps.http<TeamworkView>(
      this.deps.url(teamworkPath(teamworkId)),
      "PATCH",
      JSON.stringify(payload),
      30000,
      "application/json",
      undefined,
      undefined,
      signal,
    );
  }

  async replaceTeamworkMembers(
    teamworkId: string,
    payload: ReplaceTeamworkMembersRequest,
    signal?: AbortSignal,
  ): Promise<TeamworkView> {
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    return this.deps.http<TeamworkView>(
      this.deps.url(teamworkMembersPath(teamworkId)),
      "PUT",
      JSON.stringify(payload),
      30000,
      "application/json",
      undefined,
      undefined,
      signal,
    );
  }

  async deleteTeamwork(
    teamworkId: string,
    deleteSession = false,
    signal?: AbortSignal,
    operationId?: string,
  ): Promise<{ deleted: boolean; teamwork_id: string }> {
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    const query = new URLSearchParams();
    if (deleteSession) query.set("delete_session", "true");
    if (operationId) query.set("operation_id", operationId);
    const qs = query.toString();
    const suffix = qs ? `?${qs}` : "";
    return this.deps.http<{ deleted: boolean; teamwork_id: string }>(
      this.deps.url(`${teamworkPath(teamworkId)}${suffix}`),
      "DELETE",
      undefined,
      30000,
      "application/json",
      undefined,
      undefined,
      signal,
    );
  }

  async closeTeamworkDialogue(
    teamworkId: string,
    dialogueId: string,
    alias?: string,
    signal?: AbortSignal,
  ): Promise<{ closed: boolean; dialogue_id: string }> {
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    return this.deps.http<{ closed: boolean; dialogue_id: string }>(
      this.deps.url(teamworkCloseDialoguePath(teamworkId, dialogueId)),
      "POST",
      alias ? JSON.stringify({ alias }) : "{}",
      30000,
      "application/json",
      undefined,
      undefined,
      signal,
    );
  }

  async listUserAgents(
    userId: string,
    projectId?: string,
  ): Promise<UserAgentsListResponse> {
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    return this.deps.http<UserAgentsListResponse>(
      this.deps.url(userAgentsPath(userId, { projectId })),
      "GET",
      undefined,
      30000,
    );
  }

  async probeUserAgents(
    userId: string,
    projectId?: string,
  ): Promise<UserAgentsListResponse> {
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    return this.deps.http<UserAgentsListResponse>(
      this.deps.url(userAgentsProbePath(userId, projectId)),
      "POST",
      "{}",
      60000,
      "application/json",
    );
  }

  async probeUserAgent(
    userId: string,
    digest: string,
    projectId?: string,
  ): Promise<UserAgentProbeOneResponse> {
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    return this.deps.http<UserAgentProbeOneResponse>(
      this.deps.url(userAgentProbePath(userId, digest, projectId)),
      "POST",
      "{}",
      60000,
      "application/json",
    );
  }

  async uploadUserAgent(
    userId: string,
    file: File,
    projectId?: string,
  ): Promise<UserAgentUploadResponse> {
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    return this.deps.http<UserAgentUploadResponse>(
      this.deps.url(
        userAgentsPath(userId, { filename: file.name, projectId }),
      ),
      "POST",
      file,
      120000,
      "application/wasm",
    );
  }

  async setUserAgentEnabled(
    userId: string,
    digest: string,
    enabled: boolean,
  ): Promise<UserAgentToggleResponse> {
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    return this.deps.http<UserAgentToggleResponse>(
      this.deps.url(userAgentPath(userId, digest)),
      "PATCH",
      JSON.stringify({ enabled }),
      30000,
      "application/json",
    );
  }

  async deleteUserAgent(
    userId: string,
    digest: string,
  ): Promise<UserAgentDeleteResponse> {
    if (this.deps.pendingCount() >= MAX_PENDING)
      throw new CommandError("overloaded", "Too many pending requests");
    return this.deps.http<UserAgentDeleteResponse>(
      this.deps.url(userAgentPath(userId, digest)),
      "DELETE",
      undefined,
      30000,
    );
  }
}
