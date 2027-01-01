import { useState } from "react";
import { t } from "../../i18n";
import type { ServerAuthState, ServerProfile } from "./bridge";

interface Props {
  server: ServerProfile;
  authState: ServerAuthState;
  onStartLogin: (openBrowser: boolean) => Promise<void>;
  onCancelLogin: () => Promise<void>;
  onEnterSession: () => void;
  onBack: () => void;
}

export function DesktopLoginPanel({
  server,
  authState,
  onStartLogin,
  onCancelLogin,
  onEnterSession,
  onBack,
}: Props) {
  const [copied, setCopied] = useState(false);

  const handleCopy = async (url?: string) => {
    const link = url ?? server.origin;
    try {
      await navigator.clipboard.writeText(link);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 2000);
    } catch {
      // Clipboard may be unavailable in headless environments
    }
  };

  return (
    <section className="mc-desk-login" aria-label={t("desktop.login.06a.title")}>
      <div className="mc-desk-login-header">
        <div className="mc-desk-login-server">{server.label}</div>
        <div className="mc-desk-muted">{server.origin}</div>
      </div>

      {authState.kind === "signed_out" && (
        <div className="mc-desk-login-card" data-login-state="06a">
          <h2>{t("desktop.login.06a.title")}</h2>
          <p className="mc-desk-muted">{t("desktop.login.06a.desc")}</p>
          <div className="mc-desk-actions">
            <button
              type="button"
              className="mc-desk-btn-primary"
              onClick={() => void onStartLogin(true)}
            >
              {t("desktop.login.06a.primary")}
            </button>
            <button
              type="button"
              className="mc-desk-btn"
              onClick={() => void onStartLogin(false)}
            >
              {copied ? t("desktop.login.copied") : t("desktop.login.copyLink")}
            </button>
          </div>
          <p className="mc-desk-hint">{t("desktop.login.copyHint")}</p>
        </div>
      )}

      {authState.kind === "waiting_browser" && (
        <div className="mc-desk-login-card" data-login-state="06b">
          <h2>{t("desktop.login.06b.title")}</h2>
          <p className="mc-desk-muted">{t("desktop.login.06b.desc")}</p>
          <div className="mc-desk-actions">
            <button
              type="button"
              className="mc-desk-btn-primary"
              onClick={() => void onStartLogin(true)}
            >
              {t("desktop.login.06b.reopen")}
            </button>
            <button
              type="button"
              className="mc-desk-btn"
              onClick={() => void handleCopy(authState.authorize_url)}
            >
              {copied ? t("desktop.login.copied") : t("desktop.login.copyLink")}
            </button>
            <button
              type="button"
              className="mc-desk-btn"
              onClick={() => void onCancelLogin()}
            >
              {t("desktop.login.06b.cancel")}
            </button>
          </div>
          <p className="mc-desk-hint">{t("desktop.login.copyHint")}</p>
        </div>
      )}

      {authState.kind === "signed_in" && (
        <div className="mc-desk-login-card" data-login-state="06c">
          <h2>{t("desktop.login.06c.title")}</h2>
          <p className="mc-desk-success-text">
            {authState.display_name} · {t("desktop.login.06c.valid")}
          </p>
          <div className="mc-desk-actions">
            <button type="button" className="mc-desk-btn-primary" onClick={onEnterSession}>
              {t("desktop.login.06c.enter")}
            </button>
          </div>
        </div>
      )}

      {authState.kind === "failed" && (
        <div className="mc-desk-login-card" data-login-state="06d">
          <h2>{t("desktop.login.06d.title")}</h2>
          <p className="mc-desk-danger-text">{authState.reason}</p>
          <p className="mc-desk-muted">{t("desktop.login.06d.noCreds")}</p>
          <div className="mc-desk-actions">
            <button
              type="button"
              className="mc-desk-btn-primary"
              onClick={() => void onStartLogin(true)}
            >
              {t("desktop.login.06d.retry")}
            </button>
            <button type="button" className="mc-desk-btn" onClick={onBack}>
              {t("desktop.login.06d.back")}
            </button>
          </div>
        </div>
      )}

      {authState.kind === "expired" && (
        <div className="mc-desk-login-card" data-login-state="06e">
          <h2>{t("desktop.login.06e.title")}</h2>
          <p className="mc-desk-warning-text">{t("desktop.login.06e.desc")}</p>
          <div className="mc-desk-actions">
            <button
              type="button"
              className="mc-desk-btn-primary"
              onClick={() => void onStartLogin(true)}
            >
              {t("desktop.login.06e.relogin")}
            </button>
            <button type="button" className="mc-desk-btn" onClick={onBack}>
              {t("desktop.login.06e.later")}
            </button>
          </div>
        </div>
      )}
    </section>
  );
}
