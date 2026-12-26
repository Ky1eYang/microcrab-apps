import { toolReferenceProjection } from "../toolReferences";
import { terminalSummary } from "../trajectoryStopReason";
import { toolDisplayStatus, type ToolDisplayStatus } from "../tool-status";
import { t } from "../../i18n";
import { elapsed, isCompactResult, isSubagent, type FeatureBlock } from "../shared";

export interface TrajectoryItem {
  block: FeatureBlock;
  index: number;
  turn: number;
  turnKey: string | null;
  lane: "input" | "message" | "tool" | "sub";
  kind: string;
  label: string;
  summary: string;
  time: string;
  duration: number;
  start: number;
  end: number;
  started: number | null;
  status: string;
  content: string;
}

export interface TimelineAnchor {
  id: string;
  offset: number;
  fraction: number;
  observed: number | null;
}
export interface TimelineRange {
  from: TimelineAnchor;
  to: TimelineAnchor;
  observedIds: string[];
}

// Compressed display coordinates are disposable: delayed clocks can change every
// idle-gap offset. A chosen interval belongs to real clocks, or exact untimed rows.
export function anchorTime(anchor: TimelineAnchor, items: TrajectoryItem[]) {
  const item = items.find((item) => item.block.id === anchor.id);
  return (
    anchor.observed ??
    (item?.started == null
      ? null
      : item.started + anchor.fraction * item.duration)
  );
}
export function anchorAt(
  time: number,
  items: TrajectoryItem[],
): TimelineAnchor | null {
  const timed = items.filter(
    (item) => item.started != null && item.start <= time && item.end >= time,
  );
  const candidates = timed.length ? timed : items;
  const item = candidates.reduce<TrajectoryItem | null>((best, next) => {
    const distance = (row: TrajectoryItem) =>
      Math.max(row.start - time, time - row.end, 0);
    return !best || distance(next) < distance(best) ? next : best;
  }, null);
  if (!item) return null;
  const offset = Math.max(
    0,
    Math.min(item.end - item.start, time - item.start),
  );
  return {
    id: item.block.id,
    offset,
    fraction: offset / Math.max(item.end - item.start, 1),
    observed:
      item.started == null
        ? null
        : item.started + Math.min(item.duration, offset),
  };
}
export function anchorDisplay(anchor: TimelineAnchor, items: TrajectoryItem[]) {
  const observed = anchorTime(anchor, items);
  if (observed != null) {
    const timed = items.filter((item) => item.started != null);
    const item = timed.reduce<TrajectoryItem | null>((best, next) => {
      const distance = (row: TrajectoryItem) =>
        Math.max(
          row.started! - observed,
          observed - (row.started! + Math.max(row.duration, 1)),
          0,
        );
      return !best || distance(next) < distance(best) ? next : best;
    }, null);
    if (item)
      return (
        item.start +
        Math.max(0, Math.min(item.end - item.start, observed - item.started!))
      );
  }
  const item = items.find((item) => item.block.id === anchor.id);
  return item
    ? item.start +
        (anchor.observed == null
          ? anchor.fraction * (item.end - item.start)
          : anchor.offset)
    : null;
}

export function trajectoryLanes() {
  return [
    ["input", t("trajectory.lane.input")],
    ["message", t("trajectory.lane.message")],
    ["tool", t("trajectory.lane.tool")],
    ["sub", t("trajectory.lane.sub")],
  ] as const;
}

function laneOf(kind: string): TrajectoryItem["lane"] {
  if (kind === "user" || kind === "model-request") return "input";
  if (kind === "tool") return "tool";
  if (kind === "subagent" || kind === "internal-assistant") return "sub";
  return "message";
}

function kindOf(block: FeatureBlock) {
  if (block.role === "user" && !isCompactResult(block)) return "user";
  if (block.kind === "internal-assistant") return "internal-assistant";
  if (block.kind === "model-request") return "model-request";
  if (block.kind === "model-generation") return "model-generation";
  if (block.kind === "reasoning") return "thought";
  if (isSubagent(block) || block.tool?.builtin === "delegate")
    return "subagent";
  if (block.kind === "tool") return "tool";
  if (block.kind === "compaction" || isCompactResult(block))
    return "compaction";
  if (block.kind === "error") return "error";
  return "message";
}

function labelOf(block: FeatureBlock, kind: string) {
  if (kind === "user") return t("trajectory.kind.user");
  if (kind === "model-request") return t("timeline.modelInput");
  if (kind === "model-generation") return t("timeline.modelGeneration");
  if (kind === "internal-assistant") return block.payload.auditAssistant ?? "";
  if (kind === "thought") return t("trajectory.kind.thought");
  if (block.tool && (kind === "tool" || kind === "subagent"))
    return block.tool.name ?? "";
  if (kind === "tool") return t("trajectory.kind.tool");
  if (kind === "subagent") return t("trajectory.kind.subagent");
  if (kind === "compaction") return t("trajectory.kind.compaction");
  if (kind === "error") return t("trajectory.kind.error");
  return t("trajectory.kind.message");
}

