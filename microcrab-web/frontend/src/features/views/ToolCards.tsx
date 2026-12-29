import { toolReferenceProjection } from "../toolReferences";
import { t } from "../../i18n";
import { childText } from "../childPresentation";
import {
  Fragment,
  type ReactNode,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  memo,
} from "react";
import { useAppDispatch, useImageRetryBridge } from "../../state";
import {
  useConversationBlock,
  useConversationBlocks,
} from "../conversation/registry-context";
import { Payload } from "../Payload";
import {
  CHILD_STATUS_ICON,
  childDisplayStatus,
  TOOL_STATUS_ICON,
  isActiveToolStatus,
  type ToolDisplayStatus,
  toolDisplayStatus,
  toolOutcomeCounts,
} from "../tool-status";
import { ConversationImages } from "../composer/Images";
import {
  Icon,
  childId,
  elapsed,
  lower,
  type FeatureBlock,
} from "../shared";

import { Markdown } from "./Markdown";
import { ToolMediaAttachment } from "./ToolMediaAttachment";
export function Think({
  text,
  streaming,
  incomplete = false,
}: {
  text: string;
  streaming: boolean;
  incomplete?: boolean;
}) {
  const [expanded, setExpanded] = useState(streaming);
  useEffect(() => {
    if (!streaming) setExpanded(false);
  }, [streaming]);
  const count = [...text].length;
  return (
    <div
      className="think-card"
      data-testid="think-block"
      data-expanded={expanded}
      data-streaming={streaming}
      data-incomplete={incomplete}
    >
      <div className="think-header" onClick={() => setExpanded(!expanded)}>
        <div className="think-badge">
          <span className="think-title">
            {t(
              incomplete
                ? "think.incomplete"
                : streaming
                  ? "think.streaming"
                  : "think.done",
            )}
          </span>
          {!streaming && count > 0 && (
            <span className="think-summary">
              {t("think.chars", {
                count: count >= 1000 ? `${(count / 1000).toFixed(1)}k` : count,
              })}
            </span>
          )}
        </div>
        <button
          className="think-toggle-btn"
          type="button"
          aria-expanded={expanded}
          onClick={(e) => {
            e.stopPropagation();
            setExpanded(!expanded);
          }}
        >
          {t(expanded ? "common.collapse" : "common.expand")}
          <Icon name={expanded ? "up" : "down"} size={12} aria-hidden="true" />
        </button>
      </div>
      {expanded && (
        <div className="think-content">
          <Markdown text={text} allowImages={false} rich={{ streaming }} />
        </div>
      )}
    </div>
  );
}
export function CompactionSummaryCard({
  title,
  summary,
  shadowedCount,
  streaming = false,
  id,
}: {
  title?: string;
  summary?: string;
  shadowedCount?: number;
  streaming?: boolean;
  id?: string;
}) {
  const [expanded, setExpanded] = useState(false);
  const hasSummary = !!summary?.trim();
  return (
    <div className="compaction-row" id={id}>
      <button
        className="compaction-header-btn"
        type="button"
        aria-expanded={hasSummary ? expanded : undefined}
        disabled={!hasSummary}
        onClick={() => setExpanded(!expanded)}
      >
        <span className="compaction-leading-slot">
          <Icon name="database" className="compaction-icon" />
          {hasSummary && (
            <Icon
              name="chevron"
              size={12}
              className={`compaction-chevron${expanded ? " open" : ""}`}
            />
          )}
        </span>
        <span className="compaction-title">
          {title ?? t("compaction.title")}
        </span>
        <span className="compaction-sep" aria-hidden="true" />
        <span className="compaction-stats-label">
          {streaming
            ? t("compaction.streaming")
            : shadowedCount
              ? t("compaction.count", { count: shadowedCount })
              : t("compaction.done")}
        </span>
      </button>
      {expanded && hasSummary && (
        <div className="compaction-body">
          <Markdown text={summary!} allowImages={false} rich={{ streaming }} />
        </div>
      )}
    </div>
  );
}
export function toolArgsSummary(block: FeatureBlock) {
  const tool = block.tool;
  const projection = toolReferenceProjection(tool?.input, tool?.presentation, "arguments");
  if (!projection && tool?.title?.trim()) return tool.title.trim();
  const input = projection ? JSON.parse(projection.display) : tool?.input;
  if (!input) return "";
  return typeof input === "string"
    ? input
    : Object.entries(input)
        .filter(([, value]) =>
          ["string", "number", "boolean"].includes(typeof value),
        )
        .map(([key, value]) => `${key}=${String(value).replace(/\s+/g, " ")}`)
        .join(", ");
}
type ToolProps = {
  block: FeatureBlock;
  interactionKey?: string;
  isOpen?: boolean;
  onToggle?: () => void;
};
export function Tool(props: ToolProps) {
  const { block, version, locale } = useConversationBlock(props.block);
  const handlers = useRef(props);
  handlers.current = props;
  const onToggle = useCallback(() => handlers.current.onToggle?.(), []);
  return (
    <ToolContent
      {...props}
      block={block}
      version={version}
      locale={locale}
      onToggle={props.onToggle ? onToggle : undefined}
    />
  );
}
const ToolContent = memo(function ToolContent({
  block,
  isOpen,
  onToggle,
  interactionKey,
}: ToolProps & { version: number | string; locale?: string }) {
  const { retryEpoch, onCanonicalLoaded } = useImageRetryBridge();
  const [local, setLocal] = useState(false);
  const expanded = isOpen ?? local;
  const name = block.tool?.name ?? "tool";
  const rawStatus = block.tool?.status;
  const status = toolDisplayStatus(rawStatus);
  const summary = toolArgsSummary(block);
  const ms = elapsed(block);
  const duration =
    ms == null ? null : ms < 1000 ? `${ms}ms` : `${(ms / 1000).toFixed(1)}s`;
  const bodyId = useId();
  const noInput =
    block.tool?.input == null || JSON.stringify(block.tool.input) === "{}";
  const statusLabel = t(`tools.status.${status}`);
  const active = isActiveToolStatus(status);
  return (
    <div
      className="tool-accordion-row"
      data-reading-id={interactionKey ?? block.id}
      data-interaction-key={interactionKey}
      data-expanded={expanded}
      data-status={status}
    >
      <button
        type="button"
        className="tool-accordion-header"
        data-testid="tool-row"
        data-tool={name}
        data-status={status}
        data-raw-status={rawStatus ?? undefined}
        aria-expanded={expanded}
        aria-controls={bodyId}
        aria-busy={active || undefined}
        aria-label={`${name} · ${summary || name} · ${statusLabel}`}
        onClick={() => (onToggle ? onToggle() : setLocal(!local))}
      >
        <span
          className="tool-status-glyph"
          data-testid="tool-status-glyph"
          data-status={status}
          aria-hidden="true"
        >
          <Icon name={TOOL_STATUS_ICON[status]} size={14} />
        </span>
        <span className="tool-name">{name}</span>
        <span className="tool-dot-sep" />
        <span className="tool-summary-text" title={summary || undefined}>
          {summary || name}
        </span>
        {status === "running" && duration ? (
          <span className="tool-duration-tag">{duration}</span>
        ) : status === "succeeded" && ms != null && ms >= 200 ? (
          <span className="tool-duration-tag">{duration}</span>
        ) : null}
        {status !== "succeeded" && (
          <span
            className="tool-status-label"
            data-testid="tool-status-label"
            data-status={status}
          >
            {statusLabel}
          </span>
        )}
        <span className="tool-chevron-icon">
          <Icon name="chevron" />
        </span>
      </button>
      {expanded && (
        <div id={bodyId} className="tool-accordion-body tool-expanded-body">
          <Payload
            label={t("tools.arguments")}
            value={noInput ? null : block.tool?.input}
            projection={toolReferenceProjection(block.tool?.input, block.tool?.presentation, "arguments")}
            testid="tool-payload-input"
            variant="trajectory"
            dialogTitle={`${name} · ${t("tools.arguments")}`}
          />
          <Payload
            label={t(status === "failed" ? "tools.error" : "tools.output")}
            status={status === "failed" ? "error" : status}
            value={block.payload.text}
            projection={toolReferenceProjection(block.payload.text, block.payload.toolPresentation, "result")}
            testid="tool-payload-output"
            variant="trajectory"
            dialogTitle={`${name} · ${t(status === "failed" ? "tools.error" : "tools.output")}`}
            empty={noInput && !block.payload.mediaAttachments?.length ? t("tools.noContent") : undefined}
          />
          {!!block.payload.attachments?.length && (
            <ConversationImages
              images={block.payload.attachments}
              retryEpoch={retryEpoch}
              onCanonicalLoaded={onCanonicalLoaded}
            />
          )}
          {block.payload.mediaAttachments?.map((attachment) => (
            <ToolMediaAttachment
              key={`${block.id}:${attachment.partIndex}`}
              attachment={attachment}
            />
          ))}
        </div>
      )}
    </div>
  );
});
export interface ToolGroupPresentation {
  expanded?: boolean;
  onExpandedChange?: (expanded: boolean) => void;
  openId?: string | null;
  onOpenChange?: (id: string | null) => void;
  partial?: boolean;
  grouped?: boolean;
  onStatusesObserved?: (
    statuses: readonly ToolDisplayStatus[],
    group: HTMLElement,
  ) => void;
  rowKey?: (block: FeatureBlock) => string;
  renderBlockSlot?: (
    block: FeatureBlock,
    placement: "before" | "after",
  ) => ReactNode;
}
export function ToolAccordionGroup({
  tools: fallback,
  expanded: controlledExpanded,
  onExpandedChange,
  openId: controlledOpenId,
  onOpenChange,
  partial = false,
  grouped = false,
  onStatusesObserved,
  rowKey,
  renderBlockSlot,
}: { tools: FeatureBlock[] } & ToolGroupPresentation) {
  const tools = useConversationBlocks(fallback);
  const group = useRef<HTMLDivElement>(null);
  const [localExpanded, setExpanded] = useState(false);
  const [localOpenId, setOpenId] = useState<string | null>(null);
  const expanded = controlledExpanded ?? localExpanded;
  const openId =
    controlledOpenId === undefined ? localOpenId : controlledOpenId;
  const statuses = tools.map((b) => toolDisplayStatus(b.tool?.status));
  useLayoutEffect(() => {
    if (group.current) onStatusesObserved?.(statuses, group.current);
  });
  const outcomes = toolOutcomeCounts(statuses);
  const executingCount = (outcomes.running ?? 0) + (outcomes.cancelling ?? 0);
  const groupStatus =
    executingCount > 0
      ? "running"
      : outcomes.failed
        ? "failed"
        : statuses.length && outcomes.succeeded === statuses.length
          ? "succeeded"
          : "mixed";
  const glyphs = [
    ...(executingCount > 0
      ? [
          {
            status: "running" as const,
            count: executingCount,
            label: t("tools.runningCount", { count: executingCount }),
          },
        ]
      : []),
    ...(
      [
        ["failed", "tools.failedCount"],
        ["cancelled", "tools.cancelledCount"],
        ["interrupted", "tools.interruptedCount"],
        ["unknown", "tools.unknownCount"],
      ] as const
    )
      .filter(([status]) => outcomes[status])
      .map(([status, key]) => ({
        status,
        count: outcomes[status] ?? 0,
        label: t(key, { count: outcomes[status] ?? 0 }),
      })),
  ];
  const title = t(
    grouped
      ? partial
        ? "conversation.toolGroupCountLoaded"
        : "conversation.toolGroupCount"
      : partial
        ? "conversation.toolCountLoaded"
        : "conversation.toolCount",
    { count: tools.length },
  );
  const previewNames: string[] = [];
  if (!expanded) {
    const activeNames = tools
      .filter((b) => isActiveToolStatus(toolDisplayStatus(b.tool?.status)))
      .map((b) => b.tool?.name?.trim() || "")
      .filter(Boolean);
    const source = activeNames.length
      ? activeNames
      : tools.map((b) => b.tool?.name?.trim() || "").filter(Boolean);
    for (const name of source) {
      if (!previewNames.includes(name)) previewNames.push(name);
    }
  }
  const previewLabel = previewNames.length
    ? previewNames.slice(0, 3).join(", ") +
      (previewNames.length > 3 ? ` +${previewNames.length - 3}` : "")
    : "";
  return (
    <div
      ref={group}
      className="tool-accordion-group"
      data-testid="tool-group"
      data-status={groupStatus}
    >
      <button
        type="button"
        className="tool-accordion-group-header"
        aria-expanded={expanded}
        onClick={() => (onExpandedChange ?? setExpanded)(!expanded)}
      >
        <span className="group-header-left">
          <span className="tool-group-title tool-group-seg">{title}</span>
          {previewLabel && (
            <span className="tool-group-preview" aria-hidden="true">
              {previewLabel}
            </span>
          )}
          {glyphs.length > 0 && (
            <span
              className="tool-group-glyphs"
              data-testid="tool-group-outcomes"
              data-expanded={expanded}
            >
              {glyphs.map(({ status, count, label }) => (
                <span
                  key={status}
                  className="tool-group-glyph"
                  data-status={status}
                  title={label}
                >
                  <span
                    className="tool-status-glyph"
                    data-status={status}
                    aria-hidden="true"
                  >
                    <Icon name={TOOL_STATUS_ICON[status]} size={12} />
                  </span>
                  {count > 0 && (
                    <span className="tool-group-glyph-count" aria-hidden="true">
                      {count}
                    </span>
                  )}
                  <span className="sr-only">{label}</span>
                </span>
              ))}
            </span>
          )}
        </span>
        <span className="group-header-right">
          <span className="group-toggle-btn" data-open={expanded}>
            <Icon name="chevron" size={14} />
          </span>
        </span>
      </button>
      {expanded && (
        <div className="tool-accordion-items">
          {tools.map((b) => (
            <Fragment key={rowKey?.(b) ?? b.id}>
              {renderBlockSlot?.(b, "before")}
              <Tool
                interactionKey={rowKey?.(b)}
                block={b}
                isOpen={openId === b.id}
                onToggle={() => {
                  const id = b.id;
                  (onOpenChange ?? setOpenId)(openId === id ? null : id);
                }}
              />
              {renderBlockSlot?.(b, "after")}
            </Fragment>
          ))}
        </div>
      )}
    </div>
  );
}
/** Display-layer status kind for subagent chrome (card / group / menu).
 * Absent status is `unknown`; never inferred as completed. */
