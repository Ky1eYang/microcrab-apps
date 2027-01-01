import { isTauriDesktop } from "./transport";
import { reportDiagnostic } from "./diagnostics";
import { normalizeBaseUrl, resolveApiBase } from "./api/routes";
import { pluginsDisabled } from "./build-identity";
import { dashboardHash, parseDashboardPath } from "./dashboard-route";
import { t } from "../i18n";

export interface BrowserAuthSession {
  authenticated: boolean;
  dev_oidc?: boolean;
  effective_role?: {
    role: "admin" | "personal";
  };
  principal?: {
    owner: string;
    subject: string;
    display_name: string;
    expires_at: number;
  };
}
const RETURN_CONTEXT = "microcrab.auth-return.v1";
const MAX_RETURN_COMPOSER = 262144;
const MAX_RETURN_ROUTE = 2048;
// JSON may escape each source code unit as six characters (for example \u0000).
// Reserve bounded overhead for the exact owner, expiry and object field names.
const MAX_RETURN_RECORD = 6 * (MAX_RETURN_COMPOSER + MAX_RETURN_ROUTE) + 4096;
export interface AuthReturnContext {
  owner: string;
  route: string;
  composer: string;
  expires: number;
  apiBase: string;
}
/** One-use, tab-local navigation/draft context contains no credentials or history.
 * Restore only after verifying the current cookie's exact owner. */
export function rememberAuthReturn(
  owner: string,
  route: string,
  composer: string,
  apiBase = resolveApiBase(),
) {
  try {
    sessionStorage.setItem(
      RETURN_CONTEXT,
      JSON.stringify({
        owner,
        route: route.startsWith("#") || route === "" ? `/${route}` : route,
        composer: composer.slice(0, MAX_RETURN_COMPOSER),
        expires: Date.now() + 20 * 60 * 1000,
        apiBase: normalizeBaseUrl(apiBase),
      }),
    );
  } catch (error) {
    reportDiagnostic("storage", "rememberAuthReturn", error, undefined, "warn");
  }
}
function parseValidAuthReturn(
  raw: string | null,
  owner: string,
  apiBase: string,
  now = Date.now(),
): AuthReturnContext | null {
  if (!raw || raw.length > MAX_RETURN_RECORD) return null;
  const value: unknown = JSON.parse(raw);
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return null;
  }
  const record = value as Record<string, unknown>;
  const currentBase = normalizeBaseUrl(apiBase);
  if (
    record.owner !== owner ||
    record.apiBase !== currentBase ||
    typeof record.expires !== "number" ||
    !Number.isFinite(record.expires) ||
    record.expires <= now ||
    record.expires > now + 20 * 60 * 1000 ||
    !validAuthReturnRoute(record.route) ||
    typeof record.composer !== "string" ||
    record.composer.length > MAX_RETURN_COMPOSER
  ) {
    return null;
  }
  return record as unknown as AuthReturnContext;
}

export function hasAuthReturn(
  owner: string,
  apiBase = resolveApiBase(),
): boolean {
  try {
    return (
      parseValidAuthReturn(sessionStorage.getItem(RETURN_CONTEXT), owner, apiBase) !==
      null
    );
  } catch {
    return false;
  }
}

export function takeAuthReturn(
  owner: string,
  apiBase = resolveApiBase(),
): AuthReturnContext | null {
  try {
    const raw = sessionStorage.getItem(RETURN_CONTEXT);
    sessionStorage.removeItem(RETURN_CONTEXT);
    return parseValidAuthReturn(raw, owner, apiBase);
  } catch (error) {
    reportDiagnostic("storage", "takeAuthReturn", error, undefined, "warn");
    return null;
  }
}

const DASHBOARD_RETURN_ALIASES = new Set([
  "dashboard",
  "admin",
  "dashboard/overview",
  "dashboard/cache",
  "dashboard/instance",
  "dashboard/settings",
  "dashboard/settings/agents",
]);

function validDashboardReturnSegment(segment: string): boolean {
  const clean = segment.replace(/\/$/, "");
  if (DASHBOARD_RETURN_ALIASES.has(clean)) return true;
  if (!clean.startsWith("dashboard/")) return false;
  const parsed = parseDashboardPath(clean);
  if (!parsed) return false;
  const canonical = dashboardHash(parsed.tab, {
    subTab: parsed.subTab,
    settings: parsed.settings,
  }).slice(2);
  return clean === canonical;
}

