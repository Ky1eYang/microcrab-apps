import "./client/crypto";
import "./styles/tokens.css";
import "./styles/base.css";
import "./styles/theme-microcrab-desktop.css";
import { isTauriDesktop } from "./client/transport";
if (isTauriDesktop() && typeof document !== "undefined") {
  document.documentElement.dataset.style = "microcrab-desktop";
}
import { useClientPlugins } from "./state";
import {
  hasActiveSessionSidebarPlugin,
  sessionTabPlugins,
  selectedSessionPlugin,
} from "./plugins/session-tabs";
import "./features/action-menu.css";
import "./features/plugin-block-variants.css";
import "./styles/client-plugins.css";
import "./styles/plugins.css";
import { pluginsDisabled } from "./client/build-identity";
import { reportDiagnostic } from "./client/diagnostics";
import { matchGlobalShortcut } from "./client/shortcuts";
import { preference } from "./client/storage";
import { isNarrowViewport } from "./client/viewport";
import { setRailDrawerOpen, railDrawerOpen } from "./shell/rail-drawer";
import { syncLocaleFromPreference, t } from "./i18n";
import { RecoveredDrafts } from "./features/RecoveredDrafts";
import { Component, Suspense, lazy, useEffect, useRef, useState, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { AppProvider, useApp, useAppFields, useAppSelector, useAppStore } from "./state";
import type { DesktopWorkspaceProps } from "./features/desktop/navigation";
import { desktopBridge } from "./features/desktop/bridge";
import { DesktopInspector } from "./features/desktop/DesktopInspector";
import { DesktopTaskOverview } from "./features/desktop/DesktopTaskOverview";
import { DesktopOverviewRestore } from "./features/desktop/DesktopOverviewRestore";
import { Icon, useMenuEscape } from "./features/shared";
import { SessionRail } from "./shell/SessionRail";
import { Header } from "./shell/Header";
import { HomePage } from "./shell/HomePage";
import { RightRail } from "./features/rightRail";
import { PopupView } from "./features/popups";

const DesktopShell = lazy(() =>
  import("./features/desktop/DesktopShell").then((m) => ({ default: m.DesktopShell })),
);
const LoginPage = lazy(() =>
  import("./login").then((m) => ({ default: m.LoginPage })),
);
const ConversationPage = lazy(() =>
  import("./features/conversation/ConversationPage").then((m) => ({ default: m.ConversationPage })),
);

const DashboardPage = lazy(() =>
  import("./features/management").then((m) => ({ default: m.DashboardPage })),
);
const PluginsPage = lazy(() =>
  import("./plugins/PluginsPage").then((m) => ({ default: m.PluginsPage })),
);
const ExpandedPluginPage = lazy(() =>
  import("./plugins/ExpandedPluginPage").then((m) => ({ default: m.ExpandedPluginPage })),
);
const PluginWorkspaceDialog = lazy(() =>
  import("./plugins/PluginWorkspaceDialog").then((m) => ({ default: m.PluginWorkspaceDialog })),
);
const PluginSubmitNotice = lazy(() =>
  import("./plugins/PluginSidebar").then((m) => ({ default: m.PluginSubmitNotice })),
);
import "./styles/chrome.css";
import "./styles/controls.css";
import "./styles/components.css";
import "./styles/notice.css";
import "./features/citations/citations.css";
import "./features/visualizers/visualizers.css";
import "./features/questions/question-images.css";
import "./styles/interaction-polish.css";
import "./styles/dashboard.css";
import "./styles/frame.css";

// The app menus, their triggers and the click-outside backdrop.
const MENU_PARTS = [
  ".menu-click-outside-backdrop",
  ".session-menu",
  ".session-action-more",
  ".rail-project-more-btn",
  ".workspace-dropdown-menu",
  ".home-workspace-badge-btn",
  ".header-popover-menu",
  ".header-subagents-btn",
  ".header-running-tools-btn",
].join(", ");

function Layout() {
  const store = useAppStore();
  const plugins = useClientPlugins();
  const { state, dispatch } = useAppFields([
    "menuSession",
    "menuProject",
    "showWorkspaceDropdown",
    "showRunningToolsMenu",
    "showSubagentsMenu",
    "page",
    "sessionId",
    "resolvedLocale",
    "connection",
    "railCollapsed",
    "rightRailCollapsed",
    "viewMode",
    "sessionPluginTab",
    "toast",
  ]);
  const installedSnapshot = plugins.registry?.getSnapshot() ?? [];
  const isPluginEnabled = (id: string) =>
    plugins.registry?.isEnabled(id, state.sessionId) ?? false;
  const selectedPlugin = selectedSessionPlugin(
    state.sessionPluginTab,
    state.sessionId,
    sessionTabPlugins(installedSnapshot, isPluginEnabled),
  );
  const canShowRightRail = hasActiveSessionSidebarPlugin(
    installedSnapshot,
    isPluginEnabled,
    state.page,
    state.sessionId,
  );
  const menu =
    state.menuSession ||
    state.menuProject ||
    state.showWorkspaceDropdown ||
    state.showRunningToolsMenu ||
    state.showSubagentsMenu;
  const closeMenus = () => {
    dispatch({ type: "CloseMenu" });
    dispatch({ type: "CloseProjectMenu" });
    dispatch({ type: "CloseDropdowns" });
  };
  // Esc closes whichever app menu is open and refocuses its trigger. The key
  // names the menu, so moving between menus refreshes the trigger.
  useMenuEscape(
    menu &&
      [
        state.menuSession,
        state.menuProject,
        state.showWorkspaceDropdown,
        state.showRunningToolsMenu,
        state.showSubagentsMenu,
      ].join("|"),
    closeMenus,
  );
  // Any page or session change also closes them, so no stale backdrop stays.
  const closeRef = useRef(closeMenus);
  closeRef.current = closeMenus;
  const openRef = useRef(menu);
  openRef.current = menu;
  useEffect(() => {
    if (openRef.current) closeRef.current();
  }, [state.page, state.sessionId]);
  // Some layers sit above the click-outside backdrop (the header, the narrow
  // drawer), so a press there never reaches it. While a menu is open, a press
  // anywhere outside the open menu and its trigger closes it; the press still
  // goes on to its target. Presses on the backdrop itself are left to it, so it
  // still swallows the closing click over the page.
  useEffect(() => {
    if (!menu) return;
    const onPress = (event: PointerEvent) => {
      if (event.target instanceof Element && event.target.closest(MENU_PARTS))
        return;
      closeRef.current();
    };
    document.addEventListener("pointerdown", onPress, true);
    return () => document.removeEventListener("pointerdown", onPress, true);
  }, [menu]);
  const sessionStatus = useAppSelector((s) =>
    s.sessionId ? (s.transcript.sessionStatus ?? null) : null,
  );
  useEffect(() => {
    document.title = "microcrab";
  }, []);
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const snap = store.getSnapshot();
      const action = matchGlobalShortcut(event, {
        authenticated: snap.authSession?.authenticated === true,
        authRequired: snap.authRequired === true,
        pendingSessionCreation: !!snap.pendingSessionCreation,
        popupOpen: snap.popup.type !== "none",
        pluginWorkspaceOpen: !!snap.pluginWorkspace,
        modalDomOpen:
          document.querySelector('[role="dialog"], [aria-modal="true"]') !== null,
        page: snap.page,
      });
      if (!action) return;
      if (action.kind === "open_search") {
        event.preventDefault();
        void dispatch({ type: "OpenSearch" });
      } else if (action.kind === "new_chat") {
        event.preventDefault();
        void dispatch({ type: "NewChat" });
      } else if (action.kind === "toggle_rail") {
        event.preventDefault();
        if (isNarrowViewport()) {
          const trigger = document.querySelector<HTMLElement>(
            '[data-testid="header-open-rail"]',
          );
          setRailDrawerOpen(!railDrawerOpen(), trigger);
        } else {
          void dispatch({ type: "ToggleRail" });
        }
      } else if (action.kind === "focus_composer") {
        if (
          snap.page !== "home" &&
          (snap.viewMode !== "chat" || snap.sessionPluginTab)
        )
          return;
        const textarea = document.querySelector<HTMLTextAreaElement>(
          '[data-testid="composer"] textarea.home-composer-textarea:not(:disabled)',
        );
        if (
          !textarea ||
          textarea.closest("[inert]") ||
          textarea.getClientRects().length === 0
        )
          return;
        event.preventDefault();
        textarea.focus();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [dispatch, store]);
  const dashboard = state.page === "dashboard";
  const dashboardOpener = useRef<HTMLElement | null>(null);
  const wasDashboard = useRef(false);
  useEffect(() => {
    if (dashboard && !wasDashboard.current) {
      dashboardOpener.current =
        document.activeElement instanceof HTMLElement ? document.activeElement : null;
    } else if (
      !dashboard &&
      wasDashboard.current &&
      (state.page === "conversation" || state.page === "home")
    ) {
      requestAnimationFrame(() => {
        const opener = dashboardOpener.current;
        if (opener && opener.isConnected && !opener.closest("[inert]")) {
          opener.focus({ preventScroll: true });
          return;
        }
        document
          .querySelector<HTMLElement>('[data-testid="rail-dashboard-btn"], [data-testid="header-open-rail"]')
          ?.focus({ preventScroll: true });
      });
    }
    wasDashboard.current = dashboard;
  }, [dashboard, state.page]);
  return (
    <>
      {menu && (
        <div
          className="menu-click-outside-backdrop"
          onClick={(e) => {
            e.stopPropagation();
            closeMenus();
          }}
        />
      )}
      {dashboard && (
        <Suspense fallback={null}>
          <DashboardPage />
        </Suspense>
      )}
      <div
        className="shell"
        hidden={dashboard}
        inert={dashboard || undefined}
        aria-hidden={dashboard || undefined}
        data-session-status={sessionStatus ?? undefined}
        data-rail-collapsed={state.railCollapsed}
        data-left-collapsed={state.railCollapsed}
        data-right-collapsed={!canShowRightRail || state.rightRailCollapsed}
      >
        <SessionRail />
        <div className="main-container">
          <Header />
          {!pluginsDisabled && (
            <Suspense fallback={null}>
              <PluginSubmitNotice />
            </Suspense>
          )}
          <main
            className="page"
            id="main-view-panel"
            {...(state.page === "conversation" && state.sessionId
              ? {
                  role: "tabpanel",
                  "aria-labelledby": selectedPlugin
                    ? `view-tab-plugin-${selectedPlugin}`
                    : `view-tab-${state.viewMode}`,
                }
              : {})}
          >
            {(state.page === "conversation" ||
              state.page === "plugins" ||
              state.page === "plugin" ||
              (dashboard && !!state.sessionId)) && (
              <div
                className="retained-conversation-page"
                data-inactive={state.page !== "conversation"}
                inert={state.page !== "conversation"}
                aria-hidden={state.page !== "conversation"}
              >
                <Suspense fallback={null}>
                  <ConversationPage active={state.page === "conversation"} />
                </Suspense>
              </div>
            )}
            {state.page === "plugins" ? (
              <Suspense fallback={null}>
                <PluginsPage layout="standalone" sessionId={null} />
              </Suspense>
            ) : state.page === "plugin" ? (
              <Suspense fallback={null}>
                <ExpandedPluginPage />
              </Suspense>
            ) : state.page !== "conversation" && !dashboard ? (
              <HomePage />
            ) : null}
          </main>
        </div>
        <RightRail />
      </div>
      {!pluginsDisabled && (
        <Suspense fallback={null}>
          <PluginWorkspaceDialog />
        </Suspense>
      )}
      <PopupView />
      {state.toast && (
        <ToastBanner
          toast={state.toast}
          onDismiss={() => dispatch({ type: "DismissToast" })}
        />
      )}
    </>
  );
}

function ToastBanner({
  toast,
  onDismiss,
}: {
  toast: { text: string; kind?: string; sticky?: boolean; generation: number };
  onDismiss: () => void;
}) {
  const dismissRef = useRef(onDismiss);
  dismissRef.current = onDismiss;
  const [paused, setPaused] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const remainingRef = useRef(4000);
  const startTimeRef = useRef(Date.now());
  const timerRef = useRef<number | null>(null);

  useEffect(() => {
    remainingRef.current = 4000;
    startTimeRef.current = Date.now();
    setPaused(false);
    setExpanded(false);

    if (toast.sticky) return;

    timerRef.current = window.setTimeout(() => {
      dismissRef.current();
    }, 4000);

    return () => {
      if (timerRef.current !== null) {
        clearTimeout(timerRef.current);
        timerRef.current = null;
      }
    };
  }, [toast.generation, toast.sticky]);

  const handleMouseEnter = () => {
    if (toast.sticky) return;
    setPaused(true);
    if (timerRef.current !== null) {
      clearTimeout(timerRef.current);
      timerRef.current = null;
    }
    const elapsed = Date.now() - startTimeRef.current;
    remainingRef.current = Math.max(0, remainingRef.current - elapsed);
  };

  const handleMouseLeave = () => {
    if (toast.sticky || remainingRef.current <= 0) return;
    setPaused(false);
    startTimeRef.current = Date.now();
    timerRef.current = window.setTimeout(() => {
      dismissRef.current();
    }, remainingRef.current);
  };

  return (
    <div
      className="toast toast-container"
      role="status"
      data-kind={toast.kind}
      onMouseEnter={handleMouseEnter}
      onMouseLeave={handleMouseLeave}
    >
      {!toast.sticky && (
        <div
          key={toast.generation}
          className="toast-progress-bar"
          style={{
            animationPlayState: paused ? "paused" : "running",
            animationDuration: "4s",
          }}
        />
      )}
      <div
        className="toast-body"
        data-testid="toast-body"
        data-expanded={String(expanded)}
        title={expanded ? undefined : toast.text}
        onClick={() => {
          if (!expanded) handleMouseEnter();
          setExpanded((value) => !value);
        }}
      >
        {toast.text}
      </div>
      <button
        type="button"
        className="toast-close"
        aria-label={t("toast.close")}
        onClick={(e) => {
          e.stopPropagation();
          dismissRef.current();
        }}
      >
        <Icon name="close" size={14} aria-hidden="true" />
      </button>
    </div>
  );
}
class ErrorBoundary extends Component<
  { children: ReactNode },
  { error: Error | null }
> {
  state = { error: null as Error | null };
  static getDerivedStateFromError(error: Error) {
    return { error };
  }
  componentDidCatch(error: Error) {
    reportDiagnostic("ui", "render", error);
  }
  render() {
    if (this.state.error)
      return (
        <div
          role="alert"
          style={{
            position: "fixed",
            inset: "0 0 auto",
            zIndex: "var(--z-fatal)",
            background: "var(--danger)",
            color: "var(--on-danger)",
            padding: "var(--sp-5)",
          }}
        >
          <strong>{t("errorBoundary.title")}</strong>
          <pre style={{ whiteSpace: "pre-wrap" }}>
            {this.state.error.message}
          </pre>
          <button onClick={() => location.reload()}>{t("errorBoundary.reload")}</button>
        </div>
      );
    return this.props.children;
  }
}
function DesktopWebNavigation({
  navigation,
  onSessionStats,
}: Pick<DesktopWorkspaceProps, "navigation" | "onSessionStats">) {
  const { state, dispatch } = useApp();
  const handled = useRef(0);
  const prevSessionStates = useRef<Map<string, { status: string; awaiting: boolean }>>(new Map());

  useEffect(() => {
    if (!navigation || handled.current === navigation.seq) return;
    handled.current = navigation.seq;
    switch (navigation.action) {
      case "new":
        void dispatch({ type: "NewChat" });
        break;
      case "search":
        void dispatch({ type: "OpenSearch" });
        break;
      case "dashboard":
        void dispatch({ type: "OpenDashboard" });
        break;
      case "session":
        if (navigation.sessionId) {
          void dispatch({ type: "Attach", value: navigation.sessionId });
        }
        break;
      case "stop":
        void dispatch({ type: "Interrupt" });
        break;
    }
  }, [dispatch, navigation]);

  useEffect(() => {
    const active = state.sessions.find((s) => s.id === state.sessionId);
    let runningCount = 0;
    let pendingApprovalCount = 0;
    const prev = prevSessionStates.current;
    for (const s of state.sessions) {
      const isRunning = s.status === "busy" || s.status === "running";
      const isAwaiting = Boolean(s.awaitingInteraction);
      if (isRunning) runningCount++;
      if (isAwaiting) pendingApprovalCount++;
      const before = prev.get(s.id);
      if (before) {
        if (!before.awaiting && isAwaiting) {
          void desktopBridge.notifyEvent(s.id, "approval").catch(() => {});
        } else if (
          (before.status === "busy" || before.status === "running") &&
          s.status === "idle"
        ) {
          void desktopBridge.notifyEvent(s.id, "completed").catch(() => {});
        } else if (
          (before.status === "busy" || before.status === "running") &&
          (s.status === "faulted" || s.status === "failed")
        ) {
          void desktopBridge.notifyEvent(s.id, "failed").catch(() => {});
        }
      }
      prev.set(s.id, { status: s.status, awaiting: isAwaiting });
    }
    onSessionStats?.({
      activeSessionTitle: active?.title || null,
      runningCount,
      pendingApprovalCount,
      totalSessions: state.sessions.length,
    });
  }, [onSessionStats, state.sessionId, state.sessions]);

  return null;
}

function DesktopWebWorkspace(props: DesktopWorkspaceProps) {
  const selectedOverviewSession = useRef(false);
  return (
    <ErrorBoundary>
      <AppProvider>
        <DesktopWebNavigation
          navigation={props.navigation}
          onSessionStats={props.onSessionStats}
        />
        <DesktopOverviewRestore
          open={props.showTaskOverview}
          navigation={props.navigation}
          selected={selectedOverviewSession}
        />
        <div className="mc-desk-workspace-split">
          <div className="mc-desk-workspace-center">
            <div
              className="mc-desk-retained-layout"
              hidden={props.showTaskOverview}
              inert={props.showTaskOverview || undefined}
              aria-hidden={props.showTaskOverview || undefined}
            >
              <Layout />
            </div>
            {props.showTaskOverview && (
              <DesktopTaskOverview
                onClose={props.onCloseTaskOverview}
                onSelectSession={() => {
                  selectedOverviewSession.current = true;
                }}
              />
            )}
          </div>
          <DesktopInspector
            open={props.inspectorOpen}
            tab={props.inspectorTab}
            width={props.inspectorWidth}
            overlay={props.inspectorOverlay}
            onClose={props.onCloseInspector}
            onSelectTab={props.onSelectInspectorTab}
            onResize={props.onResizeInspector}
            onPluginHealth={props.onPluginHealth}
          />
        </div>
        <RecoveredDrafts />
      </AppProvider>
    </ErrorBoundary>
  );
}

export function MicrocrabWebRoot() {
  const isLoginView =
    typeof location !== "undefined" &&
    (location.pathname === "/login" ||
      (pluginsDisabled && new URLSearchParams(location.search).get("view") === "login"));
  useEffect(() => {
    if (isLoginView) {
      syncLocaleFromPreference(preference("locale", "zh-CN"));
    }
  }, [isLoginView]);
  if (isTauriDesktop()) {
    return (
      <ErrorBoundary>
        <Suspense fallback={null}>
          <DesktopShell WebWorkspace={DesktopWebWorkspace} />
        </Suspense>
      </ErrorBoundary>
    );
  }
  return (
    <ErrorBoundary>
      {isLoginView ? (
        <Suspense fallback={null}>
          <LoginPage />
        </Suspense>
      ) : (
        <AppProvider>
          <Layout />
        </AppProvider>
      )}
      <RecoveredDrafts />
    </ErrorBoundary>
  );
}

if (
  typeof document !== "undefined" &&
  !document.documentElement.hasAttribute("data-mc-homepage")
) {
  const root = document.getElementById("main");
  if (!root) throw new Error("Missing #main application root");
  createRoot(root).render(<MicrocrabWebRoot />);
}
