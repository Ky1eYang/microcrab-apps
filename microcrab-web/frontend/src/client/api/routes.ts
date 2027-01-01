import { t } from "../../i18n";
import { DESKTOP_LOCAL_API_BASE, getDesktopTransportBinding, isTauriDesktop } from "../transport";
import type { HostDescriptor } from "../host";
import type { NativeHostStateDetails, NativeOwnerEvent } from "../types";

export const BACKEND_ORIGIN_STORAGE_KEY = "microcrab.backend-origin.v1";

export function normalizeBaseUrl(raw: string) {
  const trimmed = raw.trim();
  if (!trimmed)
    throw Error(
      "Use an HTTP(S) server origin without credentials or query parameters",
    );
  const url = new URL(
    trimmed.includes("://") ? trimmed : `http://${trimmed}`,
  );
  if (
    !["http:", "https:"].includes(url.protocol) ||
    url.username ||
    url.password ||
    url.search ||
    url.hash ||
    (url.pathname && url.pathname !== "/")
  )
    throw Error(
      "Use an HTTP(S) server origin without credentials or query parameters",
    );
  return `${url.origin}/`;
}

export function defaultApiBase() {
  if (isTauriDesktop()) {
    return getDesktopTransportBinding()?.base ?? DESKTOP_LOCAL_API_BASE;
  }
  return typeof location === "undefined"
    ? "http://127.0.0.1:4096/"
    : normalizeBaseUrl(location.origin);
}

export function readConfiguredApiBase(): string | null {
  try {
    const stored = localStorage.getItem(BACKEND_ORIGIN_STORAGE_KEY);
    return stored ? normalizeBaseUrl(stored) : null;
  } catch {
    return null;
  }
}

export function saveConfiguredApiBase(raw: string | null): string {
  const fallback = defaultApiBase();
  const normalized = raw === null ? fallback : normalizeBaseUrl(raw);
  const stored = normalized === fallback ? null : normalized;
  try {
    if (stored === null) localStorage.removeItem(BACKEND_ORIGIN_STORAGE_KEY);
    else localStorage.setItem(BACKEND_ORIGIN_STORAGE_KEY, stored);
    if (localStorage.getItem(BACKEND_ORIGIN_STORAGE_KEY) === stored) return normalized;
  } catch {
    // A browser may disallow storage even when the origin is valid.
  }
  throw Error(t("backendServer.storageFailed"));
}

export function resolveApiBase() {
  if (isTauriDesktop()) return defaultApiBase();
  return readConfiguredApiBase() ?? defaultApiBase();
}

export function isCrossOriginApiBase(
  base: string,
  pageOrigin = typeof location === "undefined" ? undefined : location.origin,
): boolean {
  if (!pageOrigin) return false;
  try {
    return new URL(base).origin !== pageOrigin;
  } catch {
    return false;
  }
}

/** Only absolute http(s) end-session URLs are followed. */
export function logoutRedirect(value: unknown): string | undefined {
  if (typeof value !== "string") return undefined;
  try {
    const url = new URL(value);
    return url.protocol === "https:" || url.protocol === "http:"
      ? url.toString()
      : undefined;
  } catch {
    return undefined;
  }
}

export interface Pending {
  resolve: (value: any) => void;
  reject: (error: Error) => void;
  cancelDeadline?: () => void;
  mutation: boolean;
}

export interface Handlers {
  open?: () => void;
  close?: () => void;
  error?: (error: Error) => void;
  authRequired?: () => void;
  event?: (event: NativeOwnerEvent) => void;
}

export const MAX_PENDING = 64;

/** Methods owned by the selected Session's socket. The path is their session
 * authority, so no command carries a session id. */
export const SESSION_METHODS = new Set([
  "display.blocks",
  "session.blocks",
  "session.interrupt",
  "turn.submit",
  "turn.queue",
  "turn.steer",
  "turn.retry",
  "inbox.update",
  "inbox.remove",
  "inbox.resume",
  "permission.reply",
  "round_limit.reply",
  "client_tools.bind",
  "client_tools.result",
  "client_tools.unbind",
  "client_tools.prepare",
  "client_tools.output",
  "client_tools.arguments",
  "client_tools.secret",
  "client_tools.secret_operation",
  "client_tools.decision",
  "executions.read",
  "executions.cancel",
  "session.slash",
]);

export interface SessionTransport {
  readonly sessionId: string | null;
  awaitVaultUnlock?: (timeoutMs?: number) => Promise<void>;
  command<T>(
    method: string,
    params: Record<string, unknown>,
    timeout: number,
    requestId: string,
    mutation: boolean,
  ): Promise<T>;
}

export const HTTP_QUERIES: Record<string, string> = {
  "server.capabilities": "capabilities",
  "identity.current": "identity",
  "project.list": "projects",
  "model.list": "models",
  "settings.get": "settings",
  "provider.list": "providers",
  "model.metadata": "models/metadata",
  "session.list": "sessions",
};

