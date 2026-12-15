import { hostPreferenceScope } from "../client/host-locators";

export const RECENT_MODEL_LIMIT = 8;
export const recentModelScope = hostPreferenceScope;

export function readRecentModels(scope: string | null): string[] {
  if (!scope) return [];
  try {
    const stored: unknown = JSON.parse(
      localStorage.getItem(`microcrab.recent-models.v1:${scope}`) ?? "[]",
    );
    return Array.isArray(stored)
      ? [...new Set(stored.filter((key): key is string => typeof key === "string"))]
      : [];
  } catch {
    return [];
  }
}

export function rememberModel(scope: string | null, key: string) {
  if (!scope) return;
  const keys = [key, ...readRecentModels(scope).filter((item) => item !== key)];
  try {
    localStorage.setItem(
      `microcrab.recent-models.v1:${scope}`,
      JSON.stringify(keys.slice(0, RECENT_MODEL_LIMIT)),
    );
  } catch {
    // Local storage can be unavailable.
  }
}
