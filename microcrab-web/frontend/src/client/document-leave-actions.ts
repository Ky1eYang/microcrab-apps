import type { AppAction, AppState } from "./types";

/** Only deliberate UI intents consult draft guards. Incoming scope/permission
 * revocation remains authoritative and must not wait on user confirmation. */
export function documentLeaveSelector(
  action: AppAction,
  state: AppState,
): string | null | undefined {
  switch (action.type) {
    case "ToggleRightRail":
      return state.rightRailCollapsed ? undefined : ".right-sidebar-shell";
    case "SetRightOverlay":
      return action.value || !state.rightOverlayOpen
        ? undefined
        : ".right-sidebar-shell";
    case "SelectViewTab":
      if (state.page === "conversation" && state.viewMode === "plugin-management")
        return action.value === state.viewMode ? undefined : ".client-plugins-page";
      return state.sessionPluginTab
        ? "[data-testid='session-plugin-panel']"
        : undefined;
    case "SelectPluginTab":
      if (state.page === "conversation" && state.viewMode === "plugin-management")
        return ".client-plugins-page";
      return state.sessionPluginTab &&
        state.sessionPluginTab.pluginId !== action.value
        ? "[data-testid='session-plugin-panel']"
        : undefined;
    case "ClosePluginPage":
      return state.pluginWorkspace
        ? ".client-plugin-workspace"
        : state.page === "plugin"
          ? ".client-plugin-expanded-page"
          : state.page === "plugins"
            ? ".client-plugins-page"
            : undefined;
    case "OpenPlugins":
    case "OpenPluginsPage":
      return !state.pluginWorkspace &&
        (state.page === "plugins" ||
          (state.page === "conversation" && state.viewMode === "plugin-management"))
        ? undefined
        : null;
    case "OpenPlugin":
      return state.page === "plugins"
        ? ".client-plugins-page"
        : state.pluginWorkspace?.type === "view" &&
            state.pluginWorkspace.pluginId !== action.id
          ? ".client-plugin-workspace"
          : undefined;
    case "Navigate":
      return action.value === state.page ? undefined : null;
    case "OpenDashboard":
      return state.page === "dashboard" ? undefined : null;
    case "Attach":
      return action.value === state.sessionId && state.page === "conversation"
        ? documentLeaveSelector({ type: "SelectViewTab", value: "chat" }, state)
        : null;
    case "SetProjectSettingsTab":
      return state.popup?.type === "projectSettings" &&
        state.popup.tab === "speakers" &&
        action.value !== "speakers"
        ? "[data-testid='external-speakers']"
        : undefined;
    case "OpenRemoteConnectDialog":
    case "OpenSessionPermissionsDialog":
    case "OpenProjectSettings":
    case "OpenTeamworkSettings":
      if (state.popup?.type === "projectSettings")
        return ".project-settings-dialog";
      return state.popup?.type === "teamworkSettings"
        ? ".teamwork-settings-dialog"
        : undefined;
    case "SetSettingsTab":
      return state.popup?.type === "settings"
        ? state.popup.tab === "session-config" &&
          action.value !== "session-config"
          ? "[data-testid='external-speakers']"
          : undefined
        : undefined;
    case "DismissPopup":
    case "CloseSubAgentDetail":
      if (state.popup?.type === "projectSettings")
        return ".project-settings-dialog";
      if (state.popup?.type === "teamworkSettings")
        return ".teamwork-settings-dialog";
      if (
        state.popup?.type === "settings" &&
        state.popup.tab === "session-config"
      )
        return "[data-testid='external-speakers']";
      return state.popup?.type === "subagentDetail"
        ? "[data-testid='child-turn-composer']"
        : undefined;
    case "SetApiBase":
    case "ResetApiBase":
    case "Logout":
    case "NewChat":
    case "SelectKnownProject":
    case "SelectDraftWorkspace":
    case "SelectSearchSession":
    case "OpenSubAgentDetail":
      return null;
    default:
      return undefined;
  }
}
