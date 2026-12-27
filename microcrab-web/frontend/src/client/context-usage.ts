import type { NativeStatistics } from "./types";

/** Context-window usage helpers for the bottom-bar Token Usage popover. Pure functions. */

export type GroupKey =
  | "system"
  | "tools"
  | "conversation"
  | "toolResults"
  | "framing";

export interface ContextGroup {
  key: GroupKey;
  bytes: number;
  tokens: number; // estimated tokens (integer)
  windowShare: number | null; // tokens / T_window, null when window unknown
  usedShare: number; // tokens / T_used
}

export type UsageLevel = "normal" | "warn" | "critical" | "over";

type Categories =
  | Partial<NativeStatistics["context"]["categories"]>
  | null
  | undefined;

export const knownNumber = (v: unknown): v is number =>
  typeof v === "number" && Number.isFinite(v) && v >= 0;

export interface PromptMeasurement {
  input_tokens?: number | null;
  freshness?: string | null;
  freshness_reason?: string | null;
}

/**
 * Shared availability rule for the collapsed pill and the usage popover:
 * only a current measurement, or a stale one whose reason is
 * context_changed_since_request (last request), yields a usable T_used.
 */
export function promptMeasurement(prompt: PromptMeasurement | null | undefined) {
  const measured = prompt?.input_tokens;
  const isCurrent = prompt?.freshness === "current" && knownNumber(measured);
  const isLastRequest =
    prompt?.freshness === "stale" &&
    prompt.freshness_reason === "context_changed_since_request" &&
    knownNumber(measured);
  const used: number | null = isCurrent || isLastRequest ? measured! : null;
  return { isCurrent, isLastRequest, used, isStale: isLastRequest };
}

/** Window tokens: null or <= 0 is unknown. */
export function knownWindow(value: unknown): number | null {
  return knownNumber(value) && value > 0 ? value : null;
}

const warned = new Set<string>();
function warnMissing(key: string) {
  const dev = (import.meta as { env?: { DEV?: boolean } }).env?.DEV;
  if (!dev || warned.has(key)) return;
  warned.add(key);
  console.warn(`[context-usage] category "${key}" missing or invalid; treated as 0`);
}

export function groupBytes(categories: Categories) {
  const c = categories ?? {};
  const n = (key: keyof NativeStatistics["context"]["categories"]) => {
    const v = c[key];
    if (knownNumber(v)) return v;
    warnMissing(key);
    return 0;
  };
  return [
    { key: "system" as const, bytes: n("system") },
    { key: "tools" as const, bytes: n("tools") },
    { key: "conversation" as const, bytes: n("user") + n("assistant") },
    { key: "toolResults" as const, bytes: n("tool_result") + n("state") },
    { key: "framing" as const, bytes: n("framing") },
  ];
}

/** Largest remainder method: sum(result) === total exactly. */
export function allocateTokens(total: number, bytes: number[]): number[] | null {
  const sum = bytes.reduce((a, b) => a + b, 0);
  if (!(sum > 0) || !(total >= 0) || !Number.isFinite(total)) return null;
  const raw = bytes.map((b) => (total * b) / sum);
  const out = raw.map(Math.floor);
  const left = total - out.reduce((a, b) => a + b, 0);
  const order = raw
    .map((r, i) => ({ frac: r - Math.floor(r), bytes: bytes[i], i }))
    .sort((a, b) => b.frac - a.frac || b.bytes - a.bytes || a.i - b.i);
  for (let k = 0; k < left && k < order.length; k++) out[order[k].i] += 1;
  return out;
}

export function buildGroups(
  categories: Categories,
  T_used: number,
  T_window: number | null,
): ContextGroup[] | null {
  const groups = groupBytes(categories);
  const alloc = allocateTokens(
    T_used,
    groups.map((g) => g.bytes),
  );
  if (!alloc) return null;
  return groups
    .map((g, i) => ({
      key: g.key,
      bytes: g.bytes,
      tokens: alloc[i],
      windowShare: T_window ? alloc[i] / T_window : null,
      usedShare: T_used > 0 ? alloc[i] / T_used : 0,
    }))
    .filter((g) => g.tokens > 0);
}

export function occupancyLevel(ratio: number | null): UsageLevel | null {
  if (ratio == null || !Number.isFinite(ratio)) return null;
  if (ratio > 1) return "over";
  if (ratio >= 0.85) return "critical";
  if (ratio >= 0.7) return "warn";
  return "normal";
}

/** Compact token format: 573, 1.2k, 12.4k, 100k, 1.2M, 1B. */
export function formatTokensCompact(value: number): string {
  const n = Math.round(value);
  const trim = (s: string) => s.replace(/\.0$/, "");
  if (n < 1000) return String(n);
  if (n < 99_950) return trim((n / 1e3).toFixed(1)) + "k";
  if (n < 999_500) return Math.round(n / 1e3) + "k";
  if (n < 999_500_000) return trim((n / 1e6).toFixed(1)) + "M";
  return trim((n / 1e9).toFixed(1)) + "B";
}

/** Percentage with one decimal; 0 < x < 0.1% renders "<0.1%"; exact 0 renders "0.0%". */
export function formatPercent(ratio: number): string {
  const pct = ratio * 100;
  if (pct > 0 && pct < 0.1) return "<0.1%";
  return `${pct.toFixed(1)}%`;
}
