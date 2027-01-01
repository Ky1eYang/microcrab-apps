import {
  Suspense,
  useCallback,
  useEffect,
  useRef,
  useState,
  type ComponentType,
  type MouseEvent as ReactMouseEvent,
} from "react";
import { desktopWorkspaceBinding, bindDesktopSnapshot } from "./workspace";
import type {
  DesktopNavigation,
  DesktopNavigationAction,
  DesktopPluginHealth,
  DesktopSessionStats,
  DesktopWorkspaceProps,
} from "./navigation";
import { syncLocaleFromPreference, t } from "../../i18n";
import { preference } from "../../client/storage";
import {
  desktopBridge,
  type DesktopSnapshot,
  type InspectorTabId,
  type ServerAuthState,
} from "./bridge";
import { DesktopLoginPanel } from "./DesktopLoginPanel";
import { daemonStatusText } from "./DesktopDaemonPanel";
import { DesktopSettingsPage } from "./DesktopSettingsPage";
import { DesktopShortcutsModal } from "./DesktopShortcutsModal";
import { DesktopNotices } from "./DesktopNotices";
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

const INSPECTOR_TAB_ORDER: InspectorTabId[] = [
  "changes",
  "trace",
  "artifacts",
  "subagents",
  "plugins",
];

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
  const [showTaskOverview, setShowTaskOverview] = useState(false);
  const [showShortcuts, setShowShortcuts] = useState(false);
  const [loginServerId, setLoginServerId] = useState<string | null>(null);
  const [navigation, setNavigation] = useState<DesktopNavigation | null>(null);

  // Persisted 3-column layout state (restored from window-state.json)
  const [sidebarWidth, setSidebarWidth] = useState(260);
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  const [inspectorWidth, setInspectorWidth] = useState(440);
  const [inspectorOpen, setInspectorOpen] = useState(false);
  const [inspectorTab, setInspectorTab] = useState<InspectorTabId>("changes");
  const [viewportWidth, setViewportWidth] = useState(() =>
    typeof window !== "undefined" ? window.innerWidth : 1440,
  );
  const [sessionStats, setSessionStats] = useState<DesktopSessionStats>({
    activeSessionTitle: null,
    runningCount: 0,
    pendingApprovalCount: 0,
    totalSessions: 0,
  });
  const [pluginHealth, setPluginHealth] = useState<DesktopPluginHealth>({
    validationFailed: false,
    reason: null,
  });

  const saveTimerRef = useRef<number | null>(null);
  const persistLayout = useCallback(
    (patch: {
      sidebarWidth?: number;
      sidebarCollapsed?: boolean;
      inspectorWidth?: number;
      inspectorOpen?: boolean;
      inspectorTab?: InspectorTabId;
    }) => {
      if (saveTimerRef.current != null) window.clearTimeout(saveTimerRef.current);
      saveTimerRef.current = window.setTimeout(() => {
        void desktopBridge.saveLayoutState(patch).catch(() => {});
      }, 150);
    },
    [],
  );

  // Restore saved pane layout on startup
  useEffect(() => {
    let active = true;
    void desktopBridge
      .getLayoutState()
      .then((layout) => {
        if (!active) return;
        setSidebarWidth(layout.sidebarWidth);
        setSidebarCollapsed(layout.sidebarCollapsed);
        setInspectorWidth(layout.inspectorWidth);
        setInspectorOpen(layout.inspectorOpen);
        setInspectorTab(layout.inspectorTab);
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  }, []);

  // Track viewport width for responsive breakpoints per FINAL-DESIGN.md §1.13
  useEffect(() => {
    const onResize = () => setViewportWidth(window.innerWidth);
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);

  // Hide browser "Open in New Window" context menu on desktop
  useEffect(() => {
    const onContextMenu = (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      if (target?.closest("input, textarea, [contenteditable='true']")) return;
      if (target?.closest("a, [data-testid='session-item'], .mc-desk-sidebar")) {
        e.preventDefault();
      }
    };
    window.addEventListener("contextmenu", onContextMenu);
    return () => window.removeEventListener("contextmenu", onContextMenu);
  }, []);

  const sidebarOverlay = viewportWidth < 760;
  const inspectorOverlay = viewportWidth < 1040;
  const effectiveSidebarWidth =
    viewportWidth >= 1600
      ? Math.max(sidebarWidth, 260)
      : viewportWidth < 1280
        ? Math.min(sidebarWidth, 220)
        : sidebarWidth;
  const effectiveInspectorWidth =
    viewportWidth >= 1600
      ? Math.max(inspectorWidth, 440)
      : viewportWidth < 1280
        ? Math.min(inspectorWidth, 360)
        : inspectorWidth;

  const toggleSidebar = useCallback(() => {
    setSidebarCollapsed((prev) => {
      const next = !prev;
      persistLayout({ sidebarCollapsed: next });
      return next;
    });
  }, [persistLayout]);

  const toggleInspector = useCallback(
    (forceOpen?: boolean) => {
      setInspectorOpen((prev) => {
        const next = forceOpen ?? !prev;
        persistLayout({ inspectorOpen: next });
        // Breakpoint 1040-1279: auto-collapse left sidebar if conversation would drop below 480px
        if (
          next &&
          viewportWidth >= 1040 &&
          viewportWidth < 1280 &&
          viewportWidth - effectiveSidebarWidth - effectiveInspectorWidth < 500
        ) {
          setSidebarCollapsed(true);
          persistLayout({ inspectorOpen: next, sidebarCollapsed: true });
        }
        return next;
      });
    },
    [effectiveInspectorWidth, effectiveSidebarWidth, persistLayout, viewportWidth],
  );

  const selectInspectorTab = useCallback(
    (tab: InspectorTabId) => {
      if (tab === "plugins" && pluginHealth.validationFailed) return;
      setInspectorTab(tab);
      setInspectorOpen(true);
      persistLayout({ inspectorTab: tab, inspectorOpen: true });
    },
    [persistLayout, pluginHealth.validationFailed],
  );

  const handleResizeInspector = useCallback(
    (w: number) => {
      setInspectorWidth(w);
      persistLayout({ inspectorWidth: w });
    },
    [persistLayout],
  );

  const startSidebarDrag = useCallback(
    (e: ReactMouseEvent<HTMLDivElement>) => {
      e.preventDefault();
      const startX = e.clientX;
      const startW = sidebarWidth;
      const onMove = (ev: MouseEvent) => {
        const clamped = Math.max(220, Math.min(360, Math.round(startW + (ev.clientX - startX))));
        setSidebarWidth(clamped);
        persistLayout({ sidebarWidth: clamped });
      };
      const onUp = () => {
        window.removeEventListener("mousemove", onMove);
        window.removeEventListener("mouseup", onUp);
      };
      window.addEventListener("mousemove", onMove);
      window.addEventListener("mouseup", onUp);
    },
    [persistLayout, sidebarWidth],
  );

  const navigate = useCallback((action: DesktopNavigationAction, sessionId?: string) => {
    setView("workspace");
    setShowTaskOverview(false);
    setNavigation((previous) => ({ action, sessionId, seq: (previous?.seq ?? 0) + 1 }));
  }, []);

  const [exitConfirm, setExitConfirm] = useState(false);
  const [daemonError, setDaemonError] = useState<string | null>(null);

  // Keyboard shortcuts per FINAL-DESIGN.md §1.12
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const mod = e.metaKey || e.ctrlKey;
      if (e.key === "Escape") {
        if (showShortcuts) {
          setShowShortcuts(false);
          return;
        }
        if (exitConfirm) {
          setExitConfirm(false);
          return;
        }
        if (inspectorOverlay && inspectorOpen) {
          toggleInspector(false);
          return;
        }
        if (sidebarOverlay && !sidebarCollapsed) {
          setSidebarCollapsed(true);
          return;
        }
        return;
      }
      if (!mod) return;
      const key = e.key.toLowerCase();
      if (key === "n" && !e.shiftKey) {
        e.preventDefault();
        navigate("new");
      } else if (key === "k" && !e.shiftKey) {
        e.preventDefault();
        navigate("search");
      } else if ((key === "o" || key === "t") && e.shiftKey && !e.altKey) {
        e.preventDefault();
        setView("workspace");
        setShowTaskOverview((v) => !v);
      } else if (e.code === "KeyB" && e.altKey && !e.shiftKey) {
        e.preventDefault();
        toggleInspector();
      } else if (key === "b" && !e.shiftKey && !e.altKey) {
        e.preventDefault();
        toggleSidebar();
      } else if ((key === "i" || e.key === "\\") && !e.shiftKey) {
        e.preventDefault();
        toggleInspector();
      } else if (key >= "1" && key <= "5" && !e.shiftKey && !e.altKey) {
        const idx = Number(key) - 1;
        const targetTab = INSPECTOR_TAB_ORDER[idx];
        if (targetTab) {
          e.preventDefault();
          selectInspectorTab(targetTab);
        }
      } else if (key === "l" && !e.shiftKey) {
        e.preventDefault();
        setView("workspace");
        setShowTaskOverview(false);
        const composer = document.querySelector<HTMLTextAreaElement>(
          "textarea[data-testid='composer-input'], .composer textarea, textarea",
        );
        composer?.focus();
      } else if (e.key === "." && !e.shiftKey) {
        e.preventDefault();
        navigate("stop");
      } else if (e.key === "," && !e.shiftKey) {
        e.preventDefault();
        setView("settings");
      } else if (e.key === "/" && !e.shiftKey) {
        e.preventDefault();
        setShowShortcuts((v) => !v);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [
    exitConfirm,
    inspectorOpen,
    inspectorOverlay,
    navigate,
    selectInspectorTab,
    showShortcuts,
    sidebarCollapsed,
    sidebarOverlay,
    toggleInspector,
    toggleSidebar,
  ]);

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
      else if (location.hash === "#tasks") {
        setView("workspace");
        setShowTaskOverview(true);
      } else if (location.hash === "#inspector") {
        setView("workspace");
        setShowTaskOverview(false);
        setInspectorOpen(true);
      } else if (location.hash === "#workspace") {
        setView("workspace");
        setShowTaskOverview(false);
      }
    };
    onHash();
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

  // Foreground in-app notifications: NEVER show "completed" in foreground (background-only rule)
  const foregroundNotices = (snapshot.daemon?.notifications ?? []).filter(
    (n) => !n.background && n.kind !== "completed",
  );

  const runningTasks = Math.max(snapshot.daemon?.runningTasks ?? 0, sessionStats.runningCount);
  const pendingApprovals = sessionStats.pendingApprovalCount;
  const activeBreadcrumb = sessionStats.activeSessionTitle
    ? `${isLocal ? t("desktop.local.name") : t("desktop.main.breadcrumbRemote")} / ${sessionStats.activeSessionTitle}`
    : isLocal
      ? t("desktop.main.breadcrumbLocal")
      : t("desktop.main.breadcrumbRemote");

  return (
    <div className="mc-desk-root" data-testid="desktop-shell">
      <div className="mc-desk-frame">
        {sidebarOverlay && !sidebarCollapsed && (
          <div
            className="mc-desk-overlay-backdrop"
            onClick={() => setSidebarCollapsed(true)}
            aria-hidden="true"
          />
        )}
        {!sidebarCollapsed && (
          <aside
            className="mc-desk-sidebar"
            data-overlay={sidebarOverlay ? "true" : "false"}
            style={sidebarOverlay ? undefined : { width: `${effectiveSidebarWidth}px` }}
            aria-label={t("desktop.brand")}
          >
            <div className="mc-desk-brand-row">
              <div className="mc-desk-brand">{t("desktop.brand")}</div>
              <button
                type="button"
                className="mc-desk-icon-btn"
                onClick={toggleSidebar}
                aria-label="收起侧栏"
                title="收起侧栏 (Mod+B)"
              >
                ◧
              </button>
            </div>
            <nav className="mc-desk-quick-nav">
              <button
                type="button"
                className="mc-desk-nav-row"
                data-selected={view === "workspace" && !showTaskOverview}
                onClick={() => navigate("new")}
              >
                {t("desktop.nav.newSession")}
              </button>
              <button type="button" className="mc-desk-nav-row" onClick={() => navigate("search")}>
                {t("desktop.nav.search")}
              </button>
              <button
                type="button"
                className="mc-desk-nav-row"
                data-selected={view === "workspace" && showTaskOverview}
                onClick={() => {
                  setView("workspace");
                  setShowTaskOverview(true);
                }}
              >
                <span className="mc-desk-host-title">{t("desktop.nav.tasksOverview")}</span>
                {(runningTasks > 0 || pendingApprovals > 0) && (
                  <span className="mc-desk-badge">
                    {runningTasks + pendingApprovals}
                  </span>
                )}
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
                  else {
                    setView("workspace");
                    setShowTaskOverview(false);
                  }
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
                          setShowTaskOverview(false);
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

            {!sidebarOverlay && (
              <div
                className="mc-desk-resizer mc-desk-resizer-right"
                onMouseDown={startSidebarDrag}
                role="separator"
                aria-orientation="vertical"
                aria-label="调整侧栏宽度"
              />
            )}
          </aside>
        )}

        <main className="mc-desk-main">
          {view === "settings" && (
            <DesktopSettingsPage
              snapshot={snapshot}
              runningTasksCount={runningTasks}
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
              <div className="mc-desk-topbar-left">
                {sidebarCollapsed && (
                  <button
                    type="button"
                    className="mc-desk-icon-btn"
                    onClick={toggleSidebar}
                    aria-label="展开侧栏"
                    title="展开侧栏 (Mod+B)"
                  >
                    ◧
                  </button>
                )}
                <span className="mc-desk-breadcrumb">{activeBreadcrumb}</span>
              </div>
              <div className="mc-desk-topbar-actions">
                <button
                  type="button"
                  className="mc-desk-btn"
                  data-active={inspectorOpen ? "true" : "false"}
                  onClick={() => toggleInspector()}
                  title="展开 / 收起检查器 (Mod+Alt+B)"
                >
                  检查器
                </button>
                <button
                  type="button"
                  className="mc-desk-icon-btn"
                  onClick={() => setShowShortcuts(true)}
                  aria-label="快捷键"
                  title="快捷键 (Mod+/)"
                >
                  ?
                </button>
                <button type="button" className="mc-desk-btn" onClick={() => setView("settings")}>
                  {t("desktop.settings.title")}
                </button>
              </div>
            </header>
            {loaded && workspaceKey ? (
              <div className="mc-desk-web-content">
                <Suspense fallback={null}>
                  <WebWorkspace
                    key={workspaceKey}
                    navigation={navigation}
                    showTaskOverview={showTaskOverview}
                    onCloseTaskOverview={() => setShowTaskOverview(false)}
                    inspectorOpen={inspectorOpen && !showTaskOverview}
                    inspectorTab={inspectorTab}
                    inspectorWidth={effectiveInspectorWidth}
                    inspectorOverlay={inspectorOverlay}
                    onCloseInspector={() => toggleInspector(false)}
                    onSelectInspectorTab={selectInspectorTab}
                    onResizeInspector={handleResizeInspector}
                    onSessionStats={setSessionStats}
                    onPluginHealth={setPluginHealth}
                  />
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

      <DesktopNotices>
        {isLocal && snapshot.daemonStatus === "failed" && (
          <div className="mc-desk-banner mc-desk-banner-danger" role="alert">
            <div className="mc-desk-banner-title">{t("desktop.local.status.failed")}</div>
            <pre className="mc-desk-daemon-error">{daemonError ?? snapshot.daemon?.error}</pre>
            <div className="mc-desk-actions">
              <button
                type="button"
                className="mc-desk-btn-primary"
                onClick={() => {
                  setDaemonError(null);
                  void desktopBridge
                    .daemonStart()
                    .then(refresh)
                    .catch((e: unknown) => {
                      setDaemonError(e instanceof Error ? e.message : String(e));
                      return refresh();
                    });
                }}
              >
                {t("desktop.settings.switchRetry")}
              </button>
              <button
                type="button"
                className="mc-desk-btn"
                onClick={() => {
                  setView("settings");
                  window.setTimeout(() => window.dispatchEvent(new Event("microcrab-daemon-logs")), 0);
                }}
              >
                {t("desktop.local.action.logs")}
              </button>
              <button type="button" className="mc-desk-btn" onClick={() => setView("settings")}>
                {t("desktop.daemon.check")}
              </button>
            </div>
          </div>
        )}
        {foregroundNotices.map((n) => (
          <div className="mc-desk-banner mc-desk-notice" role="status" key={n.id}>
            <span>{t("desktop.daemon." + n.kind)}</span>
            <div className="mc-desk-actions">
              <button
                type="button"
                className="mc-desk-btn"
                onClick={() => {
                  navigate("session", n.sessionId);
                  void desktopBridge.dismissDaemonNotification(n.id).then(refresh);
                }}
              >
                {t("desktop.daemon.view")}
              </button>
              <button
                type="button"
                className="mc-desk-btn"
                onClick={() => {
                  void desktopBridge.dismissDaemonNotification(n.id).then(refresh);
                }}
              >
                {t("desktop.daemon.close")}
              </button>
            </div>
          </div>
        ))}
      </DesktopNotices>

      {showShortcuts && <DesktopShortcutsModal onClose={() => setShowShortcuts(false)} />}

      {exitConfirm && (
        <div className="mc-desk-modal-backdrop" role="alertdialog" aria-modal="true">
          <div className="mc-desk-modal">
            <h3>{t("desktop.daemon.exitTitle")}</h3>
            <p>
              {t("desktop.daemon.stopConfirmBody", {
                count: String(runningTasks),
              })}
            </p>
            <div className="mc-desk-actions">
              <button
                type="button"
                className="mc-desk-btn"
                autoFocus
                onClick={() => setExitConfirm(false)}
              >
                {t("desktop.daemon.cancel")}
              </button>
              <button
                type="button"
                className="mc-desk-btn-primary"
                onClick={() => void desktopBridge.exit()}
              >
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
              : snapshot.daemonStatus === "starting"
                ? t("desktop.statusbar.starting")
                : snapshot.daemonStatus === "failed"
                  ? t("desktop.statusbar.failed")
                  : t("desktop.statusbar.localStopped")
            : t("desktop.statusbar.remoteMode", { count: String(snapshot.servers.length) })}
        </span>
        <span className="mc-desk-statusbar-right">
          {runningTasks > 0 ? `运行中 ${runningTasks}` : "空闲"}
          {pendingApprovals > 0 ? ` · 待批准 ${pendingApprovals}` : ""}
          {pluginHealth.validationFailed ? " · 插件标签已停用" : ""}
        </span>
      </footer>
    </div>
  );
}