function summaryOf(block: FeatureBlock) {
  if (block.tool) {
    const projection = toolReferenceProjection(block.tool.input, block.tool.presentation, "arguments");
    const input = projection ? JSON.parse(projection.display) : block.tool.input;
    const value =
      (!projection && block.tool.title) ||
      (typeof input?.command === "string" && input.command) ||
      input?.filePath ||
      input?.path ||
      input?.pattern ||
      "";
    return String(value).replace(/\s+/g, " ").trim();
  }
  return plainSummary(block.payload.text) || terminalSummary(block);
}

/** First meaningful line of Markdown as plain text (no #, *, `, > markers). */
function plainSummary(text: string) {
  const line =
    text
      .split("\n")
      .filter((value) => !/^\s*(```|~~~)/.test(value))
      .map((value) =>
        value
          .replace(
            /^\s{0,3}(?:#{1,6}\s+|>\s?|[-*+]\s+(?:\[[ xX]\]\s+)?|\d+[.)]\s+)/,
            "",
          )
          .replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1")
          .replace(/[*`~]+/g, "")
          // Underscores inside identifiers/filenames (tester_v1_sol.txt) are
          // literal text; only emphasis delimiters at token boundaries go.
          .replace(/(^|[^\p{L}\p{N}_])_+(?=[^\s_])/gu, "$1")
          .replace(/([^\s_])_+(?=$|[^\p{L}\p{N}_])/gu, "$1")
          .replace(/^>\s?/, "")
          .trim(),
      )
      .find((value) => value && !/^[-|:\s]+$/.test(value)) ?? "";
  return line.replace(/\s+/g, " ").slice(0, 220);
}

export function timeOf(ms: number | null) {
  if (ms == null) return "—";
  return ms >= 1000 ? `${(ms / 1000).toFixed(2)}s` : `${ms}ms`;
}

function statusOf(block: FeatureBlock) {
  if (
    ["internal-assistant", "model-request", "model-generation"].includes(
      block.kind,
    )
  )
    return block.payload.auditStatus === "cancelled"
      ? "cancelled"
      : block.payload.auditStatus === "failed"
        ? "error"
        : block.payload.auditStatus === "succeeded"
          ? "done"
          : block.payload.auditStatus === "pending"
            ? "awaiting-result"
            : "unknown";
  if (
    block.stream === "cancelled" ||
    block.payload.failure?.code === "cancelled" ||
    (typeof block.payload.stopReason === "object" &&
      block.payload.stopReason?.reason === "cancelled") ||
    block.payload.stopReason === "cancelled"
  )
    return "cancelled";
  if (block.tool) {
    if (block.displayExecutionStatus) return block.displayExecutionStatus;
    const status = toolDisplayStatus(block.tool.status);
    const outcome = block.payload.auditToolOutcome;
    if (status === "cancelled" || status === "interrupted") return status;
    if (outcome === "cancelled") return "cancelled";
    if (status === "failed" || outcome === "failed") return "failed";
    return outcome === "succeeded" ? "succeeded" : status;
  }
  if (block.kind === "reasoning") {
    if (
      block.payload.auditStatus === "failed" ||
      ["error", "failed"].includes(block.stream)
    )
      return "error";
    if (
      block.endedMs != null ||
      block.stream === "complete" ||
      block.stream === "done"
    )
      return "done";
    return block.stream === "streaming" ? "running" : "unknown";
  }
  if (block.kind === "error") return "error";
  return "done";
}

/** Same glyph vocabulary as the conversation tool rows. */
export function trajectoryGlyph(item: TrajectoryItem): ToolDisplayStatus | null {
  const status = item.status;
  if (["error", "failed"].includes(status)) return "failed";
  if (status === "cancelled") return "cancelled";
  if (["running", "thinking", "pending"].includes(status)) return "running";
  if (["unknown", "awaiting-result"].includes(status)) return "unknown";
  if (item.block.tool) {
    const display = toolDisplayStatus(item.block.tool.status);
    return display === "succeeded" ? "succeeded" : display;
  }
  return null;
}

export function statusLabel(status: string) {
  if (status === "cancelled") return t("stopReason.cancelled");
  if (status === "awaiting-result") return t("trajectory.status.awaitingResult");
  if (status === "unknown") return t("trajectory.status.unconfirmed");
  if (isFailed(status)) return t("tools.status.failed");
  if (status === "thinking") return t("trajectory.status.inProgress");
  if (status === "done") return t("tools.status.succeeded");
  return t(`tools.status.${toolDisplayStatus(status)}`);
}

export function stamp(ms?: number | null) {
  if (ms == null || !Number.isFinite(ms)) return t("trajectory.notRecorded");
  return new Date(ms).toLocaleString("sv-SE").replace("T", " ");
}

