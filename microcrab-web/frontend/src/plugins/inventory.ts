import { clipUtf16Safe, encodeTreePath } from "./tool-tree-path";
import type { InstalledPlugin } from "./types";

export type PluginInventoryMode = "tree" | "legacy";

export interface PluginChangeHint {
  count: number;
  scopePath?: string;
}

export interface PluginInventoryEntry {
  id: string;
  name: string;
  version: string;
  artifact: string;
  description: string;
}

const CHANGE_COUNTER_RE = /\bChange ([1-9][0-9]*)\.$/;
const SAFE_SCOPE_SEGMENT_RE = /^[a-zA-Z0-9._-]{1,48}$/;
const HEX64_RE = /^[a-f0-9]{64}$/;
const MAX_INVENTORY_ENTRIES = 32;
const MAX_NAME_UNITS = 128;
const MAX_VERSION_UNITS = 128;
const MAX_DESCRIPTION_UNITS = 256;
const MAX_SCOPE_PATH_UNITS = 64;

export function extractChangeCounter(description: unknown): number {
  if (typeof description !== "string") return 0;
  const match = CHANGE_COUNTER_RE.exec(description);
  if (!match) return 0;
  const parsed = Number(match[1]);
  return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : 0;
}

export function extractChangeScopePath(description: unknown): string | undefined {
  if (typeof description !== "string") return undefined;
  const match = /Tools changed under (\/[^ ]+)\. Describe affected tools again\. Change [1-9][0-9]*\.$/.exec(
    description,
  );
  if (!match) return undefined;
  const scopePath = match[1];
  return scopePath.length <= MAX_SCOPE_PATH_UNITS ? scopePath : undefined;
}

/** Builds a safe Web-authored path prefix without copying remote response text or sensitive labels. */
export function safeChangeScopePath(
  pluginId: string,
  resourceId?: string,
): string {
  if (resourceId && SAFE_SCOPE_SEGMENT_RE.test(resourceId)) {
    try {
      const scoped = encodeTreePath(pluginId, [resourceId], true);
      if (scoped.length <= MAX_SCOPE_PATH_UNITS) return scoped;
    } catch {
      // Fall back to provider root prefix.
    }
  }
  return `/${pluginId}/`;
}

export function formatInventoryDescription(
  pluginId: string,
  baseDescription: string,
  hint?: PluginChangeHint,
): string {
  if (!hint || !Number.isSafeInteger(hint.count) || hint.count <= 0) {
    return clipUtf16Safe(baseDescription, MAX_DESCRIPTION_UNITS);
  }
  const prefix =
    hint.scopePath && hint.scopePath.length <= MAX_SCOPE_PATH_UNITS
      ? hint.scopePath
      : `/${pluginId}/`;
  const suffix = `Tools changed under ${prefix}. Describe affected tools again. Change ${hint.count}.`;
  if (suffix.length >= MAX_DESCRIPTION_UNITS) {
    return clipUtf16Safe(suffix, MAX_DESCRIPTION_UNITS);
  }
  const available = MAX_DESCRIPTION_UNITS - suffix.length - 1;
  if (baseDescription.length > 0 && available >= 12) {
    return `${clipUtf16Safe(baseDescription, available)} ${suffix}`;
  }
  return suffix;
}

export interface BuildPluginsInventoryOptions {
  snapshot: readonly InstalledPlugin[];
  isEnabled: (id: string) => boolean;
  isShortRefAvailable: (id: string, artifact: string) => boolean;
  mode: PluginInventoryMode;
  shortArtifacts: boolean;
  hints?: ReadonlyMap<string, PluginChangeHint>;
}

/**
 * Single bounded `plugins` inventory builder shared between
 * `ClientPlugins.preprocess` and active-executor State publication.
 * Matches Server `input_admission.rs` constraints strictly.
 */
export function buildPluginsInventory(
  options: BuildPluginsInventoryOptions,
): PluginInventoryEntry[] {
  const {
    snapshot,
    isEnabled,
    isShortRefAvailable,
    mode,
    shortArtifacts,
    hints,
  } = options;
  const seen = new Set<string>();
  const eligible = snapshot
    .filter((p) => {
      const id = p.manifest.id;
      if (seen.has(id)) return false;
      if (p.status !== "ready" || !isEnabled(id)) return false;
      if (!p.artifact || !HEX64_RE.test(p.artifact)) return false;
      if (mode === "tree" ? p.providesToolTree !== true : !(p.providesLegacyTools ?? p.providesTools)) {
        return false;
      }
      if (shortArtifacts && !isShortRefAvailable(id, p.artifact)) return false;
      seen.add(id);
      return true;
    })
    .sort((a, b) =>
      a.manifest.id < b.manifest.id
        ? -1
        : a.manifest.id > b.manifest.id
          ? 1
          : 0,
    )
    .slice(0, MAX_INVENTORY_ENTRIES);

  return eligible.map((p) => {
    const id = p.manifest.id;
    const artifact = p.artifact!;
    const name = clipUtf16Safe(p.manifest.name, MAX_NAME_UNITS) || id;
    const version = clipUtf16Safe(p.manifest.version, MAX_VERSION_UNITS);
    const description = formatInventoryDescription(
      id,
      p.manifest.description ?? "",
      hints?.get(id),
    );
    return {
      id,
      name,
      version,
      artifact: shortArtifacts ? artifact.slice(0, 16) : artifact,
      description,
    };
  });
}

function normalizeEntryForCompare(raw: unknown): PluginInventoryEntry | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const rec = raw as Record<string, unknown>;
  const keys = Object.keys(rec);
  if (
    keys.some(
      (k) =>
        k !== "id" &&
        k !== "name" &&
        k !== "version" &&
        k !== "artifact" &&
        k !== "description",
    )
  ) {
    return null;
  }
  if (
    typeof rec.id !== "string" ||
    typeof rec.name !== "string" ||
    typeof rec.version !== "string" ||
    typeof rec.artifact !== "string" ||
    (rec.description !== undefined && typeof rec.description !== "string")
  ) {
    return null;
  }
  return {
    id: rec.id,
    name: rec.name,
    version: rec.version,
    artifact: rec.artifact,
    description: typeof rec.description === "string" ? rec.description : "",
  };
}

export function samePluginsInventory(left: unknown, right: unknown): boolean {
  if (!Array.isArray(left) || !Array.isArray(right)) return false;
  if (left.length !== right.length) return false;
  for (let i = 0; i < left.length; i++) {
    const a = normalizeEntryForCompare(left[i]);
    const b = normalizeEntryForCompare(right[i]);
    if (!a || !b) return false;
    if (
      a.id !== b.id ||
      a.name !== b.name ||
      a.version !== b.version ||
      a.artifact !== b.artifact ||
      a.description !== b.description
    ) {
      return false;
    }
  }
  return true;
}
