import type { InspectorTabId } from "./bridge";

export type DesktopNavigationAction = "new" | "search" | "dashboard" | "session" | "stop";

export interface DesktopNavigation {
  action: DesktopNavigationAction;
  sessionId?: string;
  seq: number;
}

export interface DesktopSessionStats {
  activeSessionTitle: string | null;
  runningCount: number;
  pendingApprovalCount: number;
  totalSessions: number;
}

export interface DesktopPluginHealth {
  validationFailed: boolean;
  reason: string | null;
}

export interface DesktopWorkspaceProps {
  navigation: DesktopNavigation | null;
  showTaskOverview: boolean;
  onCloseTaskOverview: () => void;
  inspectorOpen: boolean;
  inspectorTab: InspectorTabId;
  inspectorWidth: number;
  inspectorOverlay: boolean;
  onCloseInspector: () => void;
  onSelectInspectorTab: (tab: InspectorTabId) => void;
  onResizeInspector: (width: number) => void;
  onSessionStats?: (stats: DesktopSessionStats) => void;
  onPluginHealth?: (health: DesktopPluginHealth) => void;
}