const subagentStatusKind = childDisplayStatus;

export function SubagentAccordionGroup({
  blocks: fallback,
  readOnly = false,
  renderBlockSlot,
}: {
  blocks: FeatureBlock[];
  readOnly?: boolean;
  renderBlockSlot?: (
    block: FeatureBlock,
    placement: "before" | "after",
  ) => ReactNode;
}) {
  const blocks = useConversationBlocks(fallback);
  const dispatch = useAppDispatch();
  const [expanded, setExpanded] = useState(false);
  const uniqueBlocks = useMemo(() => {
    const map = new Map<string, FeatureBlock>();
    for (const b of blocks) {
      const id = childId(b) || b.id;
      const prev = map.get(id);
      const prevHasText =
        prev &&
        prev.payload.text.trim() &&
        !prev.payload.text.trim().startsWith("SubAgent (");
      const bHasText =
        b.payload.text.trim() &&
        !b.payload.text.trim().startsWith("SubAgent (");
      if (!prev || (!prevHasText && bHasText)) {
        map.set(id, b);
      }
    }
    return Array.from(map.values());
  }, [blocks]);

  const running = uniqueBlocks.some(
    (b) =>
      lower(b.stream) === "streaming" ||
      (b.tool?.childBinding === "execution" &&
        ["running", "cancelling"].includes(b.tool.status ?? "")) ||
      b.payload.structured?.status === "busy",
  );

  return (
    <div className="tool-accordion-group subagent-accordion-group">
      <button
        type="button"
        className="tool-accordion-group-header"
        aria-expanded={expanded}
        onClick={() => setExpanded(!expanded)}
      >
        <span className="group-header-left">
          <span className="tool-group-title">
            {t(running ? "subagent.groupRunning" : "subagent.groupDispatched", {
              count: uniqueBlocks.length,
            })}
          </span>
        </span>
        <span className="group-header-right">
          <span className="group-toggle-btn" data-open={expanded}>
            <Icon name="chevron" size={14} />
          </span>
        </span>
      </button>
      {expanded && (
        <div className="tool-accordion-items subagent-accordion-items">
          {uniqueBlocks.map((b) => {
            const id = childId(b);
            const kind = subagentStatusKind(
              lower(b.stream) === "streaming"
                ? "running"
                : (b.tool?.childBinding
                    ? childText(b.tool.status)
                    : childText(b.payload.structured?.status)) ||
                    // Legacy builtin receipts project "completed" explicitly;
                    // anything absent stays unknown.
                    (b.tool?.childBinding === "legacy" ? b.tool?.status : ""),
            );
            const title =
              childText(b.tool?.childTarget) ||
              b.payload.text.trim() ||
              childText(b.tool?.input?.prompt) ||
              childText(b.payload.structured?.title) ||
              `SubAgent (${id})`;
            return (
              <Fragment key={b.id || id}>
                {renderBlockSlot?.(b, "before")}
                <div
                  className="subagent-group-item"
                  data-readonly={readOnly ? "true" : undefined}
                  title={readOnly ? t("subagent.readOnly") : undefined}
                  onClick={(e) => {
                    e.stopPropagation();
                    if (id && !readOnly)
                      dispatch({ type: "OpenSubAgentDetail", value: id });
                  }}
                >
                  <span
                    className={`subagent-status-dot-sm ${kind === "succeeded" ? "completed" : kind}`}
                    data-status={kind}
                    aria-hidden="true"
                  />
                  <span className="subagent-item-title">{title}</span>
                  <span
                    className="subagent-item-status"
                    data-testid="subagent-item-status"
                    data-status={kind}
                  >
                    {t(`subagent.status.${kind}`)}
                  </span>
                  <button
                    className="subagent-item-detail-btn"
                    type="button"
                    disabled={!id || readOnly}
                    title={readOnly ? t("subagent.readOnly") : undefined}
                  >
                    {id ? t("subagent.details") : t("subagent.awaitingReceipt")}
                  </button>
                </div>
                {renderBlockSlot?.(b, "after")}
              </Fragment>
            );
          })}
        </div>
      )}
    </div>
  );
}
/** Raw status for a child card: structured/bound status, a legacy
 * "title · status" suffix, streaming → running; otherwise unknown. */
