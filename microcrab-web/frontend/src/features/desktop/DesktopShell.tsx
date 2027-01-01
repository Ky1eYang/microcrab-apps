import { useCallback, useEffect, useState } from "react";
import { syncLocaleFromPreference, t } from "../../i18n";
import { preference } from "../../client/storage";
import {
  desktopBridge,
  type DesktopSnapshot,
  type ServerAuthState,
} from "./bridge";
import { DesktopLoginPanel } from "./DesktopLoginPanel";
import { daemonStatusText } from "./DesktopDaemonPanel";
import { DesktopSettingsPage } from "./DesktopSettingsPage";
import "./desktop-shell.css";

type DesktopView = "workspace" | "settings" | "login";
type InspectorTab = "changes" | "trace" | "artifacts" | "subagents" | "plugins";

const DEFAULT_SNAPSHOT: DesktopSnapshot = {
  workMode: "local_daemon",
  activeServerId: null,
  servers: [],
  authStates: {},
  keychainStatus: { status: "available" },
  memoryOnlyConsented: false,
  daemonStatus: "stopped",
};

function serverSidebarStatus(state?: ServerAuthState): string {
  switch (state?.kind) {
    case "signed_in":
      return t("desktop.status.connected");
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

export function DesktopShell() {
  const [snapshot, setSnapshot] = useState<DesktopSnapshot>(DEFAULT_SNAPSHOT);
  const [view, setView] = useState<DesktopView>(() => {
    if (typeof location !== "undefined" && location.hash === "#settings") {
      return "settings";
    }
    return "workspace";
  });
  const [loginServerId, setLoginServerId] = useState<string | null>(null);
  const [inspectorTab, setInspectorTab] = useState<InspectorTab>("changes");
  const [draft, setDraft] = useState("");
  const [exitConfirm, setExitConfirm] = useState(false);
  const [viewedSession, setViewedSession] = useState<string | null>(null);
  const [daemonError, setDaemonError] = useState<string | null>(null);

  useEffect(() => {
    const confirmExit = () => setExitConfirm(true);
    window.addEventListener("microcrab-confirm-exit", confirmExit);
    return () => window.removeEventListener("microcrab-confirm-exit", confirmExit);
  }, []);

  useEffect(() => {
    syncLocaleFromPreference(preference("locale", "zh-CN"));
    document.documentElement.dataset.style = "microcrab-desktop";
  }, []);

  const refresh = useCallback(async () => {
    try {
      const next = await desktopBridge.getSnapshot();
      setSnapshot(next);
    } catch {
      // Keep default snapshot if bridge is still initializing
    }
  }, []);

  useEffect(() => {
    void refresh();
    const timer = window.setInterval(() => void refresh(), 2500);
    return () => window.clearInterval(timer);
  }, [refresh]);

  useEffect(() => {
    const onHash = () => {
      if (location.hash === "#settings") setView("settings");
      else if (location.hash === "#workspace") setView("workspace");
    };
    window.addEventListener("hashchange", onHash);
    return () => window.removeEventListener("hashchange", onHash);
  }, []);

  const isLocal = snapshot.workMode === "local_daemon";
  const loginServer = snapshot.servers.find((s) => s.id === loginServerId) ?? null;

  return (
    <div className="mc-desk-root" data-testid="desktop-shell">
      <div className="mc-desk-frame">
        <aside className="mc-desk-sidebar" aria-label={t("desktop.brand")}>
          <div className="mc-desk-brand">{t("desktop.brand")}</div>
          <nav className="mc-desk-quick-nav">
            <button
              type="button"
              className="mc-desk-nav-row"
              data-selected={view === "workspace"}
              onClick={() => setView("workspace")}
            >
              {t("desktop.nav.newSession")}
            </button>
            <button type="button" className="mc-desk-nav-row" onClick={() => setView("workspace")}>
              {t("desktop.nav.search")}
            </button>
            <button type="button" className="mc-desk-nav-row" onClick={() => setView("workspace")}>
              {t("desktop.nav.tasksOverview")}
            </button>
          </nav>

          <div className="mc-desk-tree">
            <div className="mc-desk-section-label">{t("desktop.section.runLocation")}</div>
            <button
              type="button"
              className="mc-desk-host-row"
              data-disabled={!isLocal}
              onClick={() => {
                if (!isLocal) setView("settings");
                else setView("workspace");
              }}
            >
              <span className="mc-desk-dot" data-hollow={!isLocal} />
              <span className="mc-desk-host-title">{t("desktop.local.name")}</span>
              <span className="mc-desk-host-status">
                {isLocal ? daemonStatusText(snapshot.daemonStatus) : t("desktop.status.disabled")}
              </span>
            </button>

            <div className="mc-desk-section-label">{t("desktop.section.savedServers")}</div>
            {snapshot.servers.length === 0 ? (
              <button
                type="button"
                className="mc-desk-nav-row mc-desk-muted"
                onClick={() => setView("settings")}
              >
                {t("desktop.server.add")}
              </button>
            ) : (
              snapshot.servers.map((srv) => {
                const disabled = isLocal;
                return (
                  <button
                    key={srv.id}
                    type="button"
                    className="mc-desk-host-row"
                    data-disabled={disabled}
                    onClick={() => {
                      if (disabled) {
                        setView("settings");
                        return;
                      }
                      void desktopBridge.setActiveServer(srv.id).then(() => refresh());
                      const st = snapshot.authStates[srv.id];
                      if (!st || st.kind !== "signed_in") {
                        setLoginServerId(srv.id);
                        setView("login");
                      } else {
                        setView("workspace");
                      }
                    }}
                  >
                    <span className="mc-desk-dot" data-hollow={disabled} />
                    <span className="mc-desk-host-title">{srv.label}</span>
                    <span className="mc-desk-host-status">
                      {disabled
                        ? t("desktop.status.disabled")
                        : serverSidebarStatus(snapshot.authStates[srv.id])}
                    </span>
                  </button>
                );
              })
            )}
          </div>

          <footer className="mc-desk-sidebar-footer">
            <button type="button" className="mc-desk-nav-row" onClick={() => setView("workspace")}>
              {t("desktop.nav.dashboard")}
            </button>
            <button
              type="button"
              className="mc-desk-nav-row"
              data-selected={view === "settings"}
              onClick={() => setView("settings")}
            >
              {t("desktop.nav.settings")}
            </button>
          </footer>
        </aside>

        <main className="mc-desk-main">
          {view === "settings" ? (
            <DesktopSettingsPage
              snapshot={snapshot}
              runningTasksCount={0}
              onRefresh={refresh}
              onOpenServerLogin={(sid) => {
                setLoginServerId(sid);
                setView("login");
              }}
            />
          ) : view === "login" && loginServer ? (
            <DesktopLoginPanel
              server={loginServer}
              authState={snapshot.authStates[loginServer.id] ?? { kind: "signed_out" }}
              onStartLogin={async (openBrowser) => {
                await desktopBridge.startOAuth(loginServer.id, openBrowser);
                await refresh();
              }}
              onCancelLogin={async () => {
                await desktopBridge.cancelOAuth(loginServer.id);
                await refresh();
              }}
              onEnterSession={() => setView("workspace")}
              onBack={() => setView("settings")}
            />
          ) : (
            <div className="mc-desk-workspace">
              <div className="mc-desk-conversation">
                <header className="mc-desk-topbar">
                  <span>
                    {isLocal
                      ? t("desktop.main.breadcrumbLocal")
                      : t("desktop.main.breadcrumbRemote")}
                  </span>
                  <button
                    type="button"
                    className="mc-desk-btn"
                    onClick={() => setView("settings")}
                  >
                    {t("desktop.settings.title")}
                  </button>
                </header>

                <div className="mc-desk-thread">
                  <h2>{viewedSession && isLocal
                ? t("desktop.daemon.session", { id: viewedSession })
                : t("desktop.main.emptyTitle")}</h2>
                  <p className="mc-desk-muted">
                    {isLocal
                      ? t("desktop.main.emptyLocalDesc")
                      : t("desktop.main.emptyRemoteDesc")}
                  </p>
                  <button
                    type="button"
                    className="mc-desk-btn-primary"
                    onClick={() => setView("settings")}
                  >
                    {t("desktop.main.openSettings")}
                  </button>
                </div>

                <div className="mc-desk-composer">
                  <textarea
                    rows={2}
                    value={draft}
                    onChange={(e) => setDraft(e.target.value)}
                    placeholder={t("desktop.main.composerPlaceholder")}
                  />
                  <button type="button" className="mc-desk-btn-primary" disabled={!draft.trim()}>
                    {t("desktop.main.send")}
                  </button>
                </div>
              </div>

              <aside className="mc-desk-inspector" aria-label={t("desktop.inspector.changes")}>
                <div className="mc-desk-tabs" role="tablist">
                  {(["changes", "trace", "artifacts", "subagents", "plugins"] as InspectorTab[]).map(
                    (tab) => (
                      <button
                        key={tab}
                        type="button"
                        role="tab"
                        aria-selected={inspectorTab === tab}
                        className="mc-desk-tab"
                        onClick={() => setInspectorTab(tab)}
                      >
                        {t(`desktop.inspector.${tab}`)}
                      </button>
                    ),
                  )}
                </div>
                <div className="mc-desk-inspector-body">
                  {inspectorTab === "changes" && (
                    <p className="mc-desk-muted">{t("desktop.inspector.changesHeader")}</p>
                  )}
                </div>
              </aside>
            </div>
          )}
        </main>
      </div>

      <div className="mc-desk-notices">
        {isLocal && snapshot.daemonStatus === "failed" && (
          <div className="mc-desk-banner mc-desk-banner-danger" role="alert">
            <div className="mc-desk-banner-title">{t("desktop.local.status.failed")}</div>
            <pre className="mc-desk-daemon-error">{daemonError ?? snapshot.daemon?.error}</pre>
            <div className="mc-desk-actions">
              <button type="button" className="mc-desk-btn-primary" onClick={() => {
                setDaemonError(null);
                void desktopBridge.daemonStart().then(refresh).catch((e: unknown) => {
                  setDaemonError(e instanceof Error ? e.message : String(e));
                  return refresh();
                });
              }}>{t("desktop.settings.switchRetry")}</button>
              <button type="button" className="mc-desk-btn" onClick={() => {
                setView("settings");
                window.setTimeout(() => window.dispatchEvent(new Event("microcrab-daemon-logs")), 0);
              }}>{t("desktop.local.action.logs")}</button>
              <button type="button" className="mc-desk-btn" onClick={() => setView("settings")}>
                {t("desktop.daemon.check")}
              </button>
            </div>
          </div>
        )}
        {snapshot.daemon?.notifications.filter((n) => !n.background).map((n) => (
          <div className="mc-desk-banner mc-desk-notice" role="status" key={n.id}>
            <span>{t("desktop.daemon." + n.kind)}</span>
            <div className="mc-desk-actions">
              <button type="button" className="mc-desk-btn" onClick={() => {
                setViewedSession(n.sessionId);
                setView("workspace");
                void desktopBridge.dismissDaemonNotification(n.id).then(refresh);
              }}>{t("desktop.daemon.view")}</button>
              <button type="button" className="mc-desk-btn" onClick={() => {
                void desktopBridge.dismissDaemonNotification(n.id).then(refresh);
              }}>{t("desktop.daemon.close")}</button>
            </div>
          </div>
        ))}
      </div>
      {exitConfirm && (
        <div className="mc-desk-modal-backdrop" role="alertdialog" aria-modal="true">
          <div className="mc-desk-modal">
            <h3>{t("desktop.daemon.exitTitle")}</h3>
            <p>{t("desktop.daemon.stopConfirmBody", { count: String(snapshot.daemon?.runningTasks ?? 0) })}</p>
            <div className="mc-desk-actions">
              <button type="button" className="mc-desk-btn" autoFocus onClick={() => setExitConfirm(false)}>
                {t("desktop.daemon.cancel")}
              </button>
              <button type="button" className="mc-desk-btn-primary" onClick={() => void desktopBridge.exit()}>
                {t("desktop.daemon.confirm")}
              </button>
            </div>
          </div>
        </div>
      )}
      <footer className="mc-desk-statusbar" role="status">
        <span>
          {isLocal
            ? snapshot.daemonStatus === "running"
              ? t("desktop.statusbar.localRunning")
              : (snapshot.daemonStatus === "starting"
                  ? t("desktop.statusbar.starting")
                  : snapshot.daemonStatus === "failed"
                    ? t("desktop.statusbar.failed")
                    : t("desktop.statusbar.localStopped"))
            : t("desktop.statusbar.remoteMode", { count: String(snapshot.servers.length) })}
        </span>
      </footer>
    </div>
  );
}
