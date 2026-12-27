import { useState, type ReactNode } from "react";
import { t } from "../../i18n";
import { formatNumber } from "../shared";
import type { NativeStatistics, NativeUsage } from "../../client/types";
import {
  buildGroups,
  formatPercent,
  formatTokensCompact,
  knownNumber,
  knownWindow,
  occupancyLevel,
  promptMeasurement,
  type GroupKey,
  type UsageLevel,
} from "../../client/context-usage";

const ctx = (key: string, vars?: Record<string, string | number>) =>
  t(`composer.stats.ctx.${key}`, vars);

/** Compact token number; hover title shows the exact thousands-separated value. */
function Compact({ value, prefix = "" }: { value: number; prefix?: string }) {
  return (
    <span className="ctx-num" title={formatNumber(value)}>
      {prefix}
      {formatTokensCompact(value)}
    </span>
  );
}

/** Renders a translated template, replacing {name} placeholders with nodes. */
function template(key: string, parts: Record<string, ReactNode>): ReactNode[] {
  const text = ctx(key);
  const out: ReactNode[] = [];
  const re = /\{(\w+)\}/g;
  let last = 0;
  let m: RegExpExecArray | null;
  let i = 0;
  while ((m = re.exec(text))) {
    if (m.index > last) out.push(text.slice(last, m.index));
    out.push(<span key={`p${i++}`}>{parts[m[1]] ?? m[0]}</span>);
    last = m.index + m[0].length;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}

const levelAttr = (level: UsageLevel | null) =>
  level && level !== "normal" ? level : undefined;

function SessionTotals({
  consumption,
  cacheDisplay,
  childSession,
}: {
  consumption: NativeUsage | null | undefined;
  cacheDisplay: string;
  childSession: boolean;
}) {
  const exact = (v: number | null | undefined) =>
    knownNumber(v) ? formatNumber(v) : "—";
  const cells: [string, string][] = [
    [t("composer.stats.cacheRate"), cacheDisplay === "-" ? "—" : cacheDisplay],
    [ctx("totalInput"), exact(consumption?.input_tokens)],
    [ctx("totalOutput"), exact(consumption?.output_tokens)],
    [ctx("totalAll"), exact(consumption?.total_tokens)],
  ];
  return (
    <section className="ctx-session" data-testid="ctx-session">
      <div className="ctx-section-title">
        {ctx("sessionTotal")}
        {!childSession && (
          <>
            <span className="ctx-title-sep" aria-hidden="true">·</span>
            {ctx("includesChildren")}
          </>
        )}
      </div>
      <div className="ctx-session-grid">
        {cells.map(([label, value], index) => (
          <div
            key={label}
            className={`ctx-session-cell${index % 2 === 1 ? " ctx-session-cell-right" : ""}`}
          >
            <span className="ctx-session-label">{label}</span>
            <span className="ctx-session-value">{value}</span>
          </div>
        ))}
      </div>
    </section>
  );
}

export interface ContextUsageBadges {
  stale: boolean;
  level: UsageLevel | null;
}

/** Title-row status badges: stale hint left, water-level badge rightmost. */
export function ContextUsageStatus({
  stats,
  contextWindowTokens,
}: { stats: NativeStatistics | null | undefined; contextWindowTokens?: number | null }) {
  const { stale, level } = usageStatus(stats, contextWindowTokens);
  if (!stale && (!level || level === "normal")) return null;
  return (
    <span className="ctx-status-group">
      {stale && (
        <span
          className="ctx-status ctx-status-stale"
          title={t("composer.stats.lastRequestOnly")}
        >
          <span className="ctx-status-dot" aria-hidden="true" />
          {ctx("stale")}
        </span>
      )}
      {level && level !== "normal" && (
        <span className="ctx-status" data-level={level}>
          {ctx(`level.${level}`)}
        </span>
      )}
    </span>
  );
}

export function usageStatus(
  stats: NativeStatistics | null | undefined,
  contextWindowTokens?: number | null,
): ContextUsageBadges {
  const m = promptMeasurement(stats?.provider.latest_prompt);
  const window = knownWindow(
    stats?.model.context_window_tokens ?? contextWindowTokens,
  );
  const level =
    m.used != null && window ? occupancyLevel(m.used / window) : null;
  return { stale: m.isStale, level };
}

export function ContextUsagePanel({
  stats,
  contextWindowTokens,
  consumption,
  cacheDisplay,
  childSession = false,
}: {
  stats: NativeStatistics | null | undefined;
  contextWindowTokens?: number | null;
  consumption: NativeUsage | null | undefined;
  cacheDisplay: string;
  childSession?: boolean;
}) {
  const [active, setActive] = useState<GroupKey | null>(null);

  const totals = (
    <SessionTotals
      consumption={consumption}
      cacheDisplay={cacheDisplay}
      childSession={childSession}
    />
  );
  // Child sessions carry usage only; no context section is rendered.
  if (childSession)
    return <div className="ctx-usage ctx-usage-child">{totals}</div>;
  const statistics = stats ?? null;

  const m = promptMeasurement(statistics?.provider.latest_prompt);
  const T_used = m.used;
  const T_window = knownWindow(
    statistics?.model.context_window_tokens ?? contextWindowTokens,
  );
  const session = totals;

  if (T_used == null) {
    const turns = statistics?.activity?.turns;
    const input = consumption?.input_tokens;
    const started =
      (knownNumber(turns) && turns > 0) || (knownNumber(input) && input > 0);
    return (
      <div className="ctx-usage" data-state="no-measurement">
        <section className="ctx-overview">
          {T_window && (
            <div className="ctx-window-limit">
              {template("windowLimit", { tokens: <Compact value={T_window} /> })}
            </div>
          )}
          <div className="ctx-bar ctx-bar-empty" aria-hidden="true" />
          <div className="ctx-empty-note">
            {ctx(started ? "emptyUnavailable" : "emptyFirstTurn")}
          </div>
        </section>
        {session}
      </div>
    );
  }

  const usedRatio = T_window ? T_used / T_window : null;
  const level = occupancyLevel(usedRatio);
  const over = T_window != null && T_used > T_window;
  const groups = buildGroups(statistics?.context?.categories, T_used, T_window);
  const shareOfUsed = !T_window || over;

  const remaining = T_window ? Math.max(0, T_window - T_used) : null;
  const remainingPct = usedRatio == null ? null : Math.max(0, 1 - usedRatio);
  const overBy = T_window ? Math.max(0, T_used - T_window) : 0;

  let bar: ReactNode = null;
  if (groups) {
    bar = (
      <div
        className="ctx-bar"
        role="img"
        aria-label={
          T_window && usedRatio != null && remainingPct != null
            ? ctx("barLabel", {
                pct: formatPercent(usedRatio),
                remaining: formatPercent(remainingPct),
              })
            : ctx("barLabelNoWindow")
        }
      >
        {groups.map((g) => {
          const share = shareOfUsed ? g.usedShare : (g.windowShare ?? 0);
          return (
            <span
              key={g.key}
              className="ctx-bar-seg"
              data-group={g.key}
              style={{ width: `${share * 100}%` }}
              onMouseEnter={() => setActive(g.key)}
              onMouseLeave={() => setActive(null)}
            />
          );
        })}
      </div>
    );
  } else if (T_window && usedRatio != null) {
    bar = (
      <div
        className="ctx-bar"
        role="img"
        aria-label={ctx("barLabel", {
          pct: formatPercent(usedRatio),
          remaining: formatPercent(remainingPct ?? 0),
        })}
      >
        <span
          className="ctx-bar-seg ctx-bar-used"
          style={{ width: `${Math.min(1, usedRatio) * 100}%` }}
        />
      </div>
    );
  }

  return (
    <div
      className="ctx-usage"
      data-active={active ?? undefined}
      data-state={m.isStale ? "stale" : "measured"}
    >
      <section className="ctx-overview">
        <div className="ctx-main">
          <div className="ctx-main-left">
            <div className="ctx-mini-label">
              {ctx(m.isStale ? "usedLastRequest" : "used")}
            </div>
            <div className="ctx-main-value">
              <Compact value={T_used} />
              {T_window && (
                <span className="ctx-main-window">
                  {" / "}
                  <Compact value={T_window} />
                </span>
              )}
            </div>
          </div>
          {T_window && usedRatio != null && (
            <div className="ctx-main-right">
              <div className="ctx-mini-label">{ctx("occupancy")}</div>
              <div className="ctx-occupancy" data-level={levelAttr(level)}>
                {formatPercent(usedRatio)}
              </div>
            </div>
          )}
        </div>
        {!T_window && (
          <div className="ctx-window-unknown">{ctx("windowUnknown")}</div>
        )}
        {T_window && remaining != null && remainingPct != null && (
          <div className="ctx-remaining" data-level={levelAttr(level)}>
            {over ? (
              template("over", { tokens: <Compact value={overBy} /> })
            ) : (
              template("remaining", {
                tokens: <Compact value={remaining} />,
                pct: formatPercent(remainingPct),
              })
            )}
          </div>
        )}
        {bar}
      </section>

      <section className="ctx-breakdown">
        {groups ? (
          <>
            <div className="ctx-section-title ctx-breakdown-title">
              <span>{ctx("breakdown")}</span>
              {!T_window && <span className="ctx-of-used">{ctx("ofUsed")}</span>}
            </div>
            <div className="ctx-rows">
              {groups.map((g) => {
                const share = T_window ? (g.windowShare ?? 0) : g.usedShare;
                return (
                  <div
                    key={g.key}
                    className="ctx-row"
                    data-group={g.key}
                    tabIndex={0}
                    onMouseEnter={() => setActive(g.key)}
                    onMouseLeave={() => setActive(null)}
                    onFocus={() => setActive(g.key)}
                    onBlur={() => setActive(null)}
                  >
                    <span
                      className="ctx-dot"
                      data-group={g.key}
                      aria-hidden="true"
                    />
                    <span className="ctx-row-name">
                      {ctx(`group.${g.key}`)}
                    </span>
                    <span className="ctx-row-tokens">
                      <Compact value={g.tokens} prefix="~" />
                    </span>
                    <span className="ctx-row-share">{formatPercent(share)}</span>
                  </div>
                );
              })}
            </div>
            <div className="ctx-estimate-note">
              {ctx(m.isStale ? "estimateNoteStale" : "estimateNote")}
            </div>
          </>
        ) : (
          <div className="ctx-empty-note">{ctx("noBreakdown")}</div>
        )}
      </section>
      {session}
    </div>
  );
}
