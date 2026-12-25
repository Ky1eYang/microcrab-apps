import "./client/crypto";
import "./styles/tokens.css";
import "./styles/base.css";
import { useClientPlugins } from "./state";
import {
  hasActiveSessionSidebarPlugin,
  sessionTabPlugins,
  selectedSessionPlugin,
} from "./plugins/session-tabs";
import { PluginWorkspaceDialog } from "./plugins/PluginWorkspaceDialog";
import { PluginSubmitNotice } from "./plugins/PluginSidebar";
import { PluginsPage } from "./plugins/PluginsPage";
import { ExpandedPluginPage } from "./plugins/ExpandedPluginPage";
import "./features/action-menu.css";
import "./features/plugin-block-variants.css";
import "./styles/client-plugins.css";
import "./styles/plugins.css";
import { pluginsDisabled } from "./client/build-identity";
import { reportDiagnostic } from "./client/diagnostics";
import { preference } from "./client/storage";
import { syncLocaleFromPreference, t } from "./i18n";
import { RecoveredDrafts } from "./features/RecoveredDrafts";
import { LoginPage } from "./login";
import { Component, useEffect, useRef, useState, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { AppProvider, useAppFields, useAppSelector } from "./state";
import { Icon, useMenuEscape } from "./features/shared";
import { SessionRail } from "./shell/SessionRail";
import { Header } from "./shell/Header";
import { HomePage } from "./shell/HomePage";
import { ConversationPage } from "./features/conversation/ConversationPage";
import { RightRail } from "./features/rightRail";
import { DashboardPage } from "./features/management";
import { PopupView } from "./features/popups";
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
      {dashboard && <DashboardPage />}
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
          <PluginSubmitNotice />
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
                <ConversationPage active={state.page === "conversation"} />
              </div>
            )}
            {state.page === "plugins" ? (
              <PluginsPage layout="standalone" sessionId={null} />
            ) : state.page === "plugin" ? (
              <ExpandedPluginPage />
            ) : state.page !== "conversation" && !dashboard ? (
              <HomePage />
            ) : null}
          </main>
        </div>
        <RightRail />
      </div>
      <PluginWorkspaceDialog />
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
  return (
    <ErrorBoundary>
      {isLoginView ? (
        <LoginPage />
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
