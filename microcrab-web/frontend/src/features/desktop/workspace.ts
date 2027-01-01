import {
  DESKTOP_LOCAL_API_BASE,
  getDesktopTransportBinding,
  setDesktopTransportBinding,
  type DesktopTransportBinding,
} from "../../client/transport";
import type { DesktopSnapshot } from "./bridge";

export function desktopWorkspaceBinding(snapshot: DesktopSnapshot): DesktopTransportBinding | null {
  if (snapshot.workMode === "local_daemon") {
    if (snapshot.daemonStatus !== "running") return null;
    return { mode: "local_daemon", base: DESKTOP_LOCAL_API_BASE, serverId: null };
  }
  const server = snapshot.servers.find((s) => s.id === snapshot.activeServerId);
  if (!server || snapshot.authStates[server.id]?.kind !== "signed_in") return null;
  return {
    mode: "remote_server",
    base: new URL("/", server.origin).toString(),
    serverId: server.id,
  };
}

export function bindDesktopSnapshot(snapshot: DesktopSnapshot): void {
  const next = desktopWorkspaceBinding(snapshot);
  const previous = getDesktopTransportBinding();
  if (
    previous?.mode === next?.mode &&
    previous?.base === next?.base &&
    previous?.serverId === next?.serverId
  ) {
    return;
  }
  setDesktopTransportBinding(next);
}
