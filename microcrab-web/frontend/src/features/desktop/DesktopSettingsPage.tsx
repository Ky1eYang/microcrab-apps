import { useState } from "react";
import { t } from "../../i18n";
import { DesktopDaemonPanel, daemonStatusText } from "./DesktopDaemonPanel";
import {
  desktopBridge,
  type ConnectionTestResult,
  type DesktopSnapshot,
  type ServerAuthState,
  type ServerProfile,
  type WorkMode,
} from "./bridge";

interface Props {
  snapshot: DesktopSnapshot;
  runningTasksCount: number;
  onRefresh: () => Promise<void>;
  onOpenServerLogin: (serverId: string) => void;
}

function authStatusLabel(state?: ServerAuthState): string {
  switch (state?.kind) {
    case "signed_in":
      return t("desktop.status.signedIn");
    case "waiting_browser":
      return t("desktop.status.waitingLogin");
    case "expired":
      return t("desktop.status.sessionExpired");
    case "failed":
      return t("desktop.status.disconnected");
    default:
      return t("desktop.status.needsLogin");
  }
}

export function DesktopSettingsPage({
  snapshot,
  runningTasksCount,
  onRefresh,
  onOpenServerLogin,
}: Props) {
  const [pendingMode, setPendingMode] = useState<WorkMode | null>(null);
  const [switchError, setSwitchError] = useState<{
    target: WorkMode;
    previous: WorkMode;
    message: string;
  } | null>(null);

  const [editing, setEditing] = useState<ServerProfile | null>(null);
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [testResults, setTestResults] = useState<Record<string, ConnectionTestResult | "testing">>({});

  const [switching, setSwitching] = useState(false);
  const runningTasks = runningTasksCount + (snapshot.daemon?.runningTasks ?? 0);

  const commitModeSwitch = async (target: WorkMode, previous: WorkMode, confirmed = false) => {
    setSwitching(true);
    try {
      setSwitchError(null);
      await desktopBridge.setWorkMode(target, confirmed);
      await onRefresh();
    } catch (err) {
      setSwitchError({
        target,
        previous,
        message: err instanceof Error ? err.message : String(err),
      });
      if (String(err).includes("confirmation_required")) {
        setSwitchError(null);
        setPendingMode(target);
      }
      await onRefresh();
    } finally {
      setSwitching(false);
    }
  };

  const requestModeSwitch = (target: WorkMode) => {
    if (target === snapshot.workMode || switching) return;
    if (runningTasks > 0) {
      setPendingMode(target);
      return;
    }
    void commitModeSwitch(target, snapshot.workMode, false);
  };

  const handleSaveServer = async () => {
    if (!editing || !editing.label.trim() || !editing.origin.trim()) return;
    await desktopBridge.upsertServer({
      id: editing.id || `srv-${Date.now()}`,
      label: editing.label.trim(),
      origin: editing.origin.trim().replace(/\/+$/, ""),
      customOrigin: editing.customOrigin?.trim() || null,
      certSha256Pin: editing.certSha256Pin?.trim() || null,
    });
    setEditing(null);
    setShowAdvanced(false);
    await onRefresh();
  };

  const handleTest = async (server: ServerProfile) => {
    setTestResults((prev) => ({ ...prev, [server.id]: "testing" }));
    const res = await desktopBridge.testConnection(server.origin);
    setTestResults((prev) => ({ ...prev, [server.id]: res }));
  };

  return (
    <div className="mc-desk-settings" data-testid="desktop-settings-page">
      <header className="mc-desk-settings-header">
        <h1>{t("desktop.settings.title")}</h1>
        <p className="mc-desk-muted">{t("desktop.settings.subtitle")}</p>
      </header>

      {snapshot.keychainStatus.status === "unavailable" && (
        <div className="mc-desk-banner" role="status">
          <div className="mc-desk-banner-title">{t("desktop.keychain.unavailableTitle")}</div>
          <p className="mc-desk-muted">
            {snapshot.memoryOnlyConsented
              ? t("desktop.keychain.memoryActive")
              : t("desktop.keychain.unavailableBody")}
          </p>
          {!snapshot.memoryOnlyConsented && (
            <button
              type="button"
              className="mc-desk-btn-primary"
              onClick={async () => {
                await desktopBridge.acceptMemoryOnlySecrets();
                await onRefresh();
              }}
            >
              {t("desktop.keychain.acceptMemoryOnly")}
            </button>
          )}
        </div>
      )}

      {switchError && (
        <div className="mc-desk-banner mc-desk-banner-danger" role="alert">
          <div className="mc-desk-banner-title">{t("desktop.settings.switchFailedTitle")}</div>
          <p>{switchError.message}</p>
          <div className="mc-desk-actions">
            <button
              type="button"
              className="mc-desk-btn-primary"
              onClick={() => void commitModeSwitch(switchError.target, switchError.previous)}
            >
              {t("desktop.settings.switchRetry")}
            </button>
            <button
              type="button"
              className="mc-desk-btn"
              onClick={() => void commitModeSwitch(switchError.previous, switchError.target)}
            >
              {t("desktop.settings.switchRevert")}
            </button>
          </div>
        </div>
      )}

      <section className="mc-desk-section">
        <h2>{t("desktop.settings.workMode")}</h2>
        <div className="mc-desk-mode-list" role="radiogroup" aria-label={t("desktop.settings.workMode")}>
          <label className="mc-desk-mode-row" data-active={snapshot.workMode === "local_daemon"}>
            <input
              type="radio"
              name="desktop-work-mode"
              checked={snapshot.workMode === "local_daemon"}
              onChange={() => requestModeSwitch("local_daemon")}
            />
            <div className="mc-desk-mode-body">
              <div className="mc-desk-mode-title">
                <span>{t("desktop.local.daemonTitle")}</span>
                <span className="mc-desk-badge">
                  {snapshot.workMode === "local_daemon"
                    ? daemonStatusText(snapshot.daemonStatus)
                    : t("desktop.status.disabled")}
                </span>
              </div>
              <p className="mc-desk-muted">{t("desktop.local.daemonDesc")}</p>
              <p className="mc-desk-hint">{t("desktop.local.noLoginNeeded")}</p>
            </div>
          </label>

          <label className="mc-desk-mode-row" data-active={snapshot.workMode === "remote_server"}>
            <input
              type="radio"
              name="desktop-work-mode"
              checked={snapshot.workMode === "remote_server"}
              onChange={() => requestModeSwitch("remote_server")}
            />
            <div className="mc-desk-mode-body">
              <div className="mc-desk-mode-title">
                <span>{t("desktop.server.modeTitle")}</span>
              </div>
              <p className="mc-desk-muted">{t("desktop.server.modeDesc")}</p>
            </div>
          </label>
        </div>
      </section>

      <DesktopDaemonPanel snapshot={snapshot} onRefresh={onRefresh} />

      <section className="mc-desk-section">
        <div className="mc-desk-section-head">
          <h2>{t("desktop.settings.servers")}</h2>
          <button
            type="button"
            className="mc-desk-btn-primary"
            onClick={() =>
              setEditing({
                id: "",
                label: "",
                origin: "http://127.0.0.1:18580",
                customOrigin: "",
                certSha256Pin: "",
              })
            }
          >
            {t("desktop.server.add")}
          </button>
        </div>

        {editing && (
          <div className="mc-desk-form">
            <label className="mc-desk-field">
              <span>{t("desktop.server.form.label")}</span>
              <input
                type="text"
                value={editing.label}
                onChange={(e) => setEditing({ ...editing, label: e.target.value })}
                placeholder="Production / Dev"
              />
            </label>
            <label className="mc-desk-field">
              <span>{t("desktop.server.form.origin")}</span>
              <input
                type="url"
                value={editing.origin}
                onChange={(e) => setEditing({ ...editing, origin: e.target.value })}
                placeholder="https://mc.example.com"
              />
            </label>
            <button
              type="button"
              className="mc-desk-link-btn"
              onClick={() => setShowAdvanced((v) => !v)}
            >
              {t("desktop.server.form.advanced")}
            </button>
            {showAdvanced && (
              <div className="mc-desk-advanced">
                <label className="mc-desk-field">
                  <span>{t("desktop.server.form.customOrigin")}</span>
                  <input
                    type="text"
                    value={editing.customOrigin ?? ""}
                    onChange={(e) => setEditing({ ...editing, customOrigin: e.target.value })}
                  />
                </label>
                <label className="mc-desk-field">
                  <span>{t("desktop.server.form.certPin")}</span>
                  <input
                    type="text"
                    value={editing.certSha256Pin ?? ""}
                    onChange={(e) => setEditing({ ...editing, certSha256Pin: e.target.value })}
                  />
                </label>
              </div>
            )}
            <div className="mc-desk-actions">
              <button type="button" className="mc-desk-btn-primary" onClick={() => void handleSaveServer()}>
                {t("desktop.server.form.save")}
              </button>
              <button type="button" className="mc-desk-btn" onClick={() => setEditing(null)}>
                {t("desktop.server.form.cancel")}
              </button>
            </div>
          </div>
        )}

        {snapshot.servers.length === 0 ? (
          <p className="mc-desk-muted">{t("desktop.server.empty")}</p>
        ) : (
          <div className="mc-desk-server-table">
            {snapshot.servers.map((srv) => {
              const auth = snapshot.authStates[srv.id];
              const probe = testResults[srv.id];
              return (
                <div key={srv.id} className="mc-desk-server-row">
                  <div className="mc-desk-server-info">
                    <div className="mc-desk-server-name">
                      <span>{srv.label}</span>
                      <span className="mc-desk-badge">{authStatusLabel(auth)}</span>
                    </div>
                    <div className="mc-desk-muted">{srv.origin}</div>
                    {probe && probe !== "testing" && (
                      <div className={probe.reachable ? "mc-desk-success-text" : "mc-desk-danger-text"}>
                        {probe.reachable
                          ? t("desktop.conn.ok", { ms: String(probe.latencyMs) })
                          : probe.errorKind === "certificate"
                            ? t("desktop.conn.errCert", { msg: probe.message })
                            : probe.errorKind === "permission"
                              ? t("desktop.conn.errPerm", { msg: probe.message })
                              : t("desktop.conn.errNetwork", { msg: probe.message })}
                      </div>
                    )}
                  </div>
                  <div className="mc-desk-actions">
                    <button
                      type="button"
                      className="mc-desk-btn"
                      onClick={() => void handleTest(srv)}
                    >
                      {probe === "testing" ? t("desktop.server.testing") : t("desktop.server.test")}
                    </button>
                    {auth?.kind === "signed_in" ? (
                      <>
                        <button
                          type="button"
                          className="mc-desk-btn"
                          onClick={() => onOpenServerLogin(srv.id)}
                        >
                          {t("desktop.server.relogin")}
                        </button>
                        <button
                          type="button"
                          className="mc-desk-btn"
                          onClick={async () => {
                            await desktopBridge.logoutServer(srv.id);
                            await onRefresh();
                          }}
                        >
                          {t("desktop.server.logout")}
                        </button>
                      </>
                    ) : (
                      <button
                        type="button"
                        className="mc-desk-btn-primary"
                        onClick={() => onOpenServerLogin(srv.id)}
                      >
                        {t("desktop.server.login")}
                      </button>
                    )}
                    <button
                      type="button"
                      className="mc-desk-btn"
                      onClick={() => setEditing(srv)}
                    >
                      {t("desktop.server.edit")}
                    </button>
                    <button
                      type="button"
                      className="mc-desk-btn"
                      onClick={async () => {
                        await desktopBridge.deleteServer(srv.id);
                        await onRefresh();
                      }}
                    >
                      {t("desktop.server.delete")}
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </section>

      {pendingMode && (
        <div className="mc-desk-modal-backdrop" role="alertdialog" aria-modal="true">
          <div className="mc-desk-modal">
            <h3>{t("desktop.settings.switchConfirmTitle")}</h3>
            <p className="mc-desk-muted">
              {snapshot.workMode === "local_daemon"
                ? t("desktop.settings.switchConfirmFromLocal")
                : t("desktop.settings.switchConfirmFromRemote")}
            </p>
            <div className="mc-desk-actions">
              <button
                type="button"
                className="mc-desk-btn"
                autoFocus
                onClick={() => setPendingMode(null)}
              >
                {t("desktop.settings.switchConfirmCancel")}
              </button>
              <button
                type="button"
                className="mc-desk-btn-primary"
                onClick={() => {
                  const target = pendingMode;
                  setPendingMode(null);
                  void commitModeSwitch(target, snapshot.workMode);
                }}
              >
                {t("desktop.settings.switchConfirmOk")}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
