import { transportFetch } from "./transport";
/** Admin-only instance management HTTP client (`/api/v1/instance/*`).
 * Never stores secrets, passwords, or raw PostgreSQL URLs in Web Storage or state. */
import { apiUrl, parseJsonSafe } from "./setup";

export interface InstanceBindingSummary {
  revision: number;
  binding_id: string;
  backend_kind: "sqlite" | "file" | "postgres";
  status: string;
  target: Record<string, unknown>;
}

export interface InstanceStatusDto {
  liveness: string;
  setup_phase: string;
  authority_kind: "local" | "oidc" | null;
  ready: boolean;
  degraded: boolean;
  business_state: {
    state: "not_ready" | "ready" | "degraded";
    code?: string;
    message?: string;
    retryable?: boolean;
    since_ms?: number;
  };
  data_dir: string;
  server_origin: string;
  binding: InstanceBindingSummary | null;
  restart_required: boolean;
}

export interface InstanceOidcSummary {
  issuer: string;
  client_id: string;
  has_client_secret: boolean;
  token_endpoint_auth_method: string;
  scopes: string[];
  allow_http_loopback: boolean;
  claim_name: string;
  admin_groups: string[];
  policy_revision: number | null;
}

export interface InstanceSettingsDto {
  revision: number;
  authority_kind: "local" | "oidc" | null;
  public_origin: string | null;
  server_origin: string;
  cookie_secure: boolean;
  oidc: InstanceOidcSummary | null;
  binding: InstanceBindingSummary | null;
  restart_required: boolean;
}

export interface InstanceReceiptDto {
  seq: number;
  operation_id: string;
  action: string;
  object_label: string;
  actor_ref: string;
  outcome: string;
  revision: number;
  created_at_ms: number;
}

export interface InstanceApiError {
  status: number;
  code: string;
  message: string;
}

function extractError(
  status: number,
  body: Record<string, unknown> | null,
  fallback: string,
): InstanceApiError {
  const e =
    body && typeof body.error === "object" && body.error !== null && !Array.isArray(body.error)
      ? (body.error as Record<string, unknown>)
      : null;
  return {
    status,
    code: typeof e?.code === "string" ? e.code : `http_${status}`,
    message: typeof e?.message === "string" ? e.message : fallback,
  };
}

async function getJson<T>(
  base: string,
  path: string,
  signal?: AbortSignal,
): Promise<{ ok: true; data: T } | { ok: false; error: InstanceApiError }> {
  const response = await transportFetch(apiUrl(base, path), {
    method: "GET",
    credentials: "include",
    cache: "no-store",
    headers: { Accept: "application/json" },
    signal: signal ?? AbortSignal.timeout(10000),
  });
  const body = await parseJsonSafe(response);
  if (!response.ok) {
    return { ok: false, error: extractError(response.status, body, `Request failed (${response.status})`) };
  }
  return { ok: true, data: (body ?? {}) as unknown as T };
}

async function postJson<T>(
  base: string,
  path: string,
  payload: Record<string, unknown>,
  signal?: AbortSignal,
): Promise<{ ok: true; data: T } | { ok: false; error: InstanceApiError; data: Record<string, unknown> | null }> {
  const response = await transportFetch(apiUrl(base, path), {
    method: "POST",
    credentials: "include",
    cache: "no-store",
    headers: { "Content-Type": "application/json", Accept: "application/json" },
    body: JSON.stringify(payload),
    signal: signal ?? AbortSignal.timeout(15000),
  });
  const body = await parseJsonSafe(response);
  if (!response.ok) {
    return {
      ok: false,
      error: extractError(response.status, body, `Request failed (${response.status})`),
      data: body,
    };
  }
  return { ok: true, data: (body ?? {}) as unknown as T };
}

export function fetchInstanceStatus(base: string, signal?: AbortSignal) {
  return getJson<InstanceStatusDto>(base, "/api/v1/instance/status", signal);
}

export function fetchInstanceSettings(base: string, signal?: AbortSignal) {
  return getJson<InstanceSettingsDto>(base, "/api/v1/instance/settings", signal);
}

export function updateInstanceSettings(
  base: string,
  payload: {
    operation_id: string;
    expected_revision: number;
    public_origin?: string;
    cookie_secure: boolean;
    oidc_client_id?: string;
    oidc_secret_mode?: "unchanged" | "replace" | "remove";
    oidc_client_secret?: string;
  },
) {
  return postJson<{
    ok: boolean;
    operation_id: string;
    revision: number;
    public_origin: string | null;
    cookie_secure: boolean;
    restart_required: boolean;
  }>(base, "/api/v1/instance/settings", payload);
}

export function retestInstanceStorage(
  base: string,
  payload: {
    postgres_url?: string;
    postgres_max_conns?: number;
    require_tls?: boolean;
  },
) {
  return postJson<{
    ok: boolean;
    binding_revision: number;
    classification: string;
    reachable: boolean;
    reason?: string | null;
  }>(base, "/api/v1/instance/storage/retest", payload);
}

