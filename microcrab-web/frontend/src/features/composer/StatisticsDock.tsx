import { Fragment, useEffect, useState, type ReactNode } from "react";
import { useApp } from "../../state";
import { selectedModel } from "../../state/model";
import { t } from "../../i18n";
import { formatNumber, Icon } from "../shared";
import type { NativeStatistics, NativeUsage } from "../../client/types";
import { OverviewPopover } from "./OverviewPopover";
import { ContextUsagePanel, ContextUsageStatus } from "./ContextUsagePanel";
import {
  knownWindow,
  occupancyLevel,
  promptMeasurement,
} from "../../client/context-usage";

type Row = [string, string, string?];

/** Whole elapsed seconds: minutes stay two-digit until an hour is reached. */
export function elapsedClock(milliseconds: number): string {
  const seconds = Math.floor(Math.max(0, milliseconds) / 1000);
  const pad = (value: number) => String(value).padStart(2, "0");
  return seconds >= 3600
    ? `${Math.floor(seconds / 3600)}:${pad(Math.floor(seconds / 60) % 60)}:${pad(seconds % 60)}`
    : `${pad(Math.floor(seconds / 60))}:${pad(seconds % 60)}`;
}

export function StatisticsDock({
  statistics,
  scopeId = "statistics",
}: {
  statistics?: NativeStatistics | null;
  scopeId?: string;
} = {}) {
  const { state } = useApp();
  const selection = statistics === undefined ? selectedModel(state) : null;
  const catalog =
    selection &&
    state.availableModels.find(
      (model) =>
        model.id === selection.id && model.providerId === selection.providerId,
    );
  return (
    <StatisticsOverview
      key={`${scopeId}:${state.sessionId ?? "draft"}:${selection?.providerId ?? ""}:${selection?.id ?? ""}:${selection?.variant ?? ""}`}
      statistics={statistics === undefined ? state.statistics : statistics}
      contextWindowTokens={catalog?.contextWindowTokens}
      scopeId={scopeId}
    />
  );
}