export function subagentCardRawStatus(block: FeatureBlock) {
  const structuredStatus = block.tool?.childBinding
    ? childText(block.tool.status)
    : block.tool?.name === "delegate"
      ? childText(block.payload.structured?.status) || "unknown"
      : childText(block.payload.structured?.status) || block.tool?.status;
  const split = structuredStatus ? -1 : block.payload.text.lastIndexOf(" · ");
  return structuredStatus
    ? structuredStatus
    : split >= 0
      ? block.payload.text.slice(split + 3).trim()
      : block.stream === "streaming"
        ? "running"
        : "unknown";
}
export function SubAgentCard({
  block,
  readOnly = false,
}: {
  block: FeatureBlock;
  readOnly?: boolean;
}) {
  const dispatch = useAppDispatch();
  const id = childId(block);
  const structuredStatus = block.tool?.childBinding
    ? childText(block.tool.status)
    : block.tool?.name === "delegate"
      ? childText(block.payload.structured?.status) || "unknown"
      : childText(block.payload.structured?.status) || block.tool?.status;
  const split = structuredStatus ? -1 : block.payload.text.lastIndexOf(" · ");
  const title =
    childText(block.tool?.childTarget) ||
    childText(block.tool?.input?.subagent) ||
    childText(block.tool?.input?.prompt) ||
    (split < 0
      ? (
          childText(block.payload.structured?.title) ||
          block.payload.text ||
          ""
        ).trim()
      : block.payload.text.slice(0, split).trim()) ||
    "Subagent";
  const rawStatus = subagentCardRawStatus(block);
  const status = subagentStatusKind(rawStatus);
  return (
    <div
      className="subagent-card"
      data-status={status}
      data-readonly={readOnly ? "true" : undefined}
      title={readOnly ? t("subagent.readOnly") : undefined}
      onClick={() =>
        !readOnly && id && dispatch({ type: "OpenSubAgentDetail", value: id })
      }
    >
      <div className="subagent-card-header">
        <div className="subagent-icon-badge">
          <Icon name="bot" size={16} aria-hidden="true" />
        </div>
        <div className="subagent-info">
          <div className="subagent-title">{title}</div>
          <div className="subagent-meta">
            <span
              className={`subagent-status-tag ${status === "succeeded" ? "completed" : status}`}
              data-testid="subagent-status"
              data-status={status}
              data-raw-status={rawStatus || undefined}
            >
              <Icon
                name={CHILD_STATUS_ICON[status]}
                size={12}
                aria-hidden="true"
                className={
                  status === "running" || status === "cancelling"
                    ? "animate-spin"
                    : undefined
                }
              />
              {t(`subagent.status.${status}`)}
            </span>
            {id && <span className="subagent-id-tag">{id}</span>}
          </div>
        </div>
        <div className="subagent-action">
          <span className="subagent-open-btn">
            {t("subagent.open")}
            <Icon name="expand" size={12} aria-hidden="true" />
          </span>
        </div>
      </div>
    </div>
  );
}