export function repairInstanceStorage(
  base: string,
  payload: {
    operation_id: string;
    expected_binding_revision: number;
    postgres_url?: string;
    postgres_max_conns?: number;
    require_tls?: boolean;
  },
) {
  return postJson<{
    ok: boolean;
    operation_id: string;
    binding_revision: number;
    binding: InstanceBindingSummary;
    restart_required: boolean;
  }>(base, "/api/v1/instance/storage/repair", payload);
}

export function startInstanceOidcPolicyTest(
  base: string,
  payload: {
    expected_revision: number;
    claim_name: string;
    admin_groups: string[];
  },
) {
  return postJson<{
    authorize_url: string;
    policy_revision: number;
    issuer: string;
  }>(base, "/api/v1/instance/oidc-policy/test", payload);
}

export function replaceInstanceOidcPolicy(
  base: string,
  payload: {
    operation_id: string;
    expected_revision: number;
    evidence_id: string;
    claim_name: string;
    admin_groups: string[];
  },
) {
  return postJson<{
    ok: boolean;
    operation_id: string;
    revision: number;
    claim_name: string;
  }>(base, "/api/v1/instance/oidc-policy/replace", payload);
}

export function fetchInstanceReceipts(
  base: string,
  limit = 50,
  beforeSeq?: number,
  signal?: AbortSignal,
) {
  const qs = new URLSearchParams({ limit: String(limit) });
  if (beforeSeq !== undefined) qs.set("before_seq", String(beforeSeq));
  return getJson<{
    items: InstanceReceiptDto[];
    has_more: boolean;
    next_before_seq: number | null;
  }>(base, `/api/v1/instance/receipts?${qs.toString()}`, signal);
}

export interface InstanceOverviewDto {
  versions: {
    server_version: string;
    instance_schema_version: number;
  };
  business_availability: "ready" | "degraded" | "not_ready";
  restart_required: boolean;
  storage: {
    backend: string | null;
    bound: boolean;
  };
  resources: {
    providers_total: number;
    providers_active: number;
    has_default_provider: boolean;
    agents_total: number;
    agents_active: number;
    has_default_agent: boolean;
    web_entry_ready: boolean;
    sandbox_ready: boolean;
    plugins_ready: boolean;
  };
  sessions: {
    available: boolean;
    total: number | null;
    active: number | null;
    archived: number | null;
  };
  usage: {
    available: boolean;
    range: "24h" | "7d" | "30d";
    kpi: {
      requests: number;
      today_requests: number;
      retained_requests: number;
      usage: Record<string, { reported_total: number | null; reported_samples: number; unreported_samples: number }>;
    } | null;
  };
}

export interface InstanceLimitsDto {
  revision: number;
  updated_at_ms: number | null;
  applies_to: string;
  limits: Record<string, number>;
  defaults: Record<string, number>;
  hard_limits: Record<string, number>;
}

export function fetchInstanceOverview(
  base: string,
  range: "24h" | "7d" | "30d",
  signal?: AbortSignal,
) {
  const qs = new URLSearchParams({ range });
  return getJson<InstanceOverviewDto>(
    base,
    `/api/v1/instance/overview?${qs.toString()}`,
    signal,
  );
}

export function fetchInstanceLimits(base: string, signal?: AbortSignal) {
  return getJson<InstanceLimitsDto>(base, "/api/v1/instance/limits", signal);
}

export function updateInstanceLimits(
  base: string,
  payload: {
    operation_id: string;
    expected_revision: number;
    limits: Record<string, number>;
  },
) {
  return postJson<{
    ok: boolean;
    operation_id: string;
    revision: number;
    updated_at_ms: number;
    applies_to: string;
    limits: Record<string, number>;
    restart_required: boolean;
  }>(base, "/api/v1/instance/limits", payload);
}

export interface InstanceProviderSpecInput {
  protocol: string;
  auth: string;
  endpoint: string;
  model: string;
  timeout_ms?: number;
  max_request_bytes?: number | null;
  headers?: Record<string, string>;
  google_function_response_media?: boolean;
}

export interface InstanceProviderDto {
  provider_id: string;
  revision: number;
  status: "active" | "disabled" | string;
  is_default: boolean;
  protocol: string;
  auth: string;
  endpoint: string;
  model: string;
  timeout_ms: number;
  max_request_bytes: number | null;
  google_function_response_media: boolean;
  has_api_key: boolean;
  header_names: string[];
  updated_at_ms: number;
}

export function fetchInstanceProviders(base: string, signal?: AbortSignal) {
  return getJson<{
    items: InstanceProviderDto[];
    has_default: boolean;
    restart_required: boolean;
  }>(base, "/api/v1/instance/providers", signal);
}

export function testInstanceProvider(
  base: string,
  payload: {
    provider_id: string;
    spec: InstanceProviderSpecInput;
    api_key_mode?: "unchanged" | "replace" | "remove";
    api_key?: string;
  },
) {
  return postJson<{ ok: boolean; provider_id: string; validated: boolean }>(
    base,
    "/api/v1/instance/providers/test",
    payload,
  );
}

