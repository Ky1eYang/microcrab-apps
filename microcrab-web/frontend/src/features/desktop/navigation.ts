export type DesktopNavigationAction = "new" | "search" | "dashboard" | "session";

export interface DesktopNavigation {
  action: DesktopNavigationAction;
  sessionId?: string;
  seq: number;
}

export interface DesktopWorkspaceProps {
  navigation: DesktopNavigation | null;
}