/** Only application routes can be restored; never OAuth callbacks or external URLs. */
export function validAuthReturnRoute(value: unknown): value is string {
  if (
    typeof value !== "string" ||
    value.length > MAX_RETURN_ROUTE ||
    !value.startsWith("/") ||
    value.startsWith("//") ||
    /[\\\u0000-\u0020]/.test(value)
  )
    return false;
  const route =
    /^(?:\/?|(?:session|s)\/[^/?#]+(?:\/sub\/[^/?#]+)?|(?:session\/[^/?#]+\/)?plugins(?:\/[^/?#]+)?)\/?$/;
  const [pathname, hash, extra] = value.split("#");
  if (extra !== undefined) return false;
  const pathSeg = pathname.slice(1);
  if (!route.test(pathSeg) && !validDashboardReturnSegment(pathSeg)) return false;
  if (hash === undefined) return true;
  const hashSeg = hash.replace(/^\//, "");
  return route.test(hashSeg) || validDashboardReturnSegment(hashSeg);
}

/** The dedicated page owns probes, automatic OAuth attempts and retry UI. */
export function navigateLoginPage(_base: string, search = "") {
  if (isTauriDesktop()) {
    window.dispatchEvent(new CustomEvent("microcrab-desktop-auth-required", { detail: { search } }));
    return;
  }
  const target = pluginsDisabled
    ? new URL(location.pathname, location.origin)
    : new URL("/login", location.origin);
  if (target.origin !== location.origin)
    throw Error("Invalid login page origin");
  if (pluginsDisabled) target.searchParams.set("view", "login");
  const params = new URLSearchParams(search);
  if (params.has("auth_error"))
    target.searchParams.set("auth_error", params.get("auth_error") ?? "");
  if (params.has("signed_out")) target.searchParams.set("signed_out", "1");
  window.location.replace(target.toString());
}

/** Build the server authentication start URL, including return_origin when cross-origin. */
export function loginUrl(
  base: string,
  returnOrigin = typeof location === "undefined" ? undefined : location.origin,
): string {
  const target = new URL("/api/auth/login", base);
  if (returnOrigin && target.origin !== returnOrigin)
    target.searchParams.set("return_origin", returnOrigin);
  return target.toString();
}

/** Authentication redirects stay on the configured server origin. */
export function navigateAuth(base: string, destination: string) {
  const target = new URL(destination, base);
  if (
    target.origin !== new URL(base).origin ||
    !target.pathname.startsWith("/api/auth/")
  )
    throw Error("Invalid authentication destination");
  window.location.assign(target.toString());
}

/** Callback codes are deliberately vocabulary-limited; never render provider details. */
export function authErrorMessage(search: string): string {
  const params = new URLSearchParams(search);
  if (!params.has("auth_error")) return "";
  const code = params.get("auth_error");
  if (code === "access_denied") return t("auth.error.denied");
  if (code === "login_required" || code === "interaction_required")
    return t("auth.error.loginRequired");
  if (code === "temporarily_unavailable" || code === "server_error")
    return t("auth.error.unavailable");
  if (
    code &&
    [
      "invalid_request",
      "invalid_scope",
      "unauthorized_client",
      "unsupported_response_type",
      "consent_required",
      "account_selection_required",
      "authentication_failed",
      "login_cookie_missing",
      "login_expired",
      "state_mismatch",
      "issuer_mismatch",
      "configuration_missing",
      "token_exchange_failed",
    ].includes(code)
  )
    return t(`auth.error.${code}`);
  return t("auth.error.failed");
}

// Per-tab, per-server, versioned attempt marker. Written BEFORE leaving the
// document, survives reload/Back and an unauthenticated IdP bounce. It is not
// a credential or a timer: only a verified session rearms automatic sign-in.
function autoLoginKey(base: string) {
  return `microcrab.auth.auto-login.v1:${new URL(base).origin}`;
}
export function claimAutomaticLogin(base: string): boolean {
  try {
    const key = autoLoginKey(base);
    if (sessionStorage.getItem(key) !== null) return false;
    sessionStorage.setItem(key, "oauth");
    return true;
  } catch (error) {
    reportDiagnostic(
      "storage",
      "claimAutomaticLogin",
      error,
      undefined,
      "warn",
    );
    // Without durable storage we cannot promise loop prevention. Fail closed
    // to the existing manual Login, not an unsafe memory-only redirect.
    return false;
  }
}
export function suppressAutomaticLogin(base: string) {
  try {
    sessionStorage.setItem(autoLoginKey(base), "logout");
  } catch (error) {
    reportDiagnostic(
      "storage",
      "suppressAutomaticLogin",
      error,
      undefined,
      "warn",
    );
  }
}
export function recordOAuthLoginAttempt(base: string) {
  try {
    sessionStorage.setItem(autoLoginKey(base), "oauth");
  } catch (error) {
    reportDiagnostic(
      "storage",
      "recordOAuthLoginAttempt",
      error,
      undefined,
      "warn",
    );
  }
}
export function hasAttemptedAutomaticLogin(base: string): boolean {
  try {
    return sessionStorage.getItem(autoLoginKey(base)) === "oauth";
  } catch {
    return false;
  }
}
export function clearAutomaticLogin(base: string) {
  try {
    sessionStorage.removeItem(autoLoginKey(base));
  } catch (error) {
    reportDiagnostic(
      "storage",
      "clearAutomaticLogin",
      error,
      undefined,
      "warn",
    );
  }
}
