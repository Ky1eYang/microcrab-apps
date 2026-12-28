import {
  PluginBlockVariant,
  useBlockTextVariant,
} from "../plugin-block-variants";
import { ActionMenu, type ActionMenuGroup } from "../action-menu";
import { InterleavedMarkdown } from "../markdown-interleaved";
import { InputSourceLabel } from "../InputSourceLabel";
import { isDirectUserSource } from "../../client/input-source";
import { useCitationScope } from "../citations/context";
import { stopReasonText } from "../../client/stop-reason";
import { failurePresentation, failureText } from "../../client/failure";
import { t } from "../../i18n";
import type { NativeHistoryView } from "../../client/types";
import { memo, useEffect, useId, useMemo, useState, type ReactNode } from "react";
import { useAppDispatch, useAppSelector, useImageRetryBridge } from "../../state";
import { useConversationBlock } from "../conversation/registry-context";
import { ConversationImages } from "../composer/Images";
import {
  Icon,
  formatNumber,
  isCompactInstruction,
  isCompactResult,
  lower,
  type FeatureBlock,
} from "../shared";

import { Markdown } from "./Markdown";
import { CompactionSummaryCard, SubAgentCard, Think, Tool } from "./ToolCards";
/** Explicit content stamp for standalone render fixtures without a registry.
 * Production conversation rendering subscribes to block versions below. */
export function blockRenderKey(block: FeatureBlock, locale: string): string {
  const kind = lower(block.kind);
  if (kind !== "text" && kind !== "reasoning") {
    return `${locale}\u001f${JSON.stringify(block)}`;
  }
  const payload = block.payload;
  return JSON.stringify([
    locale,
    block.id,
    block.role,
    kind,
    block.stream,
    block.isCompact,
    payload.text,
    payload.mime,
    payload.formatHint,
    payload.failure,
    payload.stopReason,
    payload.source,
    payload.attachments,
    block.preview?.truncated,
    block.preview?.canonicalMessageId,
  ]);
}
/** The registry version is this block's subscription boundary. A contentKey is
 * optional for standalone render fixtures; the production list never stamps text. */
/** A failed or cancelled block that the backend marked retryable carries its
 * own always-visible, labelled Retry (not hover-revealed). */
export function retryEligible(
  block: FeatureBlock,
  retryOperationId: string | null | undefined,
) {
  return (
    !!retryOperationId &&
    block.operationId === retryOperationId &&
    ["error", "cancelled"].includes(block.stream ?? "")
  );
}

function InlineRetry({ block }: { block: FeatureBlock }) {
  const retryOperationId = useAppSelector((state) => state.retryOperationId);
  if (!retryEligible(block, retryOperationId) || !retryOperationId) return null;
  return (
    <div className="operation-failure-actions">
      <RetryButton retryId={retryOperationId} labelled />
    </div>
  );
}

function OutputNotice({ heading, children, details, testId, tone, action }: {
  heading: string;
  children: ReactNode;
  details?: readonly string[];
  testId: string;
  tone: "warn" | "danger" | "neutral";
  action?: ReactNode;
}) {
  const [expanded, setExpanded] = useState(false);
  const detailsId = useId();
  const hasDetails = Boolean(details && details.length > 0);
  return (
    <div className="output-notice" data-tone={tone} data-testid={testId}>
      <div role="status">
        <strong className="output-notice-heading">{heading}</strong>
        <div className="output-notice-content">{children}</div>
      </div>
      {hasDetails && (
        <div className="output-notice-disclosure">
          <button
            type="button"
            className="output-notice-toggle"
            aria-expanded={expanded}
            aria-controls={detailsId}
            data-testid="failure-details-toggle"
            onClick={() => setExpanded((open) => !open)}
          >
            <Icon name="chevron" size={12} aria-hidden="true" />
            <span>{t(expanded ? "failure.hideDetails" : "failure.showDetails")}</span>
          </button>
          <div
            id={detailsId}
            className="output-notice-details"
            data-testid="failure-details"
            hidden={!expanded}
          >
            {details!.map((line, index) => (
              <div key={index} className="output-notice-detail-line">
                {line}
              </div>
            ))}
          </div>
        </div>
      )}
      {action}
    </div>
  );
}