/** Explicit measurements only: inspected children pass their own usage, never parent facts. */
export function StatisticsOverview({
  statistics: incoming,
  usage: providedUsage,
  contextWindowTokens,
  right,
  scopeId = "statistics",
}: {
  statistics?: NativeStatistics | null;
  usage?: NativeUsage | null;
  contextWindowTokens?: number | null;
  right?: ReactNode;
  scopeId?: string;
}) {
  const measuredTiming = incoming?.provider.timing;
  const validTiming =
    measuredTiming?.rate_basis === "generation_interval" &&
    typeof measuredTiming.tokens_per_second === "number" &&
    Number.isFinite(measuredTiming.tokens_per_second) &&
    measuredTiming.tokens_per_second >= 0
      ? measuredTiming
      : null;
  const [previous, setPrevious] = useState({
    scopeId,
    statistics: incoming,
    timing: validTiming,
  });
  // Refreshes can briefly omit statistics or precede the next measured interval.
  // Keep committed display facts in this scope until a replacement is available.
  const nextStatistics =
    incoming ?? (previous.scopeId === scopeId ? previous.statistics : null);
  const nextTiming =
    validTiming ?? (previous.scopeId === scopeId ? previous.timing : null);
  if (
    previous.scopeId !== scopeId ||
    previous.statistics !== nextStatistics ||
    previous.timing !== nextTiming
  ) {
    setPrevious({
      scopeId,
      statistics: nextStatistics,
      timing: nextTiming,
    });
  }
  const retained = previous.scopeId === scopeId ? previous : null;
  const stats = incoming ?? retained?.statistics;
  const timing = validTiming ?? retained?.timing;
  const [now, setNow] = useState(Date.now());
  const operation = stats?.activity.operation;
  // Compaction owns a separate command reservation, outside the inbox turn.
  const compactRunning =
    operation?.kind === "session.compact" &&
    operation.ended_at_ms == null &&
    ["accepted", "running"].includes(operation.status);
  const execution =
    stats?.activity.execution?.active || !compactRunning
      ? stats?.activity.execution
      : undefined;
  const startedAt = execution
    ? execution.started_at_ms
    : operation?.started_at_ms;
  const running =
    typeof startedAt === "number" &&
    Number.isFinite(startedAt) &&
    startedAt >= 0 &&
    (execution
      ? execution.active && execution.ended_at_ms == null
      : !!operation &&
        operation.ended_at_ms == null &&
        ["accepted", "running"].includes(operation.status));
  useEffect(() => {
    if (!running) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [running, startedAt]);
  const label = (key: string) => t(`composer.stats.${key}`);
  const known = (value: number | null | undefined): value is number =>
    typeof value === "number" && Number.isFinite(value) && value >= 0;
  const number = (value: number | null | undefined) =>
    known(value) ? formatNumber(value) : "-";
  const dash = (value: string) => (value === "-" ? "—" : value);
  const time = (value: number) => `${(value / 1000).toFixed(2)} s`;
  const elapsed = running
    ? Math.max(0, now - startedAt!)
    : execution
      ? execution.elapsed_ms
      : operation?.elapsed_ms;
  const speed =
    timing?.rate_basis === "generation_interval" &&
    known(timing.tokens_per_second)
      ? `${timing.tokens_per_second.toFixed(1)} tok/s`
      : "- tok/s";
  const consumption =
    providedUsage === undefined ? stats?.usage.aggregate : providedUsage;
  const reported =
    providedUsage === undefined
      ? stats?.usage.aggregate_reported_cache
      : undefined;
  const strictCacheRate =
    providedUsage === undefined
      ? stats?.usage.aggregate_cache_hit_rate
      : known(consumption?.input_tokens) &&
          consumption.input_tokens > 0 &&
          known(consumption.cache_read_tokens) &&
          consumption.cache_read_tokens <= consumption.input_tokens
        ? consumption.cache_read_tokens / consumption.input_tokens
        : null;
  const cacheRate = known(strictCacheRate)
    ? strictCacheRate
    : reported?.cache_hit_rate;
  const percentage = (value: number | null | undefined) =>
    known(value) ? `${(value * 100).toFixed(1)}%` : "-";
  // [!important] Collapsed dock and expanded cache-rate values stay percentage-only.
  // Do not append reported-sample coverage such as "（41/42次已报告）".
  const cacheDisplay = percentage(cacheRate);
  const activity: Row[] = [
    [label("turns"), number(stats?.activity.turns)],
    [label("steps"), number(stats?.activity.steps)],
    [label("toolCalls"), number(stats?.activity.tool_calls)],
    [label("elapsed"), known(elapsed) ? elapsedClock(elapsed) : "-"],
  ];
  activity.push([label("speed"), speed]);
  if (known(timing?.first_token_ms))
    activity.push([label("firstToken"), time(timing.first_token_ms)]);
  if (known(timing?.generation_ms))
    activity.push([label("generation"), time(timing.generation_ms)]);
  activity.push(
    [label("input"), number(consumption?.input_tokens)],
    [label("output"), number(consumption?.output_tokens)],
    [label("cacheRate"), cacheDisplay],
  );

  const prompt = stats?.provider.latest_prompt;
  const measuredInput = prompt?.input_tokens;
  const window = stats?.model.context_window_tokens ?? contextWindowTokens;
  // Shared availability rule (also used by the usage popover).
  const measurement = promptMeasurement(prompt);
  const { isCurrent: currentTokens, isLastRequest: lastRequestTokens } =
    measurement;
  const measuredTokens = measurement.used != null;
  const freshnessHelp =
    known(measuredInput) && !currentTokens
      ? label("lastRequestOnly")
      : undefined;
  // Inspected child sessions pass their own usage and have no context data.
  const childSession = providedUsage !== undefined;
  const windowTokens = knownWindow(window);
  const occupancyRatio =
    measuredTokens && windowTokens ? measuredInput! / windowTokens : null;
  const occupancy =
    occupancyRatio != null ? `${(occupancyRatio * 100).toFixed(1)}%` : "-";
  // Appendix A default: tint only the pill percentage at >= 70% occupancy.
  const pillLevel = occupancyLevel(occupancyRatio);
  const pillLevelAttr =
    pillLevel === "warn"
      ? "warn"
      : pillLevel === "critical" || pillLevel === "over"
        ? "critical"
        : undefined;
  return (
    <div className="composer-dock-row" data-testid="statistics-dock">
      <div className="dock-pills-group">
        {(["activity", "usage"] as const).map((kind) => (
          <OverviewPopover
            key={kind}
            id={`${scopeId}-${kind}`}
            testId={`statistics-${kind}`}
            title={
              kind === "usage" && !childSession
                ? t("composer.stats.ctx.title")
                : label(kind === "usage" ? "usage" : "activity")
            }
            variant={kind === "usage" ? "usage" : undefined}
            titleValue={
              kind === "usage" && !childSession ? (
                <ContextUsageStatus
                  stats={stats}
                  contextWindowTokens={contextWindowTokens}
                />
              ) : undefined
            }
            trigger={
              <>
                <Icon
                  name={kind === "activity" ? "activity" : "database"}
                  className="dock-icon"
                />
                {/* [!important] Fixed collapsed usage label: context occupancy and cache
                    hit rate only. Do not add coverage counts or other statistics. */}
                <span
                  className="dock-pill-label"
                  title={kind === "usage" ? freshnessHelp : undefined}
                >
                  {/* Unknown values collapse to one "—"; empty "· -" tails are not rendered.
                      The popover keeps the unknown vs 0 distinction. */}
                  {kind === "activity"
                    ? [
                        `${label("turns")} ${dash(number(stats?.activity.turns))}`,
                        ...(speed === "- tok/s" ? [] : [speed]),
                      ].join(" · ")
                    : [
                        <Fragment key="context">
                          {label(
                            lastRequestTokens
                              ? "lastRequestContext"
                              : "context",
                          )}{" "}
                          {pillLevelAttr ? (
                            <span
                              className="dock-pill-level"
                              data-level={pillLevelAttr}
                            >
                              {dash(occupancy)}
                            </span>
                          ) : (
                            dash(occupancy)
                          )}
                        </Fragment>,
                        ...(cacheDisplay === "-"
                          ? []
                          : [
                              <Fragment key="cache">{`${label("cacheRate")} ${cacheDisplay}`}</Fragment>,
                            ]),
                      ].map((part, index) => (
                        <Fragment key={index}>
                          {index > 0 && " · "}
                          {part}
                        </Fragment>
                      ))}
                </span>
              </>
            }
          >
            {kind === "activity" ? (
              activity.map(([key, value, help]) => (
                <div key={key} className="dock-stat-row">
                  <span className="dock-stat-label">
                    {key}
                    {help && (
                      <button
                        type="button"
                        className="statistics-help"
                        aria-label={`${key}${t("common.fieldSep")}${help}`}
                        title={help}
                      >
                        ?
                      </button>
                    )}
                  </span>
                  <span className="dock-stat-val">{value}</span>
                </div>
              ))
            ) : (
              <ContextUsagePanel
                stats={stats}
                contextWindowTokens={contextWindowTokens}
                consumption={consumption}
                cacheDisplay={cacheDisplay}
                childSession={childSession}
              />
            )}
          </OverviewPopover>
        ))}
      </div>
      {right}
      {running && (
        <div
          className="running-timer-row"
          data-testid="operation-elapsed"
          role="timer"
          aria-live="off"
        >
          <div className="running-timer-spinner" />
          <span className="running-text-shimmer">
            {label("elapsed")} {elapsedClock(elapsed!)}
          </span>
        </div>
      )}
    </div>
  );
}