export function timeRange(block: FeatureBlock) {
  const started = block.startedMs ?? block.tool?.startedMs;
  const ended = block.endedMs ?? block.tool?.endedMs;
  const start = stamp(started);
  if (started == null) return start;
  return `${start} – ${ended == null ? t(statusOf(block) === "running" ? "trajectory.range.running" : "trajectory.range.endNotRecorded") : stamp(ended)}`;
}

export function hasRequestDelta(item: TrajectoryItem) {
  return (
    (item.kind === "model-request" || item.kind === "internal-assistant") &&
    typeof item.block.payload.auditSelector?.call_id === "string" &&
    Boolean(item.block.payload.auditSelector.call_id)
  );
}

export function hasRequestInfo(item: TrajectoryItem) {
  return (
    item.kind === "user" ||
    item.kind === "tool" ||
    (item.kind === "subagent" && Boolean(item.block.tool)) ||
    ((item.kind === "message" || item.kind === "thought") &&
      item.block.role === "assistant") ||
    item.kind === "internal-assistant" ||
    item.kind === "model-request" ||
    item.kind === "model-generation"
  );
}

export function toolNumber(item: TrajectoryItem) {
  const id = item.block.displayExecutionId ?? item.block.executionId;
  return item.block.tool &&
    typeof id === "number" &&
    Number.isSafeInteger(id) &&
    id > 0
    ? `#${id}`
    : null;
}

export function itemTitle(item: TrajectoryItem) {
  const number = toolNumber(item);
  return number ? `${item.label} ${number}` : item.label;
}

export function isFailed(status: string) {
  return status === "error" || status === "failed";
}

export function tabsFor(item: TrajectoryItem) {
  const tabs =
    item.kind === "tool" || item.kind === "subagent"
      ? [
          ["overview", t("trajectory.tab.overview")],
          ["input", t("trajectory.tab.input")],
          ["output", t("trajectory.tab.output")],
          ["schema", "Schema"],
        ]
      : [
          ["overview", t("trajectory.tab.overview")],
          ["preview", t("trajectory.tab.preview")],
          ["raw", t("trajectory.tab.raw")],
        ];
  if (hasRequestDelta(item)) tabs.push(["delta", t("timeline.requestDelta")]);
  if (hasRequestInfo(item) || item.kind === "subagent")
    tabs.push(["request-info", t("trajectory.tab.requestInfo")]);
  return tabs;
}

function contentOf(block: FeatureBlock) {
  const parts: string[] = [];
  if (block.tool) {
    parts.push(`${block.tool.name}`);
    if (block.tool.input != null)
      parts.push(
        toolReferenceProjection(block.tool.input, block.tool.presentation, "arguments")?.display ??
        (typeof block.tool.input === "string" ? block.tool.input : JSON.stringify(block.tool.input, null, 2)),
      );
  }
  const output = toolReferenceProjection(block.payload.text, block.payload.toolPresentation, "result")?.display ?? block.payload.text;
  if (output.trim()) parts.push(output.trim());
  return parts.join("\n\n");
}

export function buildItems(blocks: FeatureBlock[]): TrajectoryItem[] {
  let turn = 0;
  let localTurn: string | null = null;
  const raw = blocks.map((block, index) => {
    const kind = kindOf(block);
    if (kind === "user") {
      turn += 1;
      localTurn = `input:${block.id}`;
    }
    const position = block.position ?? block.preview;
    const turnKey =
      position?.epoch != null && position.turn != null
        ? `${position.epoch}:${position.turn}`
        : localTurn;
    const duration = Math.max(0, elapsed(block) ?? 0);
    const started = block.startedMs ?? block.payload.auditTimelineAt;
    return {
      block,
      index: index + 1,
      turn: position?.turn ?? turn,
      turnKey,
      lane: laneOf(kind),
      kind,
      label: labelOf(block, kind),
      summary: summaryOf(block),
      time: timeOf(elapsed(block)),
      duration,
      started: started != null && Number.isFinite(started) ? started : null,
      status: statusOf(block),
      content: contentOf(block),
    };
  });
  const ordered = raw
    .filter((item) => item.started != null)
    .sort(
      (left, right) =>
        (left.started ?? 0) - (right.started ?? 0) || left.index - right.index,
    );
  const removed = new Map<number, number>();
  let idle = 0;
  let covered: number | null = null;
  for (const item of ordered) {
    const started = item.started ?? 0;
    if (covered != null && started > covered) idle += started - covered;
    removed.set(item.index, idle);
    const end = started + item.duration;
    covered = covered == null ? end : Math.max(covered, end);
  }
  let cursor = ordered.length ? ordered[0].started! : 0;
  return raw.map((item) => {
    const start =
      item.started == null
        ? cursor
        : item.started - (removed.get(item.index) ?? 0);
    cursor = Math.max(cursor, start + Math.max(item.duration, 1));
    return {
      ...item,
      start,
      end: start + Math.max(item.duration, 1),
    };
  });
}

