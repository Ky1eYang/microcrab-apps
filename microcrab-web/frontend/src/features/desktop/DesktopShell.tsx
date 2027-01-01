import { Suspense, useCallback, useEffect, useState, type ComponentType } from "react";
import { desktopWorkspaceBinding, bindDesktopSnapshot } from "./workspace";
import type { DesktopNavigation, DesktopNavigationAction, DesktopWorkspaceProps } from "./navigation";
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

export function DesktopShell({
  WebWorkspace,
}: {
  WebWorkspace: ComponentType<DesktopWorkspaceProps>;
}) {
  const [snapshot, setSnapshot] = useState<DesktopSnapshot>(DEFAULT_SNAPSHOT);
  const [loaded, setLoaded] = useState(false);
  const [view, setView] = useState<DesktopView>(() => {
    if (typeof location !== "undefined" && location.hash === "#settings") {
      return "settings";
    }
    return "workspace";
  });
  const [loginServerId, setLoginServerId] = useState<string | null>(null);
  const [navigation, setNavigation] = useState<DesktopNavigation | null>(null);
  const navigate = (action: DesktopNavigationAction, sessionId?: string) => {
    setView("workspace");
    setNavigation((previous) => ({ action, sessionId, seq: (previous?.seq ?? 0) + 1 }));
  };
  const [exitConfirm, setExitConfirm] = useState(false);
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
      bindDesktopSnapshot(next);
      setSnapshot(next);
      setLoaded(true);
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
  const workspaceBinding = loaded ? desktopWorkspaceBinding(snapshot) : null;
  const workspaceKey = workspaceBinding
    ? [
        workspaceBinding.mode,
        workspaceBinding.serverId ?? "",
        workspaceBinding.base,
        isLocal ? (snapshot.daemon?.pid ?? "") : "",
      ].join(":")
    : null;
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
              onClick={() => navigate("new")}
            >
              {t("desktop.nav.newSession")}
            </button>
            <button type="button" className="mc-desk-nav-row" onClick={() => navigate("search")}>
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
            <button type="button" className="mc-desk-nav-row" onClick={() => navigate("dashboard")}>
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
          {view === "settings" && (
            <DesktopSettingsPage
              snapshot={snapshot}
              runningTasksCount={0}
              onRefresh={refresh}
              onOpenServerLogin={(sid) => {
                setLoginServerId(sid);
                setView("login");
              }}
            />
          )}
          {view === "login" && loginServer && (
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
          )}
          <div
            className="mc-desk-web-workspace"
            data-testid="desktop-web-workspace"
            hidden={view === "settings" || (view === "login" && loginServer !== null)}
          >
            <header className="mc-desk-topbar">
              <span>
                {isLocal
                  ? t("desktop.main.breadcrumbLocal")
                  : t("desktop.main.breadcrumbRemote")}
              </span>
              <button type="button" className="mc-desk-btn" onClick={() => setView("settings")}>
                {t("desktop.settings.title")}
              </button>
            </header>
            {loaded && workspaceKey ? (
              <div className="mc-desk-web-content">
                <Suspense fallback={null}>
                  <WebWorkspace key={workspaceKey} navigation={navigation} />
                </Suspense>
              </div>
            ) : (
              <div className="mc-desk-thread">
                <p className="mc-desk-muted">
                  {!loaded
                    ? t("desktop.workspace.loading")
                    : isLocal && snapshot.daemonStatus === "starting"
                      ? t("desktop.statusbar.starting")
                      : isLocal
                        ? daemonStatusText(snapshot.daemonStatus)
                        : snapshot.activeServerId
                          ? t("desktop.status.needsLogin")
                          : t("desktop.workspace.noServer")}
                </p>
                {loaded && (!isLocal || snapshot.daemonStatus !== "starting") && (
                  <button
                    type="button"
                    className="mc-desk-btn-primary"
                    onClick={() => {
                      if (!isLocal && snapshot.activeServerId) {
                        setLoginServerId(snapshot.activeServerId);
                        setView("login");
                      } else {
                        setView("settings");
                      }
                    }}
                  >
                    {!isLocal && snapshot.activeServerId
                      ? t("desktop.workspace.login")
                      : t("desktop.main.openSettings")}
                  </button>
                )}
              </div>
            )}
          </div>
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
                navigate("session", n.sessionId);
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
