import { diagnosticMessage, reportDiagnostic } from "./client/diagnostics";
import { useEffect, useRef, useState, type FormEvent } from "react";
import {
  ApiClient,
  isCrossOriginApiBase,
  resolveApiBase,
  saveConfiguredApiBase,
} from "./client/api";
import {
  authErrorMessage,
  claimAutomaticLogin,
  clearAutomaticLogin,
  hasAttemptedAutomaticLogin,
  loginUrl,
  navigateAuth,
  recordOAuthLoginAttempt,
} from "./client/auth";
import { BackendServerControl } from "./features/BackendServerControl";
import { pluginsDisabled } from "./client/build-identity";
import { t } from "./i18n";
import "./styles/auth-transition.css";
export { authErrorMessage } from "./client/auth";

/** Shared pure form for the dedicated route and effect-free fixture. */
export function LoginPageView({
  checking,
  error,
  devOidc = false,
  apiBase = resolveApiBase(),
  backendOpen = false,
  onToggleBackend,
  onSaveBackend,
  onResetBackend,
  onSubmit,
}: {
  checking: boolean;
  error: string;
  devOidc?: boolean;
  apiBase?: string;
  backendOpen?: boolean;
  onToggleBackend?: (open: boolean) => void;
  onSaveBackend?: (normalizedBase: string) => Promise<unknown> | void;
  onResetBackend?: () => Promise<unknown> | void;
  onSubmit?: (event: FormEvent<HTMLFormElement>) => void;
}) {
  return (
    <main
      className="auth-page"
      data-testid="auth-login-page"
      data-status={checking ? "checking" : "ready"}
      aria-labelledby="auth-login-heading"
    >
      <section className="auth-content">
        <div className="auth-wordmark">microcrab</div>
        <h1 id="auth-login-heading">{t("auth.login.title")}</h1>
        <p className="auth-description">{t("auth.login.body")}</p>
        {devOidc ? (
          <p
            className="inline-notice"
            role="note"
            data-tone="warn"
            data-testid="auth-dev-oidc-warning"
          >
            {t("auth.login.devWarning")}
          </p>
        ) : null}
        {error ? (
          <p className="auth-login-error" role="alert">
            {error}
          </p>
        ) : null}
        <form
          action={loginUrl(apiBase)}
          method="get"
          className="auth-login-form"
          onSubmit={onSubmit}
        >
          <div className="auth-actions">
            <button
              className="primary-btn"
              data-testid="auth-login-submit"
              disabled={checking}
              type="submit"
            >
              {checking ? t("auth.login.checking") : t("settingsDlg.login")}
            </button>
          </div>
        </form>
        <details
          className="auth-backend-details"
          open={backendOpen}
          onToggle={(event) =>
            onToggleBackend?.(event.currentTarget.open)
          }
        >
          <summary
            className="auth-backend-summary"
            data-testid="login-backend-toggle"
          >
            <span>{t("backendServer.disclosureTitle")}</span>
            <span className="auth-backend-current monospace-text">
              {new URL(apiBase).origin}
            </span>
          </summary>
          <div className="auth-backend-panel">
            <BackendServerControl
              mode="login"
              apiBase={apiBase}
              busy={checking}
              onSave={(next) => onSaveBackend?.(next)}
              onReset={() => onResetBackend?.()}
            />
          </div>
        </details>
      </section>
    </main>
  );
}

export function LoginPage() {
  const [apiBase, setApiBase] = useState(() => resolveApiBase());
  const [backendOpen, setBackendOpen] = useState(() =>
    isCrossOriginApiBase(apiBase),
  );
  const [checking, setChecking] = useState(true);
  const [devOidc, setDevOidc] = useState(false);
  const [error, setError] = useState(() => authErrorMessage(location.search));
  const alive = useRef(false);
  const probeTicket = useRef(0);
  const api = useRef<ApiClient | null>(null);
  if (!api.current) api.current = new ApiClient(apiBase);

  const probe = async (manual = false, allowAutoRedirect = true): Promise<boolean> => {
    const client = api.current!;
    const ticket = ++probeTicket.current;
    setChecking(true);
    try {
      const session = await client.browserSession();
      if (!alive.current || ticket !== probeTicket.current || client !== api.current)
        return false;
      setDevOidc(session.dev_oidc === true);
      const params = new URLSearchParams(location.search);
      if (session.authenticated) {
        clearAutomaticLogin(client.base);
        // Explicit logout must never silently sign back in, even if IdP logout
        // returned before another tab's cookie changed.
        if (!params.has("signed_out") || manual)
          location.replace(pluginsDisabled ? location.pathname : "/");
        else setChecking(false);
        return true;
      } else if (
        manual ||
        (allowAutoRedirect &&
          !params.has("auth_error") &&
          !params.has("signed_out") &&
          claimAutomaticLogin(client.base))
      ) {
        // Manual attempts always mark the durable oauth guard (overwriting any
        // prior "logout" suppression) so a cookie-blocked bounce shows guidance.
        if (manual) recordOAuthLoginAttempt(client.base);
        setError("");
        navigateAuth(client.base, loginUrl(client.base));
        return true;
      } else {
        if (
          isCrossOriginApiBase(client.base) &&
          !params.has("auth_error") &&
          !params.has("signed_out") &&
          hasAttemptedAutomaticLogin(client.base)
        ) {
          setError(t("auth.login.cookieBlocked"));
          setBackendOpen(true);
        }
        setChecking(false);
        return true;
      }
    } catch (failure) {
      if (alive.current && ticket === probeTicket.current && client === api.current) {
        reportDiagnostic("login", "browserSession", failure);
        setBackendOpen(true);
        setError(
          `${t("auth.login.unavailable")} ${diagnosticMessage(failure)}`,
        );
        setChecking(false);
      }
      return false;
    }
  };

  const applyBackend = async (raw: string | null) => {
    const next = saveConfiguredApiBase(raw);
    probeTicket.current++;
    api.current?.stop();
    api.current = new ApiClient(next);
    setApiBase(next);
    setError("");
    if (isCrossOriginApiBase(next)) setBackendOpen(true);
    const ok = await probe(false, false);
    return ok ? next : undefined;
  };

  useEffect(() => {
    alive.current = true;
    document.title = `${t("auth.login.title")} | microcrab`;
    void probe();
    const restored = (event: PageTransitionEvent) => {
      // Back restores this document with the spent durable guard intact.
      if (event.persisted) setChecking(false);
    };
    window.addEventListener("pageshow", restored);
    return () => {
      alive.current = false;
      probeTicket.current++;
      api.current?.stop();
      window.removeEventListener("pageshow", restored);
    };
  }, []);
  return (
    <LoginPageView
      checking={checking}
      error={error}
      devOidc={devOidc}
      apiBase={apiBase}
      backendOpen={backendOpen}
      onToggleBackend={setBackendOpen}
      onSaveBackend={(next) => applyBackend(next)}
      onResetBackend={() => applyBackend(null)}
      onSubmit={(event) => {
        event.preventDefault();
        void probe(true, false);
      }}
    />
  );
}