export function upsertInstanceProvider(
  base: string,
  payload: {
    operation_id: string;
    provider_id: string;
    expected_revision: number;
    spec: InstanceProviderSpecInput;
    preserve_headers?: boolean;
    api_key_mode?: "unchanged" | "replace" | "remove";
    api_key?: string;
    is_default: boolean;
  },
) {
  return postJson<{
    ok: boolean;
    operation_id: string;
    provider: InstanceProviderDto;
    restart_required: boolean;
  }>(base, "/api/v1/instance/providers", payload);
}

export function setDefaultInstanceProvider(
  base: string,
  providerId: string,
  payload: { operation_id: string; expected_revision: number },
) {
  return postJson<{
    ok: boolean;
    operation_id: string;
    provider: InstanceProviderDto;
    restart_required: boolean;
  }>(
    base,
    `/api/v1/instance/providers/${encodeURIComponent(providerId)}/default`,
    payload,
  );
}

export function retireInstanceProvider(
  base: string,
  providerId: string,
  payload: {
    operation_id: string;
    expected_revision: number;
    allow_clear_default?: boolean;
  },
) {
  return postJson<{
    ok: boolean;
    operation_id: string;
    provider: InstanceProviderDto;
    restart_required: boolean;
  }>(
    base,
    `/api/v1/instance/providers/${encodeURIComponent(providerId)}/retire`,
    payload,
  );
}

export function restoreInstanceProvider(
  base: string,
  providerId: string,
  payload: { operation_id: string; expected_revision: number },
) {
  return postJson<{
    ok: boolean;
    operation_id: string;
    provider: InstanceProviderDto;
    restart_required: boolean;
  }>(
    base,
    `/api/v1/instance/providers/${encodeURIComponent(providerId)}/restore`,
    payload,
  );
}

export interface InstanceAgentModeDto {
  agent: string;
  mode: string;
  role: string;
}

export interface InstanceAgentDto {
  agent_id: string;
  revision: number;
  status: "active" | "retired" | string;
  is_default: boolean;
  source_kind: "seed" | "upload" | string;
  sha256: string;
  display_name: string;
  abi_version: string | null;
  declared_imports: string[];
  modes: InstanceAgentModeDto[];
  updated_at_ms: number;
}

export function fetchInstanceAgents(base: string, signal?: AbortSignal) {
  return getJson<{ items: InstanceAgentDto[]; has_default: boolean }>(
    base,
    "/api/v1/instance/agents",
    signal,
  );
}

export async function uploadInstanceAgent(
  base: string,
  file: File,
  params: {
    operation_id: string;
    agent_id: string;
    expected_revision: number;
    replace_existing: boolean;
    is_default: boolean;
    allow_clear_default?: boolean;
    display_name?: string;
  },
): Promise<
  | { ok: true; data: { ok: boolean; operation_id: string; agent: InstanceAgentDto; restart_required: boolean } }
  | { ok: false; error: InstanceApiError }
> {
  const qs = new URLSearchParams({
    operation_id: params.operation_id,
    agent_id: params.agent_id,
    expected_revision: String(params.expected_revision),
    replace_existing: String(params.replace_existing),
    is_default: String(params.is_default),
  });
  if (params.allow_clear_default) qs.set("allow_clear_default", "true");
  if (params.display_name) qs.set("display_name", params.display_name);
  const response = await transportFetch(apiUrl(base, `/api/v1/instance/agents/upload?${qs.toString()}`), {
    method: "POST",
    credentials: "include",
    cache: "no-store",
    headers: { "Content-Type": "application/wasm", Accept: "application/json" },
    body: file,
    signal: AbortSignal.timeout(60000),
  });
  const body = await parseJsonSafe(response);
  if (!response.ok) {
    return {
      ok: false,
      error: extractError(response.status, body, `Request failed (${response.status})`),
    };
  }
  return {
    ok: true,
    data: (body ?? {}) as unknown as {
      ok: boolean;
      operation_id: string;
      agent: InstanceAgentDto;
      restart_required: boolean;
    },
  };
}

export function setDefaultInstanceAgent(
  base: string,
  agentId: string,
  payload: { operation_id: string; expected_revision: number },
) {
  return postJson<{
    ok: boolean;
    operation_id: string;
    agent: InstanceAgentDto;
    restart_required: boolean;
  }>(base, `/api/v1/instance/agents/${encodeURIComponent(agentId)}/default`, payload);
}

export function retireInstanceAgent(
  base: string,
  agentId: string,
  payload: { operation_id: string; expected_revision: number; allow_clear_default?: boolean },
) {
  return postJson<{
    ok: boolean;
    operation_id: string;
    agent: InstanceAgentDto;
    restart_required: boolean;
  }>(base, `/api/v1/instance/agents/${encodeURIComponent(agentId)}/retire`, payload);
}

export function restoreInstanceAgent(
  base: string,
  agentId: string,
  payload: { operation_id: string; expected_revision: number },
) {
  return postJson<{
    ok: boolean;
    operation_id: string;
    agent: InstanceAgentDto;
    restart_required: boolean;
  }>(base, `/api/v1/instance/agents/${encodeURIComponent(agentId)}/restore`, payload);
}
