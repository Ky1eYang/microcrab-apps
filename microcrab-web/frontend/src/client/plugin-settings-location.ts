import type { AppState } from "./types";

export function isPluginSettingsLocation(
  state: Pick<AppState, "page" | "sessionId" | "viewMode" | "popup" | "pluginWorkspace">,
): boolean {
  if (state.pluginWorkspace) return false;
  if (state.page === "plugins") return state.sessionId === null;
  return (
    state.page === "conversation" &&
    state.sessionId !== null &&
    state.viewMode === "plugin-management" &&
    state.popup.type !== "subagentDetail"
  );
}
