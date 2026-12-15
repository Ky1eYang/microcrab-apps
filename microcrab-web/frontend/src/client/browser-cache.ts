import {
  clearAllSshLocalCache,
  getSshLocalCacheSummary,
  SSH_LOCAL_DB_NAME,
} from "./ssh-local-store";

export interface BrowserIndexedDbEntry {
  readonly name: string;
  readonly kind: "ssh_local" | "plugins" | "other";
  readonly detail: string;
}

export interface BrowserCacheSnapshot {
  readonly sshProfiles: number;
  readonly sshKeys: number;
  readonly databases: readonly BrowserIndexedDbEntry[];
  readonly localStorageKeys: readonly string[];
}

function classifyDb(name: string): BrowserIndexedDbEntry["kind"] {
  if (name === SSH_LOCAL_DB_NAME) return "ssh_local";
  if (name.startsWith("microcrab.client-plugins.")) return "plugins";
  return "other";
}

export async function inspectBrowserCache(): Promise<BrowserCacheSnapshot> {
  const sshSummary = await getSshLocalCacheSummary().catch(() => ({
    profileCount: 0,
    keyCount: 0,
  }));

  const dbNames = new Set<string>();
  if (sshSummary.profileCount > 0 || sshSummary.keyCount > 0) {
    dbNames.add(SSH_LOCAL_DB_NAME);
  }
  if (
    typeof indexedDB !== "undefined" &&
    typeof indexedDB.databases === "function"
  ) {
    try {
      const list = await indexedDB.databases();
      for (const info of list) {
        if (info.name && info.name.startsWith("microcrab.")) {
          dbNames.add(info.name);
        }
      }
    } catch {
      // Ignore browsers that forbid indexedDB.databases().
    }
  }

  const databases: BrowserIndexedDbEntry[] = [...dbNames]
    .sort()
    .map((name) => ({
      name,
      kind: classifyDb(name),
      detail:
        name === SSH_LOCAL_DB_NAME
          ? `${sshSummary.profileCount} / ${sshSummary.keyCount}`
          : name.startsWith("microcrab.client-plugins.")
            ? "client-plugins"
            : "indexedDB",
    }));

  const localStorageKeys: string[] = [];
  if (typeof localStorage !== "undefined") {
    for (let i = 0; i < localStorage.length; i++) {
      const key = localStorage.key(i);
      if (
        key &&
        key.startsWith("microcrab.") &&
        !key.startsWith("microcrab.ui.")
      ) {
        localStorageKeys.push(key);
      }
    }
    localStorageKeys.sort();
  }

  return {
    sshProfiles: sshSummary.profileCount,
    sshKeys: sshSummary.keyCount,
    databases,
    localStorageKeys,
  };
}

export async function deleteIndexedDb(name: string): Promise<void> {
  if (name === SSH_LOCAL_DB_NAME) {
    await clearAllSshLocalCache();
  }
  if (typeof indexedDB === "undefined") return;
  await new Promise<void>((resolve, reject) => {
    const req = indexedDB.deleteDatabase(name);
    req.onsuccess = () => resolve();
    req.onerror = () =>
      reject(
        new Error(
          `Failed deleting IndexedDB ${name}: ${req.error?.message ?? "unknown"}`,
        ),
      );
    req.onblocked = () => resolve();
  });
}

export function clearLocalStorageMicrocrab(
  excludePrefixes: readonly string[] = ["microcrab.ui."],
): number {
  if (typeof localStorage === "undefined") return 0;
  const toRemove: string[] = [];
  for (let i = 0; i < localStorage.length; i++) {
    const key = localStorage.key(i);
    if (!key || !key.startsWith("microcrab.")) continue;
    if (excludePrefixes.some((prefix) => key.startsWith(prefix))) continue;
    toRemove.push(key);
  }
  for (const key of toRemove) {
    localStorage.removeItem(key);
  }
  return toRemove.length;
}