export function RetryButton({
  retryId,
  labelled = false,
}: {
  retryId: string;
  labelled?: boolean;
}) {
  const dispatch = useAppDispatch();
  const disabledReason = useAppSelector((state) =>
    !state.capabilities?.methods.includes("turn.retry") ||
    state.transcript.sessionStatus === "busy" ||
    state.transcript.inboxActive ||
    state.agentInitRetryRequired ||
    state.compactInflight ||
    state.retryPending ||
    state.historyMutationPending ||
    state.isCreatingSession
      ? "conversation.retryUnavailable"
      : null,
  );
  const disabled = disabledReason !== null;
  const label = labelled ? t("conversation.retryShort") : t("conversation.retry");
  return (
    <button
      type="button"
      className={
        labelled
          ? "ghost-btn operation-failure-retry"
          : "action-icon-btn action-retry-btn"
      }
      title={
        disabled && labelled
          ? t("conversation.retryUnavailable")
          : t("conversation.retry")
      }
      aria-label={label}
      data-testid="retry-model-request"
      data-operation-id={retryId}
      disabled={disabled}
      onClick={() => dispatch({ type: "RetryTurn", value: retryId })}
    >
      <Icon name="refresh" />
      {labelled && <span>{label}</span>}
    </button>
  );
}

export const BlockView = memo(function BlockView({
  block: fallback,
  readOnly = false,
}: {
  block: FeatureBlock;
  readOnly?: boolean;
  contentKey?: string;
}) {
  const { block } = useConversationBlock(fallback);
  const { retryEpoch, onCanonicalLoaded } = useImageRetryBridge();
  const citation = useCitationScope(block);
  const { variant, mode } = useBlockTextVariant(block);
  const replacement =
    !readOnly && mode === "variant" && variant?.status === "completed"
      ? variant.text
      : undefined;
  // Opt-in acceptance instrumentation counts actual React block renders;
  // the registry remains the sole content/subscription authority.
  const counts = (
    globalThis as unknown as {
      __mcRenderCounts?: Record<string, number>;
    }
  ).__mcRenderCounts;
  if (counts) counts[block.id] = (counts[block.id] ?? 0) + 1;
  const kind = lower(block.kind);
  const text = block.payload.text;
  if (
    isCompactInstruction(block) ||
    isCompactResult(block) ||
    kind === "compaction"
  )
    return (
      <CompactionSummaryCard
        summary={
          isCompactResult(block) || kind === "compaction" ? text : undefined
        }
        streaming={lower(block.stream) === "streaming"}
      />
    );
  let json = /json/i.test(`${block.payload.formatHint} ${block.payload.mime}`);
  let pretty = text;
  if (/^\s*[\[{]/.test(text)) {
    try {
      pretty = JSON.stringify(JSON.parse(text), null, 2);
      json = true;
    } catch {
      /* Incomplete streamed JSON remains readable text. */
    }
  }
  const view =
    kind === "reasoning"
      ? "think"
      : kind === "tool"
        ? "tool"
        : kind === "child"
          ? "subagent"
          : json && !["error", "status"].includes(kind)
            ? "json"
            : "text";
  const user = lower(block.role) === "user";
  const sourced = user && !isDirectUserSource(block.payload.source);
  const stream = lower(block.stream);
  const failure = block.payload.failure;
  const presentedFailure = failure ? failurePresentation(failure) : null;
  const syntheticFailure = Boolean(failure) && !block.preview;
  const cancelled = failure?.code === "cancelled" || stream === "cancelled";
  const streamIncomplete = !syntheticFailure && !user && ["text", "reasoning"].includes(kind) &&
    ["stopped", "cancelled", "error"].includes(stream) &&
    (!block.preview?.canonicalMessageId || (kind === "reasoning" && block.preview.truncated));
  const standaloneError = !user && kind === "error";
  const stopReason = streamIncomplete ? stopReasonText(block.payload.stopReason) : "";
  const body = (
    <>
        {block.temporary &&
          block.role === "user" &&
          isDirectUserSource(block.payload.source) &&
          block.submissionStatus && (
            <div
              className="block-incomplete"
              role="status"
              data-testid="input-admission-status"
              data-status={block.submissionStatus}
            >
              {t(
                `composer.input${block.submissionStatus === "admitted" ? "Waiting" : block.submissionStatus === "unknown" ? "Unknown" : "Submitting"}`,
              )}
            </div>
          )}
        {(failure || streamIncomplete || standaloneError) && (
          <OutputNotice
            heading={t(cancelled || (!failure && stream === "stopped") ? "stopReason.heading" : "failure.heading")}
            tone={cancelled ? "neutral" : failure || standaloneError || stream === "error" ? "danger" : "warn"}
            testId={failure || standaloneError ? "operation-failure" : "incomplete-output"}
            details={presentedFailure?.detailLines}
            action={!readOnly && block.operationId ? <InlineRetry block={block} /> : undefined}
          >
            {presentedFailure ? presentedFailure.summary : standaloneError ? text || t("failure.generic") : (
              <>
                {stopReason && <div>{stopReason}</div>}
                {t(block.preview?.truncated ? "conversation.incompleteTruncated" : "conversation.incomplete")}
              </>
            )}
          </OutputNotice>
        )}
        {syntheticFailure || (failure && !streamIncomplete) || standaloneError ? null : kind === "reasoning" ? (
          <Think
            text={text}
            streaming={lower(block.stream) === "streaming"}
            incomplete={block.displayIncomplete === true}
          />
        ) : kind === "tool" ? (
          <Tool block={block} />
        ) : kind === "child" ? (
          <SubAgentCard block={block} readOnly={readOnly} />
        ) : ["error", "status"].includes(kind) ? (
          text
        ) : !readOnly && mode === "both" && variant?.status === "completed" ? (
          <InterleavedMarkdown
            original={text}
            variant={variant.text}
            label={variant.label}
            citation={citation}
            rich={{ streaming: lower(block.stream) === "streaming" }}
          />
        ) : replacement !== undefined ? (
          <Markdown text={replacement} allowImages={false} />
        ) : json ? (
          <pre tabIndex={0} role="region" aria-label="JSON">
            {pretty}
          </pre>
        ) : text ? (
          <Markdown
            text={text}
            allowImages={!!citation}
            citation={citation}
            rich={{ streaming: lower(block.stream) === "streaming" }}
          />
        ) : null}
        {!["reasoning", "tool", "child", "error", "status"].includes(kind) && (
          <ConversationImages
            images={block.payload.attachments ?? []}
            retryEpoch={retryEpoch}
            onCanonicalLoaded={onCanonicalLoaded}
          />
        )}
        {!readOnly && block.role === "assistant" && kind === "text" && (
          <PluginBlockVariant block={block} />
        )}
        {lower(block.role) === "user" &&
          isDirectUserSource(block.payload.source) &&
          lower(block.stream) === "error" && (
            <div className="block-error-badge" role="status">
              <Icon name="info" size={14} aria-hidden="true" />
              <span>
                {t("failure.sendFailed", {
                  message: block.payload.failure
                    ? failureText(block.payload.failure)
                    : t("failure.generic"),
                })}
              </span>
            </div>
          )}
    </>
  );
  return (
    <article className="block" data-testid="chat-message" data-role={user ? "user" : "assistant"} data-kind={view} data-stream={stream}>
      <div className={user ? "block-body user-bubble" : "block-body"}>
        {sourced ? (
          <>
            <InputSourceLabel source={block.payload.source} />
            <div className="input-card-body">{body}</div>
          </>
        ) : body}
      </div>
    </article>
  );
});
export function tokenUsage(block: FeatureBlock) {
  const meta = block.payload.providerMetadata ?? {};
  const u = meta.tokens ?? meta.usage;
  if (!u || typeof u !== "object") return null;
  // Canonical null is authoritative; aliases are only for older receipts.
  const count = (...values: unknown[]): number | null => {
    const value = values.find((candidate) => candidate !== undefined);
    return typeof value === "number" &&
      Number.isSafeInteger(value) &&
      value >= 0
      ? value
      : null;
  };
  const input = count(u.input_tokens, u.input),
    output = count(u.output_tokens, u.output);
  const total = count(
    u.total_tokens,
    u.total,
    input !== null && output !== null ? input + output : undefined,
  );
  const result = {
    input,
    output,
    total,
    reasoning: count(u.reasoning_tokens, u.reasoning),
    cacheRead: count(
      u.cache_read_tokens,
      u.cache?.read,
      u.cache_read_input_tokens,
    ),
    cacheWrite: count(
      u.cache_write_tokens,
      u.cache?.write,
      u.cache_creation_input_tokens,
    ),
  };
  return Object.values(result).some((value) => value !== null) ? result : null;
}
// [!important] One user Turn can contain many model rounds. The Server's full
// selected-history summary owns first-request input and accepted-round output.
// Loaded blocks only select its exact scope; never sum a page or borrow usage.
export function answerTokenUsage(
  blocks: FeatureBlock[],
  historyView?: NativeHistoryView,
) {
  const output = [...blocks]
    .reverse()
    .find(
      (block) =>
        block.role === "assistant" &&
        ["text", "reasoning", "tool", "child"].includes(block.kind) &&
        !block.payload.failure,
    );
  const position = output?.position ?? output?.preview;
  if (position?.epoch == null || position.turn == null) return null;
  const summaries = historyView?.turns.filter(
    (turn) => turn.epoch === position.epoch && turn.turn === position.turn,
  );
  if (summaries?.length !== 1 || !summaries[0].usage) return null;
  const count = (value: unknown) =>
    typeof value === "number" && Number.isSafeInteger(value) && value >= 0
      ? value
      : null;
  const input = count(summaries[0].usage.input_tokens);
  const outputTokens = count(summaries[0].usage.output_tokens);
  return input !== null || outputTokens !== null
    ? { input, output: outputTokens }
    : null;
}
export function ActionBar({
  text,
  timestamp,
  pending = false,
  answerAdmitted = false,
  user = false,
  forkTargetId,
  revertId,
  retryId,
  tokens,
  pluginActions,
  pluginActionScope,
}: {
  text: string;
  pluginActions?: readonly ActionMenuGroup[];
  pluginActionScope?: string;
  timestamp?: number | null;
  pending?: boolean;
  answerAdmitted?: boolean;
  user?: boolean;
  forkTargetId?: string;
  revertId?: string;
  retryId?: string;
  tokens?: ReturnType<typeof answerTokenUsage>;
}) {
  const dispatch = useAppDispatch();
  const selected = useAppSelector((state) => {
    const active = state.sessions.find((item) => item.id === state.sessionId);
    const checkpointId = (state.history as { checkpoint_id?: string } | null)
      ?.checkpoint_id;
    return JSON.stringify({
      capabilities: state.capabilities,
      sessionId: state.sessionId,
      sessionParentId: active?.parentID ?? null,
      sessionArchived: active?.archived === true,
      hostFlavor: active?.hostFlavor ?? null,
      forkPending: state.forkPending,
      forkUnknown: state.sessionId ? !!state.forkUnknown?.[state.sessionId] : false,
      checkpointId: checkpointId ?? null,
      sessionStatus: state.transcript.sessionStatus,
      inboxActive: state.transcript.inboxActive,
      agentInitRetryRequired: state.agentInitRetryRequired,
      compactInflight: state.compactInflight,
      historyMutationPending: state.historyMutationPending,
      retryPending: state.retryPending,
      imageIntakePending: state.imageIntakePending,
      isCreatingSession: state.isCreatingSession,
      historyAvailable: state.historyAvailable,
      resolvedLocale: state.resolvedLocale,
    });
  });
  const state = useMemo(() => JSON.parse(selected), [selected]);
  const [copied, setCopied] = useState(false);
  // Only user input retains the existing browser mount-time fallback.
  const [mountedAt] = useState(() => user ? Date.now() : undefined);
  const hasSourceTime =
    timestamp != null && Number.isFinite(timestamp) && timestamp > 0;
  const displayTime = hasSourceTime ? timestamp : mountedAt;
  const displayDate = displayTime == null ? undefined : new Date(displayTime);
  const padTime = (value: number) => String(value).padStart(2, "0");
  const utcOffset = displayDate ? -displayDate.getTimezoneOffset() : 0;
  const offsetMinutes = Math.abs(utcOffset);
  const detailedTime = displayDate && `${displayDate.getFullYear()}-${padTime(displayDate.getMonth() + 1)}-${padTime(displayDate.getDate())} ${padTime(displayDate.getHours())}:${padTime(displayDate.getMinutes())}:${padTime(displayDate.getSeconds())} UTC${utcOffset >= 0 ? "+" : "-"}${padTime(Math.floor(offsetMinutes / 60))}:${padTime(offsetMinutes % 60)}`;
  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(false), 1000);
    return () => clearTimeout(timer);
  }, [copied]);
  return (
    <div
      className={`message-action-bar ${user ? "user" : "assistant"}-action-bar`}
    >
      <div className="action-leading-group">
        <button
          className="action-icon-btn"
          data-testid="copy-message"
          title={t(
            copied
              ? "common.copied"
              : user
                ? "message.copyPrompt"
                : "message.copyAnswer",
          )}
          aria-label={t(
            copied
              ? "common.copied"
              : user
                ? "message.copyPrompt"
                : "message.copyAnswer",
          )}
          onClick={() => {
            if (!copied) {
              dispatch({ type: "CopyText", value: text });
              setCopied(true);
            }
          }}
        >
          <Icon
            name={copied ? "check" : "copy"}
            className={copied ? "check-icon" : "copy-icon"}
          />
        </button>
        {forkTargetId && (
          <button
            className="action-icon-btn action-fork-btn"
            title={
              state.forkUnknown
                ? t("rail.forkUnknown")
                : t("message.forkTurn")
            }
            aria-label={
              state.forkUnknown
                ? t("rail.forkUnknown")
                : t("message.forkTurn")
            }
            data-testid="fork-turn-block"
            data-message-id={forkTargetId}
            disabled={
              !state.sessionId ||
              !!state.sessionParentId ||
              !state.capabilities?.methods.includes("session.fork") ||
              !!state.forkPending ||
              state.forkUnknown ||
              state.isCreatingSession ||
              state.historyMutationPending ||
              state.sessionArchived ||
              state.hostFlavor === "android_sandbox"
            }
            onClick={() =>
              dispatch({
                type: "ForkSession",
                value: state.sessionId,
                targetMessageId: forkTargetId,
                expectedCheckpointId: state.checkpointId ?? undefined,
              })
            }
          >
            <Icon name="fork" />
          </button>
        )}
        {revertId && (
          <button
            className="action-icon-btn action-undo-btn"
            title={t("conversation.undoTarget", {
              text: text.trim().slice(0, 80),
            })}
            aria-label={t("conversation.undoTarget", {
              text: text.trim().slice(0, 80),
            })}
            data-testid="undo-user-block"
            data-message-id={revertId}
            disabled={
              !state.capabilities?.methods.includes("history.travel") ||
              state.sessionStatus === "busy" ||
              state.inboxActive ||
              state.agentInitRetryRequired ||
              state.compactInflight ||
              state.historyMutationPending ||
              state.retryPending ||
              state.imageIntakePending ||
              state.isCreatingSession ||
              state.historyAvailable?.undo === false
            }
            onClick={() => dispatch({ type: "RevertTurn", value: revertId })}
          >
            <Icon name="undo" />
          </button>
        )}
        {retryId && <RetryButton retryId={retryId} />}
        {!!pluginActions?.length && (
          <ActionMenu key={pluginActionScope} items={pluginActions} />
        )}
      </div>
      <div className="action-trailing-info">
        {tokens && (
          <span
            className="token-usage-badge"
            data-testid="answer-token-usage"
            title={t("conversation.tokenUsage", {
              input: tokens.input === null ? "-" : formatNumber(tokens.input),
              output:
                tokens.output === null ? "-" : formatNumber(tokens.output),
            })}
          >
            {tokens.output === null ? "-" : formatNumber(tokens.output)} tokens
          </span>
        )}
        {pending && !user ? (
          <progress
            className="message-action-progress"
            aria-label={t("message.answerInProgress")}
            title={t("message.answerInProgress")}
          />
        ) : displayDate ? (
          <time
            className="message-time-label"
            dateTime={displayDate.toISOString()}
            title={detailedTime}
            data-time-source={hasSourceTime ? "source" : "browser"}
          >
            {displayDate.toLocaleTimeString([], {
              hour: "2-digit",
              minute: "2-digit",
            })}
          </time>
        ) : answerAdmitted ? (
          <span className="message-time-label" data-time-source="unknown">
            {t("message.answerTimeUnknown")}
          </span>
        ) : null}
      </div>
    </div>
  );
}
