export type WorkMode = "local_daemon" | "remote_server";

export interface ServerProfile {
  id: string;
  label: string;
  origin: string;
  customOrigin?: string | null;
  certSha256Pin?: string | null;
}

export type ServerAuthState =
  | { kind: "signed_out" }
  | { kind: "waiting_browser"; authorize_url: string; started_at_ms: number; expires_at_ms: number }
  | { kind: "signed_in"; display_name: string; owner: string; expires_at: number }
  | { kind: "failed"; reason: string }
  | { kind: "expired"; display_name?: string | null };

export type KeychainStatus =
  | { status: "available" }
  | { status: "unavailable"; reason: string };

export interface DaemonSettings {
  executable?: string | null;
  workDir?: string | null;
  config?: string | null;
}

export interface DaemonNotification {
  id: number;
  sessionId: string;
  kind: string;
  background: boolean;
}

export interface DaemonInfo {
  status: string;
  pid: number | null;
  executable: string | null;
  workDir: string | null;
  config: string | null;
  error: string | null;
  exitCode: number | null;
  runningTasks: number;
  settings: DaemonSettings;
  notifications: DaemonNotification[];
}

export interface DesktopSnapshot {
  daemon?: DaemonInfo | null;
  workMode: WorkMode;
  activeServerId: string | null;
  servers: ServerProfile[];
  authStates: Record<string, ServerAuthState>;
  keychainStatus: KeychainStatus;
  memoryOnlyConsented: boolean;
  daemonStatus: string;
}

export interface ConnectionTestResult {
  reachable: boolean;
  status: number | null;
  latencyMs: number;
  errorKind: "network" | "certificate" | "permission" | null;
  message: string;
}


export type InspectorTabId = "changes" | "trace" | "artifacts" | "subagents" | "plugins";

export interface WindowLayoutState {
  width: number;
  height: number;
  x: number | null;
  y: number | null;
  maximized: boolean;
  sidebarWidth: number;
  sidebarCollapsed: boolean;
  inspectorWidth: number;
  inspectorOpen: boolean;
  inspectorTab: InspectorTabId;
}

export interface PaneLayoutPatch {
  sidebarWidth?: number;
  sidebarCollapsed?: boolean;
  inspectorWidth?: number;
  inspectorOpen?: boolean;
  inspectorTab?: InspectorTabId;
}

export interface OAuthStartPayload {
  authorizeUrl: string;
  redirectUri: string;
  startedAtMs: number;
  expiresAtMs: number;
}

function invokeDesktop<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const internals = (
    window as unknown as {
      __TAURI_INTERNALS__?: { invoke<R>(c: string, a?: Record<string, unknown>): Promise<R> };
    }
  ).__TAURI_INTERNALS__;
  if (!internals) {
    return Promise.reject(new Error("Desktop host bridge is unavailable"));
  }
  return internals.invoke<T>(cmd, args);
}

export const desktopBridge = {
  getSnapshot: () => invokeDesktop<DesktopSnapshot>("desktop_get_snapshot"),
  setWorkMode: (mode: WorkMode, confirmed = false) =>
    invokeDesktop<void>("desktop_set_work_mode", { mode, confirmed }),
  daemonStart: () => invokeDesktop<void>("desktop_daemon_start"),
  daemonStop: (confirmed = false) => invokeDesktop<void>("desktop_daemon_stop", { confirmed }),
  daemonRestart: (confirmed = false) =>
    invokeDesktop<void>("desktop_daemon_restart", { confirmed }),
  daemonLogs: () => invokeDesktop<string[]>("desktop_daemon_logs"),
  daemonCheckExecutable: () => invokeDesktop<string>("desktop_daemon_check_executable"),
  daemonConfigure: (settings: DaemonSettings) =>
    invokeDesktop<void>("desktop_daemon_configure", { settings }),
  dismissDaemonNotification: (id: number) =>
    invokeDesktop<void>("desktop_daemon_dismiss_notification", { id }),
  exit: () => invokeDesktop<void>("desktop_exit"),
  setActiveServer: (serverId: string | null) =>
    invokeDesktop<void>("desktop_set_active_server", { serverId }),
  upsertServer: (profile: ServerProfile) =>
    invokeDesktop<void>("desktop_upsert_server", { profile }),
  deleteServer: (serverId: string) =>
    invokeDesktop<void>("desktop_delete_server", { serverId }),
  acceptMemoryOnlySecrets: () =>
    invokeDesktop<DesktopSnapshot>("desktop_accept_memory_only_secrets"),
  testConnection: (origin: string, certSha256Pin?: string | null) =>
    invokeDesktop<ConnectionTestResult>("desktop_test_server_connection", {
      origin,
      certSha256Pin: certSha256Pin ?? null,
    }),
  startOAuth: (serverId: string, openBrowser: boolean) =>
    invokeDesktop<OAuthStartPayload>("desktop_oauth_start", { serverId, openBrowser }),
  cancelOAuth: (serverId: string) =>
    invokeDesktop<void>("desktop_oauth_cancel", { serverId }),
  logoutServer: (serverId: string) =>
    invokeDesktop<void>("desktop_oauth_logout", { serverId }),
  getLayoutState: () => invokeDesktop<WindowLayoutState>("desktop_get_layout_state"),
  saveLayoutState: (patch: PaneLayoutPatch) =>
    invokeDesktop<WindowLayoutState>("desktop_save_layout_state", { patch }),
  notifyEvent: (sessionId: string, kind: "approval" | "question" | "failed" | "completed") =>
    invokeDesktop<void>("desktop_notify_event", { sessionId, kind }),
};
