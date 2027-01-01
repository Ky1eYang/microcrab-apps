import { transportFetch } from "./transport";
/** Managed first-visit setup and local login HTTP client.
 * Never persists credentials, API keys, or database passwords in URLs or Web Storage. */

export type SetupPhase = "draft" | "configuring" | "applying" | "ready";
export type SetupAuthorityKind = "local" | "oidc";
export type SetupResourceStatus = "verified" | "unverified" | "unavailable";

export interface SetupResourceEntry {
  kind: string;
  id: string;
  required: boolean;
  revision: string | null;
  present: boolean;
  status: SetupResourceStatus;
  cause: string | null;
}

export interface SetupReadinessReport {
  profile: string;
  ready: boolean;
  blocking_reasons: string[];
  warnings: string[];
  resources: SetupResourceEntry[];
}

export interface SetupDraftSummary {
  draft_revision: number;
  public_origin: string | null;
  storage: {
    backend: "sqlite" | "file" | "postgres";
    checked: boolean;
    target: Record<string, unknown>;
  };
  provider: {
    mode: "skip" | "configured";
    checked: boolean;
    config: Record<string, unknown> | null;
  };
  pending_apply_operation_id: string | null;
  pending_binding_id: string | null;
}

export interface SetupStatusResponse {
  phase: SetupPhase;
  authority_kind: SetupAuthorityKind | null;
  initialized: boolean;
  ready: boolean;
  server_origin: string;
  data_dir?: string;
  draft?: SetupDraftSummary | null;
  resources?: SetupReadinessReport;
}

export interface SetupReviewResponse {
  phase: SetupPhase;
  can_apply: boolean;
  blocking_reasons: string[];
  warnings: string[];
  draft: SetupDraftSummary;
  resources: SetupReadinessReport["resources"];
}

export interface SetupOperationResponse {
  operation_id: string;
  kind: string;
  status: "accepted" | "binding" | "completed" | "failed";
  binding_id: string | null;
  result: Record<string, unknown> | null;
}

export interface SetupApiError {
  status: number;
  code: string;
  message: string;
  retryable: boolean;
  blocking_reasons?: string[];
  warnings?: string[];
  resources?: SetupResourceEntry[];
}

export interface StorageProbeResponse {
  draft_revision: number;
  ok: boolean;
  probe: {
    reachable: boolean;
    backend_kind: string;
    classification: string;
    reason?: string | null;
    capabilities?: Record<string, boolean>;
  };
}

export interface ProviderTestResponse {
  draft_revision: number;
  ok: boolean;
  mode: "skip" | "configured";
  error?: string | null;
}

export interface ApplyResponse {
  phase: string;
  status: string;
  operation_id: string;
  binding_id: string | null;
  backend?: string;
  provider_mode?: string;
}

export function isLoopbackHostname(hostname: string): boolean {
  const h = hostname.toLowerCase().replace(/^\[|\]$/g, "");
  return h === "localhost" || h === "127.0.0.1" || h === "::1";
}

export function isPlainLanHttp(origin?: string): boolean {
  const raw =
    origin ?? (typeof location === "undefined" ? "" : location.origin);
  if (!raw) return false;
  try {
    const url = new URL(raw);
    return url.protocol === "http:" && !isLoopbackHostname(url.hostname);
  } catch {
    return false;
  }
}

export function newSetupOperationId(): string {
  return crypto.randomUUID();
}

