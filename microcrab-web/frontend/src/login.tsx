import { diagnosticMessage, reportDiagnostic } from "./client/diagnostics";
import { lazy, Suspense, useEffect, useId, useRef, useState, type FormEvent } from "react";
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
import {
  fetchSetupStatus,
  isAdminSetupResumable,
  isPlainLanHttp,
  localLogin,
  type SetupStatusResponse,
} from "./client/setup";
import { BackendServerControl } from "./features/BackendServerControl";
import { pluginsDisabled } from "./client/build-identity";
import { t } from "./i18n";
import "./styles/auth-transition.css";
export { authErrorMessage } from "./client/auth";

const SetupWizard = lazy(() =>
  import("./setup").then((m) => ({ default: m.SetupWizard })),
);

/** Shared pure form for the dedicated route and effect-free fixture. */
export function LoginPageView({
  checking,
  error,
  devOidc = false,
  apiBase = resolveApiBase(),
  backendOpen = false,
  localMode = false,
  lanHttp = false,
  setupNotice = "",
  onToggleBackend,
  onSaveBackend,
  onResetBackend,
  onSubmit,
  onLocalSubmit,
}: {
  checking: boolean;
  error: string;
  devOidc?: boolean;
  apiBase?: string;
  backendOpen?: boolean;
  localMode?: boolean;
  lanHttp?: boolean;
  setupNotice?: string;
  onToggleBackend?: (open: boolean) => void;
  onSaveBackend?: (normalizedBase: string) => Promise<unknown> | void;
  onResetBackend?: () => Promise<unknown> | void;
  onSubmit?: (event: FormEvent<HTMLFormElement>) => void;
  onLocalSubmit?: (username: string, password: string) => Promise<void> | void;
}) {
  const formId = useId();
  const [username, setUsername] = useState("");
  const [showPassword, setShowPassword] = useState(false);
  const passwordRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    return () => {
      if (passwordRef.current) passwordRef.current.value = "";
    };
  }, []);

  return (
    <main
      className="auth-page"
      data-testid="auth-login-page"
      data-status={checking ? "checking" : "ready"}
      data-mode={localMode ? "local" : "oidc"}
      aria-labelledby="auth-login-heading"
    >
      <section className="auth-content">
        <div className="auth-wordmark">microcrab</div>
        <h1 id="auth-login-heading">{t("auth.login.title")}</h1>
        <p className="auth-description">{t("auth.login.body")}</p>
        {setupNotice ? (
          <p className="inline-notice" role="status" data-testid="auth-setup-notice">
            {setupNotice}
          </p>
        ) : null}
        {lanHttp ? (
          <p
            className="inline-notice"
            role="note"
            data-tone="warn"
            data-testid="auth-lan-http-warning"
          >
            {t("auth.lanHttpNotice")}
          </p>
        ) : null}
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
        {localMode ? (
          <form
            method="post"
            className="auth-login-form setup-form"
            data-testid="auth-local-login-form"
            onSubmit={(event) => {
              event.preventDefault();
              const pw = passwordRef.current?.value ?? "";
              if (passwordRef.current) passwordRef.current.value = "";
              setShowPassword(false);
              void onLocalSubmit?.(username.trim(), pw);
            }}
          >
            <div className="setup-field">
              <label htmlFor={`${formId}-user`}>{t("auth.local.username")}</label>
              <input
                id={`${formId}-user`}
                name="username"
                type="text"
                value={username}
                onChange={(e) => setUsername(e.target.value)}
                autoComplete="username"
                autoCorrect="off"
                autoCapitalize="none"
                spellCheck={false}
                required
              />
            </div>
            <div className="setup-field">
              <label htmlFor={`${formId}-pw`}>{t("auth.local.password")}</label>
              <div className="setup-password-row">
                <input
                  ref={passwordRef}
                  id={`${formId}-pw`}
                  name="password"
                  type={showPassword ? "text" : "password"}
                  autoComplete="current-password"
                  required
                />
                <button
                  type="button"
                  className="secondary-btn"
                  aria-pressed={showPassword}
                  onClick={() => setShowPassword((v) => !v)}
                >
                  {showPassword ? t("setup.secret.hide") : t("setup.secret.show")}
                </button>
              </div>
            </div>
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
        ) : (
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
        )}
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
  const [setupStatus, setSetupStatus] = useState<SetupStatusResponse | null>(null);
  const [showWizard, setShowWizard] = useState(false);
  const [setupNotice, setSetupNotice] = useState("");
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
      const params = new URLSearchParams(location.search);
      const signedOutHold = params.has("signed_out") && !manual;
      // Explicit managed setup check: only an explicit 200 JSON draft/configuring/applying
      // response activates SetupWizard. Errors, 404s, and outages keep normal login.
      const managed = await fetchSetupStatus(client.base);
      if (!alive.current || ticket !== probeTicket.current || client !== api.current)
        return false;
      setSetupStatus(managed);
      if (managed?.phase === "draft") {
        setShowWizard(true);
        setChecking(false);
        return true;
      }
      if (!signedOutHold && isAdminSetupResumable(managed)) {
        setShowWizard(true);
        setChecking(false);
        return true;
      }
      setShowWizard(false);
      if (
        managed &&
        (managed.phase === "configuring" || managed.phase === "applying") &&
        !managed.draft
      ) {
        setSetupNotice(t("auth.login.resumeSetupRequired"));
      } else {
        setSetupNotice("");
      }

      const isLocalAuthority = managed?.authority_kind === "local";
      const session = await client.browserSession();
      if (!alive.current || ticket !== probeTicket.current || client !== api.current)
        return false;
      setDevOidc(session.dev_oidc === true);
      if (session.authenticated) {
        clearAutomaticLogin(client.base);
        // Explicit logout must never silently sign back in, even if IdP logout
        // returned before another tab's cookie changed.
        if (signedOutHold) {
          setChecking(false);
          return true;
        }
        if (
          session.effective_role?.role === "admin" &&
          managed &&
          (managed.phase === "configuring" || managed.phase === "applying") &&
          !managed.draft
        ) {
          const refreshed = await fetchSetupStatus(client.base);
          if (!alive.current || ticket !== probeTicket.current || client !== api.current)
            return false;
          if (isAdminSetupResumable(refreshed)) {
            setSetupStatus(refreshed);
            setShowWizard(true);
            setChecking(false);
            return true;
          }
        }
        location.replace(pluginsDisabled ? location.pathname : "/");
        return true;
      } else if (isLocalAuthority) {
        setChecking(false);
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
  const handleLocalLogin = async (username: string, password: string) => {
    setChecking(true);
    setError("");
    try {
      const desktopState = new URLSearchParams(location.search).get("desktop_state") ?? undefined;
      const res = await localLogin(apiBase, username, password, desktopState);
      if (!res.ok) {
        setError(res.error.message || t("auth.local.invalidCredentials"));
        setChecking(false);
        return;
      }
      if (res.desktopRedirect) {
        location.assign(res.desktopRedirect);
        return;
      }
      clearAutomaticLogin(apiBase);
      const managed = await fetchSetupStatus(apiBase);
      if (isAdminSetupResumable(managed)) {
        setSetupStatus(managed);
        setShowWizard(true);
        setChecking(false);
        return;
      }
      location.replace(pluginsDisabled ? location.pathname : "/");
    } catch {
      setError(t("auth.login.unavailable"));
      setChecking(false);
    }
  };

  if (showWizard && setupStatus) {
    return (
      <Suspense fallback={null}>
        <SetupWizard
          apiBase={apiBase}
          initialStatus={setupStatus}
          onRequireLogin={(reason) => {
            setShowWizard(false);
            setSetupNotice(
              reason === "oidc_requires_login"
                ? t("setup.oidc.committedLoginNotice")
                : t("auth.login.resumeSetupRequired"),
            );
            void probe(false, false);
          }}
          onComplete={() => {
            location.replace(pluginsDisabled ? location.pathname : "/");
          }}
        />
      </Suspense>
    );
  }

  return (
    <LoginPageView
      checking={checking}
      error={error}
      devOidc={devOidc}
      apiBase={apiBase}
      backendOpen={backendOpen}
      localMode={setupStatus?.authority_kind === "local"}
      lanHttp={isPlainLanHttp(apiBase)}
      setupNotice={setupNotice}
      onToggleBackend={setBackendOpen}
      onSaveBackend={(next) => applyBackend(next)}
      onResetBackend={() => applyBackend(null)}
      onSubmit={(event) => {
        event.preventDefault();
        void probe(true, false);
      }}
      onLocalSubmit={handleLocalLogin}
    />
  );
}