// Session reads that the WebSocket attachment does not deliver. Snapshot,
// history pages and pending requests are Session-socket-only (open /
// session.blocks); settings and lifecycle mutations stay on HTTP.
export const SESSION_QUERIES: Record<string, string> = {
  "session.children": "/children",
  "permission.get": "/permission",
  "workspace.files": "/workspace/files",
  "state.get": "/state",
  "state.metadata": "/state/metadata",
  "state.inspection": "/state/inspection",
  "session.settings.get": "/settings",
  "executions.list": "/executions",
  "client_tools.calls": "/client-tools/calls",
};

export const SESSION_MUTATIONS: Record<string, [string, string]> = {
  "session.variables.patch": ["PATCH", "/variables"],
  "session.fork": ["POST", "/fork"],
  "session.open": ["PUT", "/runtime"],
  "session.close": ["DELETE", "/runtime"],
  "session.rename": ["PATCH", ""],
  "session.archive": ["POST", "/archive"],
  "session.delete": ["DELETE", ""],
  "session.set_mode": ["PUT", "/mode"],
  "session.set_model": ["PUT", "/model"],
  "permission.set": ["PUT", "/permission"],
  "session.settings.set": ["PUT", "/settings"],
  "session.references.refresh": ["POST", "/references/refresh"],
  "session.compact": ["POST", "/compact"],
  "session.retry_agent_init": ["POST", "/agent-init/retry"],
  "session.retry_auto_compaction": ["POST", "/auto-compaction/retry"],
  "history.travel": ["POST", "/history/travel"],
  "checkpoint.create": ["POST", "/checkpoints"],
  "audit.requests": ["POST", "/audit/requests"],
  "display.observations": ["POST", "/display/observations/query"],
};

export const MUTATIONS = new Set([
  "session.variables.patch",
  "model.metadata.refresh",
  "permission.reply",
  "round_limit.reply",
  "session.create",
  "session.fork",
  "session.rename",
  "session.archive",
  "session.delete",
  "session.close",
  "session.open",
  "turn.submit",
  "turn.retry",
  "turn.queue",
  "turn.steer",
  "session.interrupt",
  "session.compact",
  "session.slash",
  "session.retry_agent_init",
  "session.retry_auto_compaction",
  "history.travel",
  "inbox.update",
  "inbox.remove",
  "inbox.resume",
  "checkpoint.create",
  "permission.set",
  "session.set_mode",
  "session.set_model",
  "executions.cancel",
  "client_tools.result",
  "client_tools.prepare",
  "client_tools.secret",
  "host.relay_attach",
]);

export function commandTimeout(method: string): number {
  if (method === "session.open" || method === "session.retry_agent_init")
    // Allow for Guest preparation and lifecycle work during activation.
    return 150000;
  return [
    "model.metadata.refresh",
    "session.create",
    "session.fork",
    "agent.catalog",
    "host.relay_attach",
  ].includes(method)
    ? 60000
    : 15000;
}

export type HostLifecycleTrigger =
  | "resume_project:bootstrap"
  | "resume_project:attach"
  | "resume_project:select_project"
  | "resume_project:create_session"
  | "action:connect_host"
  | "action:disconnect_host"
  | "action:logout"
  | "action:refresh_host"
  | "relay_lost"
  | "connect_error_cleanup";

export interface HostRelayRelease {
  relay_id: string;
  relay_generation: string;
}

export interface HostAttachResult {
  descriptor: HostDescriptor;
  connection_generation?: string | null;
  observed_existing?: boolean;
  transport?: "grpc" | "outbound_wss" | "ssh";
  relay_release?: HostRelayRelease;
  ready?: boolean;
  connected?: boolean;
  readiness?: NativeHostStateDetails["readiness"];
  reconciliation_error?: NativeHostStateDetails["reconciliation_error"];
}

export type HttpCall = <T>(
  url: string,
  method: string,
  body: string | File | undefined,
  timeout: number | undefined,
  contentType?: string,
  requestId?: string,
  trigger?: HostLifecycleTrigger,
  signal?: AbortSignal,
  binary?: boolean,
  executorLease?: string,
  sensitive?: boolean,
  readOnlyRequest?: boolean,
  decodeSuccess?: (
    text: string,
    signal: AbortSignal,
    headers: Headers,
  ) => Promise<T> | T,
  acceptHeader?: string,
) => Promise<T>;

export function relayReleaseWitness(value: unknown): HostRelayRelease | null {
  if (!value || typeof value !== "object") return null;
  const candidate = value as HostRelayRelease;
  if (
    typeof candidate.relay_id !== "string" ||
    !/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(
      candidate.relay_id,
    ) ||
    typeof candidate.relay_generation !== "string" ||
    !/^(0|[1-9][0-9]{0,19})$/.test(candidate.relay_generation) ||
    BigInt(candidate.relay_generation) > 18446744073709551615n
  )
    return null;
  return {
    relay_id: candidate.relay_id,
    relay_generation: candidate.relay_generation,
  };
}
