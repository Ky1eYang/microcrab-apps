export const DASHBOARD_TABS = [
  "dashboard",
  "library",
  "keys",
  "logs",
  "plugins",
  "agents",
  "settings",
  "instance-overview",
  "instance-settings",
  "instance-providers",
  "instance-agents",
  "instance-limits",
  "instance-history",
] as const;

export type DashboardTab = (typeof DASHBOARD_TABS)[number];

export type DashboardSubTab = "overview" | "cache";

export const CONSOLE_SETTINGS_SECTIONS = [
  "providers",
  "defaults",
  "preferences",
] as const;

export type ConsoleSettingsSection = (typeof CONSOLE_SETTINGS_SECTIONS)[number];

export interface DashboardLocation {
  tab: DashboardTab;
  subTab: DashboardSubTab;
  settings: ConsoleSettingsSection;
}

const VALID_TABS = new Set<string>(DASHBOARD_TABS);
const VALID_SETTINGS = new Set<string>(CONSOLE_SETTINGS_SECTIONS);

export function parseDashboardPath(raw: string): DashboardLocation | null {
  const clean = raw.replace(/^#?\/?|\/$/g, "");
  if (clean === "dashboard" || clean === "admin" || clean === "dashboard/overview") {
    return { tab: "dashboard", subTab: "overview", settings: "providers" };
  }
  if (clean === "dashboard/cache") {
    return { tab: "dashboard", subTab: "cache", settings: "providers" };
  }
  if (!clean.startsWith("dashboard/")) return null;
  const parts = clean.slice("dashboard/".length).split("/").filter(Boolean);
  const first = parts[0] ?? "dashboard";
  if (first === "instance") {
    if (parts.length === 2 && parts[1] === "overview") {
      return { tab: "instance-overview", subTab: "overview", settings: "providers" };
    }
    if (parts.length === 1 || (parts.length === 2 && parts[1] === "settings")) {
      return { tab: "instance-settings", subTab: "overview", settings: "providers" };
    }
    if (parts.length === 2 && parts[1] === "providers") {
      return { tab: "instance-providers", subTab: "overview", settings: "providers" };
    }
    if (parts.length === 2 && parts[1] === "agents") {
      return { tab: "instance-agents", subTab: "overview", settings: "providers" };
    }
    if (parts.length === 2 && parts[1] === "limits") {
      return { tab: "instance-limits", subTab: "overview", settings: "providers" };
    }
    if (parts.length === 2 && parts[1] === "history") {
      return { tab: "instance-history", subTab: "overview", settings: "providers" };
    }
    return { tab: "dashboard", subTab: "overview", settings: "providers" };
  }
  if (first === "settings") {
    const sec = parts[1];
    if (sec === "agents") {
      return { tab: "agents", subTab: "overview", settings: "providers" };
    }
    const settings = VALID_SETTINGS.has(sec ?? "")
      ? (sec as ConsoleSettingsSection)
      : "providers";
    return { tab: "settings", subTab: "overview", settings };
  }
  if (VALID_TABS.has(first)) {
    return { tab: first as DashboardTab, subTab: "overview", settings: "providers" };
  }
  return { tab: "dashboard", subTab: "overview", settings: "providers" };
}

export function dashboardHash(
  tab: DashboardTab,
  options?: { subTab?: DashboardSubTab; settings?: ConsoleSettingsSection },
): string {
  if (tab === "dashboard") {
    return options?.subTab === "cache" ? "#/dashboard/cache" : "#/dashboard";
  }
  if (tab === "settings") {
    return `#/dashboard/settings/${options?.settings ?? "providers"}`;
  }
  if (tab === "instance-overview") {
    return "#/dashboard/instance/overview";
  }
  if (tab === "instance-settings") {
    return "#/dashboard/instance/settings";
  }
  if (tab === "instance-providers") {
    return "#/dashboard/instance/providers";
  }
  if (tab === "instance-agents") {
    return "#/dashboard/instance/agents";
  }
  if (tab === "instance-limits") {
    return "#/dashboard/instance/limits";
  }
  if (tab === "instance-history") {
    return "#/dashboard/instance/history";
  }
  return `#/dashboard/${tab}`;
}
