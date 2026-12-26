import { toolReferenceProjection } from "./toolReferences";
import { referenceLabels } from "./referenceLabels";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { activeSession, useApp } from "../state";
import { RequestAudit, type AuditScope } from "./RequestAudit";
import type { Transcript } from "../client/types";
import {
  historyBranchReplaced,
  presentationIdentity,
  presentationIdentityChanged,
} from "./conversation/presentationIdentity";
import { terminalSummary } from "./trajectoryStopReason";
import { TOOL_STATUS_ICON } from "./tool-status";
import { measuredDuration } from "./trajectoryTiming";
import {
  useInternalAssistantAudit,
  orderTrajectoryBlocks,
} from "./InternalAssistantAudit";
import { Payload } from "./Payload";
import { activeLocale, t } from "../i18n";
import { useNarrowViewport } from "../client/viewport";
import { Icon, elapsed, type FeatureBlock } from "./shared";

import {
  anchorAt,
  anchorDisplay,
  anchorTime,
  buildItems,
  isFailed,
  itemTitle,
  statusLabel,
  tabsFor,
  timeOf,
  timeRange,
  trajectoryGlyph,
  trajectoryLanes,
  type TimelineAnchor,
  type TimelineRange,
} from "./trajectory/model";
import {
  TrajectoryPreview,
  TrajectoryTitle,
} from "./trajectory/TrajectoryPreview";