export function apiUrl(base: string, path: string): string {
  return new URL(path.replace(/^\//, ""), base).toString();
}

export async function parseJsonSafe(response: Response): Promise<Record<string, unknown> | null> {
  const contentType = response.headers.get("content-type")?.toLowerCase() ?? "";
  if (!contentType.includes("application/json")) return null;
  const body = await response.json().catch(() => null);
  if (!body || typeof body !== "object" || Array.isArray(body)) return null;
  return body as Record<string, unknown>;
}

function extractApiError(
  status: number,
  body: Record<string, unknown> | null,
  fallbackMessage: string,
): SetupApiError {
  const errObj =
    body && typeof body.error === "object" && body.error !== null && !Array.isArray(body.error)
      ? (body.error as Record<string, unknown>)
      : null;
  return {
    status,
    code: typeof errObj?.code === "string" ? errObj.code : `http_${status}`,
    message: typeof errObj?.message === "string" ? errObj.message : fallbackMessage,
    retryable: errObj?.retryable === true,
    ...(Array.isArray(body?.blocking_reasons)
      ? { blocking_reasons: body.blocking_reasons.filter((x): x is string => typeof x === "string") }
      : {}),
    ...(Array.isArray(body?.warnings)
      ? { warnings: body.warnings.filter((x): x is string => typeof x === "string") }
      : {}),
    ...(Array.isArray(body?.resources)
      ? { resources: body.resources as SetupResourceEntry[] }
      : {}),
  };
}

/** Returns true only when an authenticated administrator sees a resumable setup draft. */
export function isAdminSetupResumable(
  status: SetupStatusResponse | null | undefined,
): status is SetupStatusResponse & { draft: SetupDraftSummary } {
  return Boolean(
    status &&
      (status.phase === "configuring" || status.phase === "applying") &&
      status.draft,
  );
}

/** Explicit managed setup probe. Returns `null` on 404, HTTP errors, network
 * failures, or invalid payloads so errors never trigger the setup wizard. */
export async function fetchSetupStatus(
  apiBase: string,
  signal?: AbortSignal,
): Promise<SetupStatusResponse | null> {
  try {
    const response = await transportFetch(apiUrl(apiBase, "/api/v1/setup/status"), {
      method: "GET",
      credentials: "include",
      cache: "no-store",
      headers: { Accept: "application/json" },
      signal: signal ?? AbortSignal.timeout(8000),
    });
    if (!response.ok) return null;
    const body = await parseJsonSafe(response);
    if (!body) return null;
    const phase = body.phase;
    if (
      phase !== "draft" &&
      phase !== "configuring" &&
      phase !== "applying" &&
      phase !== "ready"
    ) {
      return null;
    }
    if (typeof body.initialized !== "boolean" || typeof body.ready !== "boolean") {
      return null;
    }
    return body as unknown as SetupStatusResponse;
  } catch {
    return null;
  }
}

async function setupPost<T>(
  apiBase: string,
  path: string,
  payload: Record<string, unknown>,
  signal?: AbortSignal,
): Promise<{ ok: true; status: number; data: T } | { ok: false; error: SetupApiError; data: Record<string, unknown> | null }> {
  const response = await transportFetch(apiUrl(apiBase, path), {
    method: "POST",
    credentials: "include",
    cache: "no-store",
    headers: {
      "Content-Type": "application/json",
      Accept: "application/json",
    },
    body: JSON.stringify(payload),
    signal: signal ?? AbortSignal.timeout(15000),
  });
  const body = await parseJsonSafe(response);
  if (!response.ok) {
    return {
      ok: false,
      error: extractApiError(response.status, body, `Request failed (${response.status})`),
      data: body,
    };
  }
  return { ok: true, status: response.status, data: (body ?? {}) as T };
}

export async function claimLocalIdentity(
  apiBase: string,
  payload: {
    operation_id: string;
    username: string;
    display_name?: string;
    password: string;
    public_origin?: string;
    cookie_secure?: boolean;
  },
) {
  return setupPost<{
    phase: string;
    authority_kind: string;
    operation_id: string;
    authenticated: boolean;
  }>(apiBase, "/api/v1/setup/identity/local", payload);
}

export async function discoverDraftOidc(
  apiBase: string,
  payload: {
    issuer: string;
    client_id: string;
    client_secret?: string;
    token_endpoint_auth_method?: "client_secret_post" | "client_secret_basic";
    scopes?: string[];
    authorization_endpoint?: string;
    token_endpoint?: string;
    jwks_uri?: string;
    allow_http_loopback?: boolean;
    claim_name?: string;
    admin_groups: string[];
  },
) {
  return setupPost<{ authorize_url: string }>(
    apiBase,
    "/api/v1/setup/identity/oidc/discover",
    payload,
  );
}

export async function commitDraftOidc(
  apiBase: string,
  payload: {
    operation_id: string;
    evidence_id: string;
    public_origin?: string;
    cookie_secure?: boolean;
  },
) {
  return setupPost<{
    phase: string;
    authority_kind: string;
    operation_id: string;
    requires_login: boolean;
  }>(apiBase, "/api/v1/setup/identity/oidc/commit", payload);
}

export async function testSetupStorage(
  apiBase: string,
  payload: {
    expected_draft_revision: number;
    backend: "sqlite" | "file" | "postgres";
    postgres_url?: string;
    postgres_schema?: string;
    postgres_max_conns?: number;
    require_tls?: boolean;
  },
) {
  return setupPost<StorageProbeResponse>(apiBase, "/api/v1/setup/storage/test", payload);
}

export async function testSetupProvider(
  apiBase: string,
  payload: {
    expected_draft_revision: number;
    mode: "skip" | "configured";
    provider?: {
      provider_id: string;
      protocol: string;
      auth?: string;
      endpoint: string;
      model: string;
      timeout_ms?: number;
    };
    api_key?: string;
  },
) {
  return setupPost<ProviderTestResponse>(apiBase, "/api/v1/setup/provider/test", payload);
}

export async function fetchSetupReview(
  apiBase: string,
  signal?: AbortSignal,
): Promise<{ ok: true; data: SetupReviewResponse } | { ok: false; error: SetupApiError }> {
  const response = await transportFetch(apiUrl(apiBase, "/api/v1/setup/review"), {
    method: "GET",
    credentials: "include",
    cache: "no-store",
    headers: { Accept: "application/json" },
    signal: signal ?? AbortSignal.timeout(10000),
  });
  const body = await parseJsonSafe(response);
  if (!response.ok) {
    return {
      ok: false,
      error: extractApiError(response.status, body, `Review failed (${response.status})`),
    };
  }
  return { ok: true, data: (body ?? {}) as unknown as SetupReviewResponse };
}

export async function applySetup(
  apiBase: string,
  payload: { operation_id: string; expected_draft_revision?: number },
) {
  return setupPost<ApplyResponse>(apiBase, "/api/v1/setup/apply", payload);
}

export async function fetchSetupOperation(
  apiBase: string,
  operationId: string,
  signal?: AbortSignal,
): Promise<{ ok: true; data: SetupOperationResponse } | { ok: false; error: SetupApiError }> {
  const response = await transportFetch(
    apiUrl(apiBase, `/api/v1/setup/operations/${encodeURIComponent(operationId)}`),
    {
      method: "GET",
      credentials: "include",
      cache: "no-store",
      headers: { Accept: "application/json" },
      signal: signal ?? AbortSignal.timeout(10000),
    },
  );
  const body = await parseJsonSafe(response);
  if (!response.ok) {
    return {
      ok: false,
      error: extractApiError(response.status, body, `Lookup failed (${response.status})`),
    };
  }
  return { ok: true, data: (body ?? {}) as unknown as SetupOperationResponse };
}

export async function localLogin(
  apiBase: string,
  username: string,
  password: string,
  desktopState?: string,
): Promise<{ ok: true; desktopRedirect?: string } | { ok: false; error: SetupApiError }> {
  const payload = desktopState
    ? { username, password, desktop_state: desktopState }
    : { username, password };
  const response = await transportFetch(apiUrl(apiBase, "/api/auth/local/login"), {
    method: "POST",
    credentials: "include",
    cache: "no-store",
    headers: {
      "Content-Type": "application/json",
      Accept: "application/json",
    },
    body: JSON.stringify(payload),
    signal: AbortSignal.timeout(12000),
  });
  const body = await parseJsonSafe(response);
  if (!response.ok) {
    return {
      ok: false,
      error: extractApiError(response.status, body, `Sign in failed (${response.status})`),
    };
  }
  const desktopRedirect =
    body && typeof body.desktop_redirect === "string" ? body.desktop_redirect : undefined;
  return { ok: true, desktopRedirect };
}