export function TrajectoryView({
  transcript: suppliedTranscript,
  auditScope,
  title,
  active = true,
}: {
  transcript?: Transcript;
  auditScope?: AuditScope;
  title?: string;
  active?: boolean;
} = {}) {
  const { state, dispatch } = useApp();
  const transcript = suppliedTranscript ?? state.transcript;
  const locale = activeLocale();
  const [query, setQuery] = useState("");
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const selection = useRef<{
    block: FeatureBlock;
    scope: string;
    key: string;
  } | null>(null);
  const [historyChanged, setHistoryChanged] = useState(false);
  const [tab, setTab] = useState("overview");
  const [hover, setHover] = useState<number | null>(null);
  const [range, setRange] = useState<TimelineRange | null>(null);
  const drag = useRef<{ ratio: number; anchor: TimelineAnchor } | null>(null);
  const timeline = useRef<HTMLDivElement>(null);
  const track = useRef<HTMLDivElement>(null);
  const rowRefs = useRef(new Map<string, HTMLButtonElement>());
  const {
    blocks: internalAssistants,
    error: assistantAuditError,
    timeline: auditTimeline,
    stages: auditStages,
    loading: assistantAuditLoading,
  } = useInternalAssistantAudit({ transcript, auditScope });
  const [historyLimit, setHistoryLimit] = useState(96);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const ledger = useRef<HTMLDivElement>(null);
  const historyLoad = useRef<object | null>(null);
  const historyAnchor = useRef<{
    scope: string;
    id: string;
    top: number;
  } | null>(null);
  const previousScrollTop = useRef(0);
  const readingHistory = useRef(false);
  const readingAnchor = useRef<{
    scope: string;
    id: string;
    offset: number;
  } | null>(null);
  const initialViewport = useRef<string | null>(null);
  const residentStart = useRef<{ scope: string; id: string } | null>(null);
  const viewScope = JSON.stringify([
    state.authSession?.principal?.owner,
    state.sessionId,
    auditScope?.parentId,
    auditScope?.childId,
  ]);
  const trajectoryScope = JSON.stringify([
    viewScope,
    transcript.historyView?.lineage,
    transcript.historyView?.epoch,
  ]);
  const previousHistory = useRef({
    view: viewScope,
    history: transcript.historyView,
    reset: transcript.historyResetRevision,
  });
  const presentationRevision = useRef(0);
  if (
    previousHistory.current.view !== viewScope ||
    historyBranchReplaced(
      previousHistory.current.history,
      transcript.historyView,
    ) ||
    (previousHistory.current.reset ?? 0) !==
      (transcript.historyResetRevision ?? 0)
  )
    presentationRevision.current++;
  const presentationScope = JSON.stringify([
    viewScope,
    presentationRevision.current,
  ]);
  previousHistory.current = {
    view: viewScope,
    history: transcript.historyView,
    reset: transcript.historyResetRevision,
  };
  const auditPresentationScope = transcript.historyView
    ? `${trajectoryScope}:${presentationScope}`
    : undefined;
  const currentScope = useRef(trajectoryScope);
  currentScope.current = trajectoryScope;
  useEffect(() => {
    historyLoad.current = null;
    historyAnchor.current = null;
    previousScrollTop.current = 0;
    readingHistory.current = false;
    readingAnchor.current = null;
    setHistoryLimit(96);
    setSelectedId(null);
    selection.current = null;
    setHistoryChanged(false);
    setRange(null);
    drag.current = null;
    setLoadingOlder(false);
  }, [viewScope]);
  useEffect(() => {
    // Canonical reads cannot cross a branch/epoch fence; reading intent can.
    historyLoad.current = null;
    historyAnchor.current = null;
    setLoadingOlder(false);
    drag.current = null;
  }, [trajectoryScope]);
  const allItems = useMemo(
    () =>
      buildItems(
        orderTrajectoryBlocks(
          transcript.blocks.map((block) =>
            auditScope
              ? { ...block, payload: { ...block.payload, auditScope } }
              : block,
          ),
          internalAssistants,
          auditTimeline,
          auditStages,
        ),
      ),
    [
      transcript,
      locale,
      internalAssistants,
      auditTimeline,
      auditStages,
      auditScope?.parentId,
      auditScope?.childId,
    ],
  );
  const rowKeys = useRef({
    view: viewScope,
    scope: presentationScope,
    next: 0,
    native: new Map<string, { identity: string; key: string }>(),
    identities: new Map<string, string>(),
  });
  const owners = rowKeys.current;
  if (owners.view !== viewScope) {
    owners.view = viewScope;
    owners.native.clear();
    owners.identities.clear();
  }
  if (owners.scope !== presentationScope) {
    // Unbound legacy preview ids cannot carry native DOM into a new branch.
    for (const identity of owners.identities.keys())
      if (JSON.parse(identity)[2] === "display")
        owners.identities.delete(identity);
  }
  const keys = new Map<string, string>();
  const usedKeys = new Set<string>();
  for (const { block } of allItems) {
    const identity = presentationIdentity(block);
    const prior = owners.native.get(block.id);
    let key =
      prior &&
      owners.scope === presentationScope &&
      !presentationIdentityChanged(prior.identity, block)
        ? prior.key
        : owners.identities.get(identity);
    if (!key || usedKeys.has(key)) key = `trajectory-row:${owners.next++}`;
    keys.set(block.id, key);
    usedKeys.add(key);
    owners.native.set(block.id, { identity, key });
    owners.identities.set(identity, key);
  }
  owners.scope = presentationScope;
  const rowKey = (id: string) =>
    keys.get(id) ?? owners.native.get(id)?.key ?? id;
  useEffect(() => {
    setRange((current) => {
      if (!current) return current;
      const survivorId = (id: string) =>
        allItems.find((item) => rowKey(item.block.id) === rowKey(id))?.block
          .id ?? id;
      const bind = (anchor: TimelineAnchor) => {
        const id = survivorId(anchor.id);
        const rebound = id === anchor.id ? anchor : { ...anchor, id };
        const observed = anchorTime(rebound, allItems);
        return rebound.observed == null && observed != null
          ? { ...rebound, observed }
          : rebound;
      };
      const from = bind(current.from);
      const to = bind(current.to);
      const observedIds = current.observedIds.map(survivorId);
      return from === current.from &&
        to === current.to &&
        observedIds.every((id, index) => id === current.observedIds[index])
        ? current
        : { ...current, from, to, observedIds };
    });
  }, [allItems]);
  const priorSelection = selection.current;
  const sameAuthority = priorSelection?.scope === presentationScope;
  const selectedItem =
    selectedId && priorSelection
      ? (allItems.find(({ block }) => {
          const prior = priorSelection.block;
          const sameCanonical =
            Boolean(prior.messageId || prior.preview?.canonicalMessageId) &&
            (!prior.preview || Boolean(prior.preview.canonicalMessageId)) &&
            (!block.preview || Boolean(block.preview.canonicalMessageId)) &&
            !prior.temporary &&
            !block.temporary &&
            presentationIdentity(prior) === presentationIdentity(block);
          if (
            sameCanonical ||
            (block.id === selectedId &&
              sameAuthority &&
              !presentationIdentityChanged(presentationIdentity(prior), block))
          )
            return true;
          // Projector normally preserves the live id. This fallback accepts only
          // its explicit canonical binding within the same selected history.
          return (
            sameAuthority &&
            prior.kind === block.kind &&
            prior.callId === block.callId &&
            prior.partId === block.partId &&
            Boolean(
              (prior.preview?.canonicalMessageId &&
                prior.preview.canonicalMessageId === block.messageId) ||
              (block.preview?.canonicalMessageId &&
                block.preview.canonicalMessageId === prior.messageId),
            )
          );
        }) ??
        (sameAuthority && !allItems.some(({ block }) => block.id === selectedId)
          ? (buildItems([priorSelection.block])[0] ?? null)
          : null))
      : null;
  const selectedIndex = selectedItem ? allItems.indexOf(selectedItem) : -1;
  useEffect(() => {
    if (!selectedId || !priorSelection) return;
    if (!selectedItem) {
      selection.current = null;
      setSelectedId(null);
      setHistoryChanged(true);
    } else {
      selection.current = {
        ...priorSelection,
        block: selectedItem.block,
        scope: presentationScope,
      };
      if (selectedId !== selectedItem.block.id)
        setSelectedId(selectedItem.block.id);
    }
  }, [selectedItem, selectedId, trajectoryScope, presentationScope]);
  const rangeEvidence = useRef({
    scope: presentationScope,
    identities: new Map<string, string>(),
  });
  useEffect(() => {
    const previous = rangeEvidence.current;
    const identities = new Map(
      allItems.map(({ block }) => [block.id, presentationIdentity(block)]),
    );
    setRange((current) => {
      if (!current) return current;
      const invalid = (id: string) => {
        const identity = identities.get(id);
        return identity === undefined
          ? previous.scope !== presentationScope
          : previous.identities.has(id) &&
              previous.identities.get(id) !== identity;
      };
      return invalid(current.from.id) || invalid(current.to.id)
        ? null
        : current;
    });
    rangeEvidence.current = { scope: presentationScope, identities };
  }, [presentationScope, allItems]);
  const recentStart = Math.max(0, allItems.length - historyLimit);
  const retainedStart =
    residentStart.current?.scope === viewScope
      ? allItems.findIndex(
          (item) => rowKey(item.block.id) === residentStart.current?.id,
        )
      : -1;
  const items = allItems.slice(
    Math.min(
      recentStart,
      selectedIndex >= 0 ? selectedIndex : recentStart,
      retainedStart >= 0 ? retainedStart : recentStart,
    ),
  );
  const residentOlder = items.length < allItems.length;
  const remoteOlder = auditScope?.childId
    ? state.popup.type === "subagentDetail" &&
      state.popup.parentId === auditScope.parentId &&
      state.popup.parentId === state.sessionId &&
      state.popup.childId === auditScope.childId &&
      state.popup.detail?.next_cursor != null
    : !suppliedTranscript && state.historyTruncated;
  useLayoutEffect(() => {
    if (items[0])
      residentStart.current = {
        scope: viewScope,
        id: rowKey(items[0].block.id),
      };
    if (!active) {
      initialViewport.current = null;
      readingHistory.current = false;
      readingAnchor.current = null;
      return;
    }
    // Show the latest resident row immediately, even while audit requests wait.
    // Hydration may add rows: finish positioning after it settles. Any explicit
    // gesture below cancels that pending correction so history reading wins.
    if (
      initialViewport.current !== viewScope &&
      !readingHistory.current &&
      !selectedId &&
      items.length &&
      ledger.current &&
      ledger.current.clientHeight > 0
    ) {
      ledger.current.scrollTop = ledger.current.scrollHeight;
      previousScrollTop.current = ledger.current.scrollTop;
      if (!assistantAuditLoading) initialViewport.current = viewScope;
    }
  }, [
    active,
    trajectoryScope,
    assistantAuditLoading,
    items[0]?.block.id,
    items.length,
  ]);
  useLayoutEffect(() => {
    const anchor = historyAnchor.current;
    if (!anchor) return;
    if (anchor.scope !== trajectoryScope) {
      historyAnchor.current = null;
      return;
    }
    const row = rowRefs.current.get(anchor.id);
    if (row && ledger.current) {
      ledger.current.scrollTop += row.getBoundingClientRect().top - anchor.top;
      previousScrollTop.current = ledger.current.scrollTop;
    }
    historyAnchor.current = null;
    rememberReadingAnchor();
  }, [items[0]?.block.id, items.length, trajectoryScope]);
  const rememberReadingAnchor = () => {
    const host = ledger.current;
    if (!host) return;
    const top = host.getBoundingClientRect().top;
    const first = [
      ...host.querySelectorAll<HTMLButtonElement>(
        '[data-testid="trajectory-entry"]',
      ),
    ].find((row) => row.getBoundingClientRect().bottom > top);
    const id = first?.dataset.readingKey;
    readingAnchor.current =
      first && id
        ? {
            scope: viewScope,
            id,
            offset: first.getBoundingClientRect().top - top + host.scrollTop,
          }
        : null;
  };
  useLayoutEffect(() => {
    const host = ledger.current;
    const anchor = readingAnchor.current;
    if (
      active &&
      readingHistory.current &&
      anchor?.scope === viewScope &&
      host
    ) {
      const row = rowRefs.current.get(anchor.id);
      if (row) {
        host.scrollTop +=
          row.getBoundingClientRect().top -
          host.getBoundingClientRect().top +
          host.scrollTop -
          anchor.offset;
        previousScrollTop.current = host.scrollTop;
      }
    }
    rememberReadingAnchor();
  }, [allItems, active, trajectoryScope]);
  const loadOlder = async () => {
    if (historyLoad.current || (!residentOlder && !remoteOlder)) return;
    const request = {};
    const scope = trajectoryScope;
    historyLoad.current = request;
    const host = ledger.current;
    const firstVisible =
      host &&
      [...rowRefs.current].find(
        ([, row]) =>
          row.getBoundingClientRect().bottom > host.getBoundingClientRect().top,
      );
    historyAnchor.current = firstVisible
      ? {
          scope,
          id: firstVisible[0],
          top: firstVisible[1].getBoundingClientRect().top,
        }
      : null;
    setLoadingOlder(true);
    try {
      if (!residentOlder && remoteOlder)
        await dispatch({
          type: auditScope?.childId
            ? "LoadEarlierChildMessages"
            : "LoadEarlier",
        });
      if (currentScope.current !== scope) return;
      setHistoryLimit((limit) => limit + 96);
    } finally {
      if (historyLoad.current === request) {
        historyLoad.current = null;
        setLoadingOlder(false);
      }
    }
  };
  const totalDuration = measuredDuration(items.map((item) => item.block));
  const timingKeys = new Set<string>();
  const timelineItems = items.filter((item) => {
    const key = `${item.lane}:${item.block.payload.auditTimingKey ?? item.block.id}`;
    if (timingKeys.has(key)) return false;
    timingKeys.add(key);
    return true;
  });
  const ratioOf = (clientX: number) => {
    const rect = track.current?.getBoundingClientRect();
    if (!rect || rect.width <= 0) return 0;
    return Math.min(1, Math.max(0, (clientX - rect.left) / rect.width));
  };
  const place = (ratio: number, span = 0) => {
    const rect = track.current?.getBoundingClientRect();
    const host = timeline.current?.getBoundingClientRect();
    if (!rect || !host || host.width <= 0) return { left: "0%", width: "0%" };
    return {
      left: `${((rect.left - host.left + ratio * rect.width) / host.width) * 100}%`,
      width: `${((span * rect.width) / host.width) * 100}%`,
    };
  };
  const origin = items.reduce(
    (min, item) => Math.min(min, item.start),
    items[0]?.start ?? 0,
  );
  const domain = Math.max(1, ...items.map((item) => item.end - origin));
  const rangeTimes = range
    ? [anchorTime(range.from, allItems), anchorTime(range.to, allItems)]
    : null;
  const rangeStart =
    rangeTimes?.[0] != null && rangeTimes?.[1] != null
      ? Math.min(rangeTimes[0], rangeTimes[1])
      : null;
  const rangeEnd =
    rangeTimes?.[0] != null && rangeTimes?.[1] != null
      ? Math.max(rangeTimes[0], rangeTimes[1])
      : null;
  const rangeDisplay = range
    ? [anchorDisplay(range.from, items), anchorDisplay(range.to, items)]
    : null;
  const rangeRatios =
    rangeDisplay?.[0] != null && rangeDisplay?.[1] != null
      ? rangeDisplay
          .map((time) => Math.min(1, Math.max(0, (time! - origin) / domain)))
          .sort((left, right) => left - right)
      : null;
  const makeRange = (
    from: TimelineAnchor,
    ratio: number,
  ): TimelineRange | null => {
    const to = anchorAt(origin + ratio * domain, items);
    const start = anchorDisplay(from, items);
    if (!to || start == null) return null;
    const end = origin + ratio * domain;
    return {
      from,
      to,
      observedIds: items
        .filter(
          (item) =>
            item.end >= Math.min(start, end) &&
            item.start <= Math.max(start, end),
        )
        .map((item) => item.block.id),
    };
  };
  const needle = query.trim().toLowerCase();
  const ranged = range
    ? items.filter((item) => {
        if (item.started == null || rangeStart == null || rangeEnd == null)
          return range.observedIds.includes(item.block.id);
        return (
          item.started + Math.max(item.duration, 1) >= rangeStart &&
          item.started <= rangeEnd
        );
      })
    : items;
  const visible = needle
    ? ranged.filter((item) =>
        `${itemTitle(item)} ${item.summary} ${item.content}`
          .toLowerCase()
          .includes(needle),
      )
    : ranged;
  const selected = selectedItem;
  const counts = {
    turns: (() => {
      const recorded = new Set(
        items.flatMap((item) => {
          const position = item.block.position ?? item.block.preview;
          return position?.epoch != null && position.turn != null
            ? [`${position.epoch}:${position.turn}`]
            : [];
        }),
      );
      const known =
        recorded.size ||
        new Set(items.flatMap((item) => (item.turnKey ? [item.turnKey] : [])))
          .size;
      return known || (items.length ? "—" : 0);
    })(),
    tools: new Set(
      items
        .filter((item) => item.kind === "tool")
        .map(
          (item) =>
            `${JSON.stringify(item.block.position)}:${item.block.tool?.callId ?? item.block.id}`,
        ),
    ).size,
  };
  const pauseInspection = () => {
    initialViewport.current = viewScope;
    readingHistory.current = true;
    rememberReadingAnchor();
  };
  const select = (id: string) => {
    const item = allItems.find((item) => item.block.id === id);
    if (!item) return;
    pauseInspection();
    if (selected?.block.id === id) return;
    selection.current = {
      block: item.block,
      scope: presentationScope,
      key: id,
    };
    setHistoryChanged(false);
    setSelectedId(id);
    setTab("overview");
    rowRefs.current.get(rowKey(id))?.scrollIntoView({ block: "nearest" });
    rememberReadingAnchor();
  };
  useEffect(() => {
    if (!selected || tabsFor(selected).some(([id]) => id === tab)) return;
    setTab("overview");
  }, [selected, tab]);
  const selectAt = (ratio: number) => {
    if (!items.length) return;
    const time = origin + Math.min(1, Math.max(0, ratio)) * domain;
    const hit =
      items.find((item) => item.start <= time && time <= item.end) ??
      items.reduce((best, item) =>
        Math.abs(item.start - time) < Math.abs(best.start - time) ? item : best,
      );
    if (hit) select(hit.block.id);
  };
  // Narrow layout: the inspector is a bottom sheet; Esc closes it.
  const narrow = useNarrowViewport();
  useEffect(() => {
    if (!narrow || !selected) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      setSelectedId(null);
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [narrow, selected]);
  const copy = (text: string) => dispatch({ type: "CopyText", value: text });
  const sessionLabel = referenceLabels("session", [...state.sessions.map((row) => row.id), state.sessionId]);
  const report = () =>
    [
      t("trajectory.report.title"),
      t("trajectory.report.session", {
        session:
          title ||
          activeSession(state)?.title ||
          (state.sessionId && sessionLabel(state.sessionId)) ||
          "unknown",
      }),
      t("trajectory.report.events", { count: items.length }),
      t("trajectory.report.duration", { duration: timeOf(totalDuration) }),
      "",
      ...items.map(
        (item) => `## #${item.index} ${itemTitle(item)}\n${item.content}`,
      ),
    ].join("\n");
  return (
    <div
      className="trajectory-view"
      data-history-epoch={transcript.historyView?.epoch}
      data-history-lineage={transcript.historyView?.lineage}
      data-inspector={!!selected}
      onPointerDownCapture={() => {
        initialViewport.current = viewScope;
        readingHistory.current = true;
      }}
      onWheelCapture={() => {
        initialViewport.current = viewScope;
        readingHistory.current = true;
      }}
      onKeyDownCapture={() => {
        initialViewport.current = viewScope;
        readingHistory.current = true;
      }}
    >
      <div className="trajectory-main">
        {assistantAuditError && <p role="alert">{assistantAuditError}</p>}
        <div
          className="trajectory-toolbar"
          role="toolbar"
          aria-label={t("trajectory.toolbar.aria")}
        >
          <span className="trajectory-metric">
            <Icon name="clock" size={13} /> {t("trajectory.toolbar.duration")}{" "}
            <span data-testid="trajectory-total-duration">
              {timeOf(totalDuration)}
            </span>
          </span>
          <span
            className="trajectory-metric"
            data-testid="trajectory-turn-count"
          >
            {t("trajectory.toolbar.turns", { count: counts.turns })}
          </span>
          <span className="trajectory-metric">
            {t("trajectory.toolbar.calls", { count: counts.tools })}
          </span>
          <label className="trajectory-search">
            <Icon name="search" size={14} />
            <input
              type="search"
              aria-label={t("trajectory.toolbar.searchAria")}
              placeholder={t("trajectory.toolbar.searchPlaceholder")}
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
          </label>
          <button
            className="ghost-btn trajectory-copy"
            type="button"
            aria-label={t("trajectory.toolbar.copyReport")}
            disabled={!items.length}
            onClick={() => copy(report())}
          >
            <Icon name="copy" size={14} />
          </button>
        </div>
        <div
          className="trajectory-timeline"
          ref={timeline}
          // A group, not a slider: the lane bars inside are real buttons and a
          // slider may not contain interactive children. Arrow keys still move
          // the selection.
          role="group"
          aria-label={t("trajectory.timeline.aria")}
          tabIndex={0}
          onPointerDown={(event) => {
            // Segment buttons select their exact record. Capturing their pointer
            // here retargets the click to this group and selects by time instead,
            // which is ambiguous for points and overlapping provider intervals.
            if (
              event.target instanceof Element &&
              event.target.closest("button")
            )
              return;
            const ratio = ratioOf(event.clientX);
            const anchor = anchorAt(origin + ratio * domain, items);
            if (!anchor) return;
            drag.current = { ratio, anchor };
            setRange(makeRange(anchor, ratio));
            event.currentTarget.setPointerCapture(event.pointerId);
          }}
          onPointerMove={(event) => {
            const ratio = ratioOf(event.clientX);
            setHover(ratio);
            if (drag.current == null) return;
            setRange(
              Math.abs(drag.current.ratio - ratio) < 0.004
                ? null
                : makeRange(drag.current.anchor, ratio),
            );
          }}
          onPointerUp={(event) => {
            const start = drag.current;
            drag.current = null;
            if (start == null) return;
            const end = ratioOf(event.clientX);
            if (Math.abs(end - start.ratio) < 0.004) {
              setRange(null);
              selectAt(end);
            } else {
              setRange(makeRange(start.anchor, end));
            }
          }}
          onPointerCancel={() => {
            drag.current = null;
          }}
          onLostPointerCapture={() => {
            drag.current = null;
          }}
          onPointerLeave={() => setHover(null)}
          onKeyDown={(event) => {
            const index = items.findIndex(
              (item) => item.block.id === selected?.block.id,
            );
            const next =
              event.key === "ArrowRight"
                ? items[index + 1]
                : event.key === "ArrowLeft"
                  ? items[index - 1]
                  : null;
            if (next) {
              event.preventDefault();
              select(next.block.id);
            }
          }}
        >
          {(residentOlder || remoteOlder) && (
            <button
              type="button"
              className="trajectory-history-load"
              data-testid="trajectory-load-older"
              disabled={loadingOlder}
              onPointerEnter={(event) => event.stopPropagation()}
              onPointerMove={(event) => event.stopPropagation()}
              onPointerDown={(event) => event.stopPropagation()}
              onKeyDown={(event) => event.stopPropagation()}
              aria-label={t(
                loadingOlder ? "timeline.loadingOlder" : "timeline.loadOlder",
              )}
              title={t(
                loadingOlder ? "timeline.loadingOlder" : "timeline.loadOlder",
              )}
              onClick={(event) => {
                event.stopPropagation();
                void loadOlder();
              }}
            >
              <Icon
                name={loadingOlder ? "spinner" : "refresh"}
                size={14}
                className={loadingOlder ? "animate-spin" : undefined}
              />
            </button>
          )}
          {rangeRatios && (
            <i
              className="trajectory-selection"
              data-testid="trajectory-selected-range"
              data-started-ms={rangeStart ?? undefined}
              data-ended-ms={rangeEnd ?? undefined}
              style={place(rangeRatios[0], rangeRatios[1] - rangeRatios[0])}
            />
          )}
          {hover != null && (
            <i className="trajectory-hover" style={place(hover)} />
          )}
          {selected && (
            <i
              className="trajectory-playhead"
              style={place((selected.start - origin) / domain)}
            />
          )}
          {trajectoryLanes().map(([lane, label], laneIndex) => (
            <div className="trajectory-lane" key={lane} data-lane={lane}>
              <span>{label}</span>
              <div ref={laneIndex === 0 ? track : undefined}>
                {timelineItems
                  .filter((item) => item.lane === lane)
                  .map((item) => (
                    <button
                      key={rowKey(item.block.id)}
                      type="button"
                      data-testid="trajectory-seg"
                      data-lane={lane}
                      data-status={item.status}
                      aria-label={`${t("trajectory.segment.selectAria", { index: item.index, title: itemTitle(item) })}${isFailed(item.status) ? `, ${statusLabel(item.status)}` : ""}`}
                      data-current={selected?.block.id === item.block.id}
                      data-duration-ms={elapsed(item.block) ?? undefined}
                      data-started-ms={item.block.startedMs ?? undefined}
                      title={`${itemTitle(item)} · ${item.time}${isFailed(item.status) ? ` · ${statusLabel(item.status)}` : ""}`}
                      style={{
                        left: `${((item.start - origin) / domain) * 100}%`,
                        width: `${Math.max(0.45, ((item.end - item.start) / domain) * 100)}%`,
                      }}
                      onClick={(event) => {
                        event.stopPropagation();
                        select(item.block.id);
                      }}
                    />
                  ))}
              </div>
            </div>
          ))}
        </div>
        {historyChanged && (
          <p role="status">{t("conversation.inspectionChanged")}</p>
        )}
        <div className="trajectory-stage">
          <div
            className="trajectory-ledger"
            ref={ledger}
            onPointerDownCapture={pauseInspection}
            onFocusCapture={pauseInspection}
            onWheel={(event) => {
              pauseInspection();
              if (event.deltaY < 0 && event.currentTarget.scrollTop <= 48)
                void loadOlder();
            }}
            onScroll={(event) => {
              const top = event.currentTarget.scrollTop;
              const movingUp = top < previousScrollTop.current;
              previousScrollTop.current = top;
              if (movingUp) {
                initialViewport.current = viewScope;
                readingHistory.current = true;
              }
              rememberReadingAnchor();
              if (movingUp && top <= 48) void loadOlder();
            }}
          >
            {!visible.length ? (
              <div className="trajectory-empty">{t("trajectory.empty")}</div>
            ) : (
              visible.map((item, index) => {
                const boundary =
                  index === 0 || visible[index - 1].turnKey !== item.turnKey;
                return (
                  <div key={rowKey(item.block.id)}>
                    {boundary && (
                      <div className="trajectory-turn-mark">
                        {item.turnKey
                          ? t("trajectory.turnNumber", { turn: item.turn })
                          : "—"}
                      </div>
                    )}
                    <button
                      ref={(node) => {
                        if (node)
                          rowRefs.current.set(rowKey(item.block.id), node);
                        else rowRefs.current.delete(rowKey(item.block.id));
                      }}
                      className="trajectory-entry"
                      data-testid="trajectory-entry"
                      data-trajectory-id={item.block.id}
                      data-reading-key={rowKey(item.block.id)}
                      type="button"
                      data-kind={item.kind}
                      data-status={item.status}
                      data-selected={selected?.block.id === item.block.id}
                      aria-current={
                        selected?.block.id === item.block.id || undefined
                      }
                      onClick={() => select(item.block.id)}
                    >
                      <span
                        className="trajectory-entry-glyph tool-status-glyph"
                        data-testid="trajectory-status-glyph"
                        data-status={trajectoryGlyph(item) ?? "none"}
                      >
                        {trajectoryGlyph(item) && (
                          <>
                            <Icon
                              name={TOOL_STATUS_ICON[trajectoryGlyph(item)!]}
                              size={14}
                              aria-hidden="true"
                            />
                            <span className="sr-only">
                              {statusLabel(item.status)}
                            </span>
                          </>
                        )}
                      </span>
                      <span className="trajectory-entry-kind">
                        <TrajectoryTitle item={item} />
                      </span>
                      <span className="trajectory-entry-text">
                        {item.summary || item.label}
                      </span>
                      <span
                        className="trajectory-entry-time"
                        data-status={item.status}
                      >
                        {isFailed(item.status)
                          ? statusLabel(item.status)
                          : item.time}
                      </span>
                    </button>
                  </div>
                );
              })
            )}
          </div>
          {selected && (
            <aside
              key={selection.current?.key ?? selected.block.id}
              onPointerDownCapture={pauseInspection}
              onFocusCapture={pauseInspection}
              onWheelCapture={pauseInspection}
              className="trajectory-inspector"
              data-testid="trajectory-inspector"
              aria-label={t("trajectory.inspector.aria")}
            >
              <header>
                <strong>
                  <TrajectoryTitle item={selected} />
                  <span className="trajectory-step-label">
                    {selected.turnKey
                      ? t("trajectory.turnNumber", { turn: selected.turn })
                      : selected.kind === "internal-assistant"
                        ? t("trajectory.inspector.standaloneRequest")
                        : "—"}{" "}
                    · #{selected.index}
                  </span>
                </strong>
                <button
                  type="button"
                  aria-label={t("trajectory.inspector.closeAria")}
                  onClick={() => setSelectedId(null)}
                >
                  <Icon name="close" size={15} />
                </button>
              </header>
              <div className="trajectory-tabs" role="tablist">
                {tabsFor(selected).map(([id, label]) => (
                  <button
                    key={id}
                    type="button"
                    role="tab"
                    aria-selected={tab === id}
                    onClick={() => setTab(id)}
                  >
                    {label}
                  </button>
                ))}
              </div>
              <div className="trajectory-inspector-body">
                {tab === "overview" && (
                  <>
                    <section className="trajectory-pane">
                      <h3>{t("trajectory.inspector.sectionTiming")}</h3>
                      <dl>
                        <div>
                          <dt>{t("trajectory.inspector.source")}</dt>
                          <dd>
                            {t("trajectory.inspector.stepIndex", {
                              index: selected.index,
                            })}
                          </dd>
                        </div>
                        <div>
                          <dt>{t("trajectory.inspector.status")}</dt>
                          <dd data-status={selected.status}>
                            {statusLabel(selected.status)}
                          </dd>
                        </div>
                        <div>
                          <dt>{t("trajectory.inspector.time")}</dt>
                          <dd className="trajectory-range">
                            {timeRange(selected.block)}
                          </dd>
                        </div>
                        <div>
                          <dt>{t("trajectory.inspector.totalDuration")}</dt>
                          <dd>{selected.time}</dd>
                        </div>
                      </dl>
                    </section>
                    {(selected.kind === "tool" ||
                      selected.kind === "subagent") && (
                      <section className="trajectory-pane">
                        <h3>{t("trajectory.inspector.sectionArgs")}</h3>
                        <div className="trajectory-scroll-area">
                          {selected.block.tool?.presentation === "reference" ? (
                            <RequestAudit
                              block={selected.block as any}
                              presentationScope={auditPresentationScope}
                              authoredArguments
                            />
                          ) : (
                            <Payload
                              variant="trajectory"
                              value={selected.block.tool?.input}
                         projection={toolReferenceProjection(selected.block.tool?.input, selected.block.tool?.presentation, "arguments")}
                              testid="tool-payload-input"
                              empty={t("trajectory.inspector.noArgs")}
                            />
                          )}
                        </div>
                      </section>
                    )}
                    <section className="trajectory-pane">
                      <h3>{t("trajectory.inspector.sectionPreview")}</h3>
                      <div className="trajectory-scroll-area">
                        {selected.block.tool ? (
                          <Payload
                            variant="trajectory"
                            value={selected.block.payload.text}
                         projection={toolReferenceProjection(selected.block.payload.text, selected.block.payload.toolPresentation, "result")}
                            testid="tool-payload-output"
                            status={selected.status}
                            empty={t("trajectory.inspector.noContent")}
                          />
                        ) : selected.kind === "model-request" ? (
                          <RequestAudit
                            block={selected.block as any}
                            presentationScope={auditPresentationScope}
                            metadata
                          />
                        ) : (
                          <TrajectoryPreview
                            title={selected.label}
                            text={
                              selected.block.payload.text ||
                              terminalSummary(selected.block) ||
                              selected.summary ||
                              t("trajectory.inspector.noContent")
                            }
                          />
                        )}
                      </div>
                    </section>
                  </>
                )}
                {tab === "preview" && selected.kind === "model-request" && (
                  <div className="trajectory-scroll-area">
                    <RequestAudit
                      block={selected.block as any}
                      presentationScope={auditPresentationScope}
                      metadata
                    />
                  </div>
                )}
                {tab === "preview" && selected.kind !== "model-request" && (
                  <div className="trajectory-scroll-area">
                    <TrajectoryPreview
                      title={selected.label}
                      text={
                        selected.block.payload.text ||
                        terminalSummary(selected.block) ||
                        t("trajectory.inspector.noContent")
                      }
                    />
                  </div>
                )}
                {tab === "raw" && selected.kind === "model-request" && (
                  <div className="trajectory-scroll-area">
                    <RequestAudit
                      block={selected.block as any}
                      presentationScope={auditPresentationScope}
                      metadata
                    />
                  </div>
                )}
                {tab === "raw" && selected.kind !== "model-request" && (
                  <div className="trajectory-scroll-area">
                    <Payload
                      variant="trajectory"
                      fillBody
                      value={{
                        role: selected.block.role,
                        kind: selected.block.kind,
                        text: selected.block.payload.text,
                        tool: selected.block.tool,
                      }}
                    />
                  </div>
                )}
                {tab === "input" && (
                  <div className="trajectory-scroll-area">
                    {selected.block.tool?.presentation === "reference" ? (
                      <RequestAudit
                        block={selected.block as any}
                        presentationScope={auditPresentationScope}
                        authoredArguments
                      />
                    ) : (
                      <Payload
                        variant="trajectory"
                        value={selected.block.tool?.input}
                         projection={toolReferenceProjection(selected.block.tool?.input, selected.block.tool?.presentation, "arguments")}
                        fillBody
                        empty={t("trajectory.inspector.noArgs")}
                      />
                    )}
                  </div>
                )}
                {tab === "output" && (
                  <div className="trajectory-scroll-area">
                    <Payload
                      variant="trajectory"
                      value={selected.block.payload.text}
                         projection={toolReferenceProjection(selected.block.payload.text, selected.block.payload.toolPresentation, "result")}
                      status={isFailed(selected.status) ? "error" : undefined}
                      fillBody
                      empty={t("trajectory.inspector.noResult")}
                    />
                  </div>
                )}
                {tab === "schema" && (
                  <RequestAudit
                    block={selected.block as any}
                    presentationScope={auditPresentationScope}
                    schema
                  />
                )}
                {tab === "delta" && (
                  <RequestAudit
                    block={selected.block as any}
                    presentationScope={auditPresentationScope}
                  />
                )}
                {tab === "request-info" && (
                  <RequestAudit
                    block={selected.block as any}
                    presentationScope={auditPresentationScope}
                    metadata
                  />
                )}
              </div>
            </aside>
          )}
        </div>
      </div>
    </div>
  );
}